use crate::*;
use anyhow::Result;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse}, IntoResponse,
    },
    Json,
};
use modesty_core::{
    ModestyRuntime, StreamEvent,
};
use modesty_effects::{
    AuditRecord, EffectOutcome, PendingApproval,
};
use modesty_rsi::RsiScorecard;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub(crate) const DEFAULT_PUBLIC_HOST: &str = "";
pub(crate) const SESSION_COOKIE_NAME: &str = "modesty_session";

pub(crate) fn public_host_name() -> String {
    std::env::var("MODESTY_PUBLIC_HOST")
        .ok()
        .map(|s| normalize_host(&s).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_HOST.to_string())
}

pub(crate) fn normalize_host(raw: &str) -> &str {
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

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let h = normalize_host(host);
    h.eq_ignore_ascii_case("127.0.0.1")
        || h.eq_ignore_ascii_case("localhost")
        || h == "[::1]"
        || h == "::1"
}

pub(crate) fn is_private_or_tailscale_ip(host: &str) -> bool {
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

pub(crate) fn is_allowed_host_header(raw_host: &str) -> bool {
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
pub(crate) async fn host_header_guard(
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

pub(crate) fn is_public_host(headers: &HeaderMap) -> bool {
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

pub(crate) struct CachedToken {
    modified: Option<std::time::SystemTime>,
    len: u64,
    token: String,
}

pub(crate) fn gateway_token_cache() -> &'static std::sync::Mutex<HashMap<PathBuf, CachedToken>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<PathBuf, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub(crate) fn load_gateway_token(data_dir: &FsPath) -> Option<String> {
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

pub(crate) const AUTH_RATE_WINDOW: Duration = Duration::from_secs(60);
pub(crate) const AUTH_RATE_PER_KEY_MAX: usize = 15;
pub(crate) const AUTH_RATE_GLOBAL_MAX: usize = 200;

#[derive(Default)]
pub(crate) struct AuthRateState {
    per_key: HashMap<String, Vec<std::time::Instant>>,
    global: Vec<std::time::Instant>,
}

pub(crate) fn auth_rate_limiter() -> &'static std::sync::Mutex<AuthRateState> {
    static LIMITER: OnceLock<std::sync::Mutex<AuthRateState>> = OnceLock::new();
    LIMITER.get_or_init(|| std::sync::Mutex::new(AuthRateState::default()))
}

pub(crate) fn auth_client_key(headers: &HeaderMap) -> String {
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

pub(crate) fn is_auth_per_key_rate_limited(key: &str) -> bool {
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

pub(crate) fn is_auth_global_rate_limited() -> bool {
    let now = std::time::Instant::now();
    let Ok(mut state) = auth_rate_limiter().lock() else {
        return false;
    };
    state
        .global
        .retain(|ts| now.saturating_duration_since(*ts) < AUTH_RATE_WINDOW);
    state.global.len() >= AUTH_RATE_GLOBAL_MAX
}

pub(crate) fn build_scoped_session_cookie(token: &str, secure: bool, path: &str) -> String {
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

pub(crate) fn record_auth_failure(key: &str) {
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

pub(crate) fn clear_auth_failures(key: &str) {
    if let Ok(mut state) = auth_rate_limiter().lock() {
        state.per_key.remove(key);
    }
}

pub(crate) fn rate_limited_response() -> axum::response::Response {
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

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(modesty_peer::extract_bearer_token_str)
        .map(str::to_string)
}

pub(crate) fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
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

pub(crate) fn extract_query_token(query: Option<&str>) -> Option<String> {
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

pub(crate) fn build_session_cookie(token: &str, secure: bool) -> String {
    if secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000"
        )
    } else {
        format!("{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000")
    }
}

pub(crate) fn build_clear_session_cookie(secure: bool) -> String {
    if secure {
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0")
    } else {
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    }
}

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    if is_public_host(headers) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

pub(crate) fn is_media_path(path: &str) -> bool {
    path == "/api/file"
        || path.starts_with("/api/raw/")
        || path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
}

pub(crate) fn is_static_pwa_shell_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/manifest.webmanifest"
            | "/icon-512.png"
            | "/icon-dark.png"
            | "/icon-light.png"
            | "/apple-touch-icon.png"
            | "/icon.svg"
            | "/sw.js"
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct AuthLoginReq {
    token: String,
}

pub(crate) async fn api_auth_login(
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

pub(crate) async fn api_auth_logout(headers: HeaderMap) -> impl IntoResponse {
    let cookie = build_clear_session_cookie(is_https_request(&headers));
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp_headers.insert(header::SET_COOKIE, val);
    }
    (StatusCode::OK, resp_headers, Json(json!({ "ok": true })))
}

pub(crate) async fn api_auth_check(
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
pub(crate) async fn public_host_token_gate(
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

pub(crate) fn is_allowed_origin(origin_raw: &str) -> bool {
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
pub(crate) async fn csrf_origin_guard(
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
            let is_desktop_ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ua| ua.contains("Electron/") || ua.contains("ModestyDesktop/"));
            is_loopback_host(host) && is_desktop_ua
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
            let is_null_or_file = orig.eq_ignore_ascii_case("null")
                || orig.eq_ignore_ascii_case("file://")
                || orig.eq_ignore_ascii_case("modesty://localhost");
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
pub(crate) async fn security_headers_middleware(
    req: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let is_embed_preview = path == "/api/build-watch"
        || path.starts_with("/api/build-watch/")
        || path == "/api/file"
        || path.starts_with("/api/raw/");
    let allow_desktop_cors = !is_public_host(req.headers())
        && req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(normalize_host)
            .is_some_and(is_loopback_host)
        && req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|o| o.eq_ignore_ascii_case("modesty://localhost"));
    let mut resp = if allow_desktop_cors && *req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h = resp.headers_mut();
    if allow_desktop_cors {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("modesty://localhost"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(
                "Authorization, Content-Type, X-CSRF-Token, X-Basalt-Scope, X-Modesty-Client",
            ),
        );
        h.entry(header::VARY)
            .or_insert_with(|| HeaderValue::from_static("Origin"));
    }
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

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    let hashes_eq = ha.as_slice().ct_eq(hb.as_slice());
    let lens_eq = (a.len() as u64).ct_eq(&(b.len() as u64));
    bool::from(hashes_eq & lens_eq)
}

/// Pure-Rust SHA-1 (RFC 3174) used solely for Twilio `X-Twilio-Signature` HMAC-SHA1 verification.
pub(crate) fn sha1_digest(data: &[u8]) -> [u8; 20] {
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
pub(crate) fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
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

pub(crate) fn compute_twilio_signature(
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

pub(crate) async fn api_approvals(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Json<Vec<PendingApproval>> {
    Json(rt.effects.list_pending())
}

pub(crate) async fn api_decide(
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

pub(crate) async fn api_decide_stream(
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

pub(crate) async fn api_audit(State(rt): State<Arc<ModestyRuntime>>) -> Json<Vec<AuditRecord>> {
    Json(rt.effects.audit_recent(50).unwrap_or_default())
}

pub(crate) async fn api_rsi(State(rt): State<Arc<ModestyRuntime>>) -> Json<RsiScorecard> {
    Json(rt.rsi.scorecard(500).unwrap_or_default())
}

pub(crate) async fn api_feedback(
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

pub(crate) async fn api_webhook(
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
