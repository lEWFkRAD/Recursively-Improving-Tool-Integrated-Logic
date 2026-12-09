//! `modesty update` subcommand: check, install (SHA-256 verified + rollback), publish, status.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use futures_util::StreamExt;
use modesty_core::{
    current_server_platform, evaluate_update_check, load_manifest, normalize_channel,
    publish_release, verify_sha256_file, ModestyConfig, PublishReleaseInput, UpdateCheckRequest,
    UpdateCheckResponse,
};
use serde_json::json;

#[derive(Debug, Clone, Subcommand)]
pub enum UpdateAction {
    /// Check the gateway/relay update feed (or local manifest) for a newer release
    Check {
        /// Gateway or relay base URL (defaults to updates_feed_url or http://<bind_addr>)
        #[arg(long)]
        url: Option<String>,
        /// Target platform (default: host server platform, e.g. server-linux-x86_64)
        #[arg(long)]
        platform: Option<String>,
        /// Override current version to test against the feed
        #[arg(long)]
        current_version: Option<String>,
        /// Optional numeric build code (e.g. Android versionCode)
        #[arg(long)]
        current_code: Option<u64>,
        /// Release channel: stable or canary
        #[arg(long)]
        channel: Option<String>,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Download, SHA-256 verify, smoke-test, and atomically install the latest Modesty binary
    Install {
        /// Gateway or relay base URL (defaults to updates_feed_url or http://<bind_addr>)
        #[arg(long)]
        url: Option<String>,
        /// Release channel: stable or canary
        #[arg(long)]
        channel: Option<String>,
        /// Target platform override (default: current host OS/arch)
        #[arg(long)]
        platform: Option<String>,
        /// Destination binary path (defaults to the currently running executable)
        #[arg(long)]
        dest: Option<PathBuf>,
        /// Re-install even if already on the latest version
        #[arg(long)]
        force: bool,
        /// Skip running `--version` smoke check on the downloaded binary before swap
        #[arg(long)]
        skip_smoke: bool,
    },
    /// Stage a release artifact (binary, APK, desktop archive, or TestFlight URL) into the update feed
    Publish {
        /// Platform identifier (e.g. android, ios, desktop, desktop-windows-x86_64, server-linux-x86_64)
        #[arg(long)]
        platform: String,
        /// Version string (e.g. 0.6.6 or 0.2.0)
        #[arg(long)]
        version: String,
        /// Optional monotonic build code (e.g. Android versionCode or iOS CFBundleVersion)
        #[arg(long)]
        version_code: Option<u64>,
        /// Release channel: stable or canary
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Local path to the release artifact (.apk, binary, .zip, etc.)
        #[arg(long)]
        file: Option<PathBuf>,
        /// External install URL (e.g. TestFlight link for iOS)
        #[arg(long)]
        install_url: Option<String>,
        /// Release notes shown to users in the update banner and Settings
        #[arg(long, default_value = "")]
        notes: String,
        /// Mark this update as mandatory / strongly recommended
        #[arg(long)]
        mandatory: bool,
        /// Override local updates directory (defaults to config updates_dir / <data_dir>/updates)
        #[arg(long)]
        updates_dir: Option<PathBuf>,
        /// Upload directly to a remote Modesty gateway URL instead of writing local disk
        #[arg(long)]
        upload_url: Option<String>,
    },
    /// Show installed Modesty version, update feed configuration, and locally published releases
    Status {
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

fn load_gateway_token(cfg: &ModestyConfig) -> Option<String> {
    if let Ok(tok) = std::env::var("MODESTY_GATEWAY_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let path = ModestyConfig::expand_path(&cfg.data_dir).join("gateway_token");
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("modesty-cli/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build HTTP client")
}

fn resolve_feed_base(cfg: &ModestyConfig, explicit: Option<&str>) -> Option<String> {
    if let Some(u) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(u.trim_end_matches('/').to_string());
    }
    if let Some(u) = cfg.resolved_updates_feed_url() {
        return Some(u);
    }
    let bind = cfg.bind_addr.trim();
    if !bind.is_empty() {
        let host = if bind.starts_with("http://") || bind.starts_with("https://") {
            bind.to_string()
        } else {
            format!("http://{bind}")
        };
        return Some(host.trim_end_matches('/').to_string());
    }
    None
}

async fn fetch_remote_check(
    client: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    req: &UpdateCheckRequest,
) -> Result<(UpdateCheckResponse, String)> {
    let trimmed = base_url.trim_end_matches('/');
    let mut last_err = None;
    for prefix in ["/api/updates/check", "/v1/updates/check"] {
        let mut builder = client.get(format!("{trimmed}{prefix}")).query(&[
            ("platform", req.platform.as_str()),
            ("current_version", req.current_version.as_str()),
        ]);
        if let Some(code) = req.current_code {
            builder = builder.query(&[("current_code", code.to_string())]);
        }
        if let Some(ch) = req.channel.as_deref() {
            builder = builder.query(&[("channel", ch)]);
        }
        if let Some(tok) = token {
            builder = builder.bearer_auth(tok);
        }
        match builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                let parsed: UpdateCheckResponse = resp
                    .json()
                    .await
                    .context("invalid JSON response from update feed")?;
                return Ok((parsed, trimmed.to_string()));
            }
            Ok(resp) => {
                last_err = Some(anyhow::anyhow!(
                    "update check at {trimmed}{prefix} returned HTTP {}",
                    resp.status()
                ));
            }
            Err(e) => {
                last_err = Some(anyhow::anyhow!("failed reaching {trimmed}{prefix}: {e}"));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("update feed unreachable")))
}

pub async fn run_update_cmd(cfg: &ModestyConfig, action: UpdateAction) -> Result<()> {
    match action {
        UpdateAction::Status { json: as_json } => {
            let updates_dir = cfg.resolved_updates_dir();
            let manifest = load_manifest(&updates_dir).unwrap_or_default();
            let exe = std::env::current_exe()
                .ok()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<unknown>".to_string());
            let feed_url = cfg.resolved_updates_feed_url();
            let channel = cfg.resolved_update_channel();
            let target = current_server_platform();

            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "platform": target,
                        "executable": exe,
                        "channel": channel,
                        "updates_dir": updates_dir,
                        "updates_feed_url": feed_url,
                        "published_releases": manifest.releases,
                    }))?
                );
            } else {
                println!("Modesty version : {}", env!("CARGO_PKG_VERSION"));
                println!("Host target     : {target}");
                println!("Executable      : {exe}");
                println!("Channel         : {channel}");
                println!("Updates dir     : {}", updates_dir.display());
                println!(
                    "Upstream feed   : {}",
                    feed_url.as_deref().unwrap_or("(local gateway)")
                );
                if manifest.releases.is_empty() {
                    println!("Local releases  : none published yet");
                } else {
                    println!("Local releases  : {}", manifest.releases.len());
                    for r in &manifest.releases {
                        let code = r
                            .version_code
                            .map(|c| format!(" (build {c})"))
                            .unwrap_or_default();
                        let kind = r
                            .filename
                            .as_deref()
                            .or(r.install_url.as_deref())
                            .unwrap_or("-");
                        println!(
                            "  - {:<24} {:<7} v{}{:<12} {}",
                            r.platform, r.channel, r.version, code, kind
                        );
                    }
                }
            }
            Ok(())
        }

        UpdateAction::Check {
            url,
            platform,
            current_version,
            current_code,
            channel,
            json: as_json,
        } => {
            let target = platform.unwrap_or_else(current_server_platform);
            let cur_ver = current_version.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
            let ch = normalize_channel(channel.as_deref().or(Some(&cfg.resolved_update_channel())));
            let req = UpdateCheckRequest {
                platform: target,
                current_version: cur_ver,
                current_code,
                channel: Some(ch),
            };

            let token = load_gateway_token(cfg);
            let client = build_http_client()?;
            let resp = if let Some(base) = resolve_feed_base(cfg, url.as_deref()) {
                match fetch_remote_check(&client, &base, token.as_deref(), &req).await {
                    Ok((r, _)) => r,
                    Err(remote_err) => {
                        if url.is_some() {
                            return Err(remote_err);
                        }
                        let manifest = load_manifest(&cfg.resolved_updates_dir())?;
                        evaluate_update_check(
                            &manifest,
                            &req,
                            "/api/updates/download",
                            env!("CARGO_PKG_VERSION"),
                        )
                    }
                }
            } else {
                let manifest = load_manifest(&cfg.resolved_updates_dir())?;
                evaluate_update_check(
                    &manifest,
                    &req,
                    "/api/updates/download",
                    env!("CARGO_PKG_VERSION"),
                )
            };

            if as_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
                return Ok(());
            }

            if resp.update_available {
                if let Some(latest) = &resp.latest {
                    println!(
                        "Update available for {} ({}): v{} -> v{}",
                        resp.platform, resp.channel, resp.current_version, latest.version
                    );
                    if !latest.release_notes.is_empty() {
                        println!("Release notes: {}", latest.release_notes);
                    }
                    if let Some(sha) = &latest.sha256 {
                        println!("SHA-256      : {sha}");
                    }
                    if let Some(dl) = &latest.download_path {
                        println!("Download     : {dl}");
                    } else if let Some(iu) = &latest.install_url {
                        println!("Install URL  : {iu}");
                    }
                }
            } else {
                println!(
                    "Up to date ({} / {} @ v{})",
                    resp.platform, resp.channel, resp.current_version
                );
            }
            Ok(())
        }

        UpdateAction::Install {
            url,
            channel,
            platform,
            dest,
            force,
            skip_smoke,
        } => {
            let target = platform.unwrap_or_else(current_server_platform);
            let ch = normalize_channel(channel.as_deref().or(Some(&cfg.resolved_update_channel())));
            let req = UpdateCheckRequest {
                platform: target,
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                current_code: None,
                channel: Some(ch),
            };
            let base = resolve_feed_base(cfg, url.as_deref()).ok_or_else(|| {
                anyhow::anyhow!(
                    "no update feed URL configured (pass --url or set updates_feed_url)"
                )
            })?;
            let token = load_gateway_token(cfg);
            let client = build_http_client()?;

            let (resp, resolved_base) =
                fetch_remote_check(&client, &base, token.as_deref(), &req).await?;
            let latest = resp
                .latest
                .ok_or_else(|| anyhow::anyhow!("no release published for {}", resp.platform))?;
            if !force && !resp.update_available {
                println!(
                    "Already up to date ({} @ v{}). Pass --force to reinstall.",
                    resp.platform, resp.current_version
                );
                return Ok(());
            }

            let dl_path = latest.download_path.as_deref().ok_or_else(|| {
                anyhow::anyhow!("release v{} has no downloadable binary", latest.version)
            })?;
            let dl_url = if dl_path.starts_with("http://") || dl_path.starts_with("https://") {
                dl_path.to_string()
            } else {
                format!("{resolved_base}{dl_path}")
            };

            let dest_bin = match dest {
                Some(p) => p,
                None => {
                    std::env::current_exe().context("cannot determine current executable path")?
                }
            };
            let parent = dest_bin
                .parent()
                .ok_or_else(|| anyhow::anyhow!("invalid destination binary path"))?;
            fs::create_dir_all(parent)?;

            let staged_path = parent.join(format!(
                ".modesty-update-{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));

            println!("Downloading v{} from {} ...", latest.version, dl_url);
            let mut req_builder = client.get(&dl_url);
            if let Some(tok) = token.as_deref() {
                req_builder = req_builder.bearer_auth(tok);
            }
            let http_resp = req_builder
                .send()
                .await
                .context("failed to download update binary")?
                .error_for_status()
                .context("update download returned error status")?;

            let mut out_file = fs::File::create(&staged_path)?;
            let mut stream = http_resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let bytes = chunk.context("error reading update stream")?;
                out_file.write_all(&bytes)?;
            }
            out_file.sync_all()?;
            drop(out_file);

            if let Some(expected_sha) = latest.sha256.as_deref() {
                if !verify_sha256_file(&staged_path, expected_sha)? {
                    let _ = fs::remove_file(&staged_path);
                    bail!("SHA-256 mismatch for downloaded update (aborting before install)");
                }
                println!("Verified SHA-256 ({expected_sha})");
            }

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&staged_path, fs::Permissions::from_mode(0o755))?;
            }

            if !skip_smoke {
                let out = StdCommand::new(&staged_path)
                    .arg("--version")
                    .output()
                    .context("smoke test failed: unable to execute downloaded binary")?;
                if !out.status.success() {
                    let _ = fs::remove_file(&staged_path);
                    bail!(
                        "smoke test failed for downloaded binary (exit {:?})",
                        out.status.code()
                    );
                }
            }

            let backup_path = PathBuf::from(format!("{}.prev", dest_bin.display()));
            install_staged_binary(&staged_path, &dest_bin, &backup_path)?;
            println!(
                "Updated {} to v{} (backup at {}). Restart `modesty serve` to activate.",
                dest_bin.display(),
                latest.version,
                backup_path.display()
            );
            Ok(())
        }

        UpdateAction::Publish {
            platform,
            version,
            version_code,
            channel,
            file,
            install_url,
            notes,
            mandatory,
            updates_dir,
            upload_url,
        } => {
            let published_by = std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .ok();
            if let Some(remote_base) = upload_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let client = build_http_client()?;
                let token = load_gateway_token(cfg);
                let trimmed = remote_base.trim_end_matches('/');
                if let Some(src_file) = file {
                    let fname = src_file
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| anyhow::anyhow!("invalid artifact filename"))?;
                    let body = fs::read(&src_file)
                        .with_context(|| format!("failed reading {}", src_file.display()))?;
                    let mut builder = client
                        .put(format!(
                            "{trimmed}/api/updates/upload/{platform}/{version}/{fname}"
                        ))
                        .query(&[
                            ("channel", channel.as_str()),
                            ("notes", notes.as_str()),
                            ("mandatory", if mandatory { "true" } else { "false" }),
                        ])
                        .body(body);
                    if let Some(vc) = version_code {
                        builder = builder.query(&[("version_code", vc.to_string())]);
                    }
                    if let Some(pb) = published_by.as_deref() {
                        builder = builder.query(&[("published_by", pb)]);
                    }
                    if let Some(tok) = token.as_deref() {
                        builder = builder.bearer_auth(tok);
                    }
                    let resp = builder.send().await?.error_for_status()?;
                    let json_val: serde_json::Value = resp.json().await?;
                    println!("{}", serde_json::to_string_pretty(&json_val)?);
                } else {
                    let mut builder =
                        client
                            .post(format!("{trimmed}/api/updates/publish"))
                            .json(&json!({
                                "platform": platform,
                                "version": version,
                                "version_code": version_code,
                                "channel": channel,
                                "install_url": install_url,
                                "release_notes": notes,
                                "published_by": published_by,
                                "mandatory": mandatory,
                            }));
                    if let Some(tok) = token.as_deref() {
                        builder = builder.bearer_auth(tok);
                    }
                    let resp = builder.send().await?.error_for_status()?;
                    let json_val: serde_json::Value = resp.json().await?;
                    println!("{}", serde_json::to_string_pretty(&json_val)?);
                }
                return Ok(());
            }

            let target_dir = updates_dir.unwrap_or_else(|| cfg.resolved_updates_dir());
            let artifact = publish_release(
                &target_dir,
                PublishReleaseInput {
                    platform,
                    channel,
                    version,
                    version_code,
                    source_file: file,
                    raw_bytes: None,
                    install_url,
                    release_notes: notes,
                    published_by,
                    mandatory,
                },
            )?;
            println!(
                "Published {} ({}) v{} to {}",
                artifact.platform,
                artifact.channel,
                artifact.version,
                target_dir.display()
            );
            if let Some(sha) = &artifact.sha256 {
                println!("SHA-256: {sha} ({} bytes)", artifact.bytes.unwrap_or(0));
            }
            if let Some(url) = &artifact.install_url {
                println!("Install URL: {url}");
            }
            Ok(())
        }
    }
}

