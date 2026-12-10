use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use modesty_rsi::TirHopRecord;

use crate::error::LlmError;
use crate::events::{BasaltStatus, StreamEvent, TirEventParser};
use crate::sse::{
    accumulate_tool_call_delta, ChatCompletionPayload, SseChunk, StreamOptionsPayload,
};
use crate::stream_helpers::{detect_stream_repetition_loop, extract_live_html_draft};
use crate::tool_adapt::{self, ModelProfile, ProviderKind};
use crate::transport::{BoxFuture, LlmTransport};
use crate::types::{
    BasaltRequestOptions, ChatMessage, LlmClientConfig, ModelInfo, RouterApiKeys, ThinkingLevel,
    ToolCall, TurnCompletion,
};

/// Build a Bearer `Authorization` header value marked sensitive so tokens are never logged.
pub(crate) fn bearer_auth_header(token: &str) -> reqwest::header::HeaderValue {
    let mut hv = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static(""));
    hv.set_sensitive(true);
    hv
}

fn cloud_header_timeout_secs() -> u64 {
    std::env::var("MODESTY_CLOUD_HEADER_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(15, 300))
        .unwrap_or(90)
}

fn cloud_sse_stall_secs() -> u64 {
    std::env::var("MODESTY_CLOUD_SSE_STALL_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(15, 300))
        .unwrap_or(90)
}

pub struct BasaltClient {
    config: LlmClientConfig,
    http: reqwest::Client,
    external_http: reqwest::Client,
    router_keys: Arc<std::sync::RwLock<RouterApiKeys>>,
    local_api_key: Arc<std::sync::RwLock<Option<String>>>,
    transport_override: Arc<std::sync::RwLock<Option<Arc<dyn LlmTransport>>>>,
    cloud_sse_stall_ms: Arc<AtomicU64>,
    status_url: String,
    models_url: String,
    chat_url: String,
    status_cache: std::sync::Mutex<Option<(Instant, BasaltStatus)>>,
}

impl Clone for BasaltClient {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            http: self.http.clone(),
            external_http: self.external_http.clone(),
            router_keys: self.router_keys.clone(),
            local_api_key: self.local_api_key.clone(),
            transport_override: self.transport_override.clone(),
            cloud_sse_stall_ms: self.cloud_sse_stall_ms.clone(),
            status_url: self.status_url.clone(),
            models_url: self.models_url.clone(),
            chat_url: self.chat_url.clone(),
            status_cache: std::sync::Mutex::new(None),
        }
    }
}

