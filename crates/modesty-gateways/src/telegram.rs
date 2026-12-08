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
// Live Gateway Manager (Telegram, Discord, Twilio SMS)
// ---------------------------------------------------------------------------

pub(crate) const MAX_SMS_SESSIONS: usize = 256;

#[derive(Default)]
pub(crate) struct GatewayHandles {
    pub(crate) telegram: Option<JoinHandle<()>>,
    pub(crate) telegram_username: Option<String>,
    pub(crate) telegram_error: Option<String>,
    pub(crate) telegram_parse_mode: Option<String>,
    pub(crate) discord: Option<JoinHandle<()>>,
    pub(crate) sms_sessions: HashMap<String, (String, std::time::Instant)>,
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

pub(crate) static GATEWAYS: OnceLock<TokioMutex<GatewayHandles>> = OnceLock::new();

pub(crate) fn gw_state() -> &'static TokioMutex<GatewayHandles> {
    GATEWAYS.get_or_init(|| TokioMutex::new(GatewayHandles::default()))
}

#[derive(Debug, Deserialize)]
pub(crate) struct TelegramConfigReq {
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
pub(crate) struct DiscordConfigReq {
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
pub(crate) struct SmsConfigReq {
    #[serde(default)]
    account_sid: String,
    #[serde(default)]
    auth_token: String,
    #[serde(default)]
    from_number: String,
    #[serde(default)]
    allowed_from: String,
}

pub(crate) fn default_true_gw() -> bool {
    true
}

pub(crate) fn parse_i64_csv(raw: &str) -> Vec<i64> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect()
}

pub(crate) fn parse_str_csv(raw: &str) -> Vec<String> {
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

pub(crate) async fn api_gateways_status(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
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
pub(crate) fn sanitize_telegram_err(err: reqwest::Error) -> String {
    sanitize_telegram_text(&err.without_url().to_string())
}

pub(crate) fn sanitize_telegram_text(raw: &str) -> String {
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

pub(crate) async fn validate_telegram_token(bot_token: &str) -> Result<String, String> {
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

pub(crate) async fn api_configure_telegram(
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

pub(crate) async fn api_configure_discord(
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

pub(crate) async fn api_configure_sms(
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
pub(crate) fn twilio_seen_sids() -> &'static std::sync::Mutex<std::collections::VecDeque<String>> {
    static SEEN: OnceLock<std::sync::Mutex<std::collections::VecDeque<String>>> = OnceLock::new();
    SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(512)))
}

pub(crate) fn check_and_record_twilio_sid(sid: &str) -> bool {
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
pub(crate) async fn api_sms_twilio(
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

pub(crate) fn discord_message_tags_bot(
    msg: &Value,
    bot_user_id: &str,
    bot_role_ids: &[String],
) -> bool {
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

pub(crate) fn strip_discord_bot_mentions(
    text: &str,
    bot_user_id: &str,
    bot_role_ids: &[String],
) -> String {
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

pub(crate) async fn handle_discord_message(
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
    autostart_configured_gateways_with_state(AppState::new(runtime)).await;
}

pub async fn autostart_configured_gateways_with_state(state: AppState) {
    let runtime = state.runtime.clone();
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
    state.peer_workers.ensure_peer_worker_started(runtime).await;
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
pub(crate) enum TgMode {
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

pub(crate) fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Replace `marker`-delimited pairs with `<open>..</open>` wrapping.
pub(crate) fn wrap_pairs(s: &str, marker: &str, open: &str, close: &str) -> String {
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
pub(crate) fn fmt_emphasis(s: &str) -> String {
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
pub(crate) fn fmt_inline(escaped_line: &str) -> String {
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
pub(crate) fn rich_format_html(text: &str) -> String {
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
pub(crate) async fn resolve_mode(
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

pub(crate) async fn send_telegram(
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
pub(crate) fn safe_image_path(path: &str) -> Option<std::path::PathBuf> {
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
pub(crate) async fn send_telegram_photo(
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
pub(crate) fn extract_image_paths(text: &str) -> Vec<String> {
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

pub(crate) fn approval_keyboard(ap: &PendingApproval) -> Value {
    json!({"inline_keyboard": [[
        {"text": "✅ Approve", "callback_data": format!("approve:{}", ap.id)},
        {"text": "❌ Deny", "callback_data": format!("deny:{}", ap.id)}
    ]]})
}

/// Build the correct Telegram file download URL for a `file_path` returned by
/// `getFile`. Telegram serves files at
/// `https://api.telegram.org/file/bot<token>/<file_path>`, NOT
/// `{base}/file/<file_path>` (where base already contains the bot token).
pub(crate) fn telegram_file_url(base: &str, file_path: &str) -> String {
    let file_base = base.replace("api.telegram.org/bot", "api.telegram.org/file/bot");
    format!("{file_base}/{file_path}")
}

/// Fetch a Telegram file (photo or image document) and return it as an
/// OpenAI-style data URL. Returns None if the download fails or is too large.
pub(crate) async fn fetch_telegram_image(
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

pub(crate) async fn handle_telegram_update(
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
