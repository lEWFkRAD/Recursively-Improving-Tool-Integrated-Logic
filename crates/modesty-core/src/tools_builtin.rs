//! Unified built-in tool executor shared between main agent turns (`ModestyRuntime`)
//! and subagent workers (`SubagentManager`).
//!
//! Centralizes scope enforcement, `scope_denied` audit logging, secret scrubbing,
//! private-scope audit redaction, and MCP plugin detached dispatch so main turns and
//! subagents never drift in security or audit coverage.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;

use modesty_effects::{EffectEngine, EffectOutcome, EffectRequest};
use modesty_plugins::PluginRegistry;
use modesty_secrets::SecretRedactor;

use crate::memory::{format_loaded_skill, HindsightClient, SkillRegistry};
use crate::runtime::ModestyRuntime;
use crate::scopes::{
    enforce_scope_path_for_def, enforce_scope_plugin_for_def, enforce_scope_read_path_for_def,
    resolve_tool_path, ScopeDefinition,
};
use crate::tool_adapt;

/// Execution context shared across main-turn and subagent built-in tool dispatch.
pub struct ToolExecutionContext<'a> {
    pub session_id: &'a str,
    pub session_title: Option<&'a str>,
    pub cwd: &'a str,
    pub data_dir: PathBuf,
    pub scope: Option<&'a ScopeDefinition>,
    pub effects: &'a EffectEngine,
    pub plugins: &'a Mutex<PluginRegistry>,
    pub hindsight: &'a HindsightClient,
    pub hindsight_shared_bank: Option<&'a str>,
    pub redactor: &'a Arc<std::sync::RwLock<SecretRedactor>>,
}

impl<'a> ToolExecutionContext<'a> {
    pub fn scrub(&self, text: &str) -> String {
        self.redactor
            .read()
            .map(|r| r.scrub(text))
            .unwrap_or_else(|e| e.into_inner().scrub(text))
    }

    pub fn hindsight_for_scope(&self) -> HindsightClient {
        if let Some(sc) = self.scope {
            if !sc.hindsight_bank.trim().is_empty() {
                return self.hindsight.with_bank(&sc.hindsight_bank);
            }
        }
        self.hindsight.clone()
    }
}

/// Shared audited, scrubbed, scope-enforced built-in tool executor.
pub struct BuiltinToolExecutor;

