use modesty_effects::sha256_hex;
use modesty_rsi::TirHopRecord;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::desk::{NewSentinelCase, SentinelCase};
use crate::events::TodoItem;
use crate::subagents::{SubagentDetail, SubagentInfo, SubagentTraceEvent};

// ---------------------------------------------------------------------------
// Messages / sessions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    /// Optional image data URLs (e.g. `data:image/jpeg;base64,...`) attached to this message.
    /// Serialized as OpenAI-style content parts when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
    /// Structured TIR hops (including parallel batch metadata) executed during this assistant turn.
    /// Persisted in `sessions.db` for faithful reload and UI rendering; stripped before provider replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tir_hops: Option<Vec<TirHopRecord>>,
}

impl Serialize for ChatMessage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", &self.role)?;
        match &self.images {
            Some(imgs) if !imgs.is_empty() => {
                let mut parts = Vec::with_capacity(imgs.len() + 1);
                parts.push(json!({"type": "text", "text": self.content}));
                for url in imgs {
                    parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
                map.serialize_entry("content", &parts)?;
            }
            _ => map.serialize_entry("content", &self.content)?,
        }
        if let Some(r) = &self.reasoning_content {
            map.serialize_entry("reasoning_content", r)?;
        }
        if let Some(t) = &self.tool_call_id {
            map.serialize_entry("tool_call_id", t)?;
        }
        if let Some(n) = &self.name {
            map.serialize_entry("name", n)?;
        }
        if let Some(tc) = &self.tool_calls {
            map.serialize_entry("tool_calls", tc)?;
        }
        if let Some(hops) = &self.tir_hops {
            if !hops.is_empty() {
                map.serialize_entry("tir_hops", hops)?;
            }
        }
        map.end()
    }
}

/// Maximum length (in Unicode scalar values) stored for a session's client origin label.
pub(crate) const MAX_SESSION_ORIGIN_CHARS: usize = 128;

