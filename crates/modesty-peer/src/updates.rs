//! Shared self-hosted Modesty release manifest types and version/segment helpers
//! used by both `modesty-core` (`/api/updates/*`, `modesty update`) and `modesty-relay` (`/v1/updates/*`).

use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const UPDATES_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_UPDATE_CHANNEL: &str = "stable";

/// A single published release entry inside `<updates_dir>/manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseArtifact {
    pub platform: String,
    #[serde(default = "default_channel")]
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

fn default_channel() -> String {
    DEFAULT_UPDATE_CHANNEL.to_string()
}

/// Root JSON document stored at `<updates_dir>/manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatesManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub releases: Vec<ReleaseArtifact>,
}

fn default_schema_version() -> u32 {
    UPDATES_SCHEMA_VERSION
}

impl Default for UpdatesManifest {
    fn default() -> Self {
        Self {
            schema_version: UPDATES_SCHEMA_VERSION,
            updated_at: Utc::now().to_rfc3339(),
            releases: Vec::new(),
        }
    }
}

/// Validate a path segment (platform, version, or filename) against path traversal.
pub fn validate_segment_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
    {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Normalize channel name to `stable` or `canary`.
pub fn normalize_channel(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("canary") | Some("beta") | Some("nightly") => "canary".to_string(),
        _ => DEFAULT_UPDATE_CHANNEL.to_string(),
    }
}

/// Return platform lookup candidates from most specific to least specific.
/// For example `desktop-windows-x86_64` -> `["desktop-windows-x86_64", "desktop-windows", "desktop"]`.
pub fn platform_candidates(platform: &str) -> Vec<String> {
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

/// Parse a semver-like string such as `v0.6.5-stream-guards` into `(major, minor, patch, pre)`.
pub fn parse_semver_loose(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() {
        return None;
    }
    let without_build = s.split('+').next().unwrap_or(s);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p.to_ascii_lowercase())),
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let patch = nums.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch, pre))
}

/// Determine whether `latest` is strictly newer than `current`.
pub fn is_newer_version(
    current_version: &str,
    current_code: Option<u64>,
    latest_version: &str,
    latest_code: Option<u64>,
) -> bool {
    if let (Some(cur_c), Some(lat_c)) = (current_code, latest_code) {
        return lat_c > cur_c;
    }
    match (
        parse_semver_loose(current_version),
        parse_semver_loose(latest_version),
    ) {
        (Some((cmaj, cmin, cpat, cpre)), Some((lmaj, lmin, lpat, lpre))) => {
            if (lmaj, lmin, lpat) != (cmaj, cmin, cpat) {
                return (lmaj, lmin, lpat) > (cmaj, cmin, cpat);
            }
            match (cpre, lpre) {
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some(cp), Some(lp)) => lp > cp,
                (None, None) => false,
            }
        }
        _ => {
            let cur = current_version.trim();
            let lat = latest_version.trim();
            !lat.is_empty() && lat != cur
        }
    }
}

/// Find the best matching release for `platform` and `channel` inside `manifest`.
pub fn find_matching_release<'a>(
    manifest: &'a UpdatesManifest,
    platform: &str,
    channel: &str,
) -> Option<&'a ReleaseArtifact> {
    let cands = platform_candidates(platform);
    let chs: &[&str] = if channel == "canary" {
        &["canary", "stable"]
    } else {
        &["stable"]
    };
    for cand in &cands {
        for ch in chs {
            if let Some(rel) = manifest
                .releases
                .iter()
                .find(|r| r.platform.eq_ignore_ascii_case(cand) && r.channel.eq_ignore_ascii_case(ch))
            {
                return Some(rel);
            }
        }
    }
    None
}
