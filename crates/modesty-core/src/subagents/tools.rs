//! Subagent tool dispatch built on the unified [`BuiltinToolExecutor`] so subagents
//! share identical scope enforcement, `scope_denied` audit logging, secret scrubbing,
//! private-scope audit redaction, and detached MCP plugin dispatch with main turns.

use serde_json::{json, Value};

use modesty_effects::{EffectDecision, EffectRequest, HookEvent};

use crate::config::ModestyConfig;
use crate::llm::ToolCall;
use crate::runtime::{annotate_plugin_tool_read_only, tool_call_to_effect_with_cwd};
use crate::scopes::{enforce_scope_for_effect, is_verification_command};
use crate::tools_builtin::{BuiltinToolExecutor, ToolExecutionContext};

use super::worker::scrub_with_rwlock;
use super::SubagentWorkerCtx;

fn build_tool_ctx<'a>(ctx: &'a SubagentWorkerCtx) -> ToolExecutionContext<'a> {
    let data_dir =
        if ctx.data_dir.as_os_str().is_empty() || ctx.data_dir == std::path::Path::new(".") {
            ModestyConfig::expand_path(&ctx.config.data_dir)
        } else {
            ctx.data_dir.clone()
        };
    ToolExecutionContext {
        session_id: &ctx.parent_session_id,
        session_title: None,
        cwd: &ctx.config.cwd,
        data_dir,
        scope: ctx.active_scope.as_ref(),
        effects: &ctx.effects,
        plugins: &ctx.plugins,
        hindsight: &ctx.hindsight,
        hindsight_shared_bank: ctx.config.hindsight_shared_bank.as_deref(),
        redactor: &ctx.redactor,
    }
}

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

    let tctx = build_tool_ctx(ctx);
    match tc.name.as_str() {
        "read_file" => {
            BuiltinToolExecutor::execute_read_file(&tctx, &args)
                .await
                .output
        }
        "search_files" => {
            BuiltinToolExecutor::execute_search_files(&tctx, &args)
                .await
                .output
        }
        "list_dir" => {
            BuiltinToolExecutor::execute_list_dir(&tctx, &args)
                .await
                .output
        }
        "load_skill" => BuiltinToolExecutor::execute_load_skill(&tctx, &args).output,
        "mcp_plugin" => {
            if let Some(meta_out) = BuiltinToolExecutor::execute_mcp_plugin_meta(&tctx, &args).await
            {
                meta_out.output
            } else {
                subagent_effect_dispatch(
                    ctx,
                    tc,
                    &args,
                    target_path,
                    scope_name,
                    last_verify_passed,
                )
                .await
            }
        }
        "hindsight_recall" => {
            BuiltinToolExecutor::execute_hindsight_recall(&tctx, &args)
                .await
                .output
        }
        "hindsight_reflect" => {
            BuiltinToolExecutor::execute_hindsight_reflect(&tctx, &args)
                .await
                .output
        }
        _ => {
            subagent_effect_dispatch(ctx, tc, &args, target_path, scope_name, last_verify_passed)
                .await
        }
    }
}

#[cfg(test)]
pub(crate) enum HindsightMode {
    Recall,
    Reflect,
}

#[cfg(test)]
pub(crate) async fn subagent_read_file(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let tctx = build_tool_ctx(ctx);
    BuiltinToolExecutor::execute_read_file(&tctx, args)
        .await
        .output
}

#[cfg(test)]
pub(crate) async fn subagent_search_files(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let tctx = build_tool_ctx(ctx);
    BuiltinToolExecutor::execute_search_files(&tctx, args)
        .await
        .output
}

#[cfg(test)]
pub(crate) fn subagent_load_skill(ctx: &SubagentWorkerCtx, args: &Value) -> String {
    let tctx = build_tool_ctx(ctx);
    BuiltinToolExecutor::execute_load_skill(&tctx, args).output
}

