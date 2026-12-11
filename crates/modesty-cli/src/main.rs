mod jobs_worker;
mod sites;
mod update;
use std::fmt::Write as _;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Teenage Engineering / Braun Instrument true-color ANSI palette for interactive stderr.
mod te_ansi {
    use std::ffi::OsStr;
    use std::io::{self, IsTerminal};

    /// Per https://no-color.org/, `NO_COLOR` disables color only when present AND non-empty.
    pub fn no_color_active(val: Option<&OsStr>) -> bool {
        val.is_some_and(|v| !v.is_empty())
    }

    fn enabled() -> bool {
        io::stderr().is_terminal() && !no_color_active(std::env::var_os("NO_COLOR").as_deref())
    }

    pub fn paint_with(use_color: bool, code: &str, s: &str) -> String {
        if use_color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn paint(code: &str, s: &str) -> String {
        paint_with(enabled(), code, s)
    }

    pub fn orange(s: &str) -> String {
        paint("1;38;2;240;84;40", s)
    } // #F05428 Signal Orange
    pub fn cobalt(s: &str) -> String {
        paint("38;2;64;134;245", s)
    } // #4086F5 Encoder Cobalt
    pub fn mint(s: &str) -> String {
        paint("38;2;27;158;104", s)
    } // #1B9E68 Encoder Mint
    pub fn ochre(s: &str) -> String {
        paint("38;2;212;150;26", s)
    } // #D4961A Encoder Ochre
    pub fn red(s: &str) -> String {
        paint("1;38;2;212;53;44", s)
    } // #D4352C Signal Red
    pub fn dim(s: &str) -> String {
        paint("38;2;138;135;126", s)
    } // Silkscreen Stone
    pub fn stone(s: &str) -> String {
        paint("1;38;2;236;234;227", s)
    } // Warm Stone

    pub fn kv_led(used: u64, ctx: u64, width: usize) -> String {
        let cap = ctx.max(1);
        let pct = ((used.saturating_mul(100) + cap / 2) / cap).min(100) as usize;
        let filled = if used > 0 {
            ((pct * width + 50) / 100).max(1).min(width)
        } else {
            0
        };
        let empty = width.saturating_sub(filled);
        let lit = "▪".repeat(filled);
        let off = "▫".repeat(empty);
        let lit_colored = if pct >= 90 {
            red(&lit)
        } else if pct >= 75 {
            ochre(&lit)
        } else {
            cobalt(&lit)
        };
        format!("{lit_colored}{}", dim(&off))
    }
}

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use modesty_core::{
    BasaltClient, CheckpointManager, ModestyConfig, ModestyRuntime, ScopesFile, StreamEvent,
    ThinkingLevel,
};
use modesty_effects::AuditLog;
use modesty_gateways::serve_web;
use modesty_plugins::PluginRegistry;
use modesty_rsi::{RsiStore, RsiTrainConfig};
use modesty_secrets::SecretVault;
use modesty_tui::{is_tui_active, run_tui, sanitize_terminal_text};

// Lightweight zero-dependency stderr subscriber (replaces tracing-subscriber + regex/matchers)
struct StderrLogger {
    max_level: Option<tracing::Level>,
}

struct FieldFmt(String);

impl tracing::field::Visit for FieldFmt {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(&mut self.0, "{value:?}");
        } else {
            let _ = write!(&mut self.0, " {}={value:?}", field.name());
        }
    }
}

impl tracing::Subscriber for StderrLogger {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        if is_tui_active() {
            return false;
        }
        self.max_level.is_some_and(|max| *metadata.level() <= max)
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut msg = FieldFmt(String::new());
        event.record(&mut msg);
        let _ = writeln!(
            io::stderr(),
            "[{} {}] {}",
            event.metadata().level(),
            event.metadata().target(),
            msg.0
        );
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Parse `RUST_LOG` directives (e.g. `info`, `modesty_core=debug,warn`, `off`)
/// by matching exact level tokens rather than substring-matching crate names.
fn parse_rust_log_level(raw: &str) -> Option<tracing::Level> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(tracing::Level::WARN);
    }
    let mut parsed_any = false;
    let mut saw_off = false;
    let mut highest: Option<tracing::Level> = None;
    for directive in trimmed.split(',') {
        let d = directive.trim();
        if d.is_empty() {
            continue;
        }
        let token = d.rsplit_once('=').map(|(_, lvl)| lvl).unwrap_or(d).trim();
        let lvl = match token.to_ascii_lowercase().as_str() {
            "trace" => Some(tracing::Level::TRACE),
            "debug" => Some(tracing::Level::DEBUG),
            "info" => Some(tracing::Level::INFO),
            "warn" | "warning" => Some(tracing::Level::WARN),
            "error" => Some(tracing::Level::ERROR),
            "off" => {
                parsed_any = true;
                saw_off = true;
                continue;
            }
            _ => continue,
        };
        if let Some(l) = lvl {
            parsed_any = true;
            highest = Some(match highest {
                Some(cur) if cur >= l => cur,
                _ => l,
            });
        }
    }
    if !parsed_any {
        Some(tracing::Level::WARN)
    } else if highest.is_none() && saw_off {
        None
    } else {
        highest
    }
}

fn init_logging() {
    let raw = std::env::var("RUST_LOG").unwrap_or_default();
    let max_level = parse_rust_log_level(&raw);
    let _ = tracing::subscriber::set_global_default(StderrLogger { max_level });
}

#[derive(Parser)]
#[command(
    name = "modesty",
    version,
    about = "Modesty — lightweight Rust harness for Inkling-2-Mini + Basalt TIR v4 + RSI"
)]
struct Cli {
    /// Path to TOML config file
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Working directory passed to Basalt TIR
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
    /// Env var holding optional vault passphrase
    #[arg(long, global = true, default_value = "MODESTY_VAULT_PASSPHRASE")]
    passphrase_env: String,
    /// Auto-approve non-denied writes and commands (YOLO / AUTO-EXEC mode)
    #[arg(long, alias = "yolo", global = true)]
    auto_approve: bool,
    /// Built-in persona to use (e.g. coder, researcher, security-reviewer, accountant)
    #[arg(long, global = true)]
    persona: Option<String>,
    /// Override active model ID (e.g. inkling2-mini)
    #[arg(long, global = true)]
    model: Option<String>,
    /// Thinking / reasoning effort level (off, low, medium, high, max)
    #[arg(long, global = true)]
    thinking: Option<String>,
    /// Override data directory (portable mode, per-drive state).
    /// Wins over MODESTY_DATA_DIR and any config.toml data_dir.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Override Basalt base URL (e.g. a cloudflare tunnel).
    /// Wins over MODESTY_BASE_URL and any config.toml base_url.
    #[arg(long, global = true)]
    base_url: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Subcommand)]
