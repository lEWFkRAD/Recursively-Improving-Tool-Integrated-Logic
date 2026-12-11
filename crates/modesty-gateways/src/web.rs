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

#[derive(Debug, Deserialize)]
pub(crate) struct UploadedFile {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) mime: String,
    /// Base64-encoded bytes or a `data:<mime>;base64,...` data URL.
    pub(crate) data: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChatRequest {
    pub(crate) session_id: Option<String>,
    pub(crate) message: String,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) thinking_level: Option<String>,
    #[serde(default)]
    pub(crate) scope: Option<String>,
    #[serde(default)]
    pub(crate) origin: Option<String>,
    #[serde(default)]
    pub(crate) images: Vec<String>,
    #[serde(default)]
    pub(crate) files: Vec<UploadedFile>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DecideRequest {
    pub(crate) approve: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FeedbackRequest {
    pub(crate) session_id: String,
    pub(crate) feedback: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WebhookRequest {
    pub(crate) message: String,
    pub(crate) session_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct CreateSessionReq {
    #[serde(default)]
    pub(crate) origin: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SessionCreated {
    pub(crate) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<String>,
}

pub(crate) fn extract_session_origin(
    body_origin: Option<&str>,
    headers: &HeaderMap,
) -> Option<String> {
    if let Some(origin) = normalize_session_origin(body_origin) {
        return Some(origin);
    }
    let header_val = headers
        .get("x-modesty-client")
        .and_then(|v| v.to_str().ok());
    normalize_session_origin(header_val)
}

pub(crate) const PWA_ICON_PNG: &[u8] = include_bytes!("../../../desktop/icon.png");
pub(crate) const PWA_ICON_DARK_PNG: &[u8] = include_bytes!("../../../desktop/icon-dark.png");
pub(crate) const PWA_ICON_LIGHT_PNG: &[u8] = include_bytes!("../../../desktop/icon-light.png");
pub(crate) const OBSIDIAN_HOLOGRAM_JS: &str =
    include_str!("../../../desktop/renderer/modules/obsidian-mouse-hologram.js");
pub(crate) const PWA_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#1b1b1f"/><rect x="6" y="6" width="52" height="52" rx="10" fill="#26262a" stroke="#ff6556" stroke-width="2"/><path d="M18 44V20h6l8 12 8-12h6v24h-6V30l-8 11-8-11v14z" fill="#e9e6dd"/><circle cx="50" cy="14" r="3" fill="#3fbdb6"/></svg>"##;

pub(crate) const PWA_MANIFEST_JSON: &str = r##"{
  "name": "Modesty",
  "short_name": "Modesty",
  "description": "Local Sovereign AI Agent Harness on Onyx-Linux",
  "start_url": "./",
  "scope": "./",
  "display": "standalone",
  "orientation": "portrait-primary",
  "background_color": "#0a0f1a",
  "theme_color": "#0a0f1a",
  "icons": [
    { "src": "./icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any maskable" },
    { "src": "./icon.svg", "sizes": "any", "type": "image/svg+xml" }
  ]
}"##;

pub(crate) const PWA_SW_JS: &str = r##"
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (
    url.origin !== self.location.origin ||
    e.request.method !== 'GET' ||
    url.pathname.includes('/api/') ||
    url.pathname.includes('/v1/') ||
    e.request.headers.has('range')
  ) {
    return;
  }
  e.respondWith(
    fetch(e.request).catch(() => {
      if (e.request.mode === 'navigate') {
        return new Response(
          '<!DOCTYPE html><meta charset="utf-8"><title>Modesty Offline</title><body style="background:#0a0f1a;color:#f1f5fb;font-family:sans-serif;padding:24px"><h3>Modesty gateway is unreachable</h3><p>Check your connection and reload when back online.</p></body>',
          { status: 503, statusText: 'Service Unavailable', headers: { 'Content-Type': 'text/html; charset=utf-8' } }
        );
      }
      return new Response('Offline', {
        status: 503,
        statusText: 'Service Unavailable',
        headers: { 'Content-Type': 'text/plain; charset=utf-8' }
      });
    })
  );
});
"##;

pub(crate) async fn root() -> Html<&'static str> {
    Html(WEB_UI_HTML)
}

