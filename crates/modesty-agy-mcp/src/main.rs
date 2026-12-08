//! modesty-agy-mcp — a tiny single-file Rust MCP stdio plugin that delegates tasks to the
//! unmodified Google Antigravity CLI (`agy -p`) running on the user's Google AI Pro/Ultra
//! subscription quota (MOD-51, Path 2 from the Gemini integration design).
//!
//! ToS boundary (Google's December 1, 2026 Antigravity ToS update): calling the UNMODIFIED
//! agy harness headlessly as a delegated worker is permitted. Extracting consumer OAuth
//! tokens into Modesty's own /chat/completions loop remains FORBIDDEN. This plugin only ever
//! spawns the stock `agy` binary; it never touches credentials itself.
//!
//! MCP JSON-RPC 2.0 over newline-delimited stdio: initialize, notifications/initialized,
//! ping, tools/list, tools/call. One tool: `agy_delegate`.
//!
//! Correction 1 (cwd jail): the `cwd` argument only picks the child process's STARTING
//! directory. Once running, agy can read absolute paths anywhere its OWN permissions allow.
//! The jail below constrains where the child starts, NOT what the delegated agent can reach.
//! See the PR description for the full statement.
//!
//! Correction 6 (prompt visibility): the prompt travels as an argv value (`-p <prompt>`), so
//! it is visible in the local process list while the run lasts. This plugin never logs the
//! prompt and neither may its error paths. Redaction of tool inputs, if any, happens in
//! Modesty's host before dispatch — not here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// MCP protocol versions this server speaks. Per Correction 5, negotiate: when the client
/// requests a version we support, echo it back; otherwise answer with our latest.
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const PROTOCOL_VERSION_LATEST: &str = "2025-03-26";
const SERVER_NAME: &str = "modesty-agy-mcp";
const SERVER_VERSION: &str = "0.1.0";

/// Effort tiers verified against the installed agy `--help` (Correction 3):
/// low|medium|high|xhigh|max. Model IDs are free-form slugs from `agy models`.
const EFFORT_TIERS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Typed view of the agy `--output-format json` envelope (single line on completion).
/// Diagnostics go to stderr, keeping stdout clean for this payload.
#[derive(Debug, Deserialize, Default)]
struct AgyEnvelope {
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    duration_seconds: Option<f64>,
    #[serde(default)]
    num_turns: Option<u32>,
    #[serde(default)]
    structured_output: Option<Value>,
    #[serde(default)]
    usage: Option<Value>,
}

fn send(msg: &Value) {
    // Newline-delimited JSON-RPC on stdout. Flush after every message.
    use std::io::Write;
    let line = serde_json::to_string(msg).unwrap_or_else(|_| "{}".to_string());
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = lock.write_all(line.as_bytes());
    let _ = lock.write_all(b"\n");
    let _ = lock.flush();
}

fn result_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_error_with_id(id: Value, message: String) -> Value {
    result_response(
        id,
        json!({ "content": [ { "type": "text", "text": message } ], "isError": true }),
    )
}

fn handle_initialize(id: Value, params: Option<&Value>) -> Value {
    // Correction 5: negotiate the protocol version. If the client requested a version we
    // support, echo it back; otherwise answer with our latest supported version.
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested.to_string()
    } else {
        PROTOCOL_VERSION_LATEST.to_string()
    };
    result_response(
        id,
        json!({
            "protocolVersion": negotiated,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
        }),
    )
}

fn handle_tools_list(id: Value) -> Value {
    result_response(
        id,
        json!({
            "tools": [
                {
                    "name": "agy_delegate",
                    "description": "Delegate a task to the unmodified Google Antigravity CLI (agy -p) running on subscription quota. Returns status, conversation_id, response, and usage. Pass conversation_id back to resume the same thread.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "prompt": { "type": "string", "description": "The task prompt for agy." },
                            "cwd": { "type": "string", "description": "Starting directory for the agy child process (jail-checked against MODESTY_WORKSPACE_ROOT when set)." },
                            "model": { "type": "string", "description": "Model slug from `agy models`." },
                            "effort": { "type": "string", "enum": EFFORT_TIERS, "description": "Reasoning effort tier." },
                            "agent": { "type": "string", "description": "Agent name for this session." },
                            "conversation_id": { "type": "string", "description": "Resume a previous Antigravity conversation by ID." },
                            "json_schema": { "type": "string", "description": "JSON schema string or path to enforce structured output." },
                            "timeout_secs": { "type": "integer", "minimum": 10, "maximum": 1800, "description": "Timeout in seconds (clamped 10..=1800, default 300)." }
                        },
                        "required": ["prompt"],
                        "additionalProperties": false
                    }
                }
            ]
        }),
    )
}

