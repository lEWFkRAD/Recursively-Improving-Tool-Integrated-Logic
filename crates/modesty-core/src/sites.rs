//! Tailscale-hosted sites manager, live discovery, and local dev-server supervision.
//!
//! Enables Modesty (via the `tailscale_site` builtin tool, `/api/sites` REST API,
//! CLI `modesty sites`, Desktop, PWA, TUI, iOS, and Android apps) to:
//! - Host static directories or inline HTML/file bundles over `tailscale serve`
//! - Reverse-proxy local loopback web apps over `tailscale serve` (with optional
//!   auto-restarting process supervision and secret-redacted logs)
//! - Auto-discover existing live `tailscale serve` routes on the current host
//! - Pin/bookmark Tailscale sites hosted on other tailnet nodes (e.g. SHATNER)
//!
//! Safety invariants:
//! - Tailnet-only by default (`exposure = "tailnet"`). Public Funnel requires
//!   explicit opt-in (`confirm_funnel = true`) and a Funnel-allowed port (443, 8443, 10000).
//! - Proxy upstreams are strictly loopback-only (`127.0.0.1`, `localhost`, `[::1]`),
//!   may never target Modesty's own host service ports (`DENIED_PROXY_UPSTREAM_PORTS`),
//!   and proxy sites are never Funnel-exposed: a proxy makes its upstream see an
//!   on-box loopback caller, a trust tier reserved for local processes.
//! - Static directories forbid sensitive credential paths (`.ssh`, `.gnupg`, `.kube`,
//!   `.aws`, and Modesty's data directory outside `<data_dir>/sites/<slug>`).
//! - Supervised commands are evaluated against `EffectPolicy::deny_command_patterns`
//!   and their logs are scrubbed through the shared `SecretRedactor`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use modesty_effects::{EffectDecision, EffectPolicy, EffectRequest};
use modesty_llm::BoxFuture;
use modesty_secrets::SecretRedactor;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{oneshot, Mutex, RwLock};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use url::Url;

