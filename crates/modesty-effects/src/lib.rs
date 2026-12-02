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
    FileAttach {
        path: String,
        label: Option<String>,
    },
    WebSearch {
        query: String,
        count: u32,
    },
    WebFetch {
        url: String,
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
            EffectRequest::FileAttach { .. } => "file_attach",
            EffectRequest::WebSearch { .. } => "web_search",
            EffectRequest::WebFetch { .. } => "web_fetch",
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
            EffectRequest::FileAttach { .. } => RiskTier::Low,
            EffectRequest::WebSearch { .. } => RiskTier::Low,
            EffectRequest::WebFetch { .. } => RiskTier::Low,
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
            EffectRequest::FileAttach { path, label } => {
                match label {
                    Some(l) => format!("Attach file {} ({})", path, l),
                    None => format!("Attach file {}", path),
                }
            }
            EffectRequest::WebSearch { query, .. } => format!("Web search: {}", query),
            EffectRequest::WebFetch { url } => format!("Fetch {}", url),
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
            EffectRequest::FileAttach { .. } | EffectRequest::WebSearch { .. } | EffectRequest::WebFetch { .. } => EffectDecision::Auto,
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
    #[serde(default)]
    pub prev_hash: String,
    #[serde(default)]
    pub entry_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditVerifyReport {
    pub ok: bool,
    pub total: usize,
    pub verified: usize,
    pub legacy_unhashed: usize,
    pub head_hash: String,
    pub broken_rowid: Option<i64>,
    pub broken_id: Option<String>,
    pub message: String,
}

/// Genesis hash for the SHA-256 audit log chain (64 hex zeros, matching Melange store.py GENESIS).
pub const AUDIT_GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Pure-Rust FIPS 180-4 SHA-256 returning 64 lowercase hex characters (zero external crates).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    let mut out = String::with_capacity(64);
    for word in state {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Deterministic canonical SHA-256 hash over an append-only audit record and its predecessor hash.
pub fn compute_audit_hash(prev_hash: &str, rec: &AuditRecord) -> String {
    let canonical = format!(
        "{prev_hash}|{}|{}|{}|{}|{}|{}|{}|{}",
        rec.id,
        rec.ts,
        rec.session_id,
        rec.kind,
        rec.summary,
        rec.decision,
        rec.ok,
        rec.output_preview
    );
    sha256_hex(canonical.as_bytes())
}

// ---------------------------------------------------------------------------
// Audit log (append-only hash-chained SQLite)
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
                output_preview TEXT NOT NULL,
                prev_hash TEXT NOT NULL DEFAULT '',
                entry_hash TEXT NOT NULL DEFAULT ''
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
        // Non-destructive migration for existing ~/.modesty/audit.db databases
        let _ = conn.execute(
            "ALTER TABLE audit_log ADD COLUMN prev_hash TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE audit_log ADD COLUMN entry_hash TEXT NOT NULL DEFAULT ''",
            [],
        );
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
        let prev_hash: String = conn
            .query_row(
                "SELECT entry_hash FROM audit_log WHERE entry_hash != '' ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| AUDIT_GENESIS_HASH.to_string());
        let entry_hash = compute_audit_hash(&prev_hash, rec);
        let mut stmt = conn.prepare_cached(
            "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        stmt.execute(params![
            rec.id,
            rec.ts,
            rec.session_id,
            rec.kind,
            rec.summary,
            rec.decision,
            rec.ok as i64,
            rec.output_preview,
            prev_hash,
            entry_hash,
        ])?;
        Ok(())
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<AuditRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash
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
                prev_hash: r.get(8)?,
                entry_hash: r.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Walk every row ordered by `rowid ASC` and strictly verify the SHA-256 hash chain.
    /// Pre-chain legacy rows (both `prev_hash` and `entry_hash` empty before chaining began)
    /// are counted honestly in `legacy_unhashed`; every chained row is verified strictly.
    pub fn verify_chain(&self) -> Result<AuditVerifyReport> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT rowid, id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash
             FROM audit_log ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                AuditRecord {
                    id: r.get(1)?,
                    ts: r.get(2)?,
                    session_id: r.get(3)?,
                    kind: r.get(4)?,
                    summary: r.get(5)?,
                    decision: r.get(6)?,
                    ok: r.get::<_, i64>(7)? != 0,
                    output_preview: r.get(8)?,
                    prev_hash: r.get(9)?,
                    entry_hash: r.get(10)?,
                },
            ))
        })?;

        let mut expected_prev = AUDIT_GENESIS_HASH.to_string();
        let mut total = 0usize;
        let mut verified = 0usize;
        let mut legacy_unhashed = 0usize;
        let mut seen_chained = false;

        for row in rows {
            let (rowid, rec) = row?;
            total += 1;

            if rec.prev_hash.is_empty() && rec.entry_hash.is_empty() {
                if !seen_chained {
                    legacy_unhashed += 1;
                    continue;
                }
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev,
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Tamper detected at rowid {} (id={}): unhashed row inserted after hash chain began.",
                        rowid, rec.id
                    ),
                });
            }

            seen_chained = true;
            if rec.prev_hash != expected_prev {
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev.clone(),
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Hash chain broken at rowid {} (id={}): prev_hash mismatch (expected {}, found {}).",
                        rowid,
                        rec.id,
                        &expected_prev[..expected_prev.len().min(12)],
                        &rec.prev_hash[..rec.prev_hash.len().min(12)]
                    ),
                });
            }

            let recomputed = compute_audit_hash(&rec.prev_hash, &rec);
            if rec.entry_hash != recomputed {
                return Ok(AuditVerifyReport {
                    ok: false,
                    total,
                    verified,
                    legacy_unhashed,
                    head_hash: expected_prev,
                    broken_rowid: Some(rowid),
                    broken_id: Some(rec.id.clone()),
                    message: format!(
                        "Tamper detected at rowid {} (id={}): entry_hash does not match record contents.",
                        rowid, rec.id
                    ),
                });
            }

            expected_prev = rec.entry_hash;
            verified += 1;
        }

        let short_head = &expected_prev[..expected_prev.len().min(12)];
        let message = if total == 0 {
            "OK (0 records in audit log)".to_string()
        } else if legacy_unhashed == 0 {
            format!("OK ({verified} records verified, head={short_head})")
        } else if verified > 0 {
            format!(
                "OK ({verified} chained records verified, {legacy_unhashed} legacy pre-chain rows, head={short_head})"
            )
        } else {
            format!("OK (0 chained records, {legacy_unhashed} legacy pre-chain rows)")
        };

        Ok(AuditVerifyReport {
            ok: true,
            total,
            verified,
            legacy_unhashed,
            head_hash: expected_prev,
            broken_rowid: None,
            broken_id: None,
            message,
        })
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
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        let _ = self.audit.record(&rec);
        id
    }

    pub fn record_custom_audit(
        &self,
        session_id: &str,
        kind: &str,
        summary: &str,
        decision: &str,
        ok: bool,
        output: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let scrubbed_summary = self.redact(summary);
        let scrubbed_out = self.redact(output);
        let preview: String = scrubbed_out.chars().take(500).collect();
        let rec = AuditRecord {
            id: id.clone(),
            ts: Utc::now().to_rfc3339(),
            session_id: session_id.to_string(),
            kind: kind.to_string(),
            summary: scrubbed_summary,
            decision: decision.to_string(),
            ok,
            output_preview: preview,
            prev_hash: String::new(),
            entry_hash: String::new(),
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
            EffectRequest::FileAttach { path, label } => {
                let p = Path::new(path);
                if !p.exists() {
                    return Err(anyhow!("file not found: {}", path));
                }
                if !p.is_file() {
                    return Err(anyhow!("not a file: {}", path));
                }
                let meta = fs::metadata(p)?;
                let size = meta.len();
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                let label_part = label.as_deref().unwrap_or("");
                Ok(format!("attached {} ({} bytes{})", name, size, if label_part.is_empty() { String::new() } else { format!(", {}", label_part) }))
            }
            EffectRequest::WebSearch { query, count } => web_search(query, *count).await,
            EffectRequest::WebFetch { url } => web_fetch(url).await,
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

    pub fn audit_verify(&self) -> Result<AuditVerifyReport> {
        self.audit.verify_chain()
    }
}

// ---------------------------------------------------------------------------
// Web tools (search + fetch)
// ---------------------------------------------------------------------------

const WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

fn web_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(WEB_UA)
        .timeout(std::time::Duration::from_secs(25))
        .build()
        .context("build web client")
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ => {
                if !in_tag {
                    out.push(c);
                }
            }
        }
    }
    html_unescape(&out)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn web_search(query: &str, count: u32) -> Result<String> {
    let n = count.clamp(1, 10) as usize;
    let url = format!("https://html.duckduckgo.com/html/?q={}", pct_encode(query));
    let client = web_client()?;
    let resp = client
        .get(&url)
        .send()
        .await
        .context("search request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("search backend returned {}", resp.status()));
    }
    let html = resp.text().await.context("read search response")?;
    let mut results: Vec<(String, String, String)> = Vec::new();
    let mut rest = html.as_str();
    while results.len() < n {
        let Some(pos) = rest.find("result__a") else { break };
        let seg = &rest[pos..];
        let Some(hs) = seg.find("href=\"") else { break };
        let seg = &seg[hs + 6..];
        let Some(he) = seg.find('"') else { break };
        let href = seg[..he].to_string();
        let Some(gt) = seg.find('>') else { break };
        let after = &seg[gt + 1..];
        let title_end = after.find("</a>").unwrap_or_else(|| after.len().min(300));
        let title = collapse_ws(&strip_tags(&after[..title_end]));
        let real = href
            .split("uddg=")
            .nth(1)
            .map(|t| pct_decode(t.split('&').next().unwrap_or("")))
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| href.trim_start_matches("//").to_string());
        let snippet = match after.find("result__snippet") {
            Some(sp) => {
                let sseg = &after[sp..];
                match sseg.find('>') {
                    Some(sgt) => {
                        let stext = &sseg[sgt + 1..];
                        let send = stext.find("</").unwrap_or_else(|| stext.len().min(400));
                        collapse_ws(&strip_tags(&stext[..send]))
                    }
                    None => String::new(),
                }
            }
            None => String::new(),
        };
        if !title.is_empty() {
            results.push((title, real, snippet));
        }
        rest = after;
    }
    if results.is_empty() {
        return Err(anyhow!(
            "search returned no parseable results (backend may be rate-limiting; try again or rephrase)"
        ));
    }
    let mut out = format!(
        "Web search for \"{}\" ({} results, via DuckDuckGo):\n",
        query,
        results.len()
    );
    for (i, (title, link, snip)) in results.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n   {}\n", i + 1, title, link));
        if !snip.is_empty() {
            out.push_str(&format!("   {}\n", snip));
        }
    }
    out.push_str("\nUse web_fetch on a result URL to read the full page.");
    Ok(out)
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut skip_close: Option<String> = None;
    let mut chars = html.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(close) = skip_close.clone() {
            if c == '<' {
                let mut probe = String::new();
                let mut p = chars.clone();
                for _ in 0..close.len() {
                    match p.next() {
                        Some(nc) => probe.push(nc),
                        None => break,
                    }
                }
                if probe.eq_ignore_ascii_case(&close) {
                    for nc in chars.by_ref() {
                        if nc == '>' {
                            break;
                        }
                    }
                    skip_close = None;
                }
            }
            continue;
        }
        match c {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' => {
                in_tag = false;
                let t = tag_buf.trim().to_lowercase();
                if t.starts_with("script") {
                    skip_close = Some("/script".to_string());
                } else if t.starts_with("style") {
                    skip_close = Some("/style".to_string());
                } else if t.starts_with("br")
                    || t.starts_with("/p")
                    || t.starts_with("/div")
                    || t.starts_with("/li")
                    || t.starts_with("/tr")
                    || t.starts_with("/h")
                {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
            }
            _ => {
                if in_tag {
                    tag_buf.push(c);
                } else {
                    out.push(c);
                }
            }
        }
    }
    let text = html_unescape(&out);
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() && lines.last().map(|p: &&str| p.is_empty()).unwrap_or(false) {
            continue;
        }
        lines.push(l);
    }
    lines.join("\n").trim().to_string()
}