pub(crate) async fn api_manifest() -> impl axum::response::IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/manifest+json; charset=utf-8",
        )],
        PWA_MANIFEST_JSON,
    )
}

pub(crate) async fn api_icon_png() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_PNG,
    )
}

pub(crate) async fn api_icon_dark_png() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_DARK_PNG,
    )
}

pub(crate) async fn api_icon_light_png() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_LIGHT_PNG,
    )
}

pub(crate) async fn api_icon_svg() -> impl axum::response::IntoResponse {
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "image/svg+xml; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_SVG,
    )
}

pub(crate) async fn api_obsidian_hologram_js() -> impl axum::response::IntoResponse {
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        OBSIDIAN_HOLOGRAM_JS,
    )
}

pub(crate) async fn api_sw_js() -> impl axum::response::IntoResponse {
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        PWA_SW_JS,
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct VoiceSttReq {
    /// Base64-encoded audio or `data:audio/...;base64,...` data URL.
    audio: String,
    #[serde(default)]
    mime: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct VoiceTtsReq {
    text: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
}

pub(crate) fn voice_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(18))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Strictly validate and normalize an audio MIME type (stripping codec parameters)
/// to prevent multipart header injection and ensure WebM is classified before Opus/Ogg.
pub(crate) fn sanitize_audio_mime(raw: &str) -> Option<(&'static str, &'static str)> {
    if raw.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return None;
    }
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/webm" => Some(("audio/webm", "webm")),
        "audio/ogg" => Some(("audio/ogg", "ogg")),
        "audio/wav" | "audio/x-wav" => Some(("audio/wav", "wav")),
        "audio/mpeg" => Some(("audio/mpeg", "mp3")),
        "audio/mp4" | "audio/m4a" => Some(("audio/mp4", "m4a")),
        "audio/flac" => Some(("audio/flac", "flac")),
        _ => None,
    }
}

