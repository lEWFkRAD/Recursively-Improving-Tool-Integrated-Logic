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
// Harness Ergonomics REST Routes (Tasks, Checkpoints, AskUser, Todos)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub(crate) struct AskResolveRequest {
    #[serde(default)]
    pub(crate) answer: String,
    #[serde(default)]
    pub(crate) selected: Vec<String>,
}

pub(crate) async fn api_tasks_list(State(rt): State<Arc<ModestyRuntime>>) -> Json<Value> {
    let tasks = rt.list_bg_tasks().await;
    Json(json!({ "tasks": tasks }))
}

pub(crate) async fn api_task_output(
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

pub(crate) async fn api_task_kill(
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
pub(crate) struct TaskSendBody {
    input: String,
}

pub(crate) async fn api_task_send(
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
pub(crate) struct SubagentsListQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize, Default)]
pub(crate) struct SubagentDetailQuery {
    #[serde(default)]
    events_limit: Option<usize>,
    #[serde(default)]
    include_messages: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct SubagentSpawnBody {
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
pub(crate) struct SubagentSteerBody {
    message: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Deserialize)]
pub(crate) struct SubagentControlBody {
    control: String,
}

pub(crate) async fn api_subagents_list(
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

pub(crate) async fn api_subagents_spawn(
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

pub(crate) async fn api_subagent_detail(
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

pub(crate) async fn api_subagent_steer(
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

pub(crate) async fn api_subagent_control(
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
