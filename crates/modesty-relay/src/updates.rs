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
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::RelayState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayReleaseArtifact {
    pub platform: String,
    #[serde(default = "default_stable")]
    pub channel: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    #[serde(default)]
    pub release_notes: String,
    pub published_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_by: Option<String>,
    #[serde(default)]
    pub mandatory: bool,
}

fn default_stable() -> String {
    "stable".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RelayUpdatesManifest {
    #[serde(default = "default_schema")]
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub releases: Vec<RelayReleaseArtifact>,
}

fn default_schema() -> u32 {
    1
}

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

fn valid_seg(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 128 || t == "." || t == ".." || t.contains("..") {
        return None;
    }
    if t.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        Some(t.to_string())
    } else {
        None
    }
}

fn normalize_channel(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("canary") | Some("beta") | Some("nightly") => "canary".to_string(),
        _ => "stable".to_string(),
    }
}

fn platform_candidates(platform: &str) -> Vec<String> {
    let norm = platform.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    if norm.is_empty() {
        return out;
    }
    out.push(norm.clone());
    let parts: Vec<&str> = norm.split('-').collect();
    if parts.len() >= 3 {
        out.push(format!("{}-{}", parts[0], parts[1]));
    }
    if parts.len() >= 2 {
        out.push(parts[0].to_string());
    }
    out
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let no_build = s.split('+').next().unwrap_or(s);
    let (core, pre) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p.to_ascii_lowercase())),
        None => (no_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let patch = nums.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch, pre))
}

fn is_newer(cur_v: &str, cur_code: Option<u64>, lat_v: &str, lat_code: Option<u64>) -> bool {
    if let (Some(c), Some(l)) = (cur_code, lat_code) {
        return l > c;
    }
    match (parse_semver(cur_v), parse_semver(lat_v)) {
        (Some((cm, cn, cp, cpre)), Some((lm, ln, lp, lpre))) => {
            if (lm, ln, lp) != (cm, cn, cp) {
                return (lm, ln, lp) > (cm, cn, cp);
            }
            match (cpre, lpre) {
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some(a), Some(b)) => b > a,
                (None, None) => false,
            }
        }
        _ => !lat_v.trim().is_empty() && lat_v.trim() != cur_v.trim(),
    }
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

    let cands = platform_candidates(&platform);
    let chs: Vec<&str> = if channel == "canary" {
        vec!["canary", "stable"]
    } else {
        vec!["stable"]
    };
    let mut matched = None;
    'outer: for c in &cands {
        for ch in &chs {
            if let Some(rel) = manifest
                .releases
                .iter()
                .find(|r| r.platform.eq_ignore_ascii_case(c) && r.channel.eq_ignore_ascii_case(ch))
            {
                matched = Some(rel);
                break 'outer;
            }
        }
    }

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
