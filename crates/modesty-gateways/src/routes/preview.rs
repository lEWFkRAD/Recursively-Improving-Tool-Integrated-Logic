#[allow(unused_imports)]
use crate::*;
#[allow(unused_imports)]
use anyhow::{Context, Result};
#[allow(unused_imports)]
use axum::{
    body::{Body, Bytes},
    extract::{Form, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse,
    },
    routing::{delete, get, patch, post},
    Json, Router,
};
#[allow(unused_imports)]
use modesty_core::{
    normalize_session_origin, BasaltStatus, ChatMessage, MemorySnapshot, ModestyConfig,
    ModestyRuntime, MorningDeskSnapshot, NewSentinelCase, SentinelCase, SessionSummary,
    SpeculateEvent, SpeculateOptions, StreamEvent, ThinkingLevel,
};
#[allow(unused_imports)]
use modesty_effects::{
    AuditRecord, AuditVerifyReport, EffectDecision, EffectOutcome, EffectPolicy, PendingApproval,
};
#[allow(unused_imports)]
use modesty_rsi::{RsiScorecard, RsiTrainConfig};
#[allow(unused_imports)]
use serde::{Deserialize, Serialize};
#[allow(unused_imports)]
use serde_json::{json, Value};
#[allow(unused_imports)]
use std::collections::{BTreeMap, HashMap};
#[allow(unused_imports)]
use std::convert::Infallible;
#[allow(unused_imports)]
use std::io::{Read, Seek, SeekFrom};
#[allow(unused_imports)]
use std::path::{Component, Path as FsPath, PathBuf};
#[allow(unused_imports)]
use std::sync::{Arc, OnceLock};
#[allow(unused_imports)]
use std::time::Duration;
#[allow(unused_imports)]
use tokio::sync::Mutex as TokioMutex;
#[allow(unused_imports)]
use tokio::task::JoinHandle;
#[allow(unused_imports)]
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// Preview Panel Plugins & Promarchus Build Watch Reverse Proxy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PreviewPanelManifest {
    id: String,
    title: String,
    #[serde(default)]
    description: String,
    url: String,
    #[serde(default)]
    views: Vec<String>,
    #[serde(default = "default_true_flag")]
    auto_sync_session: bool,
}

pub(crate) fn default_true_flag() -> bool {
    true
}

pub(crate) fn parse_loopback_build_watch_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Some(format!("http://{host_fmt}:{port}"))
}

pub(crate) fn build_watch_upstream_base() -> String {
    if let Ok(raw) = std::env::var("MODESTY_BUILD_WATCH_URL") {
        if let Some(valid) = parse_loopback_build_watch_url(&raw) {
            return valid;
        }
    }
    let port = std::env::var("BUILD_WATCH_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(8777);
    format!("http://127.0.0.1:{port}")
}

/// Forward live streaming HTML drafts from `write_file` tool progress to local Build Watch
/// (`POST /api/draft`) through a coalesced single-worker queue so drafts stay strictly ordered
/// and never spawn unbounded concurrent HTTP POSTs.
pub(crate) type DraftQueue = (
    Arc<std::sync::Mutex<HashMap<String, Value>>>,
    Arc<tokio::sync::Notify>,
);

pub(crate) fn forward_build_watch_draft(sid: &str, ev: &StreamEvent) {
    let payload = match ev {
        StreamEvent::ToolCallProgress {
            tool,
            bytes,
            preview_path,
            preview_html: Some(html),
        } => json!({
            "session": sid,
            "path": preview_path.as_deref().unwrap_or("live-preview.html"),
            "html": html,
            "bytes": bytes,
            "tool": tool,
            "streaming": true,
        }),
        StreamEvent::ToolExecuted { tool, .. }
            if matches!(tool.as_str(), "write_file" | "create_file" | "write") =>
        {
            json!({
                "session": sid,
                "streaming": false,
            })
        }
        StreamEvent::Done { .. } | StreamEvent::Error { .. } => json!({
            "session": sid,
            "streaming": false,
        }),
        _ => return,
    };

    static DRAFT_QUEUE: OnceLock<DraftQueue> = OnceLock::new();
    let (pending, notify) = DRAFT_QUEUE.get_or_init(|| {
        let map: Arc<std::sync::Mutex<HashMap<String, Value>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let n = Arc::new(tokio::sync::Notify::new());
        let map_bg = Arc::clone(&map);
        let n_bg = Arc::clone(&n);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                loop {
                    n_bg.notified().await;
                    loop {
                        let batch: Vec<Value> = {
                            let mut g = map_bg.lock().unwrap_or_else(|e| e.into_inner());
                            if g.is_empty() {
                                break;
                            }
                            g.drain().map(|(_, v)| v).collect()
                        };
                        let url = format!("{}/api/draft", build_watch_upstream_base());
                        for item in batch {
                            let _ = build_watch_http_client()
                                .post(&url)
                                .timeout(Duration::from_millis(600))
                                .json(&item)
                                .send()
                                .await;
                        }
                    }
                }
            });
        }
        (map, n)
    });
    if let Ok(mut g) = pending.lock() {
        g.insert(sid.to_string(), payload);
    }
    notify.notify_one();
}