impl BuiltinToolExecutor {
    pub async fn execute_list_dir(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let full_path = resolve_tool_path(ctx.cwd, raw_path);
        if let Err(e) = enforce_scope_path_for_def(ctx.scope, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "list_dir",
                &format!("list_dir {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            return EffectOutcome {
                ok: false,
                status: "denied".to_string(),
                output: format!("DENIED: {msg}"),
                audit_id,
            };
        }
        let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
        let show_hidden = args
            .get("show_hidden")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let res = tokio::task::spawn_blocking(move || {
            tool_adapt::render_list_dir(&full_path, max_depth, show_hidden)
        })
        .await
        .unwrap_or_else(|e| Err(format!("list_dir error: {e}")));
        match res {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: ctx.scrub(&e),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_read_file(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let full_path = resolve_tool_path(ctx.cwd, raw_path);
        if let Err(e) = enforce_scope_read_path_for_def(ctx.scope, &ctx.data_dir, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "read_file",
                &format!("read_file {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            return EffectOutcome {
                ok: false,
                status: "denied".to_string(),
                output: format!("DENIED: {msg}"),
                audit_id,
            };
        }
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(200)
            .clamp(1, 500) as usize;
        let read_res =
            tokio::task::spawn_blocking(move || read_file_lines_bounded(&full_path, offset, limit))
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        match read_res {
            Ok(out_buf) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out_buf),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("read_file error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_search_files(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
        let base_raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let full_path = resolve_tool_path(ctx.cwd, base_raw);
        if let Err(e) = enforce_scope_read_path_for_def(ctx.scope, &ctx.data_dir, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "search_files",
                &format!("search_files {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            return EffectOutcome {
                ok: false,
                status: "denied".to_string(),
                output: format!("DENIED: {msg}"),
                audit_id,
            };
        }
        let target = args
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("content");
        let glob_arg = args
            .get("glob")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let ignore_case = args
            .get("ignore_case")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        match run_search_files_cross_platform(
            full_path,
            pattern.to_string(),
            target.to_string(),
            glob_arg,
            ignore_case,
        )
        .await
        {
            Ok(clipped) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&clipped),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("search_files error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub fn execute_load_skill(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "load_skill requires a non-empty skill name.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            };
        }
        let reg = SkillRegistry::scan(&ctx.data_dir, Path::new(ctx.cwd));
        let (ok, output) = format_loaded_skill(&reg, name);
        EffectOutcome {
            ok,
            status: if ok { "ok" } else { "error" }.to_string(),
            output: ctx.scrub(&output),
            audit_id: Uuid::new_v4().to_string(),
        }
    }

    /// Handle `mcp_plugin` discovery actions (`list`, `describe`) and validate `call`.
    /// Returns `None` for valid `action = "call"` so the caller routes it through
    /// `tool_call_to_effect_with_cwd` + `execute_effect_with_plugins` (preserving full policy,
    /// approval, scope enforcement, Kindle origin injection, and audit logging).
    pub async fn execute_mcp_plugin_meta(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> Option<EffectOutcome> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let allowed_plugins = ctx
            .scope
            .filter(|s| !s.enabled_plugins.is_empty())
            .map(|s| s.enabled_plugins.as_slice());
        match action.as_str() {
            "list" => {
                let reg = ctx.plugins.lock().await;
                let catalog = reg.deferred_plugin_catalog(allowed_plugins, &[]);
                let out = if catalog.is_empty() {
                    "No MCP plugins available in the active scope.".to_string()
                } else {
                    catalog
                };
                Some(EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: ctx.scrub(&out),
                    audit_id: Uuid::new_v4().to_string(),
                })
            }
            "describe" => {
                let plugin = args
                    .get("plugin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let reg = ctx.plugins.lock().await;
                match reg.describe_plugin(plugin, allowed_plugins) {
                    Ok(desc) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: ctx.scrub(&desc),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: ctx.scrub(&e.to_string()),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "call" => {
                let plugin = args
                    .get("plugin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let tool = args
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if plugin.is_empty() || tool.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "mcp_plugin(action='call') requires non-empty 'plugin' and 'tool'."
                            .to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    None
                }
            }
            _ => Some(EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "mcp_plugin requires action: 'list', 'describe', or 'call'.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            }),
        }
    }

    pub async fn execute_hindsight_recall(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
        let hs = ctx.hindsight_for_scope();
        match hs.recall(query, budget, 1200).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_recall error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_hindsight_retain(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let raw = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let context_str = args.get("context").and_then(|v| v.as_str());
        let to_shared = args
            .get("shared")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if to_shared && ctx.scope.is_some_and(|s| s.no_rsi_export) {
            let sname = ctx.scope.map(|s| s.name.as_str()).unwrap_or("private");
            let msg = format!(
                "DENIED: cannot retain to shared firm Hindsight bank from private scope '{sname}' (no_rsi_export=true); omit shared=true to retain into this scope's isolated bank."
            );
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "hindsight_retain",
                "hindsight_retain shared=true",
                "scope_denied",
                false,
                &msg,
            );
            return EffectOutcome {
                ok: false,
                status: "scope_denied".to_string(),
                output: msg,
                audit_id,
            };
        }
        let clean = ctx.scrub(raw);
        let mut hs = ctx.hindsight_for_scope();
        if to_shared {
            if let Some(shared_bank) = ctx
                .hindsight_shared_bank
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                hs = hs.with_bank(shared_bank);
            }
        }
        match hs.retain(&clean, context_str, None).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_retain error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_hindsight_reflect(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
        let hs = ctx.hindsight_for_scope();
        match hs.reflect(query, budget).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_reflect error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    /// Execute an [`EffectRequest`], routing [`EffectRequest::PluginTool`] through detached
    /// MCP plugin clients with scope enforcement, Kindle page origin injection, secret scrubbing,
    /// private-scope audit redaction, and audit logging.
    pub async fn execute_effect_with_plugins(
        ctx: &ToolExecutionContext<'_>,
        req: &EffectRequest,
        decision_label: &str,
    ) -> EffectOutcome {
        if let EffectRequest::PluginTool {
            plugin, tool, args, ..
        } = req
        {
            let qualified = format!("mcp__{plugin}__{tool}");
            // Resolve & detach per-plugin client handle under a brief lock, then DROP
            // `ctx.plugins.lock()` BEFORE performing stdio/HTTP MCP RPC I/O!
            let resolved = {
                let reg = ctx.plugins.lock().await;
                if let Ok(r) = reg.resolve_qualified_client(&qualified) {
                    Ok(r)
                } else if let Some(client) = reg.get_client(plugin) {
                    Ok((plugin.clone(), tool.clone(), client))
                } else {
                    Err(anyhow::anyhow!("plugin '{plugin}' not started"))
                }
            };
            let (res_plugin, res_tool, client) = match resolved {
                Ok(v) => v,
                Err(e) => {
                    let scrubbed = ctx.scrub(&e.to_string());
                    let audit_id = ctx.effects.record_custom_audit(
                        ctx.session_id,
                        "plugin_tool",
                        &format!("plugin {plugin}.{tool}"),
                        decision_label,
                        false,
                        &scrubbed,
                    );
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: scrubbed,
                        audit_id,
                    };
                }
            };

            if let Err(e) = enforce_scope_plugin_for_def(ctx.scope, &res_plugin) {
                let scrubbed = ctx.scrub(&e.to_string());
                let audit_id = ctx.effects.record_custom_audit(
                    ctx.session_id,
                    "plugin_tool",
                    &format!("plugin {res_plugin}.{res_tool}"),
                    "scope_denied",
                    false,
                    &scrubbed,
                );
                return EffectOutcome {
                    ok: false,
                    status: "denied".to_string(),
                    output: format!("DENIED: {scrubbed}"),
                    audit_id,
                };
            }

            let effective_args = ModestyRuntime::inject_kindle_page_origin(
                &res_plugin,
                &res_tool,
                args,
                ctx.session_id,
                ctx.session_title,
            );
            let is_private_scope = ctx.scope.is_some_and(|s| s.no_rsi_export);
            let audit_summary = if is_private_scope {
                format!("plugin {res_plugin}.{res_tool} (redacted: private scope)")
            } else {
                let args_scrubbed = ctx.scrub(&effective_args.to_string());
                let args_preview = &args_scrubbed
                    [..args_scrubbed.floor_char_boundary(args_scrubbed.len().min(300))];
                format!("plugin {res_plugin}.{res_tool} args={args_preview}")
            };

            return match PluginRegistry::call_tool_detached(client, &res_tool, effective_args).await
            {
                Ok(out) => {
                    let scrubbed = ctx.scrub(&out);
                    let audit_out = if is_private_scope {
                        "[redacted: private scope]".to_string()
                    } else {
                        scrubbed.clone()
                    };
                    let audit_id = ctx.effects.record_custom_audit(
                        ctx.session_id,
                        "plugin_tool",
                        &audit_summary,
                        decision_label,
                        true,
                        &audit_out,
                    );
                    EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: scrubbed,
                        audit_id,
                    }
                }
                Err(e) => {
                    let scrubbed = ctx.scrub(&e.to_string());
                    let audit_out = if is_private_scope {
                        "[error redacted: private scope]".to_string()
                    } else {
                        scrubbed.clone()
                    };
                    let audit_id = ctx.effects.record_custom_audit(
                        ctx.session_id,
                        "plugin_tool",
                        &audit_summary,
                        decision_label,
                        false,
                        &audit_out,
                    );
                    EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: scrubbed,
                        audit_id,
                    }
                }
            };
        }
        ctx.effects
            .execute(ctx.session_id, req, decision_label)
            .await
    }
}

pub(crate) fn read_file_lines_bounded(
    path: &Path,
    offset: usize,
    limit: usize,
) -> std::io::Result<String> {
    use std::fmt::Write as _;
    use std::io::{BufRead, BufReader};
    const MAX_LINE_BYTES: usize = 16 * 1024;
    const MAX_TOTAL_BYTES: usize = 512 * 1024;
    let file = std::fs::File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut raw_buf = Vec::with_capacity(512);
    let mut out_buf = String::new();
    let mut line_no = 0usize;
    let mut emitted = 0usize;
    loop {
        raw_buf.clear();
        let n = reader.read_until(b'\n', &mut raw_buf)?;
        if n == 0 {
            break;
        }
        line_no += 1;
        if line_no < offset {
            continue;
        }
        if emitted >= limit || out_buf.len() >= MAX_TOTAL_BYTES {
            break;
        }
        if raw_buf.ends_with(b"\n") {
            raw_buf.pop();
            if raw_buf.ends_with(b"\r") {
                raw_buf.pop();
            }
        }
        let truncated_line = raw_buf.len() > MAX_LINE_BYTES;
        let slice = if truncated_line {
            &raw_buf[..MAX_LINE_BYTES]
        } else {
            &raw_buf[..]
        };
        let line_str = String::from_utf8_lossy(slice);
        if !out_buf.is_empty() {
            out_buf.push('\n');
        }
        let _ = write!(&mut out_buf, "{:>4}| {}", line_no, line_str);
        if truncated_line {
            out_buf.push_str(" ...[line truncated]");
        }
        emitted += 1;
    }
    Ok(out_buf)
}

pub(crate) fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub(crate) fn should_skip_search_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | ".cache" | "__pycache__"
    )
}

pub(crate) fn walk_files_matching(
    root: &Path,
    glob: &str,
    max_depth: usize,
    max_hits: usize,
) -> Vec<String> {
    fn recurse(
        dir: &Path,
        glob: &str,
        depth: usize,
        max_depth: usize,
        max_hits: usize,
        out: &mut Vec<String>,
    ) {
        if out.len() >= max_hits || depth > max_depth {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= max_hits {
                break;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir && should_skip_search_dir(&name_str) {
                continue;
            }
            if simple_glob_match(glob, &name_str) {
                out.push(path.to_string_lossy().to_string());
            }
            if is_dir {
                recurse(&path, glob, depth + 1, max_depth, max_hits, out);
            }
        }
    }
    let mut out = Vec::new();
    if root.is_file() {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if simple_glob_match(glob, &name) {
            out.push(root.to_string_lossy().to_string());
        }
        return out;
    }
    recurse(root, glob, 1, max_depth, max_hits, &mut out);
    out
}

pub(crate) fn walk_content_matching(
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
    ignore_case: bool,
    max_hits: usize,
) -> Vec<String> {
    const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
    let needle_lower = if ignore_case {
        pattern.to_lowercase()
    } else {
        String::new()
    };
    fn scan_file(
        path: &Path,
        pattern: &str,
        needle_lower: &str,
        ignore_case: bool,
        max_hits: usize,
        out: &mut Vec<String>,
    ) {
        if out.len() >= max_hits {
            return;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        if bytes.iter().take(4096).any(|&b| b == 0) {
            return; // skip binary files
        }
        let text = String::from_utf8_lossy(&bytes);
        let disp = path.to_string_lossy();
        for (idx, line) in text.lines().enumerate() {
            if out.len() >= max_hits {
                break;
            }
            let matched = if ignore_case {
                line.to_lowercase().contains(needle_lower)
            } else {
                line.contains(pattern)
            };
            if matched {
                let clipped: String = line.chars().take(400).collect();
                out.push(format!("{disp}:{}:{clipped}", idx + 1));
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn recurse(
        dir: &Path,
        pattern: &str,
        needle_lower: &str,
        glob: Option<&str>,
        ignore_case: bool,
        depth: usize,
        max_hits: usize,
        out: &mut Vec<String>,
    ) {
        if out.len() >= max_hits || depth > 8 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= max_hits {
                break;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                if !should_skip_search_dir(&name_str) {
                    recurse(
                        &path,
                        pattern,
                        needle_lower,
                        glob,
                        ignore_case,
                        depth + 1,
                        max_hits,
                        out,
                    );
                }
                continue;
            }
            if let Some(g) = glob {
                if !simple_glob_match(g, &name_str) {
                    continue;
                }
            }
            scan_file(&path, pattern, needle_lower, ignore_case, max_hits, out);
        }
    }
    let mut out = Vec::new();
    if root.is_file() {
        scan_file(
            root,
            pattern,
            &needle_lower,
            ignore_case,
            max_hits,
            &mut out,
        );
        return out;
    }
    recurse(
        root,
        pattern,
        &needle_lower,
        glob,
        ignore_case,
        0,
        max_hits,
        &mut out,
    );
    out
}

pub(crate) async fn run_search_files_cross_platform(
    full_path: PathBuf,
    pattern: String,
    target: String,
    glob_arg: Option<String>,
    ignore_case: bool,
) -> std::io::Result<String> {
    if target == "files" || (pattern.is_empty() && glob_arg.is_some()) {
        let g = glob_arg.unwrap_or_else(|| {
            if pattern.is_empty() {
                "*".to_string()
            } else {
                pattern.clone()
            }
        });
        let hits = tokio::task::spawn_blocking(move || walk_files_matching(&full_path, &g, 5, 120))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        return Ok(hits.join("\n"));
    }

    let mut c = tokio::process::Command::new("rg");
    c.arg("-n")
        .arg("--no-heading")
        .arg("--hidden")
        .arg("--max-columns")
        .arg("400")
        .arg("-g")
        .arg("!**/target/**")
        .arg("-g")
        .arg("!**/.cache/**");
    if ignore_case {
        c.arg("-i");
    }
    if let Some(ref g) = glob_arg {
        c.arg("-g").arg(g);
    }
    c.arg("-e").arg(&pattern).arg(&full_path).kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    match tokio::time::timeout(std::time::Duration::from_secs(25), c.output()).await {
        Ok(Ok(o)) => Ok(String::from_utf8_lossy(&o.stdout)
            .lines()
            .take(120)
            .collect::<Vec<_>>()
            .join("\n")),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            // Ripgrep is not installed on this workstation; run bounded pure-Rust search.
            let hits = tokio::task::spawn_blocking(move || {
                walk_content_matching(&full_path, &pattern, glob_arg.as_deref(), ignore_case, 120)
            })
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))?;
            Ok(hits.join("\n"))
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "search_files timed out after 25s - narrow the path or add a glob filter",
        )),
    }
}
