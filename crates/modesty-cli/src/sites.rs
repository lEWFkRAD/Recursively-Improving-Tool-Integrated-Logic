//! `modesty sites` subcommand: list, create, pin, adopt, start, stop, restart, logs, rm, status.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use modesty_core::{
    AdoptSiteRequest, CreateSiteRequest, ModestyConfig, RouteMode, SiteExposure, SiteKind,
    SiteLogsResult, SiteView, SitesSnapshot, TailscaleHostStatus, TailscaleSitesManager,
};
use modesty_secrets::SecretRedactor;
use serde_json::{json, Value};

#[derive(Debug, Clone, Subcommand)]
pub enum SitesAction {
    /// Show Tailscale host status and capability summary
    Status {
        #[arg(long)]
        json: bool,
    },
    /// List managed, pinned, and auto-discovered Tailscale-hosted sites
    List {
        #[arg(long)]
        json: bool,
    },
    /// Host a static directory or reverse-proxy a local port over Tailscale Serve
    Create {
        /// Kebab-case slug identifier (e.g. 'groceries', 'budget-app')
        slug: String,
        /// Friendly display name shown in apps
        #[arg(long)]
        name: Option<String>,
        /// Short description
        #[arg(long)]
        description: Option<String>,
        /// Static directory to serve (defaults to ~/.modesty/sites/<slug>)
        #[arg(long)]
        dir: Option<String>,
        /// Local loopback port to reverse-proxy
        #[arg(long)]
        port: Option<u16>,
        /// Local loopback upstream URL (e.g. http://127.0.0.1:5173)
        #[arg(long)]
        upstream: Option<String>,
        /// Optional command for Modesty to supervise and auto-restart
        #[arg(long)]
        cmd: Option<String>,
        /// Working directory for the supervised command
        #[arg(long)]
        cwd: Option<String>,
        /// Auto-start supervised command when `modesty serve` boots
        #[arg(long)]
        auto_start: bool,
        /// Explicit Tailscale HTTPS port (auto-allocated 8500-8599 if omitted)
        #[arg(long)]
        https_port: Option<u16>,
        /// Optional subpath on port 443 (e.g. /sites/demo)
        #[arg(long)]
        path: Option<String>,
        /// Expose publicly via Tailscale Funnel (ports 443/8443/10000 only)
        #[arg(long)]
        funnel: bool,
        /// Pin to the top of the Sites list
        #[arg(long)]
        pin: bool,
        #[arg(long)]
        json: bool,
    },
    /// Pin/bookmark a Tailscale site hosted on another tailnet machine
    Pin {
        /// Kebab-case slug identifier
        slug: String,
        /// Full HTTPS (or tailnet HTTP) URL
        url: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Adopt an auto-discovered live `tailscale serve` route with a friendly name
    Adopt {
        /// Slug to assign
        slug: String,
        /// Live Tailscale HTTPS port
        #[arg(long)]
        https_port: u16,
        /// Live mount path (default '/')
        #[arg(long, default_value = "/")]
        path: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        pin: bool,
    },
    /// Start a managed Tailscale site (and its supervised process if configured)
    Start { slug: String },
    /// Stop a managed Tailscale site (turns off tailscale serve & stops process)
    Stop { slug: String },
    /// Restart a managed Tailscale site
    Restart { slug: String },
    /// Show recent logs for a supervised site process
    Logs {
        slug: String,
        #[arg(long, default_value_t = 80)]
        lines: usize,
    },
    /// Remove a site from the registry and turn off its Tailscale serve route
    #[command(alias = "delete", alias = "remove")]
    Rm {
        slug: String,
        /// Also delete managed ~/.modesty/sites/<slug> files
        #[arg(long)]
        delete_files: bool,
    },
}

fn daemon_endpoint(cfg: &ModestyConfig) -> (String, Option<String>) {
    let bind = cfg.bind_addr.trim();
    let base = if bind.starts_with("http://") || bind.starts_with("https://") {
        bind.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", bind.trim_end_matches('/'))
    };
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    let token = std::fs::read_to_string(data_dir.join("gateway_token"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (base, token)
}

async fn try_daemon_client(
    cfg: &ModestyConfig,
) -> Option<(reqwest::Client, String, Option<String>)> {
    let (base, token) = daemon_endpoint(cfg);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .ok()?;
    let ok = with_auth(client.get(format!("{base}/api/sites")), token.as_deref())
        .timeout(Duration::from_millis(800))
        .send()
        .await
        .ok()
        .is_some_and(|r| r.status().is_success());
    if ok {
        Some((client, base, token))
    } else {
        None
    }
}

fn with_auth(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token {
        Some(t) if !t.is_empty() => req.bearer_auth(t),
        _ => req,
    }
}

fn local_manager(cfg: &ModestyConfig) -> TailscaleSitesManager {
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    let redactor = Arc::new(RwLock::new(SecretRedactor::default_patterns()));
    TailscaleSitesManager::new(data_dir, redactor)
}

pub async fn run_sites_cmd(cfg: &ModestyConfig, action: SitesAction) -> Result<()> {
    match action {
        SitesAction::Status { json: as_json } => {
            let status: TailscaleHostStatus =
                if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                    let v: Value = with_auth(c.get(format!("{base}/api/sites")), tok.as_deref())
                        .send()
                        .await?
                        .json()
                        .await?;
                    serde_json::from_value(v["tailscale"].clone()).unwrap_or_default()
                } else {
                    local_manager(cfg).tailscale_status().await
                };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "Tailscale: {} ({})",
                    if status.online { "online" } else { "offline" },
                    status.backend_state
                );
                if let Some(dns) = &status.dns_name {
                    println!("Host DNS:  {dns}");
                }
                if let Some(tn) = &status.tailnet_name {
                    println!("Tailnet:   {tn}");
                }
                if !status.ips.is_empty() {
                    println!("IPs:       {}", status.ips.join(", "));
                }
                println!(
                    "Funnel:    {}",
                    if status.funnel_capable {
                        "capable"
                    } else {
                        "unavailable"
                    }
                );
                if let Some(err) = &status.error {
                    println!("Error:     {err}");
                }
            }
            Ok(())
        }
        SitesAction::List { json: as_json } => {
            let snap: SitesSnapshot = if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                let v: Value = with_auth(c.get(format!("{base}/api/sites")), tok.as_deref())
                    .send()
                    .await?
                    .json()
                    .await?;
                SitesSnapshot {
                    tailscale: serde_json::from_value(v["tailscale"].clone()).unwrap_or_default(),
                    next_port: v["next_port"].as_u64().unwrap_or(8500) as u16,
                    sites: serde_json::from_value(v["sites"].clone()).unwrap_or_default(),
                }
            } else {
                local_manager(cfg).list_snapshot().await
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
                return Ok(());
            }
            let host = snap
                .tailscale
                .dns_name
                .as_deref()
                .unwrap_or("(tailscale unavailable)");
            println!(
                "Tailscale Sites on {} (next port :{})\n",
                host, snap.next_port
            );
            if snap.sites.is_empty() {
                println!("No Tailscale-hosted sites yet. Create one with:");
                println!("  modesty sites create my-site --dir ./dist");
                println!("  modesty sites create my-app --port 5173 --cmd \"npm run dev\"");
                return Ok(());
            }
            for s in &snap.sites {
                print_site_line(s);
            }
            Ok(())
        }
        SitesAction::Create {
            slug,
            name,
            description,
            dir,
            port,
            upstream,
            cmd,
            cwd,
            auto_start,
            https_port,
            path,
            funnel,
            pin,
            json: as_json,
        } => {
            let kind = if port.is_some() || upstream.is_some() || cmd.is_some() {
                Some(SiteKind::Proxy)
            } else {
                Some(SiteKind::Static)
            };
            let route_mode = if path.is_some() && https_port.is_none() {
                Some(RouteMode::Path)
            } else {
                Some(RouteMode::Port)
            };
            let has_cmd = cmd.as_deref().is_some_and(|c| !c.trim().is_empty());
            let req = CreateSiteRequest {
                slug,
                name,
                description,
                icon: None,
                kind,
                route_mode,
                https_port,
                mount_path: path,
                exposure: Some(if funnel {
                    SiteExposure::Funnel
                } else {
                    SiteExposure::Tailnet
                }),
                confirm_funnel: funnel,
                source_dir: dir,
                html: None,
                files: None,
                upstream_url: upstream,
                local_port: port,
                external_url: None,
                command: cmd,
                cwd,
                auto_start: Some(auto_start || has_cmd),
                pinned: Some(pin),
                session_id: None,
            };
            let (site, via_daemon) = if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                let resp = with_auth(c.post(format!("{base}/api/sites")), tok.as_deref())
                    .json(&req)
                    .send()
                    .await?;
                let status = resp.status();
                let v: Value = resp.json().await?;
                if !status.is_success() || v["ok"] != Value::Bool(true) {
                    bail!("{}", v["error"].as_str().unwrap_or("failed to create site"));
                }
                (serde_json::from_value::<SiteView>(v["site"].clone())?, true)
            } else {
                let mgr = local_manager(cfg);
                (mgr.create_or_deploy(req, &cfg.policy).await?, false)
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&site)?);
            } else {
                print_site_line(&site);
                if has_cmd && !via_daemon {
                    println!(
                        "Note: `modesty serve` is not running; start `modesty serve` so Modesty supervises and auto-restarts this site's process."
                    );
                }
            }
            Ok(())
        }
        SitesAction::Pin {
            slug,
            url,
            name,
            description,
            json: as_json,
        } => {
            let req = CreateSiteRequest {
                slug,
                name,
                description,
                kind: Some(SiteKind::External),
                external_url: Some(url),
                pinned: Some(true),
                ..Default::default()
            };
            let site: SiteView = if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                let resp = with_auth(c.post(format!("{base}/api/sites")), tok.as_deref())
                    .json(&req)
                    .send()
                    .await?;
                let status = resp.status();
                let v: Value = resp.json().await?;
                if !status.is_success() || v["ok"] != Value::Bool(true) {
                    bail!("{}", v["error"].as_str().unwrap_or("failed to pin site"));
                }
                serde_json::from_value(v["site"].clone())?
            } else {
                local_manager(cfg)
                    .create_or_deploy(req, &cfg.policy)
                    .await?
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&site)?);
            } else {
                print_site_line(&site);
            }
            Ok(())
        }
        SitesAction::Adopt {
            slug,
            https_port,
            path,
            name,
            description,
            pin,
        } => {
            let req = AdoptSiteRequest {
                https_port,
                mount_path: path,
                slug,
                name,
                description,
                icon: None,
                pinned: pin,
            };
            let site: SiteView = if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                let resp = with_auth(c.post(format!("{base}/api/sites/adopt")), tok.as_deref())
                    .json(&req)
                    .send()
                    .await?;
                let status = resp.status();
                let v: Value = resp.json().await?;
                if !status.is_success() || v["ok"] != Value::Bool(true) {
                    bail!("{}", v["error"].as_str().unwrap_or("failed to adopt route"));
                }
                serde_json::from_value(v["site"].clone())?
            } else {
                local_manager(cfg).adopt_discovered(req).await?
            };
            print_site_line(&site);
            Ok(())
        }
        SitesAction::Start { slug } => {
            let site = site_lifecycle(cfg, &slug, "start").await?;
            print_site_line(&site);
            Ok(())
        }
        SitesAction::Stop { slug } => {
            let site = site_lifecycle(cfg, &slug, "stop").await?;
            print_site_line(&site);
            Ok(())
        }
        SitesAction::Restart { slug } => {
            let site = site_lifecycle(cfg, &slug, "restart").await?;
            print_site_line(&site);
            Ok(())
        }
        SitesAction::Logs { slug, lines } => {
            let logs: SiteLogsResult = if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                let resp = with_auth(
                    c.get(format!("{base}/api/sites/{slug}/logs?lines={lines}")),
                    tok.as_deref(),
                )
                .send()
                .await?;
                let status = resp.status();
                let v: Value = resp.json().await?;
                if !status.is_success() || v["ok"] != Value::Bool(true) {
                    bail!("{}", v["error"].as_str().unwrap_or("failed to read logs"));
                }
                SiteLogsResult {
                    id: v["id"].as_str().unwrap_or(&slug).to_string(),
                    lines: serde_json::from_value(v["lines"].clone()).unwrap_or_default(),
                    total_lines: v["total_lines"].as_u64().unwrap_or(0) as usize,
                    log_path: v["log_path"].as_str().unwrap_or("").to_string(),
                    running: v["running"].as_bool().unwrap_or(false),
                    process: serde_json::from_value(v["process"].clone()).ok(),
                }
            } else {
                local_manager(cfg).site_logs(&slug, lines).await?
            };
            if logs.lines.is_empty() {
                println!("(no logs yet for '{slug}'; log file: {})", logs.log_path);
            } else {
                for line in &logs.lines {
                    println!("{line}");
                }
            }
            Ok(())
        }
        SitesAction::Rm { slug, delete_files } => {
            if let Some((c, base, tok)) = try_daemon_client(cfg).await {
                let resp = with_auth(
                    c.delete(format!(
                        "{base}/api/sites/{slug}?delete_files={delete_files}"
                    )),
                    tok.as_deref(),
                )
                .send()
                .await?;
                let status = resp.status();
                let v: Value = resp.json().await?;
                if !status.is_success() || v["ok"] != Value::Bool(true) {
                    bail!("{}", v["error"].as_str().unwrap_or("failed to remove site"));
                }
            } else {
                local_manager(cfg).remove_site(&slug, delete_files).await?;
            }
            println!("Removed site '{slug}'");
            Ok(())
        }
    }
}