pub(crate) fn build_watch_server_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("MODESTY_BUILD_WATCH_DIR") {
        let p = PathBuf::from(dir.trim()).join("server.py");
        if p.is_file() {
            return Some(p);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let p = PathBuf::from(home).join("build-watch").join("server.py");
    p.is_file().then_some(p)
}

pub(crate) fn build_watch_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(800))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub(crate) async fn probe_build_watch(upstream: &str) -> (bool, Vec<Value>) {
    let url = format!("{upstream}/api/plugins");
    match build_watch_http_client().get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let plugins = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("plugins").cloned())
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            (true, plugins)
        }
        _ => (false, Vec::new()),
    }
}

pub(crate) fn load_custom_preview_panels(data_dir: &FsPath) -> Vec<PreviewPanelManifest> {
    let dir = data_dir.join("preview-panels");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(m) = serde_json::from_str::<PreviewPanelManifest>(&raw) {
                if !m.id.trim().is_empty() && !m.url.trim().is_empty() {
                    out.push(m);
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub(crate) async fn api_preview_panels(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let upstream = build_watch_upstream_base();
    let server_script = build_watch_server_path();
    let (bw_online, bw_plugins) = probe_build_watch(&upstream).await;

    let mut views: Vec<Value> = vec![
        json!({"id": "build", "title": "Build"}),
        json!({"id": "home", "title": "Home"}),
    ];
    for p in &bw_plugins {
        if !p.get("loaded").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        if let Some(vs) = p.get("views").and_then(|v| v.as_array()) {
            for v in vs {
                if let Some(vid) = v.get("id").and_then(|x| x.as_str()) {
                    let title = v.get("title").and_then(|x| x.as_str()).unwrap_or(vid);
                    views.push(json!({ "id": vid, "title": title }));
                }
            }
        }
    }

    let mut panels: Vec<Value> = Vec::new();
    if bw_online || server_script.is_some() {
        panels.push(json!({
            "id": "build-watch",
            "title": "Build Watch",
            "description": "Live Promarchus preview, diffs, rewind, 3D Command Deck, Model Lab, Fleet & VMs",
            "url": "/api/build-watch/",
            "online": bw_online,
            "can_start": server_script.is_some(),
            "auto_sync_session": true,
            "views": views,
            "plugins": bw_plugins,
        }));
    }
    for custom in load_custom_preview_panels(&rt.data_dir_path()) {
        panels.push(json!({
            "id": custom.id,
            "title": custom.title,
            "description": custom.description,
            "url": custom.url,
            "online": true,
            "can_start": false,
            "auto_sync_session": custom.auto_sync_session,
            "views": custom.views.into_iter().map(|v| json!({"id": v, "title": v})).collect::<Vec<_>>(),
        }));
    }

    Json(json!({
        "ok": true,
        "build_watch": {
            "online": bw_online,
            "can_start": server_script.is_some(),
            "url": "/api/build-watch/",
            "views": views,
        },
        "panels": panels,
    }))
}

pub(crate) fn build_watch_start_lock() -> &'static TokioMutex<()> {
    static LOCK: OnceLock<TokioMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| TokioMutex::new(()))
}

pub(crate) async fn api_build_watch_start(
    State(_rt): State<Arc<ModestyRuntime>>,
) -> impl IntoResponse {
    let _guard = build_watch_start_lock().lock().await;
    let upstream = build_watch_upstream_base();
    let (already_online, _) = probe_build_watch(&upstream).await;
    if already_online {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "online": true,
                "started": false,
                "url": "/api/build-watch/",
            })),
        )
            .into_response();
    }
    let Some(script) = build_watch_server_path() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": "Build Watch server.py not found at ~/build-watch/server.py",
            })),
        )
            .into_response();
    };
    let workdir = script
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let log_path = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join(".cache/build-watch/modesty-launch.log"))
        .unwrap_or_else(|_| std::env::temp_dir().join("build-watch-modesty.log"));
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    let mut cmd = tokio::process::Command::new(resolve_python_binary());
    cmd.arg(&script)
        .current_dir(&workdir)
        .env("BUILD_WATCH_SOURCE", "both")
        .stdin(std::process::Stdio::null());
    if let Some(f) = log_file {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(std::process::Stdio::from(f));
            cmd.stderr(std::process::Stdio::from(f2));
        }
    } else {
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
    }

    match cmd.spawn() {
        Ok(mut child) => {
            // Reap the spawned server.py process when it exits so no zombie leaks.
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            for _ in 0..14 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let (ok, _) = probe_build_watch(&upstream).await;
                if ok {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "online": true,
                            "started": true,
                            "url": "/api/build-watch/",
                        })),
                    )
                        .into_response();
                }
            }
            (
                StatusCode::ACCEPTED,
                Json(json!({
                    "ok": true,
                    "online": false,
                    "started": true,
                    "message": "Build Watch launched and is still warming up.",
                    "url": "/api/build-watch/",
                })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "ok": false,
                "error": format!("Failed to launch Build Watch: {e}"),
            })),
        )
            .into_response(),
    }
}