enum Command {
    /// Launch the native Rust TUI cockpit
    Tui {
        #[arg(long)]
        session: Option<String>,
    },
    /// Run a single streaming turn against Basalt TIR
    Ask {
        #[arg(required = true)]
        prompt: Vec<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        show_thinking: bool,
        /// Skip spawning MCP plugin subprocesses for fastest one-shot turns
        #[arg(long)]
        no_plugins: bool,
    },
    /// Start the embedded Web UI + HTTP/SSE API (+ optional Telegram gateway)
    Serve {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        telegram: bool,
    },
    /// Show live Basalt status, active plugins, and RSI scorecard
    Status,
    /// Manage encrypted secrets vault (~/.modesty/vault.enc)
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// RSI telemetry, JSONL export, and closed-loop trainer
    Rsi {
        #[command(subcommand)]
        action: RsiAction,
    },
    /// Show recent append-only audit log entries or verify the SHA-256 hash chain
    Audit {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[command(subcommand)]
        action: Option<AuditAction>,
    },
    /// Inspect Sovereign compartmented scopes (~/.modesty/scopes.toml)
    Scope {
        #[command(subcommand)]
        action: ScopeAction,
    },
    /// List or restore git tree workspace checkpoints for a session
    Checkpoint {
        #[command(subcommand)]
        action: CheckpointAction,
    },
    /// Durable long-running jobs: journal-backed, resumable multi-hour tasks
    Jobs {
        #[command(subcommand)]
        action: JobsAction,
    },
    /// Launch the Sovereign Studio Electron desktop UI
    #[command(alias = "gui", alias = "desktop")]
    Ui {
        /// Optional extra arguments forwarded to desktop/launch.sh
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List discovered plugin manifests and active MCP tools
    Plugins,
    /// List built-in personas (mirroring Hermes profiles)
    Personas,
    /// List available backend models and active thinking level
    Models,
    /// Check for, install, or publish Modesty server and client app updates
    Update {
        #[command(subcommand)]
        action: update::UpdateAction,
    },
    /// Host, supervise, discover, and manage Tailscale-hosted HTTPS sites
    Sites {
        #[command(subcommand)]
        action: sites::SitesAction,
    },
    /// Prepare a portable drive layout: binary + data dir + launcher
    Portable {
        /// Target directory on the drive (e.g. /mnt/usb/modesty)
        dir: PathBuf,
        /// Basalt base URL to bake into the drive config (e.g. tunnel URL)
        #[arg(long)]
        base_url: Option<String>,
        /// Also stamp a .desktop icon launcher for file-manager double-click
        #[arg(long)]
        desktop: bool,
        /// Copy a specific binary onto the drive instead of the running one
        /// (e.g. a Windows .exe built on another machine)
        #[arg(long)]
        binary: Option<PathBuf>,
    },
}

#[derive(Clone, Subcommand)]
enum SecretAction {
    /// Store a secret in the encrypted vault (prefer --stdin to keep secrets out of argv)
    Set {
        scope: String,
        name: String,
        /// Secret value (avoid passing secrets on argv; prefer --stdin)
        value: Option<String>,
        /// Read secret value from standard input
        #[arg(long)]
        stdin: bool,
    },
    List,
    Rm {
        scope: String,
        name: String,
    },
}

#[derive(Clone, Subcommand)]
enum RsiAction {
    Status {
        #[arg(long, default_value_t = 500)]
        last: usize,
    },
    Export {
        out_path: PathBuf,
        #[arg(long, default_value_t = 1000)]
        limit: usize,
        /// Join against sessions.db to export scrubbed full multi-turn trajectories (messages + reasoning + tool calls)
        #[arg(long)]
        full: bool,
    },
    Train {
        /// Actually run training (default is dry-run since live Basalt is paused during training)
        #[arg(long)]
        execute: bool,
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
    /// Run the Pillar 4 Co-Evolution Router to classify anomalies into Harness, RLVR, and Drafter queues
    Triage {
        /// Dry-run without writing proposal/queue files
        #[arg(long)]
        dry_run: bool,
        /// Optional input JSONL trace export path
        #[arg(long)]
        input: Option<PathBuf>,
    },
    /// Synthesize a zero-PII replayable eval suite (~/.modesty/rsi_eval_suite.jsonl) from frontier failures
    Synth {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        full_export: Option<PathBuf>,
    },
    /// Run the RSI v2 Fast Loop (propose -> gate -> stage verified skill/harness bundles)
    FastLoop {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        live_eval: bool,
        #[arg(long, default_value = "http://127.0.0.1:8012")]
        base_url: String,
        #[arg(long, default_value = "qwen4-35b-a3b")]
        model: String,
    },
}

#[derive(Clone, Subcommand)]
enum AuditAction {
    /// Verify the SHA-256 hash chain over ~/.modesty/audit.db
    Verify {
        /// Emit machine-readable JSON report
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Subcommand)]
enum ScopeAction {
    /// List configured scopes with isolation, Hindsight bank, and export flags
    List {
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Subcommand)]
enum JobsAction {
    /// Create a job from a plan JSON file (does not run it)
    Create {
        /// Path to the plan JSON
        plan: PathBuf,
    },
    /// Run or continue a job in the foreground
    Run { job_id: String },
    /// Resume a job with scope revalidation and version pin checks
    Resume {
        job_id: String,
        /// Accept a changed version pin and re-pin the job
        #[arg(long)]
        accept_new_version: bool,
    },
    /// Show the journal-derived state of a job
    Status { job_id: String },
    /// List all jobs and their states
    List,
    /// Approve a confirm-first step (human action)
    Approve { job_id: String, step: String },
    /// Deny a confirm-first step (human action)
    Deny { job_id: String, step: String },
    /// Set the control flag: run | pause | stop | kill
    Control { job_id: String, value: String },
    /// Run the independent verifier for a job parked at its verify step
    Verify { job_id: String },
    /// One scheduler tick: heartbeat, then resume resumable jobs
    Tick,
    /// Step summaries and the completion report for a job
    Reports { job_id: String },
}

#[derive(Clone, Subcommand)]
enum CheckpointAction {
    /// List saved git tree checkpoints for a session
    List {
        session: String,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Restore workspace files to a saved session checkpoint (saves a safety backup ref first)
    Restore { session: String, turn: String },
}

fn passphrase(cli: &Cli) -> Option<String> {
    std::env::var(&cli.passphrase_env)
        .ok()
        .filter(|s| !s.is_empty())
}

fn load_config(cli: &Cli) -> Result<ModestyConfig> {
    // Resolve the data dir first: --data-dir flag > MODESTY_DATA_DIR env >
    // <data-dir>/config.toml > default (~/.modesty). This is what makes a
    // portable drive launcher work, since run.sh only sets MODESTY_DATA_DIR.
    let data_dir_override = cli.data_dir.clone().or_else(|| {
        std::env::var("MODESTY_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    });

    let config_path: Option<PathBuf> = cli
        .config
        .clone()
        .or_else(|| data_dir_override.as_ref().map(|d| d.join("config.toml")));

    let mut cfg = ModestyConfig::load(config_path.as_deref())?;

    if let Some(d) = data_dir_override {
        cfg.data_dir = d.to_string_lossy().to_string();
    }

    if let Some(b) = cli.base_url.clone().or_else(|| {
        std::env::var("MODESTY_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
    }) {
        cfg.base_url = b;
    }

    if let Some(cwd) = &cli.cwd {
        cfg.cwd = cwd.to_string_lossy().to_string();
    }
    if cli.auto_approve {
        cfg.auto_approve = true;
    }
    if let Some(p) = &cli.persona {
        cfg.persona = Some(p.clone());
    }
    if let Some(m) = &cli.model {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            cfg.model = trimmed.to_string();
        }
    }
    if let Some(raw) = &cli.thinking {
        if let Some(lvl) = ThinkingLevel::parse_str(raw) {
            cfg.thinking_level = lvl;
        } else {
            eprintln!("warning: unknown --thinking '{raw}' (use off, low, medium, high, or max)");
        }
    }
    Ok(cfg)
}

async fn build_runtime(
    cli: &Cli,
    load_plugins: bool,
    plugins_in_background: bool,
) -> Result<(Arc<ModestyRuntime>, PathBuf)> {
    let cfg = load_config(cli)?;
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&data_dir).context("failed to create modesty data dir")?;

    let pw = passphrase(cli);
    let vault = SecretVault::open_or_create_auto(&data_dir, pw.as_deref())
        .context("failed to open secrets vault")?;
    let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, pw)
        .context("failed to initialize runtime")?;

    // Auto-load plugins from <data_dir>/plugins
    if load_plugins {
        let plugins_dir = data_dir.join("plugins");
        if plugins_dir.exists() {
            let manifests = PluginRegistry::load_manifests_from_dir(&plugins_dir)
                .context("failed to load plugin manifests")?;
            if !manifests.is_empty() {
                {
                    let mut reg = runtime.plugins.lock().await;
                    for m in manifests {
                        reg.register_manifest(m);
                    }
                }
                if plugins_in_background {
                    let rt_bg = runtime.clone();
                    tokio::spawn(async move {
                        // Refresh expired/expiring OAuth connectors before connecting so
                        // restarts do not fail with HTTP 401 on stale access tokens.
                        let _ =
                            modesty_gateways::refresh_expiring_oauth_plugins(&rt_bg, false).await;
                        // Snapshot manifests + secrets under short locks, then drop BOTH locks
                        // before running 30-45s MCP handshakes so turns and vault writes never stall.
                        let (ready, early) = {
                            let reg = rt_bg.plugins.lock().await;
                            let vault_guard = rt_bg.vault.read().await;
                            reg.prepare_enabled_connections(&vault_guard)
                        };
                        for (name, res) in early {
                            if let Err(err) = res {
                                if err != "disabled" {
                                    tracing::warn!("plugin '{}' failed to prepare: {}", name, err);
                                    let mut reg = rt_bg.plugins.lock().await;
                                    reg.record_error(name, err);
                                }
                            }
                        }
                        let mut join_set = tokio::task::JoinSet::new();
                        for (m, resolved) in ready {
                            join_set.spawn(modesty_plugins::PluginRegistry::connect_prepared(
                                m, resolved,
                            ));
                        }
                        while let Some(joined) = join_set.join_next().await {
                            if let Ok((name, res)) = joined {
                                match res {
                                    Ok((client, tools)) => {
                                        let mut reg = rt_bg.plugins.lock().await;
                                        reg.register_connected(name, client, tools);
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            "plugin '{}' failed to start: {}",
                                            name,
                                            err
                                        );
                                        let mut reg = rt_bg.plugins.lock().await;
                                        reg.record_error(name, err);
                                    }
                                }
                            }
                        }
                    });
                } else {
                    let _ = modesty_gateways::refresh_expiring_oauth_plugins(&runtime, false).await;
                    let mut reg = runtime.plugins.lock().await;
                    let vault_guard = runtime.vault.read().await;
                    let results = reg.start_all(&vault_guard).await;
                    for (name, res) in results {
                        if let Err(err) = res {
                            tracing::warn!("plugin '{}' failed to start: {}", name, err);
                        }
                    }
                }
            }
        }
    }

    Ok((runtime, data_dir))
}

fn cmd_personas() -> Result<()> {
    println!("Built-in personas (mirroring Hermes profiles):");
    for p in modesty_core::personas::BUILTIN_PERSONAS {
        println!("  {:<20} {}", p.name, p.description);
    }
    println!();
    println!("Select with: modesty --persona <name> ...");
    Ok(())
}

/// Prepare a portable drive layout: copy the binary, create the data dir,
/// write a launcher, and (optionally) a .desktop icon.
///
/// Layout produced:
///   <dir>/modesty        (binary)
///   <dir>/data/          (sessions, vault, memory, backups, plugins)
///   <dir>/run.sh         (Linux/macOS launcher)
///   <dir>/run.bat        (Windows launcher)
///   <dir>/modesty.desktop (optional icon launcher)
/// Best-effort chmod +x, Unix only. Windows ignores file modes so this is a no-op there.
fn chmod_755(#[allow(unused_variables)] path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    }
}

fn cmd_portable(
    dir: PathBuf,
    base_url: Option<&str>,
    desktop: bool,
    binary: Option<&std::path::Path>,
) -> Result<()> {
    std::fs::create_dir_all(&dir).context("failed to create portable target dir")?;
    let dir = dir
        .canonicalize()
        .context("failed to resolve portable target dir")?;

    let data_dir = dir.join("data");
    std::fs::create_dir_all(&data_dir).context("failed to create portable data dir")?;

    // Copy the target binary so the drive is self-contained. Defaults to the
    // running binary; --binary lets you stamp a build made elsewhere.
    let exe = match binary {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().context("failed to locate current modesty binary")?,
    };
    let bin_name = exe
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "modesty".to_string());
    if bin_name.is_empty()
        || !bin_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        anyhow::bail!(
            "refusing unsafe binary filename '{}' for portable launcher (allowed: [A-Za-z0-9._-]+)",
            bin_name
        );
    }
    let dest_bin = dir.join(&bin_name);
    let same_file = exe
        .canonicalize()
        .ok()
        .zip(dest_bin.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    if !same_file {
        std::fs::copy(&exe, &dest_bin).context("failed to copy modesty binary to drive")?;
    }
    chmod_755(&dest_bin);

    // Write (or refresh) the drive config, baking in the tunnel URL if given.
    let cfg_path = data_dir.join("config.toml");
    if base_url.is_some() || !cfg_path.exists() {
        let mut cfg = ModestyConfig::load(Some(&cfg_path))?;
        cfg.data_dir = "./data".to_string();
        if let Some(b) = base_url {
            cfg.base_url = b.to_string();
        }
        cfg.save_to(&cfg_path)
            .context("failed to write drive config")?;
    }

    // Launchers: run.sh for Unix, run.bat for Windows.
    let run_sh = dir.join("run.sh");
    std::fs::write(
        &run_sh,
        format!(
            "#!/bin/sh\nDIR=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nexport MODESTY_DATA_DIR=\"$DIR/data\"\nexec \"$DIR/{bin}\" \"$@\"\n",
            bin = bin_name
        ),
    )
    .context("failed to write run.sh launcher")?;
    chmod_755(&run_sh);

    let run_bat = dir.join("run.bat");
    std::fs::write(
        &run_bat,
        format!(
            "@echo off\r\nset \"MODESTY_DATA_DIR=%~dp0data\"\r\n\"%~dp0{bin}\" %*\r\n",
            bin = bin_name
        ),
    )
    .context("failed to write run.bat launcher")?;

    if desktop {
        let desktop_path = dir.join("modesty.desktop");
        std::fs::write(
            &desktop_path,
            "[Desktop Entry]\nType=Application\nName=Modesty\nComment=Portable Modesty on a drive\nExec=sh -c 'exec \"$(dirname \"$1\")/run.sh\"' _ %k\nTerminal=true\nCategories=Utility;\n",
        )
        .context("failed to write .desktop launcher")?;
    }

    println!("Portable Modesty ready:");
    println!("  drive:    {}", dir.display());
    println!("  binary:   {}", dest_bin.display());
    println!("  data:     {}", data_dir.display());
    println!("  launch:   {}", run_sh.display());
    if desktop {
        println!("  icon:     {}", dir.join("modesty.desktop").display());
    }
    println!();
    println!("Plug the drive in, then double-click run.sh (Linux), run.bat (Windows),");
    println!("or modesty.desktop (icon). The brain stays home; the drive holds local state.");
    println!();
    println!("Note: the drive carries a copy of the binary, so re-run `modesty portable`");
    println!("after a rebuild to refresh it. The drive also holds the vault key,");
    println!("so treat it as a small keyring. Set MODESTY_VAULT_PASSPHRASE to force");
    println!("passphrase-only mode instead of master.key.");
    Ok(())
}

async fn prompt_ask_user_stdin(
    question: String,
    options: Vec<String>,
    multi_select: bool,
) -> Result<(String, Vec<String>)> {
    tokio::task::spawn_blocking(move || {
        eprintln!("\n[QUESTION] {question}");
        for (idx, opt) in options.iter().enumerate() {
            eprintln!("  {}. {opt}", idx + 1);
        }
        if multi_select && !options.is_empty() {
            eprint!("Answer (comma-separated numbers or text): ");
        } else {
            eprint!("Answer: ");
        }
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let trimmed = line.trim().to_string();
        let selected: Vec<String> = if multi_select && !options.is_empty() {
            trimmed
                .split(',')
                .filter_map(|part| part.trim().parse::<usize>().ok())
                .filter(|&n| n >= 1 && n <= options.len())
                .map(|n| options[n - 1].clone())
                .collect()
        } else if let Ok(n) = trimmed.parse::<usize>() {
            if n >= 1 && n <= options.len() {
                vec![options[n - 1].clone()]
            } else {
                vec![]
            }
        } else {
            vec![]
        };
        let answer = if !selected.is_empty() {
            selected.join(", ")
        } else {
            trimmed
        };
        Ok::<(String, Vec<String>), anyhow::Error>((answer, selected))
    })
    .await
    .context("stdin reader task failed")?
}

async fn prompt_approve_stdin(pid: String) -> Result<bool> {
    tokio::task::spawn_blocking(move || {
        eprint!("Approve pending effect {pid}? [y/N]: ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok::<bool, anyhow::Error>(matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    })
    .await
    .context("approval stdin task failed")?
}

async fn cmd_ask(
    cli: &Cli,
    prompt: Vec<String>,
    session: Option<String>,
    show_thinking: bool,
    no_plugins: bool,
) -> Result<()> {
    let (runtime, _dir) = build_runtime(cli, !no_plugins, false).await?;
    let sid = match session {
        Some(id) if !id.is_empty() => id,
        _ => runtime.create_session().await,
    };
    let prompt_text = prompt.join(" ");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_task = runtime.clone();
    let sid_task = sid.clone();
    let tx_task = tx.clone();

    let handle = tokio::spawn(async move {
        if let Err(e) = rt_task
            .run_turn(&sid_task, &prompt_text, tx_task.clone())
            .await
        {
            let _ = tx_task.send(StreamEvent::Error {
                message: e.to_string(),
            });
        }
    });
    drop(tx);

    let mut stdout = io::stdout();
    let mut pending_ids = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            StreamEvent::ContentDelta { text } => {
                stdout.write_all(text.as_bytes())?;
                stdout.flush()?;
            }
            StreamEvent::ReasoningDelta { text } => {
                if show_thinking {
                    eprint!("{}", text);
                }
            }
            StreamEvent::TirHop {
                tool,
                summary,
                latency_ms,
                ok,
                ..
            } => {
                let tag = if ok {
                    te_ansi::cobalt(&format!("▪ STEP {}", sanitize_terminal_text(&tool)))
                } else {
                    te_ansi::ochre(&format!("▪ STEP {}", sanitize_terminal_text(&tool)))
                };
                eprintln!(
                    "\n{tag} {} {}",
                    te_ansi::dim(&format!("{latency_ms:.1}ms")),
                    sanitize_terminal_text(&summary)
                );
            }
            StreamEvent::KvRollback {
                tokens_reclaimed,
                tool,
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::ochre("▪ KV ROLLBACK"),
                    te_ansi::dim(&format!(
                        "-{tokens_reclaimed} tok after {}",
                        sanitize_terminal_text(&tool)
                    ))
                );
            }
            StreamEvent::KvFold {
                hops_compressed,
                tokens_saved,
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::ochre("▪ KV FOLD"),
                    te_ansi::dim(&format!("{hops_compressed} steps · -{tokens_saved} tok"))
                );
            }
            StreamEvent::ToolCallProgress { .. } => {}
            StreamEvent::ToolCallPending { approval } => {
                eprintln!(
                    "\n{} {} — {}",
                    te_ansi::orange(&format!("▲ APPROVAL {:?}", approval.risk)),
                    te_ansi::stone(approval.request.kind_name()),
                    sanitize_terminal_text(&runtime.scrub(&approval.summary))
                );
                pending_ids.push(approval.id);
            }
            StreamEvent::ToolExecuted { tool, outcome } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint(&format!(
                        "▪ {} · {}",
                        sanitize_terminal_text(&tool),
                        sanitize_terminal_text(&outcome.status)
                    )),
                    sanitize_terminal_text(&outcome.output)
                );
            }
            StreamEvent::FileAttached {
                name, size, label, ..
            } => {
                let l = label.as_deref().unwrap_or(name.as_str());
                eprintln!(
                    "\n{} {} {}",
                    te_ansi::cobalt("▪ FILE"),
                    l,
                    te_ansi::dim(&format!("({size})"))
                );
            }
            StreamEvent::TodoUpdated { items } => {
                let done = items.iter().filter(|i| i.status == "done").count();
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint("▪ TASKS"),
                    te_ansi::dim(&format!("{done}/{}", items.len()))
                );
            }
            StreamEvent::AskUser {
                id,
                question,
                options,
                multi_select,
            } => {
                let (answer, selected) =
                    prompt_ask_user_stdin(question, options, multi_select).await?;
                let _ = runtime.resolve_ask_user(&id, answer, selected).await;
            }
            StreamEvent::SubagentStart {
                id,
                role,
                persona,
                prompt_preview,
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::cobalt(&format!("▪ AGENT {id} {role}/{persona}")),
                    prompt_preview
                );
            }
            StreamEvent::SubagentDone {
                id,
                role,
                status,
                elapsed_ms,
                tir_hops,
                ..
            } => {
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint(&format!("▪ AGENT DONE {id} {role}")),
                    te_ansi::dim(&format!("{status} · {tir_hops} steps · {elapsed_ms}ms"))
                );
            }
            StreamEvent::CheckpointCreated {
                turn_id, tree_hash, ..
            } => {
                let end = tree_hash.floor_char_boundary(tree_hash.len().min(10));
                let short = &tree_hash[..end];
                eprintln!(
                    "\n{} {}",
                    te_ansi::mint("▪ CHECKPOINT"),
                    te_ansi::dim(&format!("turn={turn_id} tree={short}"))
                );
            }
            StreamEvent::Done { trace } => {
                let kv_tok = trace.prompt_tokens + trace.completion_tokens;
                let model_ctx = runtime.basalt.fetch_status().await.ctx;
                if model_ctx > 0 {
                    let kv_bar = te_ansi::kv_led(kv_tok, model_ctx, 12);
                    eprintln!(
                        "\n{} {} {} {} {}",
                        te_ansi::orange("▲"),
                        te_ansi::dim(&format!(
                            "{} steps · {:.0} tok/s",
                            trace.tir_hops.len(),
                            trace.decode_tok_s
                        )),
                        te_ansi::dim("· KV"),
                        kv_bar,
                        te_ansi::dim(&format!("{kv_tok}/{model_ctx} tok"))
                    );
                } else {
                    eprintln!(
                        "\n{} {} {}",
                        te_ansi::orange("▲"),
                        te_ansi::dim(&format!(
                            "{} steps · {:.0} tok/s",
                            trace.tir_hops.len(),
                            trace.decode_tok_s
                        )),
                        te_ansi::dim(&format!("· {kv_tok} tok"))
                    );
                }
            }
            StreamEvent::SubagentProgress {
                id,
                role,
                step,
                max_steps,
                activity,
                ..
            } => {
                eprintln!(
                    "\n{} {} {}",
                    te_ansi::orange("▸ SUBAGENT"),
                    te_ansi::dim(&format!("{role} ({id}) {step}/{max_steps}")),
                    te_ansi::dim(&activity)
                );
            }
            StreamEvent::Error { message } => {
                eprintln!("\n{} {message}", te_ansi::red("✕ ERROR"));
            }
        }
    }
    let _ = handle.await;
    stdout.write_all(b"\n")?;
    stdout.flush()?;

    while !pending_ids.is_empty() {
        let batch = std::mem::take(&mut pending_ids);
        let mut any_decided = false;
        for pid in batch {
            let approve = prompt_approve_stdin(pid.clone()).await?;
            let (dtx, _drx) = tokio::sync::mpsc::unbounded_channel();
            let out = runtime.decide_approval(&pid, approve, dtx).await?;
            eprintln!("[EFFECT {}] {}", out.status, out.output);
            any_decided = true;
        }
        if any_decided && !runtime.effects.has_pending_for_session(&sid) {
            let (ctx, mut crx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
            let rt_c = runtime.clone();
            let sid_c = sid.clone();
            let ctx_c = ctx.clone();
            let ch = tokio::spawn(async move {
                if let Err(e) = rt_c.continue_turn(&sid_c, ctx_c.clone()).await {
                    let _ = ctx_c.send(StreamEvent::Error {
                        message: e.to_string(),
                    });
                }
            });
            drop(ctx);
            while let Some(ev) = crx.recv().await {
                match ev {
                    StreamEvent::ContentDelta { text } => {
                        let safe = sanitize_terminal_text(&runtime.scrub(&text));
                        stdout.write_all(safe.as_bytes())?;
                        stdout.flush()?;
                    }
                    StreamEvent::ReasoningDelta { text } => {
                        if show_thinking {
                            eprint!("{}", sanitize_terminal_text(&runtime.scrub(&text)));
                        }
                    }
                    StreamEvent::TirHop {
                        tool,
                        summary,
                        latency_ms,
                        ok,
                        ..
                    } => {
                        let mark = if ok { "⚡" } else { "⚠" };
                        let safe = sanitize_terminal_text(&runtime.scrub(&summary));
                        eprintln!("\n[TIR {mark} {tool} {latency_ms:.1}ms] {safe}");
                    }
                    StreamEvent::KvRollback {
                        tokens_reclaimed,
                        tool,
                    } => {
                        eprintln!("\n[KV-ROLLBACK -{tokens_reclaimed} tok after {tool}]");
                    }
                    StreamEvent::KvFold {
                        hops_compressed,
                        tokens_saved,
                    } => {
                        eprintln!("\n[KV-FOLD {hops_compressed} hops, -{tokens_saved} tok]");
                    }
                    StreamEvent::ToolCallProgress { .. } => {}
                    StreamEvent::ToolCallPending { approval } => {
                        eprintln!(
                            "\n[APPROVAL REQUIRED {:?}] {} — {}",
                            approval.risk,
                            approval.request.kind_name(),
                            approval.summary
                        );
                        pending_ids.push(approval.id);
                    }
                    StreamEvent::ToolExecuted { tool, outcome } => {
                        eprintln!("\n[EFFECT {tool} -> {}] {}", outcome.status, outcome.output);
                    }
                    StreamEvent::FileAttached {
                        name, size, label, ..
                    } => {
                        let l = label.as_deref().unwrap_or(name.as_str());
                        eprintln!("\n[ATTACHED] {} ({})", l, size);
                    }
                    StreamEvent::TodoUpdated { items } => {
                        let done = items.iter().filter(|i| i.status == "done").count();
                        eprintln!("\n[CHECKLIST] {done}/{} items", items.len());
                    }
                    StreamEvent::AskUser {
                        id,
                        question,
                        options,
                        multi_select,
                    } => {
                        let (answer, selected) =
                            prompt_ask_user_stdin(question, options, multi_select).await?;
                        let _ = runtime.resolve_ask_user(&id, answer, selected).await;
                    }
                    StreamEvent::SubagentStart {
                        id,
                        role,
                        persona,
                        prompt_preview,
                    } => {
                        eprintln!("\n[SUBAGENT START {id} {role}/{persona}] {prompt_preview}");
                    }
                    StreamEvent::SubagentDone {
                        id,
                        role,
                        status,
                        elapsed_ms,
                        tir_hops,
                        ..
                    } => {
                        eprintln!(
                            "\n[SUBAGENT DONE {id} {role}] status={status} tir_hops={tir_hops} elapsed={elapsed_ms}ms"
                        );
                    }
                    StreamEvent::CheckpointCreated {
                        turn_id, tree_hash, ..
                    } => {
                        let end = tree_hash.floor_char_boundary(tree_hash.len().min(10));
                        let short = &tree_hash[..end];
                        eprintln!("\n[CHECKPOINT] turn={turn_id} tree={short}");
                    }
                    StreamEvent::Done { trace } => {
                        eprintln!(
                            "\n--- continued session={} tir_hops={} rollbacks={} decode={:.1} tok/s ---",
                            sid,
                            trace.tir_hops.len(),
                            trace.kv_rollbacks,
                            trace.decode_tok_s
                        );
                    }
                    StreamEvent::SubagentProgress {
                        id,
                        role,
                        step,
                        max_steps,
                        activity,
                        ..
                    } => {
                        eprintln!("\n[SUBAGENT] {role} ({id}) {step}/{max_steps} · {activity}");
                    }
                    StreamEvent::Error { message } => {
                        eprintln!("\n[ERROR] {message}");
                    }
                }
            }
            let _ = ch.await;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }

    Ok(())
}

async fn cmd_status(cli: &Cli) -> Result<()> {
    let cfg = load_config(cli)?;
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    let basalt = BasaltClient::new(&cfg);
    let st = basalt.fetch_status().await;
    let tok_ok = cfg.load_kernel_token().is_some();
    println!("Modesty Status");
    println!("  endpoint:     {}", cfg.base_url);
    println!(
        "  model:        {} (thinking={})",
        cfg.model, cfg.thinking_level
    );
    println!("  tir_mode:     {}", cfg.tir_mode);
    println!(
        "  kernel_token: {}",
        if tok_ok { "loaded" } else { "missing" }
    );
    if st.reachable {
        println!(
            "  basalt:       {} (loaded={}, ctx={})",
            st.model, st.loaded, st.ctx
        );
        if st.telemetry {
            println!(
                "  gpu_vram:     {:.1} / {:.1} MiB ({:.0}°C)",
                st.vram_used_mib, st.vram_total_mib, st.temp_c
            );
        } else {
            // Remote front end without /status: unknown, not zero.
            println!("  gpu_vram:     n/a (backend serves no /status)");
        }
    } else {
        println!("  basalt:       unreachable");
    }
    let manifests =
        PluginRegistry::load_manifests_from_dir(data_dir.join("plugins")).unwrap_or_default();
    let enabled = manifests.iter().filter(|m| m.enabled).count();
    println!("  plugins:      {} configured plugin(s)", enabled);
    let rsi_path = data_dir.join("rsi.db");
    if rsi_path.exists() {
        let rsi = RsiStore::open(&rsi_path)?;
        let sc = rsi.scorecard(500)?;
        println!("\n{}", RsiStore::format_scorecard(&sc));
    }
    Ok(())
}

async fn cmd_models(cli: &Cli) -> Result<()> {
    let cfg = load_config(cli)?;
    let basalt = BasaltClient::new(&cfg);
    let models = basalt.fetch_models(&cfg.model).await;
    println!("Active model:    {}", cfg.model);
    println!(
        "Thinking level:  {} (options: off, low, medium, high, max)",
        cfg.thinking_level
    );
    println!("\nAvailable models ({}):", models.len());
    for m in models {
        let mark = if m.id == cfg.model { "*" } else { " " };
        let loaded = if m.loaded { " [loaded]" } else { "" };
        let ctx = m
            .max_model_len
            .map(|c| format!(" ({}K ctx)", c / 1024))
            .unwrap_or_default();
        println!(" {mark} {:<24} {}{}{}", m.id, m.owned_by, ctx, loaded);
    }
    Ok(())
}

fn cmd_secret(cli: &Cli, action: SecretAction) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&dir)?;
    let mut vault = SecretVault::open_or_create_auto(&dir, passphrase(cli).as_deref())
        .context("failed to open vault")?;
    match action {
        SecretAction::Set {
            scope,
            name,
            value,
            stdin,
        } => {
            use std::io::{IsTerminal, Read};
            let secret_val = if stdin || (value.is_none() && !io::stdin().is_terminal()) {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed to read secret value from stdin")?;
                buf.trim_end_matches(&['\r', '\n'][..]).to_string()
            } else if let Some(v) = value {
                eprintln!(
                    "warning: passing secrets via command-line argument may expose them in shell history and process listings; prefer `modesty secret set {scope} {name} --stdin`"
                );
                v
            } else {
                eprint!("Enter secret value for secret://{scope}/{name} (or pass --stdin): ");
                io::stderr().flush()?;
                let mut line = String::new();
                io::stdin().lock().read_line(&mut line)?;
                line.trim_end_matches(&['\r', '\n'][..]).to_string()
            };
            if secret_val.is_empty() {
                anyhow::bail!("secret value cannot be empty");
            }
            vault.set(&scope, &name, &secret_val)?;
            println!("stored secret://{scope}/{name}");
        }
        SecretAction::List => {
            let handles = vault.list_handles();
            if handles.is_empty() {
                println!("(vault empty)");
            } else {
                for h in handles {
                    println!("{h}");
                }
            }
        }
        SecretAction::Rm { scope, name } => {
            let removed = vault.remove(&scope, &name)?;
            println!(
                "{}",
                if removed {
                    format!("removed secret://{scope}/{name}")
                } else {
                    format!("not found: secret://{scope}/{name}")
                }
            );
        }
    }
    Ok(())
}

