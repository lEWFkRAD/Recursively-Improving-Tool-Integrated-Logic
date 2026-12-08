use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use modesty_effects::{EffectDecision, EffectOutcome, EffectRequest, HookEvent};
use modesty_plugins::PluginRegistry;

use crate::config::ModestyConfig;
use crate::llm::ToolCall;
use crate::memory::{format_loaded_skill, SkillRegistry};
use crate::runtime::{
    annotate_plugin_tool_read_only, tool_call_to_effect_with_cwd, ModestyRuntime,
};
use crate::scopes::{
    enforce_scope_for_effect, enforce_scope_path_for_def, enforce_scope_plugin_for_def,
    enforce_scope_read_path_for_def, is_verification_command, resolve_tool_path,
};
use crate::tool_adapt;

use super::worker::scrub_with_rwlock;
use super::SubagentWorkerCtx;

pub(crate) async fn execute_subagent_tool(
    ctx: &SubagentWorkerCtx,
    tc: &ToolCall,
    scope_name: Option<&str>,
    last_verify_passed: &mut bool,
) -> String {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    let target_path = args
        .get("path")
        .or_else(|| args.get("repo_dir"))
        .and_then(|v| v.as_str());
    let pre = ctx
        .effects
        .run_hooks(
            HookEvent::PreToolUse,
            &ctx.parent_session_id,
            &tc.name,
            target_path,
            scope_name,
            args.clone(),
        )
        .await;
    if pre.blocked {
        let fb = scrub_with_rwlock(&ctx.redactor, pre.feedback.trim());
        return format!("Blocked by PreToolUse hook: {fb}");
    }

    match tc.name.as_str() {
        "read_file" => subagent_read_file(ctx, &args).await,
        "search_files" => subagent_search_files(ctx, &args).await,
        "list_dir" => subagent_list_dir(ctx, &args).await,
        "load_skill" => subagent_load_skill(ctx, &args),
        "mcp_plugin" => subagent_mcp_plugin(ctx, tc, &args).await,
        "hindsight_recall" => subagent_hindsight(ctx, &args, HindsightMode::Recall).await,
        "hindsight_reflect" => subagent_hindsight(ctx, &args, HindsightMode::Reflect).await,
        _ => {
            subagent_effect_dispatch(ctx, tc, &args, target_path, scope_name, last_verify_passed)
                .await
        }
    }
}

pub(crate) enum HindsightMode {
    Recall,
    Reflect,
}

async fn subagent_list_dir(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let full_path = resolve_tool_path(&ctx.config.cwd, raw_path);
    if let Err(e) = enforce_scope_path_for_def(ctx.active_scope.as_ref(), &full_path) {
        return format!("DENIED: {e}");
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
        Ok(out) => out,
        Err(e) => e,
    }
}