/// Atomically replace `dest_bin` with `staged_path`, saving the previous binary to `backup_path`
/// and rolling back automatically if the final rename fails.
pub fn install_staged_binary(
    staged_path: &Path,
    dest_bin: &Path,
    backup_path: &Path,
) -> Result<()> {
    let had_existing = dest_bin.exists();
    if had_existing {
        let _ = fs::remove_file(backup_path);
        fs::copy(dest_bin, backup_path).with_context(|| {
            format!(
                "failed to back up {} -> {}",
                dest_bin.display(),
                backup_path.display()
            )
        })?;
    }

    #[cfg(windows)]
    {
        if had_existing {
            let old_swap = PathBuf::from(format!("{}.old", dest_bin.display()));
            let _ = fs::remove_file(&old_swap);
            fs::rename(dest_bin, &old_swap)?;
            if let Err(e) = fs::rename(staged_path, dest_bin) {
                let _ = fs::rename(&old_swap, dest_bin);
                return Err(e).context("failed moving new binary into place (rolled back)");
            }
            let _ = fs::remove_file(&old_swap);
            return Ok(());
        }
    }

    if let Err(e) = fs::rename(staged_path, dest_bin) {
        if had_existing && backup_path.exists() {
            let _ = fs::copy(backup_path, dest_bin);
        }
        let _ = fs::remove_file(staged_path);
        return Err(e).context("failed to replace binary (rolled back)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_staged_binary_backs_up_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("modesty");
        let staged = dir.path().join("modesty.staged");
        let backup = dir.path().join("modesty.prev");

        fs::write(&dest, b"old-bin").unwrap();
        fs::write(&staged, b"new-bin").unwrap();

        install_staged_binary(&staged, &dest, &backup).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new-bin");
        assert_eq!(fs::read(&backup).unwrap(), b"old-bin");
        assert!(!staged.exists());
    }
}
