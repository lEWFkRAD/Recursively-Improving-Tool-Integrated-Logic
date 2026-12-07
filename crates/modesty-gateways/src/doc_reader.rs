//! Document Reader gateway bridge for Modesty Desktop.
//!
//! Supports two backends transparently:
//!   1. Local loopback Document Reader OCR service (if installed on Windows via
//!      `MODESTY_DOC_READER_URL` + `MODESTY_DOC_READER_TOKEN`, or auto-discovered
//!      from `%LOCALAPPDATA%\hermes\document-reader` / `~/.modesty/document-reader`).
//!   2. Built-in fallback to Modesty's loaded `anydoc-mcp` plugin (`convert_with_ocr`
//!      / `convert_document`) so staff workstations can scan PDFs, images, and Office
//!      documents even without a local OCR service running.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use base64::Engine as _;
use modesty_core::ModestyRuntime;
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
const ALLOWED_EXTS: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "tiff", "tif", "bmp", "docx", "xlsx", "csv", "txt",
];

#[derive(Debug, Clone)]
struct LocalDocReaderConfig {
    base_url: String,
    token: String,
    watched_inbox: Option<String>,
}

fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    matches!(
        u.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

fn read_trimmed(path: &FsPath) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn discover_local_doc_reader_in_root(root: &FsPath) -> Option<LocalDocReaderConfig> {
    let deploy_path = root.join("install").join("deployment.json");
    let deploy_raw = std::fs::read_to_string(&deploy_path).ok()?;
    let deploy: Value = serde_json::from_str(&deploy_raw).ok()?;
    let port = deploy
        .get("port")
        .or_else(|| deploy.get("service_port"))
        .and_then(|v| v.as_u64())?;
    let host = deploy
        .get("host")
        .and_then(|v| v.as_str())
        .unwrap_or("127.0.0.1");
    let base_url = format!("http://{host}:{port}");
    if !is_loopback_http_url(&base_url) {
        return None;
    }

    // Look for service token in config/service.token or config/config.json
    let cfg_dir = root.join("config");
    let token = read_trimmed(&cfg_dir.join("service.token"))
        .or_else(|| read_trimmed(&cfg_dir.join("service_token")))
        .or_else(|| {
            let cfg_raw = std::fs::read_to_string(cfg_dir.join("config.json")).ok()?;
            let v: Value = serde_json::from_str(&cfg_raw).ok()?;
            v.get("service_token")
                .or_else(|| v.get("token"))
                .and_then(|t| t.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })?;

    let inbox = root.join("data").join("inbox");
    let watched_inbox = inbox.exists().then(|| inbox.to_string_lossy().to_string());
    Some(LocalDocReaderConfig {
        base_url,
        token,
        watched_inbox,
    })
}

fn discover_local_doc_reader(rt: &ModestyRuntime) -> Option<LocalDocReaderConfig> {
    if let (Ok(url), Ok(tok)) = (
        std::env::var("MODESTY_DOC_READER_URL"),
        std::env::var("MODESTY_DOC_READER_TOKEN"),
    ) {
        let u = url.trim().trim_end_matches('/').to_string();
        let t = tok.trim().to_string();
        if is_loopback_http_url(&u) && !t.is_empty() {
            return Some(LocalDocReaderConfig {
                base_url: u,
                token: t,
                watched_inbox: None,
            });
        }
    }

    let mut candidates: Vec<PathBuf> = vec![rt.data_dir_path().join("document-reader")];
    if let Ok(hh) = std::env::var("HERMES_HOME") {
        if !hh.trim().is_empty() {
            candidates.push(PathBuf::from(hh.trim()).join("document-reader"));
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        if !local_app.trim().is_empty() {
            candidates.push(
                PathBuf::from(local_app.trim())
                    .join("hermes")
                    .join("document-reader"),
            );
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        if !home.trim().is_empty() {
            candidates.push(
                PathBuf::from(home.trim())
                    .join(".hermes")
                    .join("document-reader"),
            );
        }
    }

    for root in candidates {
        if let Some(cfg) = discover_local_doc_reader_in_root(&root) {
            return Some(cfg);
        }
    }
    None
}

fn doc_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .connect_timeout(Duration::from_secs(4))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn has_anydoc_plugin(rt: &ModestyRuntime) -> bool {
    let guard = rt.plugins.lock().await;
    guard.get_client("anydoc-mcp").is_some()
}

pub async fn api_doc_reader_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    if let Some(cfg) = discover_local_doc_reader(&rt) {
        let client = doc_http_client();
        let url = format!("{}/state", cfg.base_url);
        if let Ok(resp) = client
            .get(&url)
            .header("Authorization", format!("Bearer {}", cfg.token))
            .header("X-Service-Token", &cfg.token)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(state) = resp.json::<Value>().await {
                    return Json(json!({
                        "ok": true,
                        "available": true,
                        "backend": "local-ocr",
                        "watched_inbox": cfg.watched_inbox,
                        "state": state,
                    }));
                }
            }
        }
    }

    if has_anydoc_plugin(&rt).await {
        return Json(json!({
            "ok": true,
            "available": true,
            "backend": "anydoc-mcp",
            "watched_inbox": null,
            "state": {
                "profile": "modesty",
                "jobs": [],
            },
        }));
    }

    Json(json!({
        "ok": true,
        "available": false,
        "backend": "none",
        "message": "No local Document Reader daemon or anydoc-mcp plugin is active.",
    }))
}

#[derive(Debug, Deserialize)]
pub struct DocUploadReq {
    filename: String,
    #[serde(default)]
    content_type: String,
    data_base64: String,
    #[serde(default = "default_true")]
    use_ocr: bool,
}

fn default_true() -> bool {
    true
}

fn sanitize_doc_filename(name: &str) -> Result<(String, String), String> {
    let base = FsPath::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    if base.is_empty() || base.len() > 180 {
        return Err("invalid filename".into());
    }
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ext = FsPath::new(&clean)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !ALLOWED_EXTS.contains(&ext.as_str()) {
        return Err(format!("unsupported file type: .{ext}"));
    }
    Ok((clean, ext))
}

fn is_safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub async fn api_doc_reader_upload(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<DocUploadReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (clean_name, ext) = sanitize_doc_filename(&req.filename)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({"error": e}))))?;

    let b64 = req
        .data_base64
        .split_once(";base64,")
        .map(|(_, rest)| rest)
        .unwrap_or(&req.data_base64)
        .trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid base64 payload"})),
            )
        })?;
    if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"error": "file must be between 1 byte and 25 MiB"})),
        ));
    }

    // Fast path for plain text / CSV: no OCR service needed.
    if matches!(ext.as_str(), "txt" | "csv") {
        let text = String::from_utf8_lossy(&bytes).to_string();
        return Ok(Json(json!({
            "ok": true,
            "backend": "inline-text",
            "filename": clean_name,
            "text": text,
        })));
    }

    // Path 1: Local Document Reader OCR daemon (supports live page previews + .xlsx export)
    if let Some(cfg) = discover_local_doc_reader(&rt) {
        let client = doc_http_client();
        if let Ok(st_resp) = client
            .get(format!("{}/state", cfg.base_url))
            .header("Authorization", format!("Bearer {}", cfg.token))
            .header("X-Service-Token", &cfg.token)
            .send()
            .await
        {
            if let Ok(state) = st_resp.json::<Value>().await {
                let profile = state.get("profile").and_then(|v| v.as_str()).unwrap_or("");
                let fp = state
                    .get("profile_fingerprint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let upload_url = if !profile.is_empty() && !fp.is_empty() {
                    format!(
                        "{}/upload?expected_profile={}&expected_fingerprint={}",
                        cfg.base_url,
                        percent_encoding::utf8_percent_encode(
                            profile,
                            percent_encoding::NON_ALPHANUMERIC
                        ),
                        percent_encoding::utf8_percent_encode(
                            fp,
                            percent_encoding::NON_ALPHANUMERIC
                        ),
                    )
                } else {
                    format!("{}/upload", cfg.base_url)
                };
                let ctype = if req.content_type.trim().is_empty() {
                    "application/octet-stream"
                } else {
                    req.content_type.trim()
                };
                let boundary = format!("----ModestyDoc{}", uuid::Uuid::new_v4().simple());
                let mut body = Vec::with_capacity(bytes.len() + 512);
                body.extend_from_slice(
                    format!(
                        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{clean_name}\"\r\nContent-Type: {ctype}\r\n\r\n"
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(&bytes);
                body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
                if let Ok(up_resp) = client
                    .post(&upload_url)
                    .header("Authorization", format!("Bearer {}", cfg.token))
                    .header("X-Service-Token", &cfg.token)
                    .header(
                        "Content-Type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(body)
                    .send()
                    .await
                {
                    if up_resp.status().is_success() {
                        if let Ok(v) = up_resp.json::<Value>().await {
                            return Ok(Json(json!({
                                "ok": true,
                                "backend": "local-ocr",
                                "filename": clean_name,
                                "result": v,
                            })));
                        }
                    }
                }
            }
        }
    }

    // Path 2: Fallback via Modesty's loaded `anydoc-mcp` plugin.
    let anydoc_client = {
        let guard = rt.plugins.lock().await;
        guard.get_client("anydoc-mcp")
    };
    if let Some(client_arc) = anydoc_client {
        let staging_dir = rt.data_dir_path().join("doc-reader-staging");
        std::fs::create_dir_all(&staging_dir).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        let staged = staging_dir.join(format!("{}_{}", uuid::Uuid::new_v4().simple(), clean_name));
        std::fs::write(&staged, &bytes).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?;
        let tool_name = if req.use_ocr
            && matches!(
                ext.as_str(),
                "pdf" | "png" | "jpg" | "jpeg" | "tiff" | "tif" | "bmp"
            ) {
            "convert_with_ocr"
        } else {
            "convert_document"
        };
        let call_res = {
            let mut guard = client_arc.lock().await;
            guard
                .call_tool(
                    tool_name,
                    json!({
                        "file_path": staged.to_string_lossy(),
                        "path": staged.to_string_lossy(),
                    }),
                )
                .await
        };
        let _ = std::fs::remove_file(&staged);
        match call_res {
            Ok(text) => {
                return Ok(Json(json!({
                    "ok": true,
                    "backend": "anydoc-mcp",
                    "filename": clean_name,
                    "text": text,
                })));
            }
            Err(e) => {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error": format!("anydoc-mcp failed: {e}")})),
                ));
            }
        }
    }

    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "No Document Reader OCR daemon or anydoc-mcp plugin is available."})),
    ))
}