/// Resolve and jail-check the cwd argument against MODESTY_WORKSPACE_ROOT (Correction 1 +
/// acceptance: a cwd outside the workspace root, including via `..` or a symlink, is
/// rejected). When MODESTY_WORKSPACE_ROOT is unset, the cwd is used as-is.
fn resolve_jailed_cwd(cwd_arg: Option<&str>) -> Result<Option<PathBuf>, String> {
    let root = std::env::var("MODESTY_WORKSPACE_ROOT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let Some(root) = root else {
        // No workspace root configured: nothing to jail against.
        return Ok(cwd_arg.map(PathBuf::from));
    };
    let root_real = canonicalize_existing(&PathBuf::from(&root))
        .ok_or_else(|| format!("MODESTY_WORKSPACE_ROOT does not resolve: {root}"))?;
    match cwd_arg.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(Some(root_real)),
        Some(cwd) => {
            let candidate = PathBuf::from(cwd);
            let candidate_real = canonicalize_existing(&candidate)
                .ok_or_else(|| format!("cwd does not exist or is not accessible: {cwd}"))?;
            if candidate_real.starts_with(&root_real) {
                Ok(Some(candidate_real))
            } else {
                Err(format!(
                    "cwd escapes MODESTY_WORKSPACE_ROOT: {cwd} is outside {}",
                    root_real.display()
                ))
            }
        }
    }
}