impl BasaltClient {
    pub fn new(config: impl Into<LlmClientConfig>) -> Self {
        let config = config.into();
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(token) = config.load_kernel_token() {
            if let Ok(mut v) = reqwest::header::HeaderValue::from_str(&token) {
                v.set_sensitive(true);
                headers.insert("X-Basalt-Kernel-Token", v);
            }
        }
        // Never send an unresolved `secret://...` vault handle verbatim as a raw bearer token.
        let initial_local_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty() && !k.starts_with("secret://"))
            .map(ToString::to_string);
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&config.tir_mode) {
            headers.insert("X-Basalt-TIR", v);
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&config.cwd) {
            headers.insert("X-Basalt-Cwd", v);
        }
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16)
            .default_headers(headers)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let external_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let base = config.base_url.trim_end_matches('/');
        Self {
            status_url: format!("{base}/status"),
            models_url: format!("{base}/models"),
            chat_url: format!("{base}/chat/completions"),
            config,
            http,
            external_http,
            router_keys: Arc::new(std::sync::RwLock::new(RouterApiKeys::default())),
            local_api_key: Arc::new(std::sync::RwLock::new(initial_local_key)),
            transport_override: Arc::new(std::sync::RwLock::new(None)),
            cloud_sse_stall_ms: Arc::new(AtomicU64::new(cloud_sse_stall_secs() * 1000)),
            status_cache: std::sync::Mutex::new(None),
        }
    }

    /// Construct a `BasaltClient` backed by an injected [`LlmTransport`] (e.g. an in-memory double).
    pub fn with_transport(
        config: impl Into<LlmClientConfig>,
        transport: Arc<dyn LlmTransport>,
    ) -> Self {
        let client = Self::new(config);
        client.set_transport_override(Some(transport));
        client
    }

    /// Install or clear an injected [`LlmTransport`] override shared across clones of this client.
    pub fn set_transport_override(&self, transport: Option<Arc<dyn LlmTransport>>) {
        if let Ok(mut guard) = self.transport_override.write() {
            *guard = transport;
        }
    }

    fn active_transport_override(&self) -> Option<Arc<dyn LlmTransport>> {
        self.transport_override.read().ok().and_then(|g| g.clone())
    }

    /// Update the resolved Bearer token for local/gateway requests (never accepts raw `secret://` handles).
    pub fn set_local_api_key(&self, key: Option<String>) {
        let cleaned = key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with("secret://"));
        if let Ok(mut guard) = self.local_api_key.write() {
            *guard = cleaned;
        }
    }

    fn apply_local_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let token = self.local_api_key.read().ok().and_then(|g| g.clone());
        if let Some(tok) = token {
            req.header(reqwest::header::AUTHORIZATION, bearer_auth_header(&tok))
        } else {
            req
        }
    }

    pub fn set_router_keys(&self, keys: RouterApiKeys) {
        if let Ok(mut guard) = self.router_keys.write() {
            *guard = keys;
        }
    }

    pub fn router_status(&self) -> Value {
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let nous_mode = if keys.nous.is_some() {
            "api_key"
        } else if keys.nous_proxy_url.is_some() {
            "portal_proxy"
        } else {
            "unconfigured"
        };
        json!({
            "local": true,
            "nous": keys.has_nous(),
            "nous_mode": nous_mode,
            "openrouter": keys.openrouter.is_some(),
            "gemini": keys.gemini.is_some(),
        })
    }

    /// Validates whether a requested model route has credentials configured.
    pub fn validate_model_route(&self, model: &str) -> std::result::Result<(), String> {
        let lower = model.trim().to_ascii_lowercase();
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        if lower.starts_with("openrouter/") && keys.openrouter.is_none() {
            return Err("OpenRouter API key not configured. Add secret 'openrouter' under scope 'routers' in Vault (or set OPENROUTER_API_KEY).".to_string());
        }
        if lower.starts_with("nous/") && !keys.has_nous() {
            return Err("Nous Portal / API not configured. Start hermes-nous-proxy (NOUS_PROXY_URL) or add secret 'nous' under scope 'routers' in Vault.".to_string());
        }
        if lower.starts_with("gemini/") && keys.gemini.is_none() {
            return Err("Google Gemini API key not configured. Add secret 'gemini' under scope 'routers' in Vault (or set GEMINI_API_KEY).".to_string());
        }
        Ok(())
    }

    /// Resolve the capability & adaptation profile for `model` under this client's `tir_mode`.
    pub fn model_profile(&self, model: &str) -> ModelProfile {
        tool_adapt::ModelProfile::from_model_and_tir_mode(model, &self.config.tir_mode)
    }

    /// Override the cloud SSE payload-idle stall timeout (primarily for tests).
    pub fn set_cloud_sse_stall_timeout(&self, timeout: Duration) {
        let ms = timeout.as_millis().clamp(50, 300_000) as u64;
        self.cloud_sse_stall_ms.store(ms, Ordering::Relaxed);
    }

    /// Cheaply clone the HTTP client + endpoints for concurrent subagent workers.
    pub fn clone_handle(&self) -> Self {
        Self {
            config: self.config.clone(),
            http: self.http.clone(),
            external_http: self.external_http.clone(),
            router_keys: Arc::clone(&self.router_keys),
            local_api_key: Arc::clone(&self.local_api_key),
            transport_override: Arc::clone(&self.transport_override),
            cloud_sse_stall_ms: Arc::clone(&self.cloud_sse_stall_ms),
            status_url: self.status_url.clone(),
            models_url: self.models_url.clone(),
            chat_url: self.chat_url.clone(),
            status_cache: std::sync::Mutex::new(None),
        }
    }

    pub async fn fetch_models(&self, fallback_model: &str) -> Vec<ModelInfo> {
        if let Some(transport) = self.active_transport_override() {
            return transport.fetch_models(fallback_model).await;
        }
        let status = self.fetch_status().await;
        let loaded_id = if status.loaded {
            Some(status.model.as_str())
        } else {
            None
        };
        let mut models = Vec::new();
        if let Ok(resp) = self
            .apply_local_auth(self.http.get(&self.models_url))
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
                        for item in arr {
                            let Some(id) = item.get("id").and_then(|x| x.as_str()) else {
                                continue;
                            };
                            let id = id.trim();
                            if id.is_empty() {
                                continue;
                            }
                            let owned_by = item
                                .get("owned_by")
                                .and_then(|x| x.as_str())
                                .unwrap_or("basalt")
                                .to_string();
                            let max_model_len = item
                                .get("max_model_len")
                                .or_else(|| item.pointer("/meta/n_ctx"))
                                .and_then(|x| x.as_u64());
                            let local_profile = tool_adapt::ModelProfile::from_model_and_tir_mode(
                                id,
                                &self.config.tir_mode,
                            );
                            let note = if local_profile.is_tir {
                                "Local GPU · Basalt TIR v4"
                            } else {
                                "Local GPU · OpenAI-compatible"
                            };
                            models.push(ModelInfo {
                                id: id.to_string(),
                                owned_by,
                                max_model_len,
                                loaded: loaded_id == Some(id),
                                provider: Some("local".to_string()),
                                note: Some(note.to_string()),
                            });
                        }
                    }
                }
            }
        }
        if models.is_empty() && !fallback_model.trim().is_empty() {
            models.push(ModelInfo {
                id: fallback_model.to_string(),
                owned_by: "configured".to_string(),
                max_model_len: (status.ctx > 0).then_some(status.ctx),
                loaded: loaded_id == Some(fallback_model),
                provider: Some("local".to_string()),
                note: Some("Configured gateway model".to_string()),
            });
        }

        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        if let Some((nous_base, nous_token)) = keys.nous_endpoint_and_token() {
            let mut added_live = 0usize;
            let preferred_slugs: &[&str] = &[
                "anthropic/claude-opus-4.7",
                "anthropic/claude-sonnet-4.6",
                "anthropic/claude-sonnet-5.5",
                "anthropic/claude-haiku-5.5",
                "openai/gpt-5.4",
                "openai/gpt-5.4-mini",
                "openai/gpt-5.5-pro",
                "openai/gpt-5.3-codex",
                "google/gemini-4-neon",
                "google/gemini-4-hydrogen",
                "google/gemini-3.8-flash",
                "deepseek/deepseek-v4-pro-0813",
                "deepseek/deepseek-v4-flash",
                "qwen/qwen4-max",
                "z-ai/glm-5.4",
                "moonshotai/kimi-pro-latest",
                "thinkingmachines/inkling-2-mini",
            ];
            let mode_note = if keys.nous.is_some() {
                "Nous API"
            } else {
                "Nous Portal"
            };
            if let Ok(resp) = self
                .external_http
                .get(format!("{nous_base}/models"))
                .header(
                    reqwest::header::AUTHORIZATION,
                    bearer_auth_header(&nous_token),
                )
                .timeout(Duration::from_secs(3))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
                            let mut by_id: std::collections::HashMap<
                                String,
                                (Option<u64>, String),
                            > = std::collections::HashMap::new();
                            let mut fallback_live: Vec<(String, Option<u64>, String)> = Vec::new();
                            for item in arr {
                                let Some(raw_id) = item.get("id").and_then(|x| x.as_str()) else {
                                    continue;
                                };
                                if raw_id.starts_with('~')
                                    || raw_id.contains(":batch")
                                    || raw_id.to_ascii_lowercase().contains("embed")
                                {
                                    continue;
                                }
                                let ctx = item
                                    .get("context_length")
                                    .and_then(|x| x.as_u64())
                                    .or_else(|| item.get("max_model_len").and_then(|x| x.as_u64()));
                                let display = item
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or(raw_id)
                                    .to_string();
                                by_id.insert(raw_id.to_string(), (ctx, display.clone()));
                                if fallback_live.len() < 12 {
                                    fallback_live.push((raw_id.to_string(), ctx, display));
                                }
                            }
                            for slug in preferred_slugs {
                                if let Some((ctx, display)) = by_id.get(*slug) {
                                    let full_id = format!("nous/{slug}");
                                    if !models.iter().any(|m| m.id == full_id) {
                                        models.push(ModelInfo {
                                            id: full_id,
                                            owned_by: "nous".to_string(),
                                            max_model_len: *ctx,
                                            loaded: true,
                                            provider: Some("nous".to_string()),
                                            note: Some(format!("{mode_note} · {display}")),
                                        });
                                        added_live += 1;
                                    }
                                }
                            }
                            if added_live == 0 {
                                for (slug, ctx, display) in fallback_live {
                                    let full_id = format!("nous/{slug}");
                                    if !models.iter().any(|m| m.id == full_id) {
                                        models.push(ModelInfo {
                                            id: full_id,
                                            owned_by: "nous".to_string(),
                                            max_model_len: ctx,
                                            loaded: true,
                                            provider: Some("nous".to_string()),
                                            note: Some(format!("{mode_note} · {display}")),
                                        });
                                        added_live += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if added_live == 0 {
                for (id, ctx, note) in [
                    (
                        "nous/anthropic/claude-sonnet-4.6",
                        200_000u64,
                        "Nous Portal · Claude Sonnet",
                    ),
                    ("nous/openai/gpt-5.4", 200_000u64, "Nous Portal · GPT-5.4"),
                    (
                        "nous/google/gemini-4-neon",
                        1_000_000u64,
                        "Nous Portal · Gemini",
                    ),
                    ("nous/z-ai/glm-5.4", 1_000_000u64, "Nous Portal · GLM 5.4"),
                ] {
                    if !models.iter().any(|m| m.id == id) {
                        models.push(ModelInfo {
                            id: id.to_string(),
                            owned_by: "nous".to_string(),
                            max_model_len: Some(ctx),
                            loaded: true,
                            provider: Some("nous".to_string()),
                            note: Some(note.to_string()),
                        });
                    }
                }
            }
        }

        if keys.openrouter.is_some() {
            for (id, ctx, note) in [
                (
                    "openrouter/anthropic/claude-sonnet-4",
                    200_000u64,
                    "OpenRouter · Coding & craft",
                ),
                (
                    "openrouter/anthropic/claude-opus-4",
                    200_000u64,
                    "OpenRouter · Deepest reasoning",
                ),
                (
                    "openrouter/openai/gpt-4.1",
                    1_000_000u64,
                    "OpenRouter · Broad general",
                ),
                (
                    "openrouter/deepseek/deepseek-r1",
                    128_000u64,
                    "OpenRouter · Open reasoning",
                ),
                (
                    "openrouter/meta-llama/llama-4-maverick",
                    1_000_000u64,
                    "OpenRouter · Fast multimodal",
                ),
            ] {
                if !models.iter().any(|m| m.id == id) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        owned_by: "openrouter".to_string(),
                        max_model_len: Some(ctx),
                        loaded: true,
                        provider: Some("openrouter".to_string()),
                        note: Some(note.to_string()),
                    });
                }
            }
        }

        if keys.gemini.is_some() {
            for (id, ctx, note) in [
                (
                    "gemini/gemini-4-neon",
                    1_000_000u64,
                    "Google Gemini · 4 Neon (direct)",
                ),
                (
                    "gemini/gemini-2.5-pro",
                    1_000_000u64,
                    "Google Gemini · Deep multimodal",
                ),
                (
                    "gemini/gemini-2.5-flash",
                    1_000_000u64,
                    "Google Gemini · Ultra-fast",
                ),
            ] {
                if !models.iter().any(|m| m.id == id) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        owned_by: "gemini".to_string(),
                        max_model_len: Some(ctx),
                        loaded: true,
                        provider: Some("gemini".to_string()),
                        note: Some(note.to_string()),
                    });
                }
            }
        }

        models
    }

    /// Return the most recently cached [`BasaltStatus`] and its age without triggering any
    /// network I/O. Used by proprioception turn prologues so status awareness never blocks a turn.
    pub fn cached_status(&self) -> Option<(Duration, BasaltStatus)> {
        let guard = self.status_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .map(|(ts, st)| (ts.elapsed(), st.clone()))
    }

    pub async fn fetch_status(&self) -> BasaltStatus {
        if let Some(transport) = self.active_transport_override() {
            return transport.fetch_status().await;
        }
        const STATUS_TTL: Duration = Duration::from_millis(1500);
        {
            let guard = self.status_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ts, ref cached)) = *guard {
                if ts.elapsed() < STATUS_TTL {
                    return cached.clone();
                }
            }
        }
        let mut status = BasaltStatus::default();
        match self
            .apply_local_auth(self.http.get(&self.status_url))
            .timeout(Duration::from_secs(10))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                status.reachable = true;
                status.telemetry = true;
                if let Ok(v) = resp.json::<Value>().await {
                    status.loaded = v.get("loaded").and_then(|x| x.as_bool()).unwrap_or(false);
                    status.model = v
                        .get("model")
                        .and_then(|x| x.as_str())
                        .unwrap_or(&self.config.model)
                        .to_string();
                    status.ctx = v
                        .get("cache_max_tokens")
                        .or_else(|| v.get("ctx"))
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0);
                    status.vram_used_mib = v
                        .pointer("/machine/gpu/used_mib")
                        .or_else(|| v.get("vram_used_mib"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    status.vram_total_mib = v
                        .pointer("/machine/gpu/total_mib")
                        .or_else(|| v.get("vram_total_mib"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                    status.temp_c = v
                        .pointer("/machine/gpu/temp_c")
                        .or_else(|| v.get("temp_c"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                }
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                // No `/status` route (remote front end). Fall back to the models
                // route so a healthy backend is not reported as offline. Kept
                // short: this runs on every status poll after the `/status`
                // request, so a hung `/models` must not double the stall.
                let models_ok = matches!(
                    self.apply_local_auth(self.http.get(&self.models_url))
                        .timeout(Duration::from_secs(3))
                        .send()
                        .await,
                    Ok(r) if r.status().is_success()
                );
                status.reachable = models_ok;
                status.loaded = models_ok;
                if models_ok {
                    status.model = self.config.model.clone();
                }
            }
            _ => {
                status.reachable = false;
            }
        }
        {
            let mut guard = self.status_cache.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some((Instant::now(), status.clone()));
        }
        status
    }

    /// Fetch the full searchable model catalog (Local GPU + all non-batch/non-embed
    /// live Nous Portal models + OpenRouter / Gemini routes), optionally filtered by `query`.
    pub async fn fetch_catalog_models(
        &self,
        fallback_model: &str,
        query: Option<&str>,
    ) -> Vec<ModelInfo> {
        let mut models = self.fetch_models(fallback_model).await;
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        if let Some((nous_base, nous_token)) = keys.nous_endpoint_and_token() {
            let mode_note = if keys.nous.is_some() {
                "Nous API"
            } else {
                "Nous Portal"
            };
            if let Ok(resp) = self
                .external_http
                .get(format!("{nous_base}/models"))
                .header(
                    reqwest::header::AUTHORIZATION,
                    bearer_auth_header(&nous_token),
                )
                .timeout(Duration::from_secs(4))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
                            let mut existing: std::collections::HashSet<String> =
                                models.iter().map(|m| m.id.clone()).collect();
                            for item in arr {
                                let Some(raw_id) = item.get("id").and_then(|x| x.as_str()) else {
                                    continue;
                                };
                                if raw_id.starts_with('~')
                                    || raw_id.contains(":batch")
                                    || raw_id.to_ascii_lowercase().contains("embed")
                                {
                                    continue;
                                }
                                let full_id = format!("nous/{raw_id}");
                                if !existing.insert(full_id.clone()) {
                                    continue;
                                }
                                let ctx = item
                                    .get("context_length")
                                    .and_then(|x| x.as_u64())
                                    .or_else(|| item.get("max_model_len").and_then(|x| x.as_u64()));
                                let display =
                                    item.get("name").and_then(|x| x.as_str()).unwrap_or(raw_id);
                                models.push(ModelInfo {
                                    id: full_id,
                                    owned_by: "nous".to_string(),
                                    max_model_len: ctx,
                                    loaded: true,
                                    provider: Some("nous".to_string()),
                                    note: Some(format!("{mode_note} · {display}")),
                                });
                            }
                        }
                    }
                }
            }
        }

        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let ql = q.to_ascii_lowercase();
            let tokens: Vec<&str> = ql.split_whitespace().collect();
            models.retain(|m| {
                let hay = format!(
                    "{} {} {}",
                    m.id.to_ascii_lowercase(),
                    m.note.as_deref().unwrap_or("").to_ascii_lowercase(),
                    m.provider.as_deref().unwrap_or("").to_ascii_lowercase()
                );
                tokens.iter().all(|t| hay.contains(t))
            });
            models.truncate(120);
        }
        models
    }

    pub async fn stream_chat(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        self.stream_chat_with(
            &self.config.model,
            self.config.thinking_level,
            messages,
            tools,
            tx,
        )
        .await
    }

    pub async fn stream_chat_with(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        self.stream_chat_with_options(
            model,
            thinking_level,
            messages,
            tools,
            &BasaltRequestOptions::default(),
            tx,
        )
        .await
    }

    pub async fn stream_chat_with_options(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        opts: &BasaltRequestOptions,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        if let Some(transport) = self.active_transport_override() {
            return transport
                .stream_chat_with_options(model, thinking_level, messages, tools, opts, tx)
                .await;
        }
        let t_start = Instant::now();
        let trimmed_model = model.trim();
        let profile =
            tool_adapt::ModelProfile::from_model_and_tir_mode(trimmed_model, &self.config.tir_mode);
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        let (provider_label, resp) = match profile.provider {
            ProviderKind::OpenRouter => {
                let Some(api_key) = keys.openrouter.as_deref() else {
                    let err = LlmError::MissingCredentials {
                        provider: "openrouter".to_string(),
                        detail: "OpenRouter API key not configured. Add secret 'openrouter' under scope 'routers' in Vault (or set OPENROUTER_API_KEY).".to_string(),
                    };
                    let _ = tx.send(StreamEvent::Error {
                        message: err.to_string(),
                    });
                    return Err(err.into());
                };
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    &profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let cloud_hdr_secs = cloud_header_timeout_secs();
                let r = match tokio::time::timeout(
                    Duration::from_secs(cloud_hdr_secs),
                    self.external_http
                        .post("https://openrouter.ai/api/v1/chat/completions")
                        .header(reqwest::header::AUTHORIZATION, bearer_auth_header(api_key))
                        .header("HTTP-Referer", "https://github.com/lEWFkRAD/modesty")
                        .header("X-Title", "Modesty")
                        .json(&body)
                        .send(),
                )
                .await
                {
                    Ok(Ok(res)) => res,
                    Ok(Err(e)) => {
                        return Err(LlmError::Transport {
                            provider: "openrouter".to_string(),
                            message: e.to_string(),
                        }
                        .into());
                    }
                    Err(_) => {
                        return Err(LlmError::Timeout {
                            provider: "openrouter".to_string(),
                            secs: cloud_hdr_secs,
                        }
                        .into());
                    }
                };
                ("openrouter", r)
            }
            ProviderKind::Nous => {
                let Some((nous_base, nous_token)) = keys.nous_endpoint_and_token() else {
                    let err = LlmError::MissingCredentials {
                        provider: "nous".to_string(),
                        detail: "Nous Portal / API not configured. Start hermes-nous-proxy (NOUS_PROXY_URL) or add secret 'nous' under scope 'routers' in Vault.".to_string(),
                    };
                    let _ = tx.send(StreamEvent::Error {
                        message: err.to_string(),
                    });
                    return Err(err.into());
                };
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    &profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let cloud_hdr_secs = cloud_header_timeout_secs();
                let r = match tokio::time::timeout(
                    Duration::from_secs(cloud_hdr_secs),
                    self.external_http
                        .post(format!("{nous_base}/chat/completions"))
                        .header(
                            reqwest::header::AUTHORIZATION,
                            bearer_auth_header(&nous_token),
                        )
                        .json(&body)
                        .send(),
                )
                .await
                {
                    Ok(Ok(res)) => res,
                    Ok(Err(e)) => {
                        return Err(LlmError::Transport {
                            provider: "nous portal/api".to_string(),
                            message: e.to_string(),
                        }
                        .into());
                    }
                    Err(_) => {
                        return Err(LlmError::Timeout {
                            provider: "nous portal/api".to_string(),
                            secs: cloud_hdr_secs,
                        }
                        .into());
                    }
                };
                ("nous", r)
            }
            ProviderKind::Gemini => {
                let Some(api_key) = keys.gemini.as_deref() else {
                    let err = LlmError::MissingCredentials {
                        provider: "gemini".to_string(),
                        detail: "Google Gemini API key not configured. Add secret 'gemini' under scope 'routers' in Vault (or set GEMINI_API_KEY).".to_string(),
                    };
                    let _ = tx.send(StreamEvent::Error {
                        message: err.to_string(),
                    });
                    return Err(err.into());
                };
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    &profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let cloud_hdr_secs = cloud_header_timeout_secs();
                let r = match tokio::time::timeout(
                    Duration::from_secs(cloud_hdr_secs),
                    self.external_http
                        .post(
                            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
                        )
                        .header(
                            reqwest::header::AUTHORIZATION,
                            // MOD-50 section 5: Bearer header only (never ?key= in the URL),
                            // marked sensitive so it never appears in debug traces.
                            bearer_auth_header(api_key),
                        )
                        .json(&body)
                        .send(),
                )
                .await
                {
                    Ok(Ok(res)) => res,
                    Ok(Err(e)) => {
                        return Err(LlmError::Transport {
                            provider: "gemini".to_string(),
                            message: e.to_string(),
                        }
                        .into());
                    }
                    Err(_) => {
                        return Err(LlmError::Timeout {
                            provider: "gemini".to_string(),
                            secs: cloud_hdr_secs,
                        }
                        .into());
                    }
                };
                ("gemini", r)
            }
            ProviderKind::LocalOpenAi => {
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    &profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let mut req = self
                    .apply_local_auth(self.http.post(&self.chat_url))
                    .header("X-Basalt-TIR", "off")
                    .json(&body);
                if let Some(scope) = opts
                    .scope
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req.header("X-Basalt-Scope", scope);
                }
                if let Some(sid) = opts
                    .session_header
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req.header("X-Basalt-Session", sid);
                }
    // Strip `<think>` blocks out of the assistant's persisted/final text on local models when
    // the model slipped reasoning tags into `content` instead of `reasoning_content`? Leave
    // prose untouched; only prevent local timeout errors from prematurely pushing a UI error
    // banner before `turn_loop` retries transient timeouts.
                let r = match tokio::time::timeout(Duration::from_secs(240), req.send()).await {
                    Ok(Ok(res)) => res,
                    Ok(Err(e)) => {
                        return Err(LlmError::Transport {
                            provider: "local openai".to_string(),
                            message: e.to_string(),
                        }
                        .into());
                    }
                    Err(_) => {
                        return Err(LlmError::Timeout {
                            provider: "local openai".to_string(),
                            secs: 240,
                        }
                        .into());
                    }
                };
                ("local-openai", r)
            }
            ProviderKind::BasaltTir => {
                let eff_max_tokens = opts
                    .max_tokens_override
                    .or_else(|| (self.config.max_tokens > 0).then_some(self.config.max_tokens));
                let is_qwen_model = trimmed_model.to_ascii_lowercase().contains("qwen");
                let eff_temp = opts.temperature.or_else(|| is_qwen_model.then_some(0.7));
                // MOD-50 Correction 6 + MOD-76: strip Gemini `extra_content`/`thought_signature`
                // and harness-only `tir_hops` metadata before replaying to Barbatos.
                let wire_messages = tool_adapt::strip_extra_content_for_replay(messages);
                let payload = ChatCompletionPayload {
                    model: trimmed_model,
                    messages: &wire_messages,
                    tools,
                    stream: true,
                    stream_options: StreamOptionsPayload {
                        include_usage: true,
                    },
                    max_tokens: eff_max_tokens,
                    temperature: eff_temp,
                    top_p: is_qwen_model.then_some(0.95),
                    top_k: is_qwen_model.then_some(20),
                    min_p: is_qwen_model.then_some(0.0),
                    presence_penalty: (is_qwen_model && eff_temp.unwrap_or(0.0) > 0.0)
                        .then_some(1.0),
                    reasoning_effort: Some(thinking_level.reasoning_effort()),
                    reasoning_budget: thinking_level.reasoning_budget_flag(),
                    reasoning_budget_tokens: thinking_level
                        .budget_tokens(self.config.reasoning_budget_tokens),
                };
                let mut req = self
                    .apply_local_auth(self.http.post(&self.chat_url))
                    .json(&payload);
                if opts.disable_tir {
                    req = req.header("X-Basalt-Tir", "off");
                }
                if let Some(scope) = opts
                    .scope
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req.header("X-Basalt-Scope", scope);
                }
                if let Some(sid) = opts
                    .session_header
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req.header("X-Basalt-Session", sid);
                }
                if let Some(ov) = opts
                    .kiln_overlay
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req
                        .header("X-Kiln-Overlay", ov)
                        .header("X-Barbatos-Overlay", ov);
                }
                if let Some(lm) = opts
                    .kiln_loop_mode
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req
                        .header("X-Kiln-Loop-Mode", lm)
                        .header("X-Barbatos-Loop-Mode", lm);
                }
                if let Some(pr) = opts
                    .kiln_priority
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req
                        .header("X-Kiln-Priority", pr)
                        .header("X-Barbatos-Priority", pr);
                }
                if let Some(tp) = opts
                    .kiln_tir_policy
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    req = req
                        .header("X-Kiln-Tir-Policy", tp)
                        .header("X-Barbatos-Tir-Policy", tp);
                }
                let r = match tokio::time::timeout(Duration::from_secs(240), req.send()).await {
                    Ok(Ok(res)) => res,
                    Ok(Err(e)) => {
                        return Err(LlmError::Transport {
                            provider: "basalt/kiln".to_string(),
                            message: e.to_string(),
                        }
                        .into());
                    }
                    Err(_) => {
                        return Err(LlmError::Timeout {
                            provider: "basalt/kiln".to_string(),
                            secs: 240,
                        }
                        .into());
                    }
                };
                ("basalt", r)
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            let full_trimmed = err_body.trim();
            let snippet = full_trimmed.chars().take(280).collect::<String>();
            let err = if crate::error::is_context_overflow_text(full_trimmed) {
                LlmError::ContextOverflow {
                    provider: provider_label.to_string(),
                    status: status.as_u16(),
                    body: snippet,
                }
            } else {
                LlmError::classify_http_status(provider_label, status.as_u16(), snippet)
            };
            // Do not emit premature StreamEvent::Error for transient retryable statuses
            // (408/429/500/502/503/504/520/522/524/529); turn_loop retries them automatically
            // and gateways emit StreamEvent::Error if the turn ultimately fails.
            if !err.is_retryable_transient() {
                let _ = tx.send(StreamEvent::Error {
                    message: err.to_string(),
                });
            }
            return Err(err.into());
        }

        let mut stream = resp.bytes_stream();
        let mut parser = TirEventParser::new();
        let mut reasoning = String::new();
        let mut content = String::new();
        let mut tir_hops: Vec<TirHopRecord> = Vec::new();
        let mut kv_rollbacks = 0u32;
        let mut kv_tokens_reclaimed = 0u64;
        let mut kv_folds = 0u32;
        let mut kv_tokens_saved = 0u64;
        let mut prompt_tokens = 0u64;
        let mut completion_tokens = 0u64;
        let mut cached_prompt_tokens = 0u64;
        let mut reasoning_tokens = 0u64;
        let mut kiln_loop_passes = 0u64;
        let mut kiln_overlay_id: Option<u32> = None;
        let mut kiln_loop_mode: Option<String> = None;
        let mut finish_reason: Option<String> = None;
        let mut tc_acc: std::collections::BTreeMap<usize, ToolCall> =
            std::collections::BTreeMap::new();
        // Text-channel tool extraction & stream-time `<tool_call>` gating are only enabled on
        // local engines so cloud structured-tool models never lose prose containing `<tool_call>`.
        let allow_text_tool_calls = matches!(
            profile.provider,
            tool_adapt::ProviderKind::BasaltTir | tool_adapt::ProviderKind::LocalOpenAi
        );
        let mut content_gate = tool_adapt::ContentGate::new();
        let mut tc_last_progress: std::collections::BTreeMap<usize, usize> =
            std::collections::BTreeMap::new();
        let mut tc_last_preview: std::collections::BTreeMap<usize, usize> =
            std::collections::BTreeMap::new();
        let mut t_first_tok: Option<Instant> = None;
        // Buffer raw bytes across TCP chunks before decoding UTF-8 lines so split multi-byte
        // UTF-8 sequences (em-dashes, emoji, CJK) are never corrupted with U+FFFD.
        const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;
        const SSE_CHUNK_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
        // Cloud proxies (Nous Portal / OpenRouter) periodically drip `: OPENROUTER PROCESSING`
        // SSE comments even when the upstream model backend has stalled. Track actual `data:`
        // payload progress separately so comment-only loops cannot defeat the idle timeout.
        let payload_idle_timeout = if profile.is_cloud {
            Duration::from_millis(self.cloud_sse_stall_ms.load(Ordering::Relaxed).max(50))
        } else {
            SSE_CHUNK_IDLE_TIMEOUT
        };
        let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut last_content_loop_check = 0usize;
        let mut last_reasoning_loop_check = 0usize;
        let mut inline_stream_err: Option<LlmError> = None;

        // Return flags: (stop_stream, saw_payload)
        let mut process_line = |raw_line_bytes: &[u8]| -> (bool, bool) {
            let line_cow = String::from_utf8_lossy(raw_line_bytes);
            let line = line_cow.trim();
            let Some(rest) = line.strip_prefix("data:") else {
                return (false, false);
            };
            let data = rest.trim();
            if data.is_empty() {
                return (false, false);
            }
            if data == "[DONE]" {
                // Terminate the SSE loop immediately so proxies that keep the HTTP body open
                // after `[DONE]` cannot trigger a spurious StreamStalled timeout.
                return (true, true);
            }
            if let Ok(parsed) = serde_json::from_str::<SseChunk<'_>>(data) {
                if let Some(err_val) = parsed.error {
                    let status_code = err_val
                        .get("code")
                        .and_then(|v| v.as_u64())
                        .and_then(|c| u16::try_from(c).ok())
                        .unwrap_or(502);
                    let raw_msg = err_val
                        .get("message")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| err_val.to_string());
                    let snippet: String = raw_msg.trim().chars().take(280).collect();
                    let classified = if crate::error::is_context_overflow_text(&raw_msg) {
                        LlmError::ContextOverflow {
                            provider: provider_label.to_string(),
                            status: status_code,
                            body: snippet,
                        }
                    } else {
                        LlmError::classify_http_status(provider_label, status_code, snippet)
                    };
                    inline_stream_err = Some(classified);
                    return (true, true);
                }
            if let Some(u) = parsed.usage {
                if let Some(pt) = u.prompt_tokens {
                    prompt_tokens = pt;
                }
                if let Some(ct) = u.completion_tokens {
                    completion_tokens = ct;
                }
                if let Some(cached) = u
                    .prompt_tokens_details
                    .and_then(|d| d.cached_tokens)
                    .or(u.cached_prompt_tokens)
                    .or(u.cache_read_input_tokens)
                {
                    cached_prompt_tokens = cached;
                }
                if let Some(rtok) = u
                    .completion_tokens_details
                    .and_then(|d| d.reasoning_tokens)
                    .or(u.reasoning_tokens)
                {
                    reasoning_tokens = rtok;
                } else if let Some(tt) = u.total_tokens {
                    // MOD-50 section 7: when Gemini omits itemized reasoning_tokens,
                    // fall back to total_tokens minus the itemized prompt/completion counts.
                    // Only apply when `tt > pt + ct` and guard against double-counting if
                    // `completion_tokens` already included reasoning tokens.
                    let cur_pt = u.prompt_tokens.unwrap_or(prompt_tokens);
                    let cur_ct = u.completion_tokens.unwrap_or(completion_tokens);
                    if cur_pt > 0 && tt > cur_pt.saturating_add(cur_ct) {
                        reasoning_tokens = tt.saturating_sub(cur_pt.saturating_add(cur_ct));
                    }
                }
                if let Some(lp) = u.kiln_loop_passes {
                    kiln_loop_passes = lp;
                }
                if let Some(ov) = u.kiln_overlay_id {
                    kiln_overlay_id = Some(ov);
                }
                if let Some(lm) = u.kiln_loop_mode {
                    kiln_loop_mode = Some(lm);
                }
            }
                if let Some(choice) = parsed.choices.and_then(|mut c| {
                    if c.is_empty() {
                        None
                    } else {
                        Some(c.swap_remove(0))
                    }
                }) {
                    if let Some(fr) = choice.finish_reason {
                        if !fr.is_empty() {
                            finish_reason = Some(fr.into_owned());
                        }
                    }
                    if let Some(d) = choice.delta {
                        if let Some(r) = d
                            .reasoning_content
                            .filter(|s| !s.is_empty())
                            .or_else(|| d.reasoning.filter(|s| !s.is_empty()))
                        {
                            if !r.is_empty() {
                                if t_first_tok.is_none() {
                                    t_first_tok = Some(Instant::now());
                                }
                                reasoning.push_str(&r);
                                for ev in parser.feed_reasoning(&r) {
                                    self.dispatch_parsed(
                                        ev,
                                        &tx,
                                        &mut tir_hops,
                                        &mut kv_rollbacks,
                                        &mut kv_tokens_reclaimed,
                                        &mut kv_folds,
                                        &mut kv_tokens_saved,
                                    );
                                }
                                let _ = tx.send(StreamEvent::ReasoningDelta {
                                    text: r.into_owned(),
                                });
                            }
                        }
                        if let Some(c) = d.content {
                            if !c.is_empty() {
                                if t_first_tok.is_none() {
                                    t_first_tok = Some(Instant::now());
                                }
                                content.push_str(&c);
                                if allow_text_tool_calls {
                                    let fwd = content_gate.next_forward(&content);
                                    if !fwd.is_empty() {
                                        let _ = tx.send(StreamEvent::ContentDelta {
                                            text: fwd.to_string(),
                                        });
                                    }
                                } else {
                                    let _ = tx.send(StreamEvent::ContentDelta {
                                        text: c.into_owned(),
                                    });
                                }
                            }
                        }
                        if let Some(arr) = d.tool_calls {
                            for (fallback_idx, item) in arr.into_iter().enumerate() {
                                let (idx, name_just_arrived, args_len, entry_name, entry_args_opt) =
                                    accumulate_tool_call_delta(&mut tc_acc, fallback_idx, item);
                                if name_just_arrived {
                                    tc_last_progress.insert(idx, 0);
                                    tc_last_preview.insert(idx, 0);
                                    let _ = tx.send(StreamEvent::ToolCallProgress {
                                        tool: entry_name.clone(),
                                        bytes: 0,
                                        preview_path: None,
                                        preview_html: None,
                                    });
                                }
                                if let Some(entry_args) = entry_args_opt {
                                    let last = *tc_last_progress.get(&idx).unwrap_or(&0);
                                    if !entry_name.is_empty()
                                        && args_len.saturating_sub(last) >= 256
                                    {
                                        tc_last_progress.insert(idx, args_len);
                                        let last_pv = *tc_last_preview.get(&idx).unwrap_or(&0);
                                        let (preview_path, preview_html) = if last_pv == 0
                                            || args_len.saturating_sub(last_pv) >= 512
                                        {
                                            if let Some((pp, html)) =
                                                extract_live_html_draft(&entry_name, &entry_args)
                                            {
                                                tc_last_preview.insert(idx, args_len);
                                                (pp, Some(html))
                                            } else {
                                                (None, None)
                                            }
                                        } else {
                                            (None, None)
                                        };
                                        let _ = tx.send(StreamEvent::ToolCallProgress {
                                            tool: entry_name,
                                            bytes: args_len,
                                            preview_path,
                                            preview_html,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if content.len().saturating_sub(last_content_loop_check) >= 128 {
                last_content_loop_check = content.len();
                if let Some(trim_to) = detect_stream_repetition_loop(&content) {
                    content.truncate(trim_to);
                    finish_reason = Some("loop_guard".to_string());
                    let _ = tx.send(StreamEvent::ReasoningDelta {
                        text:
                            "\n[Harness: detected repetitive output loop — aborted stream early]\n"
                                .to_string(),
                    });
                    return (true, true);
                }
            }
            if reasoning.len().saturating_sub(last_reasoning_loop_check) >= 256 {
                last_reasoning_loop_check = reasoning.len();
                if let Some(trim_to) = detect_stream_repetition_loop(&reasoning) {
                    reasoning.truncate(trim_to);
                    finish_reason = Some("loop_guard".to_string());
                    let _ = tx.send(StreamEvent::ReasoningDelta {
                        text: "\n[Harness: detected repetitive reasoning loop — aborted stream early]\n".to_string(),
                    });
                    return (true, true);
                }
            }
            (false, true)
        };

        let mut stream_loop_aborted = false;
        let mut last_payload_at = Instant::now();
        loop {
            let remaining_payload = payload_idle_timeout
                .checked_sub(last_payload_at.elapsed())
                .unwrap_or(Duration::ZERO);
            if remaining_payload.is_zero() {
                return Err(LlmError::StreamStalled {
                    provider: provider_label.to_string(),
                    secs: payload_idle_timeout.as_secs(),
                }
                .into());
            }
            let step_timeout = SSE_CHUNK_IDLE_TIMEOUT.min(remaining_payload);
            let next_chunk = match tokio::time::timeout(step_timeout, stream.next()).await {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(Some(Err(e))) => {
                    return Err(LlmError::Transport {
                        provider: provider_label.to_string(),
                        message: e.to_string(),
                    }
                    .into());
                }
                Ok(None) => break,
                Err(_) => {
                    return Err(LlmError::StreamStalled {
                        provider: provider_label.to_string(),
                        secs: payload_idle_timeout.as_secs(),
                    }
                    .into());
                }
            };
            if raw_buf.len().saturating_add(next_chunk.len()) > MAX_SSE_LINE_BYTES {
                return Err(anyhow::anyhow!(
                    "inference SSE line buffer exceeded {} byte cap",
                    MAX_SSE_LINE_BYTES
                ));
            }
            raw_buf.extend_from_slice(&next_chunk);
            let mut start = 0usize;
            while let Some(rel) = raw_buf[start..].iter().position(|&b| b == b'\n') {
                let (aborted, saw_payload) = process_line(&raw_buf[start..start + rel]);
                if saw_payload {
                    last_payload_at = Instant::now();
                }
                if aborted {
                    stream_loop_aborted = true;
                    break;
                }
                start += rel + 1;
            }
            if start > 0 {
                raw_buf.drain(..start);
            }
            if stream_loop_aborted {
                break;
            }
        }
        if !stream_loop_aborted && !raw_buf.is_empty() {
            let _ = process_line(&raw_buf);
            raw_buf.clear();
        }
        if let Some(err) = inline_stream_err {
            if !err.is_retryable_transient() {
                let _ = tx.send(StreamEvent::Error {
                    message: err.to_string(),
                });
            }
            return Err(err.into());
        }

        for ev in parser.flush() {
            self.dispatch_parsed(
                ev,
                &tx,
                &mut tir_hops,
                &mut kv_rollbacks,
                &mut kv_tokens_reclaimed,
                &mut kv_folds,
                &mut kv_tokens_saved,
            );
        }

        let tool_calls: Vec<ToolCall> = tc_acc
            .into_values()
            .filter(|tc| !tc.name.is_empty())
            .map(|mut tc| {
                if tc.id.trim().is_empty() {
                    tc.id = format!("call_{}", &Uuid::new_v4().simple().to_string()[..12]);
                }
                tc.arguments = tool_adapt::normalize_arguments_string(&tc.arguments);
                tc
            })
            .collect();

        // Text-call extraction runs on EVERY local turn, not only when no
        // structured calls arrived: mixed turns (a structured call plus
        // Hermes-style text calls in content) otherwise kept the raw
        // `<tool_call>` markup in the stored message and flushed it to
        // clients at gate-flush time (leak recurred 2026-12-09, session
        // 677de525 msg 37242). The merge strips the markup from the prose
        // and appends the extracted calls, deduped against structured ones.
        let (content, tool_calls) = if allow_text_tool_calls {
            let (cleaned, merged) =
                tool_adapt::merge_extracted_text_tool_calls(&content, tool_calls);
            let merged: Vec<ToolCall> = merged
                .into_iter()
                .map(|mut tc| {
                    if tc.id.trim().is_empty() {
                        tc.id = format!("call_{}", &Uuid::new_v4().simple().to_string()[..12]);
                    }
                    tc.arguments = tool_adapt::normalize_arguments_string(&tc.arguments);
                    tc
                })
                .collect();
            (cleaned, merged)
        } else {
            (content, tool_calls)
        };

        // Stream-gate flush: release any withheld tail in `content` (both when no tool calls
        // were extracted AND when cleaned post-extraction prose extends past what was streamed)
        // so the live view always matches the stored transcript.
        if allow_text_tool_calls && content_gate.has_pending(&content) {
            let withheld = content_gate.withheld(&content);
            if !withheld.is_empty() {
                let _ = tx.send(StreamEvent::ContentDelta {
                    text: withheld.to_string(),
                });
            }
        }
        // Measure decode throughput over actual generation duration (excluding TCP/TLS/prefill TTFT).
        let decode_elapsed_s = t_first_tok
            .map(|t0| t0.elapsed().as_secs_f64())
            .unwrap_or_else(|| t_start.elapsed().as_secs_f64())
            .max(0.001);
        let decode_tok_s = if completion_tokens > 0 {
            completion_tokens as f64 / decode_elapsed_s
        } else {
            0.0
        };

        let final_reasoning_tokens = if reasoning_tokens > 0 {
            reasoning_tokens
        } else if !reasoning.is_empty() {
            (reasoning.len() as u64).div_ceil(4)
        } else {
            0
        };

        Ok(TurnCompletion {
            content,
            reasoning,
            tool_calls,
            prompt_tokens,
            completion_tokens,
            cached_prompt_tokens,
            reasoning_tokens: final_reasoning_tokens,
            decode_tok_s,
            decode_elapsed_s,
            tir_hops,
            kv_rollbacks,
            kv_tokens_reclaimed,
            kv_folds,
            kv_tokens_saved,
            kiln_loop_passes,
            kiln_overlay_id,
            kiln_loop_mode,
            finish_reason,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_parsed(
        &self,
        ev: StreamEvent,
        tx: &UnboundedSender<StreamEvent>,
        tir_hops: &mut Vec<TirHopRecord>,
        kv_rollbacks: &mut u32,
        kv_tokens_reclaimed: &mut u64,
        kv_folds: &mut u32,
        kv_tokens_saved: &mut u64,
    ) {
        match &ev {
            StreamEvent::TirHop {
                tool,
                summary,
                output_preview,
                latency_ms,
                ok,
                batch_id,
                batch_index,
                call_id,
                execution_mode,
                batch_wall_ms,
            } => {
                tir_hops.push(TirHopRecord {
                    tool: tool.clone(),
                    summary: summary.clone(),
                    latency_ms: *latency_ms,
                    ok: *ok,
                    batch_id: batch_id.clone(),
                    batch_index: *batch_index,
                    call_id: call_id.clone(),
                    execution_mode: execution_mode.clone(),
                    batch_wall_ms: *batch_wall_ms,
                    output_preview: if output_preview.is_empty() {
                        None
                    } else {
                        Some(output_preview.clone())
                    },
                });
            }
            StreamEvent::KvRollback {
                tokens_reclaimed, ..
            } => {
                *kv_rollbacks += 1;
                *kv_tokens_reclaimed += tokens_reclaimed;
            }
            StreamEvent::KvFold {
                hops_compressed: _,
                tokens_saved,
            } => {
                *kv_folds += 1;
                *kv_tokens_saved += tokens_saved;
            }
            _ => {}
        }
        let _ = tx.send(ev);
    }

    #[cfg(test)]
    pub(crate) fn build_gemini_request_body(
        &self,
        remote_model: &str,
        profile: &ModelProfile,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        opts: &BasaltRequestOptions,
    ) -> Value {
        let full = format!("gemini/{remote_model}");
        crate::request::build_openai_body(
            &self.config,
            &full,
            profile,
            thinking_level,
            messages,
            tools,
            opts,
        )
    }
}

impl LlmTransport for BasaltClient {
    fn stream_chat_with_options<'a>(
        &'a self,
        model: &'a str,
        thinking_level: ThinkingLevel,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        opts: &'a BasaltRequestOptions,
        tx: UnboundedSender<StreamEvent>,
    ) -> BoxFuture<'a, Result<TurnCompletion>> {
        Box::pin(async move {
            BasaltClient::stream_chat_with_options(
                self,
                model,
                thinking_level,
                messages,
                tools,
                opts,
                tx,
            )
            .await
        })
    }

    fn fetch_models<'a>(&'a self, fallback_model: &'a str) -> BoxFuture<'a, Vec<ModelInfo>> {
        Box::pin(async move { BasaltClient::fetch_models(self, fallback_model).await })
    }

    fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus> {
        Box::pin(async move { BasaltClient::fetch_status(self).await })
    }

    fn model_profile(&self, model: &str) -> ModelProfile {
        BasaltClient::model_profile(self, model)
    }
}

#[cfg(test)]
mod llm_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn gemini_request_body_omits_qwen_sampling_knobs() {
        let cfg = LlmClientConfig::default();
        let client = BasaltClient::new(cfg.clone());
        // Even if a Gemini route string contains "qwen", Gemini must never emit Qwen sampling knobs.
        let model = "gemini/gemini-2.5-pro-qwen-test";
        let profile = client.model_profile(model);
        let msg = ChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        };
        let body = client.build_gemini_request_body(
            "gemini-2.5-pro-qwen-test",
            &profile,
            ThinkingLevel::Medium,
            &[msg],
            &[],
            &BasaltRequestOptions::default(),
        );
        assert!(body.get("top_p").is_none(), "Gemini body must omit top_p");
        assert!(body.get("top_k").is_none(), "Gemini body must omit top_k");
        assert!(body.get("min_p").is_none(), "Gemini body must omit min_p");
        assert!(
            body.get("presence_penalty").is_none(),
            "Gemini body must omit presence_penalty"
        );
        assert!(
            body.get("temperature").is_none(),
            "Gemini body must omit default Qwen temperature when opts.temperature is None"
        );
    }

    #[test]
    fn bearer_auth_header_is_marked_sensitive() {
        let hv = bearer_auth_header("sk-super-secret-value");
        assert!(hv.is_sensitive());
        assert_eq!(hv.to_str().unwrap(), "Bearer sk-super-secret-value");
    }

    #[tokio::test]
    async fn basalt_client_skips_unresolved_secret_handle_and_uses_resolved_key() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut captured = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                captured.push(String::from_utf8_lossy(&buf[..n]).to_string());
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
            captured
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            api_key: Some("secret://routers/api_key".to_string()),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg.clone());

        // First request: unresolved secret:// handle must NOT be sent as a raw Bearer token.
        let _ = client.fetch_status().await;

        // Second request: resolved key set via set_local_api_key IS sent.
        // Force cache expiry by cloning a fresh handle (which resets status_cache).
        client.set_local_api_key(Some("resolved-bearer-token-123".to_string()));
        let fresh = client.clone_handle();
        let _ = fresh.fetch_status().await;

        let reqs = server.await.unwrap();
        assert!(
            !reqs[0].contains("secret://routers/api_key"),
            "unresolved secret:// handle leaked in request headers: {}",
            reqs[0]
        );
        assert!(
            !reqs[0].to_ascii_lowercase().contains("authorization:"),
            "no authorization header should be sent for unresolved secret:// handle: {}",
            reqs[0]
        );
        assert!(
            reqs[1]
                .to_ascii_lowercase()
                .contains("authorization: bearer resolved-bearer-token-123"),
            "resolved bearer token missing from second request: {}",
            reqs[1]
        );
    }

    #[tokio::test]
    async fn inline_sse_error_returns_typed_llm_error_instead_of_empty_ok() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = concat!(
                "data: {\"error\":{\"code\":502,\"message\":\"upstream provider error\"}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            tir_mode: "off".to_string(),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let msgs = vec![ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }];

        let err = client
            .stream_chat_with_options(
                "local-test",
                ThinkingLevel::Off,
                &msgs,
                &[],
                &BasaltRequestOptions::default(),
                tx,
            )
            .await
            .expect_err("inline SSE error must not succeed as empty TurnCompletion");
        server.await.unwrap();
        assert!(
            crate::error::is_retryable_transient_error(&err),
            "502 inline SSE error should classify as retryable transient: {err}"
        );
    }

    #[tokio::test]
    async fn sse_done_terminates_stream_without_waiting_for_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let _server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"done ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            // Intentionally keep the socket open with no Content-Length/EOF after [DONE].
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{}",
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            tir_mode: "off".to_string(),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let msgs = vec![ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }];

        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            client.stream_chat_with_options(
                "local-test",
                ThinkingLevel::Off,
                &msgs,
                &[],
                &BasaltRequestOptions::default(),
                tx,
            ),
        )
        .await
        .expect("stream must terminate promptly on [DONE]")
        .expect("completion should succeed");
        assert_eq!(comp.content, "done ok");
    }
}