fn cmd_rsi(cli: &Cli, action: RsiAction) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&dir)?;
    let store = RsiStore::open(dir.join("rsi.db")).context("failed to open RSI store")?;
    match action {
        RsiAction::Status { last } => {
            let sc = store.scorecard(last)?;
            print!("{}", RsiStore::format_scorecard(&sc));
        }
        RsiAction::Export {
            out_path,
            limit,
            full,
        } => {
            if full {
                let redactor = modesty_secrets::SecretRedactor::default_patterns();
                let (total, full_n) = store.export_full_trajectories_jsonl(
                    dir.join("sessions.db"),
                    &out_path,
                    limit,
                    &redactor,
                )?;
                println!(
                    "exported {total} zero-PII trajectories ({full_n} with full messages) -> {}",
                    out_path.display()
                );
            } else {
                let n = store.export_jsonl(&out_path, limit)?;
                println!("exported {n} zero-PII traces -> {}", out_path.display());
            }
        }
        RsiAction::Train { execute, out_dir } => {
            let mut tcfg = RsiTrainConfig::default();
            if let Some(d) = out_dir {
                tcfg.out_dir = d;
            }
            let res = RsiStore::run_train(&tcfg, !execute)?;
            println!("{}", res.summary);
            println!("command: {}", res.command);
            if let Some(w) = res.winner_json {
                println!("winner: {}", serde_json::to_string_pretty(&w)?);
            }
        }
        RsiAction::Triage { dry_run, input } => {
            let rel = Path::new("scripts").join("coevolution_router.py");
            let Some(script) = find_in_repo(&rel) else {
                eprintln!(
                    "Co-evolution router script not found ({} under $MODESTY_REPO_DIR, the checkout this binary was built from, or ~/modesty).",
                    rel.display()
                );
                std::process::exit(1);
            };
            let mut cmd = std::process::Command::new(modesty_gateways::resolve_python_binary());
            cmd.arg(&script);
            if dry_run {
                cmd.arg("--dry-run");
            }
            if let Some(inp) = input {
                cmd.arg("--input").arg(inp);
            }
            let status = cmd
                .status()
                .with_context(|| format!("failed to run {}", script.display()))?;
            if !status.success() {
                anyhow::bail!("coevolution_router.py exited with {}", status);
            }
        }
        RsiAction::Synth {
            dry_run,
            full_export,
        } => {
            let rel = Path::new("scripts").join("rsi_eval_synth.py");
            let Some(script) = find_in_repo(&rel) else {
                anyhow::bail!("{} not found", rel.display());
            };
            let mut cmd = std::process::Command::new(modesty_gateways::resolve_python_binary());
            cmd.arg(&script);
            if dry_run {
                cmd.arg("--dry-run");
            }
            if let Some(fe) = full_export {
                cmd.arg("--full-export").arg(fe);
            }
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("rsi_eval_synth.py exited with {}", status);
            }
        }
        RsiAction::FastLoop {
            dry_run,
            live_eval,
            base_url,
            model,
        } => {
            let rel = Path::new("scripts").join("rsi_fast_loop.py");
            let Some(script) = find_in_repo(&rel) else {
                anyhow::bail!("{} not found", rel.display());
            };
            let mut cmd = std::process::Command::new(modesty_gateways::resolve_python_binary());
            cmd.arg(&script)
                .arg("--base-url")
                .arg(base_url)
                .arg("--model")
                .arg(model);
            if dry_run {
                cmd.arg("--dry-run");
            }
            if live_eval {
                cmd.arg("--live-eval");
            }
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("rsi_fast_loop.py exited with {}", status);
            }
        }
    }
    Ok(())
}