#[cfg(test)]
pub(crate) async fn subagent_hindsight(
    ctx: &SubagentWorkerCtx,
    args: &Value,
    mode: HindsightMode,
) -> String {
    let tctx = build_tool_ctx(ctx);
    match mode {
        HindsightMode::Recall => {
            BuiltinToolExecutor::execute_hindsight_recall(&tctx, args)
                .await
                .output
        }
        HindsightMode::Reflect => {
            BuiltinToolExecutor::execute_hindsight_reflect(&tctx, args)
                .await
                .output
        }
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
            let tctx = build_tool_ctx(ctx);
            let mut outcome =
                BuiltinToolExecutor::execute_effect_with_plugins(&tctx, &eff, "subagent_auto")
                    .await;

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

#[cfg(test)]
mod subagent_audit_tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    use modesty_effects::{AuditLog, EffectEngine, EffectPolicy};
    use modesty_plugins::PluginRegistry;
    use modesty_secrets::SecretRedactor;

    use crate::config::ThinkingLevel;
    use crate::llm::BasaltClient;
    use crate::memory::HindsightClient;
    use crate::scopes::ScopeDefinition;

    #[tokio::test]
    async fn subagent_scope_denials_record_audit_log_entries() {
        let allowed_dir = tempfile::tempdir().unwrap();
        let forbidden_dir = tempfile::tempdir().unwrap();
        let forbidden_file = forbidden_dir.path().join("secret.txt");
        std::fs::write(&forbidden_file, "classified").unwrap();

        let cfg = ModestyConfig {
            cwd: allowed_dir.path().to_string_lossy().to_string(),
            data_dir: allowed_dir
                .path()
                .join("data")
                .to_string_lossy()
                .to_string(),
            ..ModestyConfig::default()
        };
        let audit = Arc::new(AuditLog::in_memory().unwrap());
        let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::default_patterns()));
        let effects = Arc::new(EffectEngine::new(
            EffectPolicy::default(),
            Arc::clone(&audit),
            Arc::clone(&redactor),
            None,
        ));
        let scope = ScopeDefinition {
            name: "sandbox".to_string(),
            label: "Sandbox".to_string(),
            description: "restricted".to_string(),
            hindsight_bank: "sandbox".to_string(),
            allowed_roots: vec![allowed_dir.path().to_string_lossy().to_string()],
            denied_subpaths: vec![],
            enabled_plugins: vec![],
            no_rsi_export: false,
            encrypt_melange_timeline: false,
            locked_reason: None,
            accent_hint: String::new(),
        };
        let ctx = SubagentWorkerCtx {
            basalt: BasaltClient::new(&cfg),
            effects,
            plugins: Arc::new(Mutex::new(PluginRegistry::new())),
            hindsight: HindsightClient::new(&cfg),
            redactor,
            config: cfg.clone(),
            data_dir: PathBuf::from(&cfg.data_dir),
            active_model: "test".to_string(),
            active_thinking: ThinkingLevel::Off,
            active_scope: Some(scope),
            parent_session_id: "sub-audit-session".to_string(),
            force_auto: true,
            tools: vec![],
            allowed_tools: None,
            checkpoints: None,
        };

        let mut verified = false;
        let read_tc = ToolCall {
            id: "tc1".to_string(),
            name: "read_file".to_string(),
            arguments: json!({"path": forbidden_file.to_string_lossy()}).to_string(),
            extra_content: None,
        };
        let list_tc = ToolCall {
            id: "tc2".to_string(),
            name: "list_dir".to_string(),
            arguments: json!({"path": forbidden_dir.path().to_string_lossy()}).to_string(),
            extra_content: None,
        };
        let search_tc = ToolCall {
            id: "tc3".to_string(),
            name: "search_files".to_string(),
            arguments:
                json!({"pattern": "classified", "path": forbidden_dir.path().to_string_lossy()})
                    .to_string(),
            extra_content: None,
        };

        let r1 = execute_subagent_tool(&ctx, &read_tc, Some("sandbox"), &mut verified).await;
        let r2 = execute_subagent_tool(&ctx, &list_tc, Some("sandbox"), &mut verified).await;
        let r3 = execute_subagent_tool(&ctx, &search_tc, Some("sandbox"), &mut verified).await;
        assert!(r1.starts_with("DENIED:"), "expected DENIED, got: {r1}");
        assert!(r2.starts_with("DENIED:"), "expected DENIED, got: {r2}");
        assert!(r3.starts_with("DENIED:"), "expected DENIED, got: {r3}");

        let entries = audit.recent(20).unwrap();
        let denied_kinds: Vec<&str> = entries
            .iter()
            .filter(|e| e.decision == "scope_denied" && e.session_id == "sub-audit-session")
            .map(|e| e.kind.as_str())
            .collect();
        assert!(
            denied_kinds.contains(&"read_file"),
            "missing read_file scope_denied audit entry: {denied_kinds:?}"
        );
        assert!(
            denied_kinds.contains(&"list_dir"),
            "missing list_dir scope_denied audit entry: {denied_kinds:?}"
        );
        assert!(
            denied_kinds.contains(&"search_files"),
            "missing search_files scope_denied audit entry: {denied_kinds:?}"
        );
    }
}
