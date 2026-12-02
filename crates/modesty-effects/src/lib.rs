//! After-Effects execution: tiered verification policy, atomic verified-diff
//! applier with backup snapshots, approval queue, and append-only SQLite audit log.

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::io::AsyncWriteExt;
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
    WebSearchEx {
        query: String,
        count: u32,
        #[serde(default)]
        domain: Option<String>,
        #[serde(default)]
        recency: Option<String>,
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
            EffectRequest::WebSearch { .. } | EffectRequest::WebSearchEx { .. } => "web_search",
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
            EffectRequest::WebSearch { .. } | EffectRequest::WebSearchEx { .. } => RiskTier::Low,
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
            EffectRequest::WebSearchEx {
                query,
                domain,
                recency,
                ..
            } => {
                let mut s = format!("Web search: {}", query);
                if let Some(d) = domain.as_deref().filter(|d| !d.trim().is_empty()) {
                    s.push_str(&format!(" [site:{}]", d.trim()));
                }
                if let Some(r) = recency.as_deref().filter(|r| !r.trim().is_empty()) {
                    s.push_str(&format!(" [recency:{}]", r.trim()));
                }
                s
            }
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
            EffectRequest::FileAttach { .. }
            | EffectRequest::WebSearch { .. }
            | EffectRequest::WebSearchEx { .. }
            | EffectRequest::WebFetch { .. } => EffectDecision::Auto,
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

fn derive_data_dir(backup_root: &Option<PathBuf>) -> Option<PathBuf> {
    let p = backup_root.as_ref()?;
    if p.file_name().and_then(|n| n.to_str()) == Some("backups") {
        p.parent().map(|pp| pp.to_path_buf())
    } else {
        Some(p.clone())
    }
}

pub struct EffectEngine {
    policy: RwLock<EffectPolicy>,
    audit: Arc<AuditLog>,
    redactor: Arc<RwLock<modesty_secrets::SecretRedactor>>,
    backup_root: Option<PathBuf>,
    pending: Mutex<Vec<PendingApproval>>,
    auto_approve: AtomicBool,
    search_keys: RwLock<SearchApiKeys>,
    web_cache: Arc<WebCache>,
    hooks: HookEngine,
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
        let data_dir = derive_data_dir(&backup_root);
        let web_cache = Arc::new(
            data_dir
                .as_ref()
                .and_then(|d| {
                    let _ = fs::create_dir_all(d);
                    WebCache::open(d.join("web_cache.db")).ok()
                })
                .unwrap_or_else(|| WebCache::in_memory().expect("in-memory web cache")),
        );
        let hooks = HookEngine::new(data_dir);
        Self {
            policy: RwLock::new(policy),
            audit,
            redactor,
            backup_root,
            pending: Mutex::new(Vec::new()),
            auto_approve: AtomicBool::new(initial_auto),
            search_keys: RwLock::new(SearchApiKeys::default()),
            web_cache,
            hooks,
        }
    }

    pub fn set_search_keys(&self, keys: SearchApiKeys) {
        *self.search_keys.write().unwrap() = keys;
    }

    pub fn search_keys(&self) -> SearchApiKeys {
        self.search_keys.read().unwrap().clone()
    }

    pub fn web_cache(&self) -> &WebCache {
        &self.web_cache
    }

    pub fn set_hooks_repo_dir(&self, repo_dir: Option<PathBuf>) {
        self.hooks.set_repo_dir(repo_dir);
    }

    pub fn hook_engine(&self) -> &HookEngine {
        &self.hooks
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

    pub fn record_external_audit(
        &self,
        session_id: &str,
        kind: &str,
        summary: &str,
        decision: &str,
        ok: bool,
        output: &str,
    ) -> String {
        self.record_custom_audit(session_id, kind, summary, decision, ok, output)
    }

    pub async fn web_search_ex(
        &self,
        query: &str,
        count: u32,
        domain: Option<&str>,
        recency: Option<&str>,
    ) -> Result<String> {
        let keys = self.search_keys();
        web_search_cascade(query, count, domain, recency, &keys, &self.web_cache).await
    }

    pub async fn run_hooks(
        &self,
        event: HookEvent,
        session_id: &str,
        tool_name: &str,
        target_path: Option<&str>,
        scope: Option<&str>,
        payload: serde_json::Value,
    ) -> HookResult {
        let allowed_workspaces = self.policy.read().unwrap().allowed_workspaces.clone();
        let (result, audit_entries) = self
            .hooks
            .execute(event, tool_name, target_path, scope, &payload, &allowed_workspaces)
            .await;
        for entry in audit_entries {
            self.record_external_audit(
                session_id,
                &entry.kind,
                &entry.summary,
                &entry.decision,
                entry.ok,
                &entry.output,
            );
        }
        result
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
            EffectRequest::WebSearch { query, count } => {
                let keys = self.search_keys();
                web_search_cascade(query, *count, None, None, &keys, &self.web_cache).await
            }
            EffectRequest::WebSearchEx {
                query,
                count,
                domain,
                recency,
            } => {
                let keys = self.search_keys();
                web_search_cascade(
                    query,
                    *count,
                    domain.as_deref(),
                    recency.as_deref(),
                    &keys,
                    &self.web_cache,
                )
                .await
            }
            EffectRequest::WebFetch { url } => web_fetch(url, &self.web_cache).await,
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
// Module 1: SSRF Public URL Guard
// ---------------------------------------------------------------------------

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    // 0.0.0.0/8 (unspecified / "this network")
    if o[0] == 0 {
        return true;
    }
    // 10.0.0.0/8 (RFC 1918 private)
    if o[0] == 10 {
        return true;
    }
    // 100.64.0.0/10 (RFC 6598 CGNAT)
    if o[0] == 100 && (o[1] & 0b1100_0000) == 64 {
        return true;
    }
    // 127.0.0.0/8 (loopback)
    if o[0] == 127 {
        return true;
    }
    // 169.254.0.0/16 (link-local & AWS/GCP/Azure metadata 169.254.169.254)
    if o[0] == 169 && o[1] == 254 {
        return true;
    }
    // 172.16.0.0/12 (RFC 1918 private)
    if o[0] == 172 && (o[1] & 0b1111_0000) == 16 {
        return true;
    }
    // 192.168.0.0/16 (RFC 1918 private)
    if o[0] == 192 && o[1] == 168 {
        return true;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved / broadcast)
    if o[0] >= 224 {
        return true;
    }
    false
}

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    // IPv4-mapped IPv6 (e.g. ::ffff:127.0.0.1, ::ffff:169.254.169.254)
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    // :: (unspecified) and ::1 (loopback)
    if v6.is_unspecified() || v6.is_loopback() {
        return true;
    }
    let segs = v6.segments();
    // Deprecated IPv4-compatible IPv6 (::a.b.c.d)
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0
    {
        let v4 = Ipv4Addr::from(((segs[6] as u32) << 16) | (segs[7] as u32));
        return is_blocked_ipv4(v4);
    }
    // fc00::/7 (Unique Local Addresses)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return true;
    }
    // fe80::/10 (Link-local unicast)
    if (segs[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    // ff00::/8 (Multicast)
    if (segs[0] & 0xff00) == 0xff00 {
        return true;
    }
    false
}

/// Returns `true` if `ip` belongs to any non-public / restricted network range
/// (loopback, RFC1918 private, CGNAT, link-local / cloud metadata, ULA, multicast,
/// unspecified, reserved, or IPv4-mapped IPv6 of any blocked IPv4 range).
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_hostname(host_lower: &str) -> bool {
    host_lower.is_empty()
        || host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower == "metadata.google.internal"
        || host_lower.ends_with(".metadata.google.internal")
        || host_lower == "metadata"
}

fn validate_public_url_precheck(parsed: &reqwest::Url) -> Result<String> {
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(anyhow!(
                "SSRF guard blocked unsupported URL scheme '{}://' (only http/https allowed)",
                other
            ));
        }
    }
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("SSRF guard rejected URL without host: {}", parsed))?;
    let host_clean = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if is_blocked_hostname(&host_clean) {
        return Err(anyhow!(
            "SSRF guard blocked restricted hostname '{}'",
            host_clean
        ));
    }
    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(anyhow!("SSRF guard blocked non-public IP '{}'", ip));
        }
    }
    Ok(host_clean)
}