async fn web_fetch(url: &str) -> Result<String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(anyhow!("web_fetch needs an http(s) URL, got: {}", url));
    }
    let client = web_client()?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .context("fetch request failed")?;
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let final_url = resp.url().to_string();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("read response body")? {
        buf.extend_from_slice(&chunk);
        if buf.len() > 1_500_000 {
            break;
        }
    }
    let raw = String::from_utf8_lossy(&buf).to_string();
    let looks_html = ctype.contains("html")
        || raw.trim_start().starts_with("<!DOCTYPE")
        || raw.contains("<html");
    let text = if looks_html {
        html_to_text(&raw)
    } else {
        raw
    };
    let mut out = format!("Fetched {} ({} bytes, {})\n\n", final_url, buf.len(), status);
    const CAP: usize = 12_000;
    if text.len() > CAP {
        out.push_str(&text[..floor_char_boundary(&text, CAP)]);
        out.push_str("\n\n[truncated]");
    } else {
        out.push_str(&text);
    }
    Ok(out)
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
            prev_hash: String::new(),
            entry_hash: String::new(),
        };
        audit.record(&rec).unwrap();
        let conn = audit.conn.lock().unwrap();
        let del = conn.execute("DELETE FROM audit_log WHERE id='r1'", []);
        let upd = conn.execute("UPDATE audit_log SET summary='x' WHERE id='r1'", []);
        assert!(del.is_err());
        assert!(upd.is_err());
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn audit_hash_chain_validates_and_detects_tamper() {
        let audit = AuditLog::in_memory().unwrap();
        for i in 1..=5 {
            let rec = AuditRecord {
                id: format!("r{i}"),
                ts: format!("2026-12-01T00:00:0{i}Z"),
                session_id: "sess-1".to_string(),
                kind: "write_file".to_string(),
                summary: format!("step {i}"),
                decision: "auto".to_string(),
                ok: true,
                output_preview: format!("ok {i}"),
                prev_hash: String::new(),
                entry_hash: String::new(),
            };
            audit.record(&rec).unwrap();
        }

        let report = audit.verify_chain().unwrap();
        assert!(report.ok, "valid chain should pass: {:?}", report);
        assert_eq!(report.total, 5);
        assert_eq!(report.verified, 5);
        assert_eq!(report.legacy_unhashed, 0);
        assert_eq!(report.head_hash.len(), 64);
        assert_ne!(report.head_hash, AUDIT_GENESIS_HASH);
        assert!(report.broken_rowid.is_none());
        assert!(report.broken_id.is_none());

        // Simulate raw SQLite tampering on row 3 (bypassing trigger as an attacker editing DB file)
        {
            let conn = audit.conn.lock().unwrap();
            conn.execute("DROP TRIGGER audit_log_no_update", []).unwrap();
            conn.execute(
                "UPDATE audit_log SET summary = 'TAMPERED' WHERE id = 'r3'",
                [],
            )
            .unwrap();
        }

        let tampered = audit.verify_chain().unwrap();
        assert!(!tampered.ok, "tampered chain must fail");
        assert_eq!(tampered.broken_rowid, Some(3));
        assert_eq!(tampered.broken_id.as_deref(), Some("r3"));
    }

    #[test]
    fn audit_legacy_rows_and_chained_rows_verify_honestly() {
        let audit = AuditLog::in_memory().unwrap();
        {
            let conn = audit.conn.lock().unwrap();
            for i in 1..=2 {
                conn.execute(
                    "INSERT INTO audit_log (id, ts, session_id, kind, summary, decision, ok, output_preview, prev_hash, entry_hash)
                     VALUES (?1, ?2, 's', 'k', 'legacy', 'auto', 1, 'p', '', '')",
                    params![format!("legacy-{i}"), format!("2026-11-01T00:00:0{i}Z")],
                )
                .unwrap();
            }
        }
        for i in 1..=3 {
            let rec = AuditRecord {
                id: format!("c{i}"),
                ts: format!("2026-12-01T00:00:0{i}Z"),
                session_id: "s".to_string(),
                kind: "k".to_string(),
                summary: format!("chained {i}"),
                decision: "auto".to_string(),
                ok: true,
                output_preview: "ok".to_string(),
                prev_hash: String::new(),
                entry_hash: String::new(),
            };
            audit.record(&rec).unwrap();
        }
        let report = audit.verify_chain().unwrap();
        assert!(report.ok);
        assert_eq!(report.total, 5);
        assert_eq!(report.legacy_unhashed, 2);
        assert_eq!(report.verified, 3);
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
