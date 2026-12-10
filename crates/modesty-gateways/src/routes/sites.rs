//! Tailscale-hosted sites REST API (`/api/sites*`).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use modesty_core::{AdoptSiteRequest, CreateSiteRequest, ModestyRuntime, UpdateSiteRequest};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Deserialize, Default)]
pub(crate) struct DeleteSiteQuery {
    #[serde(default)]
    delete_files: bool,
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct SiteLogsQuery {
    #[serde(default)]
    lines: Option<usize>,
}

pub(crate) async fn api_sites_list(State(rt): State<Arc<ModestyRuntime>>) -> impl IntoResponse {
    let snap = rt.sites.list_snapshot().await;
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "tailscale": snap.tailscale,
            "next_port": snap.next_port,
            "sites": snap.sites,
        })),
    )
}

pub(crate) async fn api_sites_get(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.sites.get_site(&id).await {
        Some(site) => (StatusCode::OK, Json(json!({ "ok": true, "site": site }))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("site '{id}' not found") })),
        ),
    }
}

pub(crate) async fn api_sites_create(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<CreateSiteRequest>,
) -> impl IntoResponse {
    let policy = rt.effects.policy();
    let slug_hint = req.slug.clone();
    match rt.sites.create_or_deploy(req, &policy).await {
        Ok(site) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Deployed Tailscale site {} ({})", site.id, site.url),
                "api",
                true,
                &format!(
                    "kind={} exposure={}",
                    site.kind.as_str(),
                    site.exposure.as_str()
                ),
            );
            (StatusCode::OK, Json(json!({ "ok": true, "site": site })))
        }
        Err(e) => {
            let msg = format!("{e:#}");
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Failed to deploy Tailscale site {slug_hint}"),
                "api",
                false,
                &msg,
            );
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": msg })),
            )
        }
    }
}

pub(crate) async fn api_sites_update(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSiteRequest>,
) -> impl IntoResponse {
    let policy = rt.effects.policy();
    match rt.sites.update_site(&id, req, &policy).await {
        Ok(site) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Updated Tailscale site {}", site.id),
                "api",
                true,
                "",
            );
            (StatusCode::OK, Json(json!({ "ok": true, "site": site })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}

pub(crate) async fn api_sites_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<DeleteSiteQuery>,
) -> impl IntoResponse {
    match rt.sites.remove_site(&id, q.delete_files).await {
        Ok(()) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Removed Tailscale site {id}"),
                "api",
                true,
                &format!("delete_files={}", q.delete_files),
            );
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "removed": id, "delete_files": q.delete_files })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}

pub(crate) async fn api_sites_start(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let policy = rt.effects.policy();
    match rt.sites.start_site(&id, &policy).await {
        Ok(site) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Started Tailscale site {} ({})", site.id, site.url),
                "api",
                true,
                "",
            );
            (StatusCode::OK, Json(json!({ "ok": true, "site": site })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}

pub(crate) async fn api_sites_stop(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match rt.sites.stop_site(&id).await {
        Ok(site) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Stopped Tailscale site {}", site.id),
                "api",
                true,
                "",
            );
            (StatusCode::OK, Json(json!({ "ok": true, "site": site })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}

pub(crate) async fn api_sites_restart(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let policy = rt.effects.policy();
    match rt.sites.restart_site(&id, &policy).await {
        Ok(site) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Restarted Tailscale site {} ({})", site.id, site.url),
                "api",
                true,
                "",
            );
            (StatusCode::OK, Json(json!({ "ok": true, "site": site })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}

pub(crate) async fn api_sites_logs(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<SiteLogsQuery>,
) -> impl IntoResponse {
    let lines = q.lines.unwrap_or(100);
    match rt.sites.site_logs(&id, lines).await {
        Ok(res) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "id": res.id,
                "lines": res.lines,
                "total_lines": res.total_lines,
                "log_path": res.log_path,
                "running": res.running,
                "process": res.process,
            })),
        ),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}

pub(crate) async fn api_sites_adopt(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(req): Json<AdoptSiteRequest>,
) -> impl IntoResponse {
    match rt.sites.adopt_discovered(req).await {
        Ok(site) => {
            rt.effects.record_custom_audit(
                "gateway",
                "tailscale_site_api",
                &format!("Adopted discovered Tailscale site {}", site.id),
                "api",
                true,
                &site.url,
            );
            (StatusCode::OK, Json(json!({ "ok": true, "site": site })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("{e:#}") })),
        ),
    }
}
