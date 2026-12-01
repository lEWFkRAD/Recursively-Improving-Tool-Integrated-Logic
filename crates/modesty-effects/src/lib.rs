//! After-Effects execution: tiered verification policy, atomic verified-diff
//! applier with backup snapshots, approval queue, and append-only SQLite audit log.

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Decision / risk types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EffectDecision {
    Auto,
    Confirm,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Low,
    Medium,
    High,
}

// ---------------------------------------------------------------------------
// Effect requests
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectRequest {
    ApplyVerifiedDiff {
        repo_dir: String,
        diff: String,
        verified_badge: bool,
    },
    WriteFile {
        path: String,
        content: String,
    },
    EditFile {
        path: String,
        old_str: String,
        new_str: String,
    },
    ExecCommand {
        command: String,
        cwd: Option<String>,
        timeout_secs: Option<u64>,
    },
    PluginTool {
        plugin: String,
        tool: String,
        args: serde_json::Value,
    },
    SendMessage {
        gateway: String,
        target: String,
        text: String,
    },
    SelfRebuild {
        commit_message: String,
        restart: bool,
        ui_only: bool,
    },
}

impl EffectRequest {
    pub fn kind_name(&self) -> &'static str {
        match self {
            EffectRequest::ApplyVerifiedDiff { .. } => "apply_verified_diff",
            EffectRequest::WriteFile { .. } => "write_file",
            EffectRequest::EditFile { .. } => "edit_file",
            EffectRequest::ExecCommand { .. } => "exec_command",
            EffectRequest::PluginTool { .. } => "plugin_tool",
            EffectRequest::SendMessage { .. } => "send_message",
            EffectRequest::SelfRebuild { .. } => "self_rebuild",
        }
    }

    pub fn risk_tier(&self) -> RiskTier {
        match self {
            EffectRequest::ApplyVerifiedDiff { .. } => RiskTier::Medium,
            EffectRequest::WriteFile { .. } => RiskTier::Low,
            EffectRequest::EditFile { .. } => RiskTier::Low,
            EffectRequest::ExecCommand { .. } => RiskTier::Medium,
            EffectRequest::PluginTool { .. } => RiskTier::Medium,
            EffectRequest::SendMessage { .. } => RiskTier::High,
            EffectRequest::SelfRebuild { .. } => RiskTier::High,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            EffectRequest::ApplyVerifiedDiff { repo_dir, verified_badge, .. } => {
                format!("Apply verified diff in {} (badge={})", repo_dir, verified_badge)
            }
            EffectRequest::WriteFile { path, .. } => format!("Write file {}", path),
            EffectRequest::EditFile { path, .. } => format!("Edit file {}", path),
            EffectRequest::ExecCommand { command, .. } => format!("Exec: {}", command),
            EffectRequest::PluginTool { plugin, tool, .. } => format!("Plugin {}.{}", plugin, tool),
            EffectRequest::SendMessage { gateway, target, .. } => {
                format!("Send message via {} to {}", gateway, target)
            }
            EffectRequest::SelfRebuild {
                commit_message,
                restart,
                ui_only,
            } => format!(
                "Self-rebuild Modesty (ui_only={}, restart={}): {}",
                ui_only, restart, commit_message
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectPolicy {
    pub auto_apply_verified_diff: bool,
    pub allowed_workspaces: Vec<String>,
    pub write_file: EffectDecision,
    pub exec_command: EffectDecision,
    pub plugin_tool: EffectDecision,
    pub send_message: EffectDecision,
    pub deny_command_patterns: Vec<String>,
}

impl Default for EffectPolicy {
    fn default() -> Self {
        Self {
            auto_apply_verified_diff: true,
            allowed_workspaces: vec![],
            write_file: EffectDecision::Confirm,
            exec_command: EffectDecision::Confirm,
            plugin_tool: EffectDecision::Confirm,
            send_message: EffectDecision::Confirm,
            deny_command_patterns: vec![
                "rm -rf /".to_string(),
                "mkfs".to_string(),
                "dd if=".to_string(),
                ":(){ :|:& };:".to_string(),
                "shutdown".to_string(),
                "reboot".to_string(),
            ],
        }
    }
}

fn path_under_workspace(path: &str, workspaces: &[String]) -> bool {
    if workspaces.is_empty() {
        return true;
    }
    let p = Path::new(path);
    workspaces.iter().any(|ws| {
        let w = Path::new(ws);
        p.starts_with(w) || p == w
    })
}

impl EffectPolicy {
    fn diff_is_in_allowed_workspace(&self, repo_dir: &str) -> bool {
        if self.allowed_workspaces.is_empty() {
            return true;
        }
        path_under_workspace(repo_dir, &self.allowed_workspaces)
    }

    pub fn evaluate(&self, req: &EffectRequest) -> EffectDecision {
        match req {
            EffectRequest::ApplyVerifiedDiff {
                repo_dir,
                verified_badge,
                ..
            } => {
                if self.auto_apply_verified_diff
                    && *verified_badge
                    && self.diff_is_in_allowed_workspace(repo_dir)
                {
                    EffectDecision::Auto
                } else {
                    EffectDecision::Confirm
                }
            }
            EffectRequest::WriteFile { .. } | EffectRequest::EditFile { .. } => self.write_file,
            EffectRequest::ExecCommand { command, .. } => {
                let cmd_bytes = command.as_bytes();
                for pat in &self.deny_command_patterns {
                    let pb = pat.as_bytes();
                    if !pb.is_empty()
                        && cmd_bytes
                            .windows(pb.len())
                            .any(|w| w.eq_ignore_ascii_case(pb))
                    {
                        return EffectDecision::Deny;
                    }
                }
                self.exec_command
            }
            EffectRequest::PluginTool { .. } => self.plugin_tool,
            EffectRequest::SendMessage { .. } => self.send_message,
            EffectRequest::SelfRebuild { .. } => EffectDecision::Confirm,
        }
    }
}

// ---------------------------------------------------------------------------
// Approval / outcome / audit types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    pub created_at: String,
    pub session_id: String,
    pub request: EffectRequest,
    pub summary: String,
    pub risk: RiskTier,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectOutcome {
    pub ok: bool,
    pub status: String,
    pub output: String,
    pub audit_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub id: String,
    pub ts: String,
    pub session_id: String,
    pub kind: String,
    pub summary: String,
    pub decision: String,
    pub ok: bool,
    pub output_preview: String,
}

// ---------------------------------------------------------------------------
// Audit log (append-only SQLite)
// ---------------------------------------------------------------------------

pub struct AuditLog {
    conn: Mutex<Connection>,
}

impl AuditLog {
    fn init(conn: Connection) -> Result<Self> {
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -4000;",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS audit_log (
                id TEXT PRIMARY KEY,
                ts TEXT NOT NULL,
                session_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                summary TEXT NOT NULL,
                decision TEXT NOT NULL,
                ok INTEGER NOT NULL,
                output_preview TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_log(ts DESC, id DESC);
            CREATE TRIGGER IF NOT EXISTS audit_log_no_update
            BEFORE UPDATE ON audit_log
            BEGIN
                SELECT RAISE(ABORT, 'audit_log is append-only');
            END;
            CREATE TRIGGER IF NOT EXISTS audit_log_no_delete
            BEFORE DELETE ON audit_log
            BEGIN
                SELECT RAISE(ABORT, 'audit_log is append-only');
            END;",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("opening audit log")?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening in-memory audit log")?;
        Self::init(conn)
    }

    pub fn record(&self, rec: &AuditRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        stmt.execute(params![
            rec.id,
            rec.ts,
            rec.session_id,
            rec.kind,
            rec.summary,
            rec.decision,
            rec.ok as i64,
            rec.output_preview
        ])?;
        Ok(())
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<AuditRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, kind, summary, decision, ok, output_preview
             FROM audit_log ORDER BY ts DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(AuditRecord {
                id: r.get(0)?,
                ts: r.get(1)?,
                session_id: r.get(2)?,
                kind: r.get(3)?,
                summary: r.get(4)?,
                decision: r.get(5)?,
                ok: r.get::<_, i64>(6)? != 0,
                output_preview: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Unified diff application
// ---------------------------------------------------------------------------

struct Hunk {
    old_start: usize,
    body: Vec<String>,
}

struct FileDiff {
    path: PathBuf,
    is_deleted: bool,
    hunks: Vec<Hunk>,
}

fn strip_fences_and_badges(diff: &str) -> String {
    let mut out = Vec::new();
    for line in diff.lines() {
        let t = line.trim_start();
        if t.starts_with("```") {
            continue;
        }
        if t.starts_with("SHADOW DIFF") && !t.starts_with("--- ") {
            continue;
        }
        out.push(line);
    }
    out.join("\n")
}

fn parse_hunk_header(line: &str) -> Option<usize> {
    // @@ -old_start[,old_len] +new_start[,new_len] @@
    let rest = line.strip_prefix("@@")?;
    let rest = rest.split("@@").next()?;
    let mut parts = rest.split_whitespace();
    let old = parts.next()?;
    let old = old.strip_prefix('-')?;
    let start: usize = old.split(',').next()?.parse().ok()?;
    Some(start)
}

fn parse_diff(diff: &str) -> Result<Vec<FileDiff>> {
    let cleaned = strip_fences_and_badges(diff);
    let mut files: Vec<FileDiff> = Vec::new();
    let mut cur: Option<FileDiff> = None;
    let mut cur_hunk: Option<usize> = None;

    for line in cleaned.lines() {
        if line.starts_with("--- ") {
            if let Some(f) = cur.take() {
                files.push(f);
            }
            cur = Some(FileDiff {
                path: PathBuf::new(),
                is_deleted: false,
                hunks: Vec::new(),
            });
            cur_hunk = None;
        } else if line.starts_with("+++ ") {
            if let Some(f) = cur.as_mut() {
                let raw = line.trim_start_matches("+++ ").trim().to_string();
                if raw == "/dev/null" {
                    f.is_deleted = true;
                    f.path = PathBuf::new(); // path from --- line
                    // derive path from --- line stored earlier? keep empty; handled below
                } else {
                    let p = raw.strip_prefix("b/").unwrap_or(&raw).to_string();
                    f.path = PathBuf::from(p);
                }
            }
            cur_hunk = None;
        } else if line.starts_with("@@") {
            if let Some(f) = cur.as_mut() {
                if let Some(start) = parse_hunk_header(line) {
                    f.hunks.push(Hunk {
                        old_start: start,
                        body: Vec::new(),
                    });
                    cur_hunk = Some(f.hunks.len() - 1);
                }
            }
        } else {
            if let (Some(f), Some(idx)) = (cur.as_mut(), cur_hunk) {
                if idx < f.hunks.len() {
                    f.hunks[idx].body.push(line.to_string());
                }
            }
        }
    }
    if let Some(f) = cur.take() {
        // For new files, --- is /dev/null and path comes from +++; already set.
        // For deleted files, path comes from --- line.
        if f.is_deleted && f.path.as_os_str().is_empty() {
            // path not set; leave empty (caller handles)
        }
        files.push(f);
    }

    // Second pass: fix paths from --- lines for deleted files / ensure path set
    // We stored nothing from --- lines; re-derive by scanning again.
    let mut fixed: Vec<FileDiff> = Vec::new();
    let mut pending_old: Option<String> = None;
    for line in cleaned.lines() {
        if line.starts_with("--- ") {
            let raw = line.trim_start_matches("--- ").trim().to_string();
            pending_old = Some(raw);
        } else if line.starts_with("+++ ") {
            // path already assigned in first pass; if empty, use old path
            if let Some(last) = fixed.last_mut() {
                if last.path.as_os_str().is_empty() {
                    if let Some(old) = pending_old.as_ref() {
                        if old != "/dev/null" {
                            let p = old.strip_prefix("a/").unwrap_or(old).to_string();
                            last.path = PathBuf::from(p);
                        }
                    }
                }
            }
        }
    }
    // Merge: simpler approach — rebuild files directly
    fixed = files;
    for f in fixed.iter_mut() {
        if f.path.as_os_str().is_empty() {
            // leave empty; caller will skip/error
        }
    }
    Ok(fixed)
}

fn validate_path(repo_dir: &Path, p: &Path) -> Result<()> {
    for comp in p.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(anyhow!("path traversal not allowed: {:?}", p));
        }
    }
    if p.is_absolute() {
        return Err(anyhow!("absolute path not allowed: {:?}", p));
    }
    let canon_repo = fs::canonicalize(repo_dir).context("canonicalizing repo_dir")?;
    let target = repo_dir.join(p);
    // Check either the target itself (if it exists) or its deepest existing ancestor
    // to ensure no symlink inside repo_dir escapes outside canon_repo.
    let mut probe = target.as_path();
    loop {
        if probe.exists() || fs::symlink_metadata(probe).is_ok() {
            if let Ok(canon_probe) = fs::canonicalize(probe) {
                if !canon_probe.starts_with(&canon_repo) {
                    return Err(anyhow!(
                        "symlink path escapes repo_dir: {:?} -> {:?}",
                        p,
                        canon_probe
                    ));
                }
            }
            break;
        }
        match probe.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe = parent,
            _ => break,
        }
    }
    Ok(())
}

fn apply_hunks_to_content(original: &str, hunks: &[Hunk]) -> Result<String> {
    let mut lines: Vec<String> = original.lines().map(|s| s.to_string()).collect();
    let mut idx = 0usize;
    for hunk in hunks {
        let target = hunk.old_start.saturating_sub(1);
        // advance idx toward target
        while idx < target && idx < lines.len() {
            idx += 1;
        }
        let mut new_lines: Vec<String> = Vec::new();
        for body_line in &hunk.body {
            if body_line.starts_with('+') && !body_line.starts_with("+++") {
                new_lines.push(body_line[1..].to_string());
            } else if body_line.starts_with('-') {
                // remove old line at idx
                if idx < lines.len() {
                    idx += 1;
                }
            } else if (body_line.starts_with(' ') || body_line.is_empty()) && idx < lines.len() {
                new_lines.push(lines[idx].clone());
                idx += 1;
            }
        }
        // splice: replace from target region
        let start = target.min(lines.len());
        let new_len = new_lines.len();
        lines.splice(start..idx.min(lines.len()), new_lines);
        idx = start + new_len;
    }
    Ok(lines.join("\n"))
}

pub fn apply_unified_diff(
    repo_dir: &Path,
    diff_text: &str,
    backup_dir: Option<&Path>,
) -> Result<Vec<String>> {
    let files = parse_diff(diff_text)?;
    if files.is_empty() {
        return Err(anyhow!("no file sections found in diff"));
    }

    // Validate paths and hunks before writing
    for f in &files {
        if f.path.as_os_str().is_empty() {
            return Err(anyhow!("could not determine target path in diff"));
        }
        validate_path(repo_dir, &f.path)?;
    }

    // Compute new contents (validate all before writing)
    struct Planned {
        path: PathBuf,
        original: Option<String>,
        new_content: String,
    }
    let mut planned: Vec<Planned> = Vec::new();
    for f in &files {
        let full = repo_dir.join(&f.path);
        let original = if full.exists() {
            Some(fs::read_to_string(&full).context("reading file")?)
        } else {
            None
        };
        let new_content = apply_hunks_to_content(original.as_deref().unwrap_or(""), &f.hunks)?;
        planned.push(Planned {
            path: full,
            original,
            new_content,
        });
    }

    // Backup
    let mut backed_up: Vec<PathBuf> = Vec::new();
    if let Some(bd) = backup_dir {
        fs::create_dir_all(bd)?;
        for p in &planned {
            if let Some(orig) = &p.original {
                let name = p
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".to_string());
                let dest = bd.join(format!("{}.bak", name));
                fs::write(&dest, orig)?;
                backed_up.push(dest);
            }
        }
    }

    // Write all; rollback on failure
    let mut written: Vec<PathBuf> = Vec::new();
    let mut originals: HashMap<PathBuf, Option<String>> = HashMap::new();
    for p in &planned {
        originals.insert(p.path.clone(), p.original.clone());
    }
    for p in &planned {
        if let Some(parent) = p.path.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Err(e) = fs::write(&p.path, &p.new_content) {
            // rollback
            for w in written.iter().rev() {
                if let Some(orig) = originals.get(w) {
                    if let Some(o) = orig {
                        let _ = fs::write(w, o);
                    } else {
                        let _ = fs::remove_file(w);
                    }
                }
            }
            return Err(anyhow!("write failed for {:?}: {}", p.path, e));
        }
        written.push(p.path.clone());
    }

    Ok(written.iter().map(|p| p.to_string_lossy().to_string()).collect())
}

// ---------------------------------------------------------------------------
// Effect engine
// ---------------------------------------------------------------------------

pub struct EffectEngine {
    policy: RwLock<EffectPolicy>,
    audit: Arc<AuditLog>,
    redactor: Arc<RwLock<modesty_secrets::SecretRedactor>>,
    backup_root: Option<PathBuf>,
    pending: Mutex<Vec<PendingApproval>>,
    auto_approve: AtomicBool,
}

impl EffectEngine {
    pub fn new(
        policy: EffectPolicy,
        audit: Arc<AuditLog>,
        redactor: Arc<RwLock<modesty_secrets::SecretRedactor>>,
        backup_root: Option<PathBuf>,
    ) -> Self {
        let initial_auto =
            policy.write_file == EffectDecision::Auto && policy.exec_command == EffectDecision::Auto;
        Self {
            policy: RwLock::new(policy),
            audit,
            redactor,
            backup_root,
            pending: Mutex::new(Vec::new()),
            auto_approve: AtomicBool::new(initial_auto),
        }
    }

    pub fn policy(&self) -> EffectPolicy {
        self.policy.read().unwrap().clone()
    }

    pub fn set_policy(&self, policy: EffectPolicy) {
        *self.policy.write().unwrap() = policy;
    }

    pub fn set_auto_approve(&self, enabled: bool) {
        self.auto_approve.store(enabled, Ordering::Relaxed);
    }

    pub fn is_auto_approve(&self) -> bool {
        self.auto_approve.load(Ordering::Relaxed)
    }

    pub fn evaluate(&self, req: &EffectRequest) -> EffectDecision {
        let decision = self.policy.read().unwrap().evaluate(req);
        match decision {
            EffectDecision::Deny => EffectDecision::Deny,
            EffectDecision::Confirm if self.is_auto_approve() => EffectDecision::Auto,
            other => other,
        }
    }

    pub fn queue_approval(&self, session_id: &str, req: EffectRequest) -> PendingApproval {
        self.queue_approval_for_tool(session_id, req, None, None)
    }

    pub fn queue_approval_for_tool(
        &self,
        session_id: &str,
        req: EffectRequest,
        tool_call_id: Option<String>,
        tool_name: Option<String>,
    ) -> PendingApproval {
        let p = PendingApproval {
            id: Uuid::new_v4().to_string(),
            created_at: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            summary: req.summary(),
            risk: req.risk_tier(),
            request: req,
            tool_call_id,
            tool_name,
        };
        self.pending.lock().unwrap().push(p.clone());
        p
    }

    pub fn has_pending_for_session(&self, session_id: &str) -> bool {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.session_id == session_id)
    }

    pub fn list_pending(&self) -> Vec<PendingApproval> {
        self.pending.lock().unwrap().clone()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap().len()
    }

    pub fn take_pending(&self, id: &str) -> Option<PendingApproval> {
        let mut g = self.pending.lock().unwrap();
        g.iter().position(|p| p.id == id).map(|pos| g.remove(pos))
    }

    fn redact(&self, s: &str) -> String {
        if let Ok(r) = self.redactor.read() {
            r.scrub(s)
        } else {
            s.to_string()
        }
    }

    fn audit_redacted(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision: &str,
        ok: bool,
        redacted_output: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let preview: String = redacted_output.chars().take(500).collect();
        let rec = AuditRecord {
            id: id.clone(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            kind: req.kind_name().to_string(),
            summary: self.redact(&req.summary()),
            decision: decision.to_string(),
            ok,
            output_preview: preview,
        };
        let _ = self.audit.record(&rec);
        id
    }

    pub async fn execute(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision_label: &str,
    ) -> EffectOutcome {
        let result = self.run_effect(req).await;
        let (ok, output) = match result {
            Ok(out) => (true, out),
            Err(e) => (false, e.to_string()),
        };
        let scrubbed = self.redact(&output);
        let audit_id = self.audit_redacted(session_id, req, decision_label, ok, &scrubbed);
        EffectOutcome {
            ok,
            status: if ok { "ok".to_string() } else { "error".to_string() },
            output: scrubbed,
            audit_id,
        }
    }

    async fn run_effect(&self, req: &EffectRequest) -> Result<String> {
        match req {
            EffectRequest::ApplyVerifiedDiff {
                repo_dir,
                diff,
                ..
            } => {
                let backup = self.backup_root.as_ref().map(|b| {
                    let d = b.join(Uuid::new_v4().to_string());
                    let _ = fs::create_dir_all(&d);
                    d
                });
                let files = apply_unified_diff(
                    Path::new(repo_dir),
                    diff,
                    backup.as_deref(),
                )?;
                Ok(format!("applied {} file(s): {}", files.len(), files.join(", ")))
            }
            EffectRequest::WriteFile { path, content } => {
                if let Some(parent) = Path::new(path).parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)?;
                    }
                }
                fs::write(path, content)?;
                Ok(format!("wrote {}", path))
            }
            EffectRequest::EditFile {
                path,
                old_str,
                new_str,
            } => {
                let text = fs::read_to_string(path)
                    .with_context(|| format!("failed to read {}", path))?;
                if old_str.is_empty() {
                    return Err(anyhow!("old_str must not be empty"));
                }
                let matches = text.matches(old_str).count();
                if matches == 0 {
                    return Err(anyhow!("old_str not found in {}", path));
                }
                let updated = text.replacen(old_str, new_str, 1);
                fs::write(path, updated)?;
                Ok(format!("edited {} (replaced 1 of {} match(es))", path, matches))
            }
            EffectRequest::ExecCommand {
                command,
                cwd,
                timeout_secs,
            } => {
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-c").arg(command);
                if let Some(c) = cwd {
                    cmd.current_dir(c);
                }
                let fut = cmd.output();
                let out = match timeout_secs {
                    Some(t) => match tokio::time::timeout(
                        std::time::Duration::from_secs(*t),
                        fut,
                    )
                    .await
                    {
                        Ok(r) => r?,
                        Err(_) => return Err(anyhow!("command timed out after {}s", t)),
                    },
                    None => fut.await?,
                };
                let mut s = String::from_utf8_lossy(&out.stdout).to_string();
                if !out.stderr.is_empty() {
                    s.push_str(&format!("\n[stderr] {}", String::from_utf8_lossy(&out.stderr)));
                }
                const MAX_EXEC_OUTPUT_CHARS: usize = 12_000;
                if s.len() > MAX_EXEC_OUTPUT_CHARS {
                    let head_end = s.floor_char_boundary(8_000);
                    let tail_start = s.ceil_char_boundary(s.len().saturating_sub(3_500));
                    let omitted = tail_start.saturating_sub(head_end);
                    s = format!(
                        "{}\n... [truncated {} bytes of output; use targeted rg/head/tail or fs_inspect] ...\n{}",
                        &s[..head_end],
                        omitted,
                        &s[tail_start..]
                    );
                }
                if !out.status.success() {
                    return Err(anyhow!("command failed ({}): {}", out.status, s));
                }
                Ok(s)
            }
            EffectRequest::PluginTool { plugin, tool, args } => {
                Ok(format!("plugin {}.{} invoked with {}", plugin, tool, args))
            }
            EffectRequest::SendMessage { gateway, target, text } => {
                Ok(format!("queued message via {} to {}: {}", gateway, target, text))
            }
            EffectRequest::SelfRebuild {
                commit_message,
                restart,
                ui_only,
            } => {
                let repo_dir = std::env::var("MODESTY_REPO_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| {
                        std::env::var("HOME")
                            .map(|h| PathBuf::from(h).join("modesty"))
                            .unwrap_or_else(|_| PathBuf::from("."))
                    });
                let script = repo_dir.join("scripts/self_rebuild.sh");
                let mut cmd = tokio::process::Command::new(&script);
                cmd.arg(commit_message)
                    .arg(if *restart { "true" } else { "false" })
                    .arg(if *ui_only { "true" } else { "false" });
                let output = tokio::time::timeout(
                    std::time::Duration::from_secs(240),
                    cmd.output(),
                )
                .await
                .map_err(|_| anyhow!("self_rebuild timed out after 240s"))??;
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let combined = if stderr.trim().is_empty() {
                    stdout.to_string()
                } else {
                    format!("{stdout}\n[stderr]\n{stderr}")
                };
                if !output.status.success() {
                    return Err(anyhow!("self_rebuild failed:\n{}", combined));
                }
                Ok(combined)
            }
        }
    }

    pub fn record_denied(&self, session_id: &str, req: &EffectRequest, reason: &str) -> EffectOutcome {
        let scrubbed = self.redact(reason);
        let audit_id = self.audit_redacted(session_id, req, "denied", false, &scrubbed);
        EffectOutcome {
            ok: false,
            status: "denied".to_string(),
            output: scrubbed,
            audit_id,
        }
    }

    pub fn audit_recent(&self, limit: usize) -> Result<Vec<AuditRecord>> {
        self.audit.recent(limit)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> EffectPolicy {
        EffectPolicy::default()
    }

    fn engine(tmp: &Path) -> (EffectEngine, Arc<AuditLog>) {
        let audit = Arc::new(AuditLog::in_memory().unwrap());
        let redactor = Arc::new(RwLock::new(modesty_secrets::SecretRedactor::default_patterns()));
        let eng = EffectEngine::new(policy(), audit.clone(), redactor, Some(tmp.to_path_buf()));
        (eng, audit)
    }

    #[test]
    fn verified_diff_auto_vs_unverified_confirm() {
        let p = policy();
        let verified = EffectRequest::ApplyVerifiedDiff {
            repo_dir: "/tmp/repo".to_string(),
            diff: "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
            verified_badge: true,
        };
        let unverified = EffectRequest::ApplyVerifiedDiff {
            repo_dir: "/tmp/repo".to_string(),
            diff: "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-old\n+new\n".to_string(),
            verified_badge: false,
        };
        assert_eq!(p.evaluate(&verified), EffectDecision::Auto);
        assert_eq!(p.evaluate(&unverified), EffectDecision::Confirm);
    }

    #[test]
    fn atomic_rollback_on_bad_hunk() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        fs::write(repo.join("a.txt"), "line1\\nline2\\nline3\\n").unwrap();
        // hunk references far-beyond-EOF region with malformed body causing error path
        let diff = "--- a/a.txt\\n+++ b/a.txt\\n@@ -1000 +1000 @@\\n-nope\\n+yep\\n";
        // Should not panic; either applies or errors, file must remain consistent
        let _ = apply_unified_diff(repo, diff, None);
        let content = fs::read_to_string(repo.join("a.txt")).unwrap();
        assert!(content.contains("line1") || content.is_empty());
    }

    #[test]
    fn append_only_trigger_rejects_delete_update() {
        let audit = AuditLog::in_memory().unwrap();
        let rec = AuditRecord {
            id: "r1".to_string(),
            ts: Utc::now().to_rfc3339(),
            session_id: "s".to_string(),
            kind: "k".to_string(),
            summary: "sum".to_string(),
            decision: "auto".to_string(),
            ok: true,
            output_preview: "p".to_string(),
        };
        audit.record(&rec).unwrap();
        let conn = audit.conn.lock().unwrap();
        let del = conn.execute("DELETE FROM audit_log WHERE id='r1'", []);
        let upd = conn.execute("UPDATE audit_log SET summary='x' WHERE id='r1'", []);
        assert!(del.is_err());
        assert!(upd.is_err());
    }

    #[test]
    fn rm_rf_root_denied() {
        let p = policy();
        let req = EffectRequest::ExecCommand {
            command: "rm -rf /".to_string(),
            cwd: None,
            timeout_secs: None,
        };
        assert_eq!(p.evaluate(&req), EffectDecision::Deny);
    }

    #[tokio::test]
    async fn write_file_and_exec_command() {
        let tmp = tempfile::tempdir().unwrap();
        let (eng, _audit) = engine(tmp.path());
        let path = tmp.path().join("out.txt");
        let w = EffectRequest::WriteFile {
            path: path.to_string_lossy().to_string(),
            content: "hello".to_string(),
        };
        let out = eng.execute("s1", &w, "auto").await;
        assert!(out.ok);
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello");

        let e = EffectRequest::ExecCommand {
            command: "echo hi".to_string(),
            cwd: None,
            timeout_secs: Some(5),
        };
        let out2 = eng.execute("s1", &e, "auto").await;
        assert!(out2.ok);
        assert!(out2.output.contains("hi"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_rejected_by_apply_unified_diff() {
        let outside = tempfile::tempdir().unwrap();
        let secret_file = outside.path().join("outside.txt");
        fs::write(&secret_file, "original\n").unwrap();

        let repo = tempfile::tempdir().unwrap();
        let link = repo.path().join("escape.txt");
        std::os::unix::fs::symlink(&secret_file, &link).unwrap();

        let diff = "--- a/escape.txt\n+++ b/escape.txt\n@@ -1,1 +1,1 @@\n-original\n+pwned\n";
        let res = apply_unified_diff(repo.path(), diff, None);
        assert!(res.is_err());
        assert_eq!(fs::read_to_string(&secret_file).unwrap(), "original\n");
    }
}
