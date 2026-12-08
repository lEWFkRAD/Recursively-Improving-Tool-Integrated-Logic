//! Durable subagent run persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::Utc;
use rusqlite::params;

use crate::subagents::{SubagentDetail, SubagentInfo, SubagentTraceEvent};

use super::{ChatMessage, SessionStore};

impl SessionStore {
    pub async fn save_subagent_run(
        &self,
        info: &SubagentInfo,
        events: &[SubagentTraceEvent],
        messages: &[ChatMessage],
    ) -> Result<()> {
        let now = if info.updated_at.is_empty() {
            Utc::now().to_rfc3339()
        } else {
            info.updated_at.clone()
        };
        let info_json = serde_json::to_string(info)?;
        let events_json = serde_json::to_string(events)?;
        let messages_json = serde_json::to_string(messages)?;
        let id = info.id.clone();
        let parent_session_id = info.parent_session_id.clone();
        let scope = info.scope.clone();
        self.with_conn(move |conn| {
            // Guard against out-of-order async tokio::spawn persists (e.g., an earlier
            // sync_messages snapshot with status="running" landing after finish() already
            // wrote status="done" with a newer updated_at timestamp).
            conn.execute(
                "INSERT INTO subagent_runs(id, parent_session_id, scope, info_json, events_json, messages_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                   parent_session_id = excluded.parent_session_id,
                   scope = excluded.scope,
                   info_json = excluded.info_json,
                   events_json = excluded.events_json,
                   messages_json = excluded.messages_json,
                   updated_at = excluded.updated_at
                 WHERE excluded.updated_at >= subagent_runs.updated_at",
                params![
                    id,
                    parent_session_id,
                    scope,
                    info_json,
                    events_json,
                    messages_json,
                    now
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn load_subagent_run(&self, id: &str) -> Result<Option<SubagentDetail>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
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
        })
        .await
    }

    pub async fn list_subagent_runs(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SubagentInfo>> {
        let session_id = session_id.map(ToString::to_string);
        let lim = limit.clamp(1, 200) as i64;
        self.with_conn(move |conn| {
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
                let mut stmt = conn.prepare(
                    "SELECT info_json FROM subagent_runs ORDER BY updated_at DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![lim], |r| r.get::<_, String>(0))?;
                for raw in rows.flatten() {
                    if let Ok(info) = serde_json::from_str::<SubagentInfo>(&raw) {
                        out.push(info);
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn reconcile_interrupted_subagents(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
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
        })
        .await
    }
}
