//! `modesty-jobs` — durable long-running job runner / inspector.
//!
//! This binary is the executable surface for the jobs engine in
//! `modesty_core::jobs`. It is used by:
//! - the systemd user timer (`modesty jobs tick` equivalent: `tick`),
//! - operators inspecting or steering jobs (status / control / approve),
//! - the chaos test harness, which kills this process mid-step and restarts
//!   it to prove crash recovery. Fault-injection hooks are env-gated:
//!   MODESTY_JOBS_CRASH_AFTER_INTENT / MODESTY_JOBS_CRASH_AFTER_EFFECT name
//!   a step id (or `*`) at which the process aborts at the exact crash
//!   windows the idempotency protocol exists for.
//!
//! It never touches the live gateway: it operates only on the jobs.db and
//! workdir it is pointed at.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use modesty_core::jobs::*;
use serde_json::json;

struct Args {
    db: PathBuf,
    workdir: PathBuf,
    data_dir: Option<PathBuf>,
    rest: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut db: Option<PathBuf> = None;
    let mut workdir: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--db" => {
                i += 1;
                db = Some(PathBuf::from(argv.get(i).context("--db needs a value")?));
            }
            "--workdir" => {
                i += 1;
                workdir = Some(PathBuf::from(
                    argv.get(i).context("--workdir needs a value")?,
                ));
            }
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(
                    argv.get(i).context("--data-dir needs a value")?,
                ));
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    Ok(Args {
        db: db.context("missing --db")?,
        workdir: workdir.unwrap_or_else(|| PathBuf::from(".")),
        data_dir,
        rest,
    })
}

fn flag(rest: &[String], name: &str) -> Option<String> {
    rest.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn has_flag(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

fn positional(rest: &[String], skip_flags: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if skip_flags.contains(&rest[i].as_str()) {
            i += 2;
        } else if rest[i].starts_with("--") {
            i += 1;
        } else {
            out.push(rest[i].clone());
            i += 1;
        }
    }
    out
}

fn current_pin(rest: &[String]) -> VersionPin {
    let engine_build =
        flag(rest, "--engine").unwrap_or_else(|| format!("{}+jobs", env!("CARGO_PKG_VERSION")));
    let status_url = flag(rest, "--status-url")
        .or_else(|| std::env::var("MODESTY_JOBS_STATUS_URL").ok())
        .filter(|s| !s.trim().is_empty());
    let mut pin = match status_url.as_deref() {
        Some(url) => match probe_status_pin(url, &engine_build) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("warning: failed to probe status URL '{url}': {e:#}; falling back to default version pin");
                VersionPin::current(
                    &engine_build,
                    "inkling2-mini-rsi-v7",
                    "core6-18/passes3",
                    "nvfp4",
                )
            }
        },
        None => VersionPin::current(
            &engine_build,
            "inkling2-mini-rsi-v7",
            "core6-18/passes3",
            "nvfp4",
        ),
    };
    if let Some(w) = flag(rest, "--weights") {
        pin.weights_id = w;
    }
    if let Some(lc) = flag(rest, "--loop-config") {
        pin.loop_config = lc;
    }
    if let Some(q) = flag(rest, "--quant") {
        pin.quantization = q;
    }
    if let Some(b) = flag(rest, "--backend") {
        pin.engine = b;
    }
    if let Some(ov) = flag(rest, "--overlay") {
        pin.overlay_id = ov;
    }
    if let Some(lm) = flag(rest, "--loop-mode") {
        pin.loop_mode = lm;
    }
    if let Some(kv) = flag(rest, "--kv-compaction") {
        pin.kv_compaction = kv;
    }
    if let Some(sha) = flag(rest, "--model-sha256") {
        pin.model_sha256 = sha;
    }
    pin
}

fn run_options(rest: &[String], workdir: &std::path::Path, default_owner: &str) -> RunOptions {
    let owner = flag(rest, "--owner")
        .or_else(|| std::env::var("MODESTY_JOBS_OWNER").ok())
        .unwrap_or_else(|| unique_owner(default_owner));
    let mut opts = RunOptions::new(owner, workdir.to_path_buf());
    if let Some(ttl) = flag(rest, "--lease-ttl-ms").and_then(|v| v.parse().ok()) {
        opts.lease_ttl_ms = ttl;
    }
    opts.crash_after_intent_step = std::env::var("MODESTY_JOBS_CRASH_AFTER_INTENT").ok();
    opts.crash_after_effect_step = std::env::var("MODESTY_JOBS_CRASH_AFTER_EFFECT").ok();
    opts
}

