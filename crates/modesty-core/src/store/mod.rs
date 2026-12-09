//! Async-safe SQLite + FTS5 session store organized into logical repositories:
//! - [`sessions`]: session lifecycle, messages, FTS5 search, scope/persona/external_key
//! - [`sentinel`]: ambient sentinel cases & deduplication
//! - [`todos`]: per-session todo checklist persistence
//! - [`subagents`]: durable subagent run trace & restart reconciliation
//!
//! All synchronous `rusqlite` calls run on Tokio's blocking thread pool via
//! [`SessionStore::with_conn`] so async worker threads are never blocked by WAL
//! checkpoints or `busy_timeout`.

mod sentinel;
mod sessions;
mod subagents;
mod todos;

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Messages / sessions
// ---------------------------------------------------------------------------

pub use modesty_llm::ChatMessage;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSearchHit {
    pub turn: usize,
    pub message_index: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub created_at: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurnTocEntry {
    pub turn: usize,
    pub created_at: String,
    pub user_preview: String,
    pub assistant_preview: String,
    pub tool_outputs: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMessageEntry {
    pub index: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub created_at: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurnEntry {
    pub turn: usize,
    pub created_at: String,
    pub messages: Vec<SessionMessageEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionReadResult {
    pub mode: String,
    pub total_turns: usize,
    pub total_messages: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toc: Vec<SessionTurnTocEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<SessionTurnEntry>,
}

// ---------------------------------------------------------------------------
// Session store (SQLite + FTS5) backed by spawn_blocking
// ---------------------------------------------------------------------------

#[derive(Clone)]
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

    /// Execute a synchronous SQLite closure on Tokio's blocking pool so async worker
    /// threads are never stalled by SQLite I/O or `busy_timeout`.
    pub(crate) async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut guard)
        })
        .await
        .context("session store blocking task panicked")?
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
}
