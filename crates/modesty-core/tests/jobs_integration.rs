//! Process-level chaos + soak tests for the durable jobs engine.
//!
//! These spawn the real `modesty-jobs` worker binary, kill it with SIGKILL
//! mid-step, abort it at the exact effect/journal crash windows via the
//! env-gated fault hooks, and prove that resume never double-executes a
//! side-effecting step. Everything runs against scratch dirs (tempfile);
//! nothing touches a live Modesty data dir.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_modesty-jobs")
}

fn engine_build() -> String {
    format!("{}+jobs", env!("CARGO_PKG_VERSION"))
}

fn pin_json() -> Value {
    json!({
        "weights_id": "inkling2-mini-rsi-v7",
        "quantization": "nvfp4",
        "loop_config": "core6-18/passes3",
        "engine_build": engine_build(),
        "plan_schema": 1,
    })
}

fn step(id: &str, class: &str, idem: &str, action: Value) -> Value {
    json!({
        "id": id,
        "title": id,
        "class": class,
        "idempotency": idem,
        "action": action,
        "loop_passes": 3,
    })
}

struct Harness {
    dir: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        Self { dir }
    }
    fn db(&self) -> PathBuf {
        self.dir.path().join("jobs.db")
    }
    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(bin());
        c.arg("--db").arg(self.db())
            .arg("--workdir").arg(self.work())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }
    fn run_ok(&self, args: &[&str], envs: &[(&str, &str)]) -> Value {
        let mut c = self.cmd();
        c.args(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(
            out.status.success(),
            "bin {args:?} failed: {stderr}\nstdout: {stdout}"
        );
        // Some commands print two JSON blocks (verify); take the last.
        let last = stdout
            .rfind('{')
            .map(|_| {
                // find the start of the last top-level object by scanning
                // backwards is fragile; commands we parse here print one.
                stdout.clone()
            })
            .unwrap_or_default();
        serde_json::from_str(stdout.trim())
            .unwrap_or_else(|_| serde_json::from_str(last.trim()).unwrap_or(Value::Null))
    }
    fn spawn_run(&self, job: &str, owner: &str, envs: &[(&str, &str)]) -> Child {
        let mut c = self.cmd();
        c.args(["run", job, "--owner", owner, "--lease-ttl-ms", "700"]);
        for (k, v) in envs {
            c.env(k, v);
        }
        c.spawn().unwrap()
    }
    fn create(&self, plan: Value) -> String {
        let plan_path = self.dir.path().join("plan.json");
        std::fs::write(&plan_path, serde_json::to_string(&plan).unwrap()).unwrap();
        let out = self.run_ok(
            &["create", "--plan", plan_path.to_str().unwrap()],
            &[],
        );
        out["job_id"].as_str().unwrap().to_string()
    }
    fn status(&self, job: &str) -> Value {
        self.run_ok(&["status", job], &[])
    }
    fn read_work(&self, name: &str) -> String {
        std::fs::read_to_string(self.work().join(name)).unwrap_or_default()
    }
}

fn wait_child(child: &mut Child) -> std::process::ExitStatus {
    child.wait().unwrap()
}

fn wait_until<F: Fn() -> bool>(timeout: Duration, what: &str, f: F) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn chaos_kill9_mid_step_then_resume_completes() {
    let h = Harness::new();
    let plan = json!({
        "schema": 1,
        "goal": "kill -9 mid-step",
        "scope": "default",
        "workdir": "",
        "pin": pin_json(),
        "steps": [
            step("rec1", "side_effecting", "keyed", json!({"kind": "append_record", "path": "records.txt", "record": "row-1"})),
            step("slow", "plain", "unsafe", json!({"kind": "sleep_ms", "ms": 4000})),
            step("rec2", "side_effecting", "keyed", json!({"kind": "append_record", "path": "records.txt", "record": "row-2"})),
        ],
    });
    let job = h.create(plan);
    let mut child = h.spawn_run(&job, "worker-1", &[]);
    // Wait until step 1's effect is in the world and step 2 is in flight.
    wait_until(Duration::from_secs(10), "rec1 effect + slow step started", || {
        h.read_work("records.txt").contains("row-1")
            && h.status(&job)["steps"][1]["status"] == json!("started")
    });
    child.kill().unwrap(); // SIGKILL
    let status = wait_child(&mut child);
    assert!(!status.success());
    // Let the dead owner's lease expire, then a new owner takes over.
    std::thread::sleep(Duration::from_millis(1200));
    let outcome = h.run_ok(&["run", &job, "--owner", "worker-2", "--lease-ttl-ms", "700"], &[]);
    assert_eq!(outcome["outcome"], json!("completed"), "{outcome}");
    let text = h.read_work("records.txt");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "exactly one line per keyed step: {text:?}");
    assert_eq!(h.status(&job)["status"], json!("completed"));
}

