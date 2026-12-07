//! MCP OAuth 2.1 + PKCE (S256) + Dynamic Client Registration (RFC 7591 / RFC 8414 / RFC 9728)
//! browser sign-in flow for 1-click connectors (Cloudflare, Stripe, Linear, Notion, and any
//! OAuth-enabled Streamable HTTP MCP server).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::Html,
    Json,
};
use base64::Engine as _;
use modesty_core::ModestyRuntime;
use modesty_plugins::{PluginManifest, PluginOAuthConfig, PluginTransport};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::connectors::{
    find_template, manifest_file_path_for, validate_plugin_name, write_manifest_atomic,
};

const OAUTH_STATE_TTL: Duration = Duration::from_secs(600);
const OAUTH_RESULT_TTL: Duration = Duration::from_secs(300);
const MAX_PENDING_OAUTH: usize = 32;

#[derive(Debug, Clone)]
struct PendingOAuthSession {
    created_at: Instant,
    connector_id: String,
    plugin_name: String,
    description: String,
    mcp_url: String,
    redirect_uri: String,
    token_endpoint: String,
    client_id: String,
    client_secret: Option<String>,
    token_endpoint_auth_method: String,
    code_verifier: String,
    resource: Option<String>,
    scope: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct CompletedOAuthResult {
    #[serde(skip)]
    created_at: Instant,
    status: String, // "connected" | "error"
    name: String,
    tool_count: usize,
    error: Option<String>,
}

struct OAuthStore {
    pending: HashMap<String, PendingOAuthSession>,
    completed: HashMap<String, CompletedOAuthResult>,
}

impl OAuthStore {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            completed: HashMap::new(),
        }
    }

    fn prune(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|_, v| now.duration_since(v.created_at) < OAUTH_STATE_TTL);
        self.completed
            .retain(|_, v| now.duration_since(v.created_at) < OAUTH_RESULT_TTL);
    }
}

fn oauth_store() -> &'static Mutex<OAuthStore> {
    static STORE: OnceLock<Mutex<OAuthStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(OAuthStore::new()))
}

fn oauth_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("Modesty/0.1")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build OAuth HTTP client")
}

fn random_base64url(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rand_core::UnwrapErr(rand::rngs::SysRng).fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf)
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn validate_https_endpoint(raw: &str, label: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|e| format!("invalid {label} URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!("{label} URL must use https://"));
    }
    let Some(host) = parsed.host_str() else {
        return Err(format!("{label} URL is missing a host"));
    };
    if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1" {
        return Err(format!("{label} URL cannot target loopback"));
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if modesty_effects::is_blocked_ip(ip) {
            return Err(format!("{label} URL cannot target private/blocked IP"));
        }
    }
    Ok(parsed)
}

fn compute_redirect_uri(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:8790");
    let lower = host.to_ascii_lowercase();
    let is_local = lower.starts_with("127.0.0.1")
        || lower.starts_with("localhost")
        || lower.starts_with("[::1]");
    let scheme = if is_local { "http" } else { "https" };
    format!("{scheme}://{host}/api/connectors/oauth/callback")
}

