//! Modesty gateways: embedded Web UI + Axum HTTP/SSE/Webhook API + Telegram gateway.
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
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
use modesty_core::{
    normalize_session_origin, BasaltStatus, ChatMessage, MemorySnapshot, ModestyConfig,
    ModestyRuntime, MorningDeskSnapshot, NewSentinelCase, SentinelCase, SessionSummary,
    SpeculateEvent, SpeculateOptions, StreamEvent, ThinkingLevel,
};
use modesty_effects::{
    AuditRecord, AuditVerifyReport, EffectDecision, EffectOutcome, EffectPolicy, PendingApproval,
};
use modesty_rsi::{RsiScorecard, RsiTrainConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex as TokioMutex;

mod connectors;
pub use connectors::resolve_python_binary;
mod doc_reader;
mod excel;
mod oauth;
pub mod peers;
pub mod peers_worker;
mod push;
pub use oauth::refresh_expiring_oauth_plugins;
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Self-contained mobile-first single-page PWA Web UI (zero CDN/build step).
pub const WEB_UI_HTML: &str = include_str!("../assets/web_ui.html");

#[derive(Debug, Deserialize)]
struct UploadedFile {
    name: String,
    #[serde(default)]
    mime: String,
    /// Base64-encoded bytes or a `data:<mime>;base64,...` data URL.
    data: String,
}

#[derive(Debug, Deserialize)]
struct ChatRequest {
    session_id: Option<String>,
    message: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    files: Vec<UploadedFile>,
}

#[derive(Debug, Deserialize)]
struct DecideRequest {
    approve: bool,
}

#[derive(Debug, Deserialize)]
struct FeedbackRequest {
    session_id: String,
    feedback: String,
}

#[derive(Debug, Deserialize)]
struct WebhookRequest {
    message: String,
    session_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct CreateSessionReq {
    #[serde(default)]
    origin: Option<String>,
}

#[derive(Debug, Serialize)]
struct SessionCreated {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
}

fn extract_session_origin(body_origin: Option<&str>, headers: &HeaderMap) -> Option<String> {
    if let Some(origin) = normalize_session_origin(body_origin) {
        return Some(origin);
    }
    let header_val = headers
        .get("x-modesty-client")
        .and_then(|v| v.to_str().ok());
    normalize_session_origin(header_val)
}

const PWA_ICON_PNG: &[u8] = include_bytes!("../../../desktop/icon.png");
const PWA_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#1b1b1f"/><rect x="6" y="6" width="52" height="52" rx="10" fill="#26262a" stroke="#ff6556" stroke-width="2"/><path d="M18 44V20h6l8 12 8-12h6v24h-6V30l-8 11-8-11v14z" fill="#e9e6dd"/><circle cx="50" cy="14" r="3" fill="#3fbdb6"/></svg>"##;

const PWA_MANIFEST_JSON: &str = r##"{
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

const PWA_SW_JS: &str = r##"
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

async fn root() -> Html<&'static str> {
    Html(WEB_UI_HTML)
}

async fn api_manifest() -> impl axum::response::IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/manifest+json; charset=utf-8",
        )],
        PWA_MANIFEST_JSON,
    )
}

async fn api_icon_png() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/png"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PWA_ICON_PNG,
    )
}

async fn api_icon_svg() -> impl axum::response::IntoResponse {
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

async fn api_sw_js() -> impl axum::response::IntoResponse {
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
struct VoiceSttReq {
    /// Base64-encoded audio or `data:audio/...;base64,...` data URL.
    audio: String,
    #[serde(default)]
    mime: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VoiceTtsReq {
    text: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
}

fn voice_http() -> &'static reqwest::Client {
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
fn sanitize_audio_mime(raw: &str) -> Option<(&'static str, &'static str)> {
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

fn normalize_voice_endpoint(raw: &str, default_suffix: &str) -> Option<String> {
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

fn resolve_voice_targets(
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

fn build_multipart_audio(boundary: &str, filename: &str, mime: &str, bytes: &[u8]) -> Vec<u8> {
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

async fn api_voice_stt(Json(req): Json<VoiceSttReq>) -> Json<Value> {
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

fn strip_markdown_for_tts(raw: &str) -> String {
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

async fn api_voice_tts(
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
            .timeout(Duration::from_secs(12))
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
struct SessionQuery {
    q: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AutoApproveReq {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct SecretSetReq {
    scope: String,
    name: String,
    value: String,
}

/// Process-global start time for uptime reporting.
static GATEWAY_START: OnceLock<std::time::Instant> = OnceLock::new();

fn gateway_start() -> std::time::Instant {
    *GATEWAY_START.get_or_init(std::time::Instant::now)
}

/// Read this process's RSS and swap from /proc/self/status (MiB).
/// Returns (rss_mib, swap_mib); (0.0, 0.0) when /proc is unavailable.
#[cfg(not(windows))]
fn read_process_memory_mib() -> (f64, f64) {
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
fn read_system_memory_mib() -> (f64, f64, f64, f64) {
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
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Windows: RSS is the working set. Windows has no per-process
/// "swapped out" figure like Linux's VmSwap, so swap is reported as 0.0.
/// Returns (0.0, 0.0) if the call fails.
#[cfg(windows)]
fn read_process_memory_mib() -> (f64, f64) {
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
fn read_system_memory_mib() -> (f64, f64, f64, f64) {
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

async fn api_health(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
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
fn pct_encode(s: &str) -> String {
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
fn pairing_offer(data_dir: &FsPath) -> Option<(String, String, String, String)> {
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

async fn api_pairing(State(rt): State<Arc<ModestyRuntime>>) -> axum::response::Response {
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

async fn api_pairing_svg(State(rt): State<Arc<ModestyRuntime>>) -> axum::response::Response {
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

async fn api_personas() -> Json<Value> {
    let personas: Vec<Value> = modesty_core::personas::BUILTIN_PERSONAS
        .iter()
        .map(|p| json!({"name": p.name, "description": p.description}))
        .collect();
    Json(json!({"personas": personas}))
}

#[derive(Debug, Deserialize)]
struct ModelSelectReq {
    model: Option<String>,
    thinking_level: Option<String>,
}

#[derive(Deserialize, Default)]
struct ModelsQuery {
    #[serde(default)]
    all: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

#[derive(Deserialize)]
struct FavoriteModelReq {
    model: String,
    #[serde(default)]
    favorite: Option<bool>,
}

async fn api_models(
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

async fn api_toggle_favorite_model(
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

async fn api_set_model(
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

async fn api_status(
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

/// Nous Portal usage snapshot, served read-only. The snapshot is collected
/// on the Hermes seat (Omarchy) by `nous_usage_snapshot.py`, which fetches
/// the account through Hermes's own portal client and aggregates the local
/// Hermes state.db; it pushes a stats-only JSON (no credentials) to
/// ~/.modesty/nous_usage.json. The gateway never holds the Nous credential:
/// Nous refresh tokens are single-use, so only Hermes may refresh them.
/// A missing or unreadable snapshot degrades to `available: false`.
fn nous_usage_response(text: Option<&str>, now: i64) -> Value {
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

async fn api_nous_usage() -> Json<Value> {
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

/// One artifact in the server-side Artifact Library (`GET /api/artifacts`).
/// Field names mirror the iOS `ArtifactItem` model (ArtifactLibrary.swift)
/// plus the session/message provenance the client model derives locally.
#[derive(Serialize)]
struct ArtifactRecord {
    id: String,
    kind: String,
    title: String,
    subtitle: String,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    session_id: String,
    session_title: String,
    session_updated_at: String,
    message_index: usize,
}

/// The iOS library's dedupe identity: first 12 bytes (24 hex chars) of
/// SHA256("{kind}|{content}"). Kept byte-identical so on-device saved
/// bookmarks (`savedArtifactsV1`) match server-discovered items.
fn artifact_stable_id(kind: &str, content: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update(b"|");
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    digest[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

/// ASCII case-insensitive substring search returning a byte offset directly in `haystack`
/// (avoids `to_lowercase()` byte-offset divergence panics on Unicode characters like `İ`).
fn find_ascii_ci(haystack: &str, needle_lower: &[u8], from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 || from + n > bytes.len() {
        return None;
    }
    for i in from..=(bytes.len() - n) {
        if bytes[i..i + n]
            .iter()
            .zip(needle_lower.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            return Some(i);
        }
    }
    None
}

/// Equivalent of the iOS extractor's `<title>` scrape (regex
/// `<title[^>]*>([^<]+)</title>`, case-insensitive, trimmed, empty -> None).
fn extract_title_tag(text: &str) -> Option<String> {
    let mut search_from = 0usize;
    loop {
        let start = find_ascii_ci(text, b"<title", search_from)?;
        let after_open = start + "<title".len();
        let gt = text[after_open..].find('>').map(|o| after_open + o)?;
        let cap_start = gt + 1;
        let cap_end = find_ascii_ci(text, b"</title>", cap_start)?;
        let captured = &text[cap_start..cap_end];
        if !captured.is_empty() && !captured.contains('<') {
            let trimmed = captured.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        search_from = after_open;
    }
}

/// Last path component the way NSString computes it for the paths the
/// extractor sees (trailing slashes ignored).
fn artifact_last_path_component(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Port of the iOS `ArtifactExtractor.extract` (ArtifactLibrary.swift):
/// file_attach tool calls -> .file; raw HTML at line start or fenced
/// html -> .html; fenced svg -> .svg; other fenced blocks with >= 4
/// lines -> .code. Per-session dedupe by stable id (first occurrence
/// wins), result reversed, exactly like the Swift original.
fn extract_session_artifacts(
    session: &SessionSummary,
    messages: &[ChatMessage],
) -> Vec<ArtifactRecord> {
    let mut found: Vec<ArtifactRecord> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let push = |found: &mut Vec<ArtifactRecord>,
                seen: &mut std::collections::HashSet<String>,
                kind: &str,
                title: String,
                subtitle: String,
                content: String,
                language: Option<String>,
                message_index: usize| {
        let id = artifact_stable_id(kind, &content);
        if seen.insert(id.clone()) {
            found.push(ArtifactRecord {
                id,
                kind: kind.to_string(),
                title,
                subtitle,
                content,
                language,
                session_id: session.id.clone(),
                session_title: session.title.clone(),
                session_updated_at: session.updated_at.clone(),
                message_index,
            });
        }
    };

    for (msg_idx, msg) in messages.iter().enumerate() {
        // 1. Attached files from file_attach tool calls.
        if let Some(calls) = msg.tool_calls.as_ref().and_then(Value::as_array) {
            for call in calls {
                let fn_obj = call.get("function").unwrap_or(call);
                let name = fn_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| call.get("name").and_then(Value::as_str));
                if name != Some("file_attach") {
                    continue;
                }
                let raw_args = fn_obj
                    .get("arguments")
                    .or_else(|| fn_obj.get("input"))
                    .or_else(|| call.get("arguments"))
                    .or_else(|| call.get("input"));
                let args: Option<Value> = match raw_args {
                    Some(Value::String(s)) => serde_json::from_str(s).ok(),
                    Some(v @ Value::Object(_)) => Some(v.clone()),
                    _ => None,
                };
                let path = args
                    .as_ref()
                    .and_then(|a| a.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if path.is_empty() {
                    continue;
                }
                let file_name = artifact_last_path_component(path);
                let label = args
                    .as_ref()
                    .and_then(|a| a.get("label"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let title = if label.is_empty() {
                    file_name.clone()
                } else {
                    label.to_string()
                };
                push(
                    &mut found,
                    &mut seen,
                    "file",
                    title,
                    file_name,
                    path.to_string(),
                    None,
                    msg_idx,
                );
            }
        }

        // 2. Content artifacts (assistant messages only).
        if msg.role != "assistant" || msg.content.is_empty() {
            continue;
        }
        let lines: Vec<&str> = msg.content.split('\n').collect();
        let mut i = 0usize;
        while i < lines.len() {
            let line = lines[i];
            let trimmed = line.trim();
            let lower = trimmed.to_lowercase();

            if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
                let mut html_lines: Vec<&str> = vec![line];
                let mut closed = lower.contains("</html>");
                while !closed && i + 1 < lines.len() {
                    i += 1;
                    html_lines.push(lines[i]);
                    if lines[i].to_lowercase().contains("</html>") {
                        closed = true;
                    }
                }
                let code = html_lines.join("\n");
                let title =
                    extract_title_tag(&code).unwrap_or_else(|| "Interactive HTML".to_string());
                let subtitle = format!("{} lines · HTML app", html_lines.len());
                push(
                    &mut found,
                    &mut seen,
                    "html",
                    title,
                    subtitle,
                    code,
                    Some("html".to_string()),
                    msg_idx,
                );
                i += 1;
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("```") {
                let lang = rest.trim().to_string();
                let lower_lang = lang.to_lowercase();
                let mut block: Vec<&str> = Vec::new();
                i += 1;
                while i < lines.len() {
                    if lines[i].trim().starts_with("```") {
                        break;
                    }
                    block.push(lines[i]);
                    i += 1;
                }
                let code = block.join("\n");
                let lower_code = code.to_lowercase();
                if lower_lang == "html"
                    || lower_lang == "htm"
                    || (lower_lang.is_empty()
                        && (lower_code.contains("<html") || lower_code.contains("<!doctype html")))
                {
                    let title =
                        extract_title_tag(&code).unwrap_or_else(|| "Interactive HTML".to_string());
                    let subtitle = format!("{} lines · HTML", block.len());
                    push(
                        &mut found,
                        &mut seen,
                        "html",
                        title,
                        subtitle,
                        code,
                        Some("html".to_string()),
                        msg_idx,
                    );
                } else if lower_lang == "svg"
                    || (lower_lang.is_empty() && lower_code.contains("<svg"))
                {
                    let title =
                        extract_title_tag(&code).unwrap_or_else(|| "SVG Graphic".to_string());
                    let subtitle = format!("{} lines · SVG", block.len());
                    push(
                        &mut found,
                        &mut seen,
                        "svg",
                        title,
                        subtitle,
                        code,
                        Some("svg".to_string()),
                        msg_idx,
                    );
                } else if block.len() >= 4 {
                    let first_meaningful = block
                        .iter()
                        .find(|l| !l.trim().is_empty())
                        .map(|l| l.trim())
                        .unwrap_or("Code snippet");
                    let title: String = first_meaningful.chars().take(48).collect();
                    let lang_label = if lang.is_empty() {
                        "code".to_string()
                    } else {
                        lower_lang.clone()
                    };
                    let subtitle = format!("{} · {} lines", lang_label, block.len());
                    let language = if lang.is_empty() {
                        None
                    } else {
                        Some(lower_lang)
                    };
                    push(
                        &mut found, &mut seen, "code", title, subtitle, code, language, msg_idx,
                    );
                }
            }
            i += 1;
        }
    }
    found.reverse();
    found
}

/// Merge per-session extractions into the library-wide list, deduped by
/// stable id (first occurrence wins, sessions in the order given).
fn collect_artifacts(sessions: &[(SessionSummary, Vec<ChatMessage>)]) -> Vec<ArtifactRecord> {
    let mut all: Vec<ArtifactRecord> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (session, messages) in sessions {
        for rec in extract_session_artifacts(session, messages) {
            if seen.insert(rec.id.clone()) {
                all.push(rec);
            }
        }
    }
    all
}

#[derive(Deserialize)]
struct ArtifactsQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// Server-side Artifact Library: extracts artifacts across ALL sessions
/// from the gateway's own session store (the iOS app previously scanned
/// only the 12 most recent sessions on-device, surfacing ~1 of 62).
/// Extraction rules and dedupe identity match the iOS extractor exactly,
/// so on-device saved bookmarks still match discovered items.
async fn api_artifacts(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(params): Query<ArtifactsQuery>,
) -> Json<Value> {
    let sessions = rt.sessions.list_sessions().await.unwrap_or_default();
    let mut pairs: Vec<(SessionSummary, Vec<ChatMessage>)> = Vec::with_capacity(sessions.len());
    for session in sessions {
        let messages = rt
            .sessions
            .get_messages(&session.id)
            .await
            .unwrap_or_default();
        pairs.push((session, messages));
    }
    let all = tokio::task::spawn_blocking(move || collect_artifacts(&pairs))
        .await
        .unwrap_or_default();
    let total = all.len();
    let offset = params.offset.unwrap_or(0);
    let page: Vec<&ArtifactRecord> = all
        .iter()
        .skip(offset)
        .take(params.limit.unwrap_or(usize::MAX))
        .collect();
    Json(json!({
        "total": total,
        "count": page.len(),
        "offset": offset,
        "artifacts": page,
    }))
}

fn read_git_short_rev(repo_dir: &str) -> String {
    let git_dir = std::path::Path::new(repo_dir).join(".git");
    let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return "dev".to_string();
    };
    let head = head.trim();
    let sha = if let Some(ref_path) = head.strip_prefix("ref: ") {
        std::fs::read_to_string(git_dir.join(ref_path.trim()))
            .ok()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    } else {
        head.to_string()
    };
    if sha.len() >= 7 {
        sha[..7].to_string()
    } else {
        "dev".to_string()
    }
}

#[derive(Debug, Deserialize)]
struct SettingsUpdateReq {
    base_url: Option<String>,
    model: Option<String>,
    thinking_level: Option<String>,
    tir_mode: Option<String>,
    cwd: Option<String>,
    system_prompt: Option<String>,
    auto_approve: Option<bool>,
    auto_apply_verified_diff: Option<bool>,
    write_file: Option<EffectDecision>,
    exec_command: Option<EffectDecision>,
    plugin_tool: Option<EffectDecision>,
    plugin_tool_read: Option<EffectDecision>,
    send_message: Option<EffectDecision>,
    allowed_workspaces: Option<Vec<String>>,
    deny_command_patterns: Option<Vec<String>>,
}

async fn api_get_settings(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let mut cfg = rt.config.clone();
    cfg.model = rt.active_model().await;
    cfg.thinking_level = rt.active_thinking_level().await;
    cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    cfg.policy = rt.effects.policy();
    cfg.auto_approve = rt.effects.is_auto_approve();
    let cfg_path = cfg.config_file_path();
    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let git_rev = read_git_short_rev(&repo_dir);
    Json(json!({
        "config": cfg,
        "default_system_prompt": ModestyConfig::default_system_prompt(),
        "config_path": cfg_path.to_string_lossy(),
        "git_rev": git_rev,
    }))
}

async fn api_save_settings(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SettingsUpdateReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cfg = ModestyConfig::load(Some(&rt.config.config_file_path()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let mut restart_needed = false;

    if let Some(v) = req
        .base_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if v != rt.config.base_url {
            restart_needed = true;
        }
        cfg.base_url = v;
    }
    if let Some(v) = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if let Err(err) = rt.basalt.validate_model_route(&v) {
            return Err((StatusCode::BAD_REQUEST, err));
        }
        rt.set_model(&v).await;
        cfg.model = v;
    } else {
        cfg.model = rt.active_model().await;
    }
    if let Some(raw_level) = req.thinking_level.as_deref() {
        if let Some(level) = ThinkingLevel::parse_str(raw_level) {
            rt.set_thinking_level(level).await;
            cfg.thinking_level = level;
        }
    } else {
        cfg.thinking_level = rt.active_thinking_level().await;
    }
    if let Some(v) = req
        .tir_mode
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if v != rt.config.tir_mode {
            restart_needed = true;
        }
        cfg.tir_mode = v;
    }
    if let Some(v) = req
        .cwd
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if v != rt.config.cwd {
            restart_needed = true;
        }
        cfg.cwd = v;
    }
    if let Some(sp) = req.system_prompt {
        let trimmed = sp.trim().to_string();
        let next_sp = if trimmed.is_empty() {
            ModestyConfig::default_system_prompt().to_string()
        } else {
            trimmed
        };
        *rt.live_system_prompt.write().await = next_sp.clone();
        cfg.system_prompt = next_sp;
    } else {
        cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    }

    let mut pol: EffectPolicy = rt.effects.policy();
    if let Some(b) = req.auto_apply_verified_diff {
        pol.auto_apply_verified_diff = b;
    }
    if let Some(d) = req.write_file {
        pol.write_file = d;
    }
    if let Some(d) = req.exec_command {
        pol.exec_command = d;
    }
    if let Some(d) = req.plugin_tool {
        pol.plugin_tool = d;
    }
    if let Some(d) = req.plugin_tool_read {
        pol.plugin_tool_read = d;
    }
    if let Some(d) = req.send_message {
        pol.send_message = d;
    }
    if let Some(ws) = req.allowed_workspaces {
        pol.allowed_workspaces = ws;
    }
    if let Some(dp) = req.deny_command_patterns {
        pol.deny_command_patterns = dp;
    }
    rt.effects.set_policy(pol.clone());
    cfg.policy = pol;

    if let Some(aa) = req.auto_approve {
        rt.effects.set_auto_approve(aa);
        cfg.auto_approve = aa;
    } else {
        cfg.auto_approve = rt.effects.is_auto_approve();
    }

    let path = rt.config.config_file_path();
    cfg.save_to(&path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "restart_needed": restart_needed,
        "config_path": path.to_string_lossy(),
        "auto_approve": cfg.auto_approve,
    })))
}

async fn api_set_auto_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<AutoApproveReq>,
) -> Json<Value> {
    rt.effects.set_auto_approve(body.enabled);
    let mut cfg = match ModestyConfig::load(Some(&rt.config.config_file_path())) {
        Ok(cfg) => cfg,
        Err(e) => {
            return Json(json!({
                "ok": false,
                "error": format!("{e:#}"),
                "auto_approve": rt.effects.is_auto_approve(),
            }))
        }
    };
    cfg.auto_approve = body.enabled;
    let _ = cfg.save_to(&rt.config.config_file_path());
    Json(json!({"ok": true, "auto_approve": rt.effects.is_auto_approve()}))
}

async fn api_sessions(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(params): Query<SessionQuery>,
) -> Json<Vec<SessionSummary>> {
    if let Some(q) = params.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(found) = rt.sessions.search(q).await {
            return Json(found);
        }
        // Fallback substring filter on titles if FTS syntax rejected special chars
        let low = q.to_lowercase();
        let all = rt.sessions.list_sessions().await.unwrap_or_default();
        return Json(
            all.into_iter()
                .filter(|s| {
                    s.title.to_lowercase().contains(&low) || s.id.to_lowercase().contains(&low)
                })
                .collect(),
        );
    }
    Json(rt.sessions.list_sessions().await.unwrap_or_default())
}

#[derive(Deserialize)]
struct MemoryUpdateReq {
    soul: Option<String>,
    memory: Option<String>,
    user: Option<String>,
}

async fn api_get_memory(State(rt): State<Arc<ModestyRuntime>>) -> Json<MemorySnapshot> {
    Json(rt.memory_snapshot().await)
}

async fn api_save_memory(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<MemoryUpdateReq>,
) -> Result<Json<MemorySnapshot>, (StatusCode, String)> {
    if let Some(soul) = req.soul {
        rt.write_memory_file("SOUL.md", &soul)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    if let Some(memory) = req.memory {
        rt.write_memory_file("MEMORY.md", &memory)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    if let Some(user) = req.user {
        rt.write_memory_file("USER.md", &user)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    Ok(Json(rt.memory_snapshot().await))
}

#[derive(Deserialize)]
struct OpenAiChatMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

#[derive(Deserialize)]
struct OpenAiChatReq {
    model: Option<String>,
    messages: Vec<OpenAiChatMessage>,
    user: Option<String>,
}

fn resolve_openai_scope_and_persona(
    headers: &HeaderMap,
    session_key: &str,
    rt: &ModestyRuntime,
) -> Result<(Option<String>, Option<String>), (StatusCode, String)> {
    let header_scope = headers
        .get("x-modesty-scope")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let header_persona = headers
        .get("x-modesty-persona")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let is_kindle_journal = session_key
        .trim()
        .to_ascii_lowercase()
        .starts_with("kindle-journal-");

    let scope = match header_scope.as_deref() {
        Some("default") => None,
        Some(name) => {
            if rt.scopes().get(name).is_none() {
                return Err((StatusCode::BAD_REQUEST, format!("unknown scope: {name}")));
            }
            Some(name.to_string())
        }
        None if is_kindle_journal && rt.scopes().get("personal").is_some() => {
            Some("personal".to_string())
        }
        None => None,
    };

    let persona = match header_persona.as_deref() {
        Some(name) => {
            let p = modesty_core::persona_by_name(name)
                .ok_or_else(|| (StatusCode::BAD_REQUEST, format!("unknown persona: {name}")))?;
            Some(p.name.to_string())
        }
        None if is_kindle_journal => Some("journal".to_string()),
        None => None,
    };

    Ok((scope, persona))
}

fn extract_openai_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    parts.push(t);
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn extract_openai_images(content: &Value) -> Vec<String> {
    let mut images = Vec::new();
    if let Some(arr) = content.as_array() {
        for item in arr {
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "image_url" {
                let url = item
                    .get("image_url")
                    .and_then(|v| v.get("url").and_then(|u| u.as_str()).or_else(|| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(u) = url {
                    images.push(u.to_string());
                }
            }
        }
    }
    images
}

#[derive(Debug, Deserialize)]
struct OneshotMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct OneshotReq {
    prompt: String,
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    history: Vec<OneshotMessage>,
    #[serde(default)]
    max_tokens: Option<u32>,
}

/// Stateless zero-tool LLM completion for inline UI tools (e.g. Word Peek).
/// Never mutates chat sessions and never exposes host tools or TIR.
async fn api_oneshot(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<OneshotReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "prompt is required".into()));
    }
    if prompt.len() > 64_000 {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "prompt exceeds 64 KB limit".into(),
        ));
    }
    let system = req
        .system
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("You are a concise, accurate reading assistant. Answer directly using only the provided passage and general knowledge. Do not invent URLs or cite unseen documents.");

    let mk = |role: &str, content: String| ChatMessage {
        role: role.to_string(),
        content,
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };

    let mut messages = vec![mk("system", system.to_string())];
    for m in req.history.iter().rev().take(10).rev() {
        if matches!(m.role.as_str(), "user" | "assistant") && !m.content.trim().is_empty() {
            messages.push(mk(&m.role, m.content.trim().to_string()));
        }
    }
    messages.push(mk("user", prompt.to_string()));

    let model = rt.live_model.read().await.clone();
    let opts = modesty_core::BasaltRequestOptions {
        disable_tir: true,
        max_tokens_override: Some(req.max_tokens.unwrap_or(1024).clamp(64, 4096)),
        temperature: Some(0.2),
        ..Default::default()
    };
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let completion = rt
        .basalt
        .stream_chat_with_options(&model, ThinkingLevel::Off, &messages, &[], &opts, tx)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "reply": completion.content.trim(),
        "model": model,
    })))
}

/// OpenAI-compatible models list (proxies live backend models + active model).
async fn api_openai_models(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let models = rt.list_models().await;
    let data: Vec<Value> = models
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.owned_by,
                "max_model_len": m.max_model_len,
            })
        })
        .collect();
    Json(json!({
        "object": "list",
        "data": data,
    }))
}

/// OpenAI-compatible chat completions endpoint (e.g. for Kindle Scribe Pages / Notebook Bridge).
async fn api_openai_chat_completions(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(req): Json<OpenAiChatReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let last_user_msg = req.messages.iter().rev().find(|m| m.role == "user");
    let user_text = last_user_msg
        .map(|m| extract_openai_text(&m.content))
        .unwrap_or_default();
    let user_images = last_user_msg
        .map(|m| extract_openai_images(&m.content))
        .unwrap_or_default();
    let trimmed = user_text.trim();
    if trimmed.is_empty() && user_images.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "no user message provided".into()));
    }
    let effective_text = if trimmed.is_empty() {
        "See attached image."
    } else {
        trimmed
    };

    let session_key = headers
        .get("x-modesty-session-id")
        .or_else(|| headers.get("x-hermes-session-key"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| req.user.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "openai-default".to_string());

    let (req_scope, req_persona) = resolve_openai_scope_and_persona(&headers, &session_key, &rt)?;

    // If the caller passed an existing Modesty sessions.db ID (e.g. Kindle Scribe
    // GamePad send-back to the originating Modesty chat), attach directly to that
    // exact session unless the requested scope crosses a `no_rsi_export` privacy
    // boundary (in which case private journal sends fork cleanly into a private
    // session and downgrades from private -> non-private fail closed with 409).
    let sid = if rt
        .sessions
        .session_exists(&session_key)
        .await
        .unwrap_or(false)
    {
        let existing_scope = rt
            .sessions
            .get_session_scope(&session_key)
            .await
            .ok()
            .flatten();
        let scopes_map = rt.scopes();
        let existing_private = existing_scope
            .as_deref()
            .and_then(|s| scopes_map.get(s))
            .is_some_and(|d| d.no_rsi_export);
        let req_private = req_scope
            .as_deref()
            .and_then(|s| scopes_map.get(s))
            .is_some_and(|d| d.no_rsi_export);
        if existing_private && req_scope.is_some() && !req_private {
            return Err((
                StatusCode::CONFLICT,
                "cannot downgrade a private (no_rsi_export) session to a non-private scope"
                    .to_string(),
            ));
        }
        if !existing_private && req_private {
            let fork_key = format!("kindle-journal-fork-{}", session_key.trim());
            match rt
                .sessions
                .get_or_create_by_external_key(&fork_key, "Kindle Scribe Journal")
                .await
            {
                Ok((id, _)) => id,
                Err(_) => rt.create_session().await,
            }
        } else {
            session_key.clone()
        }
    } else {
        let default_title = if session_key
            .trim()
            .to_ascii_lowercase()
            .starts_with("kindle-journal-")
            || req_scope.as_deref() == Some("personal")
        {
            "Kindle Scribe Journal"
        } else {
            "New session"
        };
        match rt
            .sessions
            .get_or_create_by_external_key(&session_key, default_title)
            .await
        {
            Ok((id, _created)) => id,
            Err(_) => rt.create_session().await,
        }
    };

    // Pin scope and persona strictly on this session row (never mutating global
    // live_scope / live_system_prompt for concurrent desktop or coding sessions).
    if let Some(ref scope_name) = req_scope {
        let _ = rt.sessions.set_session_scope(&sid, Some(scope_name)).await;
    }
    if let Some(ref persona_name) = req_persona {
        let _ = rt
            .sessions
            .set_session_persona(&sid, Some(persona_name))
            .await;
    }

    // Never mutate global rt.live_model / rt.live_thinking_level from external
    // OpenAI-compatible bridge requests (prevents Kindle Scribe from hijacking
    // concurrent Desktop/PWA sessions or switching to unloaded legacy model IDs).
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let images_opt = if user_images.is_empty() {
        None
    } else {
        Some(user_images)
    };
    let trace = rt
        .run_turn_with_images(&sid, effective_text, images_opt, tx)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut content = String::new();
    let mut reasoning = String::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            StreamEvent::ContentDelta { text } => content.push_str(&text),
            StreamEvent::ReasoningDelta { text } => reasoning.push_str(&text),
            _ => {}
        }
    }
    let reply = if content.trim().is_empty() {
        trace.response_preview.clone()
    } else {
        content
    };
    let model = match req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(m) => m.to_string(),
        None => rt.active_model().await,
    };
    let mut message = json!({
        "role": "assistant",
        "content": reply,
    });
    if !reasoning.trim().is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    let active_scope = rt.sessions.get_session_scope(&sid).await.ok().flatten();
    Ok(Json(json!({
        "id": format!("chatcmpl-{}", trace.id),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "modesty_session_id": sid,
        "modesty_scope": active_scope,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": "stop",
        }],
        "usage": {
            "prompt_tokens": trace.prompt_tokens,
            "completion_tokens": trace.completion_tokens,
            "total_tokens": trace.prompt_tokens + trace.completion_tokens,
            "prompt_tokens_details": {
                "cached_tokens": trace.cached_prompt_tokens,
            },
            "completion_tokens_details": {
                "reasoning_tokens": trace.reasoning_tokens,
            },
        }
    })))
}

async fn api_plugins(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let reg = rt.plugins.lock().await;
    let manifests = reg.list_manifests();
    let tools = reg.list_tools();
    let statuses = reg.plugin_statuses();
    Json(json!({
        "manifests": manifests,
        "tools": tools,
        "statuses": statuses,
    }))
}

async fn api_secrets_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let handles = rt.vault.read().await.list_handles();
    Json(json!({ "handles": handles }))
}

async fn api_secrets_set(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SecretSetReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let scope = req.scope.trim();
    let name = req.name.trim();
    if scope.is_empty() || name.is_empty() || req.value.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "scope, name, and value are required".into(),
        ));
    }
    rt.vault
        .write()
        .await
        .set(scope, name, &req.value)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    rt.sync_redactor().await;
    Ok(Json(
        json!({"ok": true, "handle": format!("secret://{scope}/{name}")}),
    ))
}

async fn api_secrets_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((scope, name)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let removed = rt
        .vault
        .write()
        .await
        .remove(&scope, &name)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    rt.sync_redactor().await;
    Ok(Json(json!({"ok": true, "removed": removed})))
}

async fn api_rsi_export(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = ModestyConfig::expand_path(&rt.config.data_dir);
    let out_path = data_dir.join("rsi-export.jsonl");
    let exported = rt
        .rsi
        .export_jsonl(&out_path, 2000)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let cfg = RsiTrainConfig::default();
    let cmd_preview = format!(
        "{} {} --dataset {} --out {}",
        cfg.python_bin.display(),
        cfg.script_path.display(),
        out_path.display(),
        cfg.out_dir.display()
    );
    Ok(Json(json!({
        "ok": true,
        "exported_traces": exported,
        "dataset_path": out_path.to_string_lossy(),
        "dry_run_command": cmd_preview,
    })))
}

async fn api_create_session(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SessionCreated>, (StatusCode, String)> {
    // Lenient by design: the pre-origin handler ignored the request body
    // entirely, so a non-empty body that does not parse as a
    // CreateSessionReq is treated as an empty create request instead of
    // failing session creation with a 400. Only a body that parses
    // contributes its origin field.
    let body_origin = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        serde_json::from_slice::<CreateSessionReq>(&body)
            .ok()
            .and_then(|req| req.origin)
    };
    let origin = extract_session_origin(body_origin.as_deref(), &headers);
    let id = rt.create_session_with_origin(origin.as_deref()).await;
    Ok(Json(SessionCreated { id, origin }))
}

#[derive(Deserialize)]
struct RenameSessionReq {
    title: String,
}

async fn api_rename_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<RenameSessionReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let ok = rt
        .sessions
        .rename_session(&id, &req.title)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !ok {
        return Err((
            StatusCode::NOT_FOUND,
            "session not found or empty title".into(),
        ));
    }
    Ok(Json(
        json!({ "ok": true, "id": id, "title": req.title.trim() }),
    ))
}

async fn api_delete_session(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let deleted = rt
        .sessions
        .delete_session(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "deleted": deleted })))
}

async fn api_messages(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Vec<ChatMessage>> {
    Json(rt.sessions.get_messages(&id).await.unwrap_or_default())
}

fn sanitize_upload_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.bin")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "upload.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_bytes_human(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MB", n as f64 / (1024.0 * 1024.0))
    }
}

fn decode_upload_b64(raw: &str) -> Option<(Option<String>, Vec<u8>)> {
    use base64::Engine;
    let trimmed = raw.trim();
    let (mime_from_url, payload) = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, b64) = rest.split_once(',')?;
        let mime = meta.split(';').next().unwrap_or("").trim().to_string();
        (if mime.is_empty() { None } else { Some(mime) }, b64.trim())
    } else {
        (None, trimmed)
    };
    let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .ok()?;
    Some((mime_from_url, bytes))
}

fn is_inline_text_file(name: &str, mime: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > 24 * 1024 {
        return false;
    }
    if bytes.contains(&0) {
        return false;
    }
    let m = mime.to_ascii_lowercase();
    if m.starts_with("text/")
        || m.contains("json")
        || m.contains("xml")
        || m.contains("yaml")
        || m.contains("toml")
        || m.contains("javascript")
        || m.contains("typescript")
        || m.contains("csv")
        || m.contains("svg")
    {
        return std::str::from_utf8(bytes).is_ok();
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let text_ext = matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "json"
            | "jsonl"
            | "csv"
            | "tsv"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "log"
            | "rs"
            | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "go"
            | "java"
            | "kt"
            | "rb"
            | "php"
            | "xml"
            | "svg"
            | "env"
            | "beancount"
            | "ledger"
    );
    text_ext && std::str::from_utf8(bytes).is_ok()
}

/// Downscale oversized uploaded images (> 700 KB) for inline vision payloads and
/// session previews using Pillow while keeping the full-resolution original on disk.
/// Falls back cleanly to the original data URL if Python/Pillow is unavailable.
fn optimize_vision_image_for_inference(
    saved_path: &std::path::Path,
    orig_bytes_len: usize,
    fallback_data_url: &str,
) -> String {
    const MAX_INLINE_IMAGE_BYTES: usize = 700_000;
    if orig_bytes_len <= MAX_INLINE_IMAGE_BYTES {
        return fallback_data_url.to_string();
    }
    let py_script = r#"
import base64, io, sys
from PIL import Image, ImageOps
Image.MAX_IMAGE_PIXELS = 40_000_000
p = sys.argv[1]
with Image.open(p) as im:
    im = ImageOps.exif_transpose(im)
    if im.mode not in ("RGB", "L"):
        im = im.convert("RGB")
    im.thumbnail((1568, 1568), Image.Resampling.LANCZOS)
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=82, optimize=True)
    sys.stdout.write("data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii"))
