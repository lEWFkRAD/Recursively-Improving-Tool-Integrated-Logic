//! Modesty gateways: embedded Web UI + Axum HTTP/SSE/Webhook API + Telegram/Discord gateways.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    routing::{delete, get, patch, post},
    Router,
};
use modesty_core::ModestyRuntime;
use tracing::info;

mod attachments;
mod auth;
mod connectors;
mod doc_reader;
mod excel;
mod oauth;
pub mod peers;
pub mod peers_worker;
mod push;
mod routes;
mod telegram;
mod web;

#[cfg(test)]
mod tests;

pub use connectors::resolve_python_binary;
pub use oauth::refresh_expiring_oauth_plugins;
pub use telegram::{
    autostart_configured_gateways, autostart_configured_gateways_with_state, run_discord_gateway,
    run_telegram_gateway,
};

#[allow(unused_imports)]
pub(crate) use attachments::*;
#[allow(unused_imports)]
pub(crate) use auth::*;
#[allow(unused_imports)]
pub(crate) use routes::{artifacts::*, harness::*, preview::*, sites::*, studio::*, updates::*};
#[allow(unused_imports)]
pub(crate) use telegram::*;
#[allow(unused_imports)]
pub(crate) use web::*;

/// Self-contained mobile-first single-page PWA Web UI (zero CDN/build step).
pub const WEB_UI_HTML: &str = include_str!("../assets/web_ui.html");

/// Build the Modesty gateway router.
/// Shared Axum gateway application state owning runtime and per-gateway registries.
#[derive(Clone)]
pub struct AppState {
    pub runtime: Arc<ModestyRuntime>,
    pub peer_workers: Arc<peers_worker::PeerWorkerRegistry>,
}

impl AppState {
    pub fn new(runtime: Arc<ModestyRuntime>) -> Self {
        Self {
            runtime,
            peer_workers: Arc::new(peers_worker::PeerWorkerRegistry::new()),
        }
    }
}

impl axum::extract::FromRef<AppState> for Arc<ModestyRuntime> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.runtime)
    }
}

impl axum::extract::FromRef<AppState> for Arc<peers_worker::PeerWorkerRegistry> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.peer_workers)
    }
}

pub fn build_router(runtime: Arc<ModestyRuntime>) -> Router {
    build_router_with_state(AppState::new(runtime))
}

pub fn build_router_with_state(state: AppState) -> Router {
    let runtime = state.runtime.clone();
    Router::new()
        .route("/", get(root))
        .route("/manifest.webmanifest", get(api_manifest))
        .route("/icon-512.png", get(api_icon_png))
        .route("/icon-dark.png", get(api_icon_dark_png))
        .route("/icon-light.png", get(api_icon_light_png))
        .route("/apple-touch-icon.png", get(api_icon_png))
        .route("/icon.svg", get(api_icon_svg))
        .route("/obsidian-mouse-hologram.js", get(api_obsidian_hologram_js))
        .route("/sw.js", get(api_sw_js))
        .route("/modules/{file}", get(api_static_module))
        .route("/api/health", get(api_health))
        .route("/api/updates/manifest", get(api_updates_manifest))
        .route("/api/updates/check", get(api_updates_check))
        .route(
            "/api/updates/download/{platform}/{version}/{filename}",
            get(api_updates_download),
        )
        .route("/api/updates/publish", post(api_updates_publish))
        .route(
            "/api/updates/upload/{platform}/{version}/{filename}",
            axum::routing::put(api_updates_upload),
        )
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
        .route("/api/senses", get(api_senses))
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
        .route("/api/sites", get(api_sites_list).post(api_sites_create))
        .route("/api/sites/adopt", post(api_sites_adopt))
        .route(
            "/api/sites/{id}",
            get(api_sites_get)
                .patch(api_sites_update)
                .delete(api_sites_delete),
        )
        .route("/api/sites/{id}/start", post(api_sites_start))
        .route("/api/sites/{id}/stop", post(api_sites_stop))
        .route("/api/sites/{id}/restart", post(api_sites_restart))
        .route("/api/sites/{id}/logs", get(api_sites_logs))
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
        .route(
            "/api/peers/{peer_id}",
            patch(peers::api_peers_update).delete(peers::api_peers_delete),
        )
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
        .with_state(state)
}

/// Serve the web UI + API on `bind_addr`.
pub async fn serve_web(runtime: Arc<ModestyRuntime>, bind_addr: &str) -> Result<()> {
    let state = AppState::new(runtime.clone());
    autostart_configured_gateways_with_state(state.clone()).await;
    let sites_boot_rt = runtime.clone();
    tokio::spawn(async move {
        let policy = sites_boot_rt.effects.policy();
        let revived = sites_boot_rt.sites.start_auto_sites(&policy).await;
        // A command site approved once re-runs at every gateway boot. Record
        // each revival in the audit log, with the command being revived, so
        // the persistence is visible rather than silent.
        for (site_id, command) in revived {
            sites_boot_rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_autostart",
                &format!("Auto-started supervised Tailscale site {site_id} at gateway boot"),
                "auto_start",
                true,
                &format!("command={command}"),
            );
        }
    });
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
    let app = build_router_with_state(state);
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    info!("Modesty web UI listening on http://{bind_addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("web server error")?;
    // The server has stopped: terminate supervised site processes so they do
    // not outlive the gateway, keep holding their ports, or get duplicated by
    // the next gateway start.
    runtime.sites.shutdown_all().await;
    Ok(())
}

/// Resolves when the process is asked to stop (Ctrl-C, or SIGTERM e.g. from a
/// systemd restart), so the gateway can shut down in an orderly way instead of
/// dying mid-flight.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