fn cmd_audit(cli: &Cli, limit: usize, action: Option<AuditAction>) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    let audit_path = dir.join("audit.db");
    if let Some(AuditAction::Verify { json }) = action {
        let report = if audit_path.exists() {
            let audit = AuditLog::open(&audit_path).context("failed to open audit log")?;
            audit.verify_chain()?
        } else {
            let audit = AuditLog::in_memory()?;
            audit.verify_chain()?
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!("Audit Chain Verification");
            println!(
                "  status:          {}",
                if report.ok { "OK" } else { "TAMPERED / BROKEN" }
            );
            println!("  total_records:   {}", report.total);
            println!("  verified_chain:  {}", report.verified);
            println!("  legacy_unhashed: {}", report.legacy_unhashed);
            println!("  head_hash:       {}", report.head_hash);
            if let Some(rowid) = report.broken_rowid {
                println!(
                    "  broken_row:      rowid={} id={}",
                    rowid,
                    report.broken_id.as_deref().unwrap_or("?")
                );
            }
            println!("  message:         {}", report.message);
        }
        if !report.ok {
            std::process::exit(1);
        }
        return Ok(());
    }

    if !audit_path.exists() {
        println!("(no audit records yet)");
        return Ok(());
    }
    let audit = AuditLog::open(&audit_path).context("failed to open audit log")?;
    let rows = audit.recent(limit)?;
    if rows.is_empty() {
        println!("(no audit records yet)");
    } else {
        for r in rows {
            println!(
                "{} [{}] {} ({}) {}",
                r.ts,
                r.decision,
                r.kind,
                if r.ok { "ok" } else { "err" },
                r.summary
            );
        }
    }
    Ok(())
}