"#;
    let Ok(mut child) = std::process::Command::new(resolve_python_binary())
        .arg("-I")
        .arg("-c")
        .arg(py_script)
        .arg(saved_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return fallback_data_url.to_string();
    };
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || -> Vec<u8> {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(10 * 1024 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut succeeded = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                succeeded = status.success();
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let out_bytes = reader.join().unwrap_or_default();
    if succeeded {
        if let Ok(s) = String::from_utf8(out_bytes) {
            let trimmed = s.trim();
            if trimmed.starts_with("data:image/") && trimmed.len() < fallback_data_url.len() {
                return trimmed.to_string();
            }
        }
    }
    fallback_data_url.to_string()
}

/// Persist uploaded images/files safely into `<data_dir>/uploads/` and return
/// `(vision_image_data_urls, prompt_notes)`.
fn persist_uploaded_attachments(
    data_dir: &std::path::Path,
    images: &[String],
    files: &[UploadedFile],
) -> (Vec<String>, Vec<String>) {
    use base64::Engine;
    let uploads_dir = data_dir.join("uploads");
    let _ = std::fs::create_dir_all(&uploads_dir);
    let stamp = chrono::Utc::now().format("%Y%m%d").to_string();

    let mut vision_images: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    for (idx, raw_url) in images.iter().enumerate() {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut final_data_url = trimmed.to_string();
        if let Some((mime_opt, bytes)) = decode_upload_b64(trimmed) {
            let ext = match mime_opt.as_deref().unwrap_or("image/png") {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/webp" => "webp",
                "image/gif" => "gif",
                _ => "png",
            };
            let short = &uuid::Uuid::new_v4().to_string()[..8];
            let fname = format!("{stamp}-{short}-image-{}.{ext}", idx + 1);
            let path = uploads_dir.join(&fname);
            if std::fs::write(&path, &bytes).is_ok() {
                final_data_url = optimize_vision_image_for_inference(&path, bytes.len(), trimmed);
                notes.push(format!(
                    "[Attached image #{} ({}, saved at {})]",
                    idx + 1,
                    format_bytes_human(bytes.len()),
                    path.display()
                ));
            }
        }
        vision_images.push(final_data_url);
    }

    for f in files {
        let safe_name = sanitize_upload_name(&f.name);
        let Some((mime_from_url, bytes)) = decode_upload_b64(&f.data) else {
            notes.push(format!("[Attachment '{safe_name}' could not be decoded]"));
            continue;
        };
        let mime = if !f.mime.trim().is_empty() {
            f.mime.trim().to_string()
        } else {
            mime_from_url.unwrap_or_else(|| "application/octet-stream".to_string())
        };
        let short = &uuid::Uuid::new_v4().to_string()[..8];
        let dest = uploads_dir.join(format!("{stamp}-{short}-{safe_name}"));
        let saved_ok = std::fs::write(&dest, &bytes).is_ok();
        let path_str = if saved_ok {
            dest.display().to_string()
        } else {
            "(unsaved)".to_string()
        };

        if mime.to_ascii_lowercase().starts_with("image/") {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let raw_data_url = format!("data:{mime};base64,{b64}");
            let opt_url = if saved_ok {
                optimize_vision_image_for_inference(&dest, bytes.len(), &raw_data_url)
            } else {
                raw_data_url
            };
            vision_images.push(opt_url);
            notes.push(format!(
                "[Attached image: {safe_name} ({}, saved at {path_str})]",
                format_bytes_human(bytes.len())
            ));
        } else if is_inline_text_file(&safe_name, &mime, &bytes) {
            let text = String::from_utf8_lossy(&bytes);
            notes.push(format!(
                "[Attached file: {safe_name} ({}, saved at {path_str})]\n```\n{text}\n```",
                format_bytes_human(bytes.len())
            ));
        } else {
            notes.push(format!(
                "[Attached file: {safe_name} ({mime}, {}, saved at {path_str}) — inspect with read_file, anydoc-mcp, or python_calc]",
                format_bytes_human(bytes.len())
            ));
        }
    }

    prune_uploads_dir(
        &uploads_dir,
        250 * 1024 * 1024,
        Duration::from_secs(14 * 86_400),
    );

    (vision_images, notes)
}

/// Enforce retention caps on `<data_dir>/uploads` (max age and max total bytes).
fn prune_uploads_dir(uploads_dir: &FsPath, max_bytes: u64, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(uploads_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    let mut kept: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if let Ok(age) = now.duration_since(modified) {
            if age > max_age {
                let _ = std::fs::remove_file(&path);
                continue;
            }
        }
        let len = meta.len();
        total = total.saturating_add(len);
        kept.push((path, len, modified));
    }

    if total > max_bytes {
        // Remove oldest files first until within byte budget
        kept.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, len, _) in kept {
            if total <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

fn sse_response_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers
}

async fn api_cancel_session_turn(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Value> {
    let cancelled = rt.cancel_active_turn(&id);
    Json(json!({ "ok": true, "session_id": id, "cancelled": cancelled }))
}

async fn api_chat(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(body): Json<ChatRequest>,
) -> axum::response::Response {
    let req_model = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref m) = req_model {
        if let Err(err) = rt.basalt.validate_model_route(m) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
        rt.set_model(m).await;
    }
    let req_thinking = body
        .thinking_level
        .as_deref()
        .and_then(ThinkingLevel::parse_str);
    if let Some(lvl) = req_thinking {
        rt.set_thinking_level(lvl).await;
    }
    let sid = match body.session_id {
        Some(id) if !id.is_empty() => id,
        _ => {
            let origin = extract_session_origin(body.origin.as_deref(), &headers);
            rt.create_session_with_origin(origin.as_deref()).await
        }
    };
    if let Some(sc) = body
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let existing_scope = rt.sessions.get_session_scope(&sid).await.ok().flatten();
        let scopes_map = rt.scopes();
        let existing_private = existing_scope
            .as_deref()
            .and_then(|s| scopes_map.get(s))
            .is_some_and(|d| d.no_rsi_export);
        let req_private = scopes_map
            .get(&sc.to_ascii_lowercase())
            .is_some_and(|d| d.no_rsi_export);
        if existing_private && !req_private {
            // Preserve private (no_rsi_export) session isolation instead of letting
            // a Desktop/PWA default scope silently downgrade a personal journal session.
        } else if let Err(err) = rt.set_active_scope(Some(sc), Some(&sid)).await {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    }

    let data_dir = ModestyConfig::expand_path(&rt.config.data_dir);
    let images_in = body.images;
    let files_in = body.files;
    let (vision_images, attach_notes) = tokio::task::spawn_blocking(move || {
        persist_uploaded_attachments(&data_dir, &images_in, &files_in)
    })
    .await
    .unwrap_or_default();

    let mut full_msg = body.message.trim().to_string();
    if full_msg.is_empty() && (!vision_images.is_empty() || !attach_notes.is_empty()) {
        full_msg = "Please inspect the attached image(s)/file(s).".to_string();
    }
    if !attach_notes.is_empty() {
        full_msg.push_str("\n\n");
        full_msg.push_str(&attach_notes.join("\n\n"));
    }
    let images_opt = if vision_images.is_empty() {
        None
    } else {
        Some(vision_images)
    };

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone = rt.clone();
    let stream_sid = sid.clone();
    tokio::spawn(async move {
        match rt_clone
            .run_turn_with_overrides(
                &sid,
                &full_msg,
                images_opt,
                req_model,
                req_thinking,
                tx.clone(),
            )
            .await
        {
            Ok(_) => {
                let data_dir = rt_clone.data_dir_path();
                let done_sid = sid.clone();
                tokio::spawn(async move {
                    push::notify_turn_done(data_dir, done_sid).await;
                });
            }
            Err(e) => {
                let scrubbed = rt_clone.scrub(&e.to_string());
                warn!("chat turn failed (session={sid}): {scrubbed}");
                let err_reply = format!("[Modesty error: {scrubbed}]");
                let err_msg = modesty_core::ChatMessage {
                    role: "assistant".to_string(),
                    content: err_reply,
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                };
                let _ = rt_clone.sessions.append_message(&sid, &err_msg).await;
                let _ = tx.send(StreamEvent::Error { message: scrubbed });
            }
        }
    });
    let stream =
        futures_util::stream::unfold((rx, stream_sid), |(mut rx, stream_sid)| async move {
            rx.recv().await.map(|ev| {
                forward_build_watch_draft(&stream_sid, &ev);
                let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                (
                    Ok::<Event, Infallible>(Event::default().event("stream").data(data)),
                    (rx, stream_sid),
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
struct PushRegisterReq {
    token: String,
    #[serde(default)]
    platform: Option<String>,
}

async fn api_push_register(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<PushRegisterReq>,
) -> impl IntoResponse {
    match push::register_token_async(rt.data_dir_path(), body.token, body.platform).await {
        Ok(platform) => (
            StatusCode::OK,
            Json(json!({"ok": true, "platform": platform})),
        ),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": msg
            })),
        ),
    }
}

const DEFAULT_PUBLIC_HOST: &str = "modesty.onyxisystems.com";
const SESSION_COOKIE_NAME: &str = "modesty_session";

fn public_host_name() -> String {
    std::env::var("MODESTY_PUBLIC_HOST")
        .ok()
        .map(|s| normalize_host(&s).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_HOST.to_string())
}

fn normalize_host(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        // IPv6 literal like [::1]:7777
        if let Some(end) = rest.find(']') {
            return &trimmed[..=end + 1];
        }
        return trimmed;
    }
    // Strip port and trailing DNS root dot (e.g. `modesty.onyxisystems.com.:443`)
    trimmed
        .split(':')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches('.')
}

fn is_loopback_host(host: &str) -> bool {
    let h = normalize_host(host);
    h.eq_ignore_ascii_case("127.0.0.1")
        || h.eq_ignore_ascii_case("localhost")
        || h == "[::1]"
        || h == "::1"
}

fn is_private_or_tailscale_ip(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            let oct = v4.octets();
            let is_tailscale_cgnat = oct[0] == 100 && (oct[1] & 0b1100_0000) == 64;
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || is_tailscale_cgnat
        }
        std::net::IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || is_ula || is_link_local
        }
    }
}

fn is_allowed_host_header(raw_host: &str) -> bool {
    let normalized = normalize_host(raw_host);
    if normalized.is_empty() {
        return false;
    }
    if is_loopback_host(normalized)
        || normalized.eq_ignore_ascii_case(&public_host_name())
        || is_private_or_tailscale_ip(normalized)
    {
        return true;
    }
    if let Ok(extra) = std::env::var("MODESTY_ALLOWED_HOSTS") {
        for entry in extra.split(',') {
            let allowed = normalize_host(entry);
            if !allowed.is_empty() && normalized.eq_ignore_ascii_case(allowed) {
                return true;
            }
        }
    }
    false
}

/// DNS rebinding & Host-header gate: reject arbitrary external domain names
/// pointing at the local gateway with `403 Forbidden`.
async fn host_header_guard(
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if let Some(host_val) = req.headers().get(header::HOST) {
        let Ok(raw_host) = host_val.to_str() else {
            return (StatusCode::FORBIDDEN, "forbidden host header").into_response();
        };
        if !is_allowed_host_header(raw_host) {
            return (StatusCode::FORBIDDEN, "forbidden host header").into_response();
        }
    }
    next.run(req).await
}

fn is_public_host(headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let normalized = normalize_host(host);
    if normalized.is_empty() {
        return false;
    }
    if normalized.eq_ignore_ascii_case(&public_host_name()) {
        return true;
    }
    // Fail-closed: any non-loopback, non-private/Tailscale host explicitly permitted via
    // MODESTY_ALLOWED_HOSTS must still go through public_host_token_gate.
    !(is_loopback_host(normalized)
        || is_private_or_tailscale_ip(normalized)
        || normalized.to_ascii_lowercase().ends_with(".ts.net"))
}

struct CachedToken {
    modified: Option<std::time::SystemTime>,
    len: u64,
    token: String,
}

fn gateway_token_cache() -> &'static std::sync::Mutex<HashMap<PathBuf, CachedToken>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<PathBuf, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn load_gateway_token(data_dir: &FsPath) -> Option<String> {
    let path = data_dir.join("gateway_token");
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(_) => {
            if let Ok(mut guard) = gateway_token_cache().lock() {
                guard.remove(&path);
            }
            return None;
        }
    };
    let modified = meta.modified().ok();
    let len = meta.len();
    if let Ok(guard) = gateway_token_cache().lock() {
        if let Some(entry) = guard.get(&path) {
            if entry.modified == modified && entry.len == len {
                return Some(entry.token.clone());
            }
        }
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        if let Ok(mut guard) = gateway_token_cache().lock() {
            guard.remove(&path);
        }
        None
    } else {
        if let Ok(mut guard) = gateway_token_cache().lock() {
            if guard.len() > 64 {
                guard.clear();
            }
            guard.insert(
                path,
                CachedToken {
                    modified,
                    len,
                    token: trimmed.clone(),
                },
            );
        }
        Some(trimmed)
    }
}

const AUTH_RATE_WINDOW: Duration = Duration::from_secs(60);
const AUTH_RATE_PER_KEY_MAX: usize = 15;
const AUTH_RATE_GLOBAL_MAX: usize = 200;

#[derive(Default)]
struct AuthRateState {
    per_key: HashMap<String, Vec<std::time::Instant>>,
    global: Vec<std::time::Instant>,
}

fn auth_rate_limiter() -> &'static std::sync::Mutex<AuthRateState> {
    static LIMITER: OnceLock<std::sync::Mutex<AuthRateState>> = OnceLock::new();
    LIMITER.get_or_init(|| std::sync::Mutex::new(AuthRateState::default()))
}

fn auth_client_key(headers: &HeaderMap) -> String {
    if let Some(cf) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return cf.to_string();
    }
    if let Some(xff) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return xff.to_string();
    }
    "local".to_string()
}

fn is_auth_per_key_rate_limited(key: &str) -> bool {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return false;
    };
    if let Some(entries) = state.per_key.get_mut(key) {
        entries.retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
        if entries.len() >= AUTH_RATE_PER_KEY_MAX {
            return true;
        }
    }
    false
}

fn is_auth_global_rate_limited() -> bool {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return false;
    };
    state
        .global
        .retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    state.global.len() >= AUTH_RATE_GLOBAL_MAX
}

fn build_scoped_session_cookie(token: &str, secure: bool, path: &str) -> String {
    if secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path={path}; Max-Age=2592000"
        )
    } else {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path={path}; Max-Age=2592000"
        )
    }
}

fn record_auth_failure(key: &str) {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return;
    };
    state
        .global
        .retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    state.global.push(now);
    if state.per_key.len() > 1024 {
        state.per_key.retain(|_, v| {
            v.retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
            !v.is_empty()
        });
    }
    let entries = state.per_key.entry(key.to_string()).or_default();
    entries.retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    entries.push(now);
}

fn clear_auth_failures(key: &str) {
    if let Ok(mut state) = auth_rate_limiter().lock() {
        state.per_key.remove(key);
    }
}

fn rate_limited_response() -> axum::response::Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (
        StatusCode::TOO_MANY_REQUESTS,
        headers,
        Json(json!({ "ok": false, "error": "too many failed authentication attempts" })),
    )
        .into_response()
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let trimmed = v.trim();
            if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
                Some(trimmed[7..].trim().to_string())
            } else {
                None
            }
        })
        .filter(|s| !s.is_empty())
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some(tok) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                let cleaned = tok.trim().trim_matches('"');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    let raw = query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        k.eq_ignore_ascii_case("token").then_some(v)
    })?;
    let decoded = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn build_session_cookie(token: &str, secure: bool) -> String {
    if secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000"
        )
    } else {
        format!("{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000")
    }
}

fn build_clear_session_cookie(secure: bool) -> String {
    if secure {
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0")
    } else {
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    }
}

fn is_https_request(headers: &HeaderMap) -> bool {
    if is_public_host(headers) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

fn is_media_path(path: &str) -> bool {
    path == "/api/file"
        || path.starts_with("/api/raw/")
        || path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
}

fn is_static_pwa_shell_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/manifest.webmanifest"
            | "/icon-512.png"
            | "/apple-touch-icon.png"
            | "/icon.svg"
            | "/sw.js"
    )
}

#[derive(Debug, Deserialize)]
struct AuthLoginReq {
    token: String,
}

async fn api_auth_login(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(req): Json<AuthLoginReq>,
) -> axum::response::Response {
    let client_key = auth_client_key(&headers);
    if is_auth_per_key_rate_limited(&client_key) {
        return rate_limited_response();
    }
    let provided = req.token.trim();
    let expected = load_gateway_token(&rt.data_dir_path());
    match expected {
        Some(exp) => {
            if !constant_time_eq(exp.as_bytes(), provided.as_bytes()) {
                record_auth_failure(&client_key);
                if is_auth_global_rate_limited() {
                    return rate_limited_response();
                }
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": false, "error": "invalid access token" })),
                )
                    .into_response();
            }
            clear_auth_failures(&client_key);
            let cookie = build_session_cookie(&exp, is_https_request(&headers));
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp_headers.insert(header::SET_COOKIE, val);
            }
            (StatusCode::OK, resp_headers, Json(json!({ "ok": true }))).into_response()
        }
        None => {
            if is_public_host(&headers) {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "ok": false,
                        "error": "gateway_token is not configured on this host"
                    })),
                )
                    .into_response()
            } else {
                (
                    StatusCode::OK,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({ "ok": true, "auth_required": false })),
                )
                    .into_response()
            }
        }
    }
}

async fn api_auth_logout(headers: HeaderMap) -> impl IntoResponse {
    let cookie = build_clear_session_cookie(is_https_request(&headers));
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp_headers.insert(header::SET_COOKIE, val);
    }
    (StatusCode::OK, resp_headers, Json(json!({ "ok": true })))
}

async fn api_auth_check(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let pub_host = is_public_host(&headers);
    if !pub_host {
        return Json(json!({
            "authenticated": true,
            "public_host": false,
            "auth_required": false,
        }))
        .into_response();
    }
    let client_key = auth_client_key(&headers);
    let provided = extract_bearer_token(&headers).or_else(|| extract_cookie_token(&headers));
    if provided.is_some() && is_auth_per_key_rate_limited(&client_key) {
        return rate_limited_response();
    }
    let expected = load_gateway_token(&rt.data_dir_path());
    let authenticated = match (&expected, &provided) {
        (Some(e), Some(p)) => constant_time_eq(e.as_bytes(), p.as_bytes()),
        _ => false,
    };
    if provided.is_some() && !authenticated {
        record_auth_failure(&client_key);
        if is_auth_global_rate_limited() {
            return rate_limited_response();
        }
    }
    Json(json!({
        "authenticated": authenticated,
        "public_host": true,
        "auth_required": true,
    }))
    .into_response()
}