#[derive(Debug, Deserialize)]
struct ProtectedResourceMeta {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AuthServerMeta {
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct DcrResponse {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
}

async fn fetch_json_if_ok<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Option<T> {
    let resp = client
        .get(url)
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<T>().await.ok()
}

fn origin_of(u: &url::Url) -> String {
    match u.port() {
        Some(p) => format!("{}://{}:{}", u.scheme(), u.host_str().unwrap_or(""), p),
        None => format!("{}://{}", u.scheme(), u.host_str().unwrap_or("")),
    }
}

async fn discover_oauth_metadata(
    client: &reqwest::Client,
    mcp_url: &url::Url,
) -> Result<(Option<String>, Vec<String>, AuthServerMeta), String> {
    let origin = origin_of(mcp_url);
    let path = mcp_url.path().trim_end_matches('/');

    // Step 1: RFC 9728 Protected Resource Metadata (path-qualified, then root)
    let mut prm: Option<ProtectedResourceMeta> = None;
    if !path.is_empty() && path != "/" {
        let candidate = format!("{origin}/.well-known/oauth-protected-resource{path}");
        prm = fetch_json_if_ok(client, &candidate).await;
    }
    if prm.is_none() {
        let candidate = format!("{origin}/.well-known/oauth-protected-resource");
        prm = fetch_json_if_ok(client, &candidate).await;
    }

    let resource = prm.as_ref().and_then(|p| p.resource.clone());
    let prm_scopes = prm
        .as_ref()
        .map(|p| p.scopes_supported.clone())
        .unwrap_or_default();

    // Step 2: RFC 8414 Authorization Server Metadata
    let mut auth_candidates: Vec<String> = Vec::new();
    if let Some(auth_srv) = prm
        .as_ref()
        .and_then(|p| p.authorization_servers.first())
        .cloned()
    {
        if let Ok(au) = validate_https_endpoint(&auth_srv, "authorization_server") {
            let ao = origin_of(&au);
            let ap = au.path().trim_end_matches('/');
            if !ap.is_empty() && ap != "/" {
                auth_candidates.push(format!("{ao}/.well-known/oauth-authorization-server{ap}"));
                auth_candidates.push(format!(
                    "{}/.well-known/oauth-authorization-server",
                    auth_srv.trim_end_matches('/')
                ));
            }
            auth_candidates.push(format!("{ao}/.well-known/oauth-authorization-server"));
        }
    }
    auth_candidates.push(format!("{origin}/.well-known/oauth-authorization-server"));
    auth_candidates.push(format!("{origin}/.well-known/openid-configuration"));

    for cand in auth_candidates {
        if let Some(meta) = fetch_json_if_ok::<AuthServerMeta>(client, &cand).await {
            let _ =
                validate_https_endpoint(&meta.authorization_endpoint, "authorization_endpoint")?;
            let _ = validate_https_endpoint(&meta.token_endpoint, "token_endpoint")?;
            if let Some(ref reg) = meta.registration_endpoint {
                let _ = validate_https_endpoint(reg, "registration_endpoint")?;
            }
            return Ok((resource, prm_scopes, meta));
        }
    }

    Err(format!(
        "Could not discover OAuth 2.1 metadata for {mcp_url} (server may require an API token instead)."
    ))
}

async fn register_dynamic_client(
    client: &reqwest::Client,
    meta: &AuthServerMeta,
    redirect_uri: &str,
) -> Result<DcrResponse, String> {
    let reg_url = meta.registration_endpoint.as_deref().ok_or_else(|| {
        "This server does not advertise Dynamic Client Registration (registration_endpoint); please use API Token mode."
            .to_string()
    })?;

    let preferred_method = if meta
        .token_endpoint_auth_methods_supported
        .iter()
        .any(|m| m == "none")
        || meta.token_endpoint_auth_methods_supported.is_empty()
    {
        "none"
    } else if meta
        .token_endpoint_auth_methods_supported
        .iter()
        .any(|m| m == "client_secret_post")
    {
        "client_secret_post"
    } else {
        "none"
    };

    let body = json!({
        "client_name": "Modesty",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": preferred_method,
    });

    let resp = client
        .post(reg_url)
        .header(header::ACCEPT, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Dynamic client registration request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let detail = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Dynamic client registration rejected (HTTP {status}): {}",
            &detail[..detail.floor_char_boundary(detail.len().min(300))]
        ));
    }

    resp.json::<DcrResponse>()
        .await
        .map_err(|e| format!("Invalid dynamic client registration response: {e}"))
}