pub(crate) fn normalize_voice_endpoint(raw: &str, default_suffix: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.ends_with(default_suffix) {
        Some(trimmed.to_string())
    } else if let Some(after_scheme) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    {
        if after_scheme.contains('/') {
            Some(trimmed.to_string())
        } else {
            Some(format!("{trimmed}{default_suffix}"))
        }
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn resolve_voice_targets(
    primary_env: &str,
    fallback_env: &str,
    default_url: &str,
    suffix: &str,
) -> Vec<(&'static str, String)> {
    let mut targets = Vec::new();
    let primary = std::env::var(primary_env)
        .ok()
        .and_then(|v| normalize_voice_endpoint(&v, suffix))
        .unwrap_or_else(|| default_url.to_string());
    targets.push(("local-voice", primary));
    if let Ok(extra) = std::env::var(fallback_env) {
        for part in extra.split(',') {
            if let Some(url) = normalize_voice_endpoint(part, suffix) {
                if !targets.iter().any(|(_, existing)| existing == &url) {
                    targets.push(("fallback-voice", url));
                }
            }
        }
    }
    targets
}

pub(crate) fn build_multipart_audio(
    boundary: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 256);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

pub(crate) async fn api_voice_stt(Json(req): Json<VoiceSttReq>) -> Json<Value> {
    let Some((mime_from_url, bytes)) = decode_upload_b64(&req.audio) else {
        return Json(json!({ "ok": false, "error": "invalid audio base64" }));
    };
    if bytes.is_empty() {
        return Json(json!({ "ok": false, "error": "empty audio recording" }));
    }
    let raw_mime = req
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(mime_from_url)
        .unwrap_or_else(|| "audio/webm".to_string());
    let Some((clean_mime, ext)) = sanitize_audio_mime(&raw_mime) else {
        return Json(json!({
            "ok": false,
            "error": "unsupported audio mime type (allowed: audio/wav, audio/webm, audio/ogg, audio/mpeg, audio/mp4, audio/m4a, audio/flac, audio/x-wav)"
        }));
    };
    let filename = format!("voice.{ext}");
    let boundary = format!(
        "----ModestyBoundary{}",
        &uuid::Uuid::new_v4().to_string()[..12]
    );
    let multipart_body = build_multipart_audio(&boundary, &filename, clean_mime, &bytes);
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let targets = resolve_voice_targets(
        "MODESTY_STT_URL",
        "MODESTY_STT_FALLBACK_URL",
        "http://127.0.0.1:8090/stt",
        "/stt",
    );
    let client = voice_http();
    let safe_lang = req.language.as_deref().map(str::trim).filter(|s| {
        !s.is_empty()
            && s.len() <= 16
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    });

    let mut last_err = String::from("no STT backend reachable");
    for (label, url) in targets {
        let mut req_builder = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, &content_type)
            .body(multipart_body.clone());
        if let Some(lang) = safe_lang {
            req_builder = req_builder.query(&[("language", lang)]);
        }
        match req_builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(v) = resp.json::<Value>().await {
                    let text = v
                        .get("text")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    return Json(json!({
                        "ok": true,
                        "text": text,
                        "backend": label,
                        "language": v.get("language").and_then(|x| x.as_str()),
                    }));
                }
            }
            Ok(resp) => {
                last_err = format!("{label} HTTP {}", resp.status());
            }
            Err(e) => {
                last_err = format!("{label}: {e}");
            }
        }
    }

    Json(json!({ "ok": false, "error": last_err }))
}

pub(crate) fn strip_markdown_for_tts(raw: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let cleaned = t
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim_start_matches('-')
            .trim_start_matches('*')
            .replace("**", "")
            .replace('`', "");
        if !cleaned.trim().is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(cleaned.trim());
        }
        if out.len() > 1200 {
            break;
        }
    }
    out
}

pub(crate) async fn api_voice_tts(
    Json(req): Json<VoiceTtsReq>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let spoken = strip_markdown_for_tts(&req.text);
    if spoken.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty text".to_string()));
    }
    let payload = json!({
        "text": spoken,
        "input": spoken,
        "voice": req.voice.unwrap_or_else(|| "af_heart".to_string()),
        "speed": req.speed.unwrap_or(1.0).clamp(0.7, 1.4),
        "apply_eq": true,
    });
    let targets = resolve_voice_targets(
        "MODESTY_TTS_URL",
        "MODESTY_TTS_FALLBACK_URL",
        "http://127.0.0.1:8880/tts",
        "/tts",
    );
    let client = voice_http();

    for (_, url) in targets {
        if let Ok(resp) = client
            .post(&url)
            .timeout(Duration::from_secs(90))
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(wav) = resp.bytes().await {
                    if !wav.is_empty() {
                        return axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header(axum::http::header::CONTENT_TYPE, "audio/wav")
                            .header(axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                            .body(Body::from(wav))
                            .map_err(|e| {
                                (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    format!("failed to build TTS response: {e}"),
                                )
                            });
                    }
                }
            }
        }
    }
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        "local TTS unavailable (use browser speech fallback)".to_string(),
    ))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SessionQuery {
    pub(crate) q: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AutoApproveReq {
    pub(crate) enabled: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SecretSetReq {
    pub(crate) scope: String,
    pub(crate) name: String,
    pub(crate) value: String,
}

/// Process-global start time for uptime reporting.
pub(crate) static GATEWAY_START: OnceLock<std::time::Instant> = OnceLock::new();

pub(crate) fn gateway_start() -> std::time::Instant {
    *GATEWAY_START.get_or_init(std::time::Instant::now)
}

/// Read this process's RSS and swap from /proc/self/status (MiB).
/// Returns (rss_mib, swap_mib); (0.0, 0.0) when /proc is unavailable.
#[cfg(not(windows))]
pub(crate) fn read_process_memory_mib() -> (f64, f64) {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return (0.0, 0.0);
    };
    let mut rss_kb = 0.0f64;
    let mut swap_kb = 0.0f64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
        } else if let Some(rest) = line.strip_prefix("VmSwap:") {
            swap_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
        }
    }
    (rss_kb / 1024.0, swap_kb / 1024.0)
}