fn cmd_scope(cli: &Cli, action: ScopeAction) -> Result<()> {
    let cfg = load_config(cli)?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    let scopes = ScopesFile::load_or_default(&dir);
    if let Some(e) = &scopes.load_error {
        eprintln!("error: {e}");
        eprintln!("(showing built-in scopes only; tool access is blocked until it is fixed)");
    }
    match action {
        ScopeAction::List { json } => {
            let list = scopes.list();
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                println!(
                    "{:<14} {:<20} {:<14} ROOTS",
                    "SCOPE", "HINDSIGHT_BANK", "NO_RSI_EXPORT"
                );
                for s in list {
                    let roots = if s.allowed_roots.is_empty() {
                        "(none / default)".to_string()
                    } else {
                        s.allowed_roots.join(", ")
                    };
                    println!(
                        "{:<14} {:<20} {:<14} {}",
                        s.name,
                        s.hindsight_bank,
                        s.no_rsi_export,
                        roots
                    );
                }
            }
        }
    }
    Ok(())
}

fn cmd_checkpoint(cli: &Cli, action: CheckpointAction) -> Result<()> {
    let cfg = load_config(cli)?;
    match action {
        CheckpointAction::List { session, json } => {
            let mgr = CheckpointManager::new(PathBuf::from(&cfg.cwd));
            let items = mgr.list_checkpoints(&session)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if items.is_empty() {
                println!("(no checkpoints for session '{session}')");
            } else {
                println!("{:<28} {:<12} REF", "TURN_ID", "TREE");
                for cp in items {
                    let end = cp.tree_hash.floor_char_boundary(cp.tree_hash.len().min(10));
                    let short = &cp.tree_hash[..end];
                    println!("{:<28} {:<12} {}", cp.turn_id, short, cp.ref_name);
                }
            }
        }
        CheckpointAction::Restore { session, turn } => {
            let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
            std::fs::create_dir_all(&data_dir)?;
            let pw = passphrase(cli);
            let vault = SecretVault::open_or_create_auto(&data_dir, pw.as_deref())
                .context("failed to open secrets vault")?;
            let runtime = ModestyRuntime::init_with_passphrase(cfg, vault, pw)?;
            let res = runtime.restore_checkpoint(&session, &turn)?;
            println!("{}", res.message);
            if let Some(ref backup) = res.backup_ref {
                println!("  safety_backup: {backup}");
            }
            println!("  tree_hash:     {}", res.tree_hash);
        }
    }
    Ok(())
}