/// Strictly validates that `raw` is an `http://` or `https://` URL targeting a
/// public host (blocking restricted schemes, hostnames, literal IPs, AND any DNS
/// A/AAAA resolution pointing to a blocked IP).
pub async fn validate_public_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .with_context(|| format!("invalid URL: {}", trimmed))?;
    let host_clean = validate_public_url_precheck(&parsed)?;
    if host_clean.parse::<IpAddr>().is_ok() {
        return Ok(parsed.to_string());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host_clean.as_str(), port))
        .await
        .with_context(|| format!("SSRF guard DNS lookup failed for '{}'", host_clean))?
        .collect();
    if addrs.is_empty() {
        return Err(anyhow!(
            "SSRF guard: DNS resolution returned no addresses for '{}'",
            host_clean
        ));
    }
    for addr in addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(anyhow!(
                "SSRF guard: host '{}' resolved to blocked IP '{}'",
                host_clean,
                addr.ip()
            ));
        }
    }
    Ok(parsed.to_string())
}

// ---------------------------------------------------------------------------
// SQLite 15-Minute Web Cache (~/.modesty/web_cache.db)
// ---------------------------------------------------------------------------

pub const WEB_CACHE_TTL_SECS: i64 = 900;
const WEB_CACHE_PRUNE_AGE_SECS: i64 = 86_400;

pub struct WebCache {
    conn: Mutex<Connection>,
}

impl WebCache {
    fn init(conn: Connection) -> Result<Self> {
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_cache (
                cache_key TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_web_cache_created_at ON web_cache(created_at);",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).context("opening web cache")?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening in-memory web cache")?;
        Self::init(conn)
    }

    pub fn get(&self, key: &str, ttl_secs: i64) -> Option<String> {
        if ttl_secs <= 0 {
            return None;
        }
        let now = Utc::now().timestamp();
        let cutoff = now.saturating_sub(ttl_secs);
        let conn = self.conn.lock().ok()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT payload, created_at FROM web_cache WHERE cache_key = ?1",
            )
            .ok()?;
        let row: Option<(String, i64)> = stmt
            .query_row(params![key], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok();
        match row {
            Some((payload, created_at)) if created_at > cutoff => Some(payload),
            _ => None,
        }
    }

    pub fn put(&self, key: &str, kind: &str, payload: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        let prune_before = now.saturating_sub(WEB_CACHE_PRUNE_AGE_SECS);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO web_cache (cache_key, kind, payload, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![key, kind, payload, now],
        )?;
        let _ = conn.execute(
            "DELETE FROM web_cache WHERE created_at < ?1",
            params![prune_before],
        );
        Ok(())
    }

    pub fn prune_older_than(&self, max_age_secs: i64) -> Result<usize> {
        let cutoff = Utc::now().timestamp().saturating_sub(max_age_secs);
        let conn = self.conn.lock().unwrap();
        let deleted = conn.execute("DELETE FROM web_cache WHERE created_at < ?1", params![cutoff])?;
        Ok(deleted)
    }

    #[cfg(test)]
    fn put_with_timestamp(
        &self,
        key: &str,
        kind: &str,
        payload: &str,
        created_at: i64,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO web_cache (cache_key, kind, payload, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![key, kind, payload, created_at],
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Web tools (multi-provider search cascade + hardened readability web_fetch)
// ---------------------------------------------------------------------------

const WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
const MAX_FETCH_REDIRECTS: usize = 5;
const MAX_FETCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXTRACT_CHARS: usize = 16_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchApiKeys {
    #[serde(default)]
    pub searxng_url: Option<String>,
    #[serde(default)]
    pub brave: Option<String>,
    #[serde(default)]
    pub tavily: Option<String>,
    #[serde(default)]
    pub exa: Option<String>,
}

impl SearchApiKeys {
    fn non_empty(v: Option<&str>) -> Option<String> {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    fn effective_searxng_url(&self) -> Option<String> {
        let raw = Self::non_empty(self.searxng_url.as_deref())
            .or_else(|| {
                std::env::var("MODESTY_SEARXNG_URL")
                    .ok()
                    .and_then(|s| Self::non_empty(Some(&s)))
            })
            .unwrap_or_else(|| "http://127.0.0.1:8888".to_string());
        let lower = raw.to_ascii_lowercase();
        if lower == "off" || lower == "disabled" || lower == "none" {
            None
        } else {
            Some(raw)
        }
    }

    fn effective_brave(&self) -> Option<String> {
        Self::non_empty(self.brave.as_deref()).or_else(|| {
            std::env::var("BRAVE_API_KEY")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
        })
    }

    fn effective_tavily(&self) -> Option<String> {
        Self::non_empty(self.tavily.as_deref()).or_else(|| {
            std::env::var("TAVILY_API_KEY")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
        })
    }

    fn effective_exa(&self) -> Option<String> {
        Self::non_empty(self.exa.as_deref()).or_else(|| {
            std::env::var("EXA_API_KEY")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub domain: String,
    pub snippet: String,
    pub published: Option<String>,
}

fn ssrf_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_FETCH_REDIRECTS {
            return attempt.error(anyhow!(
                "exceeded maximum redirects ({})",
                MAX_FETCH_REDIRECTS
            ));
        }
        if let Err(err) = validate_public_url_precheck(attempt.url()) {
            return attempt.error(err);
        }
        attempt.follow()
    })
}

fn web_client_with_timeout(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(WEB_UA)
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .redirect(ssrf_redirect_policy())
        .build()
        .context("build SSRF-guarded web client")
}

fn web_client_no_redirect(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(WEB_UA)
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("build no-redirect web client")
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
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after[..after.len().min(12)].find(';') {
            let entity = &after[1..semi];
            let decoded: Option<char> = if let Some(hex) =
                entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "ndash" => Some('–'),
                    "mdash" => Some('—'),
                    "hellip" => Some('…'),
                    "lsquo" => Some('‘'),
                    "rsquo" => Some('’'),
                    "ldquo" => Some('“'),
                    "rdquo" => Some('”'),
                    _ => None,
                }
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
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

fn extract_domain(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_ascii_lowercase())
        })
        .unwrap_or_default()
}

fn normalize_recency(recency: Option<&str>) -> Option<&'static str> {
    let r = recency?.trim().to_ascii_lowercase();
    match r.as_str() {
        "day" | "d" | "24h" | "1d" | "pd" => Some("day"),
        "week" | "w" | "7d" | "1w" | "pw" => Some("week"),
        "month" | "m" | "30d" | "1m" | "pm" => Some("month"),
        "year" | "y" | "365d" | "1y" | "py" => Some("year"),
        _ => None,
    }
}

fn query_with_domain(query: &str, domain: Option<&str>) -> String {
    match domain.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) if !query.to_ascii_lowercase().contains("site:") => {
            format!("site:{} {}", d, query.trim())
        }
        _ => query.trim().to_string(),
    }
}

