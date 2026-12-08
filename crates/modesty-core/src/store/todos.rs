//! Session todos persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::Utc;
use rusqlite::params;

use crate::events::TodoItem;

use super::SessionStore;

impl SessionStore {
    pub async fn save_session_todos(&self, session_id: &str, items: &[TodoItem]) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let items_json = serde_json::to_string(items)?;
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO session_todos(session_id, items_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(session_id) DO UPDATE SET items_json = excluded.items_json, updated_at = excluded.updated_at",
                params![session_id, items_json, now],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_session_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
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
        })
        .await
    }

    pub async fn clear_session_todos(&self, session_id: &str) -> Result<()> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM session_todos WHERE session_id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
        .await
    }
}