/// System-wide swap and memory from /proc/meminfo (MiB).
/// Returns (swap_total_mib, swap_free_mib, mem_total_mib, mem_available_mib).
#[cfg(not(windows))]
pub(crate) fn read_system_memory_mib() -> (f64, f64, f64, f64) {
    let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    let mut swap_total = 0.0f64;
    let mut swap_free = 0.0f64;
    let mut mem_total = 0.0f64;
    let mut mem_avail = 0.0f64;
    for line in meminfo.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val_kb: f64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        match key {
            "SwapTotal:" => swap_total = val_kb / 1024.0,
            "SwapFree:" => swap_free = val_kb / 1024.0,
            "MemTotal:" => mem_total = val_kb / 1024.0,
            "MemAvailable:" => mem_avail = val_kb / 1024.0,
            _ => {}
        }
    }
    (swap_total, swap_free, mem_total, mem_avail)
}

/// Minimal kernel32 bindings for the Windows memory stats below; avoids a
/// windows-sys dependency for three calls.
#[cfg(windows)]
mod win_mem {
    #[repr(C)]
    #[derive(Default)]
    pub struct ProcessMemoryCounters {
        pub cb: u32,
        pub page_fault_count: u32,
        pub peak_working_set_size: usize,
        pub working_set_size: usize,
        pub quota_peak_paged_pool_usage: usize,
        pub quota_paged_pool_usage: usize,
        pub quota_peak_non_paged_pool_usage: usize,
        pub quota_non_paged_pool_usage: usize,
        pub pagefile_usage: usize,
        pub peak_pagefile_usage: usize,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct MemoryStatusEx {
        pub length: u32,
        pub memory_load: u32,
        pub total_phys: u64,
        pub avail_phys: u64,
        pub total_page_file: u64,
        pub avail_page_file: u64,
        pub total_virtual: u64,
        pub avail_virtual: u64,
        pub avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> isize;
        // psapi's GetProcessMemoryInfo, exported from kernel32 since Windows 7.
        pub fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
        pub fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    /// SYSTEM_PAGEFILE_INFORMATION header (sizes in pages); the page file
    /// name (a UNICODE_STRING) follows and is not needed here.
    #[repr(C)]
    pub struct PageFileInfo {
        pub next_entry_offset: u32,
        pub total_size: u32,
        pub total_in_use: u32,
        pub peak_usage: u32,
    }

    pub const SYSTEM_PAGEFILE_INFORMATION: u32 = 18;
    /// Page size on every Windows target Rust supports (x86, x64, ARM64).
    pub const PAGE_SIZE: u64 = 4096;

    #[link(name = "ntdll")]
    extern "system" {
        pub fn NtQuerySystemInformation(
            class: u32,
            buffer: *mut std::ffi::c_void,
            length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    /// (total_bytes, in_use_bytes) summed across all page files, or None
    /// if the query fails. No page file yields Some((0, 0)).
    pub fn page_file_usage() -> Option<(u64, u64)> {
        // u64 backing keeps the entries 8-byte aligned.
        let mut buf = vec![0u64; 512];
        let mut needed = 0u32;
        for _ in 0..4 {
            let len = (buf.len() * 8) as u32;
            // SAFETY: buf is a writable, aligned buffer of `len` bytes.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PAGEFILE_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    len,
                    &mut needed,
                )
            };
            if status == 0 {
                let bytes = (needed as usize).min(len as usize);
                let base = buf.as_ptr().cast::<u8>();
                let (mut total, mut in_use, mut offset) = (0u64, 0u64, 0usize);
                while offset + std::mem::size_of::<PageFileInfo>() <= bytes {
                    // SAFETY: the header lies inside the bytes the kernel
                    // filled; entries are 8-byte aligned by the kernel.
                    let entry = unsafe { &*base.add(offset).cast::<PageFileInfo>() };
                    total += u64::from(entry.total_size) * PAGE_SIZE;
                    in_use += u64::from(entry.total_in_use) * PAGE_SIZE;
                    if entry.next_entry_offset == 0 {
                        break;
                    }
                    offset += entry.next_entry_offset as usize;
                }
                return Some((total, in_use));
            }
            // STATUS_INFO_LENGTH_MISMATCH: grow and retry.
            const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
            if status != STATUS_INFO_LENGTH_MISMATCH {
                return None;
            }
            buf.resize(buf.len().max(needed as usize / 8 + 1) * 2, 0);
        }
        None
    }
}

#[cfg(windows)]
pub(crate) const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Windows: RSS is the working set. Windows has no per-process
/// "swapped out" figure like Linux's VmSwap, so swap is reported as 0.0.
/// Returns (0.0, 0.0) if the call fails.
#[cfg(windows)]
pub(crate) fn read_process_memory_mib() -> (f64, f64) {
    let mut pmc = win_mem::ProcessMemoryCounters {
        cb: std::mem::size_of::<win_mem::ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no
    // closing; pmc is a correctly sized, writable PROCESS_MEMORY_COUNTERS.
    let ok =
        unsafe { win_mem::K32GetProcessMemoryInfo(win_mem::GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok == 0 {
        return (0.0, 0.0);
    }
    (pmc.working_set_size as f64 / BYTES_PER_MIB, 0.0)
}

/// Windows: physical memory from GlobalMemoryStatusEx; "swap" is the page
/// file(s), size and usage from NtQuerySystemInformation. If that query
/// fails, swap falls back to commit limit minus RAM (total) and commit
/// headroom minus available RAM (free), which understates free space.
#[cfg(windows)]
pub(crate) fn read_system_memory_mib() -> (f64, f64, f64, f64) {
    let mut ms = win_mem::MemoryStatusEx {
        length: std::mem::size_of::<win_mem::MemoryStatusEx>() as u32,
        ..Default::default()
    };
    // SAFETY: ms is a MEMORYSTATUSEX with dwLength set, as the API requires.
    if unsafe { win_mem::GlobalMemoryStatusEx(&mut ms) } == 0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let (swap_total, swap_free) = match win_mem::page_file_usage() {
        Some((total, in_use)) => (total, total.saturating_sub(in_use)),
        None => {
            let total = ms.total_page_file.saturating_sub(ms.total_phys);
            let free = ms.avail_page_file.saturating_sub(ms.avail_phys).min(total);
            (total, free)
        }
    };
    (
        swap_total as f64 / BYTES_PER_MIB,
        swap_free as f64 / BYTES_PER_MIB,
        ms.total_phys as f64 / BYTES_PER_MIB,
        ms.avail_phys as f64 / BYTES_PER_MIB,
    )
}

pub(crate) async fn api_health(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let basalt = rt.basalt.fetch_status().await;
    let hindsight = rt.hindsight.status().await;
    let pending = rt.effects.pending_count();
    let plugins = rt.plugins.lock().await.tool_count();
    let open_sentinels = rt
        .list_sentinel_cases(Some("open"))
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let auto_approve = rt.effects.is_auto_approve();
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let harness_mode = rt.active_harness_mode().await;
    let active_sessions = rt.active_session_ids();
    let goal = rt.load_goal();

    let g = gw_state().lock().await;
    let telegram_running = g.telegram.as_ref().is_some_and(|h| !h.is_finished());
    let discord_running = g.discord.as_ref().is_some_and(|h| !h.is_finished());
    let telegram_username = g.telegram_username.clone();
    let telegram_error = g.telegram_error.clone();
    drop(g);

    let (rss_mib, process_swap_mib) = read_process_memory_mib();
    let (swap_total_mib, swap_free_mib, mem_total_mib, mem_available_mib) =
        read_system_memory_mib();

    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let git_rev = read_git_short_rev(&repo_dir);
    let build_git_sha = env!("MODESTY_BUILD_GIT_SHA");
    let build_commit_at = env!("MODESTY_BUILD_COMMIT_AT");
    let build_in_sync = git_rev.is_empty()
        || git_rev == "unknown"
        || git_rev == build_git_sha;

    let uptime_secs = gateway_start().elapsed().as_secs();

    let basalt_ok = basalt.reachable && basalt.loaded;
    let status = if basalt_ok && hindsight.healthy {
        "healthy"
    } else if basalt.reachable {
        "degraded"
    } else {
        "down"
    };

    Json(json!({
        "ok": basalt.reachable,
        "status": status,
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "uptime_secs": uptime_secs,
        "git_rev": git_rev,
        "build_git_sha": build_git_sha,
        "build_commit_at": build_commit_at,
        "build_in_sync": build_in_sync,
        "active_sessions": active_sessions,
        "basalt": {
            "reachable": basalt.reachable,
            "telemetry": basalt.telemetry,
            "loaded": basalt.loaded,
            "model": basalt.model,
            "ctx": basalt.ctx,
            "vram_used_mib": basalt.vram_used_mib,
            "vram_total_mib": basalt.vram_total_mib,
            "temp_c": basalt.temp_c,
        },
        "firm_config_active": rt.config.firm_config_active,
        "hindsight": {
            "healthy": hindsight.healthy,
            "bank": hindsight.bank,
            "shared_bank": hindsight.shared_bank,
            "database": hindsight.database,
            "auto_retain": hindsight.auto_retain,
        },
        "telegram": {
            "running": telegram_running,
            "username": telegram_username,
            "last_error": telegram_error,
        },
        "discord": {
            "running": discord_running,
        },
        "model": active_model,
        "thinking_level": thinking_level,
        "harness_mode": harness_mode,
        "auto_approve": auto_approve,
        "pending_approvals": pending,
        "open_sentinel_cases": open_sentinels,
        "plugins": plugins,
        "goal": goal,
        "memory": {
            "process_rss_mib": rss_mib,
            "process_swap_mib": process_swap_mib,
            "system_swap_total_mib": swap_total_mib,
            "system_swap_free_mib": swap_free_mib,
            "system_mem_total_mib": mem_total_mib,
            "system_mem_available_mib": mem_available_mib,
        },
    }))
}

/// Percent-encode a query value for the pairing payload.
pub(crate) fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// The pairing offer of this gateway: (public url, token, name,
/// payload). The phone app pairs from the payload, carried by the QR
/// code the desktop GUI shows. The URL and name are operator-set in
/// <data_dir>/pairing_url and <data_dir>/pairing_name; without a
/// pairing_url this gateway is not pairable and the routes say so.
pub(crate) fn pairing_offer(data_dir: &FsPath) -> Option<(String, String, String, String)> {
    let raw = std::fs::read_to_string(data_dir.join("pairing_url")).ok()?;
    let url = raw.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        return None;
    }
    let token = load_gateway_token(data_dir)?;
    let name = std::fs::read_to_string(data_dir.join("pairing_name"))
        .map(|t| t.trim().to_string())
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Modesty".to_string());
    let payload = format!(
        "modesty://pair?url={}&token={}&name={}",
        pct_encode(&url),
        pct_encode(&token),
        pct_encode(&name)
    );
    Some((url, token, name, payload))
}

pub(crate) async fn api_pairing(State(rt): State<Arc<ModestyRuntime>>) -> axum::response::Response {
    use axum::response::IntoResponse;
    match pairing_offer(&rt.data_dir_path()) {
        Some((url, token, name, payload)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true, "url": url, "token": token, "name": name, "payload": payload
            })),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "error": "pairing is not configured on this gateway (no pairing_url in the data dir)"
            })),
        )
            .into_response(),
    }
}