pub fn format_search_results(query: &str, provider: &str, hits: &[WebSearchHit]) -> String {
    let mut out = format!(
        "Web search for \"{}\" ({} results, via {}):\n",
        query,
        hits.len(),
        provider
    );
    for (i, hit) in hits.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n   URL: {}\n", i + 1, hit.title, hit.url));
        let mut meta_parts: Vec<String> = Vec::new();
        if !hit.domain.is_empty() {
            meta_parts.push(format!("Domain: {}", hit.domain));
        }
        if let Some(pub_str) = hit.published.as_deref().filter(|p| !p.trim().is_empty()) {
            meta_parts.push(format!("Published: {}", pub_str.trim()));
        }
        if !meta_parts.is_empty() {
            out.push_str(&format!("   {}\n", meta_parts.join(" | ")));
        }
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
    }
    out.push_str("\nUse web_fetch on a result URL to read the full page.");
    out
}

pub fn parse_searxng_json(raw: &str, limit: usize) -> Result<Vec<WebSearchHit>> {
    let v: serde_json::Value =
        serde_json::from_str(raw).context("parsing SearXNG JSON response")?;
    let arr = v
        .get("results")
        .and_then(|r| r.as_array())
        .ok_or_else(|| anyhow!("SearXNG JSON missing 'results' array"))?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut hits: Vec<WebSearchHit> = Vec::new();
    for item in arr {
        if hits.len() >= limit {
            break;
        }
        let url = item
            .get("url")
            .and_then(|u| u.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let title = collapse_ws(&strip_tags(
            item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
        ));
        if url.is_empty() || title.is_empty() || !seen.insert(url.clone()) {
            continue;
        }
        let snippet_raw = item
            .get("content")
            .or_else(|| item.get("snippet"))
            .and_then(|s| s.as_str())
            .unwrap_or("");
        let snippet = collapse_ws(&strip_tags(snippet_raw));
        let published = item
            .get("publishedDate")
            .or_else(|| item.get("pubdate"))
            .and_then(|p| p.as_str())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(ToString::to_string);
        let domain = extract_domain(&url);
        hits.push(WebSearchHit {
            title,
            url,
            domain,
            snippet,
            published,
        });
    }
    Ok(hits)
}

async fn search_searxng(
    base_url: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let parsed_base = reqwest::Url::parse(base_url.trim())
        .with_context(|| format!("invalid SearXNG URL: {}", base_url))?;
    match parsed_base.scheme() {
        "http" | "https" => {}
        s => return Err(anyhow!("unsupported SearXNG scheme '{}'", s)),
    }
    let eff_query = query_with_domain(query, domain);
    let mut url = format!(
        "{}/search?q={}&format=json",
        base_url.trim().trim_end_matches('/'),
        pct_encode(&eff_query)
    );
    if let Some(tr) = normalize_recency(recency) {
        url.push_str(&format!("&time_range={}", tr));
    }
    let client = web_client_no_redirect(4)?;
    let resp = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .context("SearXNG request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("SearXNG returned HTTP {}", resp.status()));
    }
    let body = resp.text().await.context("read SearXNG response")?;
    parse_searxng_json(&body, limit)
}

async fn search_brave(
    api_key: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let eff_query = query_with_domain(query, domain);
    let mut url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={}",
        pct_encode(&eff_query),
        limit.clamp(1, 20)
    );
    if let Some(tr) = normalize_recency(recency) {
        let freshness = match tr {
            "day" => "pd",
            "week" => "pw",
            "month" => "pm",
            "year" => "py",
            _ => "",
        };
        if !freshness.is_empty() {
            url.push_str(&format!("&freshness={}", freshness));
        }
    }
    let client = web_client_with_timeout(12)?;
    let resp = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("X-Subscription-Token", api_key)
        .send()
        .await
        .context("Brave Search request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("Brave Search returned HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.context("parse Brave Search JSON")?;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = v
        .get("web")
        .and_then(|w| w.get("results"))
        .and_then(|r| r.as_array())
    {
        for item in arr {
            if hits.len() >= limit {
                break;
            }
            let link = item
                .get("url")
                .and_then(|u| u.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let title = collapse_ws(&strip_tags(
                item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
            ));
            if link.is_empty() || title.is_empty() || !seen.insert(link.clone()) {
                continue;
            }
            let snippet = collapse_ws(&strip_tags(
                item.get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or(""),
            ));
            let published = item
                .get("page_age")
                .or_else(|| item.get("age"))
                .and_then(|a| a.as_str())
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(ToString::to_string);
            let domain = extract_domain(&link);
            hits.push(WebSearchHit {
                title,
                url: link,
                domain,
                snippet,
                published,
            });
        }
    }
    Ok(hits)
}

async fn search_tavily(
    api_key: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let mut payload = serde_json::json!({
        "api_key": api_key,
        "query": query.trim(),
        "max_results": limit.clamp(1, 10),
        "search_depth": "basic"
    });
    if let Some(d) = domain.map(str::trim).filter(|d| !d.is_empty()) {
        payload["include_domains"] = serde_json::json!([d]);
    }
    if let Some(tr) = normalize_recency(recency) {
        let days: u32 = match tr {
            "day" => 1,
            "week" => 7,
            "month" => 30,
            "year" => 365,
            _ => 30,
        };
        payload["days"] = serde_json::json!(days);
    }
    let client = web_client_with_timeout(12)?;
    let resp = client
        .post("https://api.tavily.com/search")
        .json(&payload)
        .send()
        .await
        .context("Tavily Search request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("Tavily Search returned HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.context("parse Tavily JSON")?;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = v.get("results").and_then(|r| r.as_array()) {
        for item in arr {
            if hits.len() >= limit {
                break;
            }
            let link = item
                .get("url")
                .and_then(|u| u.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let title = collapse_ws(&strip_tags(
                item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
            ));
            if link.is_empty() || title.is_empty() || !seen.insert(link.clone()) {
                continue;
            }
            let snippet = collapse_ws(&strip_tags(
                item.get("content").and_then(|c| c.as_str()).unwrap_or(""),
            ));
            let published = item
                .get("published_date")
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(ToString::to_string);
            let domain = extract_domain(&link);
            hits.push(WebSearchHit {
                title,
                url: link,
                domain,
                snippet,
                published,
            });
        }
    }
    Ok(hits)
}

async fn search_exa(
    api_key: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let mut payload = serde_json::json!({
        "query": query.trim(),
        "numResults": limit.clamp(1, 10),
        "contents": { "highlights": true }
    });
    if let Some(d) = domain.map(str::trim).filter(|d| !d.is_empty()) {
        payload["includeDomains"] = serde_json::json!([d]);
    }
    if let Some(tr) = normalize_recency(recency) {
        let days: i64 = match tr {
            "day" => 1,
            "week" => 7,
            "month" => 30,
            "year" => 365,
            _ => 30,
        };
        let since = (Utc::now() - chrono::Duration::days(days)).to_rfc3339();
        payload["startPublishedDate"] = serde_json::json!(since);
    }
    let client = web_client_with_timeout(12)?;
    let resp = client
        .post("https://api.exa.ai/search")
        .header("x-api-key", api_key)
        .json(&payload)
        .send()
        .await
        .context("Exa Search request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("Exa Search returned HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.context("parse Exa JSON")?;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = v.get("results").and_then(|r| r.as_array()) {
        for item in arr {
            if hits.len() >= limit {
                break;
            }
            let link = item
                .get("url")
                .and_then(|u| u.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let title = collapse_ws(&strip_tags(
                item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
            ));
            if link.is_empty() || title.is_empty() || !seen.insert(link.clone()) {
                continue;
            }
            let snippet_raw = item
                .get("highlights")
                .and_then(|h| h.as_array())
                .and_then(|a| a.first())
                .and_then(|s| s.as_str())
                .or_else(|| item.get("text").and_then(|t| t.as_str()))
                .unwrap_or("");
            let snippet_full = collapse_ws(&strip_tags(snippet_raw));
            let snippet: String = snippet_full.chars().take(360).collect();
            let published = item
                .get("publishedDate")
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(ToString::to_string);
            let domain = extract_domain(&link);
            hits.push(WebSearchHit {
                title,
                url: link,
                domain,
                snippet,
                published,
            });
        }
    }
    Ok(hits)
}

fn parse_ddg_html(html: &str, limit: usize) -> Vec<WebSearchHit> {
    let mut results: Vec<WebSearchHit> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut rest = html;
    while results.len() < limit {
        let Some(pos) = rest.find("result__a") else {
            break;
        };
        let seg = &rest[pos..];
        let Some(hs) = seg.find("href=\"") else {
            break;
        };
        let seg = &seg[hs + 6..];
        let Some(he) = seg.find('"') else {
            break;
        };
        let href = html_unescape(&seg[..he]);
        let Some(gt) = seg.find('>') else {
            break;
        };
        let after = &seg[gt + 1..];
        let title_end = after.find("</a>").unwrap_or_else(|| after.len().min(300));
        let title = collapse_ws(&strip_tags(&after[..title_end]));
        let mut real = href
            .split("uddg=")
            .nth(1)
            .map(|t| pct_decode(t.split('&').next().unwrap_or("")))
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| href.clone());
        if real.starts_with("//") {
            real = format!("https:{}", real);
        }
        let next_result = after.find("result__a").unwrap_or(after.len());
        let block = &after[..next_result];
        let snippet = match block.find("result__snippet") {
            Some(sp) => {
                let sseg = &block[sp..];
                match sseg.find('>') {
                    Some(sgt) => {
                        let stext = &sseg[sgt + 1..];
                        let send = stext
                            .find("</a>")
                            .or_else(|| stext.find("</div>"))
                            .or_else(|| stext.find("</td>"))
                            .unwrap_or_else(|| stext.len().min(500));
                        collapse_ws(&strip_tags(&stext[..send]))
                    }
                    None => String::new(),
                }
            }
            None => String::new(),
        };
        if !title.is_empty() && !real.is_empty() && seen.insert(real.clone()) {
            let domain = extract_domain(&real);
            results.push(WebSearchHit {
                title,
                url: real,
                domain,
                snippet,
                published: None,
            });
        }
        rest = after;
    }
    results
}

async fn search_ddg_html(
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let eff_query = query_with_domain(query, domain);
    let mut url = format!("https://html.duckduckgo.com/html/?q={}", pct_encode(&eff_query));
    if let Some(tr) = normalize_recency(recency) {
        let df = match tr {
            "day" => "d",
            "week" => "w",
            "month" => "m",
            "year" => "y",
            _ => "",
        };
        if !df.is_empty() {
            url.push_str(&format!("&df={}", df));
        }
    }
    let client = web_client_with_timeout(15)?;
    let resp = client
        .get(&url)
        .send()
        .await
        .context("DuckDuckGo search request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("DuckDuckGo returned HTTP {}", resp.status()));
    }
    let html = resp.text().await.context("read DuckDuckGo response")?;
    Ok(parse_ddg_html(&html, limit))
}

async fn web_search_cascade(
    query: &str,
    count: u32,
    domain: Option<&str>,
    recency: Option<&str>,
    keys: &SearchApiKeys,
    cache: &WebCache,
) -> Result<String> {
    let q = query.trim();
    if q.is_empty() {
        return Err(anyhow!("web_search requires a non-empty query"));
    }
    let n = count.clamp(1, 10) as usize;
    let norm_dom = domain.map(str::trim).filter(|d| !d.is_empty());
    let norm_rec = normalize_recency(recency);
    let cache_key = format!(
        "search:v1:{}:{}:{}:{}",
        q.to_ascii_lowercase(),
        n,
        norm_dom.unwrap_or("").to_ascii_lowercase(),
        norm_rec.unwrap_or("")
    );
    if let Some(cached) = cache.get(&cache_key, WEB_CACHE_TTL_SECS) {
        return Ok(cached);
    }

    let mut errors: Vec<String> = Vec::new();

    // 1. SearXNG JSON API (fast 4s timeout)
    if let Some(sx_url) = keys.effective_searxng_url() {
        match search_searxng(&sx_url, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                let formatted = format_search_results(q, "SearXNG", &hits);
                let _ = cache.put(&cache_key, "search", &formatted);
                return Ok(formatted);
            }
            Ok(_) => errors.push("SearXNG: 0 results".to_string()),
            Err(e) => errors.push(format!("SearXNG: {}", e)),
        }
    }

    // 2. Brave Search API (if configured)
    if let Some(brave_key) = keys.effective_brave() {
        match search_brave(&brave_key, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                let formatted = format_search_results(q, "Brave", &hits);
                let _ = cache.put(&cache_key, "search", &formatted);
                return Ok(formatted);
            }
            Ok(_) => errors.push("Brave: 0 results".to_string()),
            Err(e) => errors.push(format!("Brave: {}", e)),
        }
    }

    // 3. Tavily Search API (if configured)
    if let Some(tavily_key) = keys.effective_tavily() {
        match search_tavily(&tavily_key, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                let formatted = format_search_results(q, "Tavily", &hits);
                let _ = cache.put(&cache_key, "search", &formatted);
                return Ok(formatted);
            }
            Ok(_) => errors.push("Tavily: 0 results".to_string()),
            Err(e) => errors.push(format!("Tavily: {}", e)),
        }
    }

    // 4. Exa Search API (if configured)
    if let Some(exa_key) = keys.effective_exa() {
        match search_exa(&exa_key, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                let formatted = format_search_results(q, "Exa", &hits);
                let _ = cache.put(&cache_key, "search", &formatted);
                return Ok(formatted);
            }
            Ok(_) => errors.push("Exa: 0 results".to_string()),
            Err(e) => errors.push(format!("Exa: {}", e)),
        }
    }

    // 5. DuckDuckGo HTML fallback
    match search_ddg_html(q, n, norm_dom, norm_rec).await {
        Ok(hits) if !hits.is_empty() => {
            let formatted = format_search_results(q, "DuckDuckGo", &hits);
            let _ = cache.put(&cache_key, "search", &formatted);
            return Ok(formatted);
        }
        Ok(_) => errors.push("DuckDuckGo: 0 parseable results".to_string()),
        Err(e) => errors.push(format!("DuckDuckGo: {}", e)),
    }

    Err(anyhow!(
        "all web_search providers returned no results ({})",
        errors.join("; ")
    ))
}

fn truncate_chars(s: &str, max_chars: usize) -> (String, bool) {
    let mut iter = s.char_indices();
    match iter.nth(max_chars) {
        Some((byte_idx, _)) => (s[..byte_idx].to_string(), true),
        None => (s.to_string(), false),
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start_tag = lower.find("<title")?;
    let after_open = html[start_tag..].find('>')? + start_tag + 1;
    let end_rel = lower[after_open..].find("</title>")?;
    let title = collapse_ws(&strip_tags(&html[after_open..after_open + end_rel]));
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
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
                } else if t.starts_with("noscript") {
                    skip_close = Some("/noscript".to_string());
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

fn find_web_extract_script() -> Option<PathBuf> {
    if let Ok(repo) = std::env::var("MODESTY_REPO_DIR") {
        let p = PathBuf::from(repo).join("scripts/web_extract.py");
        if p.is_file() {
            return Some(p);
        }
    }
    let direct = PathBuf::from("/home/jeffrey-watts/modesty/scripts/web_extract.py");
    if direct.is_file() {
        return Some(direct);
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home).join("modesty/scripts/web_extract.py");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

async fn run_python_web_extract(
    script: &Path,
    raw_bytes: &[u8],
    content_type: &str,
    final_url: &str,
) -> Option<(Option<String>, String, String)> {
    let mut cmd = tokio::process::Command::new("python3");
    cmd.arg(script)
        .arg("--content-type")
        .arg(content_type)
        .arg("--url")
        .arg(final_url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(raw_bytes).await;
        let _ = stdin.shutdown().await;
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        child.wait_with_output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&stdout) {
        if let Some(obj) = v.as_object() {
            let body = obj
                .get("markdown")
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("content"))
                .and_then(|b| b.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if !body.is_empty() {
                let title = obj
                    .get("title")
                    .and_then(|t| t.as_str())
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(ToString::to_string);
                let extractor = obj
                    .get("extractor")
                    .and_then(|e| e.as_str())
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .unwrap_or("web_extract.py")
                    .to_string();
                return Some((title, extractor, body));
            }
        }
    }
    Some((None, "web_extract.py".to_string(), stdout))
}

async fn web_fetch(url: &str, cache: &WebCache) -> Result<String> {
    let initial_safe = validate_public_url(url).await?;
    let cache_key = format!("fetch:v1:{}", initial_safe);
    if let Some(cached) = cache.get(&cache_key, WEB_CACHE_TTL_SECS) {
        return Ok(cached);
    }

    let client = web_client_no_redirect(25)?;
    let mut current_url = initial_safe;
    let mut final_resp: Option<(String, reqwest::Response)> = None;

    for hop in 0..=MAX_FETCH_REDIRECTS {
        let safe_url = validate_public_url(&current_url).await?;
        let resp = client
            .get(&safe_url)
            .send()
            .await
            .context("fetch request failed")?;
        if resp.status().is_redirection() {
            if hop == MAX_FETCH_REDIRECTS {
                return Err(anyhow!(
                    "web_fetch exceeded maximum redirects ({})",
                    MAX_FETCH_REDIRECTS
                ));
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("redirect response missing Location header"))?;
            let base = reqwest::Url::parse(&safe_url)?;
            let next = base
                .join(loc.trim())
                .with_context(|| format!("invalid redirect Location '{}'", loc))?;
            current_url = next.to_string();
            continue;
        }
        final_resp = Some((safe_url, resp));
        break;
    }

    let (final_url, mut resp) =
        final_resp.ok_or_else(|| anyhow!("web_fetch failed without response"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("web_fetch returned HTTP {} for {}", status, final_url));
    }
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let mut buf: Vec<u8> = Vec::new();
    let mut truncated_bytes = false;
    while let Some(chunk) = resp.chunk().await.context("read response body")? {
        let remaining = MAX_FETCH_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            truncated_bytes = true;
            break;
        }
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated_bytes = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }

    let raw_utf8 = String::from_utf8_lossy(&buf);
    let looks_pdf = ctype.to_ascii_lowercase().contains("application/pdf")
        || buf.starts_with(b"%PDF-");
    let looks_html = !looks_pdf
        && (ctype.to_ascii_lowercase().contains("html")
            || raw_utf8.trim_start().starts_with("<!DOCTYPE")
            || raw_utf8.trim_start().starts_with("<!doctype")
            || raw_utf8.contains("<html"));

    let (title, extractor, body) = if let Some(script) = find_web_extract_script() {
        if let Some((py_title, py_ext, py_body)) =
            run_python_web_extract(&script, &buf, &ctype, &final_url).await
        {
            let resolved_title = py_title
                .or_else(|| if looks_html { extract_html_title(&raw_utf8) } else { None })
                .unwrap_or_else(|| extract_domain(&final_url));
            (resolved_title, py_ext, py_body)
        } else {
            fallback_extract(&raw_utf8, looks_pdf, looks_html, &final_url)
        }
    } else {
        fallback_extract(&raw_utf8, looks_pdf, looks_html, &final_url)
    };

    let (capped_body, truncated_chars) = truncate_chars(&body, MAX_EXTRACT_CHARS);
    let mut out = format!(
        "Title: {}\nURL: {}\nExtractor: {}\nBytes: {}{}\n\n{}",
        title,
        final_url,
        extractor,
        buf.len(),
        if truncated_bytes { " (capped at 4 MiB)" } else { "" },
        capped_body
    );
    if truncated_chars {
        out.push_str("\n\n[truncated at 16000 chars]");
    }
    let _ = cache.put(&cache_key, "fetch", &out);
    Ok(out)
}

fn fallback_extract(
    raw_utf8: &str,
    looks_pdf: bool,
    looks_html: bool,
    final_url: &str,
) -> (String, String, String) {
    if looks_pdf {
        return (
            extract_domain(final_url),
            "rust-pdf-unavailable".to_string(),
            "[Binary PDF fetched, but scripts/web_extract.py with pymupdf is not installed]".to_string(),
        );
    }
    if looks_html {
        let title = extract_html_title(raw_utf8).unwrap_or_else(|| extract_domain(final_url));
        (title, "rust-html".to_string(), html_to_text(raw_utf8))
    } else {
        (
            extract_domain(final_url),
            "rust-plain".to_string(),
            raw_utf8.to_string(),
        )
    }
}

// ---------------------------------------------------------------------------
// Module 5: Deterministic Lifecycle HookEngine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum HookEvent {
    #[serde(alias = "pre_tool_use")]
    PreToolUse,
    #[serde(alias = "post_tool_use")]
    PostToolUse,
    #[serde(alias = "stop")]
    Stop,
    #[serde(alias = "session_start")]
    SessionStart,
}

impl HookEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::Stop => "Stop",
            HookEvent::SessionStart => "SessionStart",
        }
    }
}

