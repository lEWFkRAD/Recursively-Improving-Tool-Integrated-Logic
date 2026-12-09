//! Self-hosted Modesty app & server update feed endpoints.
//!
//! Routes:
//! - `GET  /api/updates/manifest`
//! - `GET  /api/updates/check?platform=...&current_version=...&current_code=...&channel=...`
//! - `GET  /api/updates/download/{platform}/{version}/{filename}`
//! - `POST /api/updates/publish` (JSON metadata + optional local source_path or install_url)
//! - `PUT  /api/updates/upload/{platform}/{version}/{filename}` (raw binary upload)

use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
use modesty_core::{
    evaluate_update_check, load_manifest, normalize_channel, normalize_platform, publish_release,
    resolve_registered_artifact, validate_segment, ModestyRuntime, PublishReleaseInput,
    UpdateCheckRequest, UpdatesManifest,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize)]
pub(crate) struct UpdateCheckQuery {
    pub platform: String,
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub current_code: Option<u64>,
    #[serde(default)]
    pub channel: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PublishReleaseBody {
    pub platform: String,
    pub version: String,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub version_code: Option<u64>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub install_url: Option<String>,
    #[serde(default)]
    pub release_notes: String,
    #[serde(default)]
    pub published_by: Option<String>,
    #[serde(default)]
    pub mandatory: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct UploadReleaseQuery {
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub version_code: Option<u64>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub published_by: Option<String>,
    #[serde(default)]
    pub mandatory: Option<bool>,
}

async fn fetch_upstream_manifest(base_url: &str) -> Option<UpdatesManifest> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    let trimmed = base_url.trim_end_matches('/');
    // Support both Modesty gateway (`/api/updates/manifest`) and Modesty relay (`/v1/updates/manifest`).
    for suffix in ["/api/updates/manifest", "/v1/updates/manifest"] {
        let url = format!("{trimmed}{suffix}");
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(manifest) = resp.json::<UpdatesManifest>().await {
                    return Some(manifest);
                }
            }
        }
    }
    None
}

async fn effective_manifest_and_prefix(
    rt: &ModestyRuntime,
) -> (UpdatesManifest, String, Option<String>) {
    let updates_dir = rt.config.resolved_updates_dir();
    let local = load_manifest(&updates_dir).unwrap_or_default();
    if !local.releases.is_empty() {
        return (local, "/api/updates/download".to_string(), None);
    }
    if let Some(feed_url) = rt.config.resolved_updates_feed_url() {
        if let Some(upstream) = fetch_upstream_manifest(&feed_url).await {
            let prefix = if feed_url.contains("relay.") {
                format!("{feed_url}/v1/updates/download")
            } else {
                format!("{feed_url}/api/updates/download")
            };
            return (upstream, prefix, Some(feed_url));
        }
    }
    (local, "/api/updates/download".to_string(), None)
}

pub(crate) async fn api_updates_manifest(
    State(rt): State<Arc<ModestyRuntime>>,
) -> impl IntoResponse {
    let (manifest, _prefix, upstream) = effective_manifest_and_prefix(&rt).await;
    let body = json!({
        "ok": true,
        "server_version": env!("CARGO_PKG_VERSION"),
        "channel": rt.config.resolved_update_channel(),
        "upstream_feed_url": upstream,
        "schema_version": manifest.schema_version,
        "updated_at": manifest.updated_at,
        "releases": manifest.releases,
    });
    (StatusCode::OK, Json(body))
}

pub(crate) async fn api_updates_check(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<UpdateCheckQuery>,
) -> impl IntoResponse {
    if normalize_platform(&q.platform).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid platform identifier" })),
        );
    }
    let (manifest, download_prefix, _upstream) = effective_manifest_and_prefix(&rt).await;
    let req = UpdateCheckRequest {
        platform: q.platform,
        current_version: if q.current_version.trim().is_empty() {
            "0.0.0".to_string()
        } else {
            q.current_version
        },
        current_code: q.current_code,
        channel: q
            .channel
            .or_else(|| Some(rt.config.resolved_update_channel())),
    };
    let resp = evaluate_update_check(&manifest, &req, &download_prefix, env!("CARGO_PKG_VERSION"));
    (StatusCode::OK, Json(json!(resp)))
}

fn content_type_for_filename(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".apk") {
        "application/vnd.android.package-archive"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".gz") || lower.ends_with(".tgz") {
        "application/gzip"
    } else if lower.ends_with(".dmg") {
        "application/x-apple-diskimage"
    } else if lower.ends_with(".msi") {
        "application/x-msi"
    } else {
        "application/octet-stream"
    }
}

pub(crate) async fn api_updates_download(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((platform, version, filename)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let updates_dir = rt.config.resolved_updates_dir();
    let (file_path, artifact) =
        match resolve_registered_artifact(&updates_dir, &platform, &version, &filename) {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "ok": false, "error": e.to_string() })),
                )
                    .into_response();
            }
        };

    let file = match tokio::fs::File::open(&file_path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("failed to open artifact: {e}") })),
            )
                .into_response();
        }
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

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for_filename(&filename)),
    );
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, disp);
    }
    if let Ok(len) = HeaderValue::from_str(&size.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len);
    }
    if let Some(sha) = artifact.sha256.as_deref() {
        if let Ok(hv) = HeaderValue::from_str(sha) {
            headers.insert("x-modesty-sha256", hv);
        }
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );

    (StatusCode::OK, headers, body).into_response()
}

pub(crate) async fn api_updates_publish(
    State(rt): State<Arc<ModestyRuntime>>,
    Json(body): Json<PublishReleaseBody>,
) -> impl IntoResponse {
    let updates_dir = rt.config.resolved_updates_dir();
    let source_file = body
        .source_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(modesty_core::ModestyConfig::expand_path);

    let input = PublishReleaseInput {
        platform: body.platform,
        channel: normalize_channel(body.channel.as_deref()),
        version: body.version,
        version_code: body.version_code,
        source_file,
        raw_bytes: None,
        install_url: body.install_url,
        release_notes: body.release_notes,
        published_by: body.published_by,
        mandatory: body.mandatory,
    };

    match publish_release(&updates_dir, input) {
        Ok(rel) => (StatusCode::OK, Json(json!({ "ok": true, "release": rel }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

pub(crate) async fn api_updates_upload(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((platform, version, filename)): Path<(String, String, String)>,
    Query(q): Query<UploadReleaseQuery>,
    bytes: Bytes,
) -> impl IntoResponse {
    if bytes.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "empty artifact upload" })),
        );
    }
    if validate_segment(&filename).is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid artifact filename" })),
        );
    }

    let updates_dir = rt.config.resolved_updates_dir();
    let input = PublishReleaseInput {
        platform,
        channel: normalize_channel(q.channel.as_deref()),
        version,
        version_code: q.version_code,
        source_file: None,
        raw_bytes: Some((filename, bytes.to_vec())),
        install_url: None,
        release_notes: q.notes.unwrap_or_default(),
        published_by: q.published_by,
        mandatory: q.mandatory.unwrap_or(false),
    };

    match publish_release(&updates_dir, input) {
        Ok(rel) => (StatusCode::OK, Json(json!({ "ok": true, "release": rel }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}