// ---------------------------------------------------------------------------
// Request / Response DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct OAuthStartReq {
    /// Built-in connector id ("cloudflare", "stripe", "linear", "notion") or "custom_http".
    pub connector_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub mcp_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub scopes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn api_connectors_oauth_start(
    State(_rt): State<Arc<ModestyRuntime>>,
    headers: HeaderMap,
    Json(req): Json<OAuthStartReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let cid = req.connector_id.trim().to_ascii_lowercase();
    let tpl = find_template(&cid);

    let plugin_name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => validate_plugin_name(n).map_err(|e| (StatusCode::BAD_REQUEST, e))?,
        None => {
            if tpl.is_none() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "custom OAuth connector requires 'name'".to_string(),
                ));
            }
            validate_plugin_name(&cid).map_err(|e| (StatusCode::BAD_REQUEST, e))?
        }
    };

    let raw_mcp_url = req
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| tpl.as_ref().and_then(|t| t.oauth_mcp_url))
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("Connector '{cid}' does not have a browser OAuth MCP endpoint."),
            )
        })?
        .to_string();

    let parsed_mcp = validate_https_endpoint(&raw_mcp_url, "mcp_url")
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let client = oauth_http_client();
    let (resource, prm_scopes, meta) = discover_oauth_metadata(&client, &parsed_mcp)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;

    let redirect_uri = compute_redirect_uri(&headers);
    let dcr = register_dynamic_client(&client, &meta, &redirect_uri)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;

    let state = random_base64url(24);
    let code_verifier = random_base64url(32);
    let code_challenge = pkce_s256_challenge(&code_verifier);

    // Pick scopes: explicit request > template default > short server scopes (<= 8) > omit
    let scope_opt = req
        .scopes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            tpl.as_ref()
                .map(|t| t.oauth_scopes.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            if !prm_scopes.is_empty() && prm_scopes.len() <= 8 {
                Some(prm_scopes.join(" "))
            } else if !meta.scopes_supported.is_empty() && meta.scopes_supported.len() <= 8 {
                Some(meta.scopes_supported.join(" "))
            } else {
                None
            }
        });

    let mut auth_url = url::Url::parse(&meta.authorization_endpoint).map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            format!("invalid authorize URL: {e}"),
        )
    })?;
    {
        let mut qp = auth_url.query_pairs_mut();
        qp.append_pair("response_type", "code");
        qp.append_pair("client_id", &dcr.client_id);
        qp.append_pair("redirect_uri", &redirect_uri);
        qp.append_pair("state", &state);
        qp.append_pair("code_challenge", &code_challenge);
        qp.append_pair("code_challenge_method", "S256");
        if let Some(ref sc) = scope_opt {
            qp.append_pair("scope", sc);
        }
        if let Some(ref res) = resource {
            qp.append_pair("resource", res);
        }
    }

    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| tpl.as_ref().map(|t| t.description.to_string()))
        .unwrap_or_else(|| format!("OAuth remote MCP connector ({raw_mcp_url})"));

    let auth_method = dcr.token_endpoint_auth_method.unwrap_or_else(|| {
        if dcr.client_secret.is_some() {
            "client_secret_post".to_string()
        } else {
            "none".to_string()
        }
    });

    {
        let mut store = oauth_store().lock().unwrap();
        store.prune();
        if store.pending.len() >= MAX_PENDING_OAUTH {
            if let Some(oldest_key) = store
                .pending
                .iter()
                .min_by_key(|(_, v)| v.created_at)
                .map(|(k, _)| k.clone())
            {
                store.pending.remove(&oldest_key);
            }
        }
        store.pending.insert(
            state.clone(),
            PendingOAuthSession {
                created_at: Instant::now(),
                connector_id: if tpl.is_some() {
                    cid
                } else {
                    "custom_http".to_string()
                },
                plugin_name: plugin_name.clone(),
                description,
                mcp_url: raw_mcp_url.clone(),
                redirect_uri: redirect_uri.clone(),
                token_endpoint: meta.token_endpoint,
                client_id: dcr.client_id,
                client_secret: dcr.client_secret,
                token_endpoint_auth_method: auth_method,
                code_verifier,
                resource,
                scope: scope_opt,
            },
        );
    }

    Ok(Json(json!({
        "ok": true,
        "state": state,
        "authorize_url": auth_url.as_str(),
        "connector_name": plugin_name,
        "mcp_url": raw_mcp_url,
        "redirect_uri": redirect_uri,
    })))
}

