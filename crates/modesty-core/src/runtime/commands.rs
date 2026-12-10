use std::path::PathBuf;

use anyhow::Result;
use chrono::Utc;

use crate::config::{HarnessMode, ModestyConfig, ThinkingLevel};
use crate::events::{GoalLogEntry, GoalState, PlanState};

use super::ModestyRuntime;

impl ModestyRuntime {
    // -----------------------------------------------------------------
    // Goals (/goal) and plans (/plan)
    // -----------------------------------------------------------------

    pub fn goal_path(&self) -> PathBuf {
        self.data_dir_path().join("goal.json")
    }

    pub fn load_goal(&self) -> Option<GoalState> {
        let raw = std::fs::read_to_string(self.goal_path()).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save_goal(&self, goal: &GoalState) -> Result<()> {
        let dir = self.data_dir_path();
        std::fs::create_dir_all(&dir)?;
        std::fs::write(self.goal_path(), serde_json::to_string_pretty(goal)?)?;
        Ok(())
    }

    /// Mark the standing goal done (same effect as the `/goal done`
    /// chat command). Returns the updated goal, or None if none was set.
    pub fn close_goal(&self) -> Option<GoalState> {
        let mut g = self.load_goal()?;
        g.status = "done".to_string();
        g.updated_at = Utc::now().to_rfc3339();
        let _ = self.save_goal(&g);
        Some(g)
    }

    /// Remove the standing goal entirely (same effect as `/goal clear`).
    pub fn clear_goal(&self) {
        let _ = std::fs::remove_file(self.goal_path());
    }

    pub fn plan_path(&self, session_id: &str) -> PathBuf {
        let safe: String = session_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.data_dir_path()
            .join("plans")
            .join(format!("{safe}.json"))
    }

    pub fn load_plan(&self, session_id: &str) -> Option<PlanState> {
        let raw = std::fs::read_to_string(self.plan_path(session_id)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save_plan(&self, session_id: &str, plan: &PlanState) -> Result<()> {
        let path = self.plan_path(session_id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(plan)?)?;
        Ok(())
    }

    pub fn clear_plan(&self, session_id: &str) {
        let _ = std::fs::remove_file(self.plan_path(session_id));
    }

    pub fn render_plan_checklist(plan: &PlanState) -> String {
        if plan.steps.is_empty() {
            return "(no steps yet)".to_string();
        }
        let mut out = String::new();
        for (i, s) in plan.steps.iter().enumerate() {
            let mark = match s.status.as_str() {
                "done" => "[x]",
                "active" => "[~]",
                "skipped" => "[-]",
                _ => "[ ]",
            };
            out.push_str(&format!("- {} {}. {}\n", mark, i + 1, s.text));
        }
        out.trim_end().to_string()
    }

    pub fn render_goal(&self) -> String {
        match self.load_goal() {
            None => "No goal set. Set one with /goal <text>.".to_string(),
            Some(g) => {
                let day: String = g.created_at.chars().take(10).collect();
                let mut out = format!(
                    "\u{1F3AF} **Goal** ({}) \u{2014} set {}\n\n{}",
                    g.status, day, g.text
                );
                if !g.log.is_empty() {
                    out.push_str("\n\nProgress:");
                    let tail: Vec<&GoalLogEntry> = g.log.iter().rev().take(8).collect();
                    for e in tail.iter().rev() {
                        let d: String = e.ts.chars().take(10).collect();
                        out.push_str(&format!("\n- {} \u{2014} {}", d, e.note));
                    }
                }
                out
            }
        }
    }

    pub fn render_plan(&self, session_id: &str) -> String {
        match self.load_plan(session_id) {
            None => "\u{1F4CB} No plan in this session. Create one with /plan <task>.".to_string(),
            Some(p) => {
                let mut out = format!(
                    "\u{1F4CB} **Plan** ({}) \u{2014} {}\n\n{}",
                    p.mode,
                    p.task,
                    Self::render_plan_checklist(&p)
                );
                if p.mode == "drafting" && !p.steps.is_empty() {
                    out.push_str("\n\nSay /plan go to execute it.");
                }
                out
            }
        }
    }

    fn goal_command(&self, rest: &str) -> String {
        let lower = rest.to_ascii_lowercase();
        if rest.is_empty() {
            return self.render_goal();
        }
        if lower == "done" {
            if let Some(mut g) = self.load_goal() {
                g.status = "done".to_string();
                g.updated_at = Utc::now().to_rfc3339();
                let text = g.text.clone();
                let _ = self.save_goal(&g);
                return format!("\u{1F3AF} Goal marked done: {text}");
            }
            return "No goal to mark done. Set one with /goal <text>.".to_string();
        }
        if lower == "clear" {
            let _ = std::fs::remove_file(self.goal_path());
            return "\u{1F3AF} Goal cleared.".to_string();
        }
        if lower.starts_with("log ") {
            let note = rest[4..].trim().to_string();
            if let Some(mut g) = self.load_goal() {
                g.log.push(GoalLogEntry {
                    ts: Utc::now().to_rfc3339(),
                    note: note.clone(),
                });
                g.updated_at = Utc::now().to_rfc3339();
                let _ = self.save_goal(&g);
                return format!("\u{1F3AF} Logged: {note}");
            }
            return "No goal to log against. Set one with /goal <text>.".to_string();
        }
        let now = Utc::now().to_rfc3339();
        let g = GoalState {
            text: rest.to_string(),
            status: "active".to_string(),
            created_at: now.clone(),
            updated_at: now,
            log: Vec::new(),
        };
        match self.save_goal(&g) {
            Ok(()) => format!(
                "\u{1F3AF} Goal set: {}\n\nIt stays in my context every turn until you close it with /goal done.",
                g.text
            ),
            Err(e) => format!("Could not save the goal: {e}"),
        }
    }

    fn plan_command(&self, session_id: &str, rest: &str) -> Option<String> {
        if rest.is_empty() {
            return Some(self.render_plan(session_id));
        }
        let lower = rest.to_ascii_lowercase();
        if lower == "clear" {
            self.clear_plan(session_id);
            return Some("\u{1F4CB} Plan cleared for this session.".to_string());
        }
        if lower == "go" {
            if let Some(mut p) = self.load_plan(session_id) {
                if p.steps.is_empty() {
                    return Some(
                        "\u{1F4CB} The plan has no steps yet. Give me a moment to draft them, then /plan go."
                            .to_string(),
                    );
                }
                p.mode = "executing".to_string();
                p.updated_at = Utc::now().to_rfc3339();
                let _ = self.save_plan(session_id, &p);
                return None;
            }
            return Some(
                "\u{1F4CB} No plan in this session. Create one with /plan <task>.".to_string(),
            );
        }
        if lower.starts_with("step ") {
            let bits: Vec<&str> = rest[5..].split_whitespace().collect();
            if bits.len() >= 2 {
                if let Ok(n) = bits[0].parse::<usize>() {
                    let status = bits[1].to_ascii_lowercase();
                    if let Some(mut p) = self.load_plan(session_id) {
                        if n >= 1
                            && n <= p.steps.len()
                            && ["pending", "active", "done", "skipped"].contains(&status.as_str())
                        {
                            p.steps[n - 1].status = status;
                            p.updated_at = Utc::now().to_rfc3339();
                            let _ = self.save_plan(session_id, &p);
                            return Some(self.render_plan(session_id));
                        }
                    }
                }
            }
            return Some("Usage: /plan step <number> <pending|active|done|skipped>".to_string());
        }
        let now = Utc::now().to_rfc3339();
        let p = PlanState {
            task: rest.to_string(),
            mode: "drafting".to_string(),
            steps: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        let _ = self.save_plan(session_id, &p);
        None
    }

    /// Handle /goal and /plan. Returns Some(reply) when the command is fully
    /// handled and the turn should short-circuit; None for non-commands and for
    /// mode-setting commands (/plan <task>, /plan go) that continue as a
    /// normal model turn with the new state injected.
    pub fn slash_command_pre(&self, session_id: &str, text: &str) -> Option<String> {
        let trimmed = text.trim();
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().unwrap_or("").trim().to_string();
        match cmd.as_str() {
            "/goal" => Some(self.goal_command(&rest)),
            "/plan" => self.plan_command(session_id, &rest),
            _ => None,
        }
    }

    async fn resolve_model_query(&self, query: &str) -> String {
        let q = query.trim();
        let ql = q.to_ascii_lowercase();
        let favs = self.favorite_models();
        let curated = self.list_models().await;

        // 1. Exact match in curated/favorites
        if let Some(m) = curated.iter().find(|m| m.id.eq_ignore_ascii_case(q)) {
            return m.id.clone();
        }
        // 2. Direct explicit provider route (accept as-is if contains '/')
        if ql.starts_with("nous/") || ql.starts_with("openrouter/") || ql.starts_with("gemini/") {
            return q.to_string();
        }
        // 3. Substring match in favorites first
        if let Some(f) = favs.iter().find(|f| f.to_ascii_lowercase().contains(&ql)) {
            return f.clone();
        }
        // 4. Substring match in curated models (id or note)
        let tokens: Vec<&str> = ql.split_whitespace().collect();
        if let Some(m) = curated.iter().find(|m| {
            let hay = format!(
                "{} {}",
                m.id.to_ascii_lowercase(),
                m.note.as_deref().unwrap_or("").to_ascii_lowercase()
            );
            tokens.iter().all(|t| hay.contains(t))
        }) {
            return m.id.clone();
        }
        // 5. Fallback to full live catalog search (all 400+ Nous Portal models)
        let catalog = self.list_catalog_models(Some(q)).await;
        if let Some(m) = catalog.first() {
            return m.id.clone();
        }
        q.to_string()
    }

    async fn model_command(&self, rest: &str) -> String {
        let trimmed = rest.trim();
        let active = self.active_model().await;
        let effort = self.active_thinking_level().await;
        let favs = self.favorite_models();

        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("status") {
            let models = self.list_models().await;
            let mut out = format!(
                "**Active Model:** `{active}`  ·  **Thinking Effort:** `{}`
",
                effort.as_str()
            );
            if !favs.is_empty() {
                out.push_str(
                    "
**★ Favorites:**
",
                );
                for f in &favs {
                    let mark = if f.eq_ignore_ascii_case(&active) {
                        " ●"
                    } else {
                        ""
                    };
                    out.push_str(&format!(
                        "- `{f}`{mark}
"
                    ));
                }
            }
            out.push_str(
                "
**Available Models:**
",
            );
            for m in models.iter().take(24) {
                let star = if favs.iter().any(|f| f.eq_ignore_ascii_case(&m.id)) {
                    "★ "
                } else {
                    ""
                };
                let mark = if m.id.eq_ignore_ascii_case(&active) {
                    " ●"
                } else {
                    ""
                };
                out.push_str(&format!(
                    "- {star}`{}`{mark}
",
                    m.id
                ));
            }
            out.push_str("
*Usage:* `/model <name> [off|low|medium|high|max]` · `/model fav <name>` · `/model unfav <name>` · `/model search <query>`");
            return out;
        }

        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
        let sub_rest = parts.next().unwrap_or("").trim();

        match sub.as_str() {
            "list" | "ls" => {
                let models = self.list_models().await;
                let mut out = format!(
                    "**Models ({}):**
",
                    models.len()
                );
                for m in &models {
                    let star = if favs.iter().any(|f| f.eq_ignore_ascii_case(&m.id)) {
                        "★ "
                    } else {
                        ""
                    };
                    let mark = if m.id.eq_ignore_ascii_case(&active) {
                        " ●"
                    } else {
                        ""
                    };
                    let note = m.note.as_deref().unwrap_or("");
                    out.push_str(&format!(
                        "- {star}`{}`{mark} — {note}
",
                        m.id
                    ));
                }
                return out;
            }
            "search" | "find" => {
                if sub_rest.is_empty() {
                    return "Usage: `/model search <query>` (searches all live Nous Portal & local models)".to_string();
                }
                let hits = self.list_catalog_models(Some(sub_rest)).await;
                if hits.is_empty() {
                    return format!("No models matched `{sub_rest}`.");
                }
                let mut out = format!(
                    "**Matches for `{sub_rest}` ({} shown):**
",
                    hits.len().min(25)
                );
                for m in hits.iter().take(25) {
                    out.push_str(&format!(
                        "- `{}` — {}
",
                        m.id,
                        m.note.as_deref().unwrap_or("")
                    ));
                }
                out.push_str(
                    "
Switch with `/model <id>` or star with `/model fav <id>`.",
                );
                return out;
            }
            "fav" | "star" | "favorite" => {
                let target_q = if sub_rest.is_empty() {
                    active.as_str()
                } else {
                    sub_rest
                };
                let resolved = self.resolve_model_query(target_q).await;
                match self.toggle_favorite_model(&resolved, Some(true)) {
                    Ok((_, list)) => {
                        return format!(
                            "★ Added `{resolved}` to **Favorites** ({} total).",
                            list.len()
                        );
                    }
                    Err(e) => return format!("Could not save favorite: {e}"),
                }
            }
            "unfav" | "unstar" | "rmfav" => {
                let target_q = if sub_rest.is_empty() {
                    active.as_str()
                } else {
                    sub_rest
                };
                let resolved = self.resolve_model_query(target_q).await;
                match self.toggle_favorite_model(&resolved, Some(false)) {
                    Ok((_, list)) => {
                        return format!(
                            "Removed `{resolved}` from Favorites ({} remaining).",
                            list.len()
                        );
                    }
                    Err(e) => return format!("Could not update favorites: {e}"),
                }
            }
            "favs" | "favorites" => {
                if favs.is_empty() {
                    return "No favorite models yet. Star one with `/model fav <name>` (or tap ★ in the Model Picker).".to_string();
                }
                let mut out = String::from(
                    "**★ Favorite Models:**
",
                );
                for f in &favs {
                    let mark = if f.eq_ignore_ascii_case(&active) {
                        " ●"
                    } else {
                        ""
                    };
                    out.push_str(&format!(
                        "- `{f}`{mark}
"
                    ));
                }
                return out;
            }
            _ => {}
        }

        // Check if trailing word is a thinking effort level (e.g. "/model opus max")
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        let (model_query, requested_effort) = if words.len() >= 2 {
            if let Some(lvl) = ThinkingLevel::parse_str(words[words.len() - 1]) {
                (words[..words.len() - 1].join(" "), Some(lvl))
            } else {
                (trimmed.to_string(), None)
            }
        } else {
            (trimmed.to_string(), None)
        };

        let resolved = self.resolve_model_query(&model_query).await;
        if let Err(err) = self.basalt.validate_model_route(&resolved) {
            return format!("Cannot switch to `{resolved}`: {err}");
        }

        let mut cfg = match ModestyConfig::load(Some(&self.config.config_file_path())) {
            Ok(cfg) => cfg,
            Err(err) => return format!("Cannot update config: {err:#}"),
        };
        self.set_model(&resolved).await;
        cfg.model = resolved.clone();
        if let Some(lvl) = requested_effort {
            self.set_thinking_level(lvl).await;
            cfg.thinking_level = lvl;
        } else {
            cfg.thinking_level = self.active_thinking_level().await;
        }
        let _ = cfg.save_to(&self.config.config_file_path());
        let final_effort = self.active_thinking_level().await;
        format!(
            "✓ Switched model to **`{resolved}`** · Thinking effort: **`{}`**",
            final_effort.as_str()
        )
    }

    async fn effort_command(&self, rest: &str) -> String {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            let cur = self.active_thinking_level().await;
            return format!(
                "**Thinking Effort:** `{}`
*Usage:* `/effort off|low|medium|high|max`",
                cur.as_str()
            );
        }
        let Some(level) = ThinkingLevel::parse_str(trimmed) else {
            return format!(
                "Invalid effort `{trimmed}`. Choose one of: `off`, `low`, `medium`, `high`, `max`."
            );
        };
        let mut cfg = match ModestyConfig::load(Some(&self.config.config_file_path())) {
            Ok(cfg) => cfg,
            Err(err) => return format!("Cannot update config: {err:#}"),
        };
        self.set_thinking_level(level).await;
        cfg.model = self.active_model().await;
        cfg.thinking_level = level;
        let _ = cfg.save_to(&self.config.config_file_path());
        format!(
            "✓ Thinking effort set to **`{}`** (Active model: `{}`)",
            level.as_str(),
            cfg.model
        )
    }

    async fn harness_command(&self, rest: &str) -> String {
        let trimmed = rest.trim();
        let active_model = self.active_model().await;
        let profile = self.basalt.model_profile(&active_model);
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("status") {
            let cur = self.active_harness_mode().await;
            let effective = if cur.is_minimal_for(&profile) {
                "minimal (Freehand)"
            } else {
                "standard"
            };
            return format!(
                "**Harness Mode:** `{}` (effective for `{active_model}`: `{effective}`)\n\
                 **Resource Meter:** `{}`\n\
                 *Usage:* `/harness standard|minimal|auto` (`auto` uses minimal on frontier cloud models and standard on local/TIR models)",
                cur.as_str(),
                if self.config.resource_meter_enabled { "on" } else { "off" }
            );
        }
        let Some(mode) = HarnessMode::parse_str(trimmed) else {
            return format!(
                "Invalid harness mode `{trimmed}`. Choose one of: `standard`, `minimal` (or `freehand`), `auto`."
            );
        };
        let mut cfg = match ModestyConfig::load(Some(&self.config.config_file_path())) {
            Ok(cfg) => cfg,
            Err(err) => return format!("Cannot update config: {err:#}"),
        };
        self.set_harness_mode(mode).await;
        cfg.harness_mode = mode;
        cfg.model = active_model.clone();
        cfg.thinking_level = self.active_thinking_level().await;
        let _ = cfg.save_to(&self.config.config_file_path());
        let effective = if mode.is_minimal_for(&profile) {
            "minimal (Freehand)"
        } else {
            "standard"
        };
        format!(
            "✓ Harness mode set to **`{}`** (effective for `{active_model}`: `{effective}`)",
            mode.as_str()
        )
    }

    async fn sense_command(&self, session_id: &str, rest: &str) -> String {
        let trimmed = rest.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        let first = parts.first().copied().unwrap_or("").to_ascii_lowercase();
        let second = parts.get(1).copied().unwrap_or("").to_ascii_lowercase();

        if first == "chrono" || first == "clock" {
            let mut c = self.senses.chrono_config();
            match second.as_str() {
                "on" | "enable" | "true" => {
                    c.enabled = true;
                }
                "off" | "disable" | "false" => {
                    c.enabled = false;
                }
                "clock" => {
                    c.enabled = true;
                    c.clock = true;
                }
                "gap" | "gap-only" => {
                    c.enabled = true;
                    c.clock = false;
                }
                "" => {
                    return format!(
                        "**Chronoception:** `{}` (mode: `{}`, gap notice: `{}s`, prefix-pinned: `{}`)\n\
                         *Usage:* `/sense chrono on|off|clock|gap`",
                        if c.enabled { "on" } else { "off" },
                        if c.clock { "per-turn clock" } else { "gap-only" },
                        c.gap_report_seconds,
                        c.pin_in_prefix
                    );
                }
                other => {
                    return format!(
                        "Unknown chronoception setting `{other}`. Use: `/sense chrono on|off|clock|gap`"
                    );
                }
            }
            self.senses.set_chrono_config(c.clone());
            if let Ok(mut cfg) = ModestyConfig::load(Some(&self.config.config_file_path())) {
                cfg.chronoception = c.clone();
                let _ = cfg.save_to(&self.config.config_file_path());
            }
            return format!(
                "✓ Chronoception updated: enabled=`{}`, clock=`{}`",
                c.enabled, c.clock
            );
        }

        if first == "proprio" || first == "heartbeat" {
            let mut p = self.senses.proprio_config();
            match second.as_str() {
                "on" | "enable" | "true" => {
                    p.enabled = true;
                }
                "off" | "disable" | "false" => {
                    p.enabled = false;
                }
                "delta" => {
                    p.enabled = true;
                    p.heartbeat = crate::senses::HeartbeatMode::Delta;
                }
                "always" => {
                    p.enabled = true;
                    p.heartbeat = crate::senses::HeartbeatMode::Always;
                }
                "quiet" => {
                    p.heartbeat = crate::senses::HeartbeatMode::Off;
                }
                "" => {
                    return format!(
                        "**Proprioception:** `{}` (heartbeat: `{}`, hardware: `{}`, firewall: `{}`)\n\
                         *Usage:* `/sense proprio on|off|delta|always|quiet`",
                        if p.enabled { "on" } else { "off" },
                        p.heartbeat.as_str(),
                        p.hardware,
                        p.firewall_enabled
                    );
                }
                other => {
                    return format!(
                        "Unknown proprioception setting `{other}`. Use: `/sense proprio on|off|delta|always|quiet`"
                    );
                }
            }
            self.senses.set_proprio_config(p.clone());
            if let Ok(mut cfg) = ModestyConfig::load(Some(&self.config.config_file_path())) {
                cfg.proprioception = p.clone();
                let _ = cfg.save_to(&self.config.config_file_path());
            }
            return format!(
                "✓ Proprioception updated: enabled=`{}`, heartbeat=`{}`",
                p.enabled,
                p.heartbeat.as_str()
            );
        }

        if first == "firewall" {
            let mut p = self.senses.proprio_config();
            match second.as_str() {
                "on" | "enable" | "true" => p.firewall_enabled = true,
                "off" | "disable" | "false" => p.firewall_enabled = false,
                "" => {
                    return format!(
                        "**Proprioception Honesty Firewall:** `{}`\n*Usage:* `/sense firewall on|off`",
                        if p.firewall_enabled { "on" } else { "off" }
                    );
                }
                other => {
                    return format!(
                        "Unknown firewall setting `{other}`. Use: `/sense firewall on|off`"
                    );
                }
            }
            self.senses.set_proprio_config(p.clone());
            if let Ok(mut cfg) = ModestyConfig::load(Some(&self.config.config_file_path())) {
                cfg.proprioception = p.clone();
                let _ = cfg.save_to(&self.config.config_file_path());
            }
            return format!(
                "✓ Proprioception honesty firewall set to `{}`",
                if p.firewall_enabled { "on" } else { "off" }
            );
        }

        let full = first == "full";
        let c = self.senses.chrono_config();
        let p = self.senses.proprio_config();
        let scope_name = self.active_scope_name(Some(session_id)).await;
        let snap = self
            .live_body_snapshot(Some(session_id), scope_name.as_deref())
            .await;
        let ctx_tokens = self
            .sessions
            .get_messages(session_id)
            .await
            .map(|msgs| crate::history::estimate_messages_tokens(&msgs))
            .unwrap_or(0);
        let report =
            crate::senses::proprioception::render_body_state(&snap, ctx_tokens, &p, full);
        format!(
            "**Senses:** chronoception=`{}` ({}) · proprioception=`{}` (heartbeat=`{}`, firewall=`{}`)\n\n```text\n{report}\n```\n*Usage:* `/sense [full]` · `/sense chrono on|off|clock|gap` · `/sense proprio on|off|delta|always|quiet` · `/sense firewall on|off`",
            if c.enabled { "on" } else { "off" },
            if c.clock { "clock" } else { "gap-only" },
            if p.enabled { "on" } else { "off" },
            p.heartbeat.as_str(),
            if p.firewall_enabled { "on" } else { "off" },
        )
    }

    pub async fn slash_command_pre_async(&self, session_id: &str, text: &str) -> Option<String> {
        if let Some(r) = self.slash_command_pre(session_id, text) {
            return Some(r);
        }
        let trimmed = text.trim();
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().unwrap_or("").trim();
        match cmd.as_str() {
            "/model" | "/models" | "/m" => Some(self.model_command(rest).await),
            "/effort" | "/think" | "/thinking" => Some(self.effort_command(rest).await),
            "/harness" | "/freehand" => Some(self.harness_command(rest).await),
            "/sense" | "/senses" | "/body" | "/clock" => {
                Some(self.sense_command(session_id, rest).await)
            }
            _ => None,
        }
    }
}