#[test]
fn chaos_crash_after_effect_done_marker_no_duplicate() {
    let h = Harness::new();
    let plan = json!({
        "schema": 1,
        "goal": "crash after effect, before journal",
        "scope": "default",
        "workdir": "",
        "pin": pin_json(),
        "steps": [
            step("raw", "side_effecting", "done_marker", json!({"kind": "append_raw", "path": "raw.txt", "record": "raw-1"})),
            step("tail", "plain", "unsafe", json!({"kind": "noop"})),
        ],
    });
    let job = h.create(plan);
    // Die in the exact window: effect done, completion not yet journaled.
    let mut child = h.spawn_run(&job, "worker-1", &[("MODESTY_JOBS_CRASH_AFTER_EFFECT", "raw")]);
    let status = wait_child(&mut child);
    assert!(!status.success(), "fault hook must abort the process");
    assert_eq!(h.read_work("raw.txt").lines().count(), 1);
    // The journal must NOT claim completion yet.
    assert_eq!(h.status(&job)["steps"][0]["status"], json!("effect_intent"));
    std::thread::sleep(Duration::from_millis(1200));
    let outcome = h.run_ok(&["run", &job, "--owner", "worker-2", "--lease-ttl-ms", "700"], &[]);
    assert_eq!(outcome["outcome"], json!("completed"), "{outcome}");
    assert_eq!(
        h.read_work("raw.txt").lines().count(),
        1,
        "done-marker recovery must not append a second line to a non-deduping sink"
    );
    assert_eq!(h.status(&job)["steps"][0]["recovered"], json!(true));
}

#[test]
fn chaos_crash_after_effect_keyed_sink_no_duplicate() {
    let h = Harness::new();
    let plan = json!({
        "schema": 1,
        "goal": "crash after effect (keyed)",
        "scope": "default",
        "workdir": "",
        "pin": pin_json(),
        "steps": [
            step("rec", "side_effecting", "keyed", json!({"kind": "append_record", "path": "records.txt", "record": "row-1"})),
        ],
    });
    let job = h.create(plan);
    let mut child = h.spawn_run(&job, "worker-1", &[("MODESTY_JOBS_CRASH_AFTER_EFFECT", "rec")]);
    let status = wait_child(&mut child);
    assert!(!status.success());
    assert_eq!(h.read_work("records.txt").lines().count(), 1);
    std::thread::sleep(Duration::from_millis(1200));
    let outcome = h.run_ok(&["run", &job, "--owner", "worker-2", "--lease-ttl-ms", "700"], &[]);
    assert_eq!(outcome["outcome"], json!("completed"), "{outcome}");
    assert_eq!(h.read_work("records.txt").lines().count(), 1);
    assert_eq!(h.status(&job)["steps"][0]["recovered"], json!(true));
}

#[test]
fn chaos_crash_after_intent_effect_absent_then_executes() {
    let h = Harness::new();
    let plan = json!({
        "schema": 1,
        "goal": "crash after intent, before effect",
        "scope": "default",
        "workdir": "",
        "pin": pin_json(),
        "steps": [
            step("raw", "side_effecting", "done_marker", json!({"kind": "append_raw", "path": "raw.txt", "record": "raw-1"})),
        ],
    });
    let job = h.create(plan);
    let mut child = h.spawn_run(&job, "worker-1", &[("MODESTY_JOBS_CRASH_AFTER_INTENT", "raw")]);
    let status = wait_child(&mut child);
    assert!(!status.success());
    assert_eq!(h.read_work("raw.txt").lines().count(), 0, "effect must not have run");
    std::thread::sleep(Duration::from_millis(1200));
    let outcome = h.run_ok(&["run", &job, "--owner", "worker-2", "--lease-ttl-ms", "700"], &[]);
    assert_eq!(outcome["outcome"], json!("completed"), "{outcome}");
    assert_eq!(h.read_work("raw.txt").lines().count(), 1);
}

#[test]
fn version_change_resume_blocks_then_repins_via_binary() {
    let h = Harness::new();
    let plan = json!({
        "schema": 1,
        "goal": "version pinning",
        "scope": "default",
        "workdir": "",
        "pin": pin_json(),
        "steps": [
            step("a", "plain", "unsafe", json!({"kind": "noop"})),
            step("b", "plain", "unsafe", json!({"kind": "noop"})),
        ],
    });
    let job = h.create(plan);
    // Resume under different weights: blocked, nothing executes.
    let outcome = h.run_ok(&["resume", &job, "--weights", "inkling2-mini-rsi-v8"], &[]);
    assert_eq!(outcome["outcome"], json!("blocked"), "{outcome}");
    assert_eq!(h.status(&job)["status"], json!("blocked"));
    assert_eq!(h.status(&job)["steps_done"], json!(0));
    // Explicit acceptance re-pins and completes.
    let outcome = h.run_ok(
        &["resume", &job, "--weights", "inkling2-mini-rsi-v8", "--accept-new-version"],
        &[],
    );
    assert_eq!(outcome["outcome"], json!("completed"), "{outcome}");
    assert_eq!(h.status(&job)["status"], json!("completed"));
}