fn print_json(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<()> {
    let args = parse_args()?;
    let rest = &args.rest;
    let cmd = rest
        .first()
        .map(|s| s.as_str())
        .context("missing command")?;
    let store = std::sync::Arc::new(JobStore::open(&args.db)?);
    let data_dir = args
        .data_dir
        .clone()
        .or_else(|| args.db.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let job_has_milestones = |jid: &str| -> bool {
        store
            .get_state(jid)
            .map(|st| {
                st.plan
                    .steps
                    .iter()
                    .any(|s| matches!(s.action, StepAction::AgentMilestone { .. }))
            })
            .unwrap_or(false)
    };
    let build_milestone_effector =
        || -> Result<(tokio::runtime::Runtime, modesty_core::RuntimeMilestoneEffector)> {
            let mut cfg = modesty_core::ModestyConfig::load_or_default(None);
            if let Ok(u) = std::env::var("MODESTY_BASE_URL") {
                if !u.trim().is_empty() {
                    cfg.base_url = u;
                }
            }
            if let Ok(m) = std::env::var("MODESTY_MODEL") {
                if !m.trim().is_empty() {
                    cfg.model = m;
                }
            }
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .context("failed to build Tokio runtime for milestone effector")?;
            let basalt = modesty_core::BasaltClient::new(&cfg);
            let model = if cfg.model.trim().is_empty() {
                "qwen4-35b-a3b".to_string()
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
    let effector = FsEffector;
    let human = Actor::new("operator", ActorRole::Human);
    let system = Actor::new("cli", ActorRole::System);

    match cmd {
        "create" => {
            let pos = positional(rest, &["--plan"]);
            let plan_path = flag(rest, "--plan")
                .or_else(|| pos.get(1).cloned())
                .context("create needs --plan <file>")?;
            let text = std::fs::read_to_string(&plan_path)?;
            let plan: JobPlan = serde_json::from_str(&text).context("plan is not valid JSON")?;
            let job_id = store.create_job(&plan, &system)?;
            print_json(&json!({ "job_id": job_id }));
        }
        "run" => {
            let pos = positional(rest, &["--owner", "--lease-ttl-ms"]);
            let job_id = pos.get(1).context("run needs <job_id>")?;
            let opts = run_options(rest, &args.workdir, "worker-1");
            let outcome = if job_has_milestones(job_id) {
                let (_rt, eff) = build_milestone_effector()?;
                run_job(&store, job_id, &eff, &opts)?
            } else {
                run_job(&store, job_id, &effector, &opts)?
            };
            print_json(&serde_json::to_value(&outcome)?);
        }
        "resume" => {
            let pos = positional(
                rest,
                &[
                    "--owner",
                    "--lease-ttl-ms",
                    "--weights",
                    "--loop-config",
                    "--quant",
                    "--engine",
                    "--status-url",
                    "--backend",
                    "--overlay",
                    "--loop-mode",
                    "--kv-compaction",
                    "--model-sha256",
                ],
            );
            let job_id = pos.get(1).context("resume needs <job_id>")?;
            let opts = ResumeOptions {
                run: run_options(rest, &args.workdir, "worker"),
                data_dir: data_dir.clone(),
                current_pin: current_pin(rest),
                accept_new_version: has_flag(rest, "--accept-new-version"),
            };
            let outcome = if job_has_milestones(job_id) {
                let (_rt, eff) = build_milestone_effector()?;
                resume_job(&store, job_id, &eff, &opts)?
            } else {
                resume_job(&store, job_id, &effector, &opts)?
            };
            print_json(&serde_json::to_value(&outcome)?);
        }
        "tick" => {
            if has_flag(rest, "--detach") {
                let (hb, eligible, skipped) = collect_tick_candidates(&store, "systemd-timer")?;
                let exe = std::env::current_exe().context("resolve current modesty-jobs exe")?;
                let mut dispatched = Vec::new();
                for job_id in eligible {
                    let mut cmd = std::process::Command::new(&exe);
                    cmd.arg("--db")
                        .arg(&args.db)
                        .arg("--workdir")
                        .arg(&args.workdir)
                        .arg("--data-dir")
                        .arg(&data_dir)
                        .arg("resume")
                        .arg(&job_id)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    for k in [
                        "--status-url",
                        "--engine",
                        "--weights",
                        "--loop-config",
                        "--quant",
                        "--backend",
                        "--overlay",
                        "--loop-mode",
                        "--kv-compaction",
                        "--model-sha256",
                        "--lease-ttl-ms",
                    ] {
                        if let Some(v) = flag(rest, k) {
                            cmd.arg(k).arg(v);
                        }
                    }
                    if has_flag(rest, "--accept-new-version") {
                        cmd.arg("--accept-new-version");
                    }
                    let child = cmd
                        .spawn()
                        .with_context(|| format!("failed to dispatch worker for {job_id}"))?;
                    dispatched.push(json!({ "job_id": job_id, "pid": child.id() }));
                }
                print_json(&json!({
                    "heartbeat_id": hb,
                    "dispatched": dispatched,
                    "skipped": skipped,
                }));
            } else {
                let opts = ResumeOptions {
                    run: run_options(rest, &args.workdir, "scheduler"),
                    data_dir: data_dir.clone(),
                    current_pin: current_pin(rest),
                    accept_new_version: has_flag(rest, "--accept-new-version"),
                };
                let report = if let Ok((_rt, mile_eff)) = build_milestone_effector() {
                    scheduler_tick(&store, "systemd-timer", &mile_eff, &opts)?
                } else {
                    scheduler_tick(&store, "systemd-timer", &effector, &opts)?
                };
                print_json(&serde_json::to_value(&report)?);
            }
        }
        "scheduler-health" => {
            let pos = positional(rest, &[]);
            let interval: i64 = pos.get(1).and_then(|v| v.parse().ok()).unwrap_or(300_000);
            let health = scheduler_health(&store, interval)?;
            print_json(&serde_json::to_value(&health)?);
        }
        "status" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("status needs <job_id>")?;
            let state = store.get_state(job_id)?;
            print_json(&serde_json::to_value(&state)?);
        }
        "list" => {
            let states = list_jobs(&store)?;
            print_json(&serde_json::to_value(&states)?);
        }
        "resumable" => {
            let states = detect_resumable(&store)?;
            print_json(&serde_json::to_value(&states)?);
        }
        "approve" | "deny" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("approve needs <job_id>")?;
            let step = pos.get(2).context("approve needs <step_id>")?;
            if cmd == "approve" {
                approve_step(&store, job_id, step, &human)?;
            } else {
                deny_step(&store, job_id, step, &human)?;
            }
            print_json(&json!({ "ok": true }));
        }
        "control" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("control needs <job_id>")?;
            let c = pos.get(2).context("control needs <run|pause|stop|kill>")?;
            let control = Control::parse(c).context("unknown control value")?;
            set_control(&store, job_id, &human, control)?;
            print_json(&json!({ "ok": true }));
        }
        "verify" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("verify needs <job_id>")?;
            let verifier = Actor::new("verifier", ActorRole::Verifier);
            let passes = verify_job(&store, job_id, &verifier, &args.workdir)?;
            // Emit a single valid JSON object (including completion outcome when passes=true).
            if passes {
                let opts = run_options(rest, &args.workdir, "worker-1");
                let outcome = if job_has_milestones(job_id) {
                    let (_rt, mile_eff) = build_milestone_effector()?;
                    run_job(&store, job_id, &mile_eff, &opts)?
                } else {
                    run_job(&store, job_id, &effector, &opts)?
                };
                print_json(&json!({
                    "passes": true,
                    "outcome": serde_json::to_value(&outcome)?,
                }));
            } else {
                print_json(&json!({ "passes": false }));
            }
        }
        "narrate" => {
            let pos = positional(rest, &["--supersedes"]);
            let job_id = pos.get(1).context("narrate needs <job_id>")?;
            let kind = pos.get(2).context("narrate needs <kind>")?;
            let text = pos[3..].join(" ");
            let supersedes = flag(rest, "--supersedes").and_then(|v| v.parse().ok());
            let id = store.append_narrative(job_id, &system, kind, &text, &[], supersedes)?;
            print_json(&json!({ "narrative_id": id }));
        }
        "narrative" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("narrative needs <job_id>")?;
            let entries = store.narrative_active(job_id)?;
            print_json(&serde_json::to_value(&entries)?);
        }
        "reports" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("reports needs <job_id>")?;
            let report = collect_reports(&store, job_id)?;
            print_json(&serde_json::to_value(&report)?);
        }
        "handoff-return" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("handoff-return needs <job_id>")?;
            let step = pos.get(2).context("handoff-return needs <step_id>")?;
            let result = pos[3..].join(" ");
            let sub = Actor::new(format!("subagent:{step}"), ActorRole::Subagent);
            let late = return_handoff(&store, job_id, step, &result, &sub)?;
            print_json(&json!({ "late": late }));
        }
        "reconcile" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("reconcile needs <job_id>")?;
            let report = store.reconcile(job_id)?;
            print_json(&serde_json::to_value(&report)?);
        }
        "events" => {
            let pos = positional(rest, &[]);
            let job_id = pos.get(1).context("events needs <job_id>")?;
            let events = store.events(job_id)?;
            print_json(&serde_json::to_value(&events)?);
        }
        other => anyhow::bail!("unknown command: {other}"),
    }
    Ok(())
}
