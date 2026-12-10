//! Session & message persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::Utc;
use rusqlite::params;
use uuid::Uuid;

use modesty_rsi::TirHopRecord;

use super::{
    normalize_session_origin, ChatMessage, SessionMessageEntry, SessionReadResult,
    SessionSearchHit, SessionStore, SessionSummary, SessionTurnEntry, SessionTurnTocEntry,
};

fn preview_single_line(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()));
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in text.chars() {
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(mapped);
        count += 1;
    }
    out.trim().to_string()
}

fn centered_snippet(text: &str, query: &str, max_bytes: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let lower_text = trimmed.to_ascii_lowercase();
    let lower_q = query.trim().to_ascii_lowercase();
    let needle_pos = lower_text.find(&lower_q).or_else(|| {
        lower_q
            .split_whitespace()
            .filter(|w| w.len() >= 2)
            .find_map(|w| lower_text.find(w))
    });
    let Some(pos) = needle_pos else {
        let end = trimmed.floor_char_boundary(max_bytes.min(trimmed.len()));
        return format!("{}...", &trimmed[..end]);
    };
    let half = max_bytes / 2;
    let raw_start = pos.saturating_sub(half);
    let raw_end = (raw_start + max_bytes).min(trimmed.len());
    let start = trimmed.ceil_char_boundary(raw_start);
    let end = trimmed.floor_char_boundary(raw_end);
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.push_str(&trimmed[start..end]);
    if end < trimmed.len() {
        out.push_str("...");
    }
    out
}