/// Durable long-running jobs (modesty_core::jobs). Pure synchronous path:
/// opens only <data-dir>/jobs.db and never builds the runtime, so it is
/// safe to run while the gateway is up. Job workdir: <data-dir>/job-work.
fn cmd_jobs(cli: &Cli, action: JobsAction) -> Result<()> {
    use modesty_core::jobs::*;
    let cfg = load_config(cli)?;
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&data_dir).context("failed to create modesty data dir")?;
    let store = std::sync::Arc::new(JobStore::open(&data_dir.join("jobs.db"))?);
    let workdir = data_dir.join("job-work");
    let system = Actor::new("modesty-cli", ActorRole::System);
    let human = Actor::new("operator", ActorRole::Human);
    let print = |v: serde_json::Value| -> Result<()> {
        println!("{}", serde_json::to_string_pretty(&v)?);
        Ok(())
    };
    let build_runtime_effector = || -> Result<(tokio::runtime::Runtime, modesty_core::RuntimeMilestoneEffector)> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("failed to start runtime for jobs milestone effector")?;
        let basalt = modesty_core::BasaltClient::new(&cfg);
        let model = if cfg.model.trim().is_empty() {
            "inkling2-mini".to_string()
        } else {
            cfg.model.clone()
        };
        let eff = modesty_core::RuntimeMilestoneEffector::new(
            std::sync::Arc::clone(&store),
            basalt,
            model,
            cfg.thinking_level,
            rt.handle().clone(),
        );
        Ok((rt, eff))
    };
    let current_pin =
        probe_status_pin(&cfg.base_url, env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| {
            let model = if cfg.model.trim().is_empty() {
                "inkling2-mini-rsi-v7"
            } else {
                cfg.model.as_str()
            };
            VersionPin::current(
                env!("CARGO_PKG_VERSION"),
                model,
                "core6-18/passes3",
                "nvfp4",
            )
        });
    match action {
        JobsAction::Create { plan } => {
            let text = std::fs::read_to_string(&plan)
                .with_context(|| format!("failed to read plan {}", plan.display()))?;
            let plan: JobPlan = serde_json::from_str(&text).context("plan is not valid JSON")?;
            let job_id = store.create_job(&plan, &system)?;
            print(serde_json::json!({ "job_id": job_id }))
        }
        JobsAction::Run { job_id } => {
            let (_rt, effector) = build_runtime_effector()?;
            let opts = RunOptions::new(unique_owner("modesty-cli"), workdir);
            let outcome = run_job(&store, &job_id, &effector, &opts)?;
            print(serde_json::to_value(&outcome)?)
        }
        JobsAction::Resume {
            job_id,
            accept_new_version,
        } => {
            let (_rt, effector) = build_runtime_effector()?;
            let opts = ResumeOptions {
                run: RunOptions::new(unique_owner("modesty-cli"), workdir),
                data_dir: data_dir.clone(),
                current_pin,
                accept_new_version,
            };
            let outcome = resume_job(&store, &job_id, &effector, &opts)?;
            print(serde_json::to_value(&outcome)?)
        }
        JobsAction::Status { job_id } => print(serde_json::to_value(store.get_state(&job_id)?)?),
        JobsAction::List => print(serde_json::to_value(list_jobs(&store)?)?),
        JobsAction::Approve { job_id, step } => {
            approve_step(&store, &job_id, &step, &human)?;
            print(serde_json::json!({ "ok": true }))
        }
        JobsAction::Deny { job_id, step } => {
            deny_step(&store, &job_id, &step, &human)?;
            print(serde_json::json!({ "ok": true }))
        }
        JobsAction::Control { job_id, value } => {
            let control = Control::parse(&value).ok_or_else(|| {
                anyhow::anyhow!("unknown control '{value}' (run|pause|stop|kill)")
            })?;
            set_control(&store, &job_id, &human, control)?;
            print(serde_json::json!({ "ok": true }))
        }
        JobsAction::Verify { job_id } => {
            let verifier = Actor::new("verifier", ActorRole::Verifier);
            let passes = verify_job(&store, &job_id, &verifier, &workdir)?;
            print(serde_json::json!({ "passes": passes }))
        }
        JobsAction::Tick => {
            let (_rt, effector) = build_runtime_effector()?;
            let opts = ResumeOptions {
                run: RunOptions::new(unique_owner("scheduler"), workdir),
                data_dir: data_dir.clone(),
                current_pin,
                accept_new_version: false,
            };
            let report = scheduler_tick(&store, "modesty-cli", &effector, &opts)?;
            print(serde_json::to_value(&report)?)
        }
        JobsAction::Reports { job_id } => {
            print(serde_json::to_value(collect_reports(&store, &job_id)?)?)
        }
    }
}