fn render_callback_html(ok: bool, title: &str, detail: &str) -> Html<String> {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let badge_color = if ok { "#3fbdb6" } else { "#ff6556" };
    let badge_text = if ok { "CONNECTED" } else { "SIGN-IN FAILED" };
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Modesty — {title}</title>
<style>
  body {{ margin:0; min-height:100vh; display:grid; place-items:center; background:#1b1b1f; color:#e9e6dd; font-family:system-ui,-apple-system,sans-serif; padding:24px; }}
  .card {{ max-width:460px; width:100%; background:#26262a; border:1px solid #3c3c44; border-radius:16px; padding:28px; box-shadow:0 20px 50px rgba(0,0,0,.45); }}
  .badge {{ display:inline-block; font-size:11px; font-weight:700; letter-spacing:.08em; color:{badge_color}; border:1px solid {badge_color}; border-radius:999px; padding:3px 10px; margin-bottom:14px; }}
  h1 {{ margin:0 0 10px; font-size:20px; }}
  p {{ margin:0 0 18px; color:#b3b6bc; line-height:1.5; font-size:14px; word-break:break-word; }}
  .hint {{ font-size:12.5px; color:#82868b; }}
</style>
</head>
<body>
  <div class="card">
    <div class="badge">{badge_text}</div>
    <h1>{title}</h1>
    <p>{detail}</p>
    <div class="hint">You can close this browser tab and return to Modesty.</div>
  </div>
</body>
</html>"#,
        title = esc(title),
        detail = esc(detail),
    );
    Html(html)
}

pub async fn api_connectors_oauth_callback(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<OAuthCallbackQuery>,
) -> (StatusCode, Html<String>) {
    let Some(state) = q.state.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            render_callback_html(false, "Missing OAuth state", "Invalid callback parameters."),
        );
    };

    let session = {
        let mut store = oauth_store().lock().unwrap();
        store.prune();
        store.pending.remove(state)
    };

    let Some(sess) = session else {
        return (
            StatusCode::BAD_REQUEST,
            render_callback_html(
                false,
                "Sign-in session expired",
                "This OAuth sign-in request has expired or was already completed. Start sign-in again from Modesty.",
            ),
        );
    };

    if let Some(err) = q.error.as_deref().filter(|s| !s.is_empty()) {
        let desc = q.error_description.as_deref().unwrap_or(err);
        record_completed(state, &sess.plugin_name, false, 0, Some(desc.to_string()));
        return (
            StatusCode::OK,
            render_callback_html(
                false,
                &format!("{} sign-in canceled", sess.plugin_name),
                desc,
            ),
        );
    }

    let Some(code) = q.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        record_completed(
            state,
            &sess.plugin_name,
            false,
            0,
            Some("Missing authorization code".into()),
        );
        return (
            StatusCode::BAD_REQUEST,
            render_callback_html(
                false,
                "Missing authorization code",
                "The provider did not return an authorization code.",
            ),
        );
    };

    let mut form_params: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", sess.redirect_uri.clone()),
        ("client_id", sess.client_id.clone()),
        ("code_verifier", sess.code_verifier.clone()),
    ];
    if let Some(ref sec) = sess.client_secret {
        form_params.push(("client_secret", sec.clone()));
    }
    if let Some(ref res) = sess.resource {
        form_params.push(("resource", res.clone()));
    }

    let client = oauth_http_client();
    let token_resp = match client
        .post(&sess.token_endpoint)
        .header(header::ACCEPT, "application/json")
        .form(&form_params)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("Token exchange failed: {e}");
            record_completed(state, &sess.plugin_name, false, 0, Some(msg.clone()));
            return (
                StatusCode::BAD_GATEWAY,
                render_callback_html(false, "Token exchange failed", &msg),
            );
        }
    };

    if !token_resp.status().is_success() {
        let st = token_resp.status();
        let detail = token_resp.text().await.unwrap_or_default();
        let msg = rt.scrub(&format!(
            "Token endpoint returned HTTP {st}: {}",
            &detail[..detail.floor_char_boundary(detail.len().min(300))]
        ));
        record_completed(state, &sess.plugin_name, false, 0, Some(msg.clone()));
        return (
            StatusCode::BAD_GATEWAY,
            render_callback_html(false, "Token exchange rejected", &msg),
        );
    }

    let tok: TokenResponse = match token_resp.json().await {
        Ok(t) => t,
        Err(e) => {
            let msg = format!("Invalid token JSON: {e}");
            record_completed(state, &sess.plugin_name, false, 0, Some(msg.clone()));
            return (
                StatusCode::BAD_GATEWAY,
                render_callback_html(false, "Invalid token response", &msg),
            );
        }
    };

    // Seal OAuth tokens into vault.enc
    let scope = sess.plugin_name.clone();
    {
        let mut vault = rt.vault.write().await;
        if let Err(e) = vault.set(&scope, "oauth_access_token", &tok.access_token) {
            let msg = format!("Failed to seal OAuth token in vault: {e}");
            record_completed(state, &sess.plugin_name, false, 0, Some(msg.clone()));
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render_callback_html(false, "Vault error", &msg),
            );
        }
        if let Some(ref rtok) = tok.refresh_token {
            if !rtok.trim().is_empty() {
                let _ = vault.set(&scope, "oauth_refresh_token", rtok.trim());
            }
        }
        if let Some(ref csec) = sess.client_secret {
            if !csec.trim().is_empty() {
                let _ = vault.set(&scope, "oauth_client_secret", csec.trim());
            }
        }
    }
    rt.sync_redactor().await;

    let expires_at = tok
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp().saturating_add(secs));

    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer secret://{scope}/oauth_access_token"),
    );

    let manifest = PluginManifest {
        name: sess.plugin_name.clone(),
        transport: PluginTransport::Http,
        command: String::new(),
        args: vec![],
        url: Some(sess.mcp_url.clone()),
        headers,
        env: BTreeMap::new(),
        secret_scopes: vec![scope],
        description: sess.description.clone(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: Some(sess.connector_id.clone()),
        oauth: Some(PluginOAuthConfig {
            token_endpoint: sess.token_endpoint,
            client_id: sess.client_id,
            token_endpoint_auth_method: sess.token_endpoint_auth_method,
            resource: sess.resource,
            scope: tok.scope.or(sess.scope),
            expires_at,
        }),
    };

    let path = manifest_file_path_for(&rt.plugins_dir(), &sess.plugin_name);
    if let Err(e) = write_manifest_atomic(&path, &manifest) {
        record_completed(state, &sess.plugin_name, false, 0, Some(e.clone()));
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            render_callback_html(false, "Failed to save manifest", &e),
        );
    }

    match rt.upsert_and_connect_plugin(manifest).await {
        Ok(count) => {
            record_completed(state, &sess.plugin_name, true, count, None);
            (
                StatusCode::OK,
                render_callback_html(
                    true,
                    &format!("{} connected!", sess.plugin_name),
                    &format!(
                        "Signed in securely and sealed tokens in vault.enc. {count} live tools are now available in Modesty."
                    ),
                ),
            )
        }
        Err(err) => {
            let clean = rt.scrub(&err);
            record_completed(state, &sess.plugin_name, false, 0, Some(clean.clone()));
            (
                StatusCode::OK,
                render_callback_html(
                    false,
                    &format!("{} signed in, but MCP handshake failed", sess.plugin_name),
                    &clean,
                ),
            )
        }
    }
}