pub(crate) fn strip_token_from_query(raw_query: Option<&str>) -> String {
    let Some(q) = raw_query else {
        return String::new();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let key = pair.split('=').next().unwrap_or("");
            !key.eq_ignore_ascii_case("token")
        })
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

pub(crate) fn normalize_build_watch_rel_path(rel_path: &str) -> String {
    let mut segs: Vec<&str> = Vec::new();
    for raw in rel_path.split('/') {
        let seg = raw.trim();
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            segs.pop();
            continue;
        }
        segs.push(seg);
    }
    segs.join("/")
}

pub(crate) const BUILD_WATCH_MAX_BODY_BYTES: usize = 25 * 1024 * 1024;
// Trusted Build Watch app shell needs `allow-same-origin` so module scripts (`./web/app.js`),
// `fetch('/api/state')`, `localStorage`, and iOS `postMessage` work; untrusted user preview
// sub-documents (`view/*`, `rewind/*`) stay in a strict opaque-origin sandbox.
pub(crate) const BUILD_WATCH_SHELL_CSP: &str = "sandbox allow-scripts allow-forms allow-same-origin; default-src 'self' data: blob: 'unsafe-inline' 'unsafe-eval'; frame-ancestors 'self' file:";
pub(crate) const BUILD_WATCH_PREVIEW_CSP: &str = "sandbox allow-scripts allow-forms; default-src data: blob: 'unsafe-inline' 'unsafe-eval'; frame-ancestors 'self' file:";

pub(crate) fn is_build_watch_untrusted_preview(clean_rel: &str) -> bool {
    clean_rel.starts_with("view/") || clean_rel.starts_with("rewind/")
}

pub(crate) fn is_build_watch_active_markup(content_type: &str) -> bool {
    let lower = content_type.to_ascii_lowercase();
    lower.contains("text/html")
        || lower.contains("application/xhtml")
        || lower.contains("image/svg")
        || lower.contains("application/xml")
        || lower.contains("text/xml")
}

