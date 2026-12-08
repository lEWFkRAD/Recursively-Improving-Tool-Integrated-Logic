//! Session & message persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::Utc;
use rusqlite::params;
use uuid::Uuid;

use modesty_rsi::TirHopRecord;

use super::{normalize_session_origin, ChatMessage, SessionStore, SessionSummary};

impl SessionStore {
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
        let title = title.to_string();
        let id_ret = id.clone();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO sessions(id, title, created_at, updated_at, origin) VALUES (?1, ?2, ?3, ?3, ?4)",
            )?;
            stmt.execute(params![id, title, now, cleaned_origin])?;
            Ok(id_ret)
        })
        .await
    }

    pub async fn append_message(&self, session_id: &str, msg: &ChatMessage) -> Result<()> {
        let session_id = session_id.to_string();
        let msg = msg.clone();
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
        self.with_conn(move |conn| {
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
                let mut upd =
                    tx.prepare_cached("UPDATE sessions SET updated_at = ?1 WHERE id = ?2")?;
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
        })
        .await
    }

    pub async fn get_messages(&self, session_id: &str) -> Result<Vec<ChatMessage>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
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
        })
        .await
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        self.with_conn(move |conn| {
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
        })
        .await
    }

    pub async fn search(&self, query: &str) -> Result<Vec<SessionSummary>> {
        let query = query.to_string();
        self.with_conn(move |conn| {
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
        })
        .await
    }

    pub async fn set_session_scope(&self, session_id: &str, scope: Option<&str>) -> Result<bool> {
        let cleaned = scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let session_id = session_id.to_string();
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET scope = ?1, updated_at = ?2 WHERE id = ?3",
                params![cleaned, now, session_id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn get_session_scope(&self, session_id: &str) -> Result<Option<String>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT scope FROM sessions WHERE id = ?1")?;
            let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
            match res {
                Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn set_session_persona(
        &self,
        session_id: &str,
        persona: Option<&str>,
    ) -> Result<bool> {
        let cleaned = persona
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let session_id = session_id.to_string();
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET persona = ?1, updated_at = ?2 WHERE id = ?3",
                params![cleaned, now, session_id],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn get_session_persona(&self, session_id: &str) -> Result<Option<String>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT persona FROM sessions WHERE id = ?1")?;
            let res = stmt.query_row(params![session_id], |r| r.get::<_, Option<String>>(0));
            match res {
                Ok(s) => Ok(s.filter(|v| !v.trim().is_empty())),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    /// Resolve a durable session ID for an external caller key (e.g. Kindle Scribe thread key),
    /// creating a new session row if none exists yet. Survives daemon restarts so multi-day
    /// journaling threads keep uninterrupted continuity.
    pub async fn get_or_create_by_external_key(
        &self,
        external_key: &str,
        default_title: &str,
    ) -> Result<(String, bool)> {
        let key = external_key.trim().to_string();
        if key.is_empty() {
            let id = self.create_session(default_title).await?;
            return Ok((id, true));
        }
        let default_title = default_title.to_string();
        self.with_conn(move |conn| {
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
        })
        .await
    }

    pub async fn session_exists(&self, session_id: &str) -> Result<bool> {
        let trimmed = session_id.trim().to_string();
        if trimmed.is_empty() {
            return Ok(false);
        }
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?;
            match stmt.query_row(params![trimmed], |r| r.get::<_, i64>(0)) {
                Ok(_) => Ok(true),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn get_session_title(&self, session_id: &str) -> Result<Option<String>> {
        let trimmed = session_id.trim().to_string();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT title FROM sessions WHERE id = ?1")?;
            match stmt.query_row(params![trimmed], |r| r.get::<_, Option<String>>(0)) {
                Ok(t) => Ok(t.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn get_session_message_count(&self, session_id: &str) -> Result<usize> {
        let trimmed = session_id.trim().to_string();
        if trimmed.is_empty() {
            return Ok(0);
        }
        self.with_conn(move |conn| {
            let mut stmt =
                conn.prepare_cached("SELECT COUNT(*) FROM messages WHERE session_id = ?1")?;
            let n: i64 = stmt.query_row(params![trimmed], |r| r.get(0))?;
            Ok(n.max(0) as usize)
        })
        .await
    }

    pub async fn rename_session(&self, session_id: &str, title: &str) -> Result<bool> {
        let cleaned = title.trim().to_string();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let session_id = session_id.to_string();
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![cleaned, now, session_id],
            )?;
            Ok(n > 0)
        })
        .await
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
        let cleaned = new_title.trim().to_string();
        if cleaned.is_empty() {
            return Ok(false);
        }
        let session_id = session_id.to_string();
        let expected_current = expected_current.to_string();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sessions SET title = ?1
                 WHERE id = ?2 AND (title = '' OR title = 'New session' OR title = ?3)",
                params![cleaned, session_id, expected_current],
            )?;
            Ok(n > 0)
        })
        .await
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<bool> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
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
        })
        .await
    }
}