fn record_completed(state: &str, name: &str, ok: bool, tool_count: usize, error: Option<String>) {
    let mut store = oauth_store().lock().unwrap();
    store.prune();
    store.completed.insert(
        state.to_string(),
        CompletedOAuthResult {
            created_at: Instant::now(),
            status: if ok {
                "connected".to_string()
            } else {
                "error".to_string()
            },
            name: name.to_string(),
            tool_count,
            error,
        },
    );
}

pub async fn api_connectors_oauth_status(Path(state): Path<String>) -> Json<Value> {
    let mut store = oauth_store().lock().unwrap();
    store.prune();
    if let Some(done) = store.completed.get(&state) {
        return Json(json!({
            "status": done.status,
            "name": done.name,
            "tool_count": done.tool_count,
            "error": done.error,
        }));
    }
    if let Some(pend) = store.pending.get(&state) {
        return Json(json!({
            "status": "pending",
            "name": pend.plugin_name,
        }));
    }
    Json(json!({ "status": "expired" }))
}

/// Refresh an OAuth connector's access token if a refresh token is sealed in `vault.enc`.
pub async fn maybe_refresh_oauth_token(
    rt: &Arc<ModestyRuntime>,
    manifest: &mut PluginManifest,
    force: bool,
) -> Result<bool, String> {
    let Some(ref oauth) = manifest.oauth else {
        return Ok(false);
    };
    let now = chrono::Utc::now().timestamp();
    if !force {
        if let Some(exp) = oauth.expires_at {
            if exp > now + 120 {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }

    let scope = manifest
        .secret_scopes
        .first()
        .cloned()
        .unwrap_or_else(|| manifest.name.clone());

    rt.reload_vault_from_disk().await;
    let (refresh_token, client_secret) = {
        let vault = rt.vault.read().await;
        let rtok = vault
            .get_unscoped(&scope, "oauth_refresh_token")
            .map(ToString::to_string);
        let csec = vault
            .get_unscoped(&scope, "oauth_client_secret")
            .map(ToString::to_string);
        (rtok, csec)
    };

    let Some(rtok) = refresh_token else {
        return if force {
            Err("No refresh token saved for this connector — please sign in again.".to_string())
        } else {
            Ok(false)
        };
    };

    let _ = validate_https_endpoint(&oauth.token_endpoint, "token_endpoint")?;
    let mut form_params: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", rtok),
        ("client_id", oauth.client_id.clone()),
    ];
    if let Some(csec) = client_secret {
        form_params.push(("client_secret", csec));
    }
    if let Some(ref res) = oauth.resource {
        form_params.push(("resource", res.clone()));
    }

    let client = oauth_http_client();
    let resp = client
        .post(&oauth.token_endpoint)
        .header(header::ACCEPT, "application/json")
        .form(&form_params)
        .send()
        .await
        .map_err(|e| format!("OAuth refresh request failed: {e}"))?;

    if !resp.status().is_success() {
        let st = resp.status();
        let detail = resp.text().await.unwrap_or_default();
        return Err(rt.scrub(&format!(
            "OAuth refresh rejected (HTTP {st}): {}",
            &detail[..detail.floor_char_boundary(detail.len().min(240))]
        )));
    }

    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Invalid OAuth refresh JSON: {e}"))?;

    {
        let mut vault = rt.vault.write().await;
        vault
            .set(&scope, "oauth_access_token", &tok.access_token)
            .map_err(|e| e.to_string())?;
        if let Some(ref next_rtok) = tok.refresh_token {
            if !next_rtok.trim().is_empty() {
                let _ = vault.set(&scope, "oauth_refresh_token", next_rtok.trim());
            }
        }
    }
    rt.sync_redactor().await;

    if let Some(ref mut cfg) = manifest.oauth {
        cfg.expires_at = tok
            .expires_in
            .map(|secs| chrono::Utc::now().timestamp().saturating_add(secs));
    }
    let path = manifest_file_path_for(&rt.plugins_dir(), &manifest.name);
    write_manifest_atomic(&path, manifest)?;
    Ok(true)
}

/// Proactively refresh OAuth access tokens for all enabled connectors that are expired or
/// approaching expiry. Updates both `vault.enc` and the in-memory `PluginRegistry` manifest;
/// when `reconnect_on_refresh` is true, reconnects the live MCP client so its HTTP
/// `Authorization` header picks up the new token immediately.
pub async fn refresh_expiring_oauth_plugins(
    rt: &Arc<ModestyRuntime>,
    reconnect_on_refresh: bool,
) -> Vec<(String, Result<bool, String>)> {
    let oauth_manifests: Vec<PluginManifest> = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests()
            .into_iter()
            .filter(|m| m.enabled && m.oauth.is_some())
            .collect()
    };

    let mut outcomes = Vec::with_capacity(oauth_manifests.len());
    for mut manifest in oauth_manifests {
        let name = manifest.name.clone();
        match maybe_refresh_oauth_token(rt, &mut manifest, false).await {
            Ok(true) => {
                tracing::info!("Refreshed OAuth access token for plugin '{}'", name);
                {
                    let mut reg = rt.plugins.lock().await;
                    reg.register_manifest(manifest.clone());
                }
                if reconnect_on_refresh {
                    if let Err(err) = rt.upsert_and_connect_plugin(manifest).await {
                        tracing::warn!(
                            "Reconnecting OAuth plugin '{}' after token refresh failed: {}",
                            name,
                            err
                        );
                    }
                }
                outcomes.push((name, Ok(true)));
            }
            Ok(false) => {
                outcomes.push((name, Ok(false)));
            }
            Err(err) => {
                tracing::warn!("OAuth token refresh failed for plugin '{}': {}", name, err);
                outcomes.push((name, Err(err)));
            }
        }
    }
    outcomes
}