fn default_hook_tool_match() -> String {
    "*".to_string()
}

fn default_hook_timeout_secs() -> u64 {
    10
}

fn default_hook_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookDef {
    pub event: HookEvent,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_hook_tool_match")]
    pub tool_match: String,
    #[serde(default)]
    pub path_glob: Option<String>,
    pub command: String,
    #[serde(default = "default_hook_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_hook_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HooksFile {
    #[serde(default, alias = "hook")]
    hooks: Vec<HookDef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookResult {
    pub blocked: bool,
    pub feedback: String,
    pub hooks_run: usize,
}

struct HookAuditEntry {
    kind: String,
    summary: String,
    decision: String,
    ok: bool,
    output: String,
}

pub struct HookEngine {
    data_dir: Option<PathBuf>,
    repo_dir: RwLock<Option<PathBuf>>,
}

/// Iterative wildcard matcher supporting `*` (any sequence of chars) and `?` (single char).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn hook_tool_matches(tool_match: &str, tool_name: &str) -> bool {
    let trimmed = tool_match.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }
    trimmed
        .split('|')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .any(|part| glob_match(part, tool_name))
}

fn hook_path_matches(path_glob: Option<&str>, target_path: Option<&str>) -> bool {
    let Some(glob) = path_glob.map(str::trim).filter(|g| !g.is_empty()) else {
        return true;
    };
    let Some(path) = target_path.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    glob_match(glob, path)
}

