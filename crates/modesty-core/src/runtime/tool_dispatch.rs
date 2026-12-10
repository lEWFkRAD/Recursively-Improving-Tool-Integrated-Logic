use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use modesty_effects::{EffectDecision, EffectOutcome, EffectRequest};

use crate::config::{ModestyConfig, ThinkingLevel};
use crate::events::{GoalLogEntry, PlanState, PlanStep, StreamEvent};
use crate::jobs;
use crate::llm::ToolCall;
use crate::scopes::{
    enforce_scope_for_effect, enforce_scope_path_for_def, resolve_tool_path, ScopeDefinition,
};
use crate::subagents::{
    subagent_is_active_status, subagent_is_read_only, SUBAGENT_DEFAULT_EXEC_TIMEOUT_SECS,
};
use crate::tools_builtin::{BuiltinToolExecutor, ToolExecutionContext};

use super::milestone::RuntimeMilestoneEffector;
use super::{plan_steps_to_todos, ModestyRuntime, SubagentCtxSpec};

impl ModestyRuntime {
    fn tool_exec_ctx<'a>(
        &'a self,
        session_id: &'a str,
        session_title: Option<&'a str>,
        scope: Option<&'a ScopeDefinition>,
    ) -> ToolExecutionContext<'a> {
        ToolExecutionContext {
            session_id,
            session_title,
            cwd: &self.config.cwd,
            data_dir: self.data_dir_path(),
            scope,
            effects: &self.effects,
            plugins: &self.plugins,
            hindsight: &self.hindsight,
            hindsight_shared_bank: self.config.hindsight_shared_bank.as_deref(),
            redactor: &self.redactor,
        }
    }

    pub(crate) async fn execute_effect_with_plugins(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision_label: &str,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        if let EffectRequest::PluginTool {
            plugin, tool, args, ..
        } = req
        {
            if plugin == "tailscale_site" {
                return self
                    .execute_tailscale_site_tool(session_id, tool, args, decision_label, scope)
                    .await;
            }
        }
        let session_title = if matches!(req, EffectRequest::PluginTool { .. }) {
            self.sessions
                .get_session_title(session_id)
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        let tctx = self.tool_exec_ctx(session_id, session_title.as_deref(), scope);
        BuiltinToolExecutor::execute_effect_with_plugins(&tctx, req, decision_label).await
    }

    pub(crate) async fn execute_tailscale_site_tool(
        &self,
        session_id: &str,
        action: &str,
        args: &Value,
        decision_label: &str,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let ok_json = |val: Value, summary: &str| -> EffectOutcome {
            let body = serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".to_string());
            let audit_id = self.effects.record_custom_audit(
                session_id,
                "tailscale_site",
                summary,
                decision_label,
                true,
                &format!("action={action}"),
            );
            EffectOutcome {
                ok: true,
                status: decision_label.to_string(),
                output: body,
                audit_id,
            }
        };
        let err_out = |msg: String| -> EffectOutcome {
            let audit_id = self.effects.record_custom_audit(
                session_id,
                "tailscale_site",
                &format!("tailscale_site.{action} error"),
                decision_label,
                false,
                &msg,
            );
            EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: msg,
                audit_id,
            }
        };

        let policy = self.effects.policy();
        let slug = args
            .get("slug")
            .or_else(|| args.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();

        match action {
            "status" => {
                let st = self.sites.tailscale_status().await;
                ok_json(
                    serde_json::to_value(st).unwrap_or_else(|_| json!({})),
                    "Checked Tailscale status",
                )
            }
            "list" => {
                let snap = self.sites.list_snapshot().await;
                ok_json(
                    serde_json::to_value(snap).unwrap_or_else(|_| json!({})),
                    "Listed Tailscale hosted sites",
                )
            }
            "get" => {
                if slug.is_empty() {
                    return err_out("tailscale_site get requires slug".to_string());
                }
                match self.sites.get_site(slug).await {
                    Some(site) => ok_json(
                        serde_json::to_value(site).unwrap_or_else(|_| json!({})),
                        &format!("Inspected Tailscale site {slug}"),
                    ),
                    None => err_out(format!("site '{slug}' not found")),
                }
            }
            "logs" => {
                if slug.is_empty() {
                    return err_out("tailscale_site logs requires slug".to_string());
                }
                let lines = args.get("lines").and_then(|v| v.as_u64()).unwrap_or(80) as usize;
                match self.sites.site_logs(slug, lines).await {
                    Ok(res) => ok_json(
                        serde_json::to_value(res).unwrap_or_else(|_| json!({})),
                        &format!("Read logs for Tailscale site {slug}"),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "create" | "deploy" | "pin" => {
                let mut req: crate::sites::CreateSiteRequest =
                    match serde_json::from_value(args.clone()) {
                        Ok(r) => r,
                        Err(e) => return err_out(format!("invalid tailscale_site parameters: {e}")),
                    };
                if action == "pin" {
                    req.kind = Some(crate::sites::SiteKind::External);
                    if req.pinned.is_none() {
                        req.pinned = Some(true);
                    }
                }
                if req.session_id.is_none() && !session_id.trim().is_empty() {
                    req.session_id = Some(session_id.to_string());
                }
                if let Some(ref raw_dir) = req.source_dir {
                    let resolved = resolve_tool_path(&self.config.cwd, raw_dir);
                    if let Err(e) = enforce_scope_path_for_def(scope, &resolved) {
                        return err_out(e.to_string());
                    }
                    req.source_dir = Some(resolved.to_string_lossy().into_owned());
                }
                if let Some(ref raw_cwd) = req.cwd {
                    let resolved = resolve_tool_path(&self.config.cwd, raw_cwd);
                    if let Err(e) = enforce_scope_path_for_def(scope, &resolved) {
                        return err_out(e.to_string());
                    }
                    req.cwd = Some(resolved.to_string_lossy().into_owned());
                }
                match self.sites.create_or_deploy(req, &policy).await {
                    Ok(view) => ok_json(
                        serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
                        &format!("Deployed Tailscale site {} ({})", view.id, view.url),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "update" => {
                if slug.is_empty() {
                    return err_out("tailscale_site update requires slug".to_string());
                }
                let mut req: crate::sites::UpdateSiteRequest =
                    match serde_json::from_value(args.clone()) {
                        Ok(r) => r,
                        Err(e) => return err_out(format!("invalid update parameters: {e}")),
                    };
                if let Some(ref raw_cwd) = req.cwd {
                    if !raw_cwd.trim().is_empty() {
                        let resolved = resolve_tool_path(&self.config.cwd, raw_cwd);
                        if let Err(e) = enforce_scope_path_for_def(scope, &resolved) {
                            return err_out(e.to_string());
                        }
                        req.cwd = Some(resolved.to_string_lossy().into_owned());
                    }
                }
                match self.sites.update_site(slug, req, &policy).await {
                    Ok(view) => ok_json(
                        serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
                        &format!("Updated Tailscale site {}", view.id),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "adopt" => {
                let req: crate::sites::AdoptSiteRequest =
                    match serde_json::from_value(args.clone()) {
                        Ok(r) => r,
                        Err(e) => return err_out(format!("invalid adopt parameters: {e}")),
                    };
                match self.sites.adopt_discovered(req).await {
                    Ok(view) => ok_json(
                        serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
                        &format!("Adopted discovered Tailscale route as {}", view.id),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "start" => {
                if slug.is_empty() {
                    return err_out("tailscale_site start requires slug".to_string());
                }
                match self.sites.start_site(slug, &policy).await {
                    Ok(view) => ok_json(
                        serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
                        &format!("Started Tailscale site {} ({})", view.id, view.url),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "stop" => {
                if slug.is_empty() {
                    return err_out("tailscale_site stop requires slug".to_string());
                }
                match self.sites.stop_site(slug).await {
                    Ok(view) => ok_json(
                        serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
                        &format!("Stopped Tailscale site {}", view.id),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "restart" => {
                if slug.is_empty() {
                    return err_out("tailscale_site restart requires slug".to_string());
                }
                match self.sites.restart_site(slug, &policy).await {
                    Ok(view) => ok_json(
                        serde_json::to_value(&view).unwrap_or_else(|_| json!({})),
                        &format!("Restarted Tailscale site {} ({})", view.id, view.url),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            "remove" | "delete" => {
                if slug.is_empty() {
                    return err_out("tailscale_site remove requires slug".to_string());
                }
                let delete_files = args
                    .get("delete_files")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                match self.sites.remove_site(slug, delete_files).await {
                    Ok(()) => ok_json(
                        json!({ "ok": true, "removed": slug, "delete_files": delete_files }),
                        &format!("Removed Tailscale site {slug}"),
                    ),
                    Err(e) => err_out(format!("{e:#}")),
                }
            }
            other => err_out(format!("unknown tailscale_site action '{other}'")),
        }
    }

    pub(crate) async fn execute_bg_task_tool(
        &self,
        session_id: &str,
        args: &Value,
        force_auto: bool,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "run" => {
                let command = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if command.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "bg_task run requires a non-empty command.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let cwd_str = args
                    .get("cwd")
                    .or_else(|| args.get("workdir"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| resolve_tool_path(&self.config.cwd, s))
                    .unwrap_or_else(|| PathBuf::from(&self.config.cwd));
                let label = args.get("label").and_then(|v| v.as_str());

                // Policy gate: evaluate EffectRequest::ExecCommand and scope before spawning
                let eff = EffectRequest::ExecCommand {
                    command: command.to_string(),
                    cwd: Some(cwd_str.to_string_lossy().to_string()),
                    timeout_secs: None,
                };
                if let Err(e) = enforce_scope_path_for_def(scope, &cwd_str) {
                    return self.effects.record_denied(session_id, &eff, &e.to_string());
                }
                let decision = match self.effects.evaluate(&eff) {
                    EffectDecision::Confirm if force_auto => EffectDecision::Auto,
                    other => other,
                };
                match decision {
                    EffectDecision::Deny => {
                        return self.effects.record_denied(
                            session_id,
                            &eff,
                            "bg_task command denied by Modesty effect policy",
                        );
                    }
                    EffectDecision::Confirm => {
                        let audit_id = self.effects.record_custom_audit(
                            session_id,
                            "bg_task_run",
                            &format!("Blocked bg_task (Confirm policy): {command}"),
                            "confirm_required",
                            false,
                            "exec_command policy is Confirm; auto-approve required for bg_task",
                        );
                        return EffectOutcome {
                            ok: false,
                            status: "confirm_required".to_string(),
                            output: "bg_task run blocked: exec_command policy is Confirm. Enable auto-approve or run a foreground command via terminal for interactive approval.".to_string(),
                            audit_id,
                        };
                    }
                    EffectDecision::Auto => {}
                }

                match self
                    .bg_tasks
                    .spawn_task(command, &cwd_str, label, Arc::clone(&self.redactor))
                    .await
                {
                    Ok(info) => {
                        let audit_id = self.effects.record_custom_audit(
                            session_id,
                            "bg_task_run",
                            &format!(
                                "Spawned bg_task {} (pid={:?}): {}",
                                info.id, info.pid, command
                            ),
                            "auto",
                            true,
                            &format!("log={}", info.log_path),
                        );
                        EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: format!(
                                "Started background task {} (pid={:?}, label='{}', log={}).\nUse bg_task(action=\"output\", id=\"{}\") to inspect logs or bg_task(action=\"kill\", id=\"{}\") to stop it.",
                                info.id, info.pid, info.label, info.log_path, info.id, info.id
                            ),
                            audit_id,
                        }
                    }
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("bg_task run failed: {e}"),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "list" => {
                let tasks = self.bg_tasks.list_tasks().await;
                let output = if tasks.is_empty() {
                    "No background tasks.".to_string()
                } else {
                    tasks
                        .iter()
                        .map(|t| {
                            format!(
                                "- {} [{}] ({:.1}s, pid={:?}, exit={:?}) {} — log: {}",
                                t.id,
                                t.status,
                                t.elapsed_secs,
                                t.pid,
                                t.exit_code,
                                t.label,
                                t.log_path
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            "output" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let tail = args
                    .get("tail_lines")
                    .or_else(|| args.get("tail"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(80) as usize;
                match self.bg_tasks.read_output(id, tail).await {
                    Ok(out) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!(
                            "[task {} status={} running={} exit={:?} elapsed={:.1}s]\n{}",
                            out.id,
                            out.status,
                            out.running,
                            out.exit_code,
                            out.elapsed_s,
                            out.output
                        ),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "send" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let input = args.get("input").and_then(|v| v.as_str()).unwrap_or("");
                match self.bg_tasks.send_input(id, input).await {
                    Ok(msg) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: msg,
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "kill" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                match self.kill_bg_task(id).await {
                    Ok(info) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!(
                            "Killed background task {} (status={}).",
                            info.id, info.status
                        ),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            _ => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "bg_task action must be one of: run, list, output, send, kill.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub(crate) fn live_job_pin(&self, active_model: &str) -> jobs::VersionPin {
        jobs::probe_status_pin(&self.config.base_url, env!("CARGO_PKG_VERSION")).unwrap_or_else(
            |_| {
                let model = if active_model.trim().is_empty() {
                    self.config.model.as_str()
                } else {
                    active_model
                };
                let mut pin = jobs::VersionPin::current(
                    env!("CARGO_PKG_VERSION"),
                    model,
                    "core6-18/passes3",
                    "nvfp4",
                );
                let lower = model.to_ascii_lowercase();
                if lower.starts_with("openrouter/")
                    || lower.starts_with("nous/")
                    || lower.starts_with("gemini/")
                {
                    pin.engine = "remote".to_string();
                }
                pin
            },
        )
    }

    pub(crate) fn read_kernel_token(&self) -> Option<String> {
        let p = self.config.kernel_token_file.as_deref()?;
        let expanded = ModestyConfig::expand_path(p);
        std::fs::read_to_string(expanded)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub(crate) async fn execute_peer_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        args: &Value,
        scope: Option<&ScopeDefinition>,
        force_auto: bool,
    ) -> EffectOutcome {
        let ok_json = |v: Value| EffectOutcome {
            ok: true,
            status: "ok".to_string(),
            output: serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
            audit_id: Uuid::new_v4().to_string(),
        };
        let err = |msg: String| EffectOutcome {
            ok: false,
            status: "error".to_string(),
            output: format!("DENIED: {msg}"),
            audit_id: Uuid::new_v4().to_string(),
        };
        let read_only = tc.name == "peer_list";
        let eff = EffectRequest::PluginTool {
            plugin: "peer".to_string(),
            tool: tc.name.clone(),
            args: args.clone(),
            read_only,
        };
        if let Err(e) = enforce_scope_for_effect(scope, &self.config.cwd, &eff) {
            return self.effects.record_denied(session_id, &eff, &e.to_string());
        }
        let policy_decision = match self.effects.evaluate(&eff) {
            EffectDecision::Confirm if force_auto => EffectDecision::Auto,
            other => other,
        };
        if matches!(policy_decision, EffectDecision::Deny) {
            return self
                .effects
                .record_denied(session_id, &eff, "denied by effect policy");
        }

        let audit_detail = format!("session={session_id} tool={}", tc.name);
        match tc.name.as_str() {
            "peer_list" => match crate::peers::peer_list(self).await {
                Ok(v) => {
                    let out = ok_json(v);
                    self.effects.record_custom_audit(
                        session_id,
                        "peer_list",
                        "Listed active peer contacts",
                        "allowed",
                        true,
                        &audit_detail,
                    );
                    out
                }
                Err(e) => err(e),
            },
            "peer_message" => {
                let peer_id = args
                    .get("peer_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
                if peer_id.is_empty() || body.trim().is_empty() {
                    return err("peer_message requires non-empty peer_id and body".to_string());
                }
                let subject = args.get("subject").and_then(|v| v.as_str());
                let thread_id = args.get("thread_id").and_then(|v| v.as_str());
                let reply_to = args.get("reply_to").and_then(|v| v.as_str());
                let requested_draft = args
                    .get("draft_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                // When EffectEngine policy requires confirmation, force draft_only so
                // outbound sends are always human-approved instead of bypassing policy.
                let draft_only =
                    requested_draft || matches!(policy_decision, EffectDecision::Confirm);
                match crate::peers::peer_message_with_scope(
                    self, peer_id, body, subject, thread_id, reply_to, draft_only, scope,
                )
                .await
                {
                    Ok(v) => {
                        let queued = v
                            .get("queued_draft")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false);
                        self.effects.record_custom_audit(
                            session_id,
                            "peer_message",
                            &format!("peer={peer_id} queued_draft={queued}"),
                            if queued {
                                "pending_approval"
                            } else {
                                "allowed"
                            },
                            true,
                            &audit_detail,
                        );
                        ok_json(v)
                    }
                    Err(e) => err(e),
                }
            }
            other => err(format!("unknown peer tool '{other}'")),
        }
    }

    pub(crate) async fn execute_job_tool(
        &self,
        session_id: &str,
        args: &Value,
        scope: Option<&ScopeDefinition>,
    ) -> EffectOutcome {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let data_dir = ModestyConfig::expand_path(&self.config.data_dir);
        let workdir_root = data_dir.join("job-work");
        let scope_name = scope
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "default".to_string());
        let worker_actor =
            jobs::Actor::new(format!("session:{session_id}"), jobs::ActorRole::Worker);
        let system_actor =
            jobs::Actor::new(format!("session:{session_id}"), jobs::ActorRole::System);
        let ok_json = |v: Value| EffectOutcome {
            ok: true,
            status: "ok".to_string(),
            output: serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
            audit_id: Uuid::new_v4().to_string(),
        };
        let err_msg = |msg: String| EffectOutcome {
            ok: false,
            status: "error".to_string(),
            output: msg,
            audit_id: Uuid::new_v4().to_string(),
        };

        // Verifier & human isolation: an LLM worker calling the `job` tool can
        // never self-approve or self-verify.
        if matches!(action.as_str(), "approve" | "deny" | "verify") {
            return err_msg(format!(
                "action '{action}' is restricted to human operators / independent verifiers (use `modesty jobs {action} <job_id>`)."
            ));
        }

        match action.as_str() {
            "create" => {
                let goal = args
                    .get("goal")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if goal.is_empty() {
                    return err_msg("job create requires a non-empty 'goal'.".to_string());
                }
                let Some(steps_val) = args.get("steps") else {
                    return err_msg("job create requires a 'steps' array.".to_string());
                };
                let steps: Vec<jobs::StepSpec> = match serde_json::from_value(steps_val.clone()) {
                    Ok(s) => s,
                    Err(e) => return err_msg(format!("invalid steps array: {e}")),
                };
                let active_model = self.active_model().await;
                let pin = self.live_job_pin(&active_model);
                let mut budget = jobs::Budget::default();
                if let Some(ms) = args.get("max_steps").and_then(|v| v.as_u64()) {
                    budget.max_steps = ms as u32;
                }
                if let Some(mw) = args.get("max_wall_secs").and_then(|v| v.as_u64()) {
                    budget.max_wall_secs = mw;
                }
                if let Some(ml) = args.get("max_loop_passes").and_then(|v| v.as_u64()) {
                    budget.max_loop_passes = ml;
                }
                let mut workdir = args
                    .get("workdir")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let git_repo = args
                    .get("git_repo")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let mut git_base_ref = args
                    .get("git_base_ref")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let temp_tag = Uuid::new_v4().simple().to_string();
                if let Some(ref repo_str) = git_repo {
                    let wt_dir = if workdir.is_empty() {
                        workdir_root.join(format!("wt-{}", &temp_tag[..10]))
                    } else {
                        let p = PathBuf::from(&workdir);
                        if p.is_absolute() { p } else { workdir_root.join(p) }
                    };
                    match jobs::prepare_job_worktree(
                        Path::new(repo_str),
                        &wt_dir,
                        &temp_tag,
                        git_base_ref.as_deref(),
                    ) {
                        Ok(base_sha) => {
                            workdir = wt_dir.to_string_lossy().to_string();
                            git_base_ref = Some(base_sha);
                        }
                        Err(e) => {
                            return err_msg(format!("failed to prepare git worktree: {e:#}"));
                        }
                    }
                }
                let plan = jobs::JobPlan {
                    schema: jobs::PLAN_SCHEMA_VERSION,
                    goal,
                    scope: scope_name,
                    workdir,
                    git_repo,
                    git_base_ref,
                    steps,
                    budget,
                    pin: pin.clone(),
                    est_minutes: args.get("est_minutes").and_then(|v| v.as_u64()).unwrap_or(0),
                };
                match self.jobs.create_job(&plan, &system_actor) {
                    Ok(job_id) => {
                        // Best-effort Kiln overlay pin if backed by a non-base Kiln overlay.
                        let mut overlay_pinned = false;
                        if pin.engine == "kiln" {
                            if let Some((oid, _tag)) = jobs::parse_overlay_pin(&pin.overlay_id) {
                                if oid > 0 {
                                    let tok = self.read_kernel_token();
                                    let holder = format!("job:{job_id}");
                                    overlay_pinned = jobs::kiln_overlay_pin_op(
                                        &self.config.base_url,
                                        oid,
                                        &holder,
                                        true,
                                        tok.as_deref(),
                                    )
                                    .is_ok();
                                }
                            }
                        }
                        ok_json(json!({
                            "job_id": job_id,
                            "pin": pin,
                            "overlay_pinned": overlay_pinned,
                            "status": "pending"
                        }))
                    }
                    Err(e) => err_msg(format!("create_job failed: {e:#}")),
                }
            }
            "start" | "resume" => {
                let job_id = args
                    .get("job_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if job_id.is_empty() {
                    return err_msg(format!("job {action} requires 'job_id'."));
                }
                let accept_new_version = args
                    .get("accept_new_version")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let active_model = self.active_model().await;
                let current_pin = self.live_job_pin(&active_model);
                let active_thinking = self.active_thinking_level().await;
                let store = self.jobs.clone();
                let basalt = self.basalt.clone();
                let base_url = self.config.base_url.clone();
                let kernel_token = self.read_kernel_token();
                let handle = tokio::runtime::Handle::current();
                let is_resume = action == "resume";
                let jid_bg = job_id.clone();
                tokio::task::spawn_blocking(move || {
                    let eff = RuntimeMilestoneEffector {
                        store: store.clone(),
                        basalt,
                        model: active_model,
                        thinking: active_thinking,
                        handle,
                    };
                    let run_opts = jobs::RunOptions::new(
                        jobs::unique_owner("modesty-runtime"),
                        workdir_root,
                    );
                    let outcome = if is_resume {
                        let ropts = jobs::ResumeOptions {
                            run: run_opts,
                            data_dir,
                            current_pin,
                            accept_new_version,
                        };
                        jobs::resume_job(&store, &jid_bg, &eff, &ropts)
                    } else {
                        jobs::run_job(&store, &jid_bg, &eff, &run_opts)
                    };
                    // Release Kiln overlay pin when job reaches a terminal state.
                    if let Ok(state) = store.get_state(&jid_bg) {
                        if state.status.is_terminal() && state.plan.pin.engine == "kiln" {
                            if let Some((oid, _)) =
                                jobs::parse_overlay_pin(&state.plan.pin.overlay_id)
                            {
                                if oid > 0 {
                                    let _ = jobs::kiln_overlay_pin_op(
                                        &base_url,
                                        oid,
                                        &format!("job:{jid_bg}"),
                                        false,
                                        kernel_token.as_deref(),
                                    );
                                }
                            }
                        }
                    }
                    if let Err(e) = outcome {
                        tracing::warn!(job_id = %jid_bg, error = %e, "durable job worker exited with error");
                    }
                });
                ok_json(json!({
                    "job_id": job_id,
                    "dispatched": true,
                    "action": action
                }))
            }
            "list" => match jobs::list_jobs(&self.jobs) {
                Ok(list) => ok_json(serde_json::to_value(&list).unwrap_or(Value::Null)),
                Err(e) => err_msg(format!("list_jobs failed: {e:#}")),
            },
            "status" => {
                let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                match self.jobs.get_state(job_id) {
                    Ok(st) => ok_json(serde_json::to_value(&st).unwrap_or(Value::Null)),
                    Err(e) => err_msg(format!("status failed: {e:#}")),
                }
            }
            "reports" => {
                let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                match jobs::collect_reports(&self.jobs, job_id) {
                    Ok(rep) => ok_json(serde_json::to_value(&rep).unwrap_or(Value::Null)),
                    Err(e) => err_msg(format!("reports failed: {e:#}")),
                }
            }
            "narrative" => {
                let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                match self
                    .jobs
                    .narrative_context_stable(job_id, &["constraint", "decision"], 8)
                {
                    Ok(entries) => ok_json(serde_json::to_value(&entries).unwrap_or(Value::Null)),
                    Err(e) => err_msg(format!("narrative failed: {e:#}")),
                }
            }
            "narrate" => {
                let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("decision");
                let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
                if text.is_empty() {
                    return err_msg("job narrate requires non-empty 'text'.".to_string());
                }
                let supersedes = args.get("supersedes").and_then(|v| v.as_i64());
                match self
                    .jobs
                    .append_narrative(job_id, &worker_actor, kind, text, &[], supersedes)
                {
                    Ok(id) => ok_json(json!({ "narrative_id": id })),
                    Err(e) => err_msg(format!("narrate failed: {e:#}")),
                }
            }
            "amend" => {
                let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                let insert_after = args
                    .get("insert_after")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let Some(steps_val) = args.get("steps") else {
                    return err_msg("job amend requires a 'steps' array.".to_string());
                };
                let new_steps: Vec<jobs::StepSpec> = match serde_json::from_value(steps_val.clone())
                {
                    Ok(s) => s,
                    Err(e) => return err_msg(format!("invalid amend steps: {e}")),
                };
                match jobs::amend_plan(
                    &self.jobs,
                    job_id,
                    &worker_actor,
                    insert_after,
                    new_steps,
                    None,
                ) {
                    Ok(seq) => ok_json(json!({ "ok": true, "seq": seq })),
                    Err(e) => err_msg(format!("amend failed: {e:#}")),
                }
            }
            "control" => {
                let job_id = args.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                let val = args.get("control").and_then(|v| v.as_str()).unwrap_or("");
                let Some(ctrl) = jobs::Control::parse(val) else {
                    return err_msg("job control requires 'control' in run|pause|stop|kill.".to_string());
                };
                match jobs::set_control(&self.jobs, job_id, &system_actor, ctrl) {
                    Ok(()) => ok_json(json!({ "ok": true, "control": ctrl.as_str() })),
                    Err(e) => err_msg(format!("control failed: {e:#}")),
                }
            }
            _ => err_msg(
                "job action must be one of: create, start, resume, list, status, reports, narrative, narrate, amend, control."
                    .to_string(),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_subagent_tool_call(
        &self,
        session_id: &str,
        args: &Value,
        active_scope: Option<ScopeDefinition>,
        active_model: &str,
        active_thinking: ThinkingLevel,
        force_auto: bool,
        parent_tools: &[Value],
        tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "spawn" => {
                let raw_prompt = args
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if raw_prompt.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "subagent spawn requires a non-empty prompt.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let context_extra = args
                    .get("context")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let prompt = match context_extra {
                    Some(c) => format!("{raw_prompt}\n\n## Context from Parent\n{c}"),
                    None => raw_prompt,
                };
                let role = args
                    .get("role")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("specialist")
                    .to_string();
                let persona = args
                    .get("persona")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&role)
                    .to_string();
                let explicit_ro = args.get("read_only").and_then(|v| v.as_bool());
                let read_only = subagent_is_read_only(explicit_ro, &role, &persona);
                let should_wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(true);
                let max_steps = args
                    .get("max_steps")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8) as usize;
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(300);
                let model_override = args
                    .get("model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let thinking_override = args
                    .get("thinking_level")
                    .and_then(|v| v.as_str())
                    .and_then(ThinkingLevel::parse_str);
                let allowed_tools: Option<Vec<String>> = args
                    .get("tools")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .filter(|v: &Vec<String>| !v.is_empty());
                let cwd_override = args
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());

                let ctx = match self
                    .build_subagent_worker_ctx(SubagentCtxSpec {
                        parent_session_id: session_id,
                        scope_override: active_scope,
                        model_override: Some(
                            model_override.unwrap_or_else(|| active_model.to_string()),
                        ),
                        thinking_override: Some(thinking_override.unwrap_or(active_thinking)),
                        allowed_tools,
                        cwd_override,
                        force_auto,
                        parent_tools: Some(parent_tools),
                    })
                    .await
                {
                    Ok(c) => c,
                    Err(e) => {
                        return EffectOutcome {
                            ok: false,
                            status: "error".to_string(),
                            output: format!("subagent spawn denied: {e}"),
                            audit_id: Uuid::new_v4().to_string(),
                        };
                    }
                };

                let exec_timeout = timeout_secs.max(SUBAGENT_DEFAULT_EXEC_TIMEOUT_SECS);
                match self
                    .subagents
                    .spawn(
                        0,
                        role,
                        persona,
                        prompt,
                        read_only,
                        max_steps,
                        exec_timeout,
                        ctx,
                        Some(tx.clone()),
                    )
                    .await
                {
                    Ok((info, mut watch_rx)) => {
                        if !should_wait {
                            return EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: format!(
                                    "Spawned subagent {} (role={}, persona={}, model={}, read_only={}, max_steps={}). Use subagent(action=\"wait\", ids=[\"{}\"]) to collect, or action=\"inspect\" / \"steer\" to track and redirect.",
                                    info.id, info.role, info.persona, info.model, info.read_only, info.max_steps, info.id
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            };
                        }
                        let deadline = Duration::from_secs(timeout_secs.clamp(5, 1800));
                        let done = tokio::time::timeout(deadline, async {
                            loop {
                                if let Some(fin) = watch_rx.borrow().clone() {
                                    return Some(fin);
                                }
                                if watch_rx.changed().await.is_err() {
                                    return None;
                                }
                            }
                        })
                        .await
                        .ok()
                        .flatten();
                        match done {
                            Some(fin) => EffectOutcome {
                                ok: fin.status == "done" || fin.status == "stopped",
                                status: fin.status.clone(),
                                output: self.scrub(&format!(
                                    "[subagent {} ({}) status={} step={}/{} tir_hops={} tools={} elapsed={}ms]\n{}",
                                    fin.id, fin.role, fin.status, fin.step, fin.max_steps, fin.tir_hops, fin.tool_calls, fin.elapsed_ms, fin.summary
                                )),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                            None => EffectOutcome {
                                ok: false,
                                status: "timeout".to_string(),
                                output: format!(
                                    "Subagent {} did not complete within {}s (still running in background). Call subagent(action=\"inspect\", id=\"{}\"), action=\"steer\", action=\"wait\", or action=\"kill\".",
                                    info.id, timeout_secs, info.id
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            },
                        }
                    }
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "wait" => {
                let ids: Option<Vec<String>> = args
                    .get("ids")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    });
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(300);
                let items = self
                    .subagents
                    .wait_scoped(Some(session_id), ids, timeout_secs)
                    .await;
                if items.is_empty() {
                    return EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: "No matching subagents to wait for in this session.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let all_clean = items
                    .iter()
                    .all(|fin| fin.status == "done" || fin.status == "stopped");
                let any_running = items
                    .iter()
                    .any(|fin| subagent_is_active_status(&fin.status));
                let output = self.scrub(
                    &items
                        .iter()
                        .map(|fin| {
                            let body = if fin.summary.trim().is_empty() {
                                format!("(last activity: {})", fin.last_activity)
                            } else {
                                fin.summary.clone()
                            };
                            format!(
                                "[subagent {} ({}) status={} step={}/{} tir_hops={} tools={} elapsed={}ms]\n{}",
                                fin.id,
                                fin.role,
                                fin.status,
                                fin.step,
                                fin.max_steps,
                                fin.tir_hops,
                                fin.tool_calls,
                                fin.elapsed_ms,
                                body
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                );
                EffectOutcome {
                    ok: all_clean,
                    status: if all_clean {
                        "ok".to_string()
                    } else if any_running {
                        "timeout".to_string()
                    } else {
                        "partial_error".to_string()
                    },
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            "list" => {
                let items = self.subagents.list_filtered(Some(session_id)).await;
                let output = if items.is_empty() {
                    "No subagents in this session.".to_string()
                } else {
                    items
                        .iter()
                        .map(|s| {
                            format!(
                                "- {} ({}/{}) status={} step={}/{} read_only={} tir_hops={} tools={} steers={} elapsed={}ms activity={}",
                                s.id,
                                s.role,
                                s.persona,
                                s.status,
                                s.step,
                                s.max_steps,
                                s.read_only,
                                s.tir_hops,
                                s.tool_calls,
                                s.steering_count,
                                s.elapsed_ms,
                                s.last_activity
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            "inspect" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                if id.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "subagent inspect requires id.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let tail = args
                    .get("tail_events")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(20) as usize;
                match self
                    .subagents
                    .detail(id, Some(session_id), tail, false)
                    .await
                {
                    Ok(detail) => {
                        let s = &detail.info;
                        let mut lines = vec![
                            format!(
                                "[subagent {} ({}/{}) status={} model={} read_only={} step={}/{} tir_hops={} tools={} steers={} elapsed={}ms]",
                                s.id, s.role, s.persona, s.status, s.model, s.read_only, s.step, s.max_steps, s.tir_hops, s.tool_calls, s.steering_count, s.elapsed_ms
                            ),
                            format!("Prompt: {}", s.prompt_preview),
                            format!("Last activity: {}", s.last_activity),
                        ];
                        if !detail.events.is_empty() {
                            lines.push("Recent trace:".to_string());
                            for ev in &detail.events {
                                let detail_bit = if ev.detail.is_empty() {
                                    String::new()
                                } else {
                                    format!(" — {}", ev.detail.chars().take(120).collect::<String>())
                                };
                                lines.push(format!(
                                    "  #{} [{} +{}ms] {}{}",
                                    ev.seq, ev.kind, ev.elapsed_ms, ev.label, detail_bit
                                ));
                            }
                        }
                        if !s.summary.trim().is_empty() {
                            lines.push(format!("Summary:\n{}", s.summary));
                        }
                        EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: self.scrub(&lines.join("\n")),
                            audit_id: Uuid::new_v4().to_string(),
                        }
                    }
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "steer" | "message" | "send" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                let message = args
                    .get("message")
                    .or_else(|| args.get("prompt"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if id.is_empty() || message.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "subagent steer requires both id and message.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let interrupt = args
                    .get("interrupt")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let should_wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
                let extra_steps = args
                    .get("max_steps")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let timeout_secs = args
                    .get("timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(300);

                let resume_ctx = self
                    .build_subagent_worker_ctx(SubagentCtxSpec {
                        parent_session_id: session_id,
                        scope_override: active_scope,
                        model_override: Some(active_model.to_string()),
                        thinking_override: Some(active_thinking),
                        force_auto,
                        parent_tools: Some(parent_tools),
                        ..Default::default()
                    })
                    .await
                    .ok();

                match self
                    .subagents
                    .steer_or_resume(
                        id,
                        Some(session_id),
                        "agent",
                        message,
                        interrupt,
                        extra_steps,
                        resume_ctx,
                        Some(tx.clone()),
                    )
                    .await
                {
                    Ok((resumed, info, watch_rx_opt)) => {
                        if should_wait {
                            if let Some(mut watch_rx) = watch_rx_opt {
                                let deadline = Duration::from_secs(timeout_secs.clamp(5, 1800));
                                let done = tokio::time::timeout(deadline, async {
                                    loop {
                                        if let Some(fin) = watch_rx.borrow().clone() {
                                            return Some(fin);
                                        }
                                        if watch_rx.changed().await.is_err() {
                                            return None;
                                        }
                                    }
                                })
                                .await
                                .ok()
                                .flatten();
                                if let Some(fin) = done {
                                    return EffectOutcome {
                                        ok: fin.status == "done" || fin.status == "stopped",
                                        status: fin.status.clone(),
                                        output: self.scrub(&format!(
                                            "[subagent {} ({}) status={} step={}/{} tir_hops={} tools={} elapsed={}ms]\n{}",
                                            fin.id, fin.role, fin.status, fin.step, fin.max_steps, fin.tir_hops, fin.tool_calls, fin.elapsed_ms, fin.summary
                                        )),
                                        audit_id: Uuid::new_v4().to_string(),
                                    };
                                }
                            }
                        }
                        let verb = if resumed {
                            "Resumed subagent with follow-up"
                        } else if interrupt {
                            "Interrupted & steered active subagent"
                        } else {
                            "Queued steering message for active subagent"
                        };
                        EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: format!(
                                "{verb} {} ({}, status={}, steers={}).",
                                info.id, info.role, info.status, info.steering_count
                            ),
                            audit_id: Uuid::new_v4().to_string(),
                        }
                    }
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "pause" | "resume" | "stop" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                if id.is_empty() {
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("subagent {action} requires id."),
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                match self
                    .subagents
                    .control(id, Some(session_id), &action, Some(tx))
                    .await
                {
                    Ok(info) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!(
                            "Subagent {} ({}) -> {} (status={}).",
                            info.id, info.role, action, info.status
                        ),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            "kill" => {
                let kill_all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
                if kill_all {
                    let killed = self
                        .subagents
                        .kill_all_for_session(session_id, Some(tx))
                        .await;
                    return EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: if killed.is_empty() {
                            "No active subagents to kill in this session.".to_string()
                        } else {
                            format!(
                                "Killed {} subagent(s): {}",
                                killed.len(),
                                killed
                                    .iter()
                                    .map(|k| format!("{} ({})", k.id, k.role))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        },
                        audit_id: Uuid::new_v4().to_string(),
                    };
                }
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                match self
                    .subagents
                    .kill_scoped(id, Some(session_id), Some(tx))
                    .await
                {
                    Ok(info) => EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!("Killed subagent {} ({}).", info.id, info.role),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                    Err(e) => EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    },
                }
            }
            _ => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "subagent action must be one of: spawn, wait, list, inspect, steer, pause, resume, stop, kill.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub(crate) async fn try_execute_memory_tool(
        &self,
        session_id: &str,
        tc: &ToolCall,
        scope: Option<&ScopeDefinition>,
        tx: &UnboundedSender<StreamEvent>,
    ) -> Option<EffectOutcome> {
        // Fast bail-out for non-memory tools without parsing JSON arguments twice
        if !matches!(
            tc.name.as_str(),
            "read_file"
                | "search_files"
                | "list_dir"
                | "memory_update"
                | "hindsight_recall"
                | "hindsight_retain"
                | "hindsight_reflect"
                | "plan_set"
                | "plan_step"
                | "goal_update"
                | "session_stats"
                | "body_state"
                | "search_session"
                | "read_session"
                | "load_skill"
                | "ask_user"
                | "mcp_plugin"
        ) {
            return None;
        }
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        let tctx = self.tool_exec_ctx(session_id, None, scope);
        match tc.name.as_str() {
            "list_dir" => Some(BuiltinToolExecutor::execute_list_dir(&tctx, &args).await),
            "read_file" => Some(BuiltinToolExecutor::execute_read_file(&tctx, &args).await),
            "search_files" => Some(BuiltinToolExecutor::execute_search_files(&tctx, &args).await),
            "session_stats" => {
                let req_scope = args
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .unwrap_or("current");
                let explicit_sid = args
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(10)
                    .clamp(1, 30) as usize;
                let include_hops = args
                    .get("include_hops")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(req_scope != "recent" || explicit_sid.is_some());

                let traces_res = if let Some(sid) = explicit_sid {
                    self.rsi.session_turns(sid, limit)
                } else if req_scope == "recent" {
                    self.rsi.recent(limit)
                } else {
                    self.rsi.session_turns(session_id, limit)
                };

                match traces_res {
                    Ok(traces) => {
                        let mut total_tir: usize = 0;
                        let mut total_outer: u64 = 0;
                        let mut total_prompt: u64 = 0;
                        let mut peak_prompt: u64 = 0;
                        let mut peak_context: u64 = 0;
                        let mut latest_context: u64 = 0;
                        let mut total_cached: u64 = 0;
                        let newest_first = req_scope == "recent" && explicit_sid.is_none();
                        let mut by_tool: std::collections::BTreeMap<String, usize> =
                            std::collections::BTreeMap::new();
                        let mut turn_rows = Vec::with_capacity(traces.len());
                        for (idx, t) in traces.iter().enumerate() {
                            total_tir += t.tir_hops.len();
                            total_outer += t.client_tool_calls as u64;
                            total_prompt += t.prompt_tokens;
                            peak_prompt = peak_prompt.max(t.peak_prompt_tokens);
                            peak_context = peak_context.max(t.context_tokens);
                            if t.context_tokens > 0 && (!newest_first || latest_context == 0) {
                                latest_context = t.context_tokens;
                            }
                            total_cached += t.cached_prompt_tokens;
                            let mut per_tool: std::collections::BTreeMap<String, usize> =
                                std::collections::BTreeMap::new();
                            for h in &t.tir_hops {
                                *by_tool.entry(h.tool.clone()).or_insert(0) += 1;
                                *per_tool.entry(h.tool.clone()).or_insert(0) += 1;
                            }
                            let cache_pct = if t.prompt_tokens > 0 {
                                (t.cached_prompt_tokens as f64 / t.prompt_tokens as f64) * 100.0
                            } else {
                                0.0
                            };
                            let mut row = json!({
                                "turn": idx + 1,
                                "ts": t.ts,
                                "session_id": t.session_id,
                                "model": t.model,
                                "prompt_preview": t.prompt_preview.chars().take(100).collect::<String>(),
                                "tir_hop_count": t.tir_hops.len(),
                                "tir_tools": per_tool,
                                "outer_tool_calls": t.client_tool_calls,
                                "prompt_tokens": t.prompt_tokens,
                                "peak_prompt_tokens": t.peak_prompt_tokens,
                                "context_tokens": t.context_tokens,
                                "cached_prompt_tokens": t.cached_prompt_tokens,
                                "cache_hit_pct": (cache_pct * 10.0).round() / 10.0,
                                "reasoning_tokens": t.reasoning_tokens,
                                "completion_tokens": t.completion_tokens,
                                "decode_tok_s": (t.decode_tok_s * 10.0).round() / 10.0,
                                "kv_rollbacks": t.kv_rollbacks,
                                "kv_folds": t.kv_folds,
                            });
                            if include_hops && !t.tir_hops.is_empty() {
                                row["tir_hops"] = json!(t.tir_hops);
                            }
                            turn_rows.push(row);
                        }
                        let target_sid = explicit_sid.unwrap_or(session_id);
                        let mut live_turn_included = false;
                        if req_scope != "recent" || explicit_sid.is_some() {
                            if let Some(live) = self.active_turn_telemetry(target_sid) {
                                live_turn_included = true;
                                total_tir += live.tir_hops.len();
                                total_outer += live.client_tool_calls as u64;
                                total_prompt += live.prompt_tokens;
                                peak_prompt = peak_prompt.max(live.peak_prompt_tokens);
                                peak_context = peak_context.max(live.last_round_context_tokens);
                                if live.last_round_context_tokens > 0 {
                                    latest_context = live.last_round_context_tokens;
                                }
                                total_cached += live.cached_prompt_tokens;
                                let mut per_tool: std::collections::BTreeMap<String, usize> =
                                    std::collections::BTreeMap::new();
                                for h in &live.tir_hops {
                                    *by_tool.entry(h.tool.clone()).or_insert(0) += 1;
                                    *per_tool.entry(h.tool.clone()).or_insert(0) += 1;
                                }
                                let cache_pct = if live.prompt_tokens > 0 {
                                    (live.cached_prompt_tokens as f64 / live.prompt_tokens as f64)
                                        * 100.0
                                } else {
                                    0.0
                                };
                                let mut row = json!({
                                    "turn": turn_rows.len() + 1,
                                    "in_flight": true,
                                    "ts": live.started_at,
                                    "session_id": target_sid,
                                    "model": live.model,
                                    "prompt_preview": live.prompt_preview,
                                    "rounds_completed": live.rounds_completed,
                                    "tir_hop_count": live.tir_hops.len(),
                                    "tir_tools": per_tool,
                                    "outer_tool_calls": live.client_tool_calls,
                                    "prompt_tokens": live.prompt_tokens,
                                    "peak_prompt_tokens": live.peak_prompt_tokens,
                                    "context_tokens": live.last_round_context_tokens,
                                    "cached_prompt_tokens": live.cached_prompt_tokens,
                                    "cache_hit_pct": (cache_pct * 10.0).round() / 10.0,
                                    "last_round_context_tokens": live.last_round_context_tokens,
                                    "reasoning_tokens": live.reasoning_tokens,
                                    "completion_tokens": live.completion_tokens,
                                    "decode_tok_s": (live.decode_tok_s * 10.0).round() / 10.0,
                                    "kv_rollbacks": live.kv_rollbacks,
                                    "kv_folds": live.kv_folds,
                                    "outer_compactions": live.outer_compactions,
                                    "outer_compaction_tokens_saved": live.outer_compaction_tokens_saved,
                                });
                                if include_hops && !live.tir_hops.is_empty() {
                                    row["tir_hops"] = json!(live.tir_hops);
                                }
                                turn_rows.push(row);
                            }
                        }
                        let overall_cache_pct = if total_prompt > 0 {
                            ((total_cached as f64 / total_prompt as f64) * 1000.0).round() / 10.0
                        } else {
                            0.0
                        };
                        let payload = json!({
                            "source": if live_turn_included { "rsi.db+live_in_flight" } else { "rsi.db" },
                            "scope": if explicit_sid.is_some() { "session_id" } else { req_scope },
                            "session_id": target_sid,
                            "turn_count": turn_rows.len(),
                            "live_turn_included": live_turn_included,
                            "totals": {
                                "native_tir_hops": total_tir,
                                "native_tir_by_tool": by_tool,
                                "outer_harness_tool_calls": total_outer,
                                "prompt_tokens": total_prompt,
                                "peak_prompt_tokens": peak_prompt,
                                "peak_context_tokens": peak_context,
                                "latest_context_tokens": latest_context,
                                "cached_prompt_tokens": total_cached,
                                "cache_hit_pct": overall_cache_pct,
                            },
                            "turns": turn_rows,
                        });
                        Some(EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: serde_json::to_string_pretty(&payload)
                                .unwrap_or_else(|_| payload.to_string()),
                            audit_id: Uuid::new_v4().to_string(),
                        })
                    }
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("session_stats failed: {e}"),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "body_state" => {
                let cfg = self.senses.proprio_config();
                if !cfg.enabled {
                    return Some(EffectOutcome {
                        ok: false,
                        status: "disabled".to_string(),
                        output: "body_state is disabled (`proprioception.enabled = false`)."
                            .to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    });
                }
                let detail = args
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "summary".to_string());
                let full = detail == "full";
                let scope_name = scope.map(|s| s.name.as_str());
                let snap = self.live_body_snapshot(Some(session_id), scope_name).await;
                let ctx_tokens = self
                    .sessions
                    .get_messages(session_id)
                    .await
                    .map(|msgs| crate::history::estimate_messages_tokens(&msgs))
                    .unwrap_or(0);
                let report =
                    crate::senses::proprioception::render_body_state(&snap, ctx_tokens, &cfg, full);
                Some(EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: report,
                    audit_id: Uuid::new_v4().to_string(),
                })
            }
            "search_session" => {
                let query = args
                    .get("query")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if query.is_empty() {
                    return Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "search_session requires a non-empty `query` string".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    });
                }
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8)
                    .clamp(1, 25) as usize;
                let include_tool_outputs = args
                    .get("include_tool_outputs")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                match self
                    .sessions
                    .search_session_messages(session_id, query, limit, include_tool_outputs)
                    .await
                {
                    Ok((total_turns, hits)) => {
                        let payload = json!({
                            "session_id": session_id,
                            "query": query,
                            "total_turns": total_turns,
                            "hit_count": hits.len(),
                            "hits": hits,
                        });
                        let rendered = serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string());
                        Some(EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: self.scrub(&rendered),
                            audit_id: Uuid::new_v4().to_string(),
                        })
                    }
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("search_session failed: {e}"),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "read_session" => {
                let start_turn = args
                    .get("start_turn")
                    .and_then(|v| v.as_u64())
                    .map(|n| (n as usize).max(1));
                let end_turn = args
                    .get("end_turn")
                    .and_then(|v| v.as_u64())
                    .map(|n| (n as usize).max(1));
                let include_tool_outputs = args
                    .get("include_tool_outputs")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let max_chars = args
                    .get("max_chars")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(12_000)
                    .clamp(1_000, 32_000) as usize;
                match self
                    .sessions
                    .read_session_turns(
                        session_id,
                        start_turn,
                        end_turn,
                        include_tool_outputs,
                        max_chars,
                    )
                    .await
                {
                    Ok(res) => {
                        let rendered =
                            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".to_string());
                        Some(EffectOutcome {
                            ok: true,
                            status: "ok".to_string(),
                            output: self.scrub(&rendered),
                            audit_id: Uuid::new_v4().to_string(),
                        })
                    }
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: format!("read_session failed: {e}"),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "plan_set" => {
                let steps: Vec<PlanStep> = args
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| {
                                s.as_str().map(|t| PlanStep {
                                    text: t.to_string(),
                                    status: "pending".to_string(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if steps.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "plan_set needs a non-empty steps array of strings.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    let now = Utc::now().to_rfc3339();
                    let mut plan = self.load_plan(session_id).unwrap_or(PlanState {
                        task: String::new(),
                        mode: "executing".to_string(),
                        steps: Vec::new(),
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    });
                    let count = steps.len();
                    plan.steps = steps;
                    plan.updated_at = now;
                    match self.save_plan(session_id, &plan) {
                        Ok(()) => {
                            let todos = plan_steps_to_todos(&plan.steps);
                            let _ = self.sessions.save_session_todos(session_id, &todos).await;
                            let _ = tx.send(StreamEvent::TodoUpdated { items: todos });
                            Some(EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: format!(
                                    "Plan saved ({count} steps):\n{}",
                                    Self::render_plan_checklist(&plan)
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            })
                        }
                        Err(e) => Some(EffectOutcome {
                            ok: false,
                            status: "error".to_string(),
                            output: format!("plan_set failed: {e}"),
                            audit_id: Uuid::new_v4().to_string(),
                        }),
                    }
                }
            }
            "plan_step" => {
                let n = args.get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let status = args
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match self.load_plan(session_id) {
                    None => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "No plan exists in this session.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Some(mut plan) => {
                        if n < 1
                            || n > plan.steps.len()
                            || !["pending", "active", "done", "skipped"].contains(&status.as_str())
                        {
                            Some(EffectOutcome {
                                ok: false,
                                status: "error".to_string(),
                                output: format!(
                                    "plan_step: step must be between 1 and {} and status one of pending|active|done|skipped.",
                                    plan.steps.len()
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            })
                        } else {
                            plan.steps[n - 1].status = status.clone();
                            plan.updated_at = Utc::now().to_rfc3339();
                            if plan
                                .steps
                                .iter()
                                .all(|s| s.status == "done" || s.status == "skipped")
                            {
                                plan.mode = "done".to_string();
                            }
                            let _ = self.save_plan(session_id, &plan);
                            let todos = plan_steps_to_todos(&plan.steps);
                            let _ = self.sessions.save_session_todos(session_id, &todos).await;
                            let _ = tx.send(StreamEvent::TodoUpdated { items: todos });
                            Some(EffectOutcome {
                                ok: true,
                                status: "ok".to_string(),
                                output: format!(
                                    "Step {n} marked {status}.\n{}",
                                    Self::render_plan_checklist(&plan)
                                ),
                                audit_id: Uuid::new_v4().to_string(),
                            })
                        }
                    }
                }
            }
            "load_skill" => Some(BuiltinToolExecutor::execute_load_skill(&tctx, &args)),
            "mcp_plugin" => BuiltinToolExecutor::execute_mcp_plugin_meta(&tctx, &args).await,
            "ask_user" => {
                let question = args
                    .get("question")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if question.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "ask_user requires a non-empty question.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    let options: Vec<String> = args
                        .get("options")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let multi_select = args
                        .get("multi_select")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    Some(
                        self.wait_ask_user_for_session(
                            Some(session_id.to_string()),
                            question,
                            options,
                            multi_select,
                            Duration::from_secs(600),
                            tx,
                        )
                        .await,
                    )
                }
            }
            "goal_update" => {
                let note = args
                    .get("note")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if note.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "goal_update needs a non-empty note.".to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    match self.load_goal() {
                        Some(mut g) if g.status == "active" => {
                            g.log.push(GoalLogEntry {
                                ts: Utc::now().to_rfc3339(),
                                note: note.clone(),
                            });
                            g.updated_at = Utc::now().to_rfc3339();
                            match self.save_goal(&g) {
                                Ok(()) => Some(EffectOutcome {
                                    ok: true,
                                    status: "ok".to_string(),
                                    output: format!("Logged goal progress: {note}"),
                                    audit_id: Uuid::new_v4().to_string(),
                                }),
                                Err(e) => Some(EffectOutcome {
                                    ok: false,
                                    status: "error".to_string(),
                                    output: format!("goal_update failed: {e}"),
                                    audit_id: Uuid::new_v4().to_string(),
                                }),
                            }
                        }
                        _ => Some(EffectOutcome {
                            ok: false,
                            status: "error".to_string(),
                            output: "No active goal to log progress against.".to_string(),
                            audit_id: Uuid::new_v4().to_string(),
                        }),
                    }
                }
            }
            "memory_update" => {
                if scope.is_some_and(|s| s.no_rsi_export) {
                    let sname = scope.map(|s| s.name.as_str()).unwrap_or("private");
                    return Some(EffectOutcome {
                        ok: false,
                        status: "scope_denied".to_string(),
                        output: format!(
                            "DENIED: cannot write to global MEMORY.md/USER.md/SOUL.md from private scope '{sname}' (no_rsi_export=true); use hindsight_retain or private journal storage instead."
                        ),
                        audit_id: Uuid::new_v4().to_string(),
                    });
                }
                let file = args
                    .get("file")
                    .and_then(|v| v.as_str())
                    .unwrap_or("MEMORY.md");
                let mode = args
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("append");
                let raw_content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                let clean = self.scrub(raw_content);
                let next_body = if mode == "replace" {
                    clean
                } else {
                    let cur = self.read_memory_file(file);
                    if cur.trim().is_empty() {
                        clean
                    } else {
                        format!("{}\n{}\n", cur.trim_end(), clean.trim())
                    }
                };
                match self.write_memory_file(file, &next_body) {
                    Ok(p) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: format!("Updated {} ({} bytes).", p.display(), next_body.len()),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: e.to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "hindsight_recall" => {
                Some(BuiltinToolExecutor::execute_hindsight_recall(&tctx, &args).await)
            }
            "hindsight_retain" => {
                Some(BuiltinToolExecutor::execute_hindsight_retain(&tctx, &args).await)
            }
            "hindsight_reflect" => {
                Some(BuiltinToolExecutor::execute_hindsight_reflect(&tctx, &args).await)
            }
            _ => None,
        }
    }
}

/// Returns true if an outer tool-call batch contains mutations that could race
/// (lost-update on the same file, edit+read on the same file, or shell/diff calls
/// racing with file writes) and therefore must execute sequentially in emitted order.
#[cfg(test)]
pub(crate) fn batch_has_conflicting_mutations(
    calls: &[(ToolCall, String, Option<String>)],
) -> bool {
    batch_has_conflicting_mutations_with_cwd(".", calls)
}

#[cfg(test)]
pub(crate) fn batch_has_conflicting_mutations_with_cwd(
    default_cwd: &str,
    calls: &[(ToolCall, String, Option<String>)],
) -> bool {
    use crate::scopes::resolve_path_for_scope;
    use crate::tool_adapt;
    if calls.len() <= 1 {
        return false;
    }
    let mut write_paths: Vec<PathBuf> = Vec::new();
    let mut read_paths: Vec<PathBuf> = Vec::new();
    let mut has_any_file_write = false;
    let mut has_any_file_read = false;
    let mut global_mut_count = 0usize;

    let paths_overlap =
        |a: &Path, b: &Path| -> bool { a == b || a.starts_with(b) || b.starts_with(a) };

    for (raw_tc, _, block_msg) in calls {
        if block_msg.is_some() {
            continue;
        }
        let tc = tool_adapt::normalize_tool_call(raw_tc);
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        let raw_path_opt = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .or_else(|| args.get("repo_dir"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        match tc.name.as_str() {
            "edit_file" | "write_file" => {
                has_any_file_write = true;
                let Some(raw) = raw_path_opt else {
                    return true;
                };
                let norm = resolve_path_for_scope(&resolve_tool_path(default_cwd, raw));
                if write_paths.iter().any(|w| paths_overlap(w, &norm)) {
                    return true;
                }
                if read_paths.iter().any(|r| paths_overlap(r, &norm)) {
                    return true;
                }
                write_paths.push(norm);
            }
            "apply_verified_diff" | "terminal" | "self_rebuild" => {
                global_mut_count += 1;
                if global_mut_count >= 2 {
                    return true;
                }
            }
            "read_file" | "search_files" | "list_dir" => {
                has_any_file_read = true;
                let effective_raw = match raw_path_opt {
                    Some(r) => r,
                    None if matches!(tc.name.as_str(), "search_files" | "list_dir") => ".",
                    None => continue,
                };
                let norm = resolve_path_for_scope(&resolve_tool_path(default_cwd, effective_raw));
                if write_paths.iter().any(|w| paths_overlap(w, &norm)) {
                    return true;
                }
                read_paths.push(norm);
            }
            _ => {}
        }
    }
    global_mut_count > 0 && (has_any_file_write || has_any_file_read)
}