/// Canonicalize a path, following symlinks, so `..` and symlink escapes are caught.
fn canonicalize_existing(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// Build the agy argv for a tools/call. Values are passed as separate argv entries, never
/// through a shell (Correction: no shell interpolation). The prompt is the last positional
/// value after `-p`.
fn build_agy_argv(args: &Value, resolved_cwd: &Option<PathBuf>) -> Result<Vec<String>, String> {
    // cwd is applied to the child via .current_dir() in run_agy, never through argv.
    let _ = resolved_cwd;
    let bin = std::env::var("MODESTY_AGY_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "agy".to_string());

    let prompt = args
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "agy_delegate requires a non-empty 'prompt' string".to_string())?;

    let mut argv = vec![
        bin,
        "-p".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
    ];

    if let Some(model) = args
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("--model".to_string());
        argv.push(model.to_string());
    }
    if let Some(effort) = args
        .get("effort")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !EFFORT_TIERS.contains(&effort) {
            return Err(format!(
                "invalid effort '{effort}'; must be one of {}",
                EFFORT_TIERS.join("|")
            ));
        }
        argv.push("--effort".to_string());
        argv.push(effort.to_string());
    }
    if let Some(agent) = args
        .get("agent")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("--agent".to_string());
        argv.push(agent.to_string());
    }
    if let Some(conv) = args
        .get("conversation_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("--conversation".to_string());
        argv.push(conv.to_string());
    }
    if let Some(schema) = args
        .get("json_schema")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("--json-schema".to_string());
        argv.push(schema.to_string());
    }

    // Correction: --dangerously-skip-permissions is a daemon/config decision only, driven by
    // MODESTY_AGY_SKIP_PERMISSIONS=1/true. The model can never set it via a tool argument.
    let skip = std::env::var("MODESTY_AGY_SKIP_PERMISSIONS")
        .ok()
        .map(|s| s.trim().eq_ignore_ascii_case("1") || s.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if skip {
        argv.push("--dangerously-skip-permissions".to_string());
    }

    // Sandboxing (Correction 1): the cwd jail only constrains where the child STARTS; agy can
    // still reach absolute paths its own permissions allow. Hardening is opt-in via
    // MODESTY_AGY_SANDBOX=1/true, which passes agy's --sandbox flag (verified present in agy
    // 1.5.26 `--help`, headless-safe). Like skip-permissions, it is a daemon/config decision
    // the model can never set through a tool argument. Otherwise scoping stays with agy's
    // permissions.allow settings (see the PR description for the full statement).
    let sandbox = std::env::var("MODESTY_AGY_SANDBOX")
        .ok()
        .map(|s| s.trim().eq_ignore_ascii_case("1") || s.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if sandbox {
        argv.push("--sandbox".to_string());
    }

    Ok(argv)
}

/// Correction 2b: detect whether agy's configuration would route runs to API billing
/// rather than subscription quota. The documented API-key path is `modelProvider: "gemini"`
/// plus GEMINI_API_KEY in ~/.gemini/antigravity-cli/settings.json; the env scrub does NOT
/// touch that file. Verified against agy 1.5.26 on Onyx-Linux (2026-12-07): settings.json
/// carries no modelProvider key and no GEMINI/GOOGLE api keys are exported, so delegated
/// runs stay on subscription quota. Returns Some(warning) when a config would divert the
/// run away from subscription quota; None otherwise. Never logs credential values.
fn billing_mode_warning() -> Option<String> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut warnings = Vec::new();
            if std::env::var_os("GEMINI_API_KEY").is_some()
                || std::env::var_os("GOOGLE_API_KEY").is_some()
            {
                warnings.push(
                    "host process exports GEMINI_API_KEY/GOOGLE_API_KEY; the child env is \
                     scrubbed of them, but verify agy does not pick them up from its own settings",
                );
            }
            if let Ok(home) = std::env::var("HOME") {
                let settings_path =
                    PathBuf::from(home).join(".gemini/antigravity-cli/settings.json");
                if let Ok(text) = std::fs::read_to_string(&settings_path) {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if v.get("modelProvider").and_then(|m| m.as_str()) == Some("gemini") {
                            warnings.push(
                                "agy settings.json sets modelProvider=\"gemini\": runs may bill \
                                 via API key (GEMINI_API_KEY) rather than subscription quota",
                            );
                        }
                    }
                }
            }
            if warnings.is_empty() {
                None
            } else {
                Some(warnings.join("; "))
            }
        })
        .clone()
}