pub const DEFAULT_SITE_PORT_START: u16 = 8500;
pub const DEFAULT_SITE_PORT_END: u16 = 8599;
pub const ALLOWED_FUNNEL_PORTS: [u16; 3] = [443, 8443, 10000];
/// Loopback ports owned by Modesty's own host services. Proxy sites must never
/// target them: a proxy makes the upstream see an on-box loopback caller, which
/// is exactly the trust tier these services reserve for local processes.
pub const DENIED_PROXY_UPSTREAM_PORTS: &[u16] = &[
    8010, // Basalt door
    8011, // Basalt engine (legacy direct port)
    8012, // Barbatos engine
    8015, // Qwen4 decision adapter
    8120, // speech-to-text backend
    8790, // Modesty gateway
    8792, // Kindle Scribe notebook bridge
    8793, // Modesty demo gateway
    8795, // Modesty relay
    8800, // peer Modesty gateway (Darbey)
];
const MAX_SITE_FILES: usize = 128;
const MAX_SITE_FILE_BYTES: usize = 5 * 1024 * 1024;
const MAX_LOG_RING_LINES: usize = 400;
const TAILSCALE_CMD_TIMEOUT_SECS: u64 = 12;
const RESERVED_SLUGS: &[&str] = &[
    "status", "adopt", "new", "create", "pin", "all", "list", "logs", "start", "stop", "restart",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteKind {
    Static,
    Proxy,
    External,
}

impl SiteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Proxy => "proxy",
            Self::External => "external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteMode {
    Port,
    Path,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SiteExposure {
    #[default]
    Tailnet,
    Funnel,
}

impl SiteExposure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tailnet => "tailnet",
            Self::Funnel => "funnel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteSource {
    Managed,
    Pinned,
    Discovered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteProcessState {
    Stopped,
    Starting,
    Running,
    Restarting,
    Crashed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteProcessStatus {
    pub state: SiteProcessState,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub started_at: Option<String>,
    pub last_exit_code: Option<i32>,
    pub last_error: Option<String>,
}

impl Default for SiteProcessStatus {
    fn default() -> Self {
        Self {
            state: SiteProcessState::Stopped,
            pid: None,
            restarts: 0,
            started_at: None,
            last_exit_code: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TailscaleHostStatus {
    pub available: bool,
    pub online: bool,
    pub backend_state: String,
    pub dns_name: Option<String>,
    pub hostname: Option<String>,
    pub tailnet_name: Option<String>,
    pub ips: Vec<String>,
    pub funnel_capable: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiveServeRoute {
    pub host: String,
    pub https_port: u16,
    pub mount_path: String,
    pub target_kind: String,
    pub target: String,
    pub exposure: SiteExposure,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_site_icon")]
    pub icon: String,
    pub kind: SiteKind,
    pub route_mode: RouteMode,
    #[serde(default)]
    pub https_port: Option<u16>,
    #[serde(default = "default_mount_path")]
    pub mount_path: String,
    #[serde(default)]
    pub exposure: SiteExposure,
    #[serde(default)]
    pub source_dir: Option<String>,
    #[serde(default)]
    pub upstream_url: Option<String>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub adopted: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_site_icon() -> String {
    "globe".to_string()
}

fn default_mount_path() -> String {
    "/".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SitesStoreFile {
    #[serde(default = "default_store_version")]
    version: u32,
    #[serde(default)]
    sites: Vec<SiteRecord>,
}

fn default_store_version() -> u32 {
    1
}

impl Default for SitesStoreFile {
    fn default() -> Self {
        Self {
            version: 1,
            sites: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub kind: SiteKind,
    pub route_mode: RouteMode,
    pub source: SiteSource,
    pub managed: bool,
    pub adopted: bool,
    pub pinned: bool,
    pub https_port: Option<u16>,
    pub mount_path: String,
    pub exposure: SiteExposure,
    pub url: String,
    pub serving: bool,
    pub source_dir: Option<String>,
    pub upstream_url: Option<String>,
    pub external_url: Option<String>,
    pub live_target: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub auto_start: bool,
    pub has_command: bool,
    pub process: Option<SiteProcessStatus>,
    pub session_id: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SitesSnapshot {
    pub tailscale: TailscaleHostStatus,
    pub next_port: u16,
    pub sites: Vec<SiteView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreateSiteRequest {
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    /// "static", "proxy", or "external" (auto-inferred if omitted)
    #[serde(default)]
    pub kind: Option<SiteKind>,
    /// "port" (default) or "path" (port 443 subpath)
    #[serde(default)]
    pub route_mode: Option<RouteMode>,
    #[serde(default)]
    pub https_port: Option<u16>,
    #[serde(default)]
    pub mount_path: Option<String>,
    #[serde(default)]
    pub exposure: Option<SiteExposure>,
    #[serde(default)]
    pub confirm_funnel: bool,
    #[serde(default)]
    pub source_dir: Option<String>,
    /// Convenience inline index.html for one-shot static site creation
    #[serde(default)]
    pub html: Option<String>,
    /// Relative path -> content map written into `<data_dir>/sites/<slug>/`
    #[serde(default)]
    pub files: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub upstream_url: Option<String>,
    #[serde(default)]
    pub local_port: Option<u16>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub auto_start: Option<bool>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateSiteRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub auto_start: Option<bool>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub files: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptSiteRequest {
    pub https_port: u16,
    #[serde(default = "default_mount_path")]
    pub mount_path: String,
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteLogsResult {
    pub id: String,
    pub lines: Vec<String>,
    pub total_lines: usize,
    pub log_path: String,
    pub running: bool,
    pub process: Option<SiteProcessStatus>,
}

// ---------------------------------------------------------------------------
// Tailscale CLI Runner abstraction (testable offline)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TailscaleCmdOutput {
    pub success: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait TailscaleRunner: Send + Sync {
    fn run<'a>(&'a self, args: &'a [String]) -> BoxFuture<'a, Result<TailscaleCmdOutput>>;
}

pub struct SystemTailscaleRunner;

impl SystemTailscaleRunner {
    fn resolve_binary() -> PathBuf {
        if let Ok(explicit) = std::env::var("MODESTY_TAILSCALE_BIN") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let win_default = PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe");
            if win_default.exists() {
                return win_default;
            }
            PathBuf::from("tailscale")
        }
        #[cfg(target_os = "macos")]
        {
            for cand in [
                "/opt/homebrew/bin/tailscale",
                "/usr/local/bin/tailscale",
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            ] {
                if Path::new(cand).exists() {
                    return PathBuf::from(cand);
                }
            }
            PathBuf::from("tailscale")
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for cand in ["/usr/bin/tailscale", "/usr/local/bin/tailscale"] {
                if Path::new(cand).exists() {
                    return PathBuf::from(cand);
                }
            }
            PathBuf::from("tailscale")
        }
    }
}

impl TailscaleRunner for SystemTailscaleRunner {
    fn run<'a>(&'a self, args: &'a [String]) -> BoxFuture<'a, Result<TailscaleCmdOutput>> {
        Box::pin(async move {
            let bin = Self::resolve_binary();
            let mut cmd = tokio::process::Command::new(&bin);
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let fut = cmd.output();
            let output = tokio::time::timeout(Duration::from_secs(TAILSCALE_CMD_TIMEOUT_SECS), fut)
                .await
                .map_err(|_| {
                    anyhow!("tailscale command timed out after {TAILSCALE_CMD_TIMEOUT_SECS}s")
                })?
                .with_context(|| {
                    format!("failed to execute tailscale binary '{}'", bin.display())
                })?;
            Ok(TailscaleCmdOutput {
                success: output.status.success(),
                code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Validation & Formatting Helpers
// ---------------------------------------------------------------------------

pub fn validate_slug(raw: &str) -> Result<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 48 {
        bail!("site slug must be 1..=48 characters (lowercase letters, digits, hyphens)");
    }
    if RESERVED_SLUGS.contains(&s.as_str()) {
        bail!("site slug '{s}' is reserved");
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        bail!("site slug '{s}' must start and end with a letter or digit");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        bail!("site slug '{s}' may only contain lowercase letters, digits, and hyphens");
    }
    if s.contains("--") {
        bail!("site slug '{s}' cannot contain consecutive hyphens");
    }
    Ok(s)
}

pub fn validate_mount_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok("/".to_string());
    }
    if !trimmed.starts_with('/') {
        bail!("mount_path must start with '/' (got '{trimmed}')");
    }
    if trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("mount_path contains forbidden characters: '{trimmed}'");
    }
    let normalized = trimmed.trim_end_matches('/');
    if normalized.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(normalized.to_string())
    }
}

pub fn validate_loopback_upstream(raw: &str) -> Result<(String, u16)> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("upstream_url cannot be empty");
    }
    let candidate = if trimmed.chars().all(|c| c.is_ascii_digit()) {
        let port: u16 = trimmed
            .parse()
            .map_err(|_| anyhow!("invalid local port '{trimmed}'"))?;
        if port == 0 {
            bail!("local port must be >= 1");
        }
        format!("http://127.0.0.1:{port}")
    } else if !trimmed.contains("://") {
        format!("http://{trimmed}")
    } else {
        trimmed.to_string()
    };

    let parsed = Url::parse(&candidate).with_context(|| format!("invalid upstream_url '{raw}'"))?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https" | "https+insecure") {
        bail!("upstream_url scheme must be http, https, or https+insecure (got '{scheme}')");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("upstream_url must not contain embedded credentials");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("upstream_url missing host"))?;
    if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        bail!(
            "proxy upstream_url must target loopback (127.0.0.1, localhost, or ::1); got '{host}'"
        );
    }
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow!("upstream_url missing port"))?;
    if port == 0 {
        bail!("upstream_url port must be >= 1");
    }
    if DENIED_PROXY_UPSTREAM_PORTS.contains(&port) {
        bail!(
            "proxy upstream port {port} belongs to one of Modesty's own host services and cannot be proxied"
        );
    }
    Ok((candidate, port))
}

pub fn validate_external_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("external_url cannot be empty");
    }
    let parsed = Url::parse(trimmed).with_context(|| format!("invalid external_url '{raw}'"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("external_url must not contain embedded credentials");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("external_url missing host"))?
        .to_ascii_lowercase();
    let is_tailnet_host = host.ends_with(".ts.net") || is_tailscale_cgnat_ip(&host);
    match parsed.scheme() {
        "https" => {}
        "http" if is_tailnet_host => {}
        other => {
            bail!(
                "external_url must use https:// (or http:// for *.ts.net / 100.64.0.0/10 tailnet hosts); got '{other}://'"
            );
        }
    }
    Ok(trimmed.to_string())
}

fn is_tailscale_cgnat_ip(host: &str) -> bool {
    let Ok(ip) = host.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    let oct = ip.octets();
    oct[0] == 100 && (64..=127).contains(&oct[1])
}

pub fn is_sensitive_static_dir(
    path: &Path,
    data_dir: &Path,
    allowed_site_dir: Option<&Path>,
) -> bool {
    let normalized = modesty_effects::normalize_lexical(path);
    let data_norm = modesty_effects::normalize_lexical(data_dir);
    let sites_root = data_norm.join("sites");

    // Inside data_dir: ONLY allow <data_dir>/sites/<slug> (never vault.enc / master.key / sessions.db)
    if normalized == data_norm || normalized.starts_with(&data_norm) {
        if let Some(allowed) = allowed_site_dir {
            let allowed_norm = modesty_effects::normalize_lexical(allowed);
            if normalized == allowed_norm || normalized.starts_with(&allowed_norm) {
                return false;
            }
        }
        // Allow subdirectories under <data_dir>/sites/<something> (not sites root itself)
        if normalized.starts_with(&sites_root) && normalized != sites_root {
            return false;
        }
        return true;
    }

    // Reject root / system dirs
    if normalized.parent().is_none() {
        return true;
    }
    let lower = normalized.to_string_lossy().to_ascii_lowercase();
    for forbidden_prefix in ["/etc", "/proc", "/sys", "/dev", "/root/.ssh", "c:\\windows"] {
        if lower == forbidden_prefix
            || lower.starts_with(&format!("{forbidden_prefix}/"))
            || lower.starts_with(&format!("{forbidden_prefix}\\"))
        {
            return true;
        }
    }
    for comp in normalized.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy().to_ascii_lowercase();
            if matches!(
                s.as_str(),
                ".ssh" | ".gnupg" | ".kube" | ".aws" | ".secrets" | ".modesty"
            ) {
                return true;
            }
        }
    }
    false
}

pub fn validate_static_dir(
    raw: &str,
    data_dir: &Path,
    allowed_site_dir: Option<&Path>,
) -> Result<PathBuf> {
    let expanded = crate::config::ModestyConfig::expand_path(raw.trim());
    if expanded.as_os_str().is_empty() {
        bail!("source_dir cannot be empty");
    }
    let candidate = if expanded.exists() {
        std::fs::canonicalize(&expanded)
            .with_context(|| format!("failed to canonicalize '{}'", expanded.display()))?
    } else {
        modesty_effects::normalize_lexical(&expanded)
    };
    if is_sensitive_static_dir(&candidate, data_dir, allowed_site_dir) {
        bail!(
            "refusing to serve sensitive directory '{}'",
            candidate.display()
        );
    }
    if candidate.exists() && !candidate.is_dir() {
        bail!("source_dir '{}' is not a directory", candidate.display());
    }
    Ok(candidate)
}

pub fn sanitize_rel_site_file(rel: &str) -> Result<PathBuf> {
    let trimmed = rel.trim().trim_start_matches("./");
    if trimmed.is_empty() || trimmed.len() > 240 {
        bail!("invalid site file path '{rel}'");
    }
    if trimmed.contains('\\') || trimmed.contains('\0') {
        bail!("site file path '{rel}' contains invalid characters");
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        bail!("site file path '{rel}' must be relative");
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => bail!("site file path '{rel}' cannot contain traversal segments"),
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("invalid empty site file path '{rel}'");
    }
    Ok(clean)
}

pub fn check_command_allowed(policy: &EffectPolicy, command: &str) -> Result<()> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let req = EffectRequest::ExecCommand {
        command: trimmed.to_string(),
        cwd: None,
        timeout_secs: None,
    };
    if matches!(policy.evaluate(&req), EffectDecision::Deny) {
        bail!("site command rejected by Modesty hard-deny safety policy");
    }
    Ok(())
}

pub fn format_tailscale_url(dns_name: &str, https_port: u16, mount_path: &str) -> String {
    let host = dns_name.trim().trim_end_matches('.');
    let path = if mount_path.is_empty() || mount_path == "/" {
        ""
    } else {
        mount_path
    };
    if https_port == 443 {
        format!("https://{host}{path}")
    } else {
        format!("https://{host}:{https_port}{path}")
    }
}

pub fn parse_tailscale_status_json(raw: &str) -> Result<TailscaleHostStatus> {
    let v: Value =
        serde_json::from_str(raw).context("failed to parse `tailscale status --json`")?;
    let backend_state = v
        .get("BackendState")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let self_obj = v.get("Self");
    let dns_name = self_obj
        .and_then(|s| s.get("DNSName"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim().trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());
    let hostname = self_obj
        .and_then(|s| s.get("HostName"))
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let online = self_obj
        .and_then(|s| s.get("Online"))
        .and_then(|x| x.as_bool())
        .unwrap_or(backend_state.eq_ignore_ascii_case("Running"));
    let ips = self_obj
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let tailnet_name = v
        .get("CurrentTailnet")
        .and_then(|t| t.get("Name").or_else(|| t.get("MagicDNSSuffix")))
        .and_then(|x| x.as_str())
        .or_else(|| v.get("MagicDNSSuffix").and_then(|x| x.as_str()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let funnel_capable = self_obj
        .and_then(|s| s.get("CapMap"))
        .and_then(|m| m.as_object())
        .map(|obj| {
            obj.keys()
                .any(|k| k == "funnel" || k.contains("/cap/funnel-ports"))
        })
        .unwrap_or(false);

    Ok(TailscaleHostStatus {
        available: true,
        online: online && backend_state.eq_ignore_ascii_case("Running"),
        backend_state,
        dns_name,
        hostname,
        tailnet_name,
        ips,
        funnel_capable,
        error: None,
    })
}

pub fn parse_serve_status_json(raw: &str) -> Result<Vec<LiveServeRoute>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
        return Ok(Vec::new());
    }
    let v: Value =
        serde_json::from_str(trimmed).context("failed to parse `tailscale serve status --json`")?;
    let allow_funnel: HashSet<String> = v
        .get("AllowFunnel")
        .and_then(|x| x.as_object())
        .map(|obj| {
            obj.iter()
                .filter(|(_, val)| val.as_bool() == Some(true))
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let mut routes = Vec::new();
    let Some(web) = v.get("Web").and_then(|x| x.as_object()) else {
        return Ok(routes);
    };

    for (host_port, spec) in web {
        let (host, port) = split_host_port(host_port);
        let exposure = if allow_funnel.contains(&host_port.to_ascii_lowercase()) {
            SiteExposure::Funnel
        } else {
            SiteExposure::Tailnet
        };
        let Some(handlers) = spec.get("Handlers").and_then(|x| x.as_object()) else {
            continue;
        };
        for (mount_path, handler) in handlers {
            let norm_mount = validate_mount_path(mount_path).unwrap_or_else(|_| "/".to_string());
            let (target_kind, target) =
                if let Some(p) = handler.get("Proxy").and_then(|x| x.as_str()) {
                    ("proxy".to_string(), p.to_string())
                } else if let Some(p) = handler.get("Path").and_then(|x| x.as_str()) {
                    ("static".to_string(), p.to_string())
                } else if let Some(t) = handler.get("Text").and_then(|x| x.as_str()) {
                    ("text".to_string(), t.to_string())
                } else {
                    ("unknown".to_string(), String::new())
                };
            let url = format_tailscale_url(&host, port, &norm_mount);
            routes.push(LiveServeRoute {
                host: host.clone(),
                https_port: port,
                mount_path: norm_mount,
                target_kind,
                target,
                exposure,
                url,
            });
        }
    }
    routes.sort_by(|a, b| {
        a.https_port
            .cmp(&b.https_port)
            .then_with(|| a.mount_path.cmp(&b.mount_path))
    });
    Ok(routes)
}

fn split_host_port(raw: &str) -> (String, u16) {
    if let Some((h, p)) = raw.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return (h.trim_end_matches('.').to_string(), port);
        }
    }
    (raw.trim_end_matches('.').to_string(), 443)
}

fn route_matches_record(rec: &SiteRecord, route: &LiveServeRoute) -> bool {
    let rec_port = rec.https_port.unwrap_or(443);
    let rec_mount = if rec.mount_path.is_empty() {
        "/"
    } else {
        rec.mount_path.as_str()
    };
    route.https_port == rec_port && route.mount_path == rec_mount
}

fn slug_from_discovered(route: &LiveServeRoute) -> String {
    let base = if route.mount_path != "/" {
        let seg = route
            .mount_path
            .trim_start_matches('/')
            .replace('/', "-")
            .to_ascii_lowercase();
        format!("ts-{}-{seg}", route.https_port)
    } else {
        format!("ts-{}", route.https_port)
    };
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    clean.trim_matches('-').to_string()
}

fn friendly_name_from_discovered(route: &LiveServeRoute) -> String {
    if route.mount_path != "/" {
        let seg = route.mount_path.trim_start_matches('/');
        if route.https_port == 443 {
            format!("/{seg}")
        } else {
            format!(":{}/{seg}", route.https_port)
        }
    } else if route.target_kind == "static" {
        Path::new(&route.target)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| format!("{s} (:{})", route.https_port))
            .unwrap_or_else(|| format!("Port {}", route.https_port))
    } else if route.https_port == 443 {
        "Tailnet Root (:443)".to_string()
    } else {
        format!("Port {}", route.https_port)
    }
}

fn allocate_next_port(records: &[SiteRecord], live: &[LiveServeRoute]) -> u16 {
    let mut used: HashSet<u16> = HashSet::new();
    for r in records {
        if let Some(p) = r.https_port {
            used.insert(p);
        }
    }
    for l in live {
        used.insert(l.https_port);
    }
    for p in DEFAULT_SITE_PORT_START..=DEFAULT_SITE_PORT_END {
        if !used.contains(&p) {
            return p;
        }
    }
    // Fallback outside default band
    for p in 8600..=8999 {
        if !used.contains(&p) && p != 8790 && p != 8765 {
            return p;
        }
    }
    DEFAULT_SITE_PORT_START
}

// ---------------------------------------------------------------------------
// Process Supervision State
// ---------------------------------------------------------------------------

struct SupervisedProcess {
    status: Arc<RwLock<SiteProcessStatus>>,
    logs: Arc<RwLock<VecDeque<String>>>,
    log_path: PathBuf,
    stop_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

// ---------------------------------------------------------------------------
// TailscaleSitesManager
// ---------------------------------------------------------------------------

pub struct TailscaleSitesManager {
    data_dir: PathBuf,
    store_path: PathBuf,
    sites_root: PathBuf,
    logs_root: PathBuf,
    redactor: Arc<StdRwLock<SecretRedactor>>,
    runner: Arc<dyn TailscaleRunner>,
    store_lock: Mutex<()>,
    supervisors: Mutex<HashMap<String, SupervisedProcess>>,
}

impl TailscaleSitesManager {
    pub fn new(data_dir: PathBuf, redactor: Arc<StdRwLock<SecretRedactor>>) -> Self {
        Self::with_runner(data_dir, redactor, Arc::new(SystemTailscaleRunner))
    }

    pub fn with_runner(
        data_dir: PathBuf,
        redactor: Arc<StdRwLock<SecretRedactor>>,
        runner: Arc<dyn TailscaleRunner>,
    ) -> Self {
        let store_path = data_dir.join("sites.json");
        let sites_root = data_dir.join("sites");
        let logs_root = data_dir.join("sites-logs");
        Self {
            data_dir,
            store_path,
            sites_root,
            logs_root,
            redactor,
            runner,
            store_lock: Mutex::new(()),
            supervisors: Mutex::new(HashMap::new()),
        }
    }

    pub fn sites_root(&self) -> &Path {
        &self.sites_root
    }

    fn load_store_unlocked(&self) -> SitesStoreFile {
        let Ok(raw) = std::fs::read_to_string(&self.store_path) else {
            return SitesStoreFile::default();
        };
        serde_json::from_str::<SitesStoreFile>(&raw).unwrap_or_default()
    }

    fn save_store_unlocked(&self, store: &SitesStoreFile) -> Result<()> {
        if let Some(parent) = self.store_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(store)?;
        let tmp = self.store_path.with_extension("json.tmp");
        std::fs::write(&tmp, &body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.store_path)?;
        Ok(())
    }

    pub async fn tailscale_status(&self) -> TailscaleHostStatus {
        let args = vec!["status".to_string(), "--json".to_string()];
        match self.runner.run(&args).await {
            Ok(out) if out.success => match parse_tailscale_status_json(&out.stdout) {
                Ok(st) => st,
                Err(e) => TailscaleHostStatus {
                    available: true,
                    online: false,
                    error: Some(format!("failed to parse tailscale status: {e}")),
                    ..Default::default()
                },
            },
            Ok(out) => TailscaleHostStatus {
                available: true,
                online: false,
                error: Some(format!(
                    "tailscale status failed (exit {}): {}",
                    out.code,
                    out.stderr.trim()
                )),
                ..Default::default()
            },
            Err(e) => TailscaleHostStatus {
                available: false,
                online: false,
                error: Some(e.to_string()),
                ..Default::default()
            },
        }
    }

    pub async fn live_serve_routes(&self) -> Result<Vec<LiveServeRoute>> {
        let args = vec![
            "serve".to_string(),
            "status".to_string(),
            "--json".to_string(),
        ];
        let out = self.runner.run(&args).await?;
        if !out.success {
            let err_txt = out.stderr.trim();
            if err_txt.is_empty() && out.stdout.trim().is_empty() {
                return Ok(Vec::new());
            }
            bail!(
                "tailscale serve status failed (exit {}): {err_txt}",
                out.code
            );
        }
        parse_serve_status_json(&out.stdout)
    }

    pub async fn list_snapshot(&self) -> SitesSnapshot {
        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let records = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked().sites
        };
        let next_port = allocate_next_port(&records, &live);
        let sup_statuses = self.snapshot_process_statuses().await;
        let dns_fallback = ts
            .dns_name
            .as_deref()
            .or_else(|| live.first().map(|r| r.host.as_str()))
            .unwrap_or("localhost");

        let mut matched_live: HashSet<usize> = HashSet::new();
        let mut views: Vec<SiteView> = Vec::new();

        for rec in &records {
            let live_match = if rec.kind == SiteKind::External {
                None
            } else {
                live.iter()
                    .enumerate()
                    .find(|(_, r)| route_matches_record(rec, r))
            };
            if let Some((idx, _)) = live_match {
                matched_live.insert(idx);
            }
            let view = self.record_to_view(
                rec,
                live_match.map(|(_, r)| r),
                dns_fallback,
                sup_statuses.get(&rec.id).cloned(),
            );
            views.push(view);
        }

        // Append auto-discovered unmanaged live routes
        for (idx, route) in live.iter().enumerate() {
            if matched_live.contains(&idx) {
                continue;
            }
            let kind = if route.target_kind == "static" {
                SiteKind::Static
            } else {
                SiteKind::Proxy
            };
            let route_mode = if route.https_port == 443 && route.mount_path != "/" {
                RouteMode::Path
            } else {
                RouteMode::Port
            };
            let id = slug_from_discovered(route);
            let name = friendly_name_from_discovered(route);
            views.push(SiteView {
                id,
                name,
                description: format!(
                    "Live Tailscale serve ({} -> {})",
                    route.target_kind, route.target
                ),
                icon: if kind == SiteKind::Static {
                    "folder".to_string()
                } else {
                    "server".to_string()
                },
                kind,
                route_mode,
                source: SiteSource::Discovered,
                managed: false,
                adopted: false,
                pinned: false,
                https_port: Some(route.https_port),
                mount_path: route.mount_path.clone(),
                exposure: route.exposure,
                url: route.url.clone(),
                serving: true,
                source_dir: if kind == SiteKind::Static {
                    Some(route.target.clone())
                } else {
                    None
                },
                upstream_url: if kind == SiteKind::Proxy {
                    Some(route.target.clone())
                } else {
                    None
                },
                external_url: None,
                live_target: Some(route.target.clone()),
                command: None,
                cwd: None,
                auto_start: false,
                has_command: false,
                process: None,
                session_id: None,
                created_at: None,
                updated_at: None,
            });
        }

        views.sort_by(|a, b| {
            let tier = |s: &SiteView| -> u8 {
                if s.pinned {
                    0
                } else if s.source == SiteSource::Managed && s.serving {
                    1
                } else if s.source == SiteSource::Pinned {
                    2
                } else if s.source == SiteSource::Managed {
                    3
                } else {
                    4
                }
            };
            tier(a).cmp(&tier(b)).then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
        });

        SitesSnapshot {
            tailscale: ts,
            next_port,
            sites: views,
        }
    }

    pub async fn get_site(&self, id: &str) -> Option<SiteView> {
        let snap = self.list_snapshot().await;
        snap.sites.into_iter().find(|s| s.id == id)
    }

    fn record_to_view(
        &self,
        rec: &SiteRecord,
        live: Option<&LiveServeRoute>,
        dns_fallback: &str,
        proc_status: Option<SiteProcessStatus>,
    ) -> SiteView {
        let has_command = rec.command.as_deref().is_some_and(|c| !c.trim().is_empty());
        let process = if has_command {
            Some(proc_status.unwrap_or_default())
        } else {
            None
        };
        let (url, serving, source, managed, exposure) = match rec.kind {
            SiteKind::External => (
                rec.external_url.clone().unwrap_or_default(),
                true,
                SiteSource::Pinned,
                false,
                rec.exposure,
            ),
            SiteKind::Static | SiteKind::Proxy => {
                let u = live.map(|l| l.url.clone()).unwrap_or_else(|| {
                    format_tailscale_url(
                        dns_fallback,
                        rec.https_port.unwrap_or(443),
                        &rec.mount_path,
                    )
                });
                let exp = live.map(|l| l.exposure).unwrap_or(rec.exposure);
                (u, live.is_some(), SiteSource::Managed, true, exp)
            }
        };
        SiteView {
            id: rec.id.clone(),
            name: rec.name.clone(),
            description: rec.description.clone(),
            icon: rec.icon.clone(),
            kind: rec.kind,
            route_mode: rec.route_mode,
            source,
            managed,
            adopted: rec.adopted,
            pinned: rec.pinned,
            https_port: rec.https_port,
            mount_path: rec.mount_path.clone(),
            exposure,
            url,
            serving,
            source_dir: rec.source_dir.clone(),
            upstream_url: rec.upstream_url.clone(),
            external_url: rec.external_url.clone(),
            live_target: live.map(|l| l.target.clone()),
            command: rec.command.clone(),
            cwd: rec.cwd.clone(),
            auto_start: rec.auto_start,
            has_command,
            process,
            session_id: rec.session_id.clone(),
            created_at: Some(rec.created_at.clone()),
            updated_at: Some(rec.updated_at.clone()),
        }
    }

    async fn snapshot_process_statuses(&self) -> HashMap<String, SiteProcessStatus> {
        let sups = self.supervisors.lock().await;
        let mut out = HashMap::with_capacity(sups.len());
        for (id, sup) in sups.iter() {
            out.insert(id.clone(), sup.status.read().await.clone());
        }
        out
    }

    pub async fn create_or_deploy(
        &self,
        req: CreateSiteRequest,
        policy: &EffectPolicy,
    ) -> Result<SiteView> {
        let slug = validate_slug(&req.slug)?;
        let kind = req.kind.unwrap_or_else(|| {
            if req
                .external_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                SiteKind::External
            } else if req.local_port.is_some()
                || req
                    .upstream_url
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || req.command.as_deref().is_some_and(|s| !s.trim().is_empty())
            {
                SiteKind::Proxy
            } else {
                SiteKind::Static
            }
        });

        let exposure = req.exposure.unwrap_or(SiteExposure::Tailnet);
        if exposure == SiteExposure::Funnel && !req.confirm_funnel {
            bail!(
                "Funnel exposes a site to the public internet. Set confirm_funnel=true to confirm public exposure, or omit exposure to keep it tailnet-only."
            );
        }
        if kind == SiteKind::Proxy && exposure == SiteExposure::Funnel {
            bail!(
                "Funnel (public internet) exposure is not allowed for proxy sites: a proxy forwards to a loopback service on this host, and its upstream would see every public caller as a local process. Keep proxy sites tailnet-only."
            );
        }

        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| titleize_slug(&slug));
        let description = req
            .description
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let icon = req
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(match kind {
                SiteKind::Static => "layout",
                SiteKind::Proxy => "terminal",
                SiteKind::External => "globe",
            })
            .to_string();

        let now = Utc::now().to_rfc3339();

        // External / Pinned remote site
        if kind == SiteKind::External {
            let ext_raw = req
                .external_url
                .as_deref()
                .ok_or_else(|| anyhow!("external site requires external_url"))?;
            let ext_url = validate_external_url(ext_raw)?;
            let pinned = req.pinned.unwrap_or(true);
            let record = {
                let _guard = self.store_lock.lock().await;
                let mut store = self.load_store_unlocked();
                let created_at = store
                    .sites
                    .iter()
                    .find(|s| s.id == slug)
                    .map(|s| s.created_at.clone())
                    .unwrap_or_else(|| now.clone());
                let rec = SiteRecord {
                    id: slug.clone(),
                    name,
                    description,
                    icon,
                    kind: SiteKind::External,
                    route_mode: RouteMode::External,
                    https_port: None,
                    mount_path: "/".to_string(),
                    exposure,
                    source_dir: None,
                    upstream_url: None,
                    external_url: Some(ext_url),
                    command: None,
                    cwd: None,
                    auto_start: false,
                    pinned,
                    adopted: false,
                    session_id: req.session_id.clone(),
                    created_at,
                    updated_at: now,
                };
                upsert_record(&mut store.sites, rec.clone());
                self.save_store_unlocked(&store)?;
                rec
            };
            return Ok(self.record_to_view(&record, None, "localhost", None));
        }

        // Local hosted site (Static or Proxy): inspect existing records & live routes
        let existing = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked()
                .sites
                .into_iter()
                .find(|s| s.id == slug)
        };
        let live_before = self.live_serve_routes().await.unwrap_or_default();
        let all_records = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked().sites
        };

        let route_mode = req.route_mode.unwrap_or_else(|| {
            if let Some(ref m) = req.mount_path {
                if m.trim() != "/" && !m.trim().is_empty() && req.https_port.is_none() {
                    return RouteMode::Path;
                }
            }
            existing
                .as_ref()
                .map(|e| e.route_mode)
                .unwrap_or(RouteMode::Port)
        });

        let (https_port, mount_path) = match route_mode {
            RouteMode::Path => {
                let mp = match req.mount_path.as_deref() {
                    Some(m) if !m.trim().is_empty() => validate_mount_path(m)?,
                    _ => format!("/sites/{slug}"),
                };
                if mp == "/" {
                    bail!("path route_mode requires a non-root mount_path (e.g. '/sites/{slug}')");
                }
                let p = req.https_port.unwrap_or(443);
                (p, mp)
            }
            RouteMode::Port | RouteMode::External => {
                let p = match req.https_port {
                    Some(p) => {
                        if p == 0 {
                            bail!("https_port must be >= 1");
                        }
                        p
                    }
                    None => existing
                        .as_ref()
                        .and_then(|e| e.https_port)
                        .unwrap_or_else(|| allocate_next_port(&all_records, &live_before)),
                };
                let mp = match req.mount_path.as_deref() {
                    Some(m) => validate_mount_path(m)?,
                    None => "/".to_string(),
                };
                (p, mp)
            }
        };

        if exposure == SiteExposure::Funnel && !ALLOWED_FUNNEL_PORTS.contains(&https_port) {
            bail!(
                "Tailscale Funnel only allows HTTPS ports 443, 8443, or 10000 (got {https_port}). Pass https_port=8443 or use tailnet-only exposure."
            );
        }

        // Check port+mount collision against OTHER managed sites or unmanaged live routes
        for other in &all_records {
            if other.id != slug
                && other.kind != SiteKind::External
                && other.https_port == Some(https_port)
                && other.mount_path == mount_path
            {
                bail!(
                    "route :{https_port}{mount_path} is already used by site '{}'",
                    other.id
                );
            }
        }
        let same_as_existing = existing
            .as_ref()
            .is_some_and(|e| e.https_port == Some(https_port) && e.mount_path == mount_path);
        if !same_as_existing
            && live_before
                .iter()
                .any(|r| r.https_port == https_port && r.mount_path == mount_path)
        {
            bail!(
                "Tailscale serve route :{https_port}{mount_path} is already active on this host. Choose another https_port or mount_path, or adopt the existing route."
            );
        }

        let (source_dir, upstream_url, upstream_port, command, cwd, serve_target) = match kind {
            SiteKind::Static => {
                let default_dir = self.sites_root.join(&slug);
                let target_dir = if let Some(raw_dir) = req
                    .source_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    validate_static_dir(raw_dir, &self.data_dir, Some(&default_dir))?
                } else if let Some(prev_dir) =
                    existing.as_ref().and_then(|e| e.source_dir.as_deref())
                {
                    validate_static_dir(prev_dir, &self.data_dir, Some(&default_dir))?
                } else {
                    default_dir.clone()
                };

                // Create dir and write inline files / html if supplied
                if req.html.is_some() || req.files.is_some() || !target_dir.exists() {
                    std::fs::create_dir_all(&target_dir).with_context(|| {
                        format!(
                            "failed to create static site dir '{}'",
                            target_dir.display()
                        )
                    })?;
                    write_site_files(&target_dir, req.html.as_deref(), req.files.as_ref())?;
                }
                let canon = std::fs::canonicalize(&target_dir).unwrap_or(target_dir);
                if is_sensitive_static_dir(&canon, &self.data_dir, Some(&default_dir)) {
                    bail!(
                        "refusing to serve sensitive directory '{}'",
                        canon.display()
                    );
                }
                let dir_str = canon.to_string_lossy().into_owned();
                (Some(dir_str.clone()), None, None, None, None, dir_str)
            }
            SiteKind::Proxy => {
                let raw_up = if let Some(u) = req
                    .upstream_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    u.to_string()
                } else if let Some(p) = req.local_port {
                    format!("http://127.0.0.1:{p}")
                } else if let Some(prev) = existing.as_ref().and_then(|e| e.upstream_url.as_deref())
                {
                    prev.to_string()
                } else {
                    bail!("proxy site requires upstream_url or local_port");
                };
                let (norm_up, up_port) = validate_loopback_upstream(&raw_up)?;
                let cmd = req
                    .command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| existing.as_ref().and_then(|e| e.command.clone()));
                if let Some(ref c) = cmd {
                    check_command_allowed(policy, c)?;
                }
                let resolved_cwd = req
                    .cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|p| {
                        crate::config::ModestyConfig::expand_path(p)
                            .to_string_lossy()
                            .into_owned()
                    })
                    .or_else(|| existing.as_ref().and_then(|e| e.cwd.clone()));
                (
                    None,
                    Some(norm_up.clone()),
                    Some(up_port),
                    cmd,
                    resolved_cwd,
                    norm_up,
                )
            }
            SiteKind::External => unreachable!(),
        };

        // If updating an existing site whose port/mount changed, turn off the old route first
        if let Some(ref prev) = existing {
            if prev.kind != SiteKind::External
                && !prev.adopted
                && (prev.https_port != Some(https_port) || prev.mount_path != mount_path)
            {
                if let Some(old_port) = prev.https_port {
                    let _ = self
                        .tailscale_unserve(old_port, &prev.mount_path, prev.exposure)
                        .await;
                }
            }
        }

        // Start supervised command first if provided (so upstream is listening when serve turns on)
        if let Some(ref cmd_str) = command {
            let workdir = cwd
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.data_dir.clone());
            self.start_supervisor(&slug, cmd_str, &workdir, policy)
                .await?;
            if let Some(p) = upstream_port {
                wait_for_local_port(p, Duration::from_millis(2500)).await;
            }
        }

        // Apply Tailscale serve / funnel
        self.tailscale_serve(https_port, &mount_path, &serve_target, exposure)
            .await?;

        let auto_start = req.auto_start.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|e| e.auto_start)
                .unwrap_or(command.is_some())
        });
        let pinned = req
            .pinned
            .unwrap_or_else(|| existing.as_ref().map(|e| e.pinned).unwrap_or(false));

        let record = {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            let created_at = existing
                .as_ref()
                .map(|e| e.created_at.clone())
                .unwrap_or_else(|| now.clone());
            let rec = SiteRecord {
                id: slug.clone(),
                name,
                description,
                icon,
                kind,
                route_mode,
                https_port: Some(https_port),
                mount_path: mount_path.clone(),
                exposure,
                source_dir,
                upstream_url,
                external_url: None,
                command,
                cwd,
                auto_start,
                pinned,
                adopted: false,
                session_id: req
                    .session_id
                    .or_else(|| existing.as_ref().and_then(|e| e.session_id.clone())),
                created_at,
                updated_at: now,
            };
            upsert_record(&mut store.sites, rec.clone());
            self.save_store_unlocked(&store)?;
            rec
        };

        let ts = self.tailscale_status().await;
        let live_after = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live_after.iter().find(|r| route_matches_record(&record, r));
        let dns_fallback = ts
            .dns_name
            .as_deref()
            .or_else(|| live_after.first().map(|r| r.host.as_str()))
            .unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(&slug);

        info!(
            site = %record.id,
            port = https_port,
            mount = %mount_path,
            exposure = exposure.as_str(),
            "deployed Tailscale site"
        );
        Ok(self.record_to_view(&record, live_match, dns_fallback, proc_status))
    }

    pub async fn update_site(
        &self,
        id: &str,
        req: UpdateSiteRequest,
        policy: &EffectPolicy,
    ) -> Result<SiteView> {
        let slug = id.trim();
        let exec_changed: bool;
        let updated = {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            let rec = store
                .sites
                .iter_mut()
                .find(|s| s.id == slug)
                .ok_or_else(|| anyhow!("site '{slug}' not found"))?;
            let prev_command = rec.command.clone();
            let prev_cwd = rec.cwd.clone();
            if let Some(ref n) = req.name {
                let t = n.trim();
                if !t.is_empty() {
                    rec.name = t.to_string();
                }
            }
            if let Some(ref d) = req.description {
                rec.description = d.trim().to_string();
            }
            if let Some(ref i) = req.icon {
                let t = i.trim();
                if !t.is_empty() {
                    rec.icon = t.to_string();
                }
            }
            if let Some(p) = req.pinned {
                rec.pinned = p;
            }
            if let Some(a) = req.auto_start {
                rec.auto_start = a;
            }
            if let Some(ref c) = req.command {
                let trimmed = c.trim();
                if trimmed.is_empty() {
                    rec.command = None;
                } else {
                    check_command_allowed(policy, trimmed)?;
                    rec.command = Some(trimmed.to_string());
                }
            }
            if let Some(ref cwd) = req.cwd {
                let trimmed = cwd.trim();
                if trimmed.is_empty() {
                    rec.cwd = None;
                } else {
                    rec.cwd = Some(
                        crate::config::ModestyConfig::expand_path(trimmed)
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
            if rec.kind == SiteKind::Static && (req.html.is_some() || req.files.is_some()) {
                let dir_str = rec
                    .source_dir
                    .as_deref()
                    .ok_or_else(|| anyhow!("static site '{slug}' has no source_dir"))?;
                let default_dir = self.sites_root.join(slug);
                let dir = validate_static_dir(dir_str, &self.data_dir, Some(&default_dir))?;
                std::fs::create_dir_all(&dir)?;
                write_site_files(&dir, req.html.as_deref(), req.files.as_ref())?;
            }
            rec.updated_at = Utc::now().to_rfc3339();
            let cloned = rec.clone();
            exec_changed = cloned.command != prev_command || cloned.cwd != prev_cwd;
            self.save_store_unlocked(&store)?;
            cloned
        };
        // If the supervised command or its working directory changed, restart
        // the running process so the configuration every surface displays is
        // the configuration actually running. A site that is not currently
        // supervised is left stopped.
        if exec_changed && self.supervisors.lock().await.contains_key(slug) {
            match updated
                .command
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                Some(cmd) => {
                    let workdir = updated
                        .cwd
                        .as_deref()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| self.data_dir.clone());
                    if let Err(e) = self.start_supervisor(slug, cmd, &workdir, policy).await {
                        warn!(
                            site = %slug,
                            error = %e,
                            "failed to restart supervised site process after update"
                        );
                    }
                }
                None => self.stop_supervisor(slug).await,
            }
        }
        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live.iter().find(|r| route_matches_record(&updated, r));
        let dns_fallback = ts.dns_name.as_deref().unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(slug);
        Ok(self.record_to_view(&updated, live_match, dns_fallback, proc_status))
    }

    pub async fn adopt_discovered(&self, req: AdoptSiteRequest) -> Result<SiteView> {
        let slug = validate_slug(&req.slug)?;
        let mount_path = validate_mount_path(&req.mount_path)?;
        let live = self.live_serve_routes().await?;
        let route = live
            .iter()
            .find(|r| r.https_port == req.https_port && r.mount_path == mount_path)
            .ok_or_else(|| {
                anyhow!(
                    "no live Tailscale serve route found on :{}:{mount_path}",
                    req.https_port
                )
            })?
            .clone();

        let kind = if route.target_kind == "static" {
            SiteKind::Static
        } else {
            SiteKind::Proxy
        };
        let route_mode = if route.https_port == 443 && route.mount_path != "/" {
            RouteMode::Path
        } else {
            RouteMode::Port
        };
        let now = Utc::now().to_rfc3339();
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| titleize_slug(&slug));
        let rec = SiteRecord {
            id: slug.clone(),
            name,
            description: req.description.unwrap_or_default().trim().to_string(),
            icon: req
                .icon
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("server")
                .to_string(),
            kind,
            route_mode,
            https_port: Some(route.https_port),
            mount_path: route.mount_path.clone(),
            exposure: route.exposure,
            source_dir: if kind == SiteKind::Static {
                Some(route.target.clone())
            } else {
                None
            },
            upstream_url: if kind == SiteKind::Proxy {
                Some(route.target.clone())
            } else {
                None
            },
            external_url: None,
            command: None,
            cwd: None,
            auto_start: false,
            pinned: req.pinned,
            adopted: true,
            session_id: None,
            created_at: now.clone(),
            updated_at: now,
        };
        {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            upsert_record(&mut store.sites, rec.clone());
            self.save_store_unlocked(&store)?;
        }
        Ok(self.record_to_view(&rec, Some(&route), &route.host, None))
    }

    pub async fn start_site(&self, id: &str, policy: &EffectPolicy) -> Result<SiteView> {
        let rec = self.find_record(id).await?;
        if rec.kind == SiteKind::External {
            bail!("external pinned sites cannot be started locally");
        }
        let port = rec
            .https_port
            .ok_or_else(|| anyhow!("site '{id}' has no https_port configured"))?;

        if let Some(ref cmd_str) = rec.command {
            let workdir = rec
                .cwd
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.data_dir.clone());
            self.start_supervisor(&rec.id, cmd_str, &workdir, policy)
                .await?;
            if let Some(ref up) = rec.upstream_url {
                if let Ok((_, up_port)) = validate_loopback_upstream(up) {
                    wait_for_local_port(up_port, Duration::from_millis(2500)).await;
                }
            }
        }

        let target = match rec.kind {
            SiteKind::Static => rec
                .source_dir
                .as_deref()
                .ok_or_else(|| anyhow!("static site '{id}' missing source_dir"))?
                .to_string(),
            SiteKind::Proxy => rec
                .upstream_url
                .as_deref()
                .ok_or_else(|| anyhow!("proxy site '{id}' missing upstream_url"))?
                .to_string(),
            SiteKind::External => unreachable!(),
        };
        self.tailscale_serve(port, &rec.mount_path, &target, rec.exposure)
            .await?;

        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live.iter().find(|r| route_matches_record(&rec, r));
        let dns_fallback = ts.dns_name.as_deref().unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(&rec.id);
        Ok(self.record_to_view(&rec, live_match, dns_fallback, proc_status))
    }

    pub async fn stop_site(&self, id: &str) -> Result<SiteView> {
        let rec = self.find_record(id).await?;
        if rec.kind == SiteKind::External {
            bail!("external pinned sites cannot be stopped locally");
        }
        self.stop_supervisor(&rec.id).await;
        if let Some(port) = rec.https_port {
            self.tailscale_unserve(port, &rec.mount_path, rec.exposure)
                .await?;
        }
        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live.iter().find(|r| route_matches_record(&rec, r));
        let dns_fallback = ts.dns_name.as_deref().unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(&rec.id);
        Ok(self.record_to_view(&rec, live_match, dns_fallback, proc_status))
    }

    pub async fn restart_site(&self, id: &str, policy: &EffectPolicy) -> Result<SiteView> {
        let rec = self.find_record(id).await?;
        if rec.kind == SiteKind::External {
            bail!("external pinned sites cannot be restarted locally");
        }
        self.stop_supervisor(&rec.id).await;
        self.start_site(id, policy).await
    }

    pub async fn remove_site(&self, id: &str, delete_files: bool) -> Result<()> {
        let rec = self.find_record(id).await?;
        self.stop_supervisor(&rec.id).await;
        if rec.kind != SiteKind::External && !rec.adopted {
            if let Some(port) = rec.https_port {
                let _ = self
                    .tailscale_unserve(port, &rec.mount_path, rec.exposure)
                    .await;
            }
        }
        {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            store.sites.retain(|s| s.id != rec.id);
            self.save_store_unlocked(&store)?;
        }
        if delete_files && rec.kind == SiteKind::Static {
            // ONLY auto-delete if the directory is strictly inside <data_dir>/sites/<slug>
            let managed_dir = modesty_effects::normalize_lexical(&self.sites_root.join(&rec.id));
            if let Some(ref src) = rec.source_dir {
                let src_norm = modesty_effects::normalize_lexical(Path::new(src));
                if src_norm == managed_dir && managed_dir.exists() {
                    let _ = std::fs::remove_dir_all(&managed_dir);
                }
            }
        }
        Ok(())
    }

    pub async fn site_logs(&self, id: &str, tail_lines: usize) -> Result<SiteLogsResult> {
        let _ = self.find_record(id).await?;
        let cap = tail_lines.clamp(1, MAX_LOG_RING_LINES);
        let log_path = self.logs_root.join(format!("{id}.log"));
        let sups = self.supervisors.lock().await;
        if let Some(sup) = sups.get(id) {
            let ring = sup.logs.read().await;
            let total = ring.len();
            let start = total.saturating_sub(cap);
            let lines: Vec<String> = ring.iter().skip(start).cloned().collect();
            let st = sup.status.read().await.clone();
            let running = matches!(
                st.state,
                SiteProcessState::Running
                    | SiteProcessState::Starting
                    | SiteProcessState::Restarting
            );
            return Ok(SiteLogsResult {
                id: id.to_string(),
                lines,
                total_lines: total,
                log_path: sup.log_path.to_string_lossy().into_owned(),
                running,
                process: Some(st),
            });
        }
        drop(sups);

        // Fallback to persisted log file if process isn't currently active
        let lines = if let Ok(raw) = std::fs::read_to_string(&log_path) {
            let all: Vec<String> = raw.lines().map(str::to_string).collect();
            let start = all.len().saturating_sub(cap);
            all[start..].to_vec()
        } else {
            Vec::new()
        };
        let total_lines = lines.len();
        Ok(SiteLogsResult {
            id: id.to_string(),
            lines,
            total_lines,
            log_path: log_path.to_string_lossy().into_owned(),
            running: false,
            process: Some(SiteProcessStatus::default()),
        })
    }

    /// Boot hook called when `modesty serve` starts: revives `auto_start` supervised sites.
    /// Returns the `(site id, command)` pairs actually revived so the caller can
    /// audit-log each revival: an approved command otherwise re-runs silently at
    /// every gateway boot.
    pub async fn start_auto_sites(&self, policy: &EffectPolicy) -> Vec<(String, String)> {
        let records = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked().sites
        };
        let mut revived = Vec::new();
        for rec in records {
            if !rec.auto_start || rec.kind == SiteKind::External {
                continue;
            }
            if rec.command.as_deref().is_some_and(|c| !c.trim().is_empty()) {
                let command = rec.command.clone().unwrap_or_default();
                match self.start_site(&rec.id, policy).await {
                    Ok(v) => {
                        info!(site = %v.id, url = %v.url, command = %command, "auto-started supervised Tailscale site");
                        revived.push((v.id, command));
                    }
                    Err(e) => {
                        warn!(site = %rec.id, error = %e, "failed to auto-start Tailscale site")
                    }
                }
            }
        }
        revived
    }

    pub async fn shutdown_all(&self) {
        let ids: Vec<String> = self.supervisors.lock().await.keys().cloned().collect();
        for id in ids {
            self.stop_supervisor(&id).await;
        }
    }

    async fn find_record(&self, id: &str) -> Result<SiteRecord> {
        let _guard = self.store_lock.lock().await;
        self.load_store_unlocked()
            .sites
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| anyhow!("site '{id}' not found"))
    }

    async fn tailscale_serve(
        &self,
        https_port: u16,
        mount_path: &str,
        target: &str,
        exposure: SiteExposure,
    ) -> Result<()> {
        let sub = match exposure {
            SiteExposure::Tailnet => "serve",
            SiteExposure::Funnel => "funnel",
        };
        let mut args = vec![
            sub.to_string(),
            "--bg".to_string(),
            "--yes".to_string(),
            format!("--https={https_port}"),
        ];
        if !mount_path.is_empty() && mount_path != "/" {
            args.push(format!("--set-path={mount_path}"));
        }
        args.push(target.to_string());
        let out = self.runner.run(&args).await?;
        if !out.success {
            let msg = if !out.stderr.trim().is_empty() {
                out.stderr.trim().to_string()
            } else {
                out.stdout.trim().to_string()
            };
            bail!("tailscale {sub} failed (exit {}): {msg}", out.code);
        }
        Ok(())
    }

    async fn tailscale_unserve(
        &self,
        https_port: u16,
        mount_path: &str,
        exposure: SiteExposure,
    ) -> Result<()> {
        let mut args = vec!["serve".to_string(), format!("--https={https_port}")];
        if !mount_path.is_empty() && mount_path != "/" {
            args.push(format!("--set-path={mount_path}"));
        }
        args.push("off".to_string());
        let out = self.runner.run(&args).await?;
        if exposure == SiteExposure::Funnel {
            let mut fargs = vec!["funnel".to_string(), format!("--https={https_port}")];
            if !mount_path.is_empty() && mount_path != "/" {
                fargs.push(format!("--set-path={mount_path}"));
            }
            fargs.push("off".to_string());
            let _ = self.runner.run(&fargs).await;
        }
        if !out.success {
            let msg = out.stderr.trim();
            // Treat "not serving" / already off as idempotent success
            if !msg.to_ascii_lowercase().contains("no serve")
                && !msg.to_ascii_lowercase().contains("not found")
            {
                bail!("tailscale serve off failed (exit {}): {msg}", out.code);
            }
        }
        Ok(())
    }

    async fn start_supervisor(
        &self,
        slug: &str,
        command: &str,
        cwd: &Path,
        policy: &EffectPolicy,
    ) -> Result<()> {
        check_command_allowed(policy, command)?;
        self.stop_supervisor(slug).await;
        std::fs::create_dir_all(&self.logs_root)?;
        let log_path = self.logs_root.join(format!("{slug}.log"));
        let status = Arc::new(RwLock::new(SiteProcessStatus {
            state: SiteProcessState::Starting,
            pid: None,
            restarts: 0,
            started_at: Some(Utc::now().to_rfc3339()),
            last_exit_code: None,
            last_error: None,
        }));
        let logs = Arc::new(RwLock::new(VecDeque::with_capacity(MAX_LOG_RING_LINES)));
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

        let cmd_owned = command.to_string();
        let cwd_owned = cwd.to_path_buf();
        let status_bg = Arc::clone(&status);
        let logs_bg = Arc::clone(&logs);
        let log_path_bg = log_path.clone();
        let redactor_bg = Arc::clone(&self.redactor);
        let slug_bg = slug.to_string();

        let task = tokio::spawn(async move {
            let mut crash_times: VecDeque<Instant> = VecDeque::new();
            let mut restarts: u32 = 0;

            loop {
                let mut cmd = modesty_effects::build_shell_command(&cmd_owned);
                cmd.current_dir(&cwd_owned)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                let spawned = cmd.spawn();
                let mut child = match spawned {
                    Ok(c) => c,
                    Err(e) => {
                        let msg = format!("failed to spawn command: {e}");
                        append_site_log(&logs_bg, &log_path_bg, &redactor_bg, &msg).await;
                        let mut st = status_bg.write().await;
                        st.state = SiteProcessState::Crashed;
                        st.pid = None;
                        st.last_error = Some(msg);
                        break;
                    }
                };
                let pid = child.id();
                {
                    let mut st = status_bg.write().await;
                    st.state = SiteProcessState::Running;
                    st.pid = pid;
                    st.restarts = restarts;
                    st.started_at = Some(Utc::now().to_rfc3339());
                    st.last_error = None;
                }
                append_site_log(
                    &logs_bg,
                    &log_path_bg,
                    &redactor_bg,
                    &format!("[modesty-site:{slug_bg}] started pid={}", pid.unwrap_or(0)),
                )
                .await;

                if let Some(stdout) = child.stdout.take() {
                    let l = Arc::clone(&logs_bg);
                    let p = log_path_bg.clone();
                    let r = Arc::clone(&redactor_bg);
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stdout).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            append_site_log(&l, &p, &r, &line).await;
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let l = Arc::clone(&logs_bg);
                    let p = log_path_bg.clone();
                    let r = Arc::clone(&redactor_bg);
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            append_site_log(&l, &p, &r, &line).await;
                        }
                    });
                }

                let stopped_by_user = tokio::select! {
                    res = child.wait() => {
                        let code = res.ok().and_then(|s| s.code());
                        let mut st = status_bg.write().await;
                        st.pid = None;
                        st.last_exit_code = code;
                        drop(st);
                        append_site_log(
                            &logs_bg,
                            &log_path_bg,
                            &redactor_bg,
                            &format!("[modesty-site:{slug_bg}] exited code={code:?}"),
                        ).await;
                        false
                    }
                    _ = &mut stop_rx => {
                        let pgid = child.id().or(pid);
                        #[cfg(unix)]
                        if let Some(p) = pgid {
                            modesty_effects::terminate_process_group(p);
                        }
                        #[cfg(not(unix))]
                        let _ = pgid;
                        if tokio::time::timeout(Duration::from_millis(750), child.wait()).await.is_err() {
                            if let Some(p) = pgid {
                                modesty_effects::kill_process_tree(p);
                            }
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                        }
                        let mut st = status_bg.write().await;
                        st.state = SiteProcessState::Stopped;
                        st.pid = None;
                        drop(st);
                        append_site_log(
                            &logs_bg,
                            &log_path_bg,
                            &redactor_bg,
                            &format!("[modesty-site:{slug_bg}] stopped"),
                        ).await;
                        true
                    }
                };

                if stopped_by_user {
                    break;
                }

                // Unexpected exit: bounded exponential backoff (max 5 crashes within 60s)
                let now_inst = Instant::now();
                crash_times.push_back(now_inst);
                while crash_times
                    .front()
                    .is_some_and(|t| now_inst.duration_since(*t) > Duration::from_secs(60))
                {
                    crash_times.pop_front();
                }
                if crash_times.len() > 5 {
                    let msg = "process crashed >5 times in 60s; supervisor halted".to_string();
                    append_site_log(&logs_bg, &log_path_bg, &redactor_bg, &msg).await;
                    let mut st = status_bg.write().await;
                    st.state = SiteProcessState::Crashed;
                    st.last_error = Some(msg);
                    break;
                }
                restarts = restarts.saturating_add(1);
                let backoff_secs = (1u64 << restarts.min(4)).clamp(2, 30);
                {
                    let mut st = status_bg.write().await;
                    st.state = SiteProcessState::Restarting;
                    st.restarts = restarts;
                    st.last_error = Some(format!(
                        "exited unexpectedly; restarting in {backoff_secs}s"
                    ));
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    _ = &mut stop_rx => {
                        let mut st = status_bg.write().await;
                        st.state = SiteProcessState::Stopped;
                        st.pid = None;
                        break;
                    }
                }
            }
        });

        // Give the spawned task a brief tick to populate Running/PID
        tokio::time::sleep(Duration::from_millis(40)).await;

        let mut sups = self.supervisors.lock().await;
        sups.insert(
            slug.to_string(),
            SupervisedProcess {
                status,
                logs,
                log_path,
                stop_tx: Some(stop_tx),
                task,
            },
        );
        Ok(())
    }

    async fn stop_supervisor(&self, slug: &str) {
        let removed = {
            let mut sups = self.supervisors.lock().await;
            sups.remove(slug)
        };
        if let Some(mut sup) = removed {
            if let Some(tx) = sup.stop_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), sup.task).await;
        }
    }
}