pub(crate) async fn proxy_build_watch_inner(
    method: Method,
    rel_path: &str,
    raw_query: Option<&str>,
    body_bytes: Bytes,
    content_type_in: Option<String>,
) -> axum::response::Response {
    let upstream = build_watch_upstream_base();
    let clean_rel = normalize_build_watch_rel_path(rel_path);
    let q_str = strip_token_from_query(raw_query);
    let target_url = if clean_rel.is_empty() {
        format!("{upstream}/{q_str}")
    } else {
        format!("{upstream}/{clean_rel}{q_str}")
    };

    let client = build_watch_http_client();
    let mut req = match method {
        Method::POST => client.post(&target_url),
        _ => client.get(&target_url),
    };
    if let Some(ct) = content_type_in {
        req = req.header(reqwest::header::CONTENT_TYPE, ct);
    }
    if !body_bytes.is_empty() {
        req = req.body(body_bytes);
    }

    match req.send().await {
        Ok(mut resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if resp
                .content_length()
                .is_some_and(|len| len as usize > BUILD_WATCH_MAX_BODY_BYTES)
            {
                return (
                    StatusCode::BAD_GATEWAY,
                    [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
                    "Build Watch upstream response exceeded 25 MiB limit",
                )
                    .into_response();
            }
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let mut buf: Vec<u8> = Vec::new();
            while let Ok(Some(chunk)) = resp.chunk().await {
                if buf.len().saturating_add(chunk.len()) > BUILD_WATCH_MAX_BODY_BYTES {
                    return (
                        StatusCode::BAD_GATEWAY,
                        [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
                        "Build Watch upstream response exceeded 25 MiB limit",
                    )
                        .into_response();
                }
                buf.extend_from_slice(&chunk);
            }
            let mut headers = HeaderMap::new();
            if let Ok(v) = HeaderValue::from_str(&ct) {
                headers.insert(header::CONTENT_TYPE, v);
            }
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            if is_build_watch_active_markup(&ct) {
                let csp = if is_build_watch_untrusted_preview(&clean_rel) {
                    BUILD_WATCH_PREVIEW_CSP
                } else {
                    BUILD_WATCH_SHELL_CSP
                };
                headers.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(csp),
                );
            }
            if clean_rel.starts_with("api/")
                || clean_rel.starts_with("p/")
                || clean_rel.starts_with("view/")
                || clean_rel.starts_with("rewind/")
            {
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            (status, headers, Bytes::from(buf)).into_response()
        }
        Err(_) => {
            if clean_rel.starts_with("api/") || clean_rel.starts_with("p/") {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
                    Json(json!({
                        "ok": false,
                        "offline": true,
                        "error": "Build Watch (:8777) is offline. Start it via POST /api/build-watch-start.",
                    })),
                )
                    .into_response()
            } else {
                let html = "<!doctype html><html><body style=\"background:#1b1b1f;color:#e9e6dd;font-family:sans-serif;padding:24px\"><h3>Build Watch is offline</h3><p>Click <b>Start Build Watch</b> in Modesty to launch <code>~/build-watch/server.py</code>.</p></body></html>";
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [
                        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                        (header::CONTENT_SECURITY_POLICY, BUILD_WATCH_SHELL_CSP),
                    ],
                    Html(html),
                )
                    .into_response()
            }
        }
    }
}

pub(crate) async fn api_build_watch_root_redirect(uri: axum::http::Uri) -> impl IntoResponse {
    let q_str = strip_token_from_query(uri.query());
    let loc = format!("/api/build-watch/{q_str}");
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&loc) {
        headers.insert(header::LOCATION, v);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    (StatusCode::TEMPORARY_REDIRECT, headers)
}

pub(crate) async fn api_build_watch_root_get(uri: axum::http::Uri) -> axum::response::Response {
    proxy_build_watch_inner(Method::GET, "", uri.query(), Bytes::new(), None).await
}

pub(crate) async fn api_build_watch_proxy_get(
    Path(rest): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    proxy_build_watch_inner(Method::GET, &rest, uri.query(), Bytes::new(), None).await
}

pub(crate) async fn api_build_watch_proxy_post(
    Path(rest): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    proxy_build_watch_inner(Method::POST, &rest, uri.query(), body, ct).await
}

pub(crate) async fn api_subagent_stream(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let sub = match rt.subscribe_subagent(&id).await {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let (detail, rx_opt) = sub;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    // Push initial snapshot immediately
    let snap = json!({
        "event": "snapshot",
        "subagent": detail.info,
        "events": detail.events,
        "messages": detail.messages,
        "live_reasoning": detail.live_reasoning,
        "live_content": detail.live_content,
    });
    let _ = tx.send(snap.to_string());

    if let Some(mut bcast) = rx_opt {
        let is_active = detail.info.status == "running" || detail.info.status == "paused";
        if is_active {
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = tx.closed() => break,
                        res = bcast.recv() => match res {
                            Ok(ev) => {
                                let is_done =
                                    matches!(ev, modesty_core::SubagentLiveEvent::Done { .. });
                                if let Ok(s) = serde_json::to_string(&ev) {
                                    if tx.send(s).is_err() {
                                        break;
                                    }
                                }
                                if is_done {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            });
        }
    }

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|data| {
            (
                Ok::<Event, Infallible>(Event::default().event("stream").data(data)),
                rx,
            )
        })
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse).into_response()
}