pub(crate) async fn api_pairing_svg(
    State(rt): State<Arc<ModestyRuntime>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some((_, _, _, payload)) = pairing_offer(&rt.data_dir_path()) else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            "pairing is not configured on this gateway",
        )
            .into_response();
    };
    let code = match qrcode::QrCode::new(payload.as_bytes()) {
        Ok(c) => c,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CACHE_CONTROL, "no-store")],
                "could not build the pairing code",
            )
                .into_response()
        }
    };
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(264, 264)
        .dark_color(qrcode::render::svg::Color("#0A0F1C"))
        .light_color(qrcode::render::svg::Color("#FFFFFF"))
        .build();
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        svg,
    )
        .into_response()
}

pub(crate) async fn api_personas() -> Json<Value> {
    let personas: Vec<Value> = modesty_core::personas::BUILTIN_PERSONAS
        .iter()
        .map(|p| json!({"name": p.name, "description": p.description}))
        .collect();
    Json(json!({"personas": personas}))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ModelSelectReq {
    model: Option<String>,
    thinking_level: Option<String>,
}

#[derive(Deserialize, Default)]
pub(crate) struct ModelsQuery {
    #[serde(default)]
    all: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct FavoriteModelReq {
    model: String,
    #[serde(default)]
    favorite: Option<bool>,
}

pub(crate) async fn api_models(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(query): Query<ModelsQuery>,
) -> Json<Value> {
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let search_q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let want_all = matches!(
        query
            .all
            .as_deref()
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes")
    ) || search_q.is_some();
    let models = if want_all {
        rt.list_catalog_models(search_q).await
    } else {
        rt.list_models().await
    };
    let favorite_models = rt.favorite_models();
    let routers = rt.basalt.router_status();
    let thinking_levels: Vec<&'static str> =
        ThinkingLevel::ALL.iter().map(|l| l.as_str()).collect();
    Json(json!({
        "active_model": active_model,
        "thinking_level": thinking_level,
        "thinking_levels": thinking_levels,
        "routers": routers,
        "favorite_models": favorite_models,
        "models": models,
    }))
}

pub(crate) async fn api_toggle_favorite_model(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<FavoriteModelReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let m = req.model.trim();
    if m.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "model id required".to_string()));
    }
    match rt.toggle_favorite_model(m, req.favorite) {
        Ok((is_fav, favorite_models)) => Ok(Json(json!({
            "ok": true,
            "model": m,
            "favorite": is_fav,
            "favorite_models": favorite_models,
        }))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

pub(crate) async fn api_set_model(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<ModelSelectReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = ModestyConfig::load(Some(&rt.config.config_file_path()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    if let Some(m) = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(err) = rt.basalt.validate_model_route(m) {
            return Err((StatusCode::BAD_REQUEST, err));
        }
        rt.set_model(m).await;
        cfg.model = m.to_string();
    } else {
        cfg.model = rt.active_model().await;
    }
    if let Some(raw_level) = req.thinking_level.as_deref() {
        let level = ThinkingLevel::parse_str(raw_level).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid thinking_level '{raw_level}': use off, low, medium, high, or max"),
            )
        })?;
        rt.set_thinking_level(level).await;
        cfg.thinking_level = level;
    } else {
        cfg.thinking_level = rt.active_thinking_level().await;
    }
    let _ = cfg.save_to(&rt.config.config_file_path());
    Ok(Json(json!({
        "ok": true,
        "active_model": rt.active_model().await,
        "thinking_level": rt.active_thinking_level().await,
    })))
}