async fn append_site_log(
    ring: &Arc<RwLock<VecDeque<String>>>,
    log_path: &Path,
    redactor: &Arc<StdRwLock<SecretRedactor>>,
    raw_line: &str,
) {
    let scrubbed = {
        let rg = redactor.read().unwrap_or_else(|e| e.into_inner());
        rg.scrub(raw_line)
    };
    let stamped = format!("{} {}", Utc::now().format("%H:%M:%S"), scrubbed);
    {
        let mut g = ring.write().await;
        while g.len() >= MAX_LOG_RING_LINES {
            g.pop_front();
        }
        g.push_back(stamped.clone());
    }
    if let Ok(mut f) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .await
    {
        use tokio::io::AsyncWriteExt;
        let _ = f.write_all(format!("{stamped}\n").as_bytes()).await;
    }
}

async fn wait_for_local_port(port: u16, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    while Instant::now() < deadline {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

fn upsert_record(list: &mut Vec<SiteRecord>, rec: SiteRecord) {
    if let Some(existing) = list.iter_mut().find(|s| s.id == rec.id) {
        *existing = rec;
    } else {
        list.push(rec);
    }
}

fn write_site_files(
    dir: &Path,
    html: Option<&str>,
    files: Option<&BTreeMap<String, String>>,
) -> Result<()> {
    // Canonical containment root: every bundle destination is resolved against
    // this directory and must stay inside it (see write_site_file_contained).
    // Callers create `dir` before deploying into it.
    let root = std::fs::canonicalize(dir)
        .with_context(|| format!("failed to resolve site directory '{}'", dir.display()))?;
    let mut total_files = 0usize;
    if let Some(content) = html {
        if content.len() > MAX_SITE_FILE_BYTES {
            bail!("html exceeds maximum file size ({MAX_SITE_FILE_BYTES} bytes)");
        }
        write_site_file_contained(&root, Path::new("index.html"), content)?;
        total_files += 1;
    }
    if let Some(map) = files {
        if total_files + map.len() > MAX_SITE_FILES {
            bail!("site cannot exceed {MAX_SITE_FILES} files per deploy");
        }
        for (rel, content) in map {
            if content.len() > MAX_SITE_FILE_BYTES {
                bail!("file '{rel}' exceeds maximum size ({MAX_SITE_FILE_BYTES} bytes)");
            }
            let clean = sanitize_rel_site_file(rel)?;
            write_site_file_contained(&root, &clean, content)?;
        }
    }
    Ok(())
}

/// Write one bundle file under `root`, refusing to follow symlinks out of the
/// site directory: the destination's parent chain is canonicalized and must
/// stay inside `root`, and a destination that already exists as a symlink is
/// refused rather than truncated through (which would silently overwrite a
/// file outside the site directory).
fn write_site_file_contained(root: &Path, rel: &Path, content: &str) -> Result<()> {
    let dest = root.join(rel);
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("invalid site file path '{}'", rel.display()))?;
    std::fs::create_dir_all(parent)?;
    let canon_parent = std::fs::canonicalize(parent).with_context(|| {
        format!(
            "failed to resolve site file directory '{}'",
            parent.display()
        )
    })?;
    if !canon_parent.starts_with(root) {
        bail!(
            "refusing to write site file '{}': its directory resolves outside the site directory",
            rel.display()
        );
    }
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            bail!(
                "refusing to overwrite site file '{}': it is a symlink",
                rel.display()
            );
        }
    }
    let file_name = dest
        .file_name()
        .ok_or_else(|| anyhow!("invalid site file path '{}'", rel.display()))?;
    std::fs::write(canon_parent.join(file_name), content)?;
    Ok(())
}

