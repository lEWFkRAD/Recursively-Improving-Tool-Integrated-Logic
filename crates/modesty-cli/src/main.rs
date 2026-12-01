use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use modesty_core::{ModestyConfig, ModestyRuntime, StreamEvent};
use modesty_gateways::{run_telegram_gateway, serve_web};
use modesty_plugins::PluginRegistry;
use modesty_rsi::{RsiStore, RsiTrainConfig};
use modesty_secrets::SecretVault;
use modesty_tui::run_tui;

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
    /// Show recent append-only audit log entries
    Audit {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// List discovered plugin manifests and active MCP tools
    Plugins,
    /// List built-in personas (mirroring Hermes profiles)
    Personas,
}

#[derive(Clone, Subcommand)]
enum SecretAction {
    Set { scope: String, name: String, value: String },
    List,
    Rm { scope: String, name: String },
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
    },
    Train {
        /// Actually run training (default is dry-run since live Basalt is paused during training)
        #[arg(long)]
        execute: bool,
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
}

fn passphrase(cli: &Cli) -> Option<String> {
    std::env::var(&cli.passphrase_env)
        .ok()
        .filter(|s| !s.is_empty())
}

fn load_config(cli: &Cli) -> ModestyConfig {
    let mut cfg = ModestyConfig::load_or_default(cli.config.as_deref());
    if let Some(cwd) = &cli.cwd {
        cfg.cwd = cwd.to_string_lossy().to_string();
    }
    if cli.auto_approve {
        cfg.auto_approve = true;
    }
    if let Some(p) = &cli.persona {
        cfg.persona = Some(p.clone());
    }
    cfg
}