#[derive(Deserialize)]
pub(crate) struct JobControlBody {
    control: String,
}

#[derive(Deserialize, Default)]
pub(crate) struct JobStepDecisionBody {
    #[serde(default)]
    step_id: Option<String>,
}

pub(crate) async fn api_jobs_list(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let mut jobs = modesty_core::jobs::list_jobs(&jobs_store)?;
        jobs.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
        let health = modesty_core::jobs::scheduler_health(&jobs_store, 60_000).ok();
        let mut running = 0usize;
        let mut awaiting_approval = 0usize;
        let mut parked = 0usize;
        let mut blocked = 0usize;
        for j in &jobs {
            match j.status {
                modesty_core::jobs::JobStatus::Running
                | modesty_core::jobs::JobStatus::Pending
                | modesty_core::jobs::JobStatus::AwaitingHandoff
                | modesty_core::jobs::JobStatus::AwaitingVerification => running += 1,
                modesty_core::jobs::JobStatus::AwaitingApproval => awaiting_approval += 1,
                modesty_core::jobs::JobStatus::Paused
                | modesty_core::jobs::JobStatus::BudgetParked => parked += 1,
                modesty_core::jobs::JobStatus::Blocked
                | modesty_core::jobs::JobStatus::NeedsAttention => blocked += 1,
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>(json!({
            "ok": true,
            "jobs": jobs,
            "summary": {
                "total": jobs.len(),
                "running": running,
                "awaiting_approval": awaiting_approval,
                "parked": parked,
                "blocked": blocked,
            },
            "scheduler": health,
        }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_job_detail(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let limit = q
        .get("events_limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let state = jobs_store.get_state(&id)?;
        let reports = modesty_core::jobs::collect_reports(&jobs_store, &id).ok();
        let narrative = jobs_store.narrative_active(&id).unwrap_or_default();
        let mut events = jobs_store.events(&id).unwrap_or_default();
        if events.len() > limit {
            events = events.split_off(events.len() - limit);
        }
        Ok::<_, anyhow::Error>(json!({
            "ok": true,
            "state": state,
            "reports": reports,
            "narrative": narrative,
            "events": events,
        }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_job_control(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<JobControlBody>,
) -> impl IntoResponse {
    let Some(ctrl) = modesty_core::jobs::Control::parse(body.control.trim()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "control must be one of: run, pause, stop, kill" })),
        )
            .into_response();
    };
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let human = modesty_core::jobs::Actor::new(
            "gateway-operator",
            modesty_core::jobs::ActorRole::Human,
        );
        modesty_core::jobs::set_control(&jobs_store, &id, &human, ctrl)?;
        let state = jobs_store.get_state(&id)?;
        Ok::<_, anyhow::Error>(json!({ "ok": true, "control": ctrl.as_str(), "state": state }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_job_step_decision(
    rt: Arc<ModestyRuntime>,
    id: String,
    step_id: Option<String>,
    approve: bool,
) -> axum::response::Response {
    let jobs_store = rt.jobs.clone();
    match tokio::task::spawn_blocking(move || {
        let current = jobs_store.get_state(&id)?;
        let resolved_step = match step_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(s) => s,
            None => current
                .current_step
                .and_then(|idx| current.plan.steps.get(idx))
                .map(|sp| sp.id.clone())
                .ok_or_else(|| anyhow::anyhow!("job has no pending step to decide"))?,
        };
        let human = modesty_core::jobs::Actor::new(
            "gateway-operator",
            modesty_core::jobs::ActorRole::Human,
        );
        if approve {
            modesty_core::jobs::approve_step(&jobs_store, &id, &resolved_step, &human)?;
        } else {
            modesty_core::jobs::deny_step(&jobs_store, &id, &resolved_step, &human)?;
        }
        let state = jobs_store.get_state(&id)?;
        Ok::<_, anyhow::Error>(json!({
            "ok": true,
            "approved": approve,
            "step_id": resolved_step,
            "state": state,
        }))
    })
    .await
    {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_job_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<JobStepDecisionBody>>,
) -> impl IntoResponse {
    api_job_step_decision(rt, id, body.and_then(|b| b.0.step_id), true).await
}

pub(crate) async fn api_job_deny(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<JobStepDecisionBody>>,
) -> impl IntoResponse {
    api_job_step_decision(rt, id, body.and_then(|b| b.0.step_id), false).await
}

pub(crate) async fn api_checkpoints_list(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(session): Path<String>,
) -> impl IntoResponse {
    let rt_c = rt.clone();
    let sess_c = session.clone();
    match tokio::task::spawn_blocking(move || rt_c.list_checkpoints(&sess_c)).await {
        Ok(Ok(cps)) => (
            StatusCode::OK,
            Json(json!({ "session_id": session, "checkpoints": cps })),
        )
            .into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_checkpoint_restore(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((session, turn)): Path<(String, String)>,
) -> impl IntoResponse {
    let rt_c = rt.clone();
    match tokio::task::spawn_blocking(move || rt_c.restore_checkpoint(&session, &turn)).await {
        Ok(Ok(res)) => (StatusCode::OK, Json(json!(res))).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_ask_resolve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<AskResolveRequest>,
) -> impl IntoResponse {
    let resolved = rt.resolve_ask_user(&id, body.answer, body.selected).await;
    if resolved {
        (StatusCode::OK, Json(json!({ "ok": true, "id": id }))).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "ask request not found or already resolved" })),
        )
            .into_response()
    }
}

pub(crate) async fn api_todos_get(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(session): Path<String>,
) -> impl IntoResponse {
    match rt.get_session_todos(&session).await {
        Ok(items) => (
            StatusCode::OK,
            Json(json!({ "session_id": session, "items": items })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_file(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<HashMap<String, String>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    let Some(path) = q.get("path") else {
        return (StatusCode::BAD_REQUEST, "missing path").into_response();
    };
    let scope_hint = q.get("scope").map(|s| s.as_str());
    let session_hint = q.get("session_id").map(|s| s.as_str());
    serve_file(&rt, path, scope_hint, session_hint, &req_headers).await
}

pub(crate) async fn api_raw(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(rest): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    req_headers: HeaderMap,
) -> impl IntoResponse {
    let scope_hint = q.get("scope").map(|s| s.as_str());
    let session_hint = q.get("session_id").map(|s| s.as_str());
    serve_file(
        &rt,
        &format!("/{rest}"),
        scope_hint,
        session_hint,
        &req_headers,
    )
    .await
}

pub(crate) fn sanitize_content_disposition_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '"' | '\'' | '\\' | '/' | ';'))
        .take(180)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn is_hard_denied_file_path(path: &FsPath, data_dir: &FsPath) -> bool {
    // 1. Sensitive directories anywhere in path components (.ssh, .gnupg, .aws)
    for comp in path.components() {
        if let Component::Normal(os) = comp {
            let s = os.to_string_lossy();
            if s.eq_ignore_ascii_case(".ssh")
                || s.eq_ignore_ascii_case(".gnupg")
                || s.eq_ignore_ascii_case(".aws")
            {
                return true;
            }
        }
    }

    // 2. Sensitive filenames & database files anywhere
    if let Some(fname_os) = path.file_name() {
        let fname = fname_os.to_string_lossy().to_ascii_lowercase();
        if matches!(
            fname.as_str(),
            "master.key" | "vault.enc" | "gateway_token" | "apns_key.p8" | "apns.json"
        ) {
            return true;
        }
        if fname.ends_with(".db")
            || fname.ends_with(".db-wal")
            || fname.ends_with(".db-shm")
            || fname.ends_with(".sqlite")
            || fname.ends_with(".sqlite3")
            || fname.ends_with(".sqlite-wal")
            || fname.ends_with(".sqlite-shm")
        {
            return true;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            if ext_l == "db" || ext_l.starts_with("sqlite") {
                return true;
            }
        }
    }

    // 3. Explicit data_dir / ~/.modesty secret files
    let home_modesty = ModestyConfig::expand_path("~/.modesty");
    for base in [data_dir, home_modesty.as_path()] {
        for secret in [
            "master.key",
            "vault.enc",
            "gateway_token",
            "apns_key.p8",
            "apns.json",
        ] {
            let candidate = base.join(secret);
            if path == candidate {
                return true;
            }
            if let Ok(canon) = candidate.canonicalize() {
                if path == canon {
                    return true;
                }
            }
        }
    }

    // 4. Sensitive home dirs (~/.ssh, ~/.gnupg, ~/.aws)
    for sensitive in ["~/.ssh", "~/.gnupg", "~/.aws"] {
        let exp = ModestyConfig::expand_path(sensitive);
        if path.starts_with(&exp) {
            return true;
        }
        if let Ok(canon) = exp.canonicalize() {
            if path.starts_with(&canon) {
                return true;
            }
        }
    }

    false
}

pub(crate) fn is_path_inside_dir(target: &FsPath, dir: &FsPath) -> bool {
    if let Ok(canon_dir) = dir.canonicalize() {
        if target.starts_with(&canon_dir) {
            return true;
        }
    }
    target.starts_with(dir)
}

pub(crate) fn is_sandboxed_web_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "svg" | "js" | "mjs" | "xhtml" | "xml")
}

pub(crate) const FILE_SANDBOX_CSP: &str = "sandbox allow-scripts; default-src 'none'; img-src data: blob:; style-src 'unsafe-inline' data:; script-src 'unsafe-inline'; font-src data:";
pub(crate) const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

pub(crate) async fn serve_file(
    rt: &Arc<ModestyRuntime>,
    path: &str,
    scope_hint: Option<&str>,
    session_hint: Option<&str>,
    req_headers: &HeaderMap,
) -> axum::response::Response {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return (StatusCode::BAD_REQUEST, "invalid path").into_response();
    }
    // Reject explicit parent-directory traversal attempts immediately with 403
    if FsPath::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return (StatusCode::FORBIDDEN, "forbidden path").into_response();
    }

    let data_dir = rt.data_dir_path();
    let expanded = ModestyConfig::expand_path(trimmed);

    // Check hard denylist BEFORE canonicalize so probing secret paths always yields 403
    if is_hard_denied_file_path(&expanded, &data_dir) {
        return (StatusCode::FORBIDDEN, "forbidden path").into_response();
    }

    let resolved = match expanded.canonicalize() {
        Ok(p) => p,
        Err(_) => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };

    // Re-check hard denylist AFTER canonicalize (defeats symlink bypasses)
    if is_hard_denied_file_path(&resolved, &data_dir) {
        return (StatusCode::FORBIDDEN, "forbidden path").into_response();
    }

    // Strict allowlist containment: uploads dir OR active workspace / scope allowed_roots
    let uploads_dir = data_dir.join("uploads");
    let home_uploads = ModestyConfig::expand_path("~/.modesty/uploads");
    let in_uploads =
        is_path_inside_dir(&resolved, &uploads_dir) || is_path_inside_dir(&resolved, &home_uploads);

    // Derive active scope strictly server-side from session/runtime; never let a client-supplied
    // `?scope=` widen file access outside workspace roots or out of a compartmented session.
    let server_scope = rt.active_scope_name(session_hint).await;
    let active_scope = server_scope.clone();
    let client_scope_hint = scope_hint
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        .map(ToString::to_string);

    let scope_def = active_scope
        .as_deref()
        .and_then(|name| rt.scopes().get(name).cloned());

    if in_uploads {
        // Still respect explicit scope denied_subpaths if any match
        if let Some(ref sc) = scope_def {
            for denied_raw in &sc.denied_subpaths {
                let d = denied_raw.trim();
                if d.is_empty() {
                    continue;
                }
                let d_exp = ModestyConfig::expand_path(d);
                if (d_exp.is_absolute() && is_path_inside_dir(&resolved, &d_exp))
                    || resolved.ends_with(FsPath::new(d))
                {
                    return (StatusCode::FORBIDDEN, "denied by active scope").into_response();
                }
            }
        }
    } else {
        // Must satisfy server-derived scope path policy (and if caller passed a narrower
        // `?scope=`, satisfy that too without ever widening beyond server_scope/workspace).
        if rt
            .enforce_scope_path(active_scope.as_deref(), &resolved)
            .is_err()
        {
            return (StatusCode::FORBIDDEN, "forbidden by active scope").into_response();
        }
        if let Some(ref extra_scope) = client_scope_hint {
            if active_scope.as_deref() != Some(extra_scope.as_str())
                && rt.scopes().get(extra_scope.as_str()).is_some()
                && rt
                    .enforce_scope_path(Some(extra_scope.as_str()), &resolved)
                    .is_err()
            {
                return (StatusCode::FORBIDDEN, "forbidden by requested scope").into_response();
            }
        }
        // Must also be inside an allowed root: server scope's allowed_roots (if non-empty) OR workspace roots
        let scope_has_roots = scope_def
            .as_ref()
            .is_some_and(|sc| !sc.allowed_roots.is_empty());
        if !scope_has_roots {
            let mut workspace_roots: Vec<PathBuf> = Vec::new();
            if !rt.config.cwd.trim().is_empty() {
                workspace_roots.push(ModestyConfig::expand_path(&rt.config.cwd));
            }
            for ws in rt.effects.policy().allowed_workspaces {
                if !ws.trim().is_empty() {
                    workspace_roots.push(ModestyConfig::expand_path(&ws));
                }
            }
            let in_workspace = workspace_roots
                .iter()
                .any(|root| is_path_inside_dir(&resolved, root));
            if !in_workspace {
                return (
                    StatusCode::FORBIDDEN,
                    "path outside allowed workspace roots",
                )
                    .into_response();
            }
        }
    }

    let meta_path = resolved.clone();
    let meta = match tokio::task::spawn_blocking(move || std::fs::metadata(&meta_path)).await {
        Ok(Ok(m)) => m,
        _ => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };
    if !meta.is_file() {
        return (StatusCode::NOT_FOUND, "not a file").into_response();
    }
    let total: u64 = meta.len();

    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "xhtml" => "application/xhtml+xml; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "md" | "markdown" | "log" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if is_sandboxed_web_ext(&ext) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(FILE_SANDBOX_CSP),
        );
    }
    let safe_fname = sanitize_content_disposition_filename(
        &resolved.file_name().unwrap_or_default().to_string_lossy(),
    );
    let disp_kind = if ext == "xml" { "attachment" } else { "inline" };
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("{disp_kind}; filename=\"{safe_fname}\""))
            .unwrap_or_else(|_| HeaderValue::from_static(disp_kind)),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    let mut status = StatusCode::OK;
    let mut start: u64 = 0;
    let mut end: u64 = total;

    if let Some(range_hdr) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range_hdr.trim().strip_prefix("bytes=") {
            if total == 0 {
                headers.insert(header::CONTENT_RANGE, HeaderValue::from_static("bytes */0"));
                return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
            }
            let spec = spec.split(',').next().unwrap_or("").trim();
            let mut parts = spec.splitn(2, '-');
            let a = parts.next().unwrap_or("").trim();
            let b = parts.next().unwrap_or("").trim();
            let parsed = if a.is_empty() {
                b.parse::<u64>().ok().filter(|&n| n > 0).map(|n| {
                    let s = total.saturating_sub(n);
                    (s, total)
                })
            } else {
                a.parse::<u64>().ok().and_then(|s| {
                    if s >= total {
                        return None;
                    }
                    let e = if b.is_empty() {
                        total
                    } else {
                        b.parse::<u64>()
                            .ok()
                            .map(|x| x.saturating_add(1).min(total))?
                    };
                    if s < e {
                        Some((s, e))
                    } else {
                        None
                    }
                })
            };
            match parsed {
                Some((s, e)) => {
                    start = s;
                    end = e;
                    status = StatusCode::PARTIAL_CONTENT;
                }
                None => {
                    if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
                        headers.insert(header::CONTENT_RANGE, val);
                    }
                    return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
                }
            }
        }
    }

    let range_len = end.saturating_sub(start);
    if status == StatusCode::PARTIAL_CONTENT {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end - 1, total))
                .unwrap_or_else(|_| HeaderValue::from_static("bytes */*")),
        );
    }
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&range_len.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("0")),
    );

    if range_len == 0 {
        return (status, headers, Body::empty()).into_response();
    }

    // Stream ONLY the requested byte range in bounded 64 KiB chunks off the async executor
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let stream_path = resolved;
    tokio::task::spawn_blocking(move || {
        let mut file = match std::fs::File::open(&stream_path) {
            Ok(f) => f,
            Err(e) => {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        };
        if start > 0 {
            if let Err(e) = file.seek(SeekFrom::Start(start)) {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        }
        let mut remaining = range_len;
        let mut buf = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            match file.read(&mut buf[..to_read]) {
                Ok(0) => break,
                Ok(n) => {
                    remaining -= n as u64;
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });

    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    (status, headers, Body::from_stream(body_stream)).into_response()
}