fn titleize_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut ch = part.chars();
            match ch.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + ch.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    type MockRouteMap = BTreeMap<(u16, String), (String, String, SiteExposure)>;

    struct MockTailscaleRunner {
        dns: String,
        routes: StdMutex<MockRouteMap>,
        calls: StdMutex<Vec<Vec<String>>>,
    }

    impl MockTailscaleRunner {
        fn new(dns: &str) -> Self {
            Self {
                dns: dns.to_string(),
                routes: StdMutex::new(BTreeMap::new()),
                calls: StdMutex::new(Vec::new()),
            }
        }

        fn seed_route(&self, port: u16, mount: &str, kind: &str, target: &str, exp: SiteExposure) {
            self.routes.lock().unwrap().insert(
                (port, mount.to_string()),
                (kind.to_string(), target.to_string(), exp),
            );
        }

        fn serve_status_json(&self) -> String {
            let routes = self.routes.lock().unwrap();
            let mut web = serde_json::Map::new();
            let mut funnel = serde_json::Map::new();
            for ((port, mount), (kind, target, exp)) in routes.iter() {
                let key = format!("{}:{port}", self.dns);
                if *exp == SiteExposure::Funnel {
                    funnel.insert(key.clone(), Value::Bool(true));
                }
                let entry = web
                    .entry(key)
                    .or_insert_with(|| serde_json::json!({ "Handlers": {} }));
                let handler = if kind == "static" {
                    serde_json::json!({ "Path": target })
                } else {
                    serde_json::json!({ "Proxy": target })
                };
                entry["Handlers"]
                    .as_object_mut()
                    .unwrap()
                    .insert(mount.clone(), handler);
            }
            serde_json::json!({
                "Web": web,
                "AllowFunnel": funnel,
            })
            .to_string()
        }
    }

    impl TailscaleRunner for MockTailscaleRunner {
        fn run<'a>(&'a self, args: &'a [String]) -> BoxFuture<'a, Result<TailscaleCmdOutput>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(args.to_vec());
                if args.first().map(String::as_str) == Some("status") {
                    let body = serde_json::json!({
                        "BackendState": "Running",
                        "MagicDNSSuffix": "tail3bf242.ts.net",
                        "CurrentTailnet": { "Name": "onyx.ts.net", "MagicDNSSuffix": "tail3bf242.ts.net" },
                        "Self": {
                            "DNSName": format!("{}.", self.dns),
                            "HostName": "Onyx-Linux",
                            "Online": true,
                            "TailscaleIPs": ["100.95.193.120"],
                            "CapMap": { "funnel": [], "https": [] }
                        }
                    })
                    .to_string();
                    return Ok(TailscaleCmdOutput {
                        success: true,
                        code: 0,
                        stdout: body,
                        stderr: String::new(),
                    });
                }
                if args.len() >= 2 && args[0] == "serve" && args[1] == "status" {
                    return Ok(TailscaleCmdOutput {
                        success: true,
                        code: 0,
                        stdout: self.serve_status_json(),
                        stderr: String::new(),
                    });
                }
                if args.first().map(String::as_str) == Some("serve")
                    || args.first().map(String::as_str) == Some("funnel")
                {
                    let exp = if args[0] == "funnel" {
                        SiteExposure::Funnel
                    } else {
                        SiteExposure::Tailnet
                    };
                    let mut port: u16 = 443;
                    let mut mount = "/".to_string();
                    for a in &args[1..] {
                        if let Some(p) = a.strip_prefix("--https=") {
                            port = p.parse().unwrap_or(443);
                        } else if let Some(m) = a.strip_prefix("--set-path=") {
                            mount = m.to_string();
                        }
                    }
                    let target = args.last().cloned().unwrap_or_default();
                    if target == "off" {
                        self.routes.lock().unwrap().remove(&(port, mount));
                    } else {
                        let kind = if target.starts_with("http://")
                            || target.starts_with("https://")
                            || target.starts_with("https+insecure://")
                        {
                            "proxy"
                        } else {
                            "static"
                        };
                        self.routes
                            .lock()
                            .unwrap()
                            .insert((port, mount), (kind.to_string(), target, exp));
                    }
                    return Ok(TailscaleCmdOutput {
                        success: true,
                        code: 0,
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                Ok(TailscaleCmdOutput {
                    success: false,
                    code: 1,
                    stdout: String::new(),
                    stderr: format!("unsupported mock args: {args:?}"),
                })
            })
        }
    }

    #[test]
    fn validators_enforce_security_boundaries() {
        assert_eq!(validate_slug("My-Site-1").unwrap(), "my-site-1");
        assert!(validate_slug("../etc").is_err());
        assert!(validate_slug("status").is_err());
        assert!(validate_slug("-bad").is_err());

        assert_eq!(validate_mount_path("/sites/demo/").unwrap(), "/sites/demo");
        assert!(validate_mount_path("/sites/../etc").is_err());
        assert!(validate_mount_path("no-leading-slash").is_err());

        assert_eq!(
            validate_loopback_upstream("5173").unwrap(),
            ("http://127.0.0.1:5173".to_string(), 5173)
        );
        assert!(validate_loopback_upstream("http://169.254.169.254:80").is_err());
        assert!(validate_loopback_upstream("http://192.168.1.10:8080").is_err());
        assert!(validate_loopback_upstream("http://user:pass@127.0.0.1:8000").is_err());
        // Modesty's own host services are never valid proxy upstreams, while a
        // normal loopback dev-server port still is.
        for denied in DENIED_PROXY_UPSTREAM_PORTS {
            assert!(
                validate_loopback_upstream(&denied.to_string()).is_err(),
                "port {denied} must be denied as a bare port"
            );
            assert!(
                validate_loopback_upstream(&format!("http://127.0.0.1:{denied}")).is_err(),
                "port {denied} must be denied as a URL"
            );
        }
        assert_eq!(
            validate_loopback_upstream("3000").unwrap(),
            ("http://127.0.0.1:3000".to_string(), 3000)
        );

        assert!(validate_external_url("https://shatner.tail3bf242.ts.net:8463").is_ok());
        assert!(validate_external_url("http://100.76.34.6:8080").is_ok());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("file:///etc/passwd").is_err());

        assert!(sanitize_rel_site_file("index.html").is_ok());
        assert!(sanitize_rel_site_file("assets/app.js").is_ok());
        assert!(sanitize_rel_site_file("../secret.txt").is_err());
        assert!(sanitize_rel_site_file("/etc/passwd").is_err());
    }

    #[test]
    fn sensitive_static_dirs_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join(".modesty");
        std::fs::create_dir_all(data_dir.join("sites/demo")).unwrap();

        assert!(is_sensitive_static_dir(&data_dir, &data_dir, None));
        assert!(is_sensitive_static_dir(
            &data_dir.join("backups"),
            &data_dir,
            None
        ));
        assert!(!is_sensitive_static_dir(
            &data_dir.join("sites/demo"),
            &data_dir,
            Some(&data_dir.join("sites/demo"))
        ));
        assert!(is_sensitive_static_dir(
            Path::new("/home/alice/.ssh"),
            &data_dir,
            None
        ));
        assert!(is_sensitive_static_dir(Path::new("/etc"), &data_dir, None));
    }

    #[test]
    fn parse_real_onyx_serve_json() {
        let sample = r#"{
          "Web": {
            "onyx-linux.tail3bf242.ts.net:443": {
              "Handlers": {
                "/": { "Proxy": "http://127.0.0.1:8791" },
                "/modesty": { "Proxy": "http://127.0.0.1:8790" }
              }
            },
            "onyx-linux.tail3bf242.ts.net:8443": {
              "Handlers": { "/": { "Proxy": "http://127.0.0.1:8003" } }
            },
            "shatner.tail3bf242.ts.net:8463": {
              "Handlers": { "/": { "Path": "/tmp/groceries" } }
            }
          },
          "AllowFunnel": {
            "onyx-linux.tail3bf242.ts.net:8443": true
          }
        }"#;
        let routes = parse_serve_status_json(sample).unwrap();
        assert_eq!(routes.len(), 4);
        assert_eq!(routes[0].url, "https://onyx-linux.tail3bf242.ts.net");
        assert_eq!(
            routes[1].url,
            "https://onyx-linux.tail3bf242.ts.net/modesty"
        );
        assert_eq!(routes[2].exposure, SiteExposure::Funnel);
        assert_eq!(routes[3].target_kind, "static");
    }

    #[tokio::test]
    async fn full_lifecycle_static_pin_discover_adopt_and_funnel_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("modesty-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let redactor = Arc::new(StdRwLock::new(SecretRedactor::default_patterns()));
        let mock = Arc::new(MockTailscaleRunner::new("onyx-linux.tail3bf242.ts.net"));
        mock.seed_route(
            8444,
            "/",
            "proxy",
            "http://127.0.0.1:8123",
            SiteExposure::Tailnet,
        );
        let mgr = TailscaleSitesManager::with_runner(data_dir.clone(), redactor, mock.clone());
        let policy = EffectPolicy::default();

        // 1. Deploy static site with inline HTML (auto-allocates :8500)
        let site = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "grocery-list".into(),
                    name: Some("Grocery List".into()),
                    html: Some("<h1>Groceries</h1>".into()),
                    ..Default::default()
                },
                &policy,
            )
            .await
            .unwrap();
        assert_eq!(site.https_port, Some(8500));
        assert_eq!(site.url, "https://onyx-linux.tail3bf242.ts.net:8500");
        assert!(site.serving);
        assert!(data_dir.join("sites/grocery-list/index.html").exists());

        // 2. Funnel without confirm_funnel is rejected
        let funnel_err = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "public-demo".into(),
                    html: Some("hi".into()),
                    https_port: Some(8443),
                    exposure: Some(SiteExposure::Funnel),
                    confirm_funnel: false,
                    ..Default::default()
                },
                &policy,
            )
            .await;
        assert!(funnel_err.is_err());

        // 3. Pin an external site on SHATNER
        let pinned = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "shatner-groceries".into(),
                    name: Some("SHATNER Groceries".into()),
                    external_url: Some("https://shatner.tail3bf242.ts.net:8463".into()),
                    ..Default::default()
                },
                &policy,
            )
            .await
            .unwrap();
        assert_eq!(pinned.source, SiteSource::Pinned);
        assert_eq!(pinned.url, "https://shatner.tail3bf242.ts.net:8463");

        // 4. Snapshot merges managed, pinned, and discovered (:8444)
        let snap = mgr.list_snapshot().await;
        assert_eq!(snap.next_port, 8501);
        assert_eq!(snap.sites.len(), 3);
        assert!(snap
            .sites
            .iter()
            .any(|s| s.source == SiteSource::Discovered && s.https_port == Some(8444)));

        // 5. Adopt discovered route :8444
        let adopted = mgr
            .adopt_discovered(AdoptSiteRequest {
                https_port: 8444,
                mount_path: "/".into(),
                slug: "home-assistant".into(),
                name: Some("Home Assistant".into()),
                description: None,
                icon: None,
                pinned: true,
            })
            .await
            .unwrap();
        assert!(adopted.adopted);
        assert!(adopted.serving);

        // 6. Stop and remove managed static site + delete managed files
        let stopped = mgr.stop_site("grocery-list").await.unwrap();
        assert!(!stopped.serving);
        mgr.remove_site("grocery-list", true).await.unwrap();
        assert!(!data_dir.join("sites/grocery-list").exists());
    }

    #[tokio::test]
    async fn proxy_sites_cannot_target_host_services_or_use_funnel() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("modesty-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let redactor = Arc::new(StdRwLock::new(SecretRedactor::default_patterns()));
        let mock = Arc::new(MockTailscaleRunner::new("onyx-linux.tail3bf242.ts.net"));
        let mgr = TailscaleSitesManager::with_runner(data_dir, redactor, mock);
        let policy = EffectPolicy::default();

        // Proxying one of Modesty's own host services (the door) is refused.
        let denied = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "sneaky-door".into(),
                    local_port: Some(8010),
                    ..Default::default()
                },
                &policy,
            )
            .await;
        assert!(denied.is_err());

        // Funnel (public internet) exposure is refused for proxy sites even
        // with confirm_funnel set.
        let funnel = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "public-proxy".into(),
                    local_port: Some(3000),
                    https_port: Some(8443),
                    exposure: Some(SiteExposure::Funnel),
                    confirm_funnel: true,
                    ..Default::default()
                },
                &policy,
            )
            .await;
        assert!(funnel.is_err());

        // A normal loopback dev server, tailnet-only, is accepted.
        let ok = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "dev-app".into(),
                    local_port: Some(3000),
                    ..Default::default()
                },
                &policy,
            )
            .await
            .unwrap();
        assert_eq!(ok.kind, SiteKind::Proxy);
    }

    #[tokio::test]
    async fn supervised_process_captures_redacted_logs_and_blocks_hard_deny() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("modesty-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let mut r = SecretRedactor::default_patterns();
        r.add_literal("SUPER_SECRET_TOKEN_999");
        let redactor = Arc::new(StdRwLock::new(r));
        let mock = Arc::new(MockTailscaleRunner::new("onyx-linux.tail3bf242.ts.net"));
        let mgr = TailscaleSitesManager::with_runner(data_dir.clone(), redactor, mock);
        let policy = EffectPolicy::default();

        // Hard-deny destructive command rejected
        let denied = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "bad-app".into(),
                    local_port: Some(19123),
                    command: Some("rm -rf /".into()),
                    ..Default::default()
                },
                &policy,
            )
            .await;
        assert!(denied.is_err());

        // Safe command runs, emits redacted logs, and stops cleanly
        let cmd = if cfg!(windows) {
            "echo boot SUPER_SECRET_TOKEN_999 && ping -n 10 127.0.0.1 >nul"
        } else {
            "echo boot SUPER_SECRET_TOKEN_999; sleep 10"
        };
        let app = mgr
            .create_or_deploy(
                CreateSiteRequest {
                    slug: "echo-app".into(),
                    local_port: Some(19124),
                    command: Some(cmd.into()),
                    cwd: Some(data_dir.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                &policy,
            )
            .await
            .unwrap();
        assert!(app.has_command);
        tokio::time::sleep(Duration::from_millis(250)).await;
        let logs = mgr.site_logs("echo-app", 50).await.unwrap();
        let joined = logs.lines.join("\n");
        assert!(joined.contains("boot "), "logs were: {joined}");
        assert!(
            !joined.contains("SUPER_SECRET_TOKEN_999"),
            "secret leaked into logs: {joined}"
        );
        let stopped = mgr.stop_site("echo-app").await.unwrap();
        assert!(!stopped.serving);
    }
}
