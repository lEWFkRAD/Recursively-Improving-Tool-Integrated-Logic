//! Shared Melange HTTP/HTTPS client (`:8798`) with TLS, CRLF validation, and 4 MiB body cap.
//!
//! Lives in `modesty-core` so UI frontends such as `modesty-tui` do not need to depend on
//! `reqwest` directly.

use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;

const MAX_MELANGE_BODY_BYTES: usize = 4 * 1024 * 1024;

pub fn melange_base_url() -> Result<String, String> {
    let raw = std::env::var("MODESTY_MELANGE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8798".to_string());
    if raw.contains('\r') || raw.contains('\n') || raw.contains('\0') {
        return Err("Invalid MODESTY_MELANGE_URL".to_string());
    }
    let trimmed = raw.trim_end_matches('/');
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("MODESTY_MELANGE_URL must start with http:// or https://".to_string());
    }
    Ok(trimmed.to_string())
}

fn melange_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_millis(800))
                .timeout(Duration::from_millis(2500))
                .build()
                .map_err(|e| format!("Failed to initialize Melange HTTP client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Issue a bounded JSON HTTP request against the local/configured Melange service.
pub async fn melange_http_request(
    method: &str,
    path: &str,
    json_body: Option<&Value>,
    offline_reason: &str,
) -> Result<(u16, Value), String> {
    if path.contains('\r') || path.contains('\n') || !path.starts_with('/') {
        return Err("Invalid Melange request path".to_string());
    }
    let base = melange_base_url()?;
    let url = format!("{base}{path}");
    let client = melange_client()?;
    let req_method = reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|_| format!("Invalid HTTP method: {method}"))?;
    let mut builder = client
        .request(req_method, &url)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(body) = json_body {
        builder = builder.json(body);
    }

    let mut resp = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            "Melange (:8798) timed out waiting for response".to_string()
        } else {
            offline_reason.to_string()
        }
    })?;

    let status = resp.status().as_u16();
    let mut buf = Vec::with_capacity(4096);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "Melange (:8798) connection interrupted".to_string())?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_MELANGE_BODY_BYTES {
            return Err("Melange response exceeded 4 MiB safety limit".to_string());
        }
        buf.extend_from_slice(&chunk);
    }

    let body_str = String::from_utf8_lossy(&buf).into_owned();
    let val = serde_json::from_str::<Value>(&body_str)
        .unwrap_or_else(|_| serde_json::json!({ "raw": body_str }));
    Ok((status, val))
}