pub(crate) async fn api_status(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let basalt: BasaltStatus = rt.basalt.fetch_status().await;
    let pending = rt.effects.pending_count();
    let plugins = rt.plugins.lock().await.tool_count();
    let auto_approve = rt.effects.is_auto_approve();
    let active_model = rt.active_model().await;
    let thinking_level = rt.active_thinking_level().await;
    let sid_opt = q
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let active_scope = rt.active_scope_name(sid_opt).await;
    let open_sentinel_cases = rt
        .list_sentinel_cases(Some("open"))
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let session_message_count = match sid_opt {
        Some(sid) => rt.sessions.get_session_message_count(sid).await.ok(),
        None => None,
    };
    let subagent_summary = rt.subagent_summary(None).await;
    Json(json!({
        "basalt": basalt,
        "active_model": active_model,
        "thinking_level": thinking_level,
        "active_scope": active_scope,
        "pending_approvals": pending,
        "open_sentinel_cases": open_sentinel_cases,
        "plugins": plugins,
        "auto_approve": auto_approve,
        "persona": rt.config.persona,
        "session_message_count": session_message_count,
        "active_subagents": subagent_summary.running + subagent_summary.paused,
        "subagents": subagent_summary,
    }))
}

pub(crate) async fn api_senses(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let sid_opt = q
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let active_scope = rt.active_scope_name(sid_opt).await;
    let chrono_cfg = rt.senses.chrono_config();
    let proprio_cfg = rt.senses.proprio_config();
    let snapshot = rt
        .live_body_snapshot(sid_opt, active_scope.as_deref())
        .await;
    let ctx_tokens = match sid_opt {
        Some(sid) => rt
            .sessions
            .get_messages(sid)
            .await
            .map(|msgs| modesty_core::history::estimate_messages_tokens(&msgs))
            .unwrap_or(0),
        None => 0,
    };
    let summary_text = modesty_core::senses::proprioception::render_body_state(
        &snapshot,
        ctx_tokens,
        &proprio_cfg,
        false,
    );
    Json(json!({
        "chronoception": chrono_cfg,
        "proprioception": proprio_cfg,
        "snapshot": snapshot,
        "summary": summary_text,
    }))
}

