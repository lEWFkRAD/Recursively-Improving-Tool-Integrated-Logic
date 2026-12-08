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
// Five-Pillar Sovereign Studio APIs (Scopes, Audit Verify, Speculate,
// Melange Proxy, Ambient Sentinels, Morning Desk, Proposals, Static Modules)
// ---------------------------------------------------------------------------

pub(crate) const MELANGE_OFFLINE_REASON: &str =
    "Melange service (:8798) is not running. Start it with: python3 -m living_replay.service.melange_service";

pub(crate) fn melange_base_url() -> String {
    std::env::var("MODESTY_MELANGE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8798".to_string())
}

pub(crate) fn melange_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_millis(800))
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub(crate) fn melange_offline_response() -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "online": false,
            "locked_reason": MELANGE_OFFLINE_REASON,
        })),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct ScopeQuery {
    pub(crate) session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SetScopeReq {
    scope: Option<String>,
    session_id: Option<String>,
}

pub(crate) async fn api_scopes(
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

pub(crate) async fn api_set_scope_active(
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

pub(crate) async fn api_audit_verify(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Result<Json<AuditVerifyReport>, (StatusCode, String)> {
    let report = rt
        .effects
        .audit_verify()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SpeculateReq {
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
pub(crate) struct SpeculateApplyReq {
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

pub(crate) async fn api_speculate(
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

pub(crate) async fn api_speculate_apply(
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

pub(crate) fn is_safe_melange_segment(s: &str) -> bool {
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

pub(crate) fn melange_invalid_param_response(field: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "online": true,
            "error": format!("invalid Melange parameter '{field}'")
        })),
    )
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct MelangeQuery {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    meta: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct MelangeTryDifferentlyReq {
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
pub(crate) struct MelangeNoteReq {
    store: Option<String>,
    branch: Option<String>,
    step: Option<usize>,
    text: String,
}

pub(crate) enum MelangeResolveErr {
    InvalidParam(&'static str),
    Offline,
}

pub(crate) async fn resolve_melange_target(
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

pub(crate) async fn forward_melange_response(resp: reqwest::Response) -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_status() -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_recordings(
    Query(q): Query<MelangeQuery>,
) -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_step(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_try_differently(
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

pub(crate) async fn api_melange_note(Json(req): Json<MelangeNoteReq>) -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_where_from(
    Query(q): Query<MelangeQuery>,
) -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_house_rules(
    Query(q): Query<MelangeQuery>,
) -> (StatusCode, Json<Value>) {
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

pub(crate) async fn api_melange_verify(Query(q): Query<MelangeQuery>) -> (StatusCode, Json<Value>) {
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
pub(crate) struct SentinelListQuery {
    status: Option<String>,
}

pub(crate) async fn api_sentinels_cases(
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

pub(crate) async fn api_webhook_sentinel(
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

pub(crate) async fn api_sentinels_stream(
    State(rt): State<Arc<ModestyRuntime>>,
) -> impl IntoResponse {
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

pub(crate) async fn api_sentinel_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let case = rt
        .resolve_sentinel_case(&id, "approved")
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "case": case })))
}

pub(crate) async fn api_sentinel_dismiss(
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

pub(crate) async fn api_morning_desk(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Json<MorningDeskSnapshot> {
    Json(rt.morning_desk_snapshot())
}

pub(crate) async fn api_proposals(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let proposals = rt.morning_desk_snapshot().proposals;
    let count = proposals.len();
    Json(json!({
        "proposals": proposals,
        "count": count,
    }))
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct PromotePackReq {
    #[serde(default)]
    action: Option<String>,
}

pub(crate) fn extract_gate_f64(staged: &Value, keys: &[&str]) -> Option<f64> {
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

pub(crate) async fn api_morning_desk_promote(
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
pub(crate) struct QueueToggleReq {
    id: String,
    #[serde(default)]
    included: Option<bool>,
}

pub(crate) async fn api_morning_desk_queue_toggle(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<QueueToggleReq>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = rt
        .toggle_frontier_queue_item(&req.id, req.included)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "item": item })))
}

pub(crate) async fn api_morning_desk_refresh_bng(
    State(rt): State<Arc<ModestyRuntime>>,
) -> Json<Value> {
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

pub(crate) async fn api_static_module(Path(file): Path<String>) -> impl IntoResponse {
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

pub(crate) async fn api_goal(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    Json(json!({ "goal": rt.load_goal() }))
}

/// POST /api/goal {action: "done" | "clear"} — close or remove the
/// standing goal without going through a chat session (the mobile app
/// has no session-independent way to reach the /goal chat command).
pub(crate) async fn api_goal_action(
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

pub(crate) async fn api_session_plan(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> Json<Value> {
    Json(json!({ "plan": rt.load_plan(&id) }))
}

pub(crate) async fn api_session_plan_step(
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