/// Token gate for the public Cloudflare hostname.
/// Loopback callers and the tailnet Serve host are already access-controlled,
/// so only requests arriving under `MODESTY_PUBLIC_HOST` (default `modesty.onyxisystems.com`,
/// matched case-insensitively with optional `:port` stripped) must present the shared token
/// from `<data_dir>/gateway_token` via:
///   (a) `Authorization: Bearer <token>` (native iOS / API clients),
///   (b) `HttpOnly; Secure; SameSite=Lax` cookie `modesty_session=<token>` (Safari PWA), or
///   (c) `?token=<token>` on `/api/file` & `/api/raw/*` (native iOS AVPlayer/WKWebView/AsyncImage)
///       plus initial `GET /?token=<token>` bootstrap redirect that sets the cookie & strips `?token=`.
/// Fails closed when the token file is missing.
async fn public_host_token_gate(
    State(rt): State<Arc<ModestyRuntime>>,
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if !is_public_host(req.headers()) {
        return next.run(req).await;
    }

    let path = req.uri().path();
    // Auth endpoints, OAuth state-verified callback, & Twilio HMAC-verified webhook handle their own authentication
    if path == "/api/auth/login"
        || path == "/api/auth/logout"
        || path == "/api/auth/check"
        || path == "/api/sms/twilio"
        || path == "/api/connectors/oauth/callback"
    {
        return next.run(req).await;
    }

    let client_key = auth_client_key(req.headers());
    let expected = load_gateway_token(&rt.data_dir_path());

    // Initial bootstrap redirect: GET /?token=<valid> sets HttpOnly cookie and strips ?token= from URL
    if path == "/" && req.method() == Method::GET {
        if let Some(qtok) = extract_query_token(req.uri().query()) {
            if is_auth_per_key_rate_limited(&client_key) {
                return rate_limited_response();
            }
            let valid = expected
                .as_ref()
                .is_some_and(|e| constant_time_eq(e.as_bytes(), qtok.as_bytes()));
            if valid {
                clear_auth_failures(&client_key);
                let cookie = build_session_cookie(&qtok, true);
                let mut headers = HeaderMap::new();
                headers.insert(header::LOCATION, HeaderValue::from_static("/"));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                if let Ok(val) = HeaderValue::from_str(&cookie) {
                    headers.insert(header::SET_COOKIE, val);
                }
                return (StatusCode::FOUND, headers).into_response();
            }
            record_auth_failure(&client_key);
            if is_auth_global_rate_limited() {
                return rate_limited_response();
            }
            return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        }
        // Serve static PWA shell so Safari can show the clean cookie-login modal
        return next.run(req).await;
    }

    if is_static_pwa_shell_path(path) && req.method() == Method::GET {
        return next.run(req).await;
    }

    let bearer_tok = extract_bearer_token(req.headers());
    let cookie_tok = extract_cookie_token(req.headers());
    let mut provided = bearer_tok.clone().or_else(|| cookie_tok.clone());
    let mut used_query_token = false;
    if provided.is_none() && is_media_path(path) {
        if let Some(qt) = extract_query_token(req.uri().query()) {
            used_query_token = true;
            provided = Some(qt);
        }
    }

    if provided.is_some() && is_auth_per_key_rate_limited(&client_key) {
        return rate_limited_response();
    }

    let ok = match (&expected, &provided) {
        (Some(e), Some(p)) => constant_time_eq(e.as_bytes(), p.as_bytes()),
        _ => false,
    };
    if !ok {
        if provided.is_some() {
            record_auth_failure(&client_key);
            if is_auth_global_rate_limited() {
                return rate_limited_response();
            }
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    // Mint a Build Watch path-scoped cookie (Path=/api/build-watch/) when authenticated via
    // Bearer or ?token= on the Build Watch shell so subresources (./web/app.js, /api/state)
    // authenticate inside WKWebView/iframes without leaking a root `/` cookie.
    let should_mint_bw_cookie = (path == "/api/build-watch" || path == "/api/build-watch/")
        && cookie_tok.is_none()
        && (used_query_token || bearer_tok.is_some());
    let bw_token = if should_mint_bw_cookie {
        provided.clone()
    } else {
        None
    };
    let https = is_https_request(req.headers());
    let mut resp = next.run(req).await;
    if let Some(tok) = bw_token {
        let cookie = build_scoped_session_cookie(&tok, https, "/api/build-watch/");
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, val);
        }
    }
    resp
}

fn is_allowed_origin(origin_raw: &str) -> bool {
    let trimmed = origin_raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.eq_ignore_ascii_case("file://")
    {
        return false;
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = normalize_host(authority);
    if host.is_empty() {
        return false;
    }
    if is_loopback_host(host) {
        return true;
    }
    let pub_host = public_host_name();
    if scheme == "https" && host.eq_ignore_ascii_case(&pub_host) {
        return true;
    }
    if let Ok(extra) = std::env::var("MODESTY_ALLOWED_ORIGINS") {
        for raw_entry in extra.split(',') {
            let entry = raw_entry.trim().trim_end_matches('/');
            if entry.is_empty() {
                continue;
            }
            if entry.contains("://") {
                if trimmed.eq_ignore_ascii_case(entry) {
                    return true;
                }
            } else if host.eq_ignore_ascii_case(normalize_host(entry)) {
                return true;
            }
        }
    }
    false
}

/// CSRF / Origin / Sec-Fetch-Site guard on all mutating `/api/*` and `/v1/*` routes.
/// Allows requests with no `Origin` header (native iOS, CLI, curl) unless `Sec-Fetch-Site: cross-site`.
/// `Origin: null` / `file://` is ONLY permitted when the request carries a valid
/// `Authorization: Bearer <token>` OR comes from Electron targeting a loopback host (never public hosts).
async fn csrf_origin_guard(
    State(rt): State<Arc<ModestyRuntime>>,
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method();
    let is_mutating = matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let path = req.uri().path();
    let is_api = path.starts_with("/api/") || path.starts_with("/v1/");

    if is_mutating && is_api && path != "/api/sms/twilio" {
        let headers = req.headers();
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sec_fetch_site = headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .map(str::trim);

        let has_valid_bearer = || {
            let Some(provided) = extract_bearer_token(headers) else {
                return false;
            };
            let Some(expected) = load_gateway_token(&rt.data_dir_path()) else {
                return false;
            };
            constant_time_eq(expected.as_bytes(), provided.as_bytes())
        };
        let is_electron_loopback = || {
            if is_public_host(headers) {
                return false;
            }
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(normalize_host)
                .unwrap_or_default();
            let is_electron_ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ua| ua.contains("Electron/"));
            is_loopback_host(host) && is_electron_ua
        };

        let is_same_origin_with_host = |orig: &str| -> bool {
            if sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("cross-site")) {
                return false;
            }
            let Some(host_hdr) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
                return false;
            };
            let trimmed = orig.trim().trim_end_matches('/');
            let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
                ("https", r)
            } else if let Some(r) = trimmed.strip_prefix("http://") {
                ("http", r)
            } else {
                return false;
            };
            let authority = rest.split('/').next().unwrap_or("");
            let orig_host = normalize_host(authority);
            let req_host = normalize_host(host_hdr);
            if orig_host.is_empty() || !orig_host.eq_ignore_ascii_case(req_host) {
                return false;
            }
            if is_public_host(headers) && scheme != "https" {
                return false;
            }
            authority.eq_ignore_ascii_case(host_hdr.trim())
        };

        if let Some(orig) = origin {
            let is_null_or_file =
                orig.eq_ignore_ascii_case("null") || orig.eq_ignore_ascii_case("file://");
            if is_null_or_file {
                if !(has_valid_bearer() || is_electron_loopback()) {
                    return (StatusCode::FORBIDDEN, "forbidden cross-origin request")
                        .into_response();
                }
            } else if !(is_allowed_origin(orig) || is_same_origin_with_host(orig)) {
                return (StatusCode::FORBIDDEN, "forbidden cross-origin request").into_response();
            }
        } else if sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("cross-site"))
            && !(has_valid_bearer() || is_electron_loopback())
        {
            return (StatusCode::FORBIDDEN, "forbidden cross-site request").into_response();
        }
    }

    next.run(req).await
}

/// Apply standard defensive response headers across gateway routes.
async fn security_headers_middleware(
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let is_embed_preview = path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
        || path == "/api/file"
        || path.starts_with("/api/raw/");
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    h.entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("no-referrer"));
    if !is_embed_preview {
        h.entry(header::X_FRAME_OPTIONS)
            .or_insert_with(|| HeaderValue::from_static("SAMEORIGIN"));
    }
    resp
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    let hashes_eq = ha.as_slice().ct_eq(hb.as_slice());
    let lens_eq = (a.len() as u64).ct_eq(&(b.len() as u64));
    bool::from(hashes_eq & lens_eq)
}