/// Nous Portal usage snapshot, served read-only. The snapshot is collected
/// on the Hermes seat (Omarchy) by `nous_usage_snapshot.py`, which fetches
/// the account through Hermes's own portal client and aggregates the local
/// Hermes state.db; it pushes a stats-only JSON (no credentials) to
/// ~/.modesty/nous_usage.json. The gateway never holds the Nous credential:
/// Nous refresh tokens are single-use, so only Hermes may refresh them.
/// A missing or unreadable snapshot degrades to `available: false`.
pub(crate) fn nous_usage_response(text: Option<&str>, now: i64) -> Value {
    let Some(text) = text else {
        return json!({"available": false, "reason": "no Nous usage snapshot yet"});
    };
    match serde_json::from_str::<Value>(text) {
        Ok(mut snap) => {
            let fetched = snap.get("fetched_at").and_then(Value::as_i64).unwrap_or(0);
            let age = now.saturating_sub(fetched).max(0);
            if let Some(obj) = snap.as_object_mut() {
                obj.insert("age_seconds".to_string(), json!(age));
                obj.insert("stale".to_string(), json!(age > 3600));
            }
            snap
        }
        Err(e) => json!({"available": false, "reason": format!("snapshot unreadable: {e}")}),
    }
}

pub(crate) async fn api_nous_usage() -> Json<Value> {
    let path = std::env::var("MODESTY_NOUS_USAGE_FILE").unwrap_or_else(|_| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/.modesty/nous_usage.json")
    });
    let text = std::fs::read_to_string(&path).ok();
    Json(nous_usage_response(
        text.as_deref(),
        chrono::Utc::now().timestamp(),
    ))
}