pub(crate) async fn subagent_read_file(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let full_path = resolve_tool_path(&ctx.config.cwd, raw_path);
    let data_dir = ModestyConfig::expand_path(&ctx.config.data_dir);
    if let Err(e) =
        enforce_scope_read_path_for_def(ctx.active_scope.as_ref(), &data_dir, &full_path)
    {
        return format!("DENIED: {e}");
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
    match tokio::task::spawn_blocking(move || read_file_lines_bounded(&full_path, offset, limit))
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
    {
        Ok(out_buf) => out_buf,
        Err(e) => format!("read_file error: {e}"),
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

pub(crate) async fn subagent_search_files(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
    let base_raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let full_path = resolve_tool_path(&ctx.config.cwd, base_raw);
    let data_dir = ModestyConfig::expand_path(&ctx.config.data_dir);
    if let Err(e) =
        enforce_scope_read_path_for_def(ctx.active_scope.as_ref(), &data_dir, &full_path)
    {
        return format!("DENIED: {e}");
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
        Ok(s) => s,
        Err(e) => format!("search_files error: {e}"),
    }
}

pub(crate) fn subagent_load_skill(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let reg = SkillRegistry::scan(&ctx.data_dir, Path::new(&ctx.config.cwd));
    format_loaded_skill(&reg, name).1
}

async fn subagent_mcp_plugin(ctx: &SubagentWorkerCtx, tc: &ToolCall, args: &Value) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let plugin = args
        .get("plugin")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let allowed_plugins = ctx
        .active_scope
        .as_ref()
        .filter(|s| !s.enabled_plugins.is_empty())
        .map(|s| s.enabled_plugins.as_slice());
    match action.as_str() {
        "list" => {
            let reg = ctx.plugins.lock().await;
            let catalog = reg.deferred_plugin_catalog(allowed_plugins, &[]);
            if catalog.is_empty() {
                "No MCP plugins available in the active scope.".to_string()
            } else {
                catalog
            }
        }
        "describe" => {
            let reg = ctx.plugins.lock().await;
            reg.describe_plugin(plugin, allowed_plugins)
                .unwrap_or_else(|e| format!("mcp_plugin describe error: {e}"))
        }
        "call" => {
            let mut eff = tool_call_to_effect_with_cwd(&ctx.config.cwd, tc);
            annotate_plugin_tool_read_only(&ctx.plugins, &mut eff).await;
            if let Err(e) =
                enforce_scope_for_effect(ctx.active_scope.as_ref(), &ctx.config.cwd, &eff)
            {
                let out = ctx
                    .effects
                    .record_denied(&ctx.parent_session_id, &eff, &e.to_string());
                return format!("DENIED: {}", out.output);
            }
            let decision = match ctx.effects.evaluate(&eff) {
                EffectDecision::Confirm if ctx.force_auto => EffectDecision::Auto,
                other => other,
            };
            if let EffectDecision::Auto = decision {
                if let EffectRequest::PluginTool {
                    ref plugin,
                    ref tool,
                    ref args,
                    ..
                } = eff
                {
                    let qualified = format!("mcp__{plugin}__{tool}");
                    let resolved = {
                        let reg = ctx.plugins.lock().await;
                        if let Ok(r) = reg.resolve_qualified_client(&qualified) {
                            Ok(r)
                        } else if let Some(c) = reg.get_client(plugin) {
                            Ok((plugin.clone(), tool.clone(), c))
                        } else {
                            Err(anyhow::anyhow!("plugin '{plugin}' not started"))
                        }
                    };
                    match resolved {
                        Ok((res_plugin, res_tool, client)) => {
                            if let Err(e) =
                                enforce_scope_plugin_for_def(ctx.active_scope.as_ref(), &res_plugin)
                            {
                                let _ = ctx.effects.record_custom_audit(
                                    &ctx.parent_session_id,
                                    "plugin_tool",
                                    &format!("plugin {res_plugin}.{res_tool}"),
                                    "scope_denied",
                                    false,
                                    &e.to_string(),
                                );
                                return format!("DENIED: {e}");
                            }
                            let effective_args = ModestyRuntime::inject_kindle_page_origin(
                                &res_plugin,
                                &res_tool,
                                args,
                                &ctx.parent_session_id,
                                None,
                            );
                            let args_preview =
                                scrub_with_rwlock(&ctx.redactor, &effective_args.to_string());
                            let summary = format!(
                                "plugin {res_plugin}.{res_tool} args={}",
                                &args_preview[..args_preview
                                    .floor_char_boundary(args_preview.len().min(300))]
                            );
                            match PluginRegistry::call_tool_detached(
                                client,
                                &res_tool,
                                effective_args,
                            )
                            .await
                            {
                                Ok(out) => {
                                    let scrubbed = scrub_with_rwlock(&ctx.redactor, &out);
                                    let _ = ctx.effects.record_custom_audit(
                                        &ctx.parent_session_id,
                                        "plugin_tool",
                                        &summary,
                                        "subagent_auto",
                                        true,
                                        &scrubbed,
                                    );
                                    scrubbed
                                }
                                Err(e) => {
                                    let scrubbed = scrub_with_rwlock(&ctx.redactor, &e.to_string());
                                    let _ = ctx.effects.record_custom_audit(
                                        &ctx.parent_session_id,
                                        "plugin_tool",
                                        &summary,
                                        "subagent_auto",
                                        false,
                                        &scrubbed,
                                    );
                                    format!("plugin error: {scrubbed}")
                                }
                            }
                        }
                        Err(e) => format!(
                            "plugin error: {}",
                            scrub_with_rwlock(&ctx.redactor, &e.to_string())
                        ),
                    }
                } else {
                    "mcp_plugin call requires plugin and tool.".to_string()
                }
            } else {
                "DENIED or requires user approval for plugin tool call.".to_string()
            }
        }
        _ => "mcp_plugin requires action: list, describe, or call.".to_string(),
    }
}

pub(crate) async fn subagent_hindsight(
    ctx: &SubagentWorkerCtx,
    args: &Value,
    mode: HindsightMode,
) -> String {
    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
    let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
    let hs = match ctx.active_scope.as_ref() {
        Some(sc) if !sc.hindsight_bank.trim().is_empty() => {
            ctx.hindsight.with_bank(&sc.hindsight_bank)
        }
        _ => ctx.hindsight.clone(),
    };
    match mode {
        HindsightMode::Recall => hs
            .recall(query, budget, 1200)
            .await
            .unwrap_or_else(|e| format!("hindsight_recall error: {e}")),
        HindsightMode::Reflect => hs
            .reflect(query, budget)
            .await
            .unwrap_or_else(|e| format!("hindsight_reflect error: {e}")),
    }
}

pub(crate) async fn subagent_effect_dispatch(
    ctx: &SubagentWorkerCtx,
    tc: &ToolCall,
    args: &Value,
    target_path: Option<&str>,
    scope_name: Option<&str>,
    last_verify_passed: &mut bool,
) -> String {
    let mut eff = tool_call_to_effect_with_cwd(&ctx.config.cwd, tc);
    annotate_plugin_tool_read_only(&ctx.plugins, &mut eff).await;
    // Only grant verified_badge from runtime-verified turn state, never LLM args.
    if let EffectRequest::ApplyVerifiedDiff {
        ref mut verified_badge,
        ..
    } = eff
    {
        *verified_badge = *last_verify_passed;
    }
    if let Err(e) = enforce_scope_for_effect(ctx.active_scope.as_ref(), &ctx.config.cwd, &eff) {
        let out = ctx
            .effects
            .record_denied(&ctx.parent_session_id, &eff, &e.to_string());
        return format!("DENIED: {}", out.output);
    }
    let decision = match ctx.effects.evaluate(&eff) {
        EffectDecision::Confirm if ctx.force_auto => EffectDecision::Auto,
        other => other,
    };
    match decision {
        EffectDecision::Auto => {
            let mut outcome = if let EffectRequest::PluginTool {
                ref plugin,
                ref tool,
                ref args,
                ..
            } = eff
            {
                let qualified = format!("mcp__{plugin}__{tool}");
                let resolved = {
                    let reg = ctx.plugins.lock().await;
                    if let Ok(r) = reg.resolve_qualified_client(&qualified) {
                        Ok(r)
                    } else if let Some(c) = reg.get_client(plugin) {
                        Ok((plugin.clone(), tool.clone(), c))
                    } else {
                        Err(anyhow::anyhow!("plugin '{plugin}' not started"))
                    }
                };
                match resolved {
                    Ok((res_plugin, res_tool, client)) => {
                        if let Err(e) =
                            enforce_scope_plugin_for_def(ctx.active_scope.as_ref(), &res_plugin)
                        {
                            let audit_id = ctx.effects.record_custom_audit(
                                &ctx.parent_session_id,
                                "plugin_tool",
                                &format!("plugin {res_plugin}.{res_tool}"),
                                "scope_denied",
                                false,
                                &e.to_string(),
                            );
                            EffectOutcome {
                                ok: false,
                                status: "denied".to_string(),
                                output: format!("DENIED: {e}"),
                                audit_id,
                            }
                        } else {
                            let effective_args = ModestyRuntime::inject_kindle_page_origin(
                                &res_plugin,
                                &res_tool,
                                args,
                                &ctx.parent_session_id,
                                None,
                            );
                            let args_preview = scrub_with_rwlock(
                                &ctx.redactor,
                                &effective_args.to_string(),
                            );
                            let summary = format!(
                                "plugin {res_plugin}.{res_tool} args={}",
                                &args_preview[..args_preview.floor_char_boundary(args_preview.len().min(300))]
                            );
                            // `ctx.plugins` lock was dropped above BEFORE awaiting MCP RPC!
                            match PluginRegistry::call_tool_detached(
                                client,
                                &res_tool,
                                effective_args,
                            )
                            .await
                            {
                                Ok(o) => {
                                    let scrubbed = scrub_with_rwlock(&ctx.redactor, &o);
                                    let audit_id = ctx.effects.record_custom_audit(
                                        &ctx.parent_session_id,
                                        "plugin_tool",
                                        &summary,
                                        "subagent_auto",
                                        true,
                                        &scrubbed,
                                    );
                                    EffectOutcome {
                                        ok: true,
                                        status: "ok".to_string(),
                                        output: scrubbed,
                                        audit_id,
                                    }
                                }
                                Err(e) => {
                                    let scrubbed =
                                        scrub_with_rwlock(&ctx.redactor, &e.to_string());
                                    let audit_id = ctx.effects.record_custom_audit(
                                        &ctx.parent_session_id,
                                        "plugin_tool",
                                        &summary,
                                        "subagent_auto",
                                        false,
                                        &scrubbed,
                                    );
                                    EffectOutcome {
                                        ok: false,
                                        status: "error".to_string(),
                                        output: scrubbed,
                                        audit_id,
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let scrubbed = scrub_with_rwlock(&ctx.redactor, &e.to_string());
                        let audit_id = ctx.effects.record_custom_audit(
                            &ctx.parent_session_id,
                            "plugin_tool",
                            &format!("plugin {plugin}.{tool}"),
                            "subagent_auto",
                            false,
                            &scrubbed,
                        );
                        EffectOutcome {
                            ok: false,
                            status: "error".to_string(),
                            output: scrubbed,
                            audit_id,
                        }
                    }
                }
            } else {
                ctx.effects
                    .execute(&ctx.parent_session_id, &eff, "subagent_auto")
                    .await
            };

            // Update runtime verification state
            match &eff {
                EffectRequest::WriteFile { .. }
                | EffectRequest::EditFile { .. }
                | EffectRequest::ApplyVerifiedDiff { .. } => {
                    *last_verify_passed = false;
                }
                EffectRequest::ExecCommand { command, .. }
                    if is_verification_command(command) =>
                {
                    *last_verify_passed = outcome.ok;
                }
                _ => {}
            }

            if matches!(
                tc.name.as_str(),
                "write_file" | "edit_file" | "apply_verified_diff" | "terminal" | "exec"
            ) {
                let post = ctx
                    .effects
                    .run_hooks(
                        HookEvent::PostToolUse,
                        &ctx.parent_session_id,
                        &tc.name,
                        target_path,
                        scope_name,
                        json!({"args": args, "ok": outcome.ok, "status": outcome.status}),
                    )
                    .await;
                if !post.feedback.trim().is_empty() {
                    let fb = scrub_with_rwlock(&ctx.redactor, post.feedback.trim());
                    outcome.output.push_str("\n\n[PostToolUse hook feedback]\n");
                    outcome.output.push_str(&fb);
                }
            }
            outcome.output
        }
        EffectDecision::Confirm => format!(
            "CONFIRM REQUIRED: '{}' requires user approval; return to parent agent to request confirmation.",
            tc.name
        ),
        EffectDecision::Deny => {
            let out = ctx
                .effects
                .record_denied(&ctx.parent_session_id, &eff, "denied in subagent");
            format!("DENIED: {}", out.output)
        }
    }
}
