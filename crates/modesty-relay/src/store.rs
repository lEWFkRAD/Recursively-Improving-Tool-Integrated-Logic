use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

/// A stored envelope row in the relay mailbox SQLite table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEnvelope {
    pub seq_id: i64,
    pub msg_id: String,
    pub recipient: String,
    pub sender: String,
    pub payload_json: String,
    pub payload_bytes: usize,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Outcome of attempting to enqueue an envelope into the mailbox store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Stored { seq_id: i64 },
    Duplicate,
    MailboxFull,
}

/// SQLite WAL-backed mailbox store for `modesty-relay`.
pub struct RelayStore {
    conn: Mutex<Connection>,
}

impl RelayStore {
    /// Open (or create) the SQLite WAL mailbox store at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create relay db parent dir {}", parent.display()))?;
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("open relay sqlite db at {}", path.display()))?;
        Self::init(conn)
    }

    /// Open an in-memory SQLite mailbox store (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory relay sqlite db")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .context("enable WAL mode")?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .context("set synchronous=NORMAL")?;
        conn.pragma_update(None, "busy_timeout", 5000i64)
            .context("set busy_timeout")?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS envelopes (
                seq_id        INTEGER PRIMARY KEY AUTOINCREMENT,
                msg_id        TEXT UNIQUE NOT NULL,
                recipient     TEXT NOT NULL,
                sender        TEXT NOT NULL,
                payload_json  TEXT NOT NULL,
                payload_bytes INTEGER NOT NULL,
                created_at    INTEGER NOT NULL,
                expires_at    INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_envelopes_recipient_seq
                ON envelopes (recipient, seq_id);
            CREATE INDEX IF NOT EXISTS idx_envelopes_expires_at
                ON envelopes (expires_at);",
        )
        .context("initialize relay envelopes schema")?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Enqueue an envelope for `recipient` using the current wall-clock unix timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        &self,
        recipient: &str,
        sender: &str,
        msg_id: &str,
        payload_json: &str,
        ttl_secs: u64,
        max_msgs_per_mailbox: usize,
        max_bytes_per_mailbox: usize,
    ) -> Result<EnqueueOutcome> {
        let now_ts = chrono::Utc::now().timestamp();
        self.enqueue_at(
            recipient,
            sender,
            msg_id,
            payload_json,
            ttl_secs,
            max_msgs_per_mailbox,
            max_bytes_per_mailbox,
            now_ts,
        )
    }

    /// Enqueue an envelope with an explicit `now_ts` (unix seconds) for deterministic testing.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_at(
        &self,
        recipient: &str,
        sender: &str,
        msg_id: &str,
        payload_json: &str,
        ttl_secs: u64,
        max_msgs_per_mailbox: usize,
        max_bytes_per_mailbox: usize,
        now_ts: i64,
    ) -> Result<EnqueueOutcome> {
        let payload_bytes = payload_json.len();
        let ttl_i64 = i64::try_from(ttl_secs).unwrap_or(i64::MAX);
        let expires_at = now_ts.saturating_add(ttl_i64);

        let mut conn = self.conn.lock().expect("relay store mutex poisoned");
        let tx = conn.transaction().context("begin enqueue transaction")?;

        // Idempotency check first so duplicates return Duplicate even if mailbox is now full.
        let existing: Option<i64> = tx
            .query_row(
                "SELECT seq_id FROM envelopes WHERE msg_id = ?1",
                params![msg_id],
                |row| row.get(0),
            )
            .optional()
            .context("check duplicate msg_id")?;
        if existing.is_some() {
            tx.commit().context("commit duplicate check")?;
            return Ok(EnqueueOutcome::Duplicate);
        }

        // Prune expired envelopes for this recipient before counting quota so stale rows
        // never permanently wedge a mailbox before the background sweeper runs.
        tx.execute(
            "DELETE FROM envelopes WHERE recipient = ?1 AND expires_at <= ?2",
            params![recipient, now_ts],
        )
        .context("prune expired envelopes for recipient")?;

        let (count, total_bytes): (i64, i64) = tx
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(payload_bytes), 0) FROM envelopes WHERE recipient = ?1",
                params![recipient],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .context("check recipient mailbox quota")?;

        let count_usize = usize::try_from(count).unwrap_or(usize::MAX);
        let total_bytes_usize = usize::try_from(total_bytes).unwrap_or(usize::MAX);

        if count_usize >= max_msgs_per_mailbox
            || total_bytes_usize.saturating_add(payload_bytes) > max_bytes_per_mailbox
        {
            tx.commit().context("commit quota rejection")?;
            return Ok(EnqueueOutcome::MailboxFull);
        }

        let payload_bytes_i64 = i64::try_from(payload_bytes).context("payload_bytes fits i64")?;
        tx.execute(
            "INSERT INTO envelopes (msg_id, recipient, sender, payload_json, payload_bytes, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                msg_id,
                recipient,
                sender,
                payload_json,
                payload_bytes_i64,
                now_ts,
                expires_at,
            ],
        )
        .context("insert envelope")?;

        let seq_id = tx.last_insert_rowid();
        tx.commit().context("commit enqueue")?;

        Ok(EnqueueOutcome::Stored { seq_id })
    }

    /// List pending (unexpired) envelopes for `recipient` strictly after `after_seq_id`,
    /// ordered by ascending `seq_id`, up to `limit` rows.
    pub fn list_pending(
        &self,
        recipient: &str,
        after_seq_id: i64,
        limit: usize,
    ) -> Result<Vec<StoredEnvelope>> {
        let now_ts = chrono::Utc::now().timestamp();
        self.list_pending_at(recipient, after_seq_id, limit, now_ts)
    }

    /// List pending envelopes with an explicit `now_ts` (unix seconds) for deterministic testing.
    pub fn list_pending_at(
        &self,
        recipient: &str,
        after_seq_id: i64,
        limit: usize,
        now_ts: i64,
    ) -> Result<Vec<StoredEnvelope>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.conn.lock().expect("relay store mutex poisoned");
        let mut stmt = conn
            .prepare(
                "SELECT seq_id, msg_id, recipient, sender, payload_json, payload_bytes, created_at, expires_at
                 FROM envelopes
                 WHERE recipient = ?1 AND seq_id > ?2 AND expires_at > ?3
                 ORDER BY seq_id ASC
                 LIMIT ?4",
            )
            .context("prepare list_pending query")?;

        let rows = stmt
            .query_map(params![recipient, after_seq_id, now_ts, limit_i64], |row| {
                let payload_bytes_i64: i64 = row.get(5)?;
                Ok(StoredEnvelope {
                    seq_id: row.get(0)?,
                    msg_id: row.get(1)?,
                    recipient: row.get(2)?,
                    sender: row.get(3)?,
                    payload_json: row.get(4)?,
                    payload_bytes: usize::try_from(payload_bytes_i64).unwrap_or(0),
                    created_at: row.get(6)?,
                    expires_at: row.get(7)?,
                })
            })
            .context("execute list_pending query")?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.context("read envelope row")?);
        }
        Ok(out)
    }

    /// Delete acknowledged envelopes belonging to `recipient`.
    /// Scoped strictly to `recipient` to prevent cross-mailbox deletion.
    pub fn ack(&self, recipient: &str, msg_ids: &[String]) -> Result<usize> {
        if msg_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().expect("relay store mutex poisoned");
        let tx = conn.transaction().context("begin ack transaction")?;
        let mut deleted = 0usize;
        {
            let mut stmt = tx
                .prepare("DELETE FROM envelopes WHERE recipient = ?1 AND msg_id = ?2")
                .context("prepare ack delete")?;
            for msg_id in msg_ids {
                deleted += stmt
                    .execute(params![recipient, msg_id])
                    .context("execute ack delete")?;
            }
        }
        tx.commit().context("commit ack transaction")?;
        Ok(deleted)
    }

    /// Delete all envelopes whose `expires_at <= now_ts`.
    pub fn sweep_expired(&self, now_ts: i64) -> Result<usize> {
        let conn = self.conn.lock().expect("relay store mutex poisoned");
        let deleted = conn
            .execute(
                "DELETE FROM envelopes WHERE expires_at <= ?1",
                params![now_ts],
            )
            .context("sweep expired envelopes")?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_list_ack_and_isolation() {
        let store = RelayStore::open_in_memory().unwrap();

        let o1 = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-1",
                r#"{"a":1}"#,
                3600,
                10,
                1024,
                1000,
            )
            .unwrap();
        let seq1 = match o1 {
            EnqueueOutcome::Stored { seq_id } => seq_id,
            other => panic!("expected Stored, got {other:?}"),
        };

        // Duplicate returns Duplicate
        let dup = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-1",
                r#"{"a":1}"#,
                3600,
                10,
                1024,
                1001,
            )
            .unwrap();
        assert_eq!(dup, EnqueueOutcome::Duplicate);

        // Second message for alice and one for carol
        let o2 = store
            .enqueue_at(
                "m1_alice",
                "m1_bob",
                "msg-2",
                r#"{"a":2}"#,
                3600,
                10,
                1024,
                1002,
            )
            .unwrap();
        let seq2 = match o2 {
            EnqueueOutcome::Stored { seq_id } => seq_id,
            other => panic!("expected Stored, got {other:?}"),
        };
        assert!(seq2 > seq1);

        store
            .enqueue_at(
                "m1_carol",
                "m1_bob",
                "msg-3",
                r#"{"a":3}"#,
                3600,
                10,
                1024,
                1003,
            )
            .unwrap();

        let pending = store.list_pending_at("m1_alice", 0, 100, 1005).unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].msg_id, "msg-1");
        assert_eq!(pending[1].msg_id, "msg-2");

        // after_seq_id cursor works
        let after = store.list_pending_at("m1_alice", seq1, 100, 1005).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].msg_id, "msg-2");

        // Cross-mailbox ack cannot delete alice's message
        let cross_deleted = store.ack("m1_carol", &["msg-1".to_string()]).unwrap();
        assert_eq!(cross_deleted, 0);

        // Alice can ack her own message
        let deleted = store.ack("m1_alice", &["msg-1".to_string()]).unwrap();
        assert_eq!(deleted, 1);

        let remaining = store.list_pending_at("m1_alice", 0, 100, 1005).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].msg_id, "msg-2");
    }

    #[test]
    fn quota_and_ttl_sweep() {
        let store = RelayStore::open_in_memory().unwrap();

        // Message count cap
        assert!(matches!(
            store
                .enqueue_at("m1_alice", "m1_bob", "m1", "12345", 10, 2, 1000, 100)
                .unwrap(),
            EnqueueOutcome::Stored { .. }
        ));
        assert!(matches!(
            store
                .enqueue_at("m1_alice", "m1_bob", "m2", "12345", 20, 2, 1000, 100)
                .unwrap(),
            EnqueueOutcome::Stored { .. }
        ));
        assert_eq!(
            store
                .enqueue_at("m1_alice", "m1_bob", "m3", "12345", 20, 2, 1000, 100)
                .unwrap(),
            EnqueueOutcome::MailboxFull
        );

        // Byte cap on another mailbox
        assert!(matches!(
            store
                .enqueue_at("m1_carol", "m1_bob", "c1", "123456", 60, 10, 10, 100)
                .unwrap(),
            EnqueueOutcome::Stored { .. }
        ));
        assert_eq!(
            store
                .enqueue_at("m1_carol", "m1_bob", "c2", "12345", 60, 10, 10, 100)
                .unwrap(),
            EnqueueOutcome::MailboxFull
        );

        // Sweep at t=110 deletes m1 (expires_at=110), keeps m2 (expires_at=120) and c1 (160)
        let swept = store.sweep_expired(110).unwrap();
        assert_eq!(swept, 1);

        let pending = store.list_pending_at("m1_alice", 0, 10, 110).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].msg_id, "m2");
    }
}