/// Clean an optional client-supplied session origin label (e.g. machine hostname).
/// Strips control characters, collapses whitespace, caps length, and returns `None` when empty.
pub fn normalize_session_origin(raw: Option<&str>) -> Option<String> {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw?.chars() {
        if ch.is_control() {
            if ch.is_whitespace() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        out.push(ch);
        prev_space = false;
    }
    let capped: String = out.trim().chars().take(MAX_SESSION_ORIGIN_CHARS).collect();
    let trimmed = capped.trim_end();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: usize,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
}

// ---------------------------------------------------------------------------
// Session store (SQLite + FTS5)
// ---------------------------------------------------------------------------

pub struct SessionStore {
    pub(crate) conn: Arc<Mutex<Connection>>,
}

impl SessionStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -8000;
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA journal_size_limit = 8388608;
             PRAGMA wal_checkpoint(PASSIVE);",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                reasoning_content TEXT,
                tool_call_id TEXT,
                name TEXT,
                tool_calls TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id)
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id, id);
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC);
            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                content='messages',
                content_rowid='id'
            );
            CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
            END;
            CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
            END;
            CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
                INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
            END;
            CREATE TABLE IF NOT EXISTS sentinel_cases (
                id TEXT PRIMARY KEY,
                issue_hash TEXT NOT NULL,
                source TEXT NOT NULL,
                title TEXT NOT NULL,
                summary TEXT NOT NULL,
                proof TEXT NOT NULL,
                repo_path TEXT,
                diff TEXT,
                melange_recording TEXT,
                severity TEXT NOT NULL DEFAULT 'warn',
                status TEXT NOT NULL DEFAULT 'open',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                resolution_note TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_sentinel_hash ON sentinel_cases(issue_hash, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sentinel_status ON sentinel_cases(status, updated_at DESC);
            CREATE TABLE IF NOT EXISTS session_todos (
                session_id TEXT PRIMARY KEY,
                items_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS subagent_runs (
                id TEXT PRIMARY KEY,
                parent_session_id TEXT NOT NULL,
                scope TEXT,
                info_json TEXT NOT NULL,
                events_json TEXT NOT NULL,
                messages_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_subagent_runs_session ON subagent_runs(parent_session_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_subagent_runs_updated ON subagent_runs(updated_at DESC);",
        )?;
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN reasoning_content TEXT", []);
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN images TEXT", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN scope TEXT", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN persona TEXT", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN external_key TEXT", []);
        // The origin column is written by every session insert, so a
        // failed migration must surface here instead of silently degrading
        // session creation at runtime. Only the expected re-run case (the
        // column is already present) is ignored, like the ALTERs above.
        match conn.execute("ALTER TABLE sessions ADD COLUMN origin TEXT", []) {
            Ok(_) => {}
            Err(e) if e.to_string().contains("duplicate column name") => {}
            Err(e) => return Err(e.into()),
        }
        match conn.execute("ALTER TABLE messages ADD COLUMN tir_hops TEXT", []) {
            Ok(_) => {}
            Err(e) if e.to_string().contains("duplicate column name") => {}
            Err(e) => return Err(e.into()),
        }
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_sessions_external_key ON sessions(external_key)",
            [],
        );
        Ok(())
    }

    pub async fn create_session(&self, title: &str) -> Result<String> {
        self.create_session_with_origin(title, None).await
    }

    pub async fn create_session_with_origin(
        &self,
        title: &str,
        origin: Option<&str>,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let cleaned_origin = normalize_session_origin(origin);
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO sessions(id, title, created_at, updated_at, origin) VALUES (?1, ?2, ?3, ?3, ?4)",
        )?;
        stmt.execute(params![id, title, now, cleaned_origin])?;
        Ok(id)
    }

    pub async fn append_message(&self, session_id: &str, msg: &ChatMessage) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let tool_calls_str = msg.tool_calls.as_ref().map(|v| v.to_string());
        let images_str = msg
            .images
            .as_ref()
            .map(|imgs| serde_json::to_string(imgs).unwrap_or_default());
        let tir_hops_str = msg
            .tir_hops
            .as_ref()
            .filter(|h| !h.is_empty())
            .and_then(|hops| serde_json::to_string(hops).ok());
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction()?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO messages(session_id, role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            ins.execute(params![
                session_id,
                msg.role,
                msg.content,
                msg.reasoning_content,
                msg.tool_call_id,
                msg.name,
                tool_calls_str,
                images_str,
                tir_hops_str,
                now,
            ])?;
        }
        {
            let mut upd = tx.prepare_cached("UPDATE sessions SET updated_at = ?1 WHERE id = ?2")?;
            upd.execute(params![now, session_id])?;
        }
        // Auto-title session from the first user prompt (single bounded allocation)
        if msg.role == "user" {
            let mut cleaned = String::with_capacity(48);
            let mut chars_taken = 0usize;
            for word in msg.content.split_whitespace() {
                if chars_taken >= 44 {
                    break;
                }
                if !cleaned.is_empty() {
                    cleaned.push(' ');
                    chars_taken += 1;
                }
                for ch in word.chars() {
                    if chars_taken >= 44 {
                        break;
                    }
                    cleaned.push(ch);
                    chars_taken += 1;
                }
            }
            if !cleaned.is_empty() {
                if let Ok(mut title_stmt) = tx.prepare_cached(
                    "UPDATE sessions SET title = ?1 WHERE id = ?2 AND (title = '' OR title = 'New session')",
                ) {
                    let _ = title_stmt.execute(params![cleaned, session_id]);
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub async fn get_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "SELECT role, content, reasoning_content, tool_call_id, name, tool_calls, images, tir_hops FROM messages
             WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let tool_calls_raw: Option<String> = r.get(5)?;
            let images_raw: Option<String> = r.get(6)?;
            let tir_hops_raw: Option<String> = r.get(7)?;
            let images = images_raw
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                .filter(|v| !v.is_empty());
            let tir_hops = tir_hops_raw
                .and_then(|s| serde_json::from_str::<Vec<TirHopRecord>>(&s).ok())
                .filter(|v| !v.is_empty());
            Ok(ChatMessage {
                role: r.get(0)?,
                content: r.get(1)?,
                reasoning_content: r.get(2)?,
                tool_call_id: r.get(3)?,
                name: r.get(4)?,
                tool_calls: tool_calls_raw.and_then(|s| serde_json::from_str(&s).ok()),
                images,
                tir_hops,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "SELECT s.id, s.title, s.updated_at, COUNT(m.id), s.scope, s.origin
             FROM sessions s LEFT JOIN messages m ON m.session_id = s.id
             GROUP BY s.id ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let origin = r
                .get::<_, Option<String>>(5)?
                .and_then(|v| normalize_session_origin(Some(&v)));
            Ok(SessionSummary {
                id: r.get(0)?,
                title: r.get(1)?,
                updated_at: r.get(2)?,
                message_count: r.get::<_, i64>(3)? as usize,
                scope: r.get(4)?,
                origin,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub async fn search(&self, query: &str) -> Result<Vec<SessionSummary>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT s.id, s.title, s.updated_at, COUNT(m.id), s.scope, s.origin
             FROM sessions s
             JOIN messages m ON m.session_id = s.id
             JOIN messages_fts f ON f.rowid = m.id
             WHERE messages_fts MATCH ?1
             GROUP BY s.id
             ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt.query_map(params![query], |r| {
            let origin = r
                .get::<_, Option<String>>(5)?
                .and_then(|v| normalize_session_origin(Some(&v)));
            Ok(SessionSummary {
                id: r.get(0)?,
                title: r.get(1)?,
                updated_at: r.get(2)?,
                message_count: r.get::<_, i64>(3)? as usize,
                scope: r.get(4)?,
                origin,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub async fn set_session_scope(&self, session_id: &str, scope: Option<&str>) -> Result<bool> {
        let cleaned = scope.map(str::trim).filter(|s| !s.is_empty());
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sessions SET scope = ?1, updated_at = ?2 WHERE id = ?3",
            params![cleaned, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(n > 0)
    }

    pub async fn get_session_scope(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT scope FROM sessions WHERE id = ?1")?;
        let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
        match res {
            Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn set_session_persona(
        &self,
        session_id: &str,
        persona: Option<&str>,
    ) -> Result<bool> {
        let cleaned = persona.map(str::trim).filter(|s| !s.is_empty());
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sessions SET persona = ?1, updated_at = ?2 WHERE id = ?3",
            params![cleaned, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(n > 0)
    }

    pub async fn get_session_persona(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT persona FROM sessions WHERE id = ?1")?;
        let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
        match res {
            Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Resolve a durable session ID for an external caller key (e.g. Kindle Scribe thread key),
    /// creating a new session row if none exists yet. Survives daemon restarts so multi-day
    /// journaling threads keep uninterrupted continuity.
    pub async fn get_or_create_by_external_key(
        &self,
        external_key: &str,
        default_title: &str,
    ) -> Result<(String, bool)> {
        let key = external_key.trim();
        if key.is_empty() {
            let id = self.create_session(default_title).await?;
            return Ok((id, true));
        }
        let conn = self.conn.lock().await;
        let existing: std::result::Result<String, rusqlite::Error> = conn.query_row(
            "SELECT id FROM sessions WHERE external_key = ?1 ORDER BY updated_at DESC LIMIT 1",
            params![key],
            |r| r.get(0),
        );
        if let Ok(id) = existing {
            return Ok((id, false));
        }
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO sessions(id, title, created_at, updated_at, external_key) VALUES (?1, ?2, ?3, ?3, ?4)",
        )?;
        stmt.execute(params![id, default_title, now, key])?;
        Ok((id, true))
    }

    pub async fn session_exists(&self, session_id: &str) -> Result<bool> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?;
        match stmt.query_row(params![trimmed], |r| r.get::<_, i64>(0)) {
            Ok(_) => Ok(true),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn get_session_title(&self, session_id: &str) -> Result<Option<String>> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare_cached("SELECT title FROM sessions WHERE id = ?1")?;
        match stmt.query_row(params![trimmed], |r| r.get::<_, Option<String>>(0)) {
            Ok(t) => Ok(t.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn get_session_message_count(&self, session_id: &str) -> Result<usize> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let conn = self.conn.lock().await;
        let mut stmt =
            conn.prepare_cached("SELECT COUNT(*) FROM messages WHERE session_id = ?1")?;
        let n: i64 = stmt.query_row(params![trimmed], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    pub async fn upsert_sentinel_case(
        &self,
        input: NewSentinelCase,
    ) -> Result<(SentinelCase, bool)> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let source = if input.source.trim().is_empty() {
            "code".to_string()
        } else {
            input.source.trim().to_ascii_lowercase()
        };
        let severity = input
            .severity
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("warn")
            .to_ascii_lowercase();
        let issue_hash = input
            .issue_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                let basis = format!(
                    "{}|{}|{}",
                    source,
                    input.title.trim(),
                    input.repo_path.as_deref().unwrap_or("")
                );
                sha256_hex(basis.as_bytes())[..16].to_string()
            });

        let conn = self.conn.lock().await;
        // Deduplicate by issue_hash:
        // 1) If an open case already exists for this issue_hash, always update it in place
        //    (never spawn duplicate open rows every 15 minutes).
        // 2) For recently resolved/dismissed cases, honor a 15-minute cooldown before reopening.
        let existing: Option<SentinelCase> = conn
            .query_row(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE issue_hash = ?1 ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 1",
                params![&issue_hash],
                Self::row_to_sentinel_case,
            )
            .ok();

        if let Some(prev) = existing {
            let within_cooldown = chrono::DateTime::parse_from_rfc3339(&prev.updated_at)
                .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds() < 900)
                .unwrap_or(false);
            if prev.status == "open" {
                let next_summary = if input.summary.trim().is_empty() {
                    prev.summary.clone()
                } else {
                    input.summary.clone()
                };
                let next_proof = if input.proof.trim().is_empty() {
                    prev.proof.clone()
                } else {
                    input.proof.clone()
                };
                let next_diff = input.diff.or(prev.diff.clone());
                let next_rec = input.melange_recording.or(prev.melange_recording.clone());
                conn.execute(
                    "UPDATE sentinel_cases SET summary = ?1, proof = ?2, diff = ?3, melange_recording = ?4, updated_at = ?5 WHERE id = ?6",
                    params![next_summary, next_proof, next_diff, next_rec, now_str, prev.id],
                )?;
                let updated = conn.query_row(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases WHERE id = ?1",
                    params![prev.id],
                    Self::row_to_sentinel_case,
                )?;
                return Ok((updated, false));
            }
            if within_cooldown {
                return Ok((prev, false));
            }
        }

        let case = SentinelCase {
            id: Uuid::new_v4().to_string(),
            issue_hash,
            source,
            title: input.title,
            summary: input.summary,
            proof: input.proof,
            repo_path: input.repo_path,
            diff: input.diff,
            melange_recording: input.melange_recording,
            severity,
            status: "open".to_string(),
            created_at: now_str.clone(),
            updated_at: now_str,
            resolution_note: None,
        };
        conn.execute(
            "INSERT INTO sentinel_cases (id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                case.id,
                case.issue_hash,
                case.source,
                case.title,
                case.summary,
                case.proof,
                case.repo_path,
                case.diff,
                case.melange_recording,
                case.severity,
                case.status,
                case.created_at,
                case.updated_at,
                case.resolution_note,
            ],
        )?;
        Ok((case, true))
    }

    pub async fn list_sentinel_cases(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<SentinelCase>> {
        let conn = self.conn.lock().await;
        let mut out = Vec::new();
        if let Some(status) = status_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = conn.prepare_cached(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE status = ?1 ORDER BY updated_at DESC LIMIT 100",
            )?;
            let rows = stmt.query_map(params![status], Self::row_to_sentinel_case)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([], Self::row_to_sentinel_case)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub async fn get_sentinel_case(&self, id: &str) -> Result<Option<SentinelCase>> {
        let conn = self.conn.lock().await;
        let res = conn.query_row(
            "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
             FROM sentinel_cases WHERE id = ?1",
            params![id],
            Self::row_to_sentinel_case,
        );
        match res {
            Ok(c) => Ok(Some(c)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn update_sentinel_case_status(
        &self,
        id: &str,
        status: &str,
        resolution_note: Option<&str>,
    ) -> Result<Option<SentinelCase>> {
        let now_str = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sentinel_cases SET status = ?1, resolution_note = ?2, updated_at = ?3 WHERE id = ?4",
            params![status, resolution_note, now_str, id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let updated = conn.query_row(
            "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
             FROM sentinel_cases WHERE id = ?1",
            params![id],
            Self::row_to_sentinel_case,
        )?;
        Ok(Some(updated))
    }

    fn row_to_sentinel_case(r: &rusqlite::Row<'_>) -> rusqlite::Result<SentinelCase> {
        Ok(SentinelCase {
            id: r.get(0)?,
            issue_hash: r.get(1)?,
            source: r.get(2)?,
            title: r.get(3)?,
            summary: r.get(4)?,
            proof: r.get(5)?,
            repo_path: r.get(6)?,
            diff: r.get(7)?,
            melange_recording: r.get(8)?,
            severity: r.get(9)?,
            status: r.get(10)?,
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
            resolution_note: r.get(13)?,
        })
    }

    pub async fn rename_session(&self, session_id: &str, title: &str) -> Result<bool> {
        let cleaned = title.trim();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![cleaned, Utc::now().to_rfc3339(), session_id],
        )?;
        Ok(n > 0)
    }

    /// Update a session's title only if it is still empty, `"New session"`, or matches
    /// `expected_current` (the initial truncated placeholder). Does not bump `updated_at`
    /// so background model-generated naming never reorders threads or overwrites manual renames.
    pub async fn rename_session_if_unchanged(
        &self,
        session_id: &str,
        expected_current: &str,
        new_title: &str,
    ) -> Result<bool> {
        let cleaned = new_title.trim();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().await;
        let n = conn.execute(
            "UPDATE sessions SET title = ?1
             WHERE id = ?2 AND (title = '' OR title = 'New session' OR title = ?3)",
            params![cleaned, session_id, expected_current],
        )?;
        Ok(n > 0)
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<bool> {
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM session_todos WHERE session_id = ?1",
            params![session_id],
        )?;
        // Deleting from `messages` fires the external-content FTS5 `messages_ad` trigger,
        // removing indexed rows via `VALUES('delete', old.id, old.content)` cleanly.
        tx.execute(
            "DELETE FROM messages WHERE session_id = ?1",
            params![session_id],
        )?;
        let n = tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    pub async fn save_session_todos(&self, session_id: &str, items: &[TodoItem]) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let items_json = serde_json::to_string(items)?;
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO session_todos(session_id, items_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET items_json = excluded.items_json, updated_at = excluded.updated_at",
            params![session_id, items_json, now],
        )?;
        Ok(())
    }

    pub async fn get_session_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        let conn = self.conn.lock().await;
        let res = conn.query_row(
            "SELECT items_json FROM session_todos WHERE session_id = ?1",
            params![session_id],
            |r| r.get::<_, String>(0),
        );
        match res {
            Ok(raw) => Ok(serde_json::from_str::<Vec<TodoItem>>(&raw).unwrap_or_default()),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn clear_session_todos(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock().await;
        conn.execute(
            "DELETE FROM session_todos WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    pub async fn save_subagent_run(
        &self,
        info: &SubagentInfo,
        events: &[SubagentTraceEvent],
        messages: &[ChatMessage],
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let info_json = serde_json::to_string(info)?;
        let events_json = serde_json::to_string(events)?;
        let messages_json = serde_json::to_string(messages)?;
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO subagent_runs(id, parent_session_id, scope, info_json, events_json, messages_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               parent_session_id = excluded.parent_session_id,
               scope = excluded.scope,
               info_json = excluded.info_json,
               events_json = excluded.events_json,
               messages_json = excluded.messages_json,
               updated_at = excluded.updated_at",
            params![
                info.id,
                info.parent_session_id,
                info.scope,
                info_json,
                events_json,
                messages_json,
                now
            ],
        )?;
        Ok(())
    }

    pub async fn load_subagent_run(&self, id: &str) -> Result<Option<SubagentDetail>> {
        let conn = self.conn.lock().await;
        let res = conn.query_row(
            "SELECT info_json, events_json, messages_json FROM subagent_runs WHERE id = ?1",
            params![id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        );
        match res {
            Ok((info_raw, events_raw, msgs_raw)) => {
                let info = serde_json::from_str::<SubagentInfo>(&info_raw)?;
                let events = serde_json::from_str::<Vec<SubagentTraceEvent>>(&events_raw)
                    .unwrap_or_default();
                let messages =
                    serde_json::from_str::<Vec<ChatMessage>>(&msgs_raw).unwrap_or_default();
                Ok(Some(SubagentDetail {
                    info,
                    events,
                    messages,
                    live_reasoning: String::new(),
                    live_content: String::new(),
                }))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn list_subagent_runs(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SubagentInfo>> {
        let conn = self.conn.lock().await;
        let lim = limit.clamp(1, 200) as i64;
        let mut out = Vec::new();
        if let Some(sid) = session_id {
            let mut stmt = conn.prepare(
                "SELECT info_json FROM subagent_runs WHERE parent_session_id = ?1 ORDER BY updated_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![sid, lim], |r| r.get::<_, String>(0))?;
            for raw in rows.flatten() {
                if let Ok(info) = serde_json::from_str::<SubagentInfo>(&raw) {
                    out.push(info);
                }
            }
        } else {
            let mut stmt = conn
                .prepare("SELECT info_json FROM subagent_runs ORDER BY updated_at DESC LIMIT ?1")?;
            let rows = stmt.query_map(params![lim], |r| r.get::<_, String>(0))?;
            for raw in rows.flatten() {
                if let Ok(info) = serde_json::from_str::<SubagentInfo>(&raw) {
                    out.push(info);
                }
            }
        }
        Ok(out)
    }

    pub async fn reconcile_interrupted_subagents(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare(
            "SELECT id, info_json FROM subagent_runs WHERE info_json LIKE '%\"status\":\"running\"%' OR info_json LIKE '%\"status\":\"paused\"%'",
        )?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .flatten()
            .collect();
        drop(stmt);
        let mut count = 0usize;
        for (id, raw) in rows {
            if let Ok(mut info) = serde_json::from_str::<SubagentInfo>(&raw) {
                if info.status == "running" || info.status == "paused" {
                    info.status = "interrupted".to_string();
                    info.last_activity = "interrupted by restart".to_string();
                    info.updated_at = now.clone();
                    if info.summary.is_empty() {
                        info.summary = "Subagent was interrupted when Modesty restarted. Send a follow-up message to resume it.".to_string();
                    }
                    if let Ok(updated_json) = serde_json::to_string(&info) {
                        let _ = conn.execute(
                            "UPDATE subagent_runs SET info_json = ?1, updated_at = ?2 WHERE id = ?3",
                            params![updated_json, now, id],
                        );
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    }
}