/// Places a Modesty checkout may live, in priority order: `$MODESTY_REPO_DIR`,
/// the checkout this binary was built in (`<repo>/target/<profile>/modesty`),
/// then `~/modesty`.
fn repo_dir_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(repo) = std::env::var("MODESTY_REPO_DIR") {
        let trimmed = repo.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(repo) = exe
            .ancestors()
            .skip(1)
            .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("crates").is_dir())
        {
            out.push(repo.to_path_buf());
        }
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join("modesty"));
    }
    out
}

/// First existing `<repo>/<rel>` across [`repo_dir_candidates`].
fn find_in_repo(rel: &Path) -> Option<PathBuf> {
    repo_dir_candidates()
        .into_iter()
        .map(|repo| repo.join(rel))
        .find(|p| p.exists())
}

/// The program that starts the desktop app from `desktop_dir`. Unix runs
/// `launch.sh` (sandbox and glass flags). Windows cannot exec a shell
/// script, so it starts Electron directly, as the Start-menu shortcut does.
fn desktop_launch_command(desktop_dir: &Path) -> Option<std::process::Command> {
    let bin_name = if cfg!(windows) {
        "modesty-desktop.exe"
    } else {
        "modesty-desktop"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                let mut cmd = std::process::Command::new(sibling);
                cmd.env("MODESTY_DESKTOP_DIR", desktop_dir);
                return Some(cmd);
            }
        }
    }
    if cfg!(windows) {
        let mut cmd = std::process::Command::new(bin_name);
        cmd.env("MODESTY_DESKTOP_DIR", desktop_dir);
        Some(cmd)
    } else {
        let script = desktop_dir.join("launch.sh");
        script.is_file().then(|| std::process::Command::new(script))
    }
}

fn cmd_ui(args: &[String]) -> Result<()> {
    let Some((desktop_dir, mut cmd)) = repo_dir_candidates()
        .into_iter()
        .map(|repo| repo.join("desktop"))
        .find_map(|dir| desktop_launch_command(&dir).map(|cmd| (dir, cmd)))
    else {
        let what = if cfg!(windows) {
            r"desktop\node_modules\electron\dist\electron.exe (run `npm install` in desktop\ first)"
        } else {
            "desktop/launch.sh"
        };
        anyhow::bail!(
            "Modesty desktop launcher not found: looked for {what} under $MODESTY_REPO_DIR, the checkout this binary was built from, and ~/modesty"
        );
    };
    let launcher = PathBuf::from(cmd.get_program());

    let child = cmd
        .current_dir(&desktop_dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("failed to spawn {}", launcher.display()))?;
    println!(
        "Launched Sovereign Studio UI (pid={}) via {}",
        child.id(),
        launcher.display()
    );
    Ok(())
}

async fn cmd_plugins(runtime: &Arc<ModestyRuntime>) -> Result<()> {
    let reg = runtime.plugins.lock().await;
    let statuses = reg.plugin_statuses();
    println!("Plugins & Connectors ({}):", statuses.len());
    for st in statuses {
        let m = &st.manifest;
        let state = if st.connected {
            format!("connected ({}R/{}W)", st.read_only_count, st.write_count)
        } else if !m.enabled {
            "disabled".to_string()
        } else if let Some(err) = &st.last_error {
            format!("error: {err}")
        } else {
            "disconnected".to_string()
        };
        println!(
            "  {} [{:?}] {} scopes={:?}",
            m.name, m.transport, state, m.secret_scopes
        );
    }
    let tools = reg.list_tools();
    println!("Active MCP tools ({}):", tools.len());
    for t in tools {
        let tag = if t.read_only { "[R]" } else { "[W]" };
        println!("  {} {} — {}", tag, t.qualified_name, t.description);
    }
    Ok(())
}

fn tui_rt() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("failed to build TUI async runtime")
}

fn current_thread_rt() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to build async runtime")
}