pub async fn api_connectors_oauth_refresh(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(raw_name): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = validate_plugin_name(&raw_name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let mut manifest = {
        let reg = rt.plugins.lock().await;
        reg.list_manifests().into_iter().find(|m| m.name == name)
    }
    .ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("connector '{name}' not found"),
        )
    })?;

    maybe_refresh_oauth_token(&rt, &mut manifest, true)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;

    match rt.upsert_and_connect_plugin(manifest).await {
        Ok(count) => Ok(Json(json!({
            "ok": true,
            "name": name,
            "refreshed": true,
            "tool_count": count,
        }))),
        Err(err) => Ok(Json(json!({
            "ok": false,
            "name": name,
            "refreshed": true,
            "error": rt.scrub(&err),
        }))),
    }
}

/// 1-click GitHub CLI import: reads `gh auth token` directly into vault.enc without
/// ever returning or printing the token, then connects the GitHub connector live.
pub async fn api_connectors_github_import_gh(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let tok_out = tokio::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("GitHub CLI (gh) not found: {e}"),
            )
        })?;
    if !tok_out.status.success() {
        return Err((
            StatusCode::BAD_REQUEST,
            "GitHub CLI is not logged in yet. Run `gh auth login` or paste a Personal Access Token."
                .to_string(),
        ));
    }
    let token = String::from_utf8_lossy(&tok_out.stdout).trim().to_string();
    if token.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "GitHub CLI returned an empty token.".to_string(),
        ));
    }

    let owner = tokio::process::Command::new("gh")
        .args(["api", "user", "--jq", ".login"])
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let tpl = find_template("github").ok_or_else(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "github template missing".into(),
        )
    })?;
    let script_path = rt.connectors_scripts_dir().join(tpl.script_file);
    if !script_path.is_file() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("connector script missing: {}", script_path.display()),
        ));
    }

    rt.vault
        .write()
        .await
        .set("github", "token", &token)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    rt.sync_redactor().await;

    let mut env = BTreeMap::new();
    env.insert(
        "GITHUB_TOKEN".to_string(),
        "secret://github/token".to_string(),
    );
    env.insert(
        "GITHUB_API_URL".to_string(),
        "https://api.github.com".to_string(),
    );
    if let Some(ref o) = owner {
        env.insert("GITHUB_DEFAULT_OWNER".to_string(), o.clone());
    }

    let py = if cfg!(windows) {
        "python".to_string()
    } else if std::path::Path::new("/usr/bin/python3").is_file() {
        "/usr/bin/python3".to_string()
    } else {
        "python3".to_string()
    };

    let manifest = PluginManifest {
        name: "github".to_string(),
        transport: PluginTransport::Stdio,
        command: py,
        args: vec![script_path.to_string_lossy().to_string()],
        url: None,
        headers: BTreeMap::new(),
        env,
        secret_scopes: vec!["github".to_string()],
        description: tpl.description.to_string(),
        enabled: true,
        eager: false,
        cwd: None,
        tools_include: vec![],
        read_only_tools: vec![],
        connector_id: Some("github".to_string()),
        oauth: None,
    };

    let path = manifest_file_path_for(&rt.plugins_dir(), "github");
    write_manifest_atomic(&path, &manifest).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    match rt.upsert_and_connect_plugin(manifest).await {
        Ok(count) => Ok(Json(json!({
            "ok": true,
            "name": "github",
            "owner": owner,
            "connected": true,
            "tool_count": count,
        }))),
        Err(err) => Ok(Json(json!({
            "ok": false,
            "name": "github",
            "connected": false,
            "error": rt.scrub(&err),
        }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_test_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);
    }

    #[test]
    fn validate_https_endpoint_rejects_http_and_loopback() {
        assert!(validate_https_endpoint("https://mcp.cloudflare.com/mcp", "mcp").is_ok());
        assert!(validate_https_endpoint("http://mcp.cloudflare.com/mcp", "mcp").is_err());
        assert!(validate_https_endpoint("https://127.0.0.1/mcp", "mcp").is_err());
        assert!(validate_https_endpoint("https://localhost/mcp", "mcp").is_err());
        assert!(validate_https_endpoint("https://169.254.169.254/latest", "mcp").is_err());
    }
}
