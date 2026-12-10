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

/// One artifact in the server-side Artifact Library (`GET /api/artifacts`).
/// Field names mirror the iOS `ArtifactItem` model (ArtifactLibrary.swift)
/// plus the session/message provenance the client model derives locally.
#[derive(Serialize)]
pub(crate) struct ArtifactRecord {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) language: Option<String>,
    pub(crate) session_id: String,
    pub(crate) session_title: String,
    pub(crate) session_updated_at: String,
    pub(crate) message_index: usize,
}

/// The iOS library's dedupe identity: first 12 bytes (24 hex chars) of
/// SHA256("{kind}|{content}"). Kept byte-identical so on-device saved
/// bookmarks (`savedArtifactsV1`) match server-discovered items.
pub(crate) fn artifact_stable_id(kind: &str, content: &str) -> String {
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
pub(crate) fn find_ascii_ci(haystack: &str, needle_lower: &[u8], from: usize) -> Option<usize> {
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
pub(crate) fn extract_title_tag(text: &str) -> Option<String> {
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
pub(crate) fn artifact_last_path_component(path: &str) -> String {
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
pub(crate) fn extract_session_artifacts(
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
pub(crate) fn collect_artifacts(
    sessions: &[(SessionSummary, Vec<ChatMessage>)],
) -> Vec<ArtifactRecord> {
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
pub(crate) struct ArtifactsQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// Server-side Artifact Library: extracts artifacts across ALL sessions
/// from the gateway's own session store (the iOS app previously scanned
/// only the 12 most recent sessions on-device, surfacing ~1 of 62).
/// Extraction rules and dedupe identity match the iOS extractor exactly,
/// so on-device saved bookmarks still match discovered items.
pub(crate) async fn api_artifacts(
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

pub(crate) fn read_git_short_rev(repo_dir: &str) -> String {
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
pub(crate) struct SettingsUpdateReq {
    base_url: Option<String>,
    model: Option<String>,
    thinking_level: Option<String>,
    harness_mode: Option<String>,
    resource_meter_enabled: Option<bool>,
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
    chronoception: Option<modesty_core::ChronoceptionConfig>,
    proprioception: Option<modesty_core::ProprioceptionConfig>,
}

pub(crate) async fn api_get_settings(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let mut cfg = rt.config.clone();
    cfg.model = rt.active_model().await;
    cfg.thinking_level = rt.active_thinking_level().await;
    cfg.harness_mode = rt.active_harness_mode().await;
    cfg.system_prompt = rt.live_system_prompt.read().await.clone();
    cfg.policy = rt.effects.policy();
    cfg.auto_approve = rt.effects.is_auto_approve();
    cfg.chronoception = rt.senses.chrono_config();
    cfg.proprioception = rt.senses.proprio_config();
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

pub(crate) async fn api_save_settings(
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
    if let Some(raw_mode) = req.harness_mode.as_deref() {
        if let Some(mode) = modesty_core::HarnessMode::parse_str(raw_mode) {
            rt.set_harness_mode(mode).await;
            cfg.harness_mode = mode;
        }
    } else {
        cfg.harness_mode = rt.active_harness_mode().await;
    }
    if let Some(rm) = req.resource_meter_enabled {
        if rm != rt.config.resource_meter_enabled {
            restart_needed = true;
        }
        cfg.resource_meter_enabled = rm;
    }
    if let Some(c) = req.chronoception {
        rt.senses.set_chrono_config(c.clone());
        cfg.chronoception = c;
    } else {
        cfg.chronoception = rt.senses.chrono_config();
    }
    if let Some(p) = req.proprioception {
        rt.senses.set_proprio_config(p.clone());
        cfg.proprioception = p;
    } else {
        cfg.proprioception = rt.senses.proprio_config();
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

pub(crate) async fn api_set_auto_approve(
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

pub(crate) async fn api_sessions(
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
pub(crate) struct MemoryUpdateReq {
    soul: Option<String>,
    memory: Option<String>,
    user: Option<String>,
}

pub(crate) async fn api_get_memory(State(rt): State<Arc<ModestyRuntime>>) -> Json<MemorySnapshot> {
    Json(rt.memory_snapshot().await)
}

pub(crate) async fn api_save_memory(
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
pub(crate) struct OpenAiChatMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

#[derive(Deserialize)]
pub(crate) struct OpenAiChatReq {
    model: Option<String>,
    messages: Vec<OpenAiChatMessage>,
    user: Option<String>,
}

pub(crate) fn resolve_openai_scope_and_persona(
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

pub(crate) fn extract_openai_text(content: &Value) -> String {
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

pub(crate) fn extract_openai_images(content: &Value) -> Vec<String> {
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
pub(crate) struct OneshotMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OneshotReq {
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
pub(crate) async fn api_oneshot(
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
    let completion = rt
        .complete_oneshot(&model, ThinkingLevel::Off, &messages, &opts, None)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "reply": completion.content.trim(),
        "model": model,
    })))
}

/// OpenAI-compatible models list (proxies live backend models + active model).
pub(crate) async fn api_openai_models(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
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
pub(crate) async fn api_openai_chat_completions(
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

pub(crate) async fn api_plugins(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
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

pub(crate) async fn api_secrets_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    rt.reload_vault_from_disk().await;
    let handles = rt.vault.read().await.list_handles();
    Json(json!({ "handles": handles }))
}

pub(crate) async fn api_secrets_set(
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

pub(crate) async fn api_secrets_delete(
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

pub(crate) async fn api_rsi_export(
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

pub(crate) async fn api_create_session(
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
pub(crate) struct RenameSessionReq {
    title: String,
}

pub(crate) async fn api_rename_session(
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

pub(crate) async fn api_delete_session(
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

pub(crate) async fn api_messages(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Vec<ChatMessage>> {
    Json(rt.sessions.get_messages(&id).await.unwrap_or_default())
}