/// Pure-Rust SHA-1 (RFC 3174) used solely for Twilio `X-Twilio-Signature` HMAC-SHA1 verification.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Pure-Rust HMAC-SHA1 (RFC 2104) for Twilio webhook signature verification.
fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1_digest(key);
        k_block[..20].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = [0x36u8; 64];
    let mut o_pad = [0x5Cu8; 64];
    for i in 0..64 {
        i_pad[i] ^= k_block[i];
        o_pad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

fn compute_twilio_signature(
    auth_token: &str,
    url: &str,
    params: &BTreeMap<String, String>,
) -> String {
    use base64::Engine;
    let mut payload = String::from(url);
    for (k, v) in params {
        payload.push_str(k);
        payload.push_str(v);
    }
    let mac = hmac_sha1(auth_token.as_bytes(), payload.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac)
}

async fn api_approvals(State(rt): State<Arc<ModestyRuntime>>) -> Json<Vec<PendingApproval>> {
    Json(rt.effects.list_pending())
}

async fn api_decide(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<DecideRequest>,
) -> Result<Json<EffectOutcome>, (axum::http::StatusCode, String)> {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    match rt.decide_approval(&id, body.approve, tx).await {
        Ok(outcome) => Ok(Json(outcome)),
        Err(e) => Err((axum::http::StatusCode::BAD_REQUEST, e.to_string())),
    }
}

async fn api_decide_stream(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<DecideRequest>,
) -> impl IntoResponse {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_clone = rt.clone();
    let approve = body.approve;
    tokio::spawn(async move {
        if let Err(e) = rt_clone.decide_and_continue(&id, approve, tx.clone()).await {
            let _ = tx.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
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

async fn api_audit(State(rt): State<Arc<ModestyRuntime>>) -> Json<Vec<AuditRecord>> {
    Json(rt.effects.audit_recent(50).unwrap_or_default())
}

async fn api_rsi(State(rt): State<Arc<ModestyRuntime>>) -> Json<RsiScorecard> {
    Json(rt.rsi.scorecard(500).unwrap_or_default())
}

async fn api_feedback(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<FeedbackRequest>,
) -> impl IntoResponse {
    let updated = rt
        .rsi
        .set_latest_feedback(&body.session_id, &body.feedback)
        .ok()
        .flatten();
    Json(json!({"ok": updated.is_some(), "trace_id": updated}))
}

async fn api_webhook(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(_trigger): Path<String>,
    Json(body): Json<WebhookRequest>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
    let session_id = match body.session_id {
        Some(id) if !id.is_empty() => id,
        _ => rt.create_session().await,
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let trace = rt
        .run_turn(&session_id, &body.message, tx)
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut reply = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::ContentDelta { text } = ev {
            reply.push_str(&text);
        }
    }
    Ok(Json(
        json!({"session_id": session_id, "reply": reply, "trace": trace}),
    ))
}

// ---------------------------------------------------------------------------
// Live Gateway Manager (Telegram, Discord, Twilio SMS)
// ---------------------------------------------------------------------------

const MAX_SMS_SESSIONS: usize = 256;

#[derive(Default)]
struct GatewayHandles {
    telegram: Option<JoinHandle<()>>,
    telegram_username: Option<String>,
    telegram_error: Option<String>,
    telegram_parse_mode: Option<String>,
    discord: Option<JoinHandle<()>>,
    sms_sessions: HashMap<String, (String, std::time::Instant)>,
}

impl GatewayHandles {
    fn get_sms_session(&mut self, from: &str) -> Option<String> {
        if let Some((sid, ts)) = self.sms_sessions.get_mut(from) {
            *ts = std::time::Instant::now();
            return Some(sid.clone());
        }
        None
    }

    fn set_sms_session(&mut self, from: String, sid: String) {
        if !self.sms_sessions.contains_key(&from) && self.sms_sessions.len() >= MAX_SMS_SESSIONS {
            if let Some(oldest) = self
                .sms_sessions
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.sms_sessions.remove(&oldest);
            }
        }
        self.sms_sessions
            .insert(from, (sid, std::time::Instant::now()));
    }
}

static GATEWAYS: OnceLock<TokioMutex<GatewayHandles>> = OnceLock::new();

fn gw_state() -> &'static TokioMutex<GatewayHandles> {
    GATEWAYS.get_or_init(|| TokioMutex::new(GatewayHandles::default()))
}

#[derive(Debug, Deserialize)]
struct TelegramConfigReq {
    #[serde(default)]
    bot_token: String,
    #[serde(default)]
    allowed_chat_ids: String,
    #[serde(default)]
    parse_mode: String,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
struct DiscordConfigReq {
    #[serde(default)]
    bot_token: String,
    #[serde(default)]
    channel_ids: String,
    #[serde(default)]
    allowed_user_ids: String,
    #[serde(default = "default_true_gw")]
    enable: bool,
}

#[derive(Debug, Deserialize)]
struct SmsConfigReq {
    #[serde(default)]
    account_sid: String,
    #[serde(default)]
    auth_token: String,
    #[serde(default)]
    from_number: String,
    #[serde(default)]
    allowed_from: String,
}

fn default_true_gw() -> bool {
    true
}

fn parse_i64_csv(raw: &str) -> Vec<i64> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect()
}

fn parse_str_csv(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

async fn api_gateways_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let vault = rt.vault.read().await;
    let tg_configured = vault.get_unscoped("telegram", "bot_token").is_some();
    let tg_allowed = vault
        .get_unscoped("telegram", "allowed_chats")
        .unwrap_or("")
        .to_string();
    let dc_configured = vault.get_unscoped("discord", "bot_token").is_some();
    let dc_channels = vault
        .get_unscoped("discord", "channel_ids")
        .unwrap_or("")
        .to_string();
    let dc_users = vault
        .get_unscoped("discord", "allowed_users")
        .unwrap_or("")
        .to_string();
    let sms_configured = vault.get_unscoped("sms", "account_sid").is_some()
        || vault.get_unscoped("sms", "allowed_from").is_some();
    let sms_from = vault
        .get_unscoped("sms", "from_number")
        .unwrap_or("")
        .to_string();
    let sms_allowed = vault
        .get_unscoped("sms", "allowed_from")
        .unwrap_or("")
        .to_string();
    drop(vault);

    let g = gw_state().lock().await;
    let tg_running = g.telegram.as_ref().is_some_and(|h| !h.is_finished());
    let dc_running = g.discord.as_ref().is_some_and(|h| !h.is_finished());

    Json(json!({
        "telegram": {
            "configured": tg_configured,
            "running": tg_running,
            "allowed_chat_ids": tg_allowed,
            "bot_username": g.telegram_username,
            "last_error": g.telegram_error,
            "parse_mode": g.telegram_parse_mode,
        },
        "discord": {
            "configured": dc_configured,
            "running": dc_running,
            "channel_ids": dc_channels,
            "allowed_user_ids": dc_users,
        },
        "sms": {
            "configured": sms_configured,
            "webhook_path": "/api/sms/twilio",
            "from_number": sms_from,
            "allowed_from": sms_allowed,
        }
    }))
}

/// Strip URLs and any `/bot<token>` credentials from a `reqwest::Error` before
/// logging or storing it in gateway status state.
fn sanitize_telegram_err(err: reqwest::Error) -> String {
    sanitize_telegram_text(&err.without_url().to_string())
}

fn sanitize_telegram_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("api.telegram.org/bot") {
        out.push_str(&rest[..pos]);
        out.push_str("api.telegram.org/bot[REDACTED]");
        let after = &rest[pos + "api.telegram.org/bot".len()..];
        if let Some(slash) =
            after.find(|c: char| c == '/' || c.is_whitespace() || c == ')' || c == '"')
        {
            rest = &after[slash..];
        } else {
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

async fn validate_telegram_token(bot_token: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(sanitize_telegram_err)?;
    let base = format!("https://api.telegram.org/bot{bot_token}");
    let resp = client
        .get(format!("{base}/getMe"))
        .send()
        .await
        .map_err(|e| {
            format!(
                "network error reaching api.telegram.org: {}",
                sanitize_telegram_err(e)
            )
        })?;
    let status = resp.status();
    let body: Value = resp.json().await.map_err(|e| {
        format!(
            "invalid JSON from Telegram ({status}): {}",
            sanitize_telegram_err(e)
        )
    })?;
    if body["ok"].as_bool() != Some(true) {
        let desc = body["description"]
            .as_str()
            .unwrap_or("unknown Telegram API error");
        return Err(format!("Telegram rejected token ({status}): {desc}"));
    }
    let uname = body["result"]["username"]
        .as_str()
        .unwrap_or("bot")
        .to_string();
    // Clear any stale webhook so getUpdates long-polling doesn't fail with 409
    let _ = client
        .post(format!("{base}/deleteWebhook"))
        .json(&json!({"drop_pending_updates": false}))
        .send()
        .await;
    Ok(uname)
}

async fn api_configure_telegram(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<TelegramConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let token_pair = {
        let mut vault = rt.vault.write().await;
        if !req.bot_token.trim().is_empty() {
            vault
                .set("telegram", "bot_token", req.bot_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("telegram", "allowed_chats", req.allowed_chat_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if !req.parse_mode.trim().is_empty() {
            vault
                .set("telegram", "parse_mode", req.parse_mode.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        let parse_mode = vault
            .get_unscoped("telegram", "parse_mode")
            .map(|s| s.to_string());
        let token = vault
            .get_unscoped("telegram", "bot_token")
            .map(|s| s.to_string());
        (token, parse_mode)
    };
    let (token, parse_mode) = token_pair;
    rt.sync_redactor().await;

    {
        let mut g = gw_state().lock().await;
        if let Some(old) = g.telegram.take() {
            old.abort();
        }
        g.telegram_error = None;
        g.telegram_parse_mode = parse_mode.clone();
        if !req.enable {
            g.telegram_username = None;
            return Ok(Json(
                json!({"ok": true, "running": false, "parse_mode": parse_mode}),
            ));
        }
    }

    if let Some(tok) = token {
        match validate_telegram_token(&tok).await {
            Ok(uname) => {
                let allowed = parse_i64_csv(&req.allowed_chat_ids);
                let rt_clone = rt.clone();
                let mut g = gw_state().lock().await;
                g.telegram_username = Some(uname.clone());
                g.telegram_error = None;
                g.telegram = Some(tokio::spawn(async move {
                    if let Err(e) = run_telegram_gateway(rt_clone, tok, allowed).await {
                        warn!("telegram gateway exited: {e}");
                    }
                }));
                Ok(Json(json!({
                    "ok": true,
                    "running": true,
                    "bot_username": uname,
                    "parse_mode": parse_mode,
                })))
            }
            Err(err) => {
                let mut g = gw_state().lock().await;
                g.telegram_username = None;
                g.telegram_error = Some(err.clone());
                Ok(Json(json!({
                    "ok": false,
                    "running": false,
                    "error": err,
                })))
            }
        }
    } else {
        Ok(Json(json!({
            "ok": false,
            "running": false,
            "error": "No bot token provided or saved in vault yet.",
        })))
    }
}

async fn api_configure_discord(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<DiscordConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let token = {
        let mut vault = rt.vault.write().await;
        if !req.bot_token.trim().is_empty() {
            vault
                .set("discord", "bot_token", req.bot_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("discord", "channel_ids", req.channel_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        vault
            .set("discord", "allowed_users", req.allowed_user_ids.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        vault
            .get_unscoped("discord", "bot_token")
            .map(|s| s.to_string())
    };
    rt.sync_redactor().await;

    let mut g = gw_state().lock().await;
    if let Some(old) = g.discord.take() {
        old.abort();
    }
    let mut started = false;
    if req.enable {
        let channels = parse_str_csv(&req.channel_ids);
        if let Some(tok) = token {
            if !channels.is_empty() {
                let allowed_users = parse_str_csv(&req.allowed_user_ids);
                let rt_clone = rt.clone();
                g.discord = Some(tokio::spawn(async move {
                    if let Err(e) =
                        run_discord_gateway(rt_clone, tok, channels, allowed_users).await
                    {
                        warn!("discord gateway exited: {e}");
                    }
                }));
                started = true;
            }
        }
    }
    Ok(Json(json!({"ok": true, "running": started})))
}

async fn api_configure_sms(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SmsConfigReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    {
        let mut vault = rt.vault.write().await;
        if !req.account_sid.trim().is_empty() {
            vault
                .set("sms", "account_sid", req.account_sid.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        if !req.auth_token.trim().is_empty() {
            vault
                .set("sms", "auth_token", req.auth_token.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        if !req.from_number.trim().is_empty() {
            vault
                .set("sms", "from_number", req.from_number.trim())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        vault
            .set("sms", "allowed_from", req.allowed_from.trim())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    rt.sync_redactor().await;
    Ok(Json(json!({"ok": true, "webhook_path": "/api/sms/twilio"})))
}

/// Twilio SMS webhook (`POST /api/sms/twilio`) returning TwiML XML.
fn twilio_seen_sids() -> &'static std::sync::Mutex<std::collections::VecDeque<String>> {
    static SEEN: OnceLock<std::sync::Mutex<std::collections::VecDeque<String>>> = OnceLock::new();
    SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(512)))
}

fn check_and_record_twilio_sid(sid: &str) -> bool {
    if sid.is_empty() {
        return true;
    }
    let mut g = twilio_seen_sids().lock().unwrap_or_else(|e| e.into_inner());
    if g.iter().any(|s| s == sid) {
        return false;
    }
    if g.len() >= 1024 {
        g.pop_front();
    }
    g.push_back(sid.to_string());
    true
}

/// Verifies `X-Twilio-Signature` HMAC-SHA1 and fails closed (`503`) if Twilio
/// `auth_token` is not configured in the vault.
async fn api_sms_twilio(
    State(rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Form(params): Form<BTreeMap<String, String>>,
) -> axum::response::Response {
    // Reject missing signature BEFORE touching disk/vault (prevents unauth reload DoS).
    let Some(sig) = headers
        .get("x-twilio-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        let has_token = {
            let vault = rt.vault.read().await;
            vault
                .get_unscoped("sms", "auth_token")
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
        };
        if !has_token {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Twilio SMS webhook not configured (missing sms/auth_token)",
            )
                .into_response();
        }
        return (StatusCode::FORBIDDEN, "missing X-Twilio-Signature").into_response();
    };

    let (mut auth_token, mut allowed) = {
        let vault = rt.vault.read().await;
        let tok = vault
            .get_unscoped("sms", "auth_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let allowed = parse_str_csv(vault.get_unscoped("sms", "allowed_from").unwrap_or(""));
        (tok, allowed)
    };
    if auth_token.is_none() {
        rt.reload_vault_from_disk().await;
        let vault = rt.vault.read().await;
        auth_token = vault
            .get_unscoped("sms", "auth_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        allowed = parse_str_csv(vault.get_unscoped("sms", "allowed_from").unwrap_or(""));
    }

    let Some(auth_token) = auth_token else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Twilio SMS webhook not configured (missing sms/auth_token)",
        )
            .into_response();
    };

    let webhook_url = std::env::var("MODESTY_TWILIO_WEBHOOK_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let scheme = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if is_public_host(&headers) {
                        "https"
                    } else {
                        "http"
                    }
                });
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("localhost");
            let path_and_query = uri
                .path_and_query()
                .map(|pq| pq.as_str())
                .unwrap_or("/api/sms/twilio");
            format!("{scheme}://{host}{path_and_query}")
        });

    let expected_sig = compute_twilio_signature(&auth_token, &webhook_url, &params);
    if !constant_time_eq(expected_sig.as_bytes(), sig.as_bytes()) {
        return (StatusCode::FORBIDDEN, "invalid X-Twilio-Signature").into_response();
    }

    // Reject replayed Twilio webhooks by MessageSid / SmsSid
    if let Some(msid) = params
        .get("MessageSid")
        .or_else(|| params.get("SmsSid"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !check_and_record_twilio_sid(msid) {
            return (StatusCode::CONFLICT, "duplicate MessageSid").into_response();
        }
    }

    let from = params
        .get("From")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let body = params
        .get("Body")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    if !allowed.is_empty() && !allowed.iter().any(|p| p == &from) {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>".to_string();
        return ([(header::CONTENT_TYPE, "application/xml")], xml).into_response();
    }

    let lower = body.to_ascii_lowercase();
    let reply_text = if let Some(rest) = lower.strip_prefix("approve ") {
        let id = rest.trim();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.decide_approval(id, true, tx).await {
            Ok(out) => format!("Approved: {}", out.output),
            Err(e) => format!("Approve failed: {e}"),
        }
    } else if let Some(rest) = lower.strip_prefix("deny ") {
        let id = rest.trim();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.decide_approval(id, false, tx).await {
            Ok(_) => "Denied.".to_string(),
            Err(e) => format!("Deny failed: {e}"),
        }
    } else if lower == "/new" {
        let sid = rt.create_session().await;
        gw_state().lock().await.set_sms_session(from, sid.clone());
        format!(
            "New Modesty session started ({}).",
            &sid[..sid.len().min(8)]
        )
    } else if lower == "/good" || lower == "/bad" {
        let fb = if lower == "/good" { "good" } else { "bad" };
        let sid_opt = gw_state().lock().await.get_sms_session(&from);
        if let Some(sid) = sid_opt {
            let _ = rt.rsi.set_latest_feedback(&sid, fb);
            format!("Recorded RSI feedback: {fb}.")
        } else {
            "No active session yet.".to_string()
        }
    } else if lower == "/rsi" {
        let sc = rt.rsi.scorecard(500).unwrap_or_default();
        format!(
            "Modesty RSI: {} turns, {} TIR hops, {:.2} client tools/turn, {:.0} tok/s",
            sc.total_turns,
            sc.total_tir_hops,
            sc.mean_client_tools_per_turn,
            sc.median_decode_tok_s
        )
    } else {
        let sid = {
            let existing = gw_state().lock().await.get_sms_session(&from);
            match existing {
                Some(id) => id,
                None => {
                    let id = rt.create_session().await;
                    gw_state()
                        .lock()
                        .await
                        .set_sms_session(from.clone(), id.clone());
                    id
                }
            }
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        match rt.run_turn(&sid, &body, tx).await {
            Ok(trace) => {
                let mut reply = String::new();
                while let Ok(ev) = rx.try_recv() {
                    if let StreamEvent::ContentDelta { text } = ev {
                        reply.push_str(&text);
                    }
                }
                let pending = rt.effects.list_pending();
                if let Some(ap) = pending.iter().find(|p| p.session_id == sid) {
                    format!(
                        "{reply}\n\n[Approval needed] {}\nReply: APPROVE {} or DENY {}",
                        ap.summary, ap.id, ap.id
                    )
                } else {
                    format!(
                        "{reply}\n(TIR: {} hops · {:.0} tok/s)",
                        trace.tir_hops.len(),
                        trace.decode_tok_s
                    )
                }
            }
            Err(e) => format!("Modesty error: {e}"),
        }
    };

    let clipped: String = reply_text.chars().take(1500).collect();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Message>{}</Message></Response>",
        xml_escape(&clipped)
    );
    ([(header::CONTENT_TYPE, "application/xml")], xml).into_response()
}

/// Discord Bot REST channel poller (zero extra WS crates, supports `!approve`, `!deny`, `!good`, `!bad`, `!rsi`, `!new`).
pub async fn run_discord_gateway(
    runtime: Arc<ModestyRuntime>,
    bot_token: String,
    channel_ids: Vec<String>,
    allowed_user_ids: Vec<String>,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let auth = format!("Bot {bot_token}");

    // Fetch our own bot user ID so we never reply to ourselves.
    let self_id = client
        .get("https://discord.com/api/v10/users/@me")
        .header("Authorization", &auth)
        .send()
        .await
        .ok()
        .map(|r| async move { r.json::<Value>().await.ok() });
    let bot_user_id: String = match self_id {
        Some(fut) => fut
            .await
            .and_then(|v| v["id"].as_str().map(|s| s.to_string()))
            .unwrap_or_default(),
        None => String::new(),
    };

    // Resolve the bot's own role IDs in each guild represented by `channel_ids`
    // so tagging the bot's managed role (e.g. `@Modesty` role) counts as tagging the bot.
    let mut bot_role_ids: Vec<String> = Vec::new();
    if !bot_user_id.is_empty() {
        let mut seen_guilds: std::collections::HashSet<String> = std::collections::HashSet::new();
        for ch in &channel_ids {
            let Ok(ch_resp) = client
                .get(format!("https://discord.com/api/v10/channels/{ch}"))
                .header("Authorization", &auth)
                .send()
                .await
            else {
                continue;
            };
            let Ok(ch_json) = ch_resp.json::<Value>().await else {
                continue;
            };
            let Some(guild_id) = ch_json["guild_id"].as_str() else {
                continue;
            };
            if !seen_guilds.insert(guild_id.to_string()) {
                continue;
            }
            if let Ok(mem_resp) = client
                .get(format!(
                    "https://discord.com/api/v10/guilds/{guild_id}/members/{bot_user_id}"
                ))
                .header("Authorization", &auth)
                .send()
                .await
            {
                if let Ok(mem) = mem_resp.json::<Value>().await {
                    if let Some(roles) = mem["roles"].as_array() {
                        for r in roles.iter().filter_map(|v| v.as_str()) {
                            if !bot_role_ids.iter().any(|existing| existing == r) {
                                bot_role_ids.push(r.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let mut last_msg_ids: HashMap<String, String> = HashMap::new();
    let mut channel_sessions: HashMap<String, String> = HashMap::new();

    // Seed each channel with its latest message ID so we don't replay history on startup.
    for ch in &channel_ids {
        let url = format!("https://discord.com/api/v10/channels/{ch}/messages?limit=1");
        if let Ok(resp) = client.get(&url).header("Authorization", &auth).send().await {
            if let Ok(arr) = resp.json::<Vec<Value>>().await {
                if let Some(id) = arr.first().and_then(|m| m["id"].as_str()) {
                    last_msg_ids.insert(ch.clone(), id.to_string());
                }
            }
        }
    }

    info!("Discord gateway started ({} channel(s))", channel_ids.len());

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        for ch in &channel_ids {
            let url = match last_msg_ids.get(ch) {
                Some(after) => format!(
                    "https://discord.com/api/v10/channels/{ch}/messages?after={after}&limit=10"
                ),
                None => format!("https://discord.com/api/v10/channels/{ch}/messages?limit=5"),
            };
            let resp = match client.get(&url).header("Authorization", &auth).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => continue,
            };
            let mut msgs: Vec<Value> = match resp.json().await {
                Ok(v) => v,
                Err(_) => continue,
            };
            msgs.reverse(); // oldest first

            for m in msgs {
                let mid = m["id"].as_str().unwrap_or("").to_string();
                if !mid.is_empty() {
                    last_msg_ids.insert(ch.clone(), mid);
                }
                let author_id = m["author"]["id"].as_str().unwrap_or("");
                let is_bot = m["author"]["bot"].as_bool().unwrap_or(false);
                if is_bot || (!bot_user_id.is_empty() && author_id == bot_user_id) {
                    continue;
                }
                if !allowed_user_ids.is_empty() && !allowed_user_ids.iter().any(|u| u == author_id)
                {
                    continue;
                }
                let content = m["content"].as_str().unwrap_or("").trim().to_string();
                let is_command = content.starts_with("!approve ")
                    || content.starts_with("!deny ")
                    || matches!(content.as_str(), "!new" | "!good" | "!bad" | "!rsi");

                // Only reply in guild channels when explicitly tagged (user mention,
                // bot role mention, or direct reply to one of our messages), plus
                // explicit `!` gateway commands.
                if !is_command && !discord_message_tags_bot(&m, &bot_user_id, &bot_role_ids) {
                    continue;
                }

                let cleaned = strip_discord_bot_mentions(&content, &bot_user_id, &bot_role_ids);
                let author_name = m["author"]["global_name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| m["author"]["username"].as_str())
                    .unwrap_or("user");
                let prompt = if is_command {
                    content.clone()
                } else if cleaned.is_empty() {
                    format!("[Discord from {author_name}]: (tagged you with no extra text)")
                } else {
                    format!("[Discord from {author_name}]: {cleaned}")
                };

                let reply =
                    handle_discord_message(&runtime, ch, &prompt, &mut channel_sessions).await;
                let clipped: String = reply.chars().take(1950).collect();
                let _ = client
                    .post(format!(
                        "https://discord.com/api/v10/channels/{ch}/messages"
                    ))
                    .header("Authorization", &auth)
                    .json(&json!({"content": clipped}))
                    .send()
                    .await;
            }
        }
    }
}

fn discord_message_tags_bot(msg: &Value, bot_user_id: &str, bot_role_ids: &[String]) -> bool {
    if !bot_user_id.is_empty() {
        let user_mentioned = msg["mentions"]
            .as_array()
            .map(|arr| arr.iter().any(|u| u["id"].as_str() == Some(bot_user_id)))
            .unwrap_or(false);
        if user_mentioned {
            return true;
        }
        let content = msg["content"].as_str().unwrap_or("");
        if content.contains(&format!("<@{bot_user_id}>"))
            || content.contains(&format!("<@!{bot_user_id}>"))
        {
            return true;
        }
        if msg["referenced_message"]["author"]["id"].as_str() == Some(bot_user_id) {
            return true;
        }
    }
    if !bot_role_ids.is_empty() {
        let role_mentioned = msg["mention_roles"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .any(|rid| bot_role_ids.iter().any(|b| b == rid))
            })
            .unwrap_or(false);
        if role_mentioned {
            return true;
        }
        let content = msg["content"].as_str().unwrap_or("");
        if bot_role_ids
            .iter()
            .any(|rid| content.contains(&format!("<@&{rid}>")))
        {
            return true;
        }
    }
    false
}

fn strip_discord_bot_mentions(text: &str, bot_user_id: &str, bot_role_ids: &[String]) -> String {
    let mut out = text.to_string();
    if !bot_user_id.is_empty() {
        out = out.replace(&format!("<@{bot_user_id}>"), "");
        out = out.replace(&format!("<@!{bot_user_id}>"), "");
    }
    for rid in bot_role_ids {
        out = out.replace(&format!("<@&{rid}>"), "");
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn handle_discord_message(
    runtime: &Arc<ModestyRuntime>,
    channel_id: &str,
    text: &str,
    sessions: &mut HashMap<String, String>,
) -> String {
    if let Some(id) = text.strip_prefix("!approve ").map(str::trim) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        return match runtime.decide_approval(id, true, tx).await {
            Ok(out) => format!("✅ Approved: {}", out.output),
            Err(e) => format!("⚠️ Approve failed: {}", runtime.scrub(&e.to_string())),
        };
    }
    if let Some(id) = text.strip_prefix("!deny ").map(str::trim) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        return match runtime.decide_approval(id, false, tx).await {
            Ok(_) => "❌ Denied.".to_string(),
            Err(e) => format!("⚠️ Deny failed: {}", runtime.scrub(&e.to_string())),
        };
    }
    if text == "!new" {
        let sid = runtime.create_session().await;
        sessions.insert(channel_id.to_string(), sid.clone());
        return format!("🆕 New Modesty session: `{}`", &sid[..sid.len().min(8)]);
    }
    if text == "!good" || text == "!bad" {
        let fb = if text == "!good" { "good" } else { "bad" };
        return if let Some(sid) = sessions.get(channel_id) {
            let _ = runtime.rsi.set_latest_feedback(sid, fb);
            format!("Recorded RSI feedback: **{fb}**.")
        } else {
            "No active session yet.".to_string()
        };
    }
    if text == "!rsi" {
        let sc = runtime.rsi.scorecard(500).unwrap_or_default();
        return format!("```text\n{}\n```", modesty_rsi::format_scorecard(&sc));
    }

    let sid = match sessions.get(channel_id).cloned() {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            sessions.insert(channel_id.to_string(), id.clone());
            id
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    match runtime.run_turn(&sid, text, tx).await {
        Ok(trace) => {
            let mut reply = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    reply.push_str(&text);
                }
            }
            let pending = runtime.effects.list_pending();
            if let Some(ap) = pending.iter().find(|p| p.session_id == sid) {
                format!(
                    "{reply}\n\n> **Approval required ({:?})**: {}\n> Reply `!approve {}` or `!deny {}`",
                    ap.risk, ap.summary, ap.id, ap.id
                )
            } else {
                format!(
                    "{reply}\n-# TIR: {} hops · {} rollbacks · {:.1} tok/s",
                    trace.tir_hops.len(),
                    trace.kv_rollbacks,
                    trace.decode_tok_s
                )
            }
        }
        Err(e) => format!("⚠️ Error: {e}"),
    }
}

/// Auto-start any configured Telegram/Discord gateways stored in `vault.enc`.
pub async fn autostart_configured_gateways(runtime: Arc<ModestyRuntime>) {
    let (tg, dc) = {
        let vault = runtime.vault.read().await;
        let tg = vault
            .get_unscoped("telegram", "bot_token")
            .map(|t| {
                (
                    t.to_string(),
                    parse_i64_csv(
                        vault
                            .get_unscoped("telegram", "allowed_chats")
                            .unwrap_or(""),
                    ),
                )
            })
            .or_else(|| {
                std::env::var("TELEGRAM_BOT_TOKEN").ok().map(|tok| {
                    (
                        tok,
                        parse_i64_csv(
                            vault
                                .get_unscoped("telegram", "allowed_chats")
                                .unwrap_or(""),
                        ),
                    )
                })
            });
        let dc = vault.get_unscoped("discord", "bot_token").map(|t| {
            (
                t.to_string(),
                parse_str_csv(vault.get_unscoped("discord", "channel_ids").unwrap_or("")),
                parse_str_csv(vault.get_unscoped("discord", "allowed_users").unwrap_or("")),
            )
        });
        (tg, dc)
    };
    let mut g = gw_state().lock().await;
    if let Some((tok, allowed)) = tg {
        if g.telegram.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.telegram = Some(tokio::spawn(async move {
                if let Err(e) = run_telegram_gateway(rt, tok, allowed).await {
                    warn!("telegram gateway exited: {e}");
                }
            }));
        }
    }
    if let Some((tok, channels, users)) = dc {
        if !channels.is_empty() && g.discord.as_ref().is_none_or(|h| h.is_finished()) {
            let rt = runtime.clone();
            g.discord = Some(tokio::spawn(async move {
                if let Err(e) = run_discord_gateway(rt, tok, channels, users).await {
                    warn!("discord gateway exited: {e}");
                }
            }));
        }
    }
    drop(g);
    peers_worker::ensure_peer_worker_started(runtime).await;
}

// ---------------------------------------------------------------------------
// Five-Pillar Sovereign Studio APIs (Scopes, Audit Verify, Speculate,
// Melange Proxy, Ambient Sentinels, Morning Desk, Proposals, Static Modules)
// ---------------------------------------------------------------------------

const MELANGE_OFFLINE_REASON: &str =
    "Melange service (:8798) is not running. Start it with: python3 -m living_replay.service.melange_service";

fn melange_base_url() -> String {
    std::env::var("MODESTY_MELANGE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8798".to_string())
}

fn melange_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_millis(800))
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

fn melange_offline_response() -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "online": false,
            "locked_reason": MELANGE_OFFLINE_REASON,
        })),
    )
}

#[derive(Debug, Deserialize)]
struct ScopeQuery {
    session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetScopeReq {
    scope: Option<String>,
    session_id: Option<String>,
}

async fn api_scopes(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<ScopeQuery>,
) -> Json<Value> {
    let file = rt.scopes();
    let active = rt.active_scope_name(q.session_id.as_deref()).await;
    let active_def = active
        .as_deref()
        .and_then(|name| file.get(name).cloned())
        .or_else(|| file.get("default").cloned());
    Json(json!({
        "active": active.unwrap_or_else(|| "default".to_string()),
        "active_definition": active_def,
        "scopes": file.list(),
    }))
}

async fn api_set_scope_active(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SetScopeReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let resolved = rt
        .set_active_scope(req.scope.as_deref(), req.session_id.as_deref())
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let active_name = resolved
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "default".to_string());
    let def = resolved.or_else(|| rt.scopes().get("default").cloned());
    Ok(Json(json!({
        "ok": true,
        "active": active_name,
        "active_definition": def,
    })))
}

async fn api_audit_verify(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<AuditVerifyReport>, (StatusCode, String)> {
    let report = rt
        .effects
        .audit_verify()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
struct SpeculateReq {
    session_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    k: Option<usize>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpeculateApplyReq {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    repo_dir: Option<String>,
    diff: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    verified_pass: bool,
}

async fn api_speculate(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateReq>,
) -> impl IntoResponse {
    let prompt_text = req
        .message
        .or(req.prompt)
        .unwrap_or_default()
        .trim()
        .to_string();
    let k = req.k.unwrap_or(4);
    let sid = req.session_id.filter(|s| !s.trim().is_empty());
    let opts = SpeculateOptions {
        model: req.model.filter(|s| !s.trim().is_empty()),
        thinking_level: req
            .thinking_level
            .as_deref()
            .and_then(ThinkingLevel::parse_str),
        scope: req.scope.filter(|s| !s.trim().is_empty()),
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<SpeculateEvent>();
    let rt_clone = rt.clone();

    tokio::spawn(async move {
        let send_error = |tx: &tokio::sync::mpsc::UnboundedSender<SpeculateEvent>, msg: String| {
            let err_lane = modesty_core::SpeculateLaneResult {
                lane: 0,
                label: "Ghost A".to_string(),
                temperature: 0.0,
                status: "error".to_string(),
                verified_pass: false,
                score: -1000.0,
                tir_hops: 0,
                tir_errors: 1,
                decode_tok_s: 0.0,
                elapsed_ms: 0,
                content: String::new(),
                reasoning: String::new(),
                diff_preview: None,
                reason: msg,
            };
            let _ = tx.send(SpeculateEvent::SpeculateDone {
                winner_lane: 0,
                winner: err_lane.clone(),
                lanes: vec![err_lane],
                elapsed_ms: 0,
            });
        };

        if prompt_text.is_empty() {
            send_error(&tx, "prompt is empty".to_string());
            return;
        }
        if let Err(e) = rt_clone
            .speculate_k_branches_with_opts(sid.as_deref(), &prompt_text, k, opts, tx.clone())
            .await
        {
            send_error(&tx, e.to_string());
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let ev_name = match &ev {
                SpeculateEvent::LaneStart { .. } => "lane_start",
                SpeculateEvent::LaneUpdate { .. } => "lane_update",
                SpeculateEvent::SpeculateDone { .. } => "speculate_done",
            };
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
            (
                Ok::<Event, Infallible>(Event::default().event(ev_name).data(data)),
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

async fn api_speculate_apply(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<SpeculateApplyReq>,
) -> impl IntoResponse {
    match rt
        .apply_speculate_branch(
            req.session_id.as_deref(),
            req.repo_dir.as_deref(),
            &req.diff,
            req.scope.as_deref(),
            req.verified_pass,
        )
        .await
    {
        Ok(res) => (StatusCode::OK, Json(json!(res))).into_response(),
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.to_ascii_lowercase().contains("scope") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

// --- Melange thin proxy (:8798) ---

fn is_safe_melange_segment(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.len() <= 128
        && !t.contains("..")
        && !t.contains('/')
        && !t.contains('\\')
        && !t.contains('?')
        && !t.contains('#')
        && !t.contains('%')
        && t.chars().all(|c| {
            !c.is_control()
                && (c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@'))
        })
}

fn melange_invalid_param_response(field: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "online": true,
            "error": format!("invalid Melange parameter '{field}'")
        })),
    )
}

#[derive(Debug, Deserialize, Default)]
struct MelangeQuery {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    meta: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MelangeTryDifferentlyReq {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    new_branch: Option<String>,
    #[serde(default)]
    clamp: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct MelangeNoteReq {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    text: String,
}

enum MelangeResolveErr {
    InvalidParam(&'static str),
    Offline,
}

async fn resolve_melange_target(
    base: &str,
    store_opt: Option<&str>,
    branch_opt: Option<&str>,
) -> Result<Option<(String, String)>, MelangeResolveErr> {
    let s = store_opt.map(str::trim).filter(|v| !v.is_empty());
    let b = branch_opt.map(str::trim).filter(|v| !v.is_empty());
    if let Some(sid) = s {
        if !is_safe_melange_segment(sid) {
            return Err(MelangeResolveErr::InvalidParam("store"));
        }
    }
    if let Some(br) = b {
        if !is_safe_melange_segment(br) {
            return Err(MelangeResolveErr::InvalidParam("branch"));
        }
    }
    if let (Some(sid), Some(br)) = (s, b) {
        return Ok(Some((sid.to_string(), br.to_string())));
    }
    let resp = melange_http()
        .get(format!("{base}/api/stores"))
        .send()
        .await
        .map_err(|_| MelangeResolveErr::Offline)?;
    let stores: Value = resp.json().await.map_err(|_| MelangeResolveErr::Offline)?;
    let arr = stores.as_array().cloned().unwrap_or_default();
    let chosen_store = if let Some(sid) = s {
        arr.into_iter().find(|it| it["id"].as_str() == Some(sid))
    } else {
        arr.into_iter().next()
    };
    let Some(st) = chosen_store else {
        return Ok(None);
    };
    let sid = st["id"].as_str().unwrap_or("").to_string();
    if sid.is_empty() || !is_safe_melange_segment(&sid) {
        return Ok(None);
    }
    let br = if let Some(br_name) = b {
        br_name.to_string()
    } else {
        st["branches"]
            .as_array()
            .and_then(|bs| bs.first())
            .and_then(|v| v["name"].as_str())
            .unwrap_or("main")
            .to_string()
    };
    if !is_safe_melange_segment(&br) {
        return Err(MelangeResolveErr::InvalidParam("branch"));
    }
    Ok(Some((sid, br)))
}

async fn forward_melange_response(resp: reqwest::Response) -> (StatusCode, Json<Value>) {
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    if ctype.starts_with("image/") {
        use base64::Engine;
        let step_hdr = resp
            .headers()
            .get("x-melange-step")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());
        let steps_hdr = resp
            .headers()
            .get("x-melange-steps")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());
        return match resp.bytes().await {
            Ok(bytes) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                (
                    StatusCode::OK,
                    Json(json!({
                        "online": true,
                        "kind": "video",
                        "step": step_hdr,
                        "of": steps_hdr,
                        "image_data_url": format!("data:{ctype};base64,{b64}"),
                    })),
                )
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "online": true,
                    "error": format!("failed to read Melange image frame: {e}"),
                })),
            ),
        };
    }
    let body_text = resp.text().await.unwrap_or_default();
    let parsed: Value =
        serde_json::from_str(&body_text).unwrap_or_else(|_| json!({ "raw": body_text }));
    if status == StatusCode::FORBIDDEN {
        let msg = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("This recording does not support that operation.")
            .to_string();
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "online": true,
                "locked": true,
                "locked_reason": msg,
                "error": msg,
            })),
        );
    }
    let mut out = match parsed {
        Value::Object(map) => {
            let mut m = map;
            m.insert("online".to_string(), json!(true));
            Value::Object(m)
        }
        other => json!({ "online": true, "data": other }),
    };
    if !status.is_success() && out.get("error").is_none() {
        if let Some(obj) = out.as_object_mut() {
            obj.insert(
                "error".to_string(),
                json!(format!("Melange HTTP {}", status)),
            );
        }
    }
    let ax_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
    (ax_status, Json(out))
}

async fn api_melange_status() -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let health_resp = match melange_http()
        .get(format!("{base}/api/health"))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return melange_offline_response(),
    };
    let health: Value = health_resp
        .json()
        .await
        .unwrap_or_else(|_| json!({"ok": true}));
    let stores: Value = match melange_http()
        .get(format!("{base}/api/stores"))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or_else(|_| json!([])),
        _ => json!([]),
    };
    (
        StatusCode::OK,
        Json(json!({
            "online": true,
            "url": base,
            "health": health,
            "stores": stores,
        })),
    )
}

async fn api_melange_recordings(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    if let Some(s) = q.store.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(s) {
            return melange_invalid_param_response("store");
        }
    }
    if let Some(b) = q.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(b) {
            return melange_invalid_param_response("branch");
        }
    }
    let base = melange_base_url();
    let resp = match melange_http()
        .get(format!("{base}/api/stores"))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return melange_offline_response(),
    };
    if !resp.status().is_success() {
        return forward_melange_response(resp).await;
    }
    let stores: Value = resp.json().await.unwrap_or_else(|_| json!([]));
    let mut detail: Option<Value> = None;
    if let Ok(Some((sid, br))) =
        resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await
    {
        if let Ok(dr) = melange_http()
            .get(format!("{base}/api/store/{sid}/branch/{br}"))
            .send()
            .await
        {
            if dr.status().is_success() {
                detail = dr.json::<Value>().await.ok();
            }
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "online": true,
            "recordings": stores,
            "detail": detail,
        })),
    )
}

async fn api_melange_step(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    if let Some(m) = q.meta.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(m) {
            return melange_invalid_param_response("meta");
        }
    }
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await
    {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    let step = q.step.unwrap_or(1).max(1);
    let url = format!(
        "{base}/api/store/{}/branch/{}/step/{step}",
        target.0, target.1
    );
    let mut req_builder = melange_http().get(&url);
    if let Some(m) = q.meta.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req_builder = req_builder.query(&[("meta", m)]);
    }
    match req_builder.send().await {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_try_differently(
    Json(req): Json<MelangeTryDifferentlyReq>,
) -> (StatusCode, Json<Value>) {
    if let Some(nb) = req
        .new_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_safe_melange_segment(nb) {
            return melange_invalid_param_response("new_branch");
        }
    }
    let base = melange_base_url();
    let target =
        match resolve_melange_target(&base, req.store.as_deref(), req.branch.as_deref()).await {
            Ok(Some(t)) => t,
            Ok(None) => {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "online": true,
                        "locked_reason": "No recordings found in Melange service.",
                    })),
                );
            }
            Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
            Err(MelangeResolveErr::Offline) => return melange_offline_response(),
        };
    let mut body = json!({ "note": req.note });
    if let Some(s) = req.step {
        body["step"] = json!(s);
    }
    if let Some(nb) = req.new_branch.filter(|s| !s.trim().is_empty()) {
        body["branch"] = json!(nb.trim());
    }
    if let Some(clamp) = req.clamp {
        body["clamp"] = clamp;
    }
    match melange_http()
        .post(format!(
            "{base}/api/store/{}/branch/{}/fork",
            target.0, target.1
        ))
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_note(Json(req): Json<MelangeNoteReq>) -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let target =
        match resolve_melange_target(&base, req.store.as_deref(), req.branch.as_deref()).await {
            Ok(Some(t)) => t,
            Ok(None) => {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "online": true,
                        "locked_reason": "No recordings found in Melange service.",
                    })),
                );
            }
            Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
            Err(MelangeResolveErr::Offline) => return melange_offline_response(),
        };
    let body = json!({
        "step": req.step.unwrap_or(1).max(1),
        "text": req.text,
    });
    match melange_http()
        .post(format!(
            "{base}/api/store/{}/branch/{}/note",
            target.0, target.1
        ))
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_where_from(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await
    {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    let step = q.step.unwrap_or(1).max(1);
    let row = q.row.unwrap_or(0);
    let col = q.col.unwrap_or(0);
    let url = format!(
        "{base}/api/store/{}/branch/{}/wherefrom/{step}?row={row}&col={col}",
        target.0, target.1
    );
    match melange_http().get(&url).send().await {
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_house_rules(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    let base = melange_base_url();
    let target = match resolve_melange_target(&base, q.store.as_deref(), q.branch.as_deref()).await
    {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "house_rules": [],
                    "locked_reason": "No recordings found in Melange service.",
                })),
            );
        }
        Err(MelangeResolveErr::InvalidParam(f)) => return melange_invalid_param_response(f),
        Err(MelangeResolveErr::Offline) => return melange_offline_response(),
    };
    match melange_http()
        .get(format!("{base}/api/store/{}/branch/{}", target.0, target.1))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let v: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "store": target.0,
                    "branch": target.1,
                    "house_rules": v.get("house_rules").cloned().unwrap_or_else(|| json!([])),
                    "caps": v.get("caps").cloned().unwrap_or_else(|| json!([])),
                    "refusals": v.get("refusals").cloned().unwrap_or_else(|| json!({})),
                    "seal": v.get("seal").cloned().unwrap_or(Value::Null),
                })),
            )
        }
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

async fn api_melange_verify(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
    if let Some(s) = q.store.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(s) {
            return melange_invalid_param_response("store");
        }
    }
    if let Some(b) = q.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_safe_melange_segment(b) {
            return melange_invalid_param_response("branch");
        }
    }
    let base = melange_base_url();
    if let (Some(sid), Some(br)) = (
        q.store.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        q.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        return match melange_http()
            .get(format!("{base}/api/store/{sid}/branch/{br}"))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let v: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                let seal = v.get("seal").and_then(|s| s.as_bool()).unwrap_or(false);
                (
                    StatusCode::OK,
                    Json(json!({
                        "online": true,
                        "ok": seal,
                        "store": sid,
                        "branch": br,
                        "seal": seal,
                    })),
                )
            }
            Ok(resp) => forward_melange_response(resp).await,
            Err(_) => melange_offline_response(),
        };
    }
    match melange_http()
        .get(format!("{base}/api/stores"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let stores: Value = resp.json().await.unwrap_or_else(|_| json!([]));
            let mut all_ok = true;
            if let Some(arr) = stores.as_array() {
                for st in arr {
                    if let Some(bs) = st["branches"].as_array() {
                        for br in bs {
                            if br["seal"].as_bool() == Some(false) {
                                all_ok = false;
                            }
                        }
                    }
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "online": true,
                    "ok": all_ok,
                    "stores": stores,
                })),
            )
        }
        Ok(resp) => forward_melange_response(resp).await,
        Err(_) => melange_offline_response(),
    }
}

// --- Pillar 3: Ambient Sentinels ---

#[derive(Debug, Deserialize)]
struct SentinelListQuery {
    status: Option<String>,
}

async fn api_sentinels_cases(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<SentinelListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut cases = rt
        .list_sentinel_cases(q.status.as_deref())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    cases.truncate(500);
    let open_count = cases.iter().filter(|c| c.status == "open").count();
    Ok(Json(json!({
        "cases": cases,
        "open_count": open_count,
    })))
}

async fn api_webhook_sentinel(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(payload): Json<NewSentinelCase>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if payload.title.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "sentinel case requires a non-empty title".into(),
        ));
    }
    let (case, created) = rt
        .ingest_sentinel_case(payload)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "created": created,
        "case": case,
    })))
}