async fn site_lifecycle(cfg: &ModestyConfig, slug: &str, op: &str) -> Result<SiteView> {
    if let Some((c, base, tok)) = try_daemon_client(cfg).await {
        let resp = with_auth(
            c.post(format!("{base}/api/sites/{slug}/{op}")),
            tok.as_deref(),
        )
        .json(&json!({}))
        .send()
        .await
        .with_context(|| format!("failed to {op} site '{slug}' via daemon"))?;
        let status = resp.status();
        let v: Value = resp.json().await?;
        if !status.is_success() || v["ok"] != Value::Bool(true) {
            bail!("{}", v["error"].as_str().unwrap_or("site operation failed"));
        }
        return Ok(serde_json::from_value(v["site"].clone())?);
    }
    let mgr = local_manager(cfg);
    match op {
        "start" => mgr.start_site(slug, &cfg.policy).await,
        "stop" => mgr.stop_site(slug).await,
        "restart" => mgr.restart_site(slug, &cfg.policy).await,
        _ => bail!("unknown op '{op}'"),
    }
}

fn print_site_line(s: &SiteView) {
    let dot = if s.serving { "●" } else { "○" };
    let exp = match s.exposure {
        SiteExposure::Funnel => "FUNNEL",
        SiteExposure::Tailnet => "tailnet",
    };
    let src = match s.source {
        modesty_core::SiteSource::Managed => "managed",
        modesty_core::SiteSource::Pinned => "pinned",
        modesty_core::SiteSource::Discovered => "discovered",
    };
    let proc_note = s
        .process
        .as_ref()
        .map(|p| format!(" [proc:{:?}]", p.state))
        .unwrap_or_default();
    println!(
        "{dot} {:<20} {:<10} {:<8} {:<10} {}{}",
        s.id,
        src,
        s.kind.as_str(),
        exp,
        s.url,
        proc_note
    );
}
