//! Self-hosted Modesty release manifest, SHA-256 verification, and update checks.
//!
//! Used by `modesty serve` (`/api/updates/*`), `modesty update` CLI, and client apps
//! (Desktop, Android, iOS) to discover, verify, and install updates without requiring
//! external app stores or toolchains on end-user devices.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const UPDATES_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_UPDATE_CHANNEL: &str = "stable";

/// A single published release entry inside `<updates_dir>/manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseArtifact {
    /// Target platform key, e.g. `android`, `ios`, `desktop`, `desktop-windows-x86_64`,
    /// `desktop-linux-x86_64`, `server-linux-x86_64`, `server-windows-x86_64`, or `server`.
    pub platform: String,
    /// Release channel (`stable` or `canary`).
    #[serde(default = "default_channel")]
    pub channel: String,
    /// Human-readable version string (e.g. `0.6.6` or `0.2.0`).
    pub version: String,
    /// Optional monotonic build number (e.g. Android `versionCode`, iOS `CFBundleVersion`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u64>,
    /// Artifact filename stored under `<updates_dir>/releases/<platform>/<version>/<filename>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// Lowercase hex SHA-256 of the artifact file (when `filename` is present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Byte size of the artifact file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Optional external install URL (e.g. TestFlight link for iOS or direct download URL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    /// Markdown / plain-text summary of changes shown in the update banner and Settings.
    #[serde(default)]
    pub release_notes: String,
    /// RFC 3339 UTC publication timestamp.
    pub published_at: String,
    /// Optional publisher identifier (`user@host` or CI tag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_by: Option<String>,
    /// Whether clients should emphasize this update as required/recommended.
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

/// Parameters supplied by a client checking for updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckRequest {
    pub platform: String,
    pub current_version: String,
    #[serde(default)]
    pub current_code: Option<u64>,
    #[serde(default)]
    pub channel: Option<String>,
}

/// Release payload returned inside an `UpdateCheckResponse`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestReleaseInfo {
    pub platform: String,
    pub channel: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_code: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Relative gateway download path, e.g. `/api/updates/download/android/0.6.6/modesty.apk`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_path: Option<String>,
    /// External install URL (e.g. TestFlight) when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    pub release_notes: String,
    pub published_at: String,
    pub mandatory: bool,
}

/// Response returned by `GET /api/updates/check` and `GET /v1/updates/check`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResponse {
    pub ok: bool,
    pub platform: String,
    pub channel: String,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_code: Option<u64>,
    pub update_available: bool,
    pub server_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<LatestReleaseInfo>,
}

/// Request used by `publish_release` to stage a local file, raw bytes, or URL-only release.
#[derive(Debug, Clone)]
pub struct PublishReleaseInput {
    pub platform: String,
    pub channel: String,
    pub version: String,
    pub version_code: Option<u64>,
    pub source_file: Option<PathBuf>,
    pub raw_bytes: Option<(String, Vec<u8>)>,
    pub install_url: Option<String>,
    pub release_notes: String,
    pub published_by: Option<String>,
    pub mandatory: bool,
}

/// Validate a path segment (platform, version, or filename) against path traversal.
pub fn validate_segment(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        bail!("invalid update path segment length");
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        bail!("path traversal not allowed in update segment: {trimmed}");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        bail!("disallowed characters in update segment: {trimmed}");
    }
    Ok(trimmed.to_string())
}

/// Normalize channel name to `stable` or `canary`.
pub fn normalize_channel(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("canary") | Some("beta") | Some("nightly") => "canary".to_string(),
        _ => DEFAULT_UPDATE_CHANNEL.to_string(),
    }
}

/// Normalize and validate a platform identifier.
pub fn normalize_platform(raw: &str) -> Result<String> {
    let lower = raw.trim().to_ascii_lowercase();
    validate_segment(&lower)
}