async fn build_runtime(cli: &Cli) -> Result<(Arc<ModestyRuntime>, PathBuf)> {
    let cfg = load_config(cli);
    let data_dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&data_dir).context("failed to create modesty data dir")?;

    let vault = SecretVault::open_or_create_auto(&data_dir, passphrase(cli).as_deref())
        .context("failed to open secrets vault")?;
    let runtime = ModestyRuntime::init(cfg, vault).context("failed to initialize runtime")?;

    // Auto-load plugins from <data_dir>/plugins
    let plugins_dir = data_dir.join("plugins");
    if plugins_dir.exists() {
        let manifests = PluginRegistry::load_manifests_from_dir(&plugins_dir)
            .context("failed to load plugin manifests")?;
        if !manifests.is_empty() {
            let mut reg = runtime.plugins.lock().await;
            for m in manifests {
                reg.register_manifest(m);
            }
            let vault_guard = runtime.vault.read().await;
            let results = reg.start_all(&vault_guard).await;
            for (name, res) in results {
                if let Err(err) = res {
                    tracing::warn!("plugin '{}' failed to start: {}", name, err);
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

async fn cmd_ask(
    cli: &Cli,
    prompt: Vec<String>,
    session: Option<String>,
    show_thinking: bool,
) -> Result<()> {
    let (runtime, _dir) = build_runtime(cli).await?;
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
        if let Err(e) = rt_task.run_turn(&sid_task, &prompt_text, tx_task.clone()).await {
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
                let mark = if ok { "⚡" } else { "⚠" };
                eprintln!("\n[TIR {mark} {tool} {latency_ms:.1}ms] {summary}");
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
            StreamEvent::Done { trace } => {
                eprintln!(
                    "\n--- session={} tir_hops={} rollbacks={} decode={:.1} tok/s ---",
                    sid,
                    trace.tir_hops.len(),
                    trace.kv_rollbacks,
                    trace.decode_tok_s
                );
            }
            StreamEvent::Error { message } => {
                eprintln!("\n[ERROR] {message}");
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
            eprint!("Approve pending effect {pid}? [y/N]: ");
            io::stderr().flush()?;
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            let approve = matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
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
                        stdout.write_all(text.as_bytes())?;
                        stdout.flush()?;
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
                    StreamEvent::Done { trace } => {
                        eprintln!(
                            "\n--- continued session={} tir_hops={} rollbacks={} decode={:.1} tok/s ---",
                            sid,
                            trace.tir_hops.len(),
                            trace.kv_rollbacks,
                            trace.decode_tok_s
                        );
                    }
                    StreamEvent::Error { message } => {
                        eprintln!("\n[ERROR] {message}");
                    }
                    _ => {}
                }
            }
            let _ = ch.await;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }

    Ok(())
}

async fn cmd_status(runtime: &Arc<ModestyRuntime>) -> Result<()> {
    let st = runtime.basalt.fetch_status().await;
    let tok_ok = runtime.config.load_kernel_token().is_some();
    println!("Modesty Status");
    println!("  endpoint:     {}", runtime.config.base_url);
    println!("  tir_mode:     {}", runtime.config.tir_mode);
    println!(
        "  kernel_token: {}",
        if tok_ok { "loaded" } else { "missing" }
    );
    if st.reachable {
        println!(
            "  basalt:       {} (loaded={}, ctx={})",
            st.model, st.loaded, st.ctx
        );
        println!(
            "  gpu_vram:     {:.1} / {:.1} MiB ({:.0}°C)",
            st.vram_used_mib, st.vram_total_mib, st.temp_c
        );
    } else {
        println!("  basalt:       unreachable");
    }
    let plugins = runtime.plugins.lock().await.list_tools().len();
    let pending = runtime.effects.list_pending().len();
    println!("  plugins:      {} active MCP tool(s)", plugins);
    println!("  pending:      {} approval(s)", pending);
    let sc = runtime.rsi.scorecard(500)?;
    println!("\n{}", RsiStore::format_scorecard(&sc));
    Ok(())
}

fn cmd_secret(cli: &Cli, action: SecretAction) -> Result<()> {
    let cfg = load_config(cli);
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&dir)?;
    let mut vault = SecretVault::open_or_create_auto(&dir, passphrase(cli).as_deref())
        .context("failed to open vault")?;
    match action {
        SecretAction::Set { scope, name, value } => {
            vault.set(&scope, &name, &value)?;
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
    let cfg = load_config(cli);
    let dir = ModestyConfig::expand_path(&cfg.data_dir);
    std::fs::create_dir_all(&dir)?;
    let store = RsiStore::open(dir.join("rsi.db")).context("failed to open RSI store")?;
    match action {
        RsiAction::Status { last } => {
            let sc = store.scorecard(last)?;
            print!("{}", RsiStore::format_scorecard(&sc));
        }
        RsiAction::Export { out_path, limit } => {
            let n = store.export_jsonl(&out_path, limit)?;
            println!("exported {n} zero-PII traces -> {}", out_path.display());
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
    }
    Ok(())
}

async fn cmd_audit(runtime: &Arc<ModestyRuntime>, limit: usize) -> Result<()> {
    let rows = runtime.effects.audit_recent(limit)?;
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

async fn cmd_plugins(runtime: &Arc<ModestyRuntime>) -> Result<()> {
    let reg = runtime.plugins.lock().await;
    let manifests = reg.list_manifests();
    println!("Manifests ({}):", manifests.len());
    for m in manifests {
        println!(
            "  {} [{:?}] enabled={} scopes={:?}",
            m.name, m.transport, m.enabled, m.secret_scopes
        );
    }
    let tools = reg.list_tools();
    println!("Active MCP tools ({}):", tools.len());
    for t in tools {
        println!("  {} — {}", t.qualified_name, t.description);
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = tracing_subscriber::fmt::Subscriber::builder()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();

    let cli = Cli::parse();

    match cli.command.clone() {
        None => {
            let (runtime, _dir) = build_runtime(&cli).await?;
            run_tui(runtime, None).await?;
        }
        Some(Command::Tui { session }) => {
            let (runtime, _dir) = build_runtime(&cli).await?;
            run_tui(runtime, session).await?;
        }
        Some(Command::Ask {
            prompt,
            session,
            show_thinking,
        }) => {
            cmd_ask(&cli, prompt, session, show_thinking).await?;
        }
        Some(Command::Serve { bind, telegram }) => {
            let (runtime, _dir) = build_runtime(&cli).await?;
            let bind_addr = bind.unwrap_or_else(|| runtime.config.bind_addr.clone());
            if telegram {
                let token = {
                    let v = runtime.vault.read().await;
                    v.get_unscoped("telegram", "bot_token")
                        .map(|s| s.to_string())
                }
                .or_else(|| std::env::var("TELEGRAM_BOT_TOKEN").ok());
                if let Some(tok) = token {
                    let rt_tg = runtime.clone();
                    let allowed = runtime.config.telegram_allowed_chat_ids.clone();
                    tokio::spawn(async move {
                        if let Err(e) = run_telegram_gateway(rt_tg, tok, allowed).await {
                            tracing::error!("telegram gateway stopped: {e}");
                        }
                    });
                } else {
                    eprintln!(
                        "warning: no telegram bot token (set via `modesty secret set telegram bot_token ...` or TELEGRAM_BOT_TOKEN)"
                    );
                }
            }
            serve_web(runtime, &bind_addr).await?;
        }
        Some(Command::Status) => {
            let (runtime, _dir) = build_runtime(&cli).await?;
            cmd_status(&runtime).await?;
        }
        Some(Command::Secret { action }) => {
            cmd_secret(&cli, action)?;
        }
        Some(Command::Rsi { action }) => {
            cmd_rsi(&cli, action)?;
        }
        Some(Command::Audit { limit }) => {
            let (runtime, _dir) = build_runtime(&cli).await?;
            cmd_audit(&runtime, limit).await?;
        }
        Some(Command::Plugins) => {
            let (runtime, _dir) = build_runtime(&cli).await?;
            cmd_plugins(&runtime).await?;
        }
        Some(Command::Personas) => {
            cmd_personas()?;
        }
    }

    Ok(())
}