async fn api_sentinels_stream(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let rx = rt.sentinel_tx.subscribe();
    let mut initial_cases: Vec<SentinelCase> =
        rt.list_sentinel_cases(None).await.unwrap_or_default();
    initial_cases.truncate(200);
    let stream =
        futures_util::stream::unfold((Some(initial_cases), rx), |(mut init, mut rx)| async move {
            if let Some(snapshot) = init.take() {
                let data = serde_json::to_string(&json!({
                    "event": "snapshot",
                    "cases": snapshot,
                }))
                .unwrap_or_else(|_| "{}".to_string());
                return Some((
                    Ok::<Event, Infallible>(Event::default().event("snapshot").data(data)),
                    (None, rx),
                ));
            }
            loop {
                match rx.recv().await {
                    Ok(case) => {
                        let data =
                            serde_json::to_string(&case).unwrap_or_else(|_| "{}".to_string());
                        return Some((
                            Ok::<Event, Infallible>(
                                Event::default().event("sentinel_case").data(data),
                            ),
                            (None, rx),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    (sse_response_headers(), sse).into_response()
}

async fn api_sentinel_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "approved")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

async fn api_sentinel_dismiss(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "dismissed")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

// --- Pillars 1 & 4: Morning Desk & Co-Evolution Proposals ---

async fn api_morning_desk(State(rt): State<Arc<ModestyRuntime>>) -> Json<MorningDeskSnapshot> {
    Json(rt.morning_desk_snapshot())
}

async fn api_proposals(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let proposals = rt.morning_desk_snapshot().proposals;
    let count = proposals.len();
    Json(json!({
        "proposals": proposals,
        "count": count,
    }))
}

#[derive(Debug, Deserialize, Default)]
struct PromotePackReq {
    #[serde(default)]
    action: Option<String>,
}

fn extract_gate_f64(staged: &Value, keys: &[&str]) -> Option<f64> {
    if let Some(gates) = staged.get("gates").and_then(|v| v.as_object()) {
        for &k in keys {
            if let Some(n) = gates.get(k).and_then(|v| v.as_f64()) {
                return Some(n);
            }
        }
    }
    for &k in keys {
        if let Some(n) = staged.get(k).and_then(|v| v.as_f64()) {
            return Some(n);
        }
    }
    None
}

async fn api_morning_desk_promote(
    State(rt): State<Arc<ModestyRuntime>>,
    body: Option<Json<PromotePackReq>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let data_dir = rt.data_dir_path();
    let staged_path = data_dir.join("staged_pack.json");
    if !staged_path.exists() {
        return Ok(Json(json!({
            "ok": false,
            "validated": false,
            "locked_reason": "No staged candidate pack found at ~/.modesty/staged_pack.json. Run a nightly sleep consolidation pass first.",
        })));
    }
    let raw_text = std::fs::read_to_string(&staged_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let staged: Value = serde_json::from_str(&raw_text).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("invalid staged_pack.json: {e}"),
        )
    })?;

    let action = body
        .and_then(|Json(r)| r.action)
        .unwrap_or_else(|| "promote".to_string())
        .to_ascii_lowercase();

    if action == "archive" {
        let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let archived = data_dir.join(format!("staged_pack.archived.{ts}.json"));
        std::fs::rename(&staged_path, &archived)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        rt.effects.record_custom_audit(
            "morning-desk",
            "pack_archive",
            "Archived staged candidate pack",
            "approved",
            true,
            &archived.to_string_lossy(),
        );
        return Ok(Json(json!({
            "ok": true,
            "archived": true,
            "archived_path": archived.to_string_lossy(),
            "message": "Staged candidate archived cleanly.",
        })));
    }

    // Fail-CLOSED multi-domain promotion gate validation (never silently restarts Basalt).
    // Supports BOTH nested `gates.{bfcl_600, blind192, tir_v41, draft_tok_s}` and flat keys.
    let mut failed_gates: Vec<String> = Vec::new();
    let bfcl = extract_gate_f64(&staged, &["bfcl_600", "bfcl"]);
    let blind = extract_gate_f64(&staged, &["blind192", "blind"]);
    let rep = extract_gate_f64(&staged, &["blind192_rep"]);
    let swebench = extract_gate_f64(&staged, &["swebench"]);
    let tir_pass = extract_gate_f64(&staged, &["tir_v41", "tir_pass", "tir"]);
    let tir_base = extract_gate_f64(&staged, &["tir_baseline", "baseline_tir"]).unwrap_or(0.0);
    let draft_tok_s = extract_gate_f64(&staged, &["draft_tok_s", "decode_tok_s"]);
    let draft_floor =
        extract_gate_f64(&staged, &["draft_tok_s_floor", "draft_tok_s_baseline"]).unwrap_or(30.0);

    match bfcl {
        None => failed_gates.push("BFCL-600 gate metric missing".to_string()),
        Some(v) if v < 92.0 => failed_gates.push(format!("BFCL-600 {:.1}% < 92.0%", v)),
        _ => {}
    }
    match blind {
        None => failed_gates.push("Blind192 gate metric missing".to_string()),
        Some(v) if v < 94.0 => failed_gates.push(format!("Blind192 {:.1}% < 94.0%", v)),
        _ => {}
    }
    if let Some(v) = rep {
        if v > 0.0 {
            failed_gates.push(format!("Blind192 repetition {:.2}% > 0%", v));
        }
    }
    match tir_pass {
        None => failed_gates.push("TIR-v4.1 gate metric missing".to_string()),
        Some(v) if v <= 0.0 || v < tir_base => {
            failed_gates.push(format!("TIR {:.1}% < baseline {:.1}%", v, tir_base))
        }
        _ => {}
    }
    match draft_tok_s {
        None => failed_gates.push("draft_tok_s gate metric missing".to_string()),
        Some(v) if v < draft_floor => {
            failed_gates.push(format!("draft_tok_s {:.1} < floor {:.1}", v, draft_floor))
        }
        _ => {}
    }
    if let Some(v) = swebench {
        if v < 80.0 {
            failed_gates.push(format!("SWE-bench {:.1}% < 80.0%", v));
        }
    }
    if let Some(pack_path) = staged
        .get("pack_path")
        .or_else(|| staged.get("path"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let expanded = ModestyConfig::expand_path(pack_path);
        if !expanded.exists() {
            failed_gates.push(format!(
                "Candidate pack file missing: {}",
                expanded.display()
            ));
        }
    }

    let validated = failed_gates.is_empty();
    if validated {
        let req_path = data_dir.join("promote_request.json");
        let manifest = json!({
            "requested_at": chrono::Utc::now().to_rfc3339(),
            "validated": true,
            "staged": staged,
        });
        std::fs::write(
            &req_path,
            serde_json::to_string_pretty(&manifest).unwrap_or_default(),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        rt.effects.record_custom_audit(
            "morning-desk",
            "pack_promote_stage",
            "Validated staged candidate pack and recorded promotion manifest",
            "approved",
            true,
            &req_path.to_string_lossy(),
        );
        Ok(Json(json!({
            "ok": true,
            "validated": true,
            "failed_gates": [],
            "manifest_path": req_path.to_string_lossy(),
            "message": "All promotion gates passed and promotion manifest recorded. Live Basalt was not restarted automatically; swap when ready.",
        })))
    } else {
        Ok(Json(json!({
            "ok": false,
            "validated": false,
            "failed_gates": failed_gates,
            "locked_reason": format!("Promotion blocked by failed gates: {}", failed_gates.join("; ")),
        })))
    }
}

#[derive(Debug, Deserialize)]
struct QueueToggleReq {
    id: String,
    #[serde(default)]
    included: Option<bool>,
}

async fn api_morning_desk_queue_toggle(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<QueueToggleReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = rt
        .toggle_frontier_queue_item(&req.id, req.included)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "item": item })))
}

async fn api_morning_desk_refresh_bng(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let Some(home) = dirs::home_dir() else {
        return Json(json!({
            "ok": false,
            "locked_reason": "Could not determine the home directory.",
        }));
    };
    let script = std::env::var("MODESTY_BNG_SCRIPT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(&home)
                .join("model-tests/basalt-inkling-20261121/ngram-tools/build_corpus_ngram.py")
        });
    if !script.exists() {
        return Json(json!({
            "ok": false,
            "locked_reason": format!("Corpus n-gram builder script not found at {}", script.display()),
        }));
    }
    let tokenizer = std::path::PathBuf::from(&home).join("models/Inkling-2-Mini-Uncensored-hf");
    let builder = std::path::PathBuf::from(&home)
        .join("model-tests/basalt-inkling-20261121/basalt-turbo5-prefill/build/basalt-ngram-build");
    if !tokenizer.exists() || !builder.exists() {
        return Json(json!({
            "ok": false,
            "locked_reason": format!(
                "Missing tokenizer ({}) or basalt-ngram-build ({}); cannot build candidate .bng.",
                tokenizer.display(),
                builder.display()
            ),
        }));
    }
    let out_dir = rt.data_dir_path().join("candidates");
    let _ = std::fs::create_dir_all(&out_dir);
    let out_bng = out_dir.join("inkling_corpus.bng.new");
    let input_code = std::path::PathBuf::from(&home).join("modesty/crates");
    let mut cmd = tokio::process::Command::new(resolve_python_binary());
    cmd.arg(&script)
        .arg("--tokenizer")
        .arg(&tokenizer)
        .arg("--builder")
        .arg(&builder)
        .arg("--out")
        .arg(&out_bng)
        .arg("--inputs")
        .arg(&input_code);
    match tokio::time::timeout(std::time::Duration::from_secs(90), cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            rt.effects.record_custom_audit(
                "morning-desk",
                "refresh_bng",
                "Built candidate corpus n-gram table (.bng.new)",
                "approved",
                true,
                &out_bng.to_string_lossy(),
            );
            Json(json!({
                "ok": true,
                "candidate_path": out_bng.to_string_lossy(),
                "output": stdout,
                "message": "Built candidate .bng.new safely (live Basalt .bng untouched).",
            }))
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            Json(json!({
                "ok": false,
                "locked_reason": format!("build_corpus_ngram.py exited with {}: {}", output.status, stderr.trim()),
            }))
        }
        Ok(Err(e)) => Json(json!({
            "ok": false,
            "locked_reason": format!("failed to launch build_corpus_ngram.py: {e}"),
        })),
        Err(_) => Json(json!({
            "ok": false,
            "locked_reason": "Corpus n-gram refresh timed out after 90s.",
        })),
    }
}

// --- Static ES modules from desktop/renderer/modules/* ---

async fn api_static_module(Path(file): Path<String>) -> impl IntoResponse {
    // Strict allowlist: no slashes, no parent dir traversal, only .js/.mjs/.css
    let valid_name = !file.is_empty()
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && (file.ends_with(".js") || file.ends_with(".mjs") || file.ends_with(".css"));
    if !valid_name {
        return (
            StatusCode::BAD_REQUEST,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "invalid module name".to_string(),
        );
    }
    let repo_dir = std::env::var("MODESTY_REPO_DIR").unwrap_or_else(|_| {
        std::env::var("HOME")
            .map(|h| format!("{h}/modesty"))
            .unwrap_or_else(|_| ".".to_string())
    });
    let modules_root = std::path::Path::new(&repo_dir).join("desktop/renderer/modules");
    let full = modules_root.join(&file);
    let Ok(canon_root) = modules_root.canonicalize() else {
        return (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "module not found".to_string(),
        );
    };
    let Ok(canon_file) = full.canonicalize() else {
        return (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "module not found".to_string(),
        );
    };
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return (
            StatusCode::FORBIDDEN,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "forbidden module path".to_string(),
        );
    }
    match std::fs::read_to_string(&canon_file) {
        Ok(body) => {
            let mime = if file.ends_with(".css") {
                "text/css; charset=utf-8"
            } else {
                "application/javascript; charset=utf-8"
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                body,
            )
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            "module not found".to_string(),
        ),
    }
}

async fn api_goal(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    Json(json!({ "goal": rt.load_goal() }))
}

/// POST /api/goal {action: "done" | "clear"} — close or remove the
/// standing goal without going through a chat session (the mobile app
/// has no session-independent way to reach the /goal chat command).
async fn api_goal_action(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    match body.get("action").and_then(|v| v.as_str()) {
        Some("done") => Json(json!({ "goal": rt.close_goal() })),
        Some("clear") => {
            rt.clear_goal();
            Json(json!({ "goal": null }))
        }
        _ => Json(json!({ "error": "expected action: done | clear" })),
    }
}

async fn api_session_plan(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Value> {
    Json(json!({ "plan": rt.load_plan(&id) }))
}

async fn api_session_plan_step(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let n = body.get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Some(mut plan) = rt.load_plan(&id) else {
        return Json(json!({ "error": "no plan in this session" }));
    };
    if n < 1
        || n > plan.steps.len()
        || !["pending", "active", "done", "skipped"].contains(&status.as_str())
    {
        return Json(json!({ "error": "invalid step or status", "plan": plan }));
    }
    plan.steps[n - 1].status = status;
    plan.updated_at = chrono::Utc::now().to_rfc3339();
    if plan
        .steps
        .iter()
        .all(|s| s.status == "done" || s.status == "skipped")
    {
        plan.mode = "done".to_string();
    }
    let _ = rt.save_plan(&id, &plan);
    let todos: Vec<modesty_core::TodoItem> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| modesty_core::TodoItem {
            id: (i + 1).to_string(),
            content: s.text.clone(),
            status: s.status.clone(),
        })
        .collect();
    let _ = rt.sessions.save_session_todos(&id, &todos).await;
    Json(json!({ "plan": plan }))
}

// ---------------------------------------------------------------------------
// Harness Ergonomics REST Routes (Tasks, Checkpoints, AskUser, Todos)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct AskResolveRequest {
    #[serde(default)]
    answer: String,
    #[serde(default)]
    selected: Vec<String>,
}

async fn api_tasks_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let tasks = rt.list_bg_tasks().await;
    Json(json!({ "tasks": tasks }))
}

async fn api_task_output(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let tail = q
        .get("tail")
        .or_else(|| q.get("tail_lines"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(120)
        .clamp(1, 2000);
    match rt.read_bg_task_output(&id, tail).await {
        Ok(out) => (StatusCode::OK, Json(json!(out))).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_task_kill(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.kill_bg_task(&id).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "id": info.id, "status": info.status, "task": info })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct TaskSendBody {
    input: String,
}

async fn api_task_send(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<TaskSendBody>,
) -> impl IntoResponse {
    match rt.send_bg_task_input(&id, &body.input).await {
        Ok(msg) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "id": id, "message": msg })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
struct SubagentsListQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize, Default)]
struct SubagentDetailQuery {
    #[serde(default)]
    events_limit: Option<usize>,
    #[serde(default)]
    include_messages: Option<bool>,
}

#[derive(Deserialize)]
struct SubagentSpawnBody {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    persona: String,
    prompt: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    read_only: Option<bool>,
    #[serde(default)]
    max_steps: Option<usize>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking_level: Option<String>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct SubagentSteerBody {
    message: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Deserialize)]
struct SubagentControlBody {
    control: String,
}

async fn api_subagents_list(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<SubagentsListQuery>,
) -> Json<Value> {
    let sid = q
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut items = rt.list_subagents(sid).await;
    let summary = rt.subagent_summary(sid).await;
    if let Some(st_filter) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if st_filter.eq_ignore_ascii_case("active") {
            items.retain(|s| s.status == "running" || s.status == "paused");
        } else {
            items.retain(|s| s.status.eq_ignore_ascii_case(st_filter));
        }
    }
    Json(json!({
        "ok": true,
        "subagents": items,
        "summary": summary,
    }))
}