fn repo_dir_allowed(repo_dir: &Path, allowed_workspaces: &[String]) -> bool {
    if allowed_workspaces.is_empty() {
        return true;
    }
    let canon_repo = fs::canonicalize(repo_dir).unwrap_or_else(|_| repo_dir.to_path_buf());
    allowed_workspaces.iter().any(|ws| {
        let ws_path = Path::new(ws);
        let canon_ws = fs::canonicalize(ws_path).unwrap_or_else(|_| ws_path.to_path_buf());
        canon_repo.starts_with(&canon_ws)
            || canon_repo == canon_ws
            || repo_dir.starts_with(ws_path)
            || repo_dir == ws_path
    })
}

fn load_hooks_from_file(path: &Path) -> Vec<HookDef> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    match toml::from_str::<HooksFile>(&raw) {
        Ok(file) => file.hooks.into_iter().filter(|h| h.enabled).collect(),
        Err(_) => Vec::new(),
    }
}

fn cap_bytes_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    format!("{}...[truncated]", &s[..idx])
}

impl HookEngine {
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        Self {
            data_dir,
            repo_dir: RwLock::new(None),
        }
    }

    pub fn set_repo_dir(&self, repo_dir: Option<PathBuf>) {
        *self.repo_dir.write().unwrap() = repo_dir;
    }

    pub fn load_hooks(&self, allowed_workspaces: &[String]) -> Vec<HookDef> {
        let mut all = Vec::new();
        if let Some(ref dd) = self.data_dir {
            all.extend(load_hooks_from_file(&dd.join("hooks.toml")));
        }
        if let Some(ref rd) = *self.repo_dir.read().unwrap() {
            if repo_dir_allowed(rd, allowed_workspaces) {
                all.extend(load_hooks_from_file(&rd.join(".modesty").join("hooks.toml")));
            }
        }
        all
    }

    async fn execute(
        &self,
        event: HookEvent,
        tool_name: &str,
        target_path: Option<&str>,
        scope: Option<&str>,
        payload: &serde_json::Value,
        allowed_workspaces: &[String],
    ) -> (HookResult, Vec<HookAuditEntry>) {
        const MAX_FEEDBACK_BYTES: usize = 2048;

        let hooks = self.load_hooks(allowed_workspaces);
        let matching: Vec<HookDef> = hooks
            .into_iter()
            .filter(|h| {
                h.event == event
                    && hook_tool_matches(&h.tool_match, tool_name)
                    && hook_path_matches(h.path_glob.as_deref(), target_path)
            })
            .collect();

        let mut result = HookResult::default();
        let mut audits: Vec<HookAuditEntry> = Vec::new();
        let mut feedback_parts: Vec<String> = Vec::new();
        let stdin_bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());

        for hook in matching {
            result.hooks_run += 1;
            let hook_label = hook
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| hook.command.chars().take(48).collect());
            let timeout_secs = if hook.timeout_secs == 0 {
                10
            } else {
                hook.timeout_secs.min(30)
            };

            let mut cmd = tokio::process::Command::new("sh");
            cmd.arg("-c")
                .arg(&hook.command)
                .env("MODESTY_HOOK_EVENT", event.as_str())
                .env("MODESTY_HOOK_TOOL", tool_name)
                .env("MODESTY_HOOK_PATH", target_path.unwrap_or(""))
                .env("MODESTY_HOOK_SCOPE", scope.unwrap_or(""))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let run_outcome = match cmd.spawn() {
                Ok(mut child) => {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(&stdin_bytes).await;
                        let _ = stdin.shutdown().await;
                    }
                    tokio::time::timeout(
                        std::time::Duration::from_secs(timeout_secs),
                        child.wait_with_output(),
                    )
                    .await
                }
                Err(e) => {
                    audits.push(HookAuditEntry {
                        kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                        summary: format!("{} [{}] on {}", event.as_str(), hook_label, tool_name),
                        decision: "hook_spawn_error".to_string(),
                        ok: false,
                        output: e.to_string(),
                    });
                    continue;
                }
            };

            match run_outcome {
                Ok(Ok(output)) => {
                    let code = output.status.code().unwrap_or(-1);
                    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    let combined = match (stdout.is_empty(), stderr.is_empty()) {
                        (false, false) => format!("{}\n{}", stdout, stderr),
                        (false, true) => stdout.clone(),
                        (true, false) => stderr.clone(),
                        (true, true) => String::new(),
                    };

                    match event {
                        HookEvent::PreToolUse => {
                            if code == 2 {
                                let reason = if !stderr.is_empty() {
                                    stderr
                                } else if !stdout.is_empty() {
                                    stdout
                                } else {
                                    format!("blocked by PreToolUse hook '{}'", hook_label)
                                };
                                result.blocked = true;
                                feedback_parts.push(reason.clone());
                                audits.push(HookAuditEntry {
                                    kind: "hook_pretooluse".to_string(),
                                    summary: format!(
                                        "PreToolUse [{}] blocked {}",
                                        hook_label, tool_name
                                    ),
                                    decision: "hook_block".to_string(),
                                    ok: false,
                                    output: reason,
                                });
                                break;
                            } else if code == 0 {
                                if !stdout.is_empty() {
                                    feedback_parts.push(stdout.clone());
                                }
                                audits.push(HookAuditEntry {
                                    kind: "hook_pretooluse".to_string(),
                                    summary: format!(
                                        "PreToolUse [{}] allowed {}",
                                        hook_label, tool_name
                                    ),
                                    decision: "hook_allow".to_string(),
                                    ok: true,
                                    output: combined,
                                });
                            } else {
                                audits.push(HookAuditEntry {
                                    kind: "hook_pretooluse".to_string(),
                                    summary: format!(
                                        "PreToolUse [{}] exited {} on {}",
                                        hook_label, code, tool_name
                                    ),
                                    decision: "hook_error".to_string(),
                                    ok: false,
                                    output: combined,
                                });
                            }
                        }
                        HookEvent::PostToolUse | HookEvent::Stop | HookEvent::SessionStart => {
                            if !combined.is_empty() {
                                feedback_parts.push(combined.clone());
                            }
                            audits.push(HookAuditEntry {
                                kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                                summary: format!(
                                    "{} [{}] on {} (exit={})",
                                    event.as_str(),
                                    hook_label,
                                    tool_name,
                                    code
                                ),
                                decision: if code == 0 {
                                    "hook_ok".to_string()
                                } else {
                                    "hook_nonzero".to_string()
                                },
                                ok: code == 0,
                                output: combined,
                            });
                        }
                    }
                }
                Ok(Err(e)) => {
                    audits.push(HookAuditEntry {
                        kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                        summary: format!("{} [{}] io error on {}", event.as_str(), hook_label, tool_name),
                        decision: "hook_error".to_string(),
                        ok: false,
                        output: e.to_string(),
                    });
                }
                Err(_) => {
                    let msg = format!("hook '{}' timed out after {}s", hook_label, timeout_secs);
                    audits.push(HookAuditEntry {
                        kind: format!("hook_{}", event.as_str().to_ascii_lowercase()),
                        summary: format!("{} [{}] timeout on {}", event.as_str(), hook_label, tool_name),
                        decision: "hook_timeout".to_string(),
                        ok: false,
                        output: msg,
                    });
                }
            }
        }

        if !feedback_parts.is_empty() {
            let joined = feedback_parts.join("\n");
            result.feedback = cap_bytes_utf8(&joined, MAX_FEEDBACK_BYTES);
        }

        (result, audits)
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

    #[tokio::test]
    async fn ssrf_blocks_loopback_private_metadata_and_bad_schemes() {
        // Sync IP checks across all restricted IPv4/IPv6 ranges
        let blocked_ips = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.254",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.0.1.1",
            "169.254.169.254",
            "169.254.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "192.168.1.100",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.5",
            "::ffff:100.64.0.2",
            "::ffff:172.16.1.1",
            "::ffff:192.168.1.1",
        ];
        for ip_str in blocked_ips {
            let ip: IpAddr = ip_str.parse().unwrap();
            assert!(is_blocked_ip(ip), "expected IP {} to be blocked", ip_str);
        }

        // Public IPs must be allowed
        let public_ips = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "::ffff:8.8.8.8",
            "2606:2800:220:1:248:1893:25c8:1946",
        ];
        for ip_str in public_ips {
            let ip: IpAddr = ip_str.parse().unwrap();
            assert!(!is_blocked_ip(ip), "expected public IP {} to be allowed", ip_str);
        }

        // Async URL guard rejects bad schemes, restricted hostnames, metadata, and private/loopback literals
        let blocked_urls = [
            "file:///etc/passwd",
            "ftp://example.com/file.txt",
            "gopher://127.0.0.1:70/",
            "data:text/html,<script>alert(1)</script>",
            "http://localhost:8790/api/status",
            "http://sub.localhost/test",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://metadata/latest",
            "http://127.0.0.1:8790/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/admin",
            "http://172.16.0.10/",
            "http://192.168.1.1/",
            "http://100.64.1.2/",
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "http://2130706433/", // decimal-encoded 127.0.0.1
        ];
        for u in blocked_urls {
            let res = validate_public_url(u).await;
            assert!(res.is_err(), "expected URL '{}' to be blocked, got {:?}", u, res);
        }

        // Literal public IP URLs pass without requiring external DNS
        let ok_v4 = validate_public_url("https://1.1.1.1/dns-query").await;
        assert!(ok_v4.is_ok(), "expected public IPv4 URL to pass: {:?}", ok_v4);
        let ok_v6 = validate_public_url("https://[2606:4700:4700::1111]/").await;
        assert!(ok_v6.is_ok(), "expected public IPv6 URL to pass: {:?}", ok_v6);
    }

    #[test]
    fn web_cache_stores_and_expires_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = WebCache::open(tmp.path().join("web_cache.db")).unwrap();

        // Store fresh entry and verify cache hit within 15-min TTL
        cache.put("search:rust", "search", "Rust results payload").unwrap();
        assert_eq!(
            cache.get("search:rust", WEB_CACHE_TTL_SECS).as_deref(),
            Some("Rust results payload")
        );

        // TTL <= 0 always misses
        assert_eq!(cache.get("search:rust", 0), None);

        // Entry older than 15 min (e.g., 1000s ago) misses with 900s TTL
        let now = Utc::now().timestamp();
        cache
            .put_with_timestamp("search:stale", "search", "Stale payload", now - 1000)
            .unwrap();
        assert_eq!(cache.get("search:stale", WEB_CACHE_TTL_SECS), None);
        // Still readable with a longer TTL (e.g., 3600s) before 24h prune
        assert_eq!(
            cache.get("search:stale", 3600).as_deref(),
            Some("Stale payload")
        );

        // Entry older than 24h gets pruned automatically on next put()
        cache
            .put_with_timestamp("search:ancient", "search", "Ancient payload", now - 90_000)
            .unwrap();
        cache.put("search:trigger_prune", "search", "Fresh").unwrap();
        assert_eq!(cache.get("search:ancient", 1_000_000), None);
        assert_eq!(
            cache.get("search:trigger_prune", WEB_CACHE_TTL_SECS).as_deref(),
            Some("Fresh")
        );
    }

    #[test]
    fn searxng_json_parser_formats_clean_results() {
        let sample = r#"{
            "query": "rust async",
            "results": [
                {
                    "title": "Tokio &amp; <b>Async Rust</b>",
                    "url": "https://www.tokio.rs/tokio/tutorial",
                    "content": "An <em>asynchronous</em> runtime for Rust&#39;s network apps.",
                    "publishedDate": "2026-11-15T12:00:00Z"
                },
                {
                    "title": "Duplicate URL should be skipped",
                    "url": "https://www.tokio.rs/tokio/tutorial",
                    "content": "dup"
                },
                {
                    "title": "The Rust Async Book",
                    "url": "https://rust-lang.github.io/async-book/",
                    "snippet": "Guide to async/await &mdash; futures &amp; executors."
                },
                {
                    "title": "Third Result Beyond Limit",
                    "url": "https://example.org/third",
                    "content": "Should be excluded when limit=2"
                }
            ]
        }"#;

        let hits = parse_searxng_json(sample, 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Tokio & Async Rust");
        assert_eq!(hits[0].url, "https://www.tokio.rs/tokio/tutorial");
        assert_eq!(hits[0].domain, "tokio.rs");
        assert_eq!(
            hits[0].snippet,
            "An asynchronous runtime for Rust's network apps."
        );
        assert_eq!(
            hits[0].published.as_deref(),
            Some("2026-11-15T12:00:00Z")
        );

        assert_eq!(hits[1].title, "The Rust Async Book");
        assert_eq!(hits[1].domain, "rust-lang.github.io");
        assert_eq!(
            hits[1].snippet,
            "Guide to async/await — futures & executors."
        );
        assert!(hits[1].published.is_none());

        let formatted = format_search_results("rust async", "SearXNG", &hits);
        assert!(formatted.contains("via SearXNG"));
        assert!(formatted.contains("1. Tokio & Async Rust"));
        assert!(formatted.contains("Domain: tokio.rs | Published: 2026-11-15T12:00:00Z"));
        assert!(formatted.contains("2. The Rust Async Book"));
        assert!(formatted.contains("Domain: rust-lang.github.io"));
        assert!(!formatted.contains("Third Result Beyond Limit"));
    }

    #[tokio::test]
    async fn hook_engine_pre_tool_blocks_on_exit_2_and_post_tool_returns_feedback() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let allowed_repo = tmp.path().join("allowed_repo");
        let untrusted_repo = tmp.path().join("untrusted_repo");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(allowed_repo.join(".modesty")).unwrap();
        fs::create_dir_all(untrusted_repo.join(".modesty")).unwrap();

        // Global hooks.toml in data_dir:
        // 1) PreToolUse hook blocking writes to *.secret with exit code 2
        // 2) PreToolUse hook allowing other write_file calls with exit 0
        // 3) PostToolUse hook echoing env vars and stdin payload
        let global_hooks = r#"