/// Current host target identifier for the `modesty` server/CLI binary.
pub fn current_server_platform() -> String {
    format!("server-{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Current host target identifier for the Modesty desktop app.
pub fn current_desktop_platform() -> String {
    format!(
        "desktop-{}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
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
fn parse_semver_loose(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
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
///
/// When both numeric build codes (`current_code` and `latest_code`) are present,
/// numeric build code comparison is authoritative (matching Android `versionCode`
/// and iOS `CFBundleVersion` semantics).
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

/// Compute lowercase hex SHA-256 and byte length of a file by streaming in 64 KiB chunks.
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open file for SHA-256: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

/// Compute lowercase hex SHA-256 of an in-memory byte slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_lower(&hasher.finalize())
}

/// Verify a file's SHA-256 digest matches `expected_hex` (case-insensitive).
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<bool> {
    let (actual, _) = sha256_file(path)?;
    Ok(actual.eq_ignore_ascii_case(expected_hex.trim()))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Load `<updates_dir>/manifest.json`, returning an empty manifest if none exists yet.
pub fn load_manifest(updates_dir: &Path) -> Result<UpdatesManifest> {
    let path = updates_dir.join("manifest.json");
    if !path.exists() {
        return Ok(UpdatesManifest::default());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read updates manifest: {}", path.display()))?;
    let manifest: UpdatesManifest = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in updates manifest: {}", path.display()))?;
    Ok(manifest)
}

/// Atomically write `<updates_dir>/manifest.json`.
pub fn save_manifest(updates_dir: &Path, manifest: &UpdatesManifest) -> Result<()> {
    fs::create_dir_all(updates_dir)?;
    let path = updates_dir.join("manifest.json");
    let tmp = updates_dir.join(format!(
        "manifest.json.tmp.{}",
        uuid::Uuid::new_v4().simple()
    ));
    let payload = serde_json::to_string_pretty(manifest)?;
    fs::write(&tmp, payload)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Stage a release artifact (from file, raw bytes, or install URL) and update `manifest.json`.
pub fn publish_release(updates_dir: &Path, input: PublishReleaseInput) -> Result<ReleaseArtifact> {
    let platform = normalize_platform(&input.platform)?;
    let channel = normalize_channel(Some(&input.channel));
    let version = validate_segment(&input.version)?;

    let (filename, sha256, bytes) = if let Some(src) = input.source_file {
        if !src.is_file() {
            bail!("release artifact not found: {}", src.display());
        }
        let fname = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("artifact has invalid filename"))?;
        let fname = validate_segment(fname)?;
        let dest_dir = updates_dir.join("releases").join(&platform).join(&version);
        fs::create_dir_all(&dest_dir)?;
        let dest_path = dest_dir.join(&fname);
        let tmp_path = dest_dir.join(format!("{fname}.tmp.{}", uuid::Uuid::new_v4().simple()));
        fs::copy(&src, &tmp_path).with_context(|| {
            format!(
                "failed to copy artifact {} -> {}",
                src.display(),
                tmp_path.display()
            )
        })?;
        let (digest, size) = sha256_file(&tmp_path)?;
        fs::rename(&tmp_path, &dest_path)?;
        (Some(fname), Some(digest), Some(size))
    } else if let Some((raw_fname, data)) = input.raw_bytes {
        let fname = validate_segment(&raw_fname)?;
        let dest_dir = updates_dir.join("releases").join(&platform).join(&version);
        fs::create_dir_all(&dest_dir)?;
        let dest_path = dest_dir.join(&fname);
        let tmp_path = dest_dir.join(format!("{fname}.tmp.{}", uuid::Uuid::new_v4().simple()));
        let mut f = File::create(&tmp_path)?;
        f.write_all(&data)?;
        f.sync_all()?;
        let digest = sha256_bytes(&data);
        let size = data.len() as u64;
        fs::rename(&tmp_path, &dest_path)?;
        (Some(fname), Some(digest), Some(size))
    } else if input
        .install_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty())
    {
        (None, None, None)
    } else {
        bail!("publish requires either an artifact file/bytes or an --install-url");
    };

    let artifact = ReleaseArtifact {
        platform: platform.clone(),
        channel: channel.clone(),
        version,
        version_code: input.version_code,
        filename,
        sha256,
        bytes,
        install_url: input
            .install_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        release_notes: input.release_notes.trim().to_string(),
        published_at: Utc::now().to_rfc3339(),
        published_by: input.published_by,
        mandatory: input.mandatory,
    };

    let mut manifest = load_manifest(updates_dir)?;
    manifest.schema_version = UPDATES_SCHEMA_VERSION;
    manifest.updated_at = Utc::now().to_rfc3339();
    manifest
        .releases
        .retain(|r| !(r.platform == platform && r.channel == channel));
    manifest.releases.push(artifact.clone());
    manifest
        .releases
        .sort_by(|a, b| a.platform.cmp(&b.platform).then(a.channel.cmp(&b.channel)));
    save_manifest(updates_dir, &manifest)?;

    Ok(artifact)
}

/// Find the best matching release in `manifest` for `(platform, channel)`.
///
/// Exact platform matches take priority over generic fallbacks (e.g. `desktop-windows-x86_64`
/// beats `desktop`). If `channel == "canary"` has no entry, falls back to `"stable"`.
pub fn find_matching_release<'a>(
    manifest: &'a UpdatesManifest,
    platform: &str,
    channel: &str,
) -> Option<&'a ReleaseArtifact> {
    let candidates = platform_candidates(platform);
    let channels: Vec<&str> = if channel == "canary" {
        vec!["canary", "stable"]
    } else {
        vec!["stable"]
    };
    for cand in &candidates {
        for ch in &channels {
            if let Some(rel) = manifest.releases.iter().find(|r| {
                r.platform.eq_ignore_ascii_case(cand) && r.channel.eq_ignore_ascii_case(ch)
            }) {
                return Some(rel);
            }
        }
    }
    None
}

/// Evaluate an update check request against `manifest`.
pub fn evaluate_update_check(
    manifest: &UpdatesManifest,
    req: &UpdateCheckRequest,
    download_prefix: &str,
    server_version: &str,
) -> UpdateCheckResponse {
    let channel = normalize_channel(req.channel.as_deref());
    let platform = req.platform.trim().to_ascii_lowercase();
    let matched = find_matching_release(manifest, &platform, &channel);

    let (update_available, latest) = match matched {
        Some(rel) => {
            let newer = is_newer_version(
                &req.current_version,
                req.current_code,
                &rel.version,
                rel.version_code,
            );
            let download_path = rel.filename.as_ref().map(|fname| {
                format!(
                    "{}/{}/{}/{}",
                    download_prefix.trim_end_matches('/'),
                    rel.platform,
                    rel.version,
                    fname
                )
            });
            let info = LatestReleaseInfo {
                platform: rel.platform.clone(),
                channel: rel.channel.clone(),
                version: rel.version.clone(),
                version_code: rel.version_code,
                filename: rel.filename.clone(),
                sha256: rel.sha256.clone(),
                bytes: rel.bytes,
                download_path,
                install_url: rel.install_url.clone(),
                release_notes: rel.release_notes.clone(),
                published_at: rel.published_at.clone(),
                mandatory: rel.mandatory,
            };
            (newer, Some(info))
        }
        None => (false, None),
    };

    UpdateCheckResponse {
        ok: true,
        platform,
        channel,
        current_version: req.current_version.clone(),
        current_code: req.current_code,
        update_available,
        server_version: server_version.to_string(),
        latest,
    }
}

/// Resolve an artifact file on disk ONLY if its `(platform, version, filename)` is registered
/// in `manifest.json` and resolves strictly inside `<updates_dir>/releases`.
pub fn resolve_registered_artifact(
    updates_dir: &Path,
    platform: &str,
    version: &str,
    filename: &str,
) -> Result<(PathBuf, ReleaseArtifact)> {
    let platform = normalize_platform(platform)?;
    let version = validate_segment(version)?;
    let filename = validate_segment(filename)?;

    let manifest = load_manifest(updates_dir)?;
    let rel = manifest
        .releases
        .into_iter()
        .find(|r| {
            r.platform == platform
                && r.version == version
                && r.filename.as_deref() == Some(filename.as_str())
        })
        .ok_or_else(|| anyhow::anyhow!("release artifact not registered in manifest"))?;

    let releases_root = fs::canonicalize(updates_dir.join("releases"))
        .context("updates releases directory missing")?;
    let target = fs::canonicalize(
        updates_dir
            .join("releases")
            .join(&platform)
            .join(&version)
            .join(&filename),
    )
    .context("release artifact file missing on disk")?;

    if !target.starts_with(&releases_root) || !target.is_file() {
        bail!("artifact path escapes updates releases root");
    }

    Ok((target, rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_version_code_comparison() {
        assert!(is_newer_version("0.6.5", None, "0.6.6", None));
        assert!(is_newer_version(
            "v0.6.5-stream-guards",
            None,
            "0.6.5",
            None
        ));
        assert!(!is_newer_version("0.6.5", None, "0.6.5-rc1", None));
        assert!(!is_newer_version("0.6.6", None, "0.6.5", None));
        assert!(!is_newer_version("0.6.5", None, "0.6.5", None));
        assert!(is_newer_version("0.6.5", Some(14), "0.6.5", Some(15)));
        assert!(!is_newer_version("0.6.5", Some(15), "0.6.6", Some(15)));
    }

    #[test]
    fn rejects_path_traversal_segments() {
        assert!(validate_segment("../etc").is_err());
        assert!(validate_segment("a/b").is_err());
        assert!(validate_segment("..").is_err());
        assert!(validate_segment("").is_err());
        assert!(validate_segment("modesty-0.6.6.apk").is_ok());
    }

    #[test]
    fn publish_check_and_resolve_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("modesty-0.6.6.apk");
        fs::write(&src, b"fake-apk-payload-bytes").unwrap();

        let updates_dir = dir.path().join("updates");
        let published = publish_release(
            &updates_dir,
            PublishReleaseInput {
                platform: "android".to_string(),
                channel: "stable".to_string(),
                version: "0.6.6".to_string(),
                version_code: Some(15),
                source_file: Some(src),
                raw_bytes: None,
                install_url: None,
                release_notes: "Adds in-app self-updater".to_string(),
                published_by: Some("test".to_string()),
                mandatory: false,
            },
        )
        .unwrap();

        assert_eq!(published.platform, "android");
        assert_eq!(published.version_code, Some(15));
        assert_eq!(published.bytes, Some(22));
        assert_eq!(published.sha256.as_ref().unwrap().len(), 64);

        let manifest = load_manifest(&updates_dir).unwrap();
        let resp = evaluate_update_check(
            &manifest,
            &UpdateCheckRequest {
                platform: "android".to_string(),
                current_version: "0.6.5-stream-guards".to_string(),
                current_code: Some(14),
                channel: Some("stable".to_string()),
            },
            "/api/updates/download",
            "0.1.0",
        );
        assert!(resp.update_available);
        let latest = resp.latest.unwrap();
        assert_eq!(
            latest.download_path.as_deref(),
            Some("/api/updates/download/android/0.6.6/modesty-0.6.6.apk")
        );

        let (resolved_path, rel) =
            resolve_registered_artifact(&updates_dir, "android", "0.6.6", "modesty-0.6.6.apk")
                .unwrap();
        assert!(verify_sha256_file(&resolved_path, rel.sha256.as_deref().unwrap()).unwrap());
    }

    #[test]
    fn platform_fallback_matches_generic_when_specific_missing() {
        let mut manifest = UpdatesManifest::default();
        manifest.releases.push(ReleaseArtifact {
            platform: "desktop".to_string(),
            channel: "stable".to_string(),
            version: "0.2.0".to_string(),
            version_code: None,
            filename: Some("modesty-desktop.zip".to_string()),
            sha256: Some("abc".to_string()),
            bytes: Some(10),
            install_url: None,
            release_notes: "Generic desktop".to_string(),
            published_at: Utc::now().to_rfc3339(),
            published_by: None,
            mandatory: false,
        });
        let found = find_matching_release(&manifest, "desktop-windows-x86_64", "stable");
        assert!(found.is_some());
        assert_eq!(found.unwrap().version, "0.2.0");
    }
}