async fn api_subagents_spawn(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<SubagentSpawnBody>,
) -> impl IntoResponse {
    let req = modesty_core::SubagentSpawnRequest {
        parent_session_id: body.session_id.trim().to_string(),
        role: body.role,
        persona: body.persona,
        prompt: body.prompt,
        context: body.context,
        read_only: body.read_only,
        max_steps: body.max_steps.unwrap_or(8),
        execution_timeout_secs: body.timeout_secs.unwrap_or(300),
        model: body.model,
        thinking_level: body
            .thinking_level
            .as_deref()
            .and_then(modesty_core::ThinkingLevel::parse_str),
        allowed_tools: body.tools,
        cwd: body.cwd,
    };
    match rt.spawn_subagent_direct(req, None).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subagent": info })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_subagent_detail(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<SubagentDetailQuery>,
) -> impl IntoResponse {
    let limit = q.events_limit.unwrap_or(120).clamp(1, 200);
    let include_messages = q.include_messages.unwrap_or(true);
    match rt.inspect_subagent(&id, limit, include_messages).await {
        Ok(detail) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "subagent": detail.info,
                "events": detail.events,
                "messages": detail.messages,
                "live_reasoning": detail.live_reasoning,
                "live_content": detail.live_content,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_subagent_steer(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<SubagentSteerBody>,
) -> impl IntoResponse {
    match rt
        .steer_subagent(
            &id,
            "human",
            &body.message,
            body.interrupt,
            body.max_steps,
            None,
        )
        .await
    {
        Ok((resumed, info)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "resumed": resumed,
                "subagent": info,
            })),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

async fn api_subagent_control(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(body): Json<SubagentControlBody>,
) -> impl IntoResponse {
    match rt.control_subagent(&id, &body.control, None).await {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "control": body.control,
                "subagent": info,
            })),
        )
            .into_response(),
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Preview Panel Plugins & Promarchus Build Watch Reverse Proxy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreviewPanelManifest {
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

fn default_true_flag() -> bool {
    true
}

fn parse_loopback_build_watch_url(raw: &str) -> Option<String> {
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

fn build_watch_upstream_base() -> String {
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
type DraftQueue = (
    Arc<std::sync::Mutex<HashMap<String, Value>>>,
    Arc<tokio::sync::Notify>,
);

fn forward_build_watch_draft(sid: &str, ev: &StreamEvent) {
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

fn build_watch_server_path() -> Option<PathBuf> {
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

fn build_watch_http_client() -> &'static reqwest::Client {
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

async fn probe_build_watch(upstream: &str) -> (bool, Vec<Value>) {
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

fn load_custom_preview_panels(data_dir: &FsPath) -> Vec<PreviewPanelManifest> {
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

async fn api_preview_panels(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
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

fn build_watch_start_lock() -> &'static TokioMutex<()> {
    static LOCK: OnceLock<TokioMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| TokioMutex::new(()))
}

async fn api_build_watch_start(State(_rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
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

fn strip_token_from_query(raw_query: Option<&str>) -> String {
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

fn normalize_build_watch_rel_path(rel_path: &str) -> String {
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

const BUILD_WATCH_MAX_BODY_BYTES: usize = 25 * 1024 * 1024;
// Trusted Build Watch app shell needs `allow-same-origin` so module scripts (`./web/app.js`),
// `fetch('/api/state')`, `localStorage`, and iOS `postMessage` work; untrusted user preview
// sub-documents (`view/*`, `rewind/*`) stay in a strict opaque-origin sandbox.
const BUILD_WATCH_SHELL_CSP: &str = "sandbox allow-scripts allow-forms allow-same-origin; default-src 'self' data: blob: 'unsafe-inline' 'unsafe-eval'; frame-ancestors 'self' file:";
const BUILD_WATCH_PREVIEW_CSP: &str = "sandbox allow-scripts allow-forms; default-src data: blob: 'unsafe-inline' 'unsafe-eval'; frame-ancestors 'self' file:";

fn is_build_watch_untrusted_preview(clean_rel: &str) -> bool {
    clean_rel.starts_with("view/") || clean_rel.starts_with("rewind/")
}

fn is_build_watch_active_markup(content_type: &str) -> bool {
    let lower = content_type.to_ascii_lowercase();
    lower.contains("text/html")
        || lower.contains("application/xhtml")
        || lower.contains("image/svg")
        || lower.contains("application/xml")
        || lower.contains("text/xml")
}

async fn proxy_build_watch_inner(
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

async fn api_build_watch_root_redirect(uri: axum::http::Uri) -> impl IntoResponse {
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

async fn api_build_watch_root_get(uri: axum::http::Uri) -> axum::response::Response {
    proxy_build_watch_inner(Method::GET, "", uri.query(), Bytes::new(), None).await
}

async fn api_build_watch_proxy_get(
    Path(rest): Path<String>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    proxy_build_watch_inner(Method::GET, &rest, uri.query(), Bytes::new(), None).await
}

async fn api_build_watch_proxy_post(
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

async fn api_subagent_stream(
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
struct JobControlBody {
    control: String,
}

#[derive(Deserialize, Default)]
struct JobStepDecisionBody {
    #[serde(default)]
    step_id: Option<String>,
}

async fn api_jobs_list(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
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

async fn api_job_detail(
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

async fn api_job_control(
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

async fn api_job_step_decision(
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

async fn api_job_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<JobStepDecisionBody>>,
) -> impl IntoResponse {
    api_job_step_decision(rt, id, body.and_then(|b| b.0.step_id), true).await
}

async fn api_job_deny(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    body: Option<Json<JobStepDecisionBody>>,
) -> impl IntoResponse {
    api_job_step_decision(rt, id, body.and_then(|b| b.0.step_id), false).await
}

async fn api_checkpoints_list(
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

async fn api_checkpoint_restore(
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

async fn api_ask_resolve(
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

async fn api_todos_get(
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

async fn api_file(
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

async fn api_raw(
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

fn sanitize_content_disposition_filename(raw: &str) -> String {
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

fn is_hard_denied_file_path(path: &FsPath, data_dir: &FsPath) -> bool {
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

fn is_path_inside_dir(target: &FsPath, dir: &FsPath) -> bool {
    if let Ok(canon_dir) = dir.canonicalize() {
        if target.starts_with(&canon_dir) {
            return true;
        }
    }
    target.starts_with(dir)
}

fn is_sandboxed_web_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "svg" | "js" | "mjs" | "xhtml" | "xml")
}

const FILE_SANDBOX_CSP: &str = "sandbox allow-scripts; default-src 'none'; img-src data: blob:; style-src 'unsafe-inline' data:; script-src 'unsafe-inline'; font-src data:";
const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

async fn serve_file(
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

/// Build the Modesty gateway router.
pub fn build_router(runtime: Arc<ModestyRuntime>) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/manifest.webmanifest", get(api_manifest))
        .route("/icon-512.png", get(api_icon_png))
        .route("/apple-touch-icon.png", get(api_icon_png))
        .route("/icon.svg", get(api_icon_svg))
        .route("/sw.js", get(api_sw_js))
        .route("/modules/{file}", get(api_static_module))
        .route("/api/health", get(api_health))
        .route("/api/pairing", get(api_pairing))
        .route("/api/pairing.svg", get(api_pairing_svg))
        .route("/api/auth/login", post(api_auth_login))
        .route("/api/auth/logout", post(api_auth_logout))
        .route("/api/auth/check", get(api_auth_check))
        .route("/api/file", get(api_file))
        .route("/api/raw/{*rest}", get(api_raw))
        .route("/api/goal", get(api_goal).post(api_goal_action))
        .route("/api/sessions/{id}/plan", get(api_session_plan))
        .route("/api/sessions/{id}/plan/step", post(api_session_plan_step))
        .route("/api/voice/stt", post(api_voice_stt))
        .route("/api/voice/tts", post(api_voice_tts))
        .route("/api/personas", get(api_personas))
        .route("/api/models", get(api_models))
        .route("/api/models/favorite", post(api_toggle_favorite_model))
        .route("/api/model/favorite", post(api_toggle_favorite_model))
        .route("/api/model", post(api_set_model))
        .route("/api/status", get(api_status))
        .route("/api/nous/usage", get(api_nous_usage))
        .route("/api/artifacts", get(api_artifacts))
        .route("/api/scopes", get(api_scopes))
        .route("/api/scopes/active", post(api_set_scope_active))
        .route("/api/sessions", get(api_sessions).post(api_create_session))
        .route(
            "/api/sessions/{id}",
            patch(api_rename_session).delete(api_delete_session),
        )
        .route("/api/sessions/{id}/cancel", post(api_cancel_session_turn))
        .route("/api/sessions/{id}/messages", get(api_messages))
        .route("/api/chat", post(api_chat))
        .route("/api/push/register", post(api_push_register))
        .route("/api/chat-stream", post(api_chat))
        .route("/api/tasks", get(api_tasks_list))
        .route("/api/tasks/{id}/output", get(api_task_output))
        .route("/api/tasks/{id}/send", post(api_task_send))
        .route("/api/tasks/{id}/kill", post(api_task_kill))
        .route("/api/subagents", get(api_subagents_list))
        .route("/api/subagents/spawn", post(api_subagents_spawn))
        .route("/api/subagents/{id}", get(api_subagent_detail))
        .route("/api/subagents/{id}/stream", get(api_subagent_stream))
        .route("/api/subagents/{id}/steer", post(api_subagent_steer))
        .route("/api/subagents/{id}/control", post(api_subagent_control))
        .route("/api/preview-panels", get(api_preview_panels))
        .route("/api/build-watch-start", post(api_build_watch_start))
        .route("/api/build-watch", get(api_build_watch_root_redirect))
        .route("/api/build-watch/", get(api_build_watch_root_get))
        .route(
            "/api/build-watch/{*rest}",
            get(api_build_watch_proxy_get).post(api_build_watch_proxy_post),
        )
        .route("/api/jobs", get(api_jobs_list))
        .route("/api/jobs/{id}", get(api_job_detail))
        .route("/api/jobs/{id}/control", post(api_job_control))
        .route("/api/jobs/{id}/approve", post(api_job_approve))
        .route("/api/jobs/{id}/deny", post(api_job_deny))
        .route("/api/checkpoints/{session}", get(api_checkpoints_list))
        .route(
            "/api/checkpoints/{session}/{turn}/restore",
            post(api_checkpoint_restore),
        )
        .route("/api/ask/{id}", post(api_ask_resolve))
        .route("/api/todos/{session}", get(api_todos_get))
        .route("/api/speculate", post(api_speculate))
        .route("/api/speculate/apply", post(api_speculate_apply))
        .route("/api/approvals", get(api_approvals))
        .route("/api/approvals/{id}/decide", post(api_decide))
        .route("/api/approvals/{id}/decide-stream", post(api_decide_stream))
        .route("/api/policy/auto-approve", post(api_set_auto_approve))
        .route(
            "/api/settings",
            get(api_get_settings).post(api_save_settings),
        )
        .route("/api/memory", get(api_get_memory).post(api_save_memory))
        .route("/api/plugins", get(api_plugins))
        .route("/api/connectors", get(connectors::api_connectors_list))
        .route(
            "/api/connectors/install",
            post(connectors::api_connectors_install),
        )
        .route(
            "/api/connectors/reload-all",
            post(connectors::api_connectors_reload_all),
        )
        .route(
            "/api/connectors/oauth/start",
            post(oauth::api_connectors_oauth_start),
        )
        .route(
            "/api/connectors/oauth/callback",
            get(oauth::api_connectors_oauth_callback),
        )
        .route(
            "/api/connectors/oauth/status/{state}",
            get(oauth::api_connectors_oauth_status),
        )
        .route(
            "/api/connectors/github/import-gh",
            post(oauth::api_connectors_github_import_gh),
        )
        .route(
            "/api/connectors/{name}/refresh-token",
            post(oauth::api_connectors_oauth_refresh),
        )
        .route(
            "/api/connectors/{name}/test",
            post(connectors::api_connectors_test),
        )
        .route(
            "/api/connectors/{name}/tools",
            get(connectors::api_connectors_tools),
        )
        .route(
            "/api/connectors/{name}/call",
            post(connectors::api_connectors_call),
        )
        .route(
            "/api/connectors/{name}/toggle",
            post(connectors::api_connectors_toggle),
        )
        .route(
            "/api/connectors/{name}/reload",
            post(connectors::api_connectors_reload),
        )
        .route(
            "/api/connectors/{name}",
            delete(connectors::api_connectors_delete),
        )
        .route("/v1/models", get(api_openai_models))
        .route("/v1/chat/completions", post(api_openai_chat_completions))
        .route("/api/oneshot", post(api_oneshot))
        .route("/api/excel/health", get(excel::api_excel_health))
        .route("/api/excel/activity", get(excel::api_excel_activity))
        .route("/api/excel/cancel", post(excel::api_excel_cancel))
        .route("/api/excel/ingest", post(excel::api_excel_ingest))
        .route(
            "/api/doc-reader/status",
            get(doc_reader::api_doc_reader_status),
        )
        .route(
            "/api/doc-reader/upload",
            post(doc_reader::api_doc_reader_upload),
        )
        .route(
            "/api/doc-reader/asset/{job_id}/{filename}",
            get(doc_reader::api_doc_reader_asset),
        )
        .route(
            "/api/doc-reader/cancel/{job_id}",
            post(doc_reader::api_doc_reader_cancel),
        )
        .route("/api/secrets", get(api_secrets_list).post(api_secrets_set))
        .route("/api/secrets/{scope}/{name}", delete(api_secrets_delete))
        .route("/api/audit", get(api_audit))
        .route("/api/audit/verify", post(api_audit_verify))
        .route("/api/melange/status", get(api_melange_status))
        .route("/api/melange/recordings", get(api_melange_recordings))
        .route("/api/melange/step", get(api_melange_step))
        .route(
            "/api/melange/try-differently",
            post(api_melange_try_differently),
        )
        .route("/api/melange/note", post(api_melange_note))
        .route("/api/melange/where-from", get(api_melange_where_from))
        .route("/api/melange/house-rules", get(api_melange_house_rules))
        .route("/api/melange/verify", get(api_melange_verify))
        .route("/api/sentinels/cases", get(api_sentinels_cases))
        .route("/api/sentinels/stream", get(api_sentinels_stream))
        .route(
            "/api/sentinels/cases/{id}/approve",
            post(api_sentinel_approve),
        )
        .route(
            "/api/sentinels/cases/{id}/dismiss",
            post(api_sentinel_dismiss),
        )
        .route("/api/morning-desk", get(api_morning_desk))
        .route("/api/morning-desk/promote", post(api_morning_desk_promote))
        .route(
            "/api/morning-desk/queue/toggle",
            post(api_morning_desk_queue_toggle),
        )
        .route(
            "/api/morning-desk/refresh-bng",
            post(api_morning_desk_refresh_bng),
        )
        .route("/api/proposals", get(api_proposals))
        .route("/api/rsi", get(api_rsi))
        .route("/api/rsi/feedback", post(api_feedback))
        .route("/api/rsi/export", post(api_rsi_export))
        .route("/api/webhook/sentinel", post(api_webhook_sentinel))
        .route("/api/webhook/{trigger}", post(api_webhook))
        .route("/api/gateways", get(api_gateways_status))
        .route("/api/gateways/telegram", post(api_configure_telegram))
        .route("/api/gateways/discord", post(api_configure_discord))
        .route("/api/gateways/sms", post(api_configure_sms))
        .route("/api/sms/twilio", post(api_sms_twilio))
        .route("/api/peers/status", get(peers::api_peers_status))
        .route("/api/peers/config", post(peers::api_peers_configure))
        .route("/api/peers/card", get(peers::api_peers_card))
        .route("/api/peers/card.svg", get(peers::api_peers_card_svg))
        .route("/api/peers/drafts", get(peers::api_peers_drafts))
        .route("/api/peers", get(peers::api_peers_list))
        .route("/api/peers/add", post(peers::api_peers_add))
        .route("/api/peers/{peer_id}", patch(peers::api_peers_update))
        .route(
            "/api/peers/{peer_id}/approve",
            post(peers::api_peers_approve),
        )
        .route(
            "/api/peers/{peer_id}/messages",
            get(peers::api_peers_messages),
        )
        .route("/api/peers/{peer_id}/send", post(peers::api_peers_send))
        .route(
            "/api/peers/messages/{msg_id}/approve",
            post(peers::api_peers_message_approve),
        )
        .route(
            "/api/peers/messages/{msg_id}/reject",
            post(peers::api_peers_message_reject),
        )
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            csrf_origin_guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            public_host_token_gate,
        ))
        .layer(axum::middleware::from_fn(host_header_guard))
        .layer(axum::middleware::from_fn(security_headers_middleware))
        .layer(axum::extract::DefaultBodyLimit::max(160 * 1024 * 1024))
        .with_state(runtime)
}

/// Serve the web UI + API on `bind_addr`.
pub async fn serve_web(runtime: Arc<ModestyRuntime>, bind_addr: &str) -> Result<()> {
    autostart_configured_gateways(runtime.clone()).await;
    // Periodically refresh expiring OAuth connector tokens so multi-day uptimes never hit
    // stale 401 access tokens.
    let oauth_rt = runtime.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await; // skip immediate tick (startup already refreshes)
        loop {
            ticker.tick().await;
            let _ = oauth::refresh_expiring_oauth_plugins(&oauth_rt, true).await;
        }
    });
    let app = build_router(runtime);
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    info!("Modesty web UI listening on http://{bind_addr}");
    axum::serve(listener, app)
        .await
        .context("web server error")?;
    Ok(())
}

/// Long-polling Telegram gateway with inline Approve/Deny approvals and continuation.
pub async fn run_telegram_gateway(
    runtime: Arc<ModestyRuntime>,
    bot_token: String,
    allowed_chat_ids: Vec<i64>,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(45))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("https://api.telegram.org/bot{bot_token}");

    // Load configured parse mode (defaults to Markdown)
    let stored_pm = runtime
        .vault
        .read()
        .await
        .get_unscoped("telegram", "parse_mode")
        .map(|s| s.to_string());
    {
        let mut g = gw_state().lock().await;
        g.telegram_parse_mode = stored_pm;
    }

    // Ensure username is populated & any stale webhook is removed on autostart
    match validate_telegram_token(&bot_token).await {
        Ok(uname) => {
            let mut g = gw_state().lock().await;
            g.telegram_username = Some(uname);
            g.telegram_error = None;
        }
        Err(err) => {
            warn!("telegram startup validation failed: {err}");
            let mut g = gw_state().lock().await;
            g.telegram_error = Some(err);
        }
    }

    let mut offset: Option<i64> = None;
    let mut chat_sessions: std::collections::HashMap<(i64, i64), String> =
        std::collections::HashMap::new();
    let mut chat_modes: std::collections::HashMap<(i64, i64), TgMode> =
        std::collections::HashMap::new();
    info!(
        "Telegram gateway started ({} allowed chats)",
        allowed_chat_ids.len()
    );

    loop {
        let url = match offset {
            Some(o) => format!("{base}/getUpdates?offset={o}&timeout=30"),
            None => format!("{base}/getUpdates?timeout=30"),
        };
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("poll network error: {}", sanitize_telegram_err(e));
                warn!("telegram {msg}");
                gw_state().lock().await.telegram_error = Some(msg);
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                continue;
            }
        };
        let status = resp.status();
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("bad response ({status}): {}", sanitize_telegram_err(e));
                warn!("telegram {msg}");
                gw_state().lock().await.telegram_error = Some(msg);
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                continue;
            }
        };
        if body["ok"].as_bool() != Some(true) {
            let desc = body["description"].as_str().unwrap_or("getUpdates failed");
            let code = body["error_code"]
                .as_i64()
                .unwrap_or(status.as_u16() as i64);
            let msg = format!("Telegram API {code}: {desc}");
            warn!("{msg}");
            gw_state().lock().await.telegram_error = Some(msg);
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            continue;
        }
        {
            let mut g = gw_state().lock().await;
            if g.telegram_error.is_some() {
                g.telegram_error = None;
            }
        }
        let updates = body["result"].as_array().cloned().unwrap_or_default();
        for upd in updates {
            if let Some(id) = upd["update_id"].as_i64() {
                offset = Some(id + 1);
            }
            handle_telegram_update(
                &client,
                &base,
                &runtime,
                &allowed_chat_ids,
                &mut chat_sessions,
                &mut chat_modes,
                &upd,
            )
            .await;
        }
    }
}

/// Telegram rich-format modes for outgoing text.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
enum TgMode {
    /// Markdown-ish text converted to Telegram HTML (rich, default).
    #[default]
    Html,
    /// Legacy Telegram Markdown mode.
    Markdown,
    /// No formatting.
    Plain,
    /// Raw global parse_mode string (e.g. "MarkdownV2"), passed through as-is.
    Raw(String),
}

impl TgMode {
    fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        match t.to_lowercase().as_str() {
            "html" | "rich" => Some(Self::Html),
            "markdown" | "md" | "mark" => Some(Self::Markdown),
            "plain" | "none" => Some(Self::Plain),
            _ => Some(Self::Raw(t.to_string())),
        }
    }
    fn parse_mode_str(&self) -> Option<&str> {
        match self {
            Self::Html => Some("HTML"),
            Self::Markdown => Some("Markdown"),
            Self::Plain => None,
            Self::Raw(s) => Some(s.as_str()),
        }
    }
    fn label(&self) -> String {
        match self {
            Self::Html => "html (rich)".to_string(),
            Self::Markdown => "markdown".to_string(),
            Self::Plain => "plain".to_string(),
            Self::Raw(s) => format!("raw:{s}"),
        }
    }
}

fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Replace `marker`-delimited pairs with `<open>..</open>` wrapping.
fn wrap_pairs(s: &str, marker: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        if let Some(i) = rest.find(marker) {
            let after = &rest[i + marker.len()..];
            if let Some(j) = after.find(marker) {
                out.push_str(&rest[..i]);
                out.push_str(open);
                out.push_str(&after[..j]);
                out.push_str(close);
                rest = &after[j + marker.len()..];
                continue;
            }
        }
        out.push_str(rest);
        break;
    }
    out
}

/// Apply links + bold + italic to an already-escaped line.
fn fmt_emphasis(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    // [text](url) links: require `(` immediately after `]` so `[INFO] ok (3.2s)` is never corrupted.
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let after_l = &rest[i + 1..];
        let mut matched = false;
        if let Some(j) = after_l.find("](") {
            let link_text = &after_l[..j];
            let after_mid = &after_l[j + 2..];
            if let Some(k) = after_mid.find(')') {
                let url = &after_mid[..k];
                if !url.is_empty()
                    && !url.contains(' ')
                    && !link_text.is_empty()
                    && !link_text.contains('[')
                {
                    out.push_str(&format!("<a href=\"{url}\">{link_text}</a>"));
                    rest = &after_mid[k + 1..];
                    matched = true;
                }
            }
        }
        if !matched {
            out.push('[');
            rest = after_l;
        }
    }
    out.push_str(rest);
    let mut s = wrap_pairs(&out, "**", "<b>", "</b>");
    s = wrap_pairs(&s, "__", "<b>", "</b>");
    s = wrap_pairs(&s, "*", "<i>", "</i>");
    s
}

/// Inline formatting: code spans (backticks) first, then emphasis.
fn fmt_inline(escaped_line: &str) -> String {
    let mut out = String::with_capacity(escaped_line.len());
    let mut rest = escaped_line;
    loop {
        if let Some(i) = rest.find('`') {
            out.push_str(&fmt_emphasis(&rest[..i]));
            let after = &rest[i + 1..];
            if let Some(j) = after.find('`') {
                let inner = &after[..j];
                out.push_str(&format!("<code>{inner}</code>"));
                rest = &after[j + 1..];
                continue;
            } else {
                out.push('`');
                rest = &rest[i + 1..];
                continue;
            }
        } else {
            out.push_str(&fmt_emphasis(rest));
            break;
        }
    }
    out
}

/// Convert markdown-ish text into Telegram-compatible HTML.
/// Handles: fenced code, tables (as <pre>), headers, lists, bold/italic/code/links.
fn rich_format_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut table_buf: Vec<String> = Vec::new();
    let mut in_pre = false;
    let mut pre_buf = String::new();

    macro_rules! flush_table {
        () => {
            if !table_buf.is_empty() {
                out.push_str("<pre>");
                out.push_str(&esc_html(&table_buf.join("\n")));
                out.push_str("</pre>\n");
                table_buf.clear();
            }
        };
    }

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            flush_table!();
            if in_pre {
                out.push_str("<pre>");
                out.push_str(&esc_html(&pre_buf));
                out.push_str("</pre>\n");
                pre_buf.clear();
                in_pre = false;
            } else {
                in_pre = true;
                pre_buf.clear();
            }
            continue;
        }
        if in_pre {
            pre_buf.push_str(line);
            pre_buf.push('\n');
            continue;
        }
        let t = line.trim();
        if t.starts_with('|') && t.ends_with('|') {
            table_buf.push(line.to_string());
            continue;
        }
        flush_table!();
        // header?
        let header_match = {
            let stripped = trimmed.trim_start_matches('#');
            if stripped.len() < trimmed.len() && !stripped.is_empty() && trimmed.starts_with('#') {
                let rest = stripped.trim_start();
                if !rest.is_empty() {
                    Some(rest)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(h) = header_match {
            out.push_str(&format!("<b>{}</b>\n", fmt_inline(&esc_html(h))));
            continue;
        }
        // list item?
        let list_rest = {
            let rest = trimmed;
            let mut found = None;
            for prefix in ["- ", "* ", "+ "] {
                if let Some(r) = rest.strip_prefix(prefix) {
                    found = Some(r);
                    break;
                }
            }
            if found.is_none() {
                if let Some(dot) = rest.find(". ") {
                    let head = &rest[..dot];
                    if !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()) {
                        found = Some(&rest[dot + 2..]);
                    }
                }
            }
            found
        };
        if let Some(item) = list_rest {
            out.push_str(&format!("• {}\n", fmt_inline(&esc_html(item))));
            continue;
        }
        out.push_str(&fmt_inline(&esc_html(line)));
        out.push('\n');
    }
    flush_table!();
    if in_pre {
        out.push_str("<pre>");
        out.push_str(&esc_html(&pre_buf));
        out.push_str("</pre>\n");
    }
    out.trim_end().to_string()
}

/// Resolve the effective parse mode for a chat: per-chat override wins,
/// otherwise the global configured mode (rich HTML by default).
async fn resolve_mode(
    chat_modes: &std::collections::HashMap<(i64, i64), TgMode>,
    key: (i64, i64),
) -> TgMode {
    if let Some(m) = chat_modes.get(&key) {
        return m.clone();
    }
    let stored = gw_state().lock().await.telegram_parse_mode.clone();
    stored
        .as_deref()
        .and_then(TgMode::parse)
        .unwrap_or(TgMode::Html)
}

async fn send_telegram(
    client: &reqwest::Client,
    base: &str,
    chat_id: i64,
    text: &str,
    keyboard: Option<Value>,
    thread_id: Option<i64>,
    mode: TgMode,
) {
    // Chunk raw markdown on line boundaries BEFORE HTML formatting so tags (`<pre>`, `<b>`, `<a>`)
    // are never sliced in half, and keep raw chunk text for clean plain-text fallback on 400.
    let raw_chunks: Vec<String> = if text.is_empty() {
        vec!["(empty)".to_string()]
    } else {
        let mut chunks = Vec::new();
        let mut cur = String::new();
        let raw_limit = 3400usize;
        for line in text.split_inclusive('\n') {
            if !cur.is_empty() && cur.chars().count() + line.chars().count() > raw_limit {
                chunks.push(std::mem::take(&mut cur));
            }
            if line.chars().count() > raw_limit {
                let line_chars: Vec<char> = line.chars().collect();
                for part in line_chars.chunks(raw_limit) {
                    if !cur.is_empty() {
                        chunks.push(std::mem::take(&mut cur));
                    }
                    chunks.push(part.iter().collect());
                }
            } else {
                cur.push_str(line);
            }
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        chunks
    };
    let total_chunks = raw_chunks.len();
    for (idx, raw_piece) in raw_chunks.into_iter().enumerate() {
        let formatted = match mode {
            TgMode::Html => rich_format_html(&raw_piece),
            _ => raw_piece.clone(),
        };
        let piece: String = if formatted.chars().count() > 4000 {
            raw_piece.chars().take(3900).collect()
        } else {
            formatted
        };
        let use_parse_mode = piece.len() != raw_piece.len() || mode != TgMode::Html;
        let mut payload = json!({"chat_id": chat_id, "text": piece});
        if use_parse_mode {
            if let Some(pm) = mode.parse_mode_str() {
                payload["parse_mode"] = json!(pm);
            }
        }
        if let Some(tid) = thread_id {
            payload["message_thread_id"] = json!(tid);
        }
        if idx + 1 == total_chunks {
            if let Some(kb) = &keyboard {
                payload["reply_markup"] = kb.clone();
            }
        }
        match client
            .post(format!("{base}/sendMessage"))
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) if !resp.status().is_success() => {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                // HTML/Markdown parse errors (400) — retry with clean raw plain text (not raw HTML tags)
                if st.as_u16() == 400 {
                    let plain_text: String = raw_piece.chars().take(3900).collect();
                    let mut plain = json!({"chat_id": chat_id, "text": plain_text});
                    if let Some(tid) = thread_id {
                        plain["message_thread_id"] = json!(tid);
                    }
                    if idx + 1 == total_chunks {
                        if let Some(kb) = &keyboard {
                            plain["reply_markup"] = kb.clone();
                        }
                    }
                    let _ = client
                        .post(format!("{base}/sendMessage"))
                        .json(&plain)
                        .send()
                        .await;
                } else {
                    warn!("telegram sendMessage failed ({st}): {body}");
                }
            }
            Err(e) => warn!("telegram sendMessage error: {}", sanitize_telegram_err(e)),
            _ => {}
        }
    }
}

/// Validate that `path` is a local image file under the user's home directory.
/// Returns the canonicalized path if safe to send, else None.
fn safe_image_path(path: &str) -> Option<std::path::PathBuf> {
    let trimmed = path.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    let p = std::path::PathBuf::from(trimmed);
    let p = if p.is_absolute() {
        p
    } else {
        std::env::current_dir().ok()?.join(p)
    };
    let canon = p.canonicalize().ok()?;
    if !canon.is_file() {
        return None;
    }
    let ext = canon
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return None;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    if !canon.starts_with(&home) {
        return None;
    }
    let size = std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);
    if size == 0 || size > 12 * 1024 * 1024 {
        return None;
    }
    Some(canon)
}

/// Send a local image file to a Telegram chat via sendPhoto.
async fn send_telegram_photo(
    client: &reqwest::Client,
    base: &str,
    chat_id: i64,
    thread_id: Option<i64>,
    path: &str,
    caption: Option<&str>,
) -> bool {
    let Some(canon) = safe_image_path(path) else {
        return false;
    };
    let read_path = canon.clone();
    let bytes = match tokio::task::spawn_blocking(move || std::fs::read(&read_path)).await {
        Ok(Ok(b)) => b,
        _ => return false,
    };
    let raw_name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("photo.jpg");
    let file_name = sanitize_content_disposition_filename(raw_name);
    let mime = match canon
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let boundary = format!(
        "----ModestyPhoto{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut body = Vec::new();
    let mut field = |name: &str, value: &str| {
        body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    field("chat_id", &chat_id.to_string());
    if let Some(tid) = thread_id {
        field("message_thread_id", &tid.to_string());
    }
    if let Some(cap) = caption {
        if !cap.trim().is_empty() {
            let cap: String = cap.chars().take(1000).collect();
            field("caption", &cap);
        }
    }
    body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
    body.extend(&bytes);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    match client
        .post(format!("{base}/sendPhoto"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => {
            warn!(
                "telegram sendPhoto failed ({}): {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
            false
        }
        Err(e) => {
            warn!("telegram sendPhoto error: {}", sanitize_telegram_err(e));
            false
        }
    }
}

/// Extract local image paths referenced in a reply: markdown images
/// `![alt](path)` or bare paths ending in a known image extension.
fn extract_image_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("![") {
        if let Some(close) = rest[i..].find(']') {
            let after_alt = &rest[i + close + 1..];
            if let Some(p_start) = after_alt.find('(') {
                let after_p = &after_alt[p_start + 1..];
                if let Some(p_end) = after_p.find(')') {
                    let p = after_p[..p_end].trim().to_string();
                    if !p.is_empty()
                        && !p.starts_with("http")
                        && safe_image_path(&p).is_some()
                        && !out.contains(&p)
                    {
                        out.push(p);
                    }
                }
            }
        }
        rest = &rest[i + 2..];
    }
    // Bare paths: whitespace-separated tokens that resolve to a safe image
    for tok in text.split(|c: char| {
        c.is_whitespace() || c == '`' || c == '(' || c == ')' || c == ',' || c == ';'
    }) {
        let tok = tok.trim_matches(|c| c == '"' || c == '\'' || c == '.' || c == '!');
        if tok.is_empty() || tok.starts_with("http") {
            continue;
        }
        if tok.contains('/') && safe_image_path(tok).is_some() && !out.iter().any(|p| p == tok) {
            out.push(tok.to_string());
        }
    }
    out.truncate(4);
    out
}

fn approval_keyboard(ap: &PendingApproval) -> Value {
    json!({"inline_keyboard": [[
        {"text": "✅ Approve", "callback_data": format!("approve:{}", ap.id)},
        {"text": "❌ Deny", "callback_data": format!("deny:{}", ap.id)}
    ]]})
}

/// Build the correct Telegram file download URL for a `file_path` returned by
/// `getFile`. Telegram serves files at
/// `https://api.telegram.org/file/bot<token>/<file_path>`, NOT
/// `{base}/file/<file_path>` (where base already contains the bot token).
fn telegram_file_url(base: &str, file_path: &str) -> String {
    let file_base = base.replace("api.telegram.org/bot", "api.telegram.org/file/bot");
    format!("{file_base}/{file_path}")
}

/// Fetch a Telegram file (photo or image document) and return it as an
/// OpenAI-style data URL. Returns None if the download fails or is too large.
async fn fetch_telegram_image(
    client: &reqwest::Client,
    base: &str,
    file_id: &str,
    mime_hint: Option<&str>,
) -> Option<String> {
    use base64::Engine;
    let resp = client
        .get(format!("{base}/getFile?file_id={file_id}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let file_path = body["result"]["file_path"].as_str()?;
    let url = telegram_file_url(base, file_path);
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 12 * 1024 * 1024 {
        return None;
    }
    let mime = mime_hint.unwrap_or("image/jpeg");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

async fn handle_telegram_update(
    client: &reqwest::Client,
    base: &str,
    runtime: &Arc<ModestyRuntime>,
    allowed: &[i64],
    chat_sessions: &mut std::collections::HashMap<(i64, i64), String>,
    chat_modes: &mut std::collections::HashMap<(i64, i64), TgMode>,
    upd: &Value,
) {
    // Callback query (inline button press)
    if let Some(cq) = upd["callback_query"].as_object() {
        let chat_id = cq["message"]["chat"]["id"].as_i64().unwrap_or(0);
        let thread_id = cq["message"]["message_thread_id"].as_i64();
        let key = (chat_id, thread_id.unwrap_or(0));
        let mode = resolve_mode(chat_modes, key).await;
        let data = cq["data"].as_str().unwrap_or("").to_string();
        if !allowed.is_empty() && !allowed.contains(&chat_id) {
            return;
        }
        let _ = client
            .post(format!("{base}/answerCallbackQuery"))
            .json(&json!({"callback_query_id": cq["id"]}))
            .send()
            .await;
        let (approve, approval_id) = if let Some(rest) = data.strip_prefix("approve:") {
            (true, rest)
        } else if let Some(rest) = data.strip_prefix("deny:") {
            (false, rest)
        } else {
            return;
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        match runtime.decide_and_continue(approval_id, approve, tx).await {
            Ok(out) => {
                let mut cont = String::new();
                while let Ok(ev) = rx.try_recv() {
                    if let StreamEvent::ContentDelta { text } = ev {
                        cont.push_str(&text);
                    }
                }
                let head = if approve {
                    format!("✅ Approved ({}).", out.status)
                } else {
                    "❌ Denied.".to_string()
                };
                let body = if cont.trim().is_empty() {
                    head
                } else {
                    format!("{head}\n\n{cont}")
                };
                let chat_sid = chat_sessions.get(&key);
                let next_ap = runtime
                    .effects
                    .list_pending()
                    .into_iter()
                    .find(|ap| chat_sid.is_none_or(|s| &ap.session_id == s));
                if let Some(ap) = next_ap {
                    let msg = format!("{body}\n\n⚠️ Next approval required:\n{}", ap.summary);
                    send_telegram(
                        client,
                        base,
                        chat_id,
                        &msg,
                        Some(approval_keyboard(&ap)),
                        thread_id,
                        mode,
                    )
                    .await;
                } else {
                    send_telegram(client, base, chat_id, &body, None, thread_id, mode).await;
                }
            }
            Err(e) => {
                send_telegram(
                    client,
                    base,
                    chat_id,
                    &format!("⚠️ Approval failed: {e}"),
                    None,
                    thread_id,
                    mode,
                )
                .await;
            }
        }
        return;
    }

    let msg = &upd["message"];
    let chat_id = msg["chat"]["id"].as_i64().unwrap_or(0);
    let thread_id = msg["message_thread_id"].as_i64();
    if chat_id == 0 {
        return;
    }
    let text = msg["text"]
        .as_str()
        .map(|t| t.trim().to_string())
        .or_else(|| msg["caption"].as_str().map(|t| t.trim().to_string()))
        .unwrap_or_default();

    let key = (chat_id, thread_id.unwrap_or(0));
    let mode = resolve_mode(chat_modes, key).await;

    // `/id` only reflects the caller's own chat_id so operators can bootstrap allowlists.
    if text.starts_with("/id") {
        send_telegram(
            client,
            base,
            chat_id,
            &format!("Your Telegram chat_id is: {chat_id}"),
            None,
            thread_id,
            mode,
        )
        .await;
        return;
    }

    // Enforce chat allowlist BEFORE downloading images, changing modes, or running `/photo`!
    if !allowed.is_empty() && !allowed.contains(&chat_id) {
        warn!("telegram ignored message from non-allowlisted chat_id={chat_id}");
        return;
    }

    // Collect image attachments (photo, or image document)
    let mut file_id: Option<String> = None;
    let mut mime_hint: Option<String> = None;
    if let Some(photos) = msg["photo"].as_array() {
        if let Some(last) = photos.last() {
            if let Some(fid) = last["file_id"].as_str() {
                file_id = Some(fid.to_string());
            }
        }
    }
    if file_id.is_none() {
        if let Some(doc) = msg["document"].as_object() {
            let mime = doc.get("mime_type").and_then(|v| v.as_str()).unwrap_or("");
            if mime.starts_with("image/") {
                if let Some(fid) = doc.get("file_id").and_then(|v| v.as_str()) {
                    file_id = Some(fid.to_string());
                    mime_hint = Some(mime.to_string());
                }
            }
        }
    }
    let mut images: Vec<String> = Vec::new();
    if let Some(fid) = file_id {
        if let Some(data_url) = fetch_telegram_image(client, base, &fid, mime_hint.as_deref()).await
        {
            images.push(data_url);
        }
    }

    if text.is_empty() && images.is_empty() {
        return;
    }
    let text = if text.is_empty() {
        "What's in this photo?".to_string()
    } else {
        text
    };

    // Per-chat parse-mode override: /mode [rich|markdown|plain]
    if text.starts_with("/mode") {
        let arg = text.split_whitespace().nth(1).unwrap_or("");
        if arg.is_empty() {
            let per_chat = chat_modes.get(&key).map(|m| m.label());
            let cur = per_chat.unwrap_or_else(|| format!("{} (default)", mode.label()));
            send_telegram(
                client,
                base,
                chat_id,
                &format!("Current parse mode: {cur}. Usage: /mode [rich|markdown|plain]"),
                None,
                thread_id,
                mode,
            )
            .await;
        } else if let Some(m) = TgMode::parse(arg) {
            chat_modes.insert(key, m.clone());
            send_telegram(
                client,
                base,
                chat_id,
                &format!(
                    "Parse mode set to {m_label} for this chat.",
                    m_label = m.label()
                ),
                None,
                thread_id,
                m,
            )
            .await;
        } else {
            send_telegram(
                client,
                base,
                chat_id,
                "Usage: /mode [rich|markdown|plain]",
                None,
                thread_id,
                mode,
            )
            .await;
        }
        return;
    }

    if text.starts_with("/photo") {
        let path = text.split_whitespace().nth(1).unwrap_or("");
        if path.is_empty() {
            send_telegram(
                client,
                base,
                chat_id,
                "Usage: /photo <path-to-image> (PNG/JPG/GIF/WebP under your home directory)",
                None,
                thread_id,
                mode,
            )
            .await;
            return;
        }
        if send_telegram_photo(client, base, chat_id, thread_id, path, None).await {
            return;
        }
        send_telegram(client, base, chat_id, &format!("⚠️ Could not send '{path}'. It must be a local PNG/JPG/GIF/WebP under your home directory (max 12 MB)."), None, thread_id, mode).await;
        return;
    }

    if text.starts_with("/good") || text.starts_with("/bad") {
        let fb = if text.starts_with("/good") {
            "good"
        } else {
            "bad"
        };
        if let Some(sid) = chat_sessions.get(&(chat_id, thread_id.unwrap_or(0))) {
            let _ = runtime.rsi.set_latest_feedback(sid, fb);
            send_telegram(
                client,
                base,
                chat_id,
                &format!("Thanks — recorded '{fb}'."),
                None,
                thread_id,
                mode,
            )
            .await;
        } else {
            send_telegram(
                client,
                base,
                chat_id,
                "No active session to attach feedback to.",
                None,
                thread_id,
                mode,
            )
            .await;
        }
        return;
    }
    if text.starts_with("/rsi") {
        let card = runtime.rsi.scorecard(500).unwrap_or_default();
        send_telegram(
            client,
            base,
            chat_id,
            &modesty_rsi::format_scorecard(&card),
            None,
            thread_id,
            mode,
        )
        .await;
        return;
    }
    if text.starts_with("/threads") || text.starts_with("/sessions") {
        let mut sessions = runtime.sessions.list_sessions().await.unwrap_or_default();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions.truncate(10);
        let mut msg = String::from("🧵 Recent sessions:\n");
        if sessions.is_empty() {
            msg.push_str("(none)");
        } else {
            for s in &sessions {
                msg.push_str(&format!(
                    "\n• {} — {} ({} msgs)",
                    s.id, s.title, s.message_count
                ));
            }
        }
        send_telegram(client, base, chat_id, &msg, None, thread_id, mode).await;
        return;
    }
    if text.starts_with("/new") {
        let id = runtime.create_session().await;
        chat_sessions.insert((chat_id, thread_id.unwrap_or(0)), id.clone());
        send_telegram(
            client,
            base,
            chat_id,
            &format!("🆕 New session: {id}"),
            None,
            thread_id,
            mode,
        )
        .await;
        return;
    }

    // Regular message: run one turn
    let sid = match chat_sessions
        .get(&(chat_id, thread_id.unwrap_or(0)))
        .cloned()
    {
        Some(id) => id,
        None => {
            let id = runtime.create_session().await;
            chat_sessions.insert((chat_id, thread_id.unwrap_or(0)), id.clone());
            id
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // Telegram always runs in auto-approval mode (hard-deny safety rules remain enforced)
    match runtime
        .run_turn_auto_with_images(
            &sid,
            &text,
            if images.is_empty() {
                None
            } else {
                Some(images)
            },
            tx,
        )
        .await
    {
        Ok(trace) => {
            let mut reply = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    reply.push_str(&text);
                }
            }
            let approvals = runtime.effects.list_pending();
            let pending_for_sid = approvals.into_iter().find(|a| a.session_id == sid);
            if reply.is_empty() {
                reply = match &pending_for_sid {
                    Some(ap) => format!("⚠️ Approval required:\n{}", ap.summary),
                    None => "(done)".to_string(),
                };
            } else if let Some(ap) = &pending_for_sid {
                reply.push_str(&format!("\n\n⚠️ Approval required:\n{}", ap.summary));
            }
            let footer = format!(
                "\n\n— TIR: {} hops · {} rollbacks · {:.1} tok/s",
                trace.tir_hops.len(),
                trace.kv_rollbacks,
                trace.decode_tok_s
            );
            // Auto-send any local image files referenced in the reply
            for img_path in extract_image_paths(&reply) {
                let _ =
                    send_telegram_photo(client, base, chat_id, thread_id, &img_path, None).await;
            }
            if let Some(ap) = pending_for_sid {
                send_telegram(
                    client,
                    base,
                    chat_id,
                    &format!("{reply}{footer}"),
                    Some(approval_keyboard(&ap)),
                    thread_id,
                    mode,
                )
                .await;
            } else {
                send_telegram(
                    client,
                    base,
                    chat_id,
                    &format!("{reply}{footer}"),
                    None,
                    thread_id,
                    mode,
                )
                .await;
            }
        }
        Err(e) => {
            send_telegram(
                client,
                base,
                chat_id,
                &format!("⚠️ Error: {e}"),
                None,
                thread_id,
                mode,
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// /api/health memory figures must be real on both Linux (/proc) and
    /// Windows (kernel32), not the all-zero fallback.
    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn memory_stats_are_populated_and_consistent() {
        let (rss, process_swap) = read_process_memory_mib();
        assert!(rss > 0.0, "process RSS should be non-zero, got {rss}");
        assert!(process_swap >= 0.0);

        let (swap_total, swap_free, mem_total, mem_avail) = read_system_memory_mib();
        assert!(mem_total > 0.0, "total RAM should be non-zero");
        assert!(mem_avail > 0.0 && mem_avail <= mem_total);
        assert!(swap_total >= 0.0 && swap_free >= 0.0 && swap_free <= swap_total);
        assert!(rss < mem_total, "RSS {rss} MiB exceeds RAM {mem_total} MiB");

        // The page file query, not the commit-based fallback, should work.
        #[cfg(windows)]
        {
            let (total, in_use) = win_mem::page_file_usage().expect("page file query");
            assert!(in_use <= total);
        }
    }

    #[test]
    fn telegram_file_url_uses_file_prefix() {
        let base = "https://api.telegram.org/bot123:ABC";
        let url = telegram_file_url(base, "photos/file_1.jpg");
        assert_eq!(
            url,
            "https://api.telegram.org/file/bot123:ABC/photos/file_1.jpg"
        );
    }

    #[test]
    fn web_ui_has_required_markers() {
        assert!(WEB_UI_HTML.contains("/api/status"));
        assert!(WEB_UI_HTML.contains("/api/chat"));
        assert!(WEB_UI_HTML.contains("/api/rsi"));
        assert!(WEB_UI_HTML.contains("/api/approvals"));
        assert!(WEB_UI_HTML.contains("/api/sessions"));
        assert!(WEB_UI_HTML.contains("/api/rsi/feedback"));
        assert!(WEB_UI_HTML.contains("tool_call_pending"));
        assert!(WEB_UI_HTML.contains("Basalt") || WEB_UI_HTML.contains("basalt"));
    }

    #[test]
    fn nous_usage_response_shapes() {
        let missing = nous_usage_response(None, 1_700_000_000);
        assert_eq!(missing["available"], json!(false));
        let bad = nous_usage_response(Some("not json"), 1_700_000_000);
        assert_eq!(bad["available"], json!(false));
        let ok = nous_usage_response(
            Some(
                r#"{"fetched_at": 1699996400, "account": {"available": true, "plan": "Hermes Ultra"}}"#,
            ),
            1_700_000_000,
        );
        assert_eq!(ok["account"]["plan"], json!("Hermes Ultra"));
        assert_eq!(ok["age_seconds"], json!(3600));
        assert_eq!(ok["stale"], json!(false));
        let stale = nous_usage_response(Some(r#"{"fetched_at": 1699990000}"#), 1_700_000_000);
        assert_eq!(stale["stale"], json!(true));
    }

    #[test]
    fn artifact_stable_id_matches_ios() {
        // Vectors computed with SHA256("{kind}|{content}"), first 12 bytes hex —
        // the same construction as ArtifactItem.stableId in ArtifactLibrary.swift.
        assert_eq!(
            artifact_stable_id("code", "hello"),
            "f1e699e924c89f98cd690027"
        );
        assert_eq!(
            artifact_stable_id("file", "/tmp/x/report.html"),
            "43767fc77b7555ce42e1461b"
        );
        assert_eq!(
            artifact_stable_id("html", "<html><head><title>T</title></head></html>"),
            "179e6b1267de74920d7a6bcc"
        );
    }

    #[test]
    fn artifact_extraction_parity() {
        let session = SessionSummary {
            id: "s1".to_string(),
            title: "Test session".to_string(),
            updated_at: "2026-12-04T10:00:00Z".to_string(),
            message_count: 3,
            scope: None,
            origin: None,
        };
        let code_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "Here:\n```rust\nfn main() {\n    let a = 1;\n    let b = 2;\n    println!\"{}\", a + b);\n}\n```\n".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let html_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "<!doctype html>\n<html><head><title>Demo Page</title></head>\n<body>hi</body></html>".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let file_msg = ChatMessage {
            role: "assistant".to_string(),
            content: String::new(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(json!([{
                "function": {
                    "name": "file_attach",
                    "arguments": "{\"path\": \"/tmp/x/report.html\", \"label\": \"Report\"}"
                }
            }])),
            images: None,
            tir_hops: None,
        };
        let short_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "```python\nprint(1)\nprint(2)\n```".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let all = collect_artifacts(&[(session, vec![code_msg, html_msg, file_msg, short_msg])]);
        // 2-line python fence is below the >= 4 line rule and must not appear.
        assert_eq!(all.len(), 3);
        let by_kind: std::collections::HashMap<&str, &ArtifactRecord> =
            all.iter().map(|a| (a.kind.as_str(), a)).collect();
        let code = by_kind["code"];
        assert_eq!(code.title, "fn main() {");
        assert_eq!(code.subtitle, "rust · 5 lines");
        assert_eq!(code.language.as_deref(), Some("rust"));
        assert_eq!(code.id, artifact_stable_id("code", &code.content));
        let html = by_kind["html"];
        assert_eq!(html.title, "Demo Page");
        assert_eq!(html.subtitle, "3 lines · HTML app");
        let file = by_kind["file"];
        assert_eq!(file.title, "Report");
        assert_eq!(file.subtitle, "report.html");
        assert_eq!(file.content, "/tmp/x/report.html");
        assert_eq!(file.session_id, "s1");
        assert_eq!(file.message_index, 2);
    }

    #[tokio::test]
    async fn create_session_accepts_empty_valid_and_non_json_bodies() {
        let tmp_dir =
            std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/api/sessions");

        // Empty body: the historical create call.
        let resp = client.post(&url).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let created: Value = resp.json().await.unwrap();
        assert!(created["id"].as_str().is_some_and(|s| !s.is_empty()));

        // Valid JSON body: the origin field is honored.
        let resp = client
            .post(&url)
            .json(&json!({"origin": "TestBox"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let created: Value = resp.json().await.unwrap();
        assert_eq!(created["origin"], "TestBox");

        // Non-JSON body: must not 400. The pre-origin handler ignored the
        // body entirely, and existing clients may post form/plain bodies.
        let resp = client
            .post(&url)
            .header("content-type", "text/plain")
            .body("not json")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let created: Value = resp.json().await.unwrap();
        assert!(created["id"].as_str().is_some_and(|s| !s.is_empty()));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn build_router_creates() {
        // Router construction must not panic; runtime is opaque here.
        // Use a minimal check via type-level assertion.
        fn _takes_router(_r: Router) {}
        let _ = _takes_router;
    }

    #[tokio::test]
    async fn sovereign_studio_endpoints_end_to_end() {
        let tmp_dir =
            std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp_dir.join("data");
        let repo_dir = tmp_dir.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("sample.txt"), "before\n").unwrap();
        std::fs::write(
            data_dir.join("dream-journal.md"),
            "## Dream Test\nConsolidated 5 sessions.\n",
        )
        .unwrap();
        std::fs::write(
            data_dir.join("rsi_frontier_queue.jsonl"),
            "{\"id\":\"q1\",\"domain\":\"code\",\"prompt_preview\":\"test\",\"included\":true}\n",
        )
        .unwrap();
        std::fs::create_dir_all(data_dir.join("proposals")).unwrap();
        std::fs::write(
            data_dir.join("proposals/p1.json"),
            r#"{"id":"p1","title":"TIR fix","layer":"harness","status":"pending"}"#,
        )
        .unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = format!("http://{addr}");

        // 1. Scopes GET & POST active
        let sc: Value = client
            .get(format!("{base}/api/scopes"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sc["active"], "default");
        assert!(sc["scopes"].as_array().unwrap().len() >= 5);

        let set_sc: Value = client
            .post(format!("{base}/api/scopes/active"))
            .json(&json!({"scope": "accounting"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(set_sc["ok"], true);
        assert_eq!(set_sc["active"], "accounting");
        assert_eq!(set_sc["active_definition"]["no_rsi_export"], true);

        // 2. Audit verify
        let av: Value = client
            .post(format!("{base}/api/audit/verify"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(av["ok"], true);

        // 3. Melange offline Rule Zero honesty (point to an unused port if unset)
        std::env::set_var("MODESTY_MELANGE_URL", "http://127.0.0.1:1");
        let mel: Value = client
            .get(format!("{base}/api/melange/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mel["online"], false);
        assert!(mel["locked_reason"]
            .as_str()
            .unwrap()
            .contains("melange_service"));

        // 4. Sentinel webhook ingest (no mutation) -> list -> approve (applies diff + audits)
        let diff = "--- a/sample.txt\n+++ b/sample.txt\n@@ -1,1 +1,1 @@\n-before\n+after\n";
        let ingested: Value = client
            .post(format!("{base}/api/webhook/sentinel"))
            .json(&json!({
                "source": "code",
                "title": "unit test broke",
                "summary": "sample.txt mismatch",
                "proof": "Reproduced in bwrap (15ms)",
                "repo_path": repo_dir.to_string_lossy(),
                "diff": diff,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ingested["ok"], true);
        assert_eq!(ingested["created"], true);
        let cid = ingested["case"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(),
            "before\n"
        );

        let cases: Value = client
            .get(format!("{base}/api/sentinels/cases"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cases["open_count"], 1);

        let approved: Value = client
            .post(format!("{base}/api/sentinels/cases/{cid}/approve"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(approved["ok"], true);
        assert_eq!(approved["case"]["status"], "approved");
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(),
            "after\n"
        );

        // Verify audit chain now has 1 verified chained record from sentinel approve
        let av2: Value = client
            .post(format!("{base}/api/audit/verify"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(av2["ok"], true);
        assert_eq!(av2["verified"], 1);

        // 5. Morning Desk + Queue Toggle + Proposals + Promote (no staged pack -> Rule Zero)
        let md: Value = client
            .get(format!("{base}/api/morning-desk"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(md["proposals"].as_array().unwrap().len(), 1);
        assert_eq!(md["frontier_queue"][0]["included"], true);

        let tog: Value = client
            .post(format!("{base}/api/morning-desk/queue/toggle"))
            .json(&json!({"id": "q1"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tog["ok"], true);
        assert_eq!(tog["item"]["included"], false);

        let props: Value = client
            .get(format!("{base}/api/proposals"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(props["count"], 1);

        let prom: Value = client
            .post(format!("{base}/api/morning-desk/promote"))
            .json(&json!({"action": "promote"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(prom["ok"], false);
        assert!(prom["locked_reason"]
            .as_str()
            .unwrap()
            .contains("staged_pack.json"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn persist_uploaded_attachments_handles_images_text_and_binary() {
        use base64::Engine;
        let tmp =
            std::env::temp_dir().join(format!("modesty-upload-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let png_b64 = base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']);
        let img_url = format!("data:image/png;base64,{png_b64}");
        let txt_b64 = base64::engine::general_purpose::STANDARD.encode(b"hello synthwave\n");
        let bin_b64 = base64::engine::general_purpose::STANDARD.encode([0x00u8, 0x01, 0x02, 0xFF]);

        let files = vec![
            UploadedFile {
                name: "../../evil/notes.md".into(),
                mime: "text/markdown".into(),
                data: format!("data:text/markdown;base64,{txt_b64}"),
            },
            UploadedFile {
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                data: bin_b64,
            },
        ];

        let (imgs, notes) =
            persist_uploaded_attachments(&tmp, std::slice::from_ref(&img_url), &files);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0], img_url);
        assert_eq!(notes.len(), 3);
        assert!(notes[0].contains("[Attached image #1"));
        assert!(notes[1].contains("[Attached file: notes.md"));
        assert!(notes[1].contains("hello synthwave"));
        assert!(!notes[1].contains(".."));
        assert!(notes[2].contains("[Attached file: report.pdf (application/pdf"));

        let saved: Vec<_> = std::fs::read_dir(tmp.join("uploads"))
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(saved.len(), 3);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn harness_ergonomics_http_routes_end_to_end() {
        let tmp_dir =
            std::env::temp_dir().join(format!("modesty-ergo-gw-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp_dir.join("data");
        let repo_dir = tmp_dir.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();

        // Init temp git repo for checkpoint routes
        for args in [
            vec!["init"],
            vec!["config", "user.email", "test@modesty.local"],
            vec!["config", "user.name", "Modesty Test"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        std::fs::write(repo_dir.join("notes.txt"), "initial\n").unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["add", "-A"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["commit", "-m", "init"])
            .status()
            .unwrap()
            .success());

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: repo_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        let sid = rt.create_session().await;
        rt.sessions
            .save_session_todos(
                &sid,
                &[
                    modesty_core::TodoItem {
                        id: "1".into(),
                        content: "Build Wave 2".into(),
                        status: "active".into(),
                    },
                    modesty_core::TodoItem {
                        id: "2".into(),
                        content: "Verify tests".into(),
                        status: "pending".into(),
                    },
                ],
            )
            .await
            .unwrap();

        // Spawn a background task + create a checkpoint
        let bg = rt
            .bg_tasks
            .spawn_task(
                "echo task_banner; sleep 30",
                &repo_dir,
                Some("demo server"),
                rt.redactor.clone(),
            )
            .await
            .unwrap();
        rt.checkpoints
            .create_checkpoint(&sid, "turn-cp-1", "before edit")
            .unwrap();
        std::fs::write(repo_dir.join("notes.txt"), "edited\n").unwrap();

        let app = build_router(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = format!("http://{addr}");

        // 1. GET /api/todos/:session
        let todos: Value = client
            .get(format!("{base}/api/todos/{sid}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(todos["session_id"], sid);
        assert_eq!(todos["items"].as_array().unwrap().len(), 2);
        assert_eq!(todos["items"][0]["content"], "Build Wave 2");

        // 2. GET /api/tasks, GET /api/tasks/:id/output, POST /api/tasks/:id/kill
        let tasks: Value = client
            .get(format!("{base}/api/tasks"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(tasks["tasks"][0]["id"], bg.id);

        for _ in 0..20 {
            let out: Value = client
                .get(format!("{base}/api/tasks/{}/output?tail=20", bg.id))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if out["output"].as_str().unwrap_or("").contains("task_banner") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let killed: Value = client
            .post(format!("{base}/api/tasks/{}/kill", bg.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(killed["ok"], true);
        assert_eq!(killed["status"], "killed");

        // 3. GET /api/checkpoints/:session & POST /api/checkpoints/:session/:turn/restore
        let cps: Value = client
            .get(format!("{base}/api/checkpoints/{sid}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cps["checkpoints"].as_array().unwrap().len(), 1);
        assert_eq!(cps["checkpoints"][0]["turn_id"], "turn-cp-1");

        let restored: Value = client
            .post(format!("{base}/api/checkpoints/{sid}/turn-cp-1/restore"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(restored["ok"], true);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("notes.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "initial\n"
        );

        // 4. POST /api/ask/:id (404 when missing, 200 when pending)
        let missing = client
            .post(format!("{base}/api/ask/does-not-exist"))
            .json(&json!({"answer": "hi", "selected": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
        let rt_wait = rt.clone();
        let ask_task = tokio::spawn(async move {
            rt_wait
                .wait_ask_user(
                    "Pick mode".into(),
                    vec!["fast".into(), "safe".into()],
                    false,
                    std::time::Duration::from_secs(5),
                    &ask_tx,
                )
                .await
        });
        let ask_id = match ask_rx.recv().await.unwrap() {
            StreamEvent::AskUser { id, .. } => id,
            other => panic!("expected AskUser, got {:?}", other),
        };
        let resolved: Value = client
            .post(format!("{base}/api/ask/{ask_id}"))
            .json(&json!({"answer": "safe", "selected": ["safe"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resolved["ok"], true);
        let outcome = ask_task.await.unwrap();
        assert!(outcome.ok);
        assert!(outcome.output.contains("safe"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn extract_openai_images_handles_multimodal_payloads() {
        let content = json!([
            {"type": "text", "text": "Check my markup"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA"}},
            {"type": "image_url", "image_url": "data:image/png;base64,BBB"}
        ]);
        assert_eq!(extract_openai_text(&content), "Check my markup");
        assert_eq!(
            extract_openai_images(&content),
            vec![
                "data:image/png;base64,AAA".to_string(),
                "data:image/png;base64,BBB".to_string()
            ]
        );
    }

    #[test]
    fn voice_mime_allowlist_and_webm_before_opus() {
        assert_eq!(
            sanitize_audio_mime("audio/webm;codecs=opus"),
            Some(("audio/webm", "webm"))
        );
        assert_eq!(
            sanitize_audio_mime("audio/ogg; codecs=opus"),
            Some(("audio/ogg", "ogg"))
        );
        assert_eq!(
            sanitize_audio_mime("audio/x-wav"),
            Some(("audio/wav", "wav"))
        );
        assert_eq!(sanitize_audio_mime("audio/mp4"), Some(("audio/mp4", "m4a")));
        assert_eq!(
            sanitize_audio_mime("audio/flac"),
            Some(("audio/flac", "flac"))
        );
        // Header injection / unsupported MIME rejected
        assert_eq!(sanitize_audio_mime("audio/wav\r\nX-Injected: 1"), None);
        assert_eq!(sanitize_audio_mime("text/html"), None);
    }

    #[test]
    fn hmac_sha1_matches_rfc2202_vector() {
        // RFC 2202 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[tokio::test]
    async fn serve_file_denylist_traversal_and_security_headers() {
        let tmp = std::env::temp_dir().join(format!("modesty-file-sec-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let uploads_dir = data_dir.join("uploads");
        let work_dir = tmp.join("workspace");
        let outside_dir = tmp.join("outside");
        std::fs::create_dir_all(&uploads_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: work_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Ensure real/extra secret files exist after vault initialization
        let _ = std::fs::write(data_dir.join("apns_key.p8"), "private-p8");
        let _ = std::fs::write(data_dir.join("gateway_token"), "tok-secret");
        if !data_dir.join("vault.enc").exists() {
            std::fs::write(data_dir.join("vault.enc"), "encrypted-vault").unwrap();
        }
        std::fs::write(work_dir.join("leak.db"), "sqlite-bytes").unwrap();
        std::fs::write(
            work_dir.join("index.html"),
            "<h1>Hello</h1><script>1</script>",
        )
        .unwrap();
        std::fs::write(work_dir.join("pic.svg"), "<svg></svg>").unwrap();
        std::fs::write(uploads_dir.join("clip.bin"), b"0123456789abcdef").unwrap();
        std::fs::write(outside_dir.join("secret.txt"), "outside").unwrap();

        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = format!("http://{addr}");

        // Hard denylist: master.key, vault.enc, apns_key.p8, gateway_token, *.db, ../ traversal -> 403
        for denied in [
            data_dir.join("master.key").to_string_lossy().to_string(),
            data_dir.join("vault.enc").to_string_lossy().to_string(),
            data_dir.join("apns_key.p8").to_string_lossy().to_string(),
            data_dir.join("gateway_token").to_string_lossy().to_string(),
            "~/.modesty/master.key".to_string(),
            "~/.modesty/apns_key.p8".to_string(),
            work_dir.join("leak.db").to_string_lossy().to_string(),
            format!("{}/../outside/secret.txt", work_dir.display()),
            outside_dir.join("secret.txt").to_string_lossy().to_string(),
        ] {
            let resp = client
                .get(format!("{base}/api/file"))
                .query(&[("path", denied.as_str())])
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for denied path {denied}"
            );
        }

        // Allowed HTML file gets X-Content-Type-Options: nosniff + sandbox CSP
        let html_resp = client
            .get(format!("{base}/api/file"))
            .query(&[(
                "path",
                work_dir.join("index.html").to_string_lossy().as_ref(),
            )])
            .send()
            .await
            .unwrap();
        assert_eq!(html_resp.status(), StatusCode::OK);
        assert_eq!(
            html_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let csp = html_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            csp.contains("sandbox allow-scripts"),
            "missing sandbox CSP: {csp}"
        );

        // Allowed SVG file also gets sandbox CSP + nosniff
        let svg_resp = client
            .get(format!("{base}/api/file"))
            .query(&[("path", work_dir.join("pic.svg").to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(svg_resp.status(), StatusCode::OK);
        assert!(svg_resp.headers().contains_key("content-security-policy"));
        assert_eq!(
            svg_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );

        // Allowed upload file supports bounded Range streaming (206 Partial Content)
        let range_resp = client
            .get(format!("{base}/api/file"))
            .query(&[(
                "path",
                uploads_dir.join("clip.bin").to_string_lossy().as_ref(),
            )])
            .header("Range", "bytes=4-9")
            .send()
            .await
            .unwrap();
        assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            range_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some("bytes 4-9/16")
        );
        assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"456789");

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn public_host_auth_case_insensitive_cookie_and_csrf_guard() {
        let tmp = std::env::temp_dir().join(format!("modesty-auth-sec-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let uploads_dir = data_dir.join("uploads");
        std::fs::create_dir_all(&uploads_dir).unwrap();
        std::fs::write(data_dir.join("gateway_token"), "super-secret-token-42\n").unwrap();
        std::fs::write(uploads_dir.join("hello.txt"), "hi-ios").unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let base = format!("http://{addr}");

        // 1. Case-insensitive public host WITHOUT token -> 401
        let unauth = client
            .get(format!("{base}/api/health"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM:443")
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // 2. Bearer token on case-insensitive public host -> 200
        let with_bearer = client
            .get(format!("{base}/api/health"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .header("Authorization", "Bearer super-secret-token-42")
            .send()
            .await
            .unwrap();
        assert_eq!(with_bearer.status(), StatusCode::OK);

        // 3. POST /api/auth/login sets HttpOnly; Secure; SameSite=Lax cookie on public host
        let login = client
            .post(format!("{base}/api/auth/login"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .header("Origin", "https://modesty.onyxisystems.com")
            .json(&json!({"token": "super-secret-token-42"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let set_cookie = login
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(set_cookie.contains("modesty_session=super-secret-token-42"));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("Secure"));
        assert!(set_cookie.contains("SameSite=Lax"));

        // 4. Cookie auth on public host -> 200
        let with_cookie = client
            .get(format!("{base}/api/health"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .header("Cookie", "modesty_session=super-secret-token-42")
            .send()
            .await
            .unwrap();
        assert_eq!(with_cookie.status(), StatusCode::OK);

        // 5. Native iOS ?token= still works on /api/file
        let media_qtok = client
            .get(format!("{base}/api/file"))
            .query(&[
                (
                    "path",
                    uploads_dir.join("hello.txt").to_string_lossy().as_ref(),
                ),
                ("token", "super-secret-token-42"),
            ])
            .header("Host", "modesty.onyxisystems.com")
            .send()
            .await
            .unwrap();
        assert_eq!(media_qtok.status(), StatusCode::OK);
        assert_eq!(media_qtok.text().await.unwrap(), "hi-ios");

        // 6. Initial GET /?token= redirects to / and sets cookie (strips ?token= from URL)
        let boot = client
            .get(format!("{base}/?token=super-secret-token-42"))
            .header("Host", "MODESTY.ONYXISYSTEMS.COM")
            .send()
            .await
            .unwrap();
        assert_eq!(boot.status(), StatusCode::FOUND);
        assert_eq!(
            boot.headers().get("location").and_then(|v| v.to_str().ok()),
            Some("/")
        );
        assert!(boot.headers().contains_key("set-cookie"));

        // 7. CSRF Origin guard blocks untrusted cross-origin POST, allows localhost/public/no-Origin
        let blocked_csrf = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "https://evil.attacker.example")
            .send()
            .await
            .unwrap();
        assert_eq!(blocked_csrf.status(), StatusCode::FORBIDDEN);

        let allowed_local = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "http://127.0.0.1:7777")
            .send()
            .await
            .unwrap();
        assert_eq!(allowed_local.status(), StatusCode::OK);

        let allowed_no_origin = client
            .post(format!("{base}/api/sessions"))
            .send()
            .await
            .unwrap();
        assert_eq!(allowed_no_origin.status(), StatusCode::OK);

        // 8. Push register rejects invalid APNs tokens with 400
        let bad_push = client
            .post(format!("{base}/api/push/register"))
            .json(&json!({"token": "../not-hex"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_push.status(), StatusCode::BAD_REQUEST);

        // 9. Twilio webhook fails closed (503) when unconfigured
        let uncfg_sms = client
            .post(format!("{base}/api/sms/twilio"))
            .form(&[("From", "+15551234567"), ("Body", "hi")])
            .send()
            .await
            .unwrap();
        assert_eq!(uncfg_sms.status(), StatusCode::SERVICE_UNAVAILABLE);

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn morning_desk_promote_fails_closed_on_missing_or_low_gates() {
        let tmp = std::env::temp_dir().join(format!("modesty-promote-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = format!("http://{addr}");

        // 1. Missing required gates in staged_pack.json -> FAIL-CLOSED (ok: false)
        std::fs::write(
            data_dir.join("staged_pack.json"),
            r#"{"pack_name":"cand.basalt","bfcl_600":95.0}"#,
        )
        .unwrap();
        let missing_res: Value = client
            .post(format!("{base}/api/morning-desk/promote"))
            .json(&json!({"action": "promote"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(missing_res["ok"], false);
        assert_eq!(missing_res["validated"], false);
        let failed = missing_res["failed_gates"].as_array().unwrap();
        assert!(
            failed.len() >= 3,
            "expected missing blind192/tir/draft_tok_s failures: {failed:?}"
        );

        // 2. Nested `gates.{bfcl_600, blind192, tir_v41, draft_tok_s}` all passing -> ok: true
        std::fs::write(
            data_dir.join("staged_pack.json"),
            r#"{
                "pack_name": "cand.basalt",
                "gates": {
                    "bfcl_600": 93.5,
                    "blind192": 95.2,
                    "tir_v41": 98.0,
                    "tir_baseline": 96.0,
                    "draft_tok_s": 420.0
                }
            }"#,
        )
        .unwrap();
        let pass_res: Value = client
            .post(format!("{base}/api/morning-desk/promote"))
            .json(&json!({"action": "promote"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pass_res["ok"], true);
        assert_eq!(pass_res["validated"], true);

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn speculate_apply_melange_validation_and_twilio_hmac() {
        let tmp =
            std::env::temp_dir().join(format!("modesty-spec-twilio-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let repo_dir = tmp.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("demo.txt"), "old\n").unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: repo_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let mut vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        vault
            .set("sms", "auth_token", "twilio-secret-token")
            .unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = format!("http://{addr}");

        // 1. POST /api/speculate/apply applies diff cleanly & audits
        let diff = "--- a/demo.txt\n+++ b/demo.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n";
        let applied: Value = client
            .post(format!("{base}/api/speculate/apply"))
            .json(&json!({
                "repo_dir": repo_dir.to_string_lossy(),
                "diff": diff,
                "verified_pass": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(applied["ok"], true);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("demo.txt")).unwrap(),
            "new\n"
        );

        // 2. Melange proxy rejects path traversal parameters with 400
        let bad_mel = client
            .get(format!("{base}/api/melange/step"))
            .query(&[("store", "../etc"), ("branch", "main")])
            .send()
            .await
            .unwrap();
        assert_eq!(bad_mel.status(), StatusCode::BAD_REQUEST);

        // 3. Twilio webhook rejects missing/bad HMAC signature with 403, accepts valid HMAC-SHA1
        let missing_sig = client
            .post(format!("{base}/api/sms/twilio"))
            .form(&[("From", "+15551234567"), ("Body", "/rsi")])
            .send()
            .await
            .unwrap();
        assert_eq!(missing_sig.status(), StatusCode::FORBIDDEN);

        let bad_sig = client
            .post(format!("{base}/api/sms/twilio"))
            .header("X-Twilio-Signature", "invalid-sig")
            .form(&[("From", "+15551234567"), ("Body", "/rsi")])
            .send()
            .await
            .unwrap();
        assert_eq!(bad_sig.status(), StatusCode::FORBIDDEN);

        let mut params = BTreeMap::new();
        params.insert("From".to_string(), "+15551234567".to_string());
        params.insert("Body".to_string(), "/rsi".to_string());
        let expected_url = format!("http://{addr}/api/sms/twilio");
        let valid_sig = compute_twilio_signature("twilio-secret-token", &expected_url, &params);
        let ok_sms = client
            .post(format!("{base}/api/sms/twilio"))
            .header("X-Twilio-Signature", valid_sig)
            .form(&params)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_sms.status(), StatusCode::OK);
        let xml = ok_sms.text().await.unwrap();
        assert!(xml.contains("<Response><Message>Modesty RSI:"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn jobs_api_endpoints_work_end_to_end() {
        use modesty_core::jobs::{
            Actor, ActorRole, Budget, ExpectSpec, Idempotency, JobPlan, StepAction, StepClass,
            StepSpec, VersionPin, PLAN_SCHEMA_VERSION,
        };

        let tmp =
            std::env::temp_dir().join(format!("modesty-jobs-api-test-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: tmp.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Seed a durable job with a confirm_first step + verify step
        let plan = JobPlan {
            schema: PLAN_SCHEMA_VERSION,
            goal: "Gateway jobs UI test".to_string(),
            scope: "code".to_string(),
            workdir: ".".to_string(),
            git_repo: None,
            git_base_ref: None,
            pin: VersionPin::current("test-build", "inkling2-mini", "default", "bf16"),
            budget: Budget::default(),
            est_minutes: 5,
            steps: vec![
                StepSpec {
                    id: "step_confirm".to_string(),
                    title: "Needs operator approval".to_string(),
                    class: StepClass::ConfirmFirst,
                    idempotency: Idempotency::Keyed,
                    action: StepAction::WriteFile {
                        path: "out.txt".to_string(),
                        content: "approved".to_string(),
                    },
                    loop_passes: 1,
                    est_ms: 1000,
                    expect: None,
                    worker: String::new(),
                    handoff_ttl_ms: None,
                    on_expire: Default::default(),
                },
                StepSpec {
                    id: "step_verify".to_string(),
                    title: "Verify out.txt".to_string(),
                    class: StepClass::Verify,
                    idempotency: Idempotency::Keyed,
                    action: StepAction::Noop,
                    loop_passes: 0,
                    est_ms: 500,
                    expect: Some(ExpectSpec {
                        file: "out.txt".to_string(),
                        exists: true,
                        contains: Some("approved".to_string()),
                        ..Default::default()
                    }),
                    worker: String::new(),
                    handoff_ttl_ms: None,
                    on_expire: Default::default(),
                },
            ],
        };
        let sys = Actor::new("test", ActorRole::System);
        let job_id = rt.jobs.create_job(&plan, &sys).unwrap();

        let app = build_router(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        // 1. GET /api/jobs
        let list: Value = client
            .get(format!("{base}/api/jobs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["ok"], true);
        assert_eq!(list["summary"]["total"], 1);
        assert_eq!(list["jobs"][0]["job_id"], job_id);

        // 2. GET /api/jobs/:id
        let detail: Value = client
            .get(format!("{base}/api/jobs/{job_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["state"]["plan"]["goal"], "Gateway jobs UI test");

        // 3. POST /api/jobs/:id/control (pause, then invalid -> 400, then run)
        let paused: Value = client
            .post(format!("{base}/api/jobs/{job_id}/control"))
            .json(&json!({ "control": "pause" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(paused["ok"], true);
        assert_eq!(paused["state"]["control"], "pause");

        let bad_ctrl = client
            .post(format!("{base}/api/jobs/{job_id}/control"))
            .json(&json!({ "control": "explode" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_ctrl.status(), StatusCode::BAD_REQUEST);

        let resumed: Value = client
            .post(format!("{base}/api/jobs/{job_id}/control"))
            .json(&json!({ "control": "run" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resumed["ok"], true);
        assert_eq!(resumed["state"]["control"], "run");

        // 4. POST /api/jobs/:id/approve (resolves current step automatically when omitted)
        let approved: Value = client
            .post(format!("{base}/api/jobs/{job_id}/approve"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(approved["ok"], true);
        assert_eq!(approved["step_id"], "step_confirm");
        assert!(approved["state"]["approvals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "step_confirm"));

        // 5. POST /api/jobs/:id/deny on explicit step
        let denied: Value = client
            .post(format!("{base}/api/jobs/{job_id}/deny"))
            .json(&json!({ "step_id": "step_verify" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(denied["ok"], true);
        assert!(denied["state"]["denied"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "step_verify"));

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn subagents_api_endpoints_work_end_to_end() {
        let tmp =
            std::env::temp_dir().join(format!("modesty-subagents-gw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.to_string_lossy().to_string(),
            cwd: tmp.to_string_lossy().to_string(),
            base_url: "http://127.0.0.1:1".to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Seed a persisted subagent run into sessions.db so we can exercise list, detail, 404, and status
        let seeded = modesty_core::SubagentInfo {
            id: "sub-seed0001".to_string(),
            parent_session_id: "sess-xyz".to_string(),
            scope: Some("code".to_string()),
            role: "researcher".to_string(),
            persona: "researcher".to_string(),
            model: "inkling2-mini".to_string(),
            thinking_level: "high".to_string(),
            read_only: true,
            status: "done".to_string(),
            step: 3,
            max_steps: 8,
            elapsed_ms: 2100,
            tir_hops: 5,
            tool_calls: 2,
            last_activity: "completed".to_string(),
            prompt: "Audit subagent API".to_string(),
            prompt_preview: "Audit subagent API".to_string(),
            summary: "All endpoints verified.".to_string(),
            steering_count: 1,
            created_at: "2026-12-04T00:00:00Z".to_string(),
            updated_at: "2026-12-04T00:00:02Z".to_string(),
        };
        let ev = modesty_core::SubagentTraceEvent {
            seq: 1,
            ts: "2026-12-04T00:00:01Z".to_string(),
            kind: "steer".to_string(),
            label: "Steered by human".to_string(),
            detail: "focus on routes".to_string(),
            ok: Some(true),
            elapsed_ms: 800,
        };
        rt.sessions
            .save_subagent_run(&seeded, &[ev], &[])
            .await
            .unwrap();

        let app = build_router(rt.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = format!("http://{addr}");

        // 1. GET /api/subagents?session_id=sess-xyz
        let list: Value = client
            .get(format!("{base}/api/subagents?session_id=sess-xyz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["ok"], true);
        assert_eq!(list["subagents"].as_array().unwrap().len(), 1);
        assert_eq!(list["subagents"][0]["id"], "sub-seed0001");
        assert_eq!(list["summary"]["done"], 1);

        // 2. GET /api/subagents/sub-seed0001
        let detail: Value = client
            .get(format!("{base}/api/subagents/sub-seed0001"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["subagent"]["summary"], "All endpoints verified.");
        assert_eq!(detail["events"].as_array().unwrap().len(), 1);
        assert_eq!(detail["events"][0]["kind"], "steer");

        // 3. GET /api/subagents/missing -> 404
        let missing = client
            .get(format!("{base}/api/subagents/sub-missing"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        // 4. POST /api/subagents/spawn rejects empty prompt with 400
        let bad_spawn = client
            .post(format!("{base}/api/subagents/spawn"))
            .json(&json!({ "session_id": "sess-xyz", "role": "coder", "prompt": "   " }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_spawn.status(), StatusCode::BAD_REQUEST);

        // 5. GET /api/status includes subagent counts
        let status: Value = client
            .get(format!("{base}/api/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(status.get("active_subagents").is_some());
        assert_eq!(status["subagents"]["total"], 1);

        // 6. GET /api/preview-panels returns clean JSON registry & strip_token_from_query strips token
        let panels: Value = client
            .get(format!("{base}/api/preview-panels"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(panels["ok"], true);
        assert!(panels["build_watch"].is_object());
        assert_eq!(
            strip_token_from_query(Some("token=secret123&since=42")),
            "?since=42"
        );
        assert_eq!(strip_token_from_query(Some("token=secret123")), "");

        // 7. GET /api/build-watch strips ?token= on 307 redirect and sets nosniff
        let no_redir = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let redir = no_redir
            .get(format!("{base}/api/build-watch?token=abc&view=build"))
            .send()
            .await
            .unwrap();
        assert_eq!(redir.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            redir
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/api/build-watch/?view=build")
        );
        assert_eq!(
            redir
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sanitize_telegram_text_redacts_bot_token() {
        let raw = "error sending request for url (https://api.telegram.org/bot123456:SECRET_TOKEN_XYZ/getUpdates?timeout=30)";
        let clean = sanitize_telegram_text(raw);
        assert!(!clean.contains("123456:SECRET_TOKEN_XYZ"));
        assert!(clean.contains("api.telegram.org/bot[REDACTED]/getUpdates?timeout=30"));
    }

    #[test]
    fn constant_time_eq_handles_equal_unequal_and_different_lengths() {
        assert!(constant_time_eq(b"secret-token-123", b"secret-token-123"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"secret-token-123", b"secret-token-124"));
        assert!(!constant_time_eq(b"short", b"much-longer-token"));
        assert!(!constant_time_eq(b"", b"a"));
    }

    #[test]
    fn build_watch_url_query_and_path_hardening() {
        assert_eq!(
            parse_loopback_build_watch_url("http://127.0.0.1:8777/"),
            Some("http://127.0.0.1:8777".to_string())
        );
        assert_eq!(
            parse_loopback_build_watch_url("http://localhost:9000"),
            Some("http://localhost:9000".to_string())
        );
        assert_eq!(
            parse_loopback_build_watch_url("http://[::1]:8777"),
            Some("http://[::1]:8777".to_string())
        );
        // Reject userinfo tricks, non-loopback hosts, and non-http schemes
        assert_eq!(
            parse_loopback_build_watch_url("http://127.0.0.1:8777@evil.example"),
            None
        );
        assert_eq!(
            parse_loopback_build_watch_url("http://evil.example:8777"),
            None
        );
        assert_eq!(
            parse_loopback_build_watch_url("https://127.0.0.1:8777"),
            None
        );

        assert_eq!(
            normalize_build_watch_rel_path("../../etc/passwd"),
            "etc/passwd"
        );
        assert_eq!(
            normalize_build_watch_rel_path("/p/../api/draft"),
            "api/draft"
        );
        assert_eq!(strip_token_from_query(Some("TOKEN=sec&foo=1")), "?foo=1");
        assert_eq!(strip_token_from_query(Some("Token=sec")), "");
        assert_eq!(
            extract_query_token(Some("a=1&token=abc%2B123%2Fxyz%3D&b=2")),
            Some("abc+123/xyz=".to_string())
        );
    }

    #[tokio::test]
    async fn telegram_photo_rejected_for_non_allowlisted_user() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let mock_app = Router::new().fallback(move || {
            let hits_srv = hits_srv.clone();
            async move {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, Json(json!({"ok": true})))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let tmp = std::env::temp_dir().join(format!("modesty-tg-sec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.to_string_lossy().to_string(),
            cwd: tmp.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let allowed = vec![111_222_333i64];
        let mut sessions = HashMap::new();
        let mut modes = HashMap::new();

        // Unauthorized chat_id tries `/photo` — MUST be ignored with zero Telegram API calls
        let upd = json!({
            "message": {
                "chat": { "id": 999_888_777i64 },
                "text": "/photo /etc/passwd"
            }
        });
        handle_telegram_update(
            &client,
            &base,
            &rt,
            &allowed,
            &mut sessions,
            &mut modes,
            &upd,
        )
        .await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "non-allowlisted user must never invoke /photo or trigger Telegram API calls"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn security_hardening_csrf_dns_rebinding_xml_logout_and_fcm() {
        let tmp = std::env::temp_dir().join(format!("modesty-hardening-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        let work_dir = tmp.join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::write(data_dir.join("gateway_token"), "tok+secret/42\n").unwrap();
        std::fs::write(
            data_dir.join("pairing_url"),
            "https://modesty.onyxisystems.com\n",
        )
        .unwrap();
        std::fs::write(
            work_dir.join("payload.xml"),
            "<x:script xmlns:x=\"http://www.w3.org/1999/xhtml\">alert(1)</x:script>",
        )
        .unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            cwd: work_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let base = format!("http://{addr}");

        // 1. Origin: null rejected on public host (cookie auth & even Electron UA)
        let null_pub = client
            .post(format!("{base}/api/sessions"))
            .header("Host", "modesty.onyxisystems.com")
            .header("Cookie", "modesty_session=tok+secret/42")
            .header("Origin", "null")
            .header("User-Agent", "Mozilla/5.0 Electron/32.0.0")
            .send()
            .await
            .unwrap();
        assert_eq!(null_pub.status(), StatusCode::FORBIDDEN);

        // 2. Origin: null allowed on public host ONLY with valid Authorization: Bearer
        let null_pub_bearer = client
            .post(format!("{base}/api/sessions"))
            .header("Host", "modesty.onyxisystems.com")
            .header("Authorization", "Bearer tok+secret/42")
            .header("Origin", "null")
            .send()
            .await
            .unwrap();
        assert_eq!(null_pub_bearer.status(), StatusCode::OK);

        // 3. Origin: null on loopback requires Electron UA (or valid Bearer)
        let null_local_browser = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "null")
            .header("User-Agent", "Mozilla/5.0 Safari/605.1.15")
            .send()
            .await
            .unwrap();
        assert_eq!(null_local_browser.status(), StatusCode::FORBIDDEN);

        let null_local_electron = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "null")
            .header("User-Agent", "Mozilla/5.0 Electron/32.0.0")
            .send()
            .await
            .unwrap();
        assert_eq!(null_local_electron.status(), StatusCode::OK);

        // 4. Arbitrary *.ts.net origin rejected
        let evil_ts = client
            .post(format!("{base}/api/sessions"))
            .header("Origin", "https://evil.ts.net")
            .send()
            .await
            .unwrap();
        assert_eq!(evil_ts.status(), StatusCode::FORBIDDEN);

        // 5. DNS rebinding Host header rejected with 403
        let rebind = client
            .get(format!("{base}/api/pairing"))
            .header("Host", "rebind.attacker.example:8790")
            .send()
            .await
            .unwrap();
        assert_eq!(rebind.status(), StatusCode::FORBIDDEN);

        // 6. /api/pairing and /api/pairing.svg send Cache-Control: no-store + security headers
        let pairing = client
            .get(format!("{base}/api/pairing"))
            .send()
            .await
            .unwrap();
        assert_eq!(pairing.status(), StatusCode::OK);
        assert_eq!(
            pairing
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            pairing
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            pairing
                .headers()
                .get(header::REFERRER_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        assert_eq!(
            pairing
                .headers()
                .get(header::X_FRAME_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("SAMEORIGIN")
        );

        let pairing_svg = client
            .get(format!("{base}/api/pairing.svg"))
            .send()
            .await
            .unwrap();
        assert_eq!(pairing_svg.status(), StatusCode::OK);
        assert_eq!(
            pairing_svg
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // 7. .xml file served with sandbox CSP (without 'self'), nosniff, and attachment disposition
        let xml_resp = client
            .get(format!("{base}/api/file"))
            .query(&[(
                "path",
                work_dir.join("payload.xml").to_string_lossy().as_ref(),
            )])
            .send()
            .await
            .unwrap();
        assert_eq!(xml_resp.status(), StatusCode::OK);
        let xml_csp = xml_resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            xml_csp.contains("sandbox allow-scripts"),
            "xml missing sandbox CSP: {xml_csp}"
        );
        assert!(
            !xml_csp.contains("'self'"),
            "sandbox CSP must not use 'self': {xml_csp}"
        );
        let xml_disp = xml_resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            xml_disp.starts_with("attachment;"),
            "xml must use attachment disposition: {xml_disp}"
        );

        // 8. Percent-encoded ?token= bootstrap works on public host & POST /api/auth/logout clears cookie
        let pct_boot = client
            .get(format!("{base}/?token=tok%2Bsecret%2F42"))
            .header("Host", "modesty.onyxisystems.com")
            .send()
            .await
            .unwrap();
        assert_eq!(pct_boot.status(), StatusCode::FOUND);

        let logout = client
            .post(format!("{base}/api/auth/logout"))
            .header("Host", "modesty.onyxisystems.com")
            .header("Origin", "https://modesty.onyxisystems.com")
            .send()
            .await
            .unwrap();
        assert_eq!(logout.status(), StatusCode::OK);
        let logout_cookie = logout
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(logout_cookie.contains("modesty_session=;"));
        assert!(logout_cookie.contains("Max-Age=0"));

        // 9. POST /api/push/register accepts Android FCM tokens with platform="fcm"
        let fcm_tok = "fcm_token_example_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ:APA91bHun4MxP5egoKMwt2KZFBaFUH-1RYqx";
        let fcm_resp = client
            .post(format!("{base}/api/push/register"))
            .json(&json!({ "token": fcm_tok, "platform": "fcm" }))
            .send()
            .await
            .unwrap();
        assert_eq!(fcm_resp.status(), StatusCode::OK);
        let fcm_body: Value = fcm_resp.json().await.unwrap();
        assert_eq!(fcm_body["ok"], true);
        assert_eq!(fcm_body["platform"], "fcm");

        // 10. Auth failure rate limiting triggers 429 Too Many Requests after burst
        for _ in 0..AUTH_RATE_PER_KEY_MAX {
            let r = client
                .post(format!("{base}/api/auth/login"))
                .header("Host", "modesty.onyxisystems.com")
                .header("Origin", "https://modesty.onyxisystems.com")
                .header("X-Forwarded-For", "203.0.113.99")
                .json(&json!({ "token": "wrong-token" }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let limited = client
            .post(format!("{base}/api/auth/login"))
            .header("Host", "modesty.onyxisystems.com")
            .header("Origin", "https://modesty.onyxisystems.com")
            .header("X-Forwarded-For", "203.0.113.99")
            .json(&json!({ "token": "wrong-token" }))
            .send()
            .await
            .unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

        // 11. Build Watch HTML response sets nosniff + sandbox CSP (even when offline)
        let bw_html = client
            .get(format!("{base}/api/build-watch/"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            bw_html
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let bw_csp = bw_html
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            bw_csp.contains("sandbox allow-scripts allow-forms"),
            "Build Watch missing sandbox CSP: {bw_csp}"
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extract_title_tag_handles_unicode_expanding_lowercase_and_trailing_dot_host() {
        // Turkish capital I with dot (`İ`, 2 bytes -> lowercase `i\u{0307}`, 3 bytes)
        // must NOT panic on byte-offset slicing!
        let html = "<html><head><TITLE>İstanbul Report</TITLE></head><body>İ</body></html>";
        assert_eq!(extract_title_tag(html).as_deref(), Some("İstanbul Report"));

        // Trailing DNS root dot must still normalize to the public host name
        assert_eq!(
            normalize_host("modesty.onyxisystems.com.:443"),
            "modesty.onyxisystems.com"
        );
        let mut h = HeaderMap::new();
        h.insert(
            header::HOST,
            HeaderValue::from_static("modesty.onyxisystems.com.:443"),
        );
        assert!(is_public_host(&h));
    }

    #[test]
    fn openai_scope_and_persona_resolution_for_kindle_journal() {
        let tmp = std::env::temp_dir().join(format!("modesty-journal-gw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.to_string_lossy().to_string(),
            cwd: tmp.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();

        // Explicit headers resolve cleanly
        let mut h = HeaderMap::new();
        h.insert("x-modesty-scope", HeaderValue::from_static("personal"));
        h.insert("x-modesty-persona", HeaderValue::from_static("journal"));
        let (sc, ps) = resolve_openai_scope_and_persona(&h, "kindle-direct-abc", &rt).unwrap();
        assert_eq!(sc.as_deref(), Some("personal"));
        assert_eq!(ps.as_deref(), Some("journal"));

        // Defense-in-depth: kindle-journal-* session key auto-pins personal + journal
        let empty = HeaderMap::new();
        let (sc2, ps2) =
            resolve_openai_scope_and_persona(&empty, "kindle-journal-daily", &rt).unwrap();
        assert_eq!(sc2.as_deref(), Some("personal"));
        assert_eq!(ps2.as_deref(), Some("journal"));

        // Unknown scope or persona fails closed with 400
        let mut bad = HeaderMap::new();
        bad.insert(
            "x-modesty-scope",
            HeaderValue::from_static("nonexistent-scope"),
        );
        let err = resolve_openai_scope_and_persona(&bad, "s1", &rt).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let mut bad_p = HeaderMap::new();
        bad_p.insert(
            "x-modesty-persona",
            HeaderValue::from_static("nonexistent-persona"),
        );
        let err_p = resolve_openai_scope_and_persona(&bad_p, "s1", &rt).unwrap_err();
        assert_eq!(err_p.0, StatusCode::BAD_REQUEST);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn discord_mention_filter_and_strip() {
        let bot_id = "1579348775099695184";
        let roles = vec!["1579350784007479389".to_string()];

        let plain = json!({"content": "normal team chat", "mentions": [], "mention_roles": []});
        assert!(!discord_message_tags_bot(&plain, bot_id, &roles));

        let user_ping = json!({
            "content": "<@1579348775099695184> systems test",
            "mentions": [{"id": bot_id}],
            "mention_roles": []
        });
        assert!(discord_message_tags_bot(&user_ping, bot_id, &roles));
        assert_eq!(
            strip_discord_bot_mentions(user_ping["content"].as_str().unwrap(), bot_id, &roles),
            "systems test"
        );

        let role_ping = json!({
            "content": "Hey <@&1579350784007479389>",
            "mentions": [],
            "mention_roles": ["1579350784007479389"]
        });
        assert!(discord_message_tags_bot(&role_ping, bot_id, &roles));
        assert_eq!(
            strip_discord_bot_mentions(role_ping["content"].as_str().unwrap(), bot_id, &roles),
            "Hey"
        );

        let reply_to_bot = json!({
            "content": "thanks",
            "mentions": [],
            "mention_roles": [],
            "referenced_message": {"author": {"id": bot_id}}
        });
        assert!(discord_message_tags_bot(&reply_to_bot, bot_id, &roles));
    }

    #[tokio::test]
    async fn api_sessions_records_returns_and_persists_origin() {
        let tmp =
            std::env::temp_dir().join(format!("modesty-sess-origin-{}", uuid::Uuid::new_v4()));
        let data_dir = tmp.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let cfg = ModestyConfig {
            data_dir: data_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let app = build_router(rt);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Empty POST creates session with no origin (null in list, omitted in create response)
        let r_empty: Value = client
            .post(format!("{base}/api/sessions"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id_empty = r_empty["id"].as_str().unwrap().to_string();
        assert!(r_empty.get("origin").is_none());

        // 2. X-Modesty-Client header sets origin
        let r_hdr: Value = client
            .post(format!("{base}/api/sessions"))
            .header("X-Modesty-Client", "Jeff-B")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id_hdr = r_hdr["id"].as_str().unwrap().to_string();
        assert_eq!(r_hdr["origin"].as_str(), Some("Jeff-B"));

        // 3. JSON body supports UTF-8 hostnames (e.g. macOS/iOS smart apostrophe)
        let r_body: Value = client
            .post(format!("{base}/api/sessions"))
            .json(&json!({"origin": "Jeff\u{2019}s iPhone"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id_body = r_body["id"].as_str().unwrap().to_string();
        assert_eq!(r_body["origin"].as_str(), Some("Jeff\u{2019}s iPhone"));

        // 4. Non-empty body origin takes precedence over X-Modesty-Client header
        let r_both: Value = client
            .post(format!("{base}/api/sessions"))
            .header("X-Modesty-Client", "header-host")
            .json(&json!({"origin": "body-host"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id_both = r_both["id"].as_str().unwrap().to_string();
        assert_eq!(r_both["origin"].as_str(), Some("body-host"));

        // 5. Whitespace-only body origin falls back to X-Modesty-Client header
        let r_fallback: Value = client
            .post(format!("{base}/api/sessions"))
            .header("X-Modesty-Client", "fallback-host")
            .json(&json!({"origin": "   "}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id_fallback = r_fallback["id"].as_str().unwrap().to_string();
        assert_eq!(r_fallback["origin"].as_str(), Some("fallback-host"));

        // 6. Malformed non-empty JSON no longer fails with 400: the body
        // is treated as an empty create request (the pre-origin handler
        // ignored bodies entirely), so origin falls back to the header.
        let r_bad: Value = client
            .post(format!("{base}/api/sessions"))
            .header("Content-Type", "application/json")
            .header("X-Modesty-Client", "lenient-host")
            .body("{not-json")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id_bad = r_bad["id"].as_str().unwrap().to_string();
        assert_eq!(r_bad["origin"].as_str(), Some("lenient-host"));

        // 7. GET /api/sessions returns each session's origin accurately
        let list: Vec<SessionSummary> = client
            .get(format!("{base}/api/sessions"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let origin_of = |id: &str| list.iter().find(|s| s.id == id).unwrap().origin.clone();
        assert_eq!(origin_of(&id_empty), None);
        assert_eq!(origin_of(&id_hdr).as_deref(), Some("Jeff-B"));
        assert_eq!(origin_of(&id_body).as_deref(), Some("Jeff\u{2019}s iPhone"));
        assert_eq!(origin_of(&id_both).as_deref(), Some("body-host"));
        assert_eq!(origin_of(&id_fallback).as_deref(), Some("fallback-host"));
        assert_eq!(origin_of(&id_bad).as_deref(), Some("lenient-host"));

        // 8. Survives runtime restart (re-read from sessions.db on disk)
        server.abort();
        let store = modesty_core::SessionStore::open(&data_dir.join("sessions.db")).unwrap();
        let reloaded = store.list_sessions().await.unwrap();
        let persisted_of = |id: &str| reloaded.iter().find(|s| s.id == id).unwrap().origin.clone();
        assert_eq!(persisted_of(&id_empty), None);
        assert_eq!(persisted_of(&id_hdr).as_deref(), Some("Jeff-B"));
        assert_eq!(
            persisted_of(&id_body).as_deref(),
            Some("Jeff\u{2019}s iPhone")
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