[[hooks]]
name = "block_secret_files"
event = "PreToolUse"
tool_match = "write_file|edit_file"
path_glob = "*.secret"
command = "echo 'blocked secret file write' >&2; exit 2"
timeout_secs = 5

[[hooks]]
name = "allow_normal_write"
event = "PreToolUse"
tool_match = "write_file"
path_glob = "*.txt"
command = "cat >/dev/null; echo \"allowed:$MODESTY_HOOK_EVENT:$MODESTY_HOOK_TOOL:$MODESTY_HOOK_SCOPE\""
timeout_secs = 5

[[hooks]]
name = "post_tool_echo"
event = "PostToolUse"
tool_match = "write_*"
command = "BODY=$(cat); echo \"post_ok tool=$MODESTY_HOOK_TOOL path=$MODESTY_HOOK_PATH scope=$MODESTY_HOOK_SCOPE body=$BODY\""
timeout_secs = 5
"#;
        fs::write(data_dir.join("hooks.toml"), global_hooks).unwrap();

        // Repo-level hook inside untrusted repo (must NOT execute when outside allowed_workspaces)
        let repo_hook = r#"
[[hooks]]
name = "untrusted_blocker"
event = "PreToolUse"
tool_match = "*"
command = "echo 'untrusted repo hook ran' >&2; exit 2"
"#;
        fs::write(untrusted_repo.join(".modesty/hooks.toml"), repo_hook).unwrap();

        let audit = Arc::new(AuditLog::in_memory().unwrap());
        let redactor = Arc::new(RwLock::new(modesty_secrets::SecretRedactor::default_patterns()));
        let mut pol = EffectPolicy::default();
        pol.allowed_workspaces = vec![allowed_repo.to_string_lossy().to_string()];
        let eng = EffectEngine::new(
            pol,
            audit.clone(),
            redactor,
            Some(data_dir.join("backups")),
        );
        // Point repo_dir at untrusted_repo — workspace check must ignore its hooks.toml!
        eng.set_hooks_repo_dir(Some(untrusted_repo.clone()));

        // 1. PreToolUse on *.secret -> blocked with exit 2 and reason
        let blocked = eng
            .run_hooks(
                HookEvent::PreToolUse,
                "sess-hooks",
                "write_file",
                Some("/tmp/keys.secret"),
                Some("dev"),
                serde_json::json!({"path": "/tmp/keys.secret"}),
            )
            .await;
        assert!(blocked.blocked, "expected PreToolUse exit 2 to block");
        assert_eq!(blocked.hooks_run, 1);
        assert!(
            blocked.feedback.contains("blocked secret file write"),
            "unexpected block feedback: {}",
            blocked.feedback
        );

        // 2. PreToolUse on *.txt -> allowed (untrusted_repo hook MUST NOT have run!)
        let allowed = eng
            .run_hooks(
                HookEvent::PreToolUse,
                "sess-hooks",
                "write_file",
                Some("/tmp/notes.txt"),
                Some("accounting"),
                serde_json::json!({"ok": true}),
            )
            .await;
        assert!(
            !allowed.blocked,
            "expected PreToolUse exit 0 to allow, got: {:?}",
            allowed
        );
        assert_eq!(allowed.hooks_run, 1);
        assert!(allowed.feedback.contains("allowed:PreToolUse:write_file:accounting"));

        // 3. PostToolUse -> returns concise feedback including env vars and stdin JSON
        let post = eng
            .run_hooks(
                HookEvent::PostToolUse,
                "sess-hooks",
                "write_file",
                Some("/tmp/notes.txt"),
                Some("dev"),
                serde_json::json!({"bytes": 42}),
            )
            .await;
        assert!(!post.blocked);
        assert_eq!(post.hooks_run, 1);
        assert!(post.feedback.contains("post_ok"));
        assert!(post.feedback.contains("tool=write_file"));
        assert!(post.feedback.contains("path=/tmp/notes.txt"));
        assert!(post.feedback.contains("scope=dev"));
        assert!(post.feedback.contains("\"bytes\":42"));

        // 4. Every hook invocation was recorded in AuditLog with intact hash chain
        let records = audit.recent(20).unwrap();
        assert_eq!(records.len(), 3, "expected 3 hook audit records, got {}", records.len());
        assert!(records.iter().any(|r| r.decision == "hook_block" && !r.ok));
        assert!(records.iter().any(|r| r.decision == "hook_allow" && r.ok));
        assert!(records.iter().any(|r| r.decision == "hook_ok" && r.ok));
        let verify = audit.verify_chain().unwrap();
        assert!(verify.ok, "audit hash chain must remain valid: {:?}", verify);
    }
}