pub async fn api_doc_reader_asset(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((job_id, filename)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !is_safe_segment(&job_id) || !is_safe_segment(&filename) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid asset path"})),
        ));
    }
    let Some(cfg) = discover_local_doc_reader(&rt) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "local document reader daemon is not running"})),
        ));
    };
    let client = doc_http_client();
    let url = format!("{}/asset/{}/{}", cfg.base_url, job_id, filename);
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", cfg.token))
        .header("X-Service-Token", &cfg.token)
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": e.to_string()})),
            )
        })?;
    if !resp.status().is_success() {
        return Err((
            StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(json!({"error": "asset unavailable"})),
        ));
    }
    let v = resp.json::<Value>().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": e.to_string()})),
        )
    })?;
    Ok(Json(v))
}

pub async fn api_doc_reader_cancel(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(job_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !is_safe_segment(&job_id) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid job_id"})),
        ));
    }
    let Some(cfg) = discover_local_doc_reader(&rt) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "local document reader daemon is not running"})),
        ));
    };
    let client = doc_http_client();
    let url = format!("{}/cancel/{}", cfg.base_url, job_id);
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.token))
        .header("X-Service-Token", &cfg.token)
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": e.to_string()})),
            )
        })?;
    let ok = resp.status().is_success();
    Ok(Json(json!({"ok": ok})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_doc_filename_blocks_bad_extensions() {
        assert!(sanitize_doc_filename("invoice_2026.pdf").is_ok());
        assert!(sanitize_doc_filename("C:\\Users\\JeffB\\w2.PNG").is_ok());
        assert!(sanitize_doc_filename("malware.exe").is_err());
    }

    #[test]
    fn loopback_guard_rejects_remote_hosts() {
        assert!(is_loopback_http_url("http://127.0.0.1:18464"));
        assert!(is_loopback_http_url("http://localhost:8795"));
        assert!(!is_loopback_http_url("http://169.254.169.254/latest"));
        assert!(!is_loopback_http_url("https://example.com"));
    }
}