async fn run_agy(id: Value, argv: Vec<String>, cwd: &Option<PathBuf>, timeout_secs: u64) -> Value {
    let timeout = Duration::from_secs(timeout_secs.clamp(10, 1800));

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null()) // fail fast on missing auth, don't hang
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    // Correction 2: remove GEMINI_API_KEY / GOOGLE_API_KEY from the child env. Intent: keep
    // the delegated run on subscription quota rather than API billing. This is hygiene, not a
    // proven trap: the silent-switch claim could not be verified in Google's docs. The
    // documented API-key path runs through `modelProvider: "gemini"` in agy's settings.json,
    // which this env scrub does NOT touch; see `billing_mode_warning()` for that check.
    cmd.env_remove("GEMINI_API_KEY");
    cmd.env_remove("GOOGLE_API_KEY");

    let child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            // Never log the prompt; only the spawn failure.
            return tool_error_with_id(id, format!("failed to spawn agy: {e}"));
        }
    };

    let output = tokio::time::timeout(timeout, child.wait_with_output()).await;
    let output = match output {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return tool_error_with_id(id, format!("agy execution failed: {e}")),
        Err(_elapsed) => {
            // Timeout: the child is dropped here, and kill_on_drop(true) guarantees no orphan.
            return tool_error_with_id(
                id,
                format!(
                    "agy timed out after {}s; the child process was killed",
                    timeout_secs
                ),
            );
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let code = output.status.code().unwrap_or(-1);

    // Parse the envelope from stdout. In json mode the envelope is a single line beginning
    // with `{`; take the last such line (the draft's approach, acceptable per spec).
    let envelope_line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .unwrap_or("");
    let (envelope, parse_err): (AgyEnvelope, Option<String>) = if envelope_line.is_empty() {
        (AgyEnvelope::default(), None)
    } else {
        match serde_json::from_str(envelope_line) {
            Ok(env) => (env, None),
            Err(e) => (AgyEnvelope::default(), Some(e.to_string())),
        }
    };

    let status = envelope.status.clone().unwrap_or_default();
    let is_success = code == 0 && status == "SUCCESS";

    // Pretty-print the payload the spec asks for. Never include the prompt.
    let mut payload = BTreeMap::new();
    payload.insert("status".to_string(), status.clone());
    if let Some(cid) = &envelope.conversation_id {
        payload.insert("conversation_id".to_string(), cid.clone());
    }
    if let Some(resp) = &envelope.response {
        payload.insert("response".to_string(), resp.clone());
    }
    if let Some(so) = &envelope.structured_output {
        payload.insert("structured_output".to_string(), so.to_string());
    }
    if let Some(err) = &envelope.error {
        payload.insert("error".to_string(), err.to_string());
    }
    if let Some(dur) = envelope.duration_seconds {
        payload.insert("duration_seconds".to_string(), dur.to_string());
    }
    if let Some(turns) = envelope.num_turns {
        payload.insert("num_turns".to_string(), turns.to_string());
    }
    if let Some(usage) = &envelope.usage {
        payload.insert("usage".to_string(), usage.to_string());
    }
    if !stderr.trim().is_empty() {
        payload.insert("stderr".to_string(), stderr.trim().to_string());
    }
    if let Some(w) = billing_mode_warning() {
        payload.insert("billing_warning".to_string(), w);
    }
    if envelope_line.is_empty() {
        // No parsable envelope: surface the raw exit status so the caller sees what happened.
        payload.insert(
            "raw".to_string(),
            format!("exit={code}; stdout was empty or non-JSON"),
        );
    } else if let Some(err) = parse_err {
        let snippet: String = envelope_line.chars().take(240).collect();
        payload.insert(
            "raw".to_string(),
            format!("exit={code}; failed to parse agy JSON envelope ({err}): {snippet}"),
        );
    }

    result_response(
        id,
        json!({
            "content": [ { "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() } ],
            "isError": !is_success,
        }),
    )
}

fn clamp_timeout(args: &Value) -> u64 {
    args.get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(300)
        .clamp(10, 1800)
}

async fn handle_tools_call(id: Value, params: Option<&Value>) -> Value {
    let params = match params {
        Some(p) => p,
        None => return error_response(id, -32602, "Missing tools/call params".to_string()),
    };
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if name != "agy_delegate" {
        return error_response(id, -32602, format!("Unknown tool: {name}"));
    }
    let args = params.get("arguments").cloned().unwrap_or(json!({}));

    // Jail-check cwd before spawning anything.
    let cwd_arg = args.get("cwd").and_then(|v| v.as_str());
    let resolved_cwd = match resolve_jailed_cwd(cwd_arg) {
        Ok(c) => c,
        Err(e) => return tool_error_with_id(id, e),
    };

    let argv = match build_agy_argv(&args, &resolved_cwd) {
        Ok(a) => a,
        Err(e) => return tool_error_with_id(id, e),
    };

    let timeout_secs = clamp_timeout(&args);
    run_agy(id, argv, &resolved_cwd, timeout_secs).await
}

#[tokio::main]
async fn main() {
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();

    loop {
        line.clear();
        let read = match reader.read_line(&mut line).await {
            Ok(0) => break, // EOF: host closed stdin, shut down cleanly.
            Ok(_) => true,
            Err(_) => break,
        };
        let _ = read;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                send(&error_response(
                    Value::Null,
                    -32700,
                    "Parse error".to_string(),
                ));
                continue;
            }
        };

        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let is_notification = msg.get("id").is_none();
        let params = msg.get("params");

        let resp = match method {
            "initialize" => handle_initialize(id.clone(), params),
            "notifications/initialized" => continue, // no response for notifications
            "ping" => {
                if is_notification {
                    continue;
                }
                result_response(id.clone(), json!({}))
            }
            "tools/list" => handle_tools_list(id.clone()),
            "tools/call" => handle_tools_call(id.clone(), params).await,
            _ => {
                if is_notification {
                    continue;
                }
                error_response(id.clone(), -32601, format!("Method not found: {method}"))
            }
        };
        send(&resp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn effort_tiers_match_installed_agy() {
        // Correction 3: verified against installed agy --help (low|medium|high|xhigh|max).
        assert_eq!(EFFORT_TIERS, &["low", "medium", "high", "xhigh", "max"]);
    }

    #[test]
    fn build_agy_argv_requires_prompt() {
        let _guard = env_lock();
        let args = json!({});
        assert!(build_agy_argv(&args, &None).is_err());
    }

    #[test]
    fn build_agy_argv_rejects_unknown_effort() {
        let _guard = env_lock();
        let args = json!({ "prompt": "hi", "effort": "bogus" });
        assert!(build_agy_argv(&args, &None).is_err());
    }

    #[test]
    fn build_agy_argv_passes_optional_flags_as_separate_argv() {
        let _guard = env_lock();
        std::env::set_var("MODESTY_AGY_BIN", "agy");
        std::env::remove_var("MODESTY_AGY_SKIP_PERMISSIONS");
        let args = json!({
            "prompt": "do the thing",
            "model": "gemini-4-neon-high",
            "effort": "high",
            "conversation_id": "abc-123",
            "json_schema": "{\"type\":\"object\"}"
        });
        let argv = build_agy_argv(&args, &None).unwrap();
        assert_eq!(argv[0], "agy");
        assert!(argv.contains(&"-p".to_string()));
        assert!(argv.contains(&"do the thing".to_string()));
        assert!(argv.contains(&"--output-format".to_string()));
        assert!(argv.contains(&"json".to_string()));
        assert!(argv.contains(&"--model".to_string()));
        assert!(argv.contains(&"gemini-4-neon-high".to_string()));
        assert!(argv.contains(&"--effort".to_string()));
        assert!(argv.contains(&"high".to_string()));
        assert!(argv.contains(&"--conversation".to_string()));
        assert!(argv.contains(&"abc-123".to_string()));
        assert!(argv.contains(&"--json-schema".to_string()));
        // skip-permissions must NOT be present unless the env flag is set.
        assert!(!argv.contains(&"--dangerously-skip-permissions".to_string()));
    }

    #[test]
    fn skip_permissions_flag_only_from_env() {
        let _guard = env_lock();
        std::env::set_var("MODESTY_AGY_BIN", "agy");
        std::env::set_var("MODESTY_AGY_SKIP_PERMISSIONS", "true");
        let args = json!({ "prompt": "hi" });
        let argv = build_agy_argv(&args, &None).unwrap();
        assert!(argv.contains(&"--dangerously-skip-permissions".to_string()));
        std::env::remove_var("MODESTY_AGY_SKIP_PERMISSIONS");
    }

    #[test]
    fn clamp_timeout_bounds() {
        assert_eq!(clamp_timeout(&json!({})), 300);
        assert_eq!(clamp_timeout(&json!({ "timeout_secs": 5 })), 10);
        assert_eq!(clamp_timeout(&json!({ "timeout_secs": 99999 })), 1800);
        assert_eq!(clamp_timeout(&json!({ "timeout_secs": 60 })), 60);
    }

    #[test]
    fn cwd_jail_rejects_escape_when_root_set() {
        let _guard = env_lock();
        // Set a workspace root to a temp dir and confirm escapes are rejected.
        let tmp = std::env::temp_dir();
        std::env::set_var("MODESTY_WORKSPACE_ROOT", &tmp);
        // A path outside the root is rejected.
        assert!(resolve_jailed_cwd(Some("/etc")).is_err());
        // The root itself is allowed.
        assert!(resolve_jailed_cwd(Some(&tmp.to_string_lossy())).is_ok());
        std::env::remove_var("MODESTY_WORKSPACE_ROOT");
    }

    #[test]
    fn cwd_jail_allows_when_root_unset() {
        let _guard = env_lock();
        std::env::remove_var("MODESTY_WORKSPACE_ROOT");
        assert!(resolve_jailed_cwd(Some("/anywhere")).is_ok());
        assert!(resolve_jailed_cwd(None).is_ok());
    }
}