fn main() -> Result<()> {
    // Multicall dispatch: invoking via `modesty-jobs` symlink or `modesty jobs --db ...`
    // runs the durable jobs worker CLI without building a separate binary.
    let raw_args: Vec<String> = std::env::args().collect();
    if let Some(arg0) = raw_args.first() {
        let stem = Path::new(arg0)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if stem.eq_ignore_ascii_case("modesty-jobs") {
            let slice = if raw_args.get(1).map(String::as_str) == Some("jobs") {
                &raw_args[2..]
            } else {
                &raw_args[1..]
            };
            return jobs_worker::run_from_args(slice);
        }
    }
    if raw_args.get(1).map(String::as_str) == Some("jobs")
        && raw_args.iter().skip(2).any(|a| a == "--db")
    {
        return jobs_worker::run_from_args(&raw_args[2..]);
    }

    let cli = Cli::parse();

    // Pure synchronous subcommands: zero Tokio threads, zero TLS/plugin overhead
    match cli.command.clone() {
        Some(Command::Personas) => return cmd_personas(),
        Some(Command::Secret { action }) => return cmd_secret(&cli, action),
        Some(Command::Rsi { action }) => return cmd_rsi(&cli, action),
        Some(Command::Audit { limit, action }) => return cmd_audit(&cli, limit, action),
        Some(Command::Scope { action }) => return cmd_scope(&cli, action),
        Some(Command::Checkpoint { action }) => return cmd_checkpoint(&cli, action),
        Some(Command::Jobs { action }) => return cmd_jobs(&cli, action),
        Some(Command::Ui { args }) => return cmd_ui(&args),
        Some(Command::Update { action }) => {
            let cfg = load_config(&cli)?;
            return tui_rt()?.block_on(update::run_update_cmd(&cfg, action));
        }
        Some(Command::Sites { action }) => {
            let cfg = load_config(&cli)?;
            return tui_rt()?.block_on(sites::run_sites_cmd(&cfg, action));
        }
        Some(Command::Portable {
            dir,
            base_url,
            desktop,
            binary,
        }) => {
            return cmd_portable(dir, base_url.as_deref(), desktop, binary.as_deref());
        }
        _ => {}
    }

    init_logging();

    match cli.command.clone() {
        None => tui_rt()?.block_on(async {
            let (runtime, _dir) = build_runtime(&cli, true, true).await?;
            run_tui(runtime, None).await
        }),
        Some(Command::Tui { session }) => tui_rt()?.block_on(async {
            let (runtime, _dir) = build_runtime(&cli, true, true).await?;
            run_tui(runtime, session).await
        }),
        Some(Command::Ask {
            prompt,
            session,
            show_thinking,
            no_plugins,
        }) => tui_rt()?.block_on(cmd_ask(&cli, prompt, session, show_thinking, no_plugins)),
        Some(Command::Serve { bind, telegram }) => {
            let workers = std::thread::available_parallelism()
                .map(|n| n.get().clamp(4, 8))
                .unwrap_or(4);
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_all()
                .build()
                .context("failed to build server runtime")?;
            rt.block_on(async {
                // Start MCP plugins in background so HTTP binds and passes health check immediately
                let (runtime, _dir) = build_runtime(&cli, true, true).await?;
                let bind_addr = bind.unwrap_or_else(|| runtime.config.bind_addr.clone());
                if telegram {
                    // Telegram is started by serve_web's autostart (single gateway loop).
                    // Just warn here if no token is available at all.
                    let has_token = {
                        let v = runtime.vault.read().await;
                        v.get_unscoped("telegram", "bot_token").is_some()
                    } || std::env::var("TELEGRAM_BOT_TOKEN").is_ok();
                    if !has_token {
                        eprintln!(
                            "warning: no telegram bot token (set via `modesty secret set telegram bot_token ...` or TELEGRAM_BOT_TOKEN)"
                        );
                    }
                }
                serve_web(runtime, &bind_addr).await
            })
        }
        Some(Command::Status) => current_thread_rt()?.block_on(cmd_status(&cli)),
        Some(Command::Models) => current_thread_rt()?.block_on(cmd_models(&cli)),
        Some(Command::Plugins) => current_thread_rt()?.block_on(async {
            let (runtime, _dir) = build_runtime(&cli, true, false).await?;
            cmd_plugins(&runtime).await
        }),
        Some(
            Command::Personas
            | Command::Secret { .. }
            | Command::Rsi { .. }
            | Command::Audit { .. }
            | Command::Scope { .. }
            | Command::Checkpoint { .. }
            | Command::Jobs { .. }
            | Command::Ui { .. }
            | Command::Update { .. }
            | Command::Sites { .. }
            | Command::Portable { .. },
        ) => {
            unreachable!()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn cli_parses_five_pillar_subcommands() {
        let c1 = Cli::try_parse_from(["modesty", "audit", "verify", "--json"]).unwrap();
        assert!(matches!(
            c1.command,
            Some(Command::Audit {
                action: Some(AuditAction::Verify { json: true }),
                ..
            })
        ));

        let c2 = Cli::try_parse_from(["modesty", "scope", "list"]).unwrap();
        assert!(matches!(
            c2.command,
            Some(Command::Scope {
                action: ScopeAction::List { json: false }
            })
        ));

        let c3 = Cli::try_parse_from(["modesty", "rsi", "triage", "--dry-run"]).unwrap();
        assert!(matches!(
            c3.command,
            Some(Command::Rsi {
                action: RsiAction::Triage { dry_run: true, .. }
            })
        ));

        let c4 = Cli::try_parse_from(["modesty", "audit", "--limit", "5"]).unwrap();
        assert!(matches!(
            c4.command,
            Some(Command::Audit {
                limit: 5,
                action: None
            })
        ));

        let c5 =
            Cli::try_parse_from(["modesty", "checkpoint", "list", "sess-1", "--json"]).unwrap();
        assert!(matches!(
            c5.command,
            Some(Command::Checkpoint {
                action: CheckpointAction::List { ref session, json: true }
            }) if session == "sess-1"
        ));

        let c6 =
            Cli::try_parse_from(["modesty", "checkpoint", "restore", "sess-1", "turn-2"]).unwrap();
        assert!(matches!(
            c6.command,
            Some(Command::Checkpoint {
                action: CheckpointAction::Restore { ref session, ref turn }
            }) if session == "sess-1" && turn == "turn-2"
        ));

        let c7 = Cli::try_parse_from(["modesty", "ui"]).unwrap();
        assert!(matches!(c7.command, Some(Command::Ui { .. })));

        let c8 = Cli::try_parse_from(["modesty", "gui"]).unwrap();
        assert!(matches!(c8.command, Some(Command::Ui { .. })));

        let c9 = Cli::try_parse_from(["modesty", "desktop"]).unwrap();
        assert!(matches!(c9.command, Some(Command::Ui { .. })));

        let c10 = Cli::try_parse_from([
            "modesty",
            "secret",
            "set",
            "telegram",
            "bot_token",
            "--stdin",
        ])
        .unwrap();
        assert!(matches!(
            c10.command,
            Some(Command::Secret {
                action: SecretAction::Set {
                    ref scope,
                    ref name,
                    value: None,
                    stdin: true
                }
            }) if scope == "telegram" && name == "bot_token"
        ));
    }

    #[test]
    fn rust_log_parser_matches_level_tokens_not_module_substrings() {
        assert_eq!(parse_rust_log_level(""), Some(tracing::Level::WARN));
        assert_eq!(parse_rust_log_level("info"), Some(tracing::Level::INFO));
        assert_eq!(parse_rust_log_level("DEBUG"), Some(tracing::Level::DEBUG));
        assert_eq!(parse_rust_log_level("off"), None);
        // Module name contains "error", but directive level is warn — must NOT become ERROR!
        assert_eq!(
            parse_rust_log_level("my_error_tracker=warn"),
            Some(tracing::Level::WARN)
        );
        // Module name contains "trace", directive level is error — must be ERROR, not TRACE!
        assert_eq!(
            parse_rust_log_level("my_trace_helper=error"),
            Some(tracing::Level::ERROR)
        );
        // Multiple directives pick the most verbose requested level
        assert_eq!(
            parse_rust_log_level("modesty_core=info,hyper=warn"),
            Some(tracing::Level::INFO)
        );
    }

    #[test]
    fn no_color_spec_and_te_ansi_formatting() {
        use std::ffi::OsStr;

        // Per no-color.org: unset or empty string does NOT disable color; non-empty DOES.
        assert!(!te_ansi::no_color_active(None));
        assert!(!te_ansi::no_color_active(Some(OsStr::new(""))));
        assert!(te_ansi::no_color_active(Some(OsStr::new("1"))));
        assert!(te_ansi::no_color_active(Some(OsStr::new("true"))));

        // te_ansi paint_with formatting
        assert_eq!(
            te_ansi::paint_with(true, "1;38;2;240;84;40", "MODESTY"),
            "\x1b[1;38;2;240;84;40mMODESTY\x1b[0m"
        );
        assert_eq!(
            te_ansi::paint_with(false, "1;38;2;240;84;40", "MODESTY"),
            "MODESTY"
        );

        // kv_led renders correct bar length (12 cells total) and clamps >100%
        let bar_mid = te_ansi::kv_led(50, 100, 12);
        let stripped_mid = sanitize_terminal_text(&bar_mid);
        assert_eq!(stripped_mid.chars().count(), 12);
        assert_eq!(stripped_mid.chars().filter(|&c| c == '▪').count(), 6);

        let bar_over = te_ansi::kv_led(500, 100, 12);
        let stripped_over = sanitize_terminal_text(&bar_over);
        assert_eq!(stripped_over.chars().filter(|&c| c == '▪').count(), 12);
    }
}
