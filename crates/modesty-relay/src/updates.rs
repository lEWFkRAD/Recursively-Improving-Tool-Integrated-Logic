//! Read-only release manifest & artifact download feed served by `modesty-relay`.
//!
//! Reads the exact same `<updates_dir>/manifest.json` + `<updates_dir>/releases/<platform>/<version>/<file>`
//! format produced by `modesty update publish`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_peer::updates::{
    find_matching_release, is_newer_version as is_newer, normalize_channel,
    validate_segment_opt as valid_seg, UpdatesManifest as RelayUpdatesManifest,
};
use serde::Deserialize;
use serde_json::json;

use crate::RelayState;

#[derive(Debug, Deserialize)]
pub(crate) struct RelayUpdateCheckQuery {
    pub platform: String,
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub current_code: Option<u64>,
    #[serde(default)]
    pub channel: Option<String>,
}

fn load_manifest(dir: &Path) -> RelayUpdatesManifest {
    let path = dir.join("manifest.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) async fn get_updates_manifest(
    State(state): State<Arc<RelayState>>,
) -> impl IntoResponse {
    let Some(dir) = state.config.updates_dir.as_deref() else {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "schema_version": 1,
                "updated_at": "",
                "releases": []
            })),
        );
    };
    let manifest = load_manifest(dir);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "server_version": env!("CARGO_PKG_VERSION"),
            "schema_version": manifest.schema_version,
            "updated_at": manifest.updated_at,
            "releases": manifest.releases,
        })),
    )
}

pub(crate) async fn get_updates_check(
    State(state): State<Arc<RelayState>>,
    Query(q): Query<RelayUpdateCheckQuery>,
) -> impl IntoResponse {
    let Some(platform) = valid_seg(&q.platform).map(|s| s.to_ascii_lowercase()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid platform" })),
        );
    };
    let channel = normalize_channel(q.channel.as_deref());
    let cur_ver = if q.current_version.trim().is_empty() {
        "0.0.0".to_string()
    } else {
        q.current_version
    };
    let manifest = state
        .config
        .updates_dir
        .as_deref()
        .map(load_manifest)
        .unwrap_or_default();

    let matched = find_matching_release(&manifest, &platform, &channel);

    let (update_available, latest_json) = match matched {
        Some(rel) => {
            let newer = is_newer(&cur_ver, q.current_code, &rel.version, rel.version_code);
            let download_path = rel.filename.as_ref().map(|f| {
                format!(
                    "/v1/updates/download/{}/{}/{}",
                    rel.platform, rel.version, f
                )
            });
            (
                newer,
                Some(json!({
                    "platform": rel.platform,
                    "channel": rel.channel,
                    "version": rel.version,
                    "version_code": rel.version_code,
                    "filename": rel.filename,
                    "sha256": rel.sha256,
                    "bytes": rel.bytes,
                    "download_path": download_path,
                    "install_url": rel.install_url,
                    "release_notes": rel.release_notes,
                    "published_at": rel.published_at,
                    "mandatory": rel.mandatory,
                })),
            )
        }
        None => (false, None),
    };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "platform": platform,
            "channel": channel,
            "current_version": cur_ver,
            "current_code": q.current_code,
            "update_available": update_available,
            "server_version": env!("CARGO_PKG_VERSION"),
            "latest": latest_json,
        })),
    )
}

pub(crate) async fn get_updates_download(
    State(state): State<Arc<RelayState>>,
    AxumPath((platform, version, filename)): AxumPath<(String, String, String)>,
) -> impl IntoResponse {
    let Some(dir) = state.config.updates_dir.as_deref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "updates feed not enabled on this relay" })),
        )
            .into_response();
    };
    let (Some(platform), Some(version), Some(filename)) = (
        valid_seg(&platform).map(|s| s.to_ascii_lowercase()),
        valid_seg(&version),
        valid_seg(&filename),
    ) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid download path segment" })),
        )
            .into_response();
    };

    let manifest = load_manifest(dir);
    let Some(rel) = manifest.releases.into_iter().find(|r| {
        r.platform == platform
            && r.version == version
            && r.filename.as_deref() == Some(filename.as_str())
    }) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact not registered in manifest" })),
        )
            .into_response();
    };

    let Ok(releases_root) = fs::canonicalize(dir.join("releases")) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "releases directory missing" })),
        )
            .into_response();
    };
    let candidate: PathBuf = dir
        .join("releases")
        .join(&platform)
        .join(&version)
        .join(&filename);
    let Ok(target) = fs::canonicalize(candidate) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "artifact missing on disk" })),
        )
            .into_response();
    };
    if !target.starts_with(&releases_root) || !target.is_file() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "invalid artifact path" })),
        )
            .into_response();
    }

    let Ok(file) = tokio::fs::File::open(&target).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "failed to read artifact" })),
        )
            .into_response();
    };
    let size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let stream = futures_util::stream::unfold(file, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    let body = Body::from_stream(stream);

    let ctype = if filename.to_ascii_lowercase().ends_with(".apk") {
        "application/vnd.android.package-archive"
    } else {
        "application/octet-stream"
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, disp);
    }
    if let Ok(len) = HeaderValue::from_str(&size.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len);
    }
    if let Some(sha) = rel.sha256.as_deref() {
        if let Ok(hv) = HeaderValue::from_str(sha) {
            headers.insert("x-modesty-sha256", hv);
        }
    }
    (StatusCode::OK, headers, body).into_response()
}