fn build_safe_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|tok| tok.replace('"', ""))
        .filter(|tok| !tok.is_empty())
        .map(|tok| format!("\"{tok}\""))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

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

    /// Return the wall-clock Unix timestamp (seconds) of the message immediately preceding
    /// the latest message in `session_id`, if one exists. Used by chronoception to preserve
    /// elapsed-time awareness across daemon restarts and machine sleeps.
    pub async fn previous_message_wall_time(&self, session_id: &str) -> Result<Option<f64>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT created_at FROM messages
                 WHERE session_id = ?1
                 ORDER BY id DESC
                 LIMIT 1 OFFSET 1",
            )?;
            let mut rows = stmt.query(params![session_id])?;
            if let Some(row) = rows.next()? {
                let raw: String = row.get(0)?;
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&raw) {
                    let secs = dt.timestamp() as f64
                        + (dt.timestamp_subsec_nanos() as f64 / 1_000_000_000.0);
                    return Ok(Some(secs));
                }
            }
            Ok(None)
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

    /// Search within a single session's verbatim history in `sessions.db` using FTS5
    /// (with automatic case-insensitive substring fallback for punctuation/path queries).
    /// Returns `(total_user_turns, hits)`.
    pub async fn search_session_messages(
        &self,
        session_id: &str,
        query: &str,
        limit: usize,
        include_tool_outputs: bool,
    ) -> Result<(usize, Vec<SessionSearchHit>)> {
        let sid = session_id.to_string();
        let q = query.trim().to_string();
        let cap = limit.clamp(1, 25);
        self.with_conn(move |conn| {
            // Load chronological message metadata to assign exact 1-based user turn numbers.
            let mut meta_stmt = conn.prepare_cached(
                "SELECT id, role, name, content, created_at
                 FROM messages
                 WHERE session_id = ?1
                 ORDER BY id ASC",
            )?;
            struct RowMeta {
                id: i64,
                index: usize,
                turn: usize,
                role: String,
                name: Option<String>,
                content: String,
                created_at: String,
            }
            let mut rows = Vec::new();
            let mut turn = 0usize;
            let mapped = meta_stmt.query_map(params![sid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for (idx, item) in mapped.enumerate() {
                let (id, role, name, content, created_at) = item?;
                if role == "user" {
                    turn += 1;
                }
                rows.push(RowMeta {
                    id,
                    index: idx,
                    turn,
                    role,
                    name,
                    content,
                    created_at,
                });
            }
            let total_turns = turn;
            if q.is_empty() || rows.is_empty() {
                return Ok((total_turns, Vec::new()));
            }

            let by_id: std::collections::HashMap<i64, usize> =
                rows.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
            let mut matched_indices: Vec<usize> = Vec::new();

            if let Some(fts_q) = build_safe_fts_query(&q) {
                if let Ok(mut fts_stmt) = conn.prepare(
                    "SELECT m.id
                     FROM messages m
                     JOIN messages_fts f ON f.rowid = m.id
                     WHERE m.session_id = ?1 AND messages_fts MATCH ?2
                     ORDER BY bm25(messages_fts), m.id DESC
                     LIMIT ?3",
                ) {
                    if let Ok(ids) = fts_stmt
                        .query_map(params![sid, fts_q, (cap * 4) as i64], |r| {
                            r.get::<_, i64>(0)
                        })
                    {
                        for id in ids.flatten() {
                            if let Some(&pos) = by_id.get(&id) {
                                let row = &rows[pos];
                                if !include_tool_outputs && row.role == "tool" {
                                    continue;
                                }
                                if !matched_indices.contains(&pos) {
                                    matched_indices.push(pos);
                                    if matched_indices.len() >= cap {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Fallback to case-insensitive substring/token scan for paths, symbols, or partial matches.
            if matched_indices.is_empty() {
                let q_lower = q.to_ascii_lowercase();
                let words: Vec<&str> = q_lower
                    .split_whitespace()
                    .filter(|w| !w.is_empty())
                    .collect();
                for (pos, row) in rows.iter().enumerate().rev() {
                    if !include_tool_outputs && row.role == "tool" {
                        continue;
                    }
                    let hay = row.content.to_ascii_lowercase();
                    let is_match = hay.contains(&q_lower)
                        || (words.len() > 1 && words.iter().all(|w| hay.contains(w)));
                    if is_match {
                        matched_indices.push(pos);
                        if matched_indices.len() >= cap {
                            break;
                        }
                    }
                }
            }

            let hits = matched_indices
                .into_iter()
                .map(|pos| {
                    let row = &rows[pos];
                    SessionSearchHit {
                        turn: row.turn,
                        message_index: row.index,
                        role: row.role.clone(),
                        name: row.name.clone(),
                        created_at: row.created_at.clone(),
                        snippet: centered_snippet(&row.content, &q, 260),
                    }
                })
                .collect();
            Ok((total_turns, hits))
        })
        .await
    }

    /// Read a compact Turn Map (TOC) when `start_turn` is `None`, or verbatim messages for
    /// 1-based user turns `start_turn..=end_turn` from `sessions.db`.
    pub async fn read_session_turns(
        &self,
        session_id: &str,
        start_turn: Option<usize>,
        end_turn: Option<usize>,
        include_tool_outputs: bool,
        max_chars: usize,
    ) -> Result<SessionReadResult> {
        let sid = session_id.to_string();
        let budget = max_chars.clamp(1_000, 32_000);
        self.with_conn(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT role, name, content, created_at
                 FROM messages
                 WHERE session_id = ?1
                 ORDER BY id ASC",
            )?;
            let mut grouped: Vec<SessionTurnEntry> = Vec::new();
            let mut total_messages = 0usize;
            let mut current_turn = 0usize;
            let rows = stmt.query_map(params![sid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for item in rows {
                let (role, name, content, created_at) = item?;
                let idx = total_messages;
                total_messages += 1;
                if role == "user" {
                    current_turn += 1;
                    grouped.push(SessionTurnEntry {
                        turn: current_turn,
                        created_at: created_at.clone(),
                        messages: Vec::new(),
                    });
                } else if grouped.is_empty() {
                    grouped.push(SessionTurnEntry {
                        turn: 0,
                        created_at: created_at.clone(),
                        messages: Vec::new(),
                    });
                }
                if let Some(entry) = grouped.last_mut() {
                    entry.messages.push(SessionMessageEntry {
                        index: idx,
                        role,
                        name,
                        created_at,
                        content,
                    });
                }
            }
            let total_turns = current_turn;

            let Some(start) = start_turn else {
                let mut toc = Vec::new();
                let mut used = 0usize;
                let mut truncated = false;
                for t in &grouped {
                    if t.turn == 0 {
                        continue;
                    }
                    let user_preview = t
                        .messages
                        .iter()
                        .find(|m| m.role == "user")
                        .map(|m| preview_single_line(&m.content, 140))
                        .unwrap_or_default();
                    let assistant_preview = t
                        .messages
                        .iter()
                        .rev()
                        .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
                        .map(|m| preview_single_line(&m.content, 140))
                        .unwrap_or_default();
                    let tool_outputs = t.messages.iter().filter(|m| m.role == "tool").count();
                    let est = user_preview.len() + assistant_preview.len() + 64;
                    if used + est > budget && !toc.is_empty() {
                        truncated = true;
                        break;
                    }
                    used += est;
                    toc.push(SessionTurnTocEntry {
                        turn: t.turn,
                        created_at: t.created_at.clone(),
                        user_preview,
                        assistant_preview,
                        tool_outputs,
                    });
                }
                return Ok(SessionReadResult {
                    mode: "toc".to_string(),
                    total_turns,
                    total_messages,
                    truncated,
                    toc,
                    turns: Vec::new(),
                });
            };

            let end = end_turn.unwrap_or(start).max(start);
            let mut out_turns = Vec::new();
            let mut used = 0usize;
            let mut truncated = false;
            for t in grouped {
                if t.turn < start || t.turn > end {
                    continue;
                }
                let mut kept_msgs = Vec::new();
                for mut m in t.messages {
                    if !include_tool_outputs && m.role == "tool" {
                        continue;
                    }
                    if m.role == "assistant" && m.content.trim().is_empty() {
                        continue;
                    }
                    if used >= budget {
                        truncated = true;
                        break;
                    }
                    let rem = budget.saturating_sub(used);
                    if m.content.len() > rem {
                        let cut = m.content.floor_char_boundary(rem);
                        m.content = format!("{}... [truncated at max_chars]", &m.content[..cut]);
                        truncated = true;
                    }
                    used += m.content.len() + 48;
                    kept_msgs.push(m);
                }
                out_turns.push(SessionTurnEntry {
                    turn: t.turn,
                    created_at: t.created_at,
                    messages: kept_msgs,
                });
                if truncated {
                    break;
                }
            }

            Ok(SessionReadResult {
                mode: "turns".to_string(),
                total_turns,
                total_messages,
                truncated,
                toc: Vec::new(),
                turns: out_turns,
            })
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
