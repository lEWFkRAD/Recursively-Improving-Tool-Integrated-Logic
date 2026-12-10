use std::path::Path;
use std::str::FromStr;

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::crypto::{generate_invite_token, sha256_hex};
use crate::envelope::{MessageKind, DEFAULT_MAX_HOPS};
use crate::error::{PeerError, Result};

/// Minimum seconds between autonomous sends on the same thread (spec section 6.2).
pub const THREAD_COOLDOWN_SECS: i64 = 2;
/// Hard cap on autonomous peer turns per hour globally (spec section 6.2).
pub const MAX_HOURLY_AUTO_TURNS: u32 = 20;

/// Trust tier governing how Modesty handles incoming messages from a peer (spec section 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustTier {
    #[default]
    AskFirst,
    ReadAnswer,
    Collaborate,
}

impl TrustTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AskFirst => "ask_first",
            Self::ReadAnswer => "read_answer",
            Self::Collaborate => "collaborate",
        }
    }
}

impl std::fmt::Display for TrustTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TrustTier {
    type Err = PeerError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "ask_first" => Ok(Self::AskFirst),
            "read_answer" => Ok(Self::ReadAnswer),
            "collaborate" => Ok(Self::Collaborate),
            other => Err(PeerError::InvalidEnvelope(format!(
                "unknown trust_tier '{other}'"
            ))),
        }
    }
}

/// Lifecycle status of a peer contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerStatus {
    PendingOutbound,
    PendingInbound,
    Active,
    Blocked,
}

impl PeerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PendingOutbound => "pending_outbound",
            Self::PendingInbound => "pending_inbound",
            Self::Active => "active",
            Self::Blocked => "blocked",
        }
    }
}

impl std::fmt::Display for PeerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PeerStatus {
    type Err = PeerError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending_outbound" => Ok(Self::PendingOutbound),
            "pending_inbound" => Ok(Self::PendingInbound),
            "active" => Ok(Self::Active),
            "blocked" => Ok(Self::Blocked),
            other => Err(PeerError::InvalidEnvelope(format!(
                "unknown peer status '{other}'"
            ))),
        }
    }
}

/// Direction of a stored peer message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    Inbound,
    Outbound,
}

impl MessageDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
        }
    }
}

impl FromStr for MessageDirection {
    type Err = PeerError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "inbound" => Ok(Self::Inbound),
            "outbound" => Ok(Self::Outbound),
            other => Err(PeerError::InvalidEnvelope(format!(
                "unknown message direction '{other}'"
            ))),
        }
    }
}

/// Stored peer contact row (`peer_contacts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerContact {
    pub peer_id: String,
    pub display_name: String,
    pub relay_url: String,
    pub id_pk: String,
    pub enc_pk: String,
    pub trust_tier: TrustTier,
    pub allowed_scope: Option<String>,
    pub status: PeerStatus,
    pub max_auto_hops: u8,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
}

impl PeerContact {
    /// Constructs a new `PeerContact` with safe defaults (`ask_first`, `max_auto_hops = 6`).
    pub fn new(
        peer_id: impl Into<String>,
        display_name: impl Into<String>,
        relay_url: impl Into<String>,
        id_pk: impl Into<String>,
        enc_pk: impl Into<String>,
        status: PeerStatus,
    ) -> Self {
        Self {
            peer_id: peer_id.into(),
            display_name: display_name.into(),
            relay_url: relay_url.into(),
            id_pk: id_pk.into(),
            enc_pk: enc_pk.into(),
            trust_tier: TrustTier::AskFirst,
            allowed_scope: None,
            status,
            max_auto_hops: DEFAULT_MAX_HOPS,
            created_at: Utc::now().timestamp(),
            last_seen_at: None,
        }
    }
}

/// Stored invite token row (`peer_invites`). Only the SHA-256 hash of `inv` is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRow {
    pub inv_hash: String,
    pub label: String,
    pub default_tier: TrustTier,
    pub expires_at: i64,
    pub consumed_by: Option<String>,
    pub consumed_at: Option<i64>,
}

/// Stored peer message row (`peer_messages`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMessageRow {
    pub msg_id: String,
    pub thread_id: String,
    pub peer_id: String,
    pub direction: MessageDirection,
    pub kind: MessageKind,
    pub hop: u8,
    pub status: String,
    pub subject: Option<String>,
    pub body: String,
    pub artifacts_json: String,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
}

/// Reason why autonomous replying was blocked by the loop & safety guard (spec section 6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopGuardBlock {
    ContactNotActive(PeerStatus),
    TrustTierRequiresHuman,
    HopLimitReached { hop: u8, limit: u8 },
    ThreadCooldownActive { retry_after_secs: i64 },
    HourlyGlobalCapReached { count: u32, cap: u32 },
}

impl std::fmt::Display for LoopGuardBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ContactNotActive(s) => write!(f, "contact status is '{s}', not active"),
            Self::TrustTierRequiresHuman => {
                write!(f, "contact trust_tier is ask_first (never auto-sends)")
            }
            Self::HopLimitReached { hop, limit } => {
                write!(f, "autonomous hop limit reached ({hop} >= {limit})")
            }
            Self::ThreadCooldownActive { retry_after_secs } => {
                write!(
                    f,
                    "thread cooldown active (retry after {retry_after_secs}s)"
                )
            }
            Self::HourlyGlobalCapReached { count, cap } => {
                write!(f, "hourly autonomous turn cap reached ({count} >= {cap})")
            }
        }
    }
}

/// Evaluates whether Modesty is allowed to send an autonomous reply to `contact` for an incoming
/// envelope with `hop` and `env_max_hops`, given the last autonomous send timestamp on the thread
/// and the global hourly autonomous reply count.
///
/// Enforces all spec section 6.1–6.2 hard guards:
/// - Contact must be `Active`.
/// - `TrustTier::AskFirst` never auto-replies.
/// - `hop >= min(env_max_hops, contact.max_auto_hops)` parks the thread (`needs_human`).
/// - Minimum 2-second cooldown between autonomous sends on the same thread.
/// - Hard cap of 20 autonomous peer turns per hour globally.
pub fn can_auto_reply(
    contact: &PeerContact,
    hop: u8,
    env_max_hops: u8,
    thread_last_auto_at: Option<i64>,
    hourly_auto_count: u32,
) -> std::result::Result<(), LoopGuardBlock> {
    can_auto_reply_at(
        contact,
        hop,
        env_max_hops,
        thread_last_auto_at,
        hourly_auto_count,
        Utc::now().timestamp(),
    )
}

/// Deterministic variant of [`can_auto_reply`] taking an explicit `now_unix` timestamp for tests.
pub fn can_auto_reply_at(
    contact: &PeerContact,
    hop: u8,
    env_max_hops: u8,
    thread_last_auto_at: Option<i64>,
    hourly_auto_count: u32,
    now_unix: i64,
) -> std::result::Result<(), LoopGuardBlock> {
    if contact.status != PeerStatus::Active {
        return Err(LoopGuardBlock::ContactNotActive(contact.status));
    }
    if contact.trust_tier == TrustTier::AskFirst {
        return Err(LoopGuardBlock::TrustTierRequiresHuman);
    }

    let effective_limit = env_max_hops.min(contact.max_auto_hops);
    if hop >= effective_limit {
        return Err(LoopGuardBlock::HopLimitReached {
            hop,
            limit: effective_limit,
        });
    }

    if let Some(last_at) = thread_last_auto_at {
        let elapsed = now_unix.saturating_sub(last_at);
        if elapsed < THREAD_COOLDOWN_SECS {
            return Err(LoopGuardBlock::ThreadCooldownActive {
                retry_after_secs: THREAD_COOLDOWN_SECS - elapsed.max(0),
            });
        }
    }

    if hourly_auto_count >= MAX_HOURLY_AUTO_TURNS {
        return Err(LoopGuardBlock::HourlyGlobalCapReached {
            count: hourly_auto_count,
            cap: MAX_HOURLY_AUTO_TURNS,
        });
    }

    Ok(())
}

/// SQLite WAL-backed local peer store (`peers.db`, spec section 6).
pub struct PeerStore {
    conn: Connection,
}

impl PeerStore {
    /// Opens or creates a SQLite peer store at `path` with WAL journal mode.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    /// Opens an in-memory SQLite peer store (ideal for unit tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS peer_contacts (
                peer_id       TEXT PRIMARY KEY,
                display_name  TEXT NOT NULL,
                relay_url     TEXT NOT NULL,
                id_pk         TEXT NOT NULL,
                enc_pk        TEXT NOT NULL,
                trust_tier    TEXT NOT NULL DEFAULT 'ask_first',
                allowed_scope TEXT,
                status        TEXT NOT NULL,
                max_auto_hops INTEGER NOT NULL DEFAULT 6,
                created_at    INTEGER NOT NULL,
                last_seen_at  INTEGER
            );

            CREATE TABLE IF NOT EXISTS peer_invites (
                inv_hash      TEXT PRIMARY KEY,
                label         TEXT NOT NULL,
                default_tier  TEXT NOT NULL DEFAULT 'ask_first',
                expires_at    INTEGER NOT NULL,
                consumed_by   TEXT,
                consumed_at   INTEGER
            );

            CREATE TABLE IF NOT EXISTS peer_messages (
                msg_id         TEXT PRIMARY KEY,
                thread_id      TEXT NOT NULL,
                peer_id        TEXT NOT NULL,
                direction      TEXT NOT NULL,
                kind           TEXT NOT NULL,
                hop            INTEGER NOT NULL DEFAULT 0,
                status         TEXT NOT NULL,
                subject        TEXT,
                body           TEXT NOT NULL,
                artifacts_json TEXT NOT NULL DEFAULT '[]',
                created_at     INTEGER NOT NULL,
                delivered_at   INTEGER
            );

            CREATE INDEX IF NOT EXISTS idx_peer_messages_thread
                ON peer_messages (thread_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_peer_messages_peer
                ON peer_messages (peer_id, created_at);

            CREATE TABLE IF NOT EXISTS peer_seen_msgs (
                msg_id   TEXT PRIMARY KEY,
                seen_at  INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_peer_seen_msgs_seen_at
                ON peer_seen_msgs (seen_at);
            ",
        )?;
        Ok(())
    }

    // ---- Invite management ----

    /// Mints a new 16-byte base64url invite token, stores its SHA-256 hash in `peer_invites`,
    /// and returns the raw invite token for inclusion in a `ContactCard`.
    pub fn create_invite(
        &self,
        label: &str,
        default_tier: TrustTier,
        ttl_secs: i64,
    ) -> Result<String> {
        let token = generate_invite_token();
        let inv_hash = sha256_hex(token.as_bytes());
        let expires_at = Utc::now().timestamp().saturating_add(ttl_secs.max(1));
        self.conn.execute(
            "INSERT INTO peer_invites (inv_hash, label, default_tier, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![inv_hash, label, default_tier.as_str(), expires_at],
        )?;
        Ok(token)
    }

    /// Validates an invite token without consuming it.
    /// Rejects unknown, expired, or already-consumed invites.
    pub fn validate_invite(&self, inv: &str) -> Result<InviteRow> {
        self.validate_invite_at(inv, Utc::now().timestamp())
    }

    /// Deterministic variant of [`Self::validate_invite`] using an explicit `now_unix`.
    pub fn validate_invite_at(&self, inv: &str, now_unix: i64) -> Result<InviteRow> {
        let inv_hash = sha256_hex(inv.as_bytes());
        let row = self
            .conn
            .query_row(
                "SELECT inv_hash, label, default_tier, expires_at, consumed_by, consumed_at
                 FROM peer_invites WHERE inv_hash = ?1",
                params![inv_hash],
                |r| {
                    let tier_str: String = r.get(2)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        tier_str,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| PeerError::InvalidInvite("unknown invite token".to_string()))?;

        let invite = InviteRow {
            inv_hash: row.0,
            label: row.1,
            default_tier: TrustTier::from_str(&row.2)?,
            expires_at: row.3,
            consumed_by: row.4,
            consumed_at: row.5,
        };

        if invite.consumed_by.is_some() || invite.consumed_at.is_some() {
            return Err(PeerError::InviteConsumed);
        }
        if now_unix > invite.expires_at {
            return Err(PeerError::InviteExpired);
        }
        Ok(invite)
    }

    /// Atomically validates and consumes a single-use invite token for `peer_id`.
    /// Fails with `InviteConsumed`, `InviteExpired`, or `InvalidInvite` if unavailable.
    pub fn consume_invite(&self, inv: &str, peer_id: &str) -> Result<InviteRow> {
        let now = Utc::now().timestamp();
        let mut invite = self.validate_invite_at(inv, now)?;
        let updated = self.conn.execute(
            "UPDATE peer_invites
             SET consumed_by = ?1, consumed_at = ?2
             WHERE inv_hash = ?3 AND consumed_by IS NULL AND expires_at >= ?2",
            params![peer_id, now, invite.inv_hash],
        )?;
        if updated == 0 {
            let _ = self.validate_invite_at(inv, now)?;
            return Err(PeerError::InviteConsumed);
        }
        invite.consumed_by = Some(peer_id.to_string());
        invite.consumed_at = Some(now);
        Ok(invite)
    }

    // ---- Contact CRUD ----

    /// Inserts or updates a peer contact row.
    pub fn upsert_contact(&self, contact: &PeerContact) -> Result<()> {
        self.conn.execute(
            "INSERT INTO peer_contacts (
                peer_id, display_name, relay_url, id_pk, enc_pk,
                trust_tier, allowed_scope, status, max_auto_hops, created_at, last_seen_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(peer_id) DO UPDATE SET
                display_name  = excluded.display_name,
                relay_url     = excluded.relay_url,
                id_pk         = excluded.id_pk,
                enc_pk        = excluded.enc_pk,
                trust_tier    = excluded.trust_tier,
                allowed_scope = excluded.allowed_scope,
                status        = excluded.status,
                max_auto_hops = excluded.max_auto_hops,
                last_seen_at  = COALESCE(excluded.last_seen_at, peer_contacts.last_seen_at)",
            params![
                contact.peer_id,
                contact.display_name,
                contact.relay_url,
                contact.id_pk,
                contact.enc_pk,
                contact.trust_tier.as_str(),
                contact.allowed_scope,
                contact.status.as_str(),
                i64::from(contact.max_auto_hops),
                contact.created_at,
                contact.last_seen_at,
            ],
        )?;
        Ok(())
    }

    /// Fetches a peer contact by `peer_id`.
    pub fn get_contact(&self, peer_id: &str) -> Result<Option<PeerContact>> {
        self.conn
            .query_row(
                "SELECT peer_id, display_name, relay_url, id_pk, enc_pk,
                        trust_tier, allowed_scope, status, max_auto_hops, created_at, last_seen_at
                 FROM peer_contacts WHERE peer_id = ?1",
                params![peer_id],
                row_to_contact,
            )
            .optional()?
            .transpose()
    }

    /// Lists all contacts ordered by `created_at DESC`.
    pub fn list_contacts(&self) -> Result<Vec<PeerContact>> {
        let mut stmt = self.conn.prepare(
            "SELECT peer_id, display_name, relay_url, id_pk, enc_pk,
                    trust_tier, allowed_scope, status, max_auto_hops, created_at, last_seen_at
             FROM peer_contacts
             ORDER BY created_at DESC, peer_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_contact)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item??);
        }
        Ok(out)
    }

    /// Marks a pending contact as `Active` and updates `last_seen_at`.
    pub fn approve_contact(&self, peer_id: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        let updated = self.conn.execute(
            "UPDATE peer_contacts
             SET status = ?1, last_seen_at = ?2
             WHERE peer_id = ?3",
            params![PeerStatus::Active.as_str(), now, peer_id],
        )?;
        if updated == 0 {
            return Err(PeerError::ContactNotFound(peer_id.to_string()));
        }
        Ok(())
    }

    /// Updates a contact's trust tier and optional `allowed_scope`.
    pub fn update_trust_tier(
        &self,
        peer_id: &str,
        tier: TrustTier,
        allowed_scope: Option<&str>,
    ) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE peer_contacts
             SET trust_tier = ?1, allowed_scope = ?2
             WHERE peer_id = ?3",
            params![tier.as_str(), allowed_scope, peer_id],
        )?;
        if updated == 0 {
            return Err(PeerError::ContactNotFound(peer_id.to_string()));
        }
        Ok(())
    }

    /// Marks a contact as `Blocked`.
    pub fn block_contact(&self, peer_id: &str) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE peer_contacts SET status = ?1 WHERE peer_id = ?2",
            params![PeerStatus::Blocked.as_str(), peer_id],
        )?;
        if updated == 0 {
            return Err(PeerError::ContactNotFound(peer_id.to_string()));
        }
        Ok(())
    }

    /// Removes a contact and its stored message history from `peers.db`.
    /// Preserves `peer_seen_msgs` replay-deduplication records.
    pub fn delete_contact(&self, peer_id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let deleted = tx.execute(
            "DELETE FROM peer_contacts WHERE peer_id = ?1",
            params![peer_id],
        )?;
        if deleted == 0 {
            return Err(PeerError::ContactNotFound(peer_id.to_string()));
        }
        tx.execute(
            "DELETE FROM peer_messages WHERE peer_id = ?1",
            params![peer_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Updates `last_seen_at` for an existing contact.
    pub fn touch_contact_seen(&self, peer_id: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        self.conn.execute(
            "UPDATE peer_contacts SET last_seen_at = ?1 WHERE peer_id = ?2",
            params![now, peer_id],
        )?;
        Ok(())
    }

    // ---- Deduplication ----

    /// Records `msg_id` in `peer_seen_msgs`. Returns `Ok(true)` if newly inserted,
    /// or `Ok(false)` if `msg_id` was already seen (duplicate / replay).
    pub fn mark_msg_seen(&self, msg_id: &str) -> Result<bool> {
        let now = Utc::now().timestamp();
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO peer_seen_msgs (msg_id, seen_at) VALUES (?1, ?2)",
            params![msg_id, now],
        )?;
        Ok(inserted > 0)
    }

    /// Deletes entries from `peer_seen_msgs` older than `max_age_secs` and returns the count removed.
    pub fn prune_seen_msgs(&self, max_age_secs: i64) -> Result<usize> {
        let cutoff = Utc::now().timestamp().saturating_sub(max_age_secs.max(0));
        self.prune_seen_msgs_before(cutoff)
    }

    /// Deterministic variant of [`Self::prune_seen_msgs`] deleting rows with `seen_at < cutoff_unix`.
    pub fn prune_seen_msgs_before(&self, cutoff_unix: i64) -> Result<usize> {
        let deleted = self.conn.execute(
            "DELETE FROM peer_seen_msgs WHERE seen_at < ?1",
            params![cutoff_unix],
        )?;
        Ok(deleted)
    }

    // ---- Message storage ----

    /// Saves a peer message row (idempotent by `msg_id` via `INSERT OR IGNORE`).
    pub fn save_message(&self, msg: &PeerMessageRow) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO peer_messages (
                msg_id, thread_id, peer_id, direction, kind, hop, status,
                subject, body, artifacts_json, created_at, delivered_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                msg.msg_id,
                msg.thread_id,
                msg.peer_id,
                msg.direction.as_str(),
                msg.kind.as_str(),
                i64::from(msg.hop),
                msg.status,
                msg.subject,
                msg.body,
                msg.artifacts_json,
                msg.created_at,
                msg.delivered_at,
            ],
        )?;
        Ok(())
    }

    /// Lists messages in a thread ordered chronologically (`created_at ASC`).
    pub fn list_thread_messages(&self, thread_id: &str) -> Result<Vec<PeerMessageRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                    subject, body, artifacts_json, created_at, delivered_at
             FROM peer_messages
             WHERE thread_id = ?1
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![thread_id], row_to_message)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item??);
        }
        Ok(out)
    }

    /// Lists messages exchanged with `peer_id` ordered chronologically (`created_at ASC`),
    /// capped to `limit` most recent entries if `limit > 0`.
    pub fn list_peer_messages(&self, peer_id: &str, limit: usize) -> Result<Vec<PeerMessageRow>> {
        let sql = if limit > 0 {
            "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                    subject, body, artifacts_json, created_at, delivered_at
             FROM (
                 SELECT rowid, msg_id, thread_id, peer_id, direction, kind, hop, status,
                        subject, body, artifacts_json, created_at, delivered_at
                 FROM peer_messages
                 WHERE peer_id = ?1
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?2
             )
             ORDER BY created_at ASC, rowid ASC"
        } else {
            "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                    subject, body, artifacts_json, created_at, delivered_at
             FROM peer_messages
             WHERE peer_id = ?1
             ORDER BY created_at ASC, rowid ASC"
        };

        let mut stmt = self.conn.prepare(sql)?;
        let mut out = Vec::new();
        if limit > 0 {
            let rows = stmt.query_map(params![peer_id, limit as i64], row_to_message)?;
            for item in rows {
                out.push(item??);
            }
        } else {
            let rows = stmt.query_map(params![peer_id], row_to_message)?;
            for item in rows {
                out.push(item??);
            }
        }
        Ok(out)
    }

    /// Updates a stored message's status and optional `delivered_at` timestamp.
    pub fn update_message_status(
        &self,
        msg_id: &str,
        status: &str,
        delivered_at: Option<i64>,
    ) -> Result<bool> {
        let updated = self.conn.execute(
            "UPDATE peer_messages
             SET status = ?1, delivered_at = COALESCE(?2, delivered_at)
             WHERE msg_id = ?3",
            params![status, delivered_at, msg_id],
        )?;
        Ok(updated > 0)
    }

    /// Atomically transitions a message's status only if it currently matches `expected_status`
    /// (and optionally `expected_direction`). Returns `true` if this caller won the transition.
    pub fn transition_message_status(
        &self,
        msg_id: &str,
        expected_status: &str,
        expected_direction: Option<MessageDirection>,
        new_status: &str,
        delivered_at: Option<i64>,
    ) -> Result<bool> {
        let updated = match expected_direction {
            Some(dir) => self.conn.execute(
                "UPDATE peer_messages
                 SET status = ?1, delivered_at = COALESCE(?2, delivered_at)
                 WHERE msg_id = ?3 AND status = ?4 AND direction = ?5",
                params![
                    new_status,
                    delivered_at,
                    msg_id,
                    expected_status,
                    dir.as_str()
                ],
            )?,
            None => self.conn.execute(
                "UPDATE peer_messages
                 SET status = ?1, delivered_at = COALESCE(?2, delivered_at)
                 WHERE msg_id = ?3 AND status = ?4",
                params![new_status, delivered_at, msg_id, expected_status],
            )?,
        };
        Ok(updated > 0)
    }

    /// Checks whether `msg_id` has already been seen without inserting it.
    pub fn is_msg_seen(&self, msg_id: &str) -> Result<bool> {
        let found: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_seen_msgs WHERE msg_id = ?1)",
            params![msg_id],
            |row| row.get(0),
        )?;
        Ok(found != 0)
    }

    /// Looks up a single stored message by `msg_id`.
    pub fn get_message(&self, msg_id: &str) -> Result<Option<PeerMessageRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                    subject, body, artifacts_json, created_at, delivered_at
             FROM peer_messages
             WHERE msg_id = ?1",
        )?;
        match stmt.query_row(params![msg_id], row_to_message) {
            Ok(res) => Ok(Some(res?)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Returns `true` if there is at least one unexpired, unconsumed invite at `now_unix`.
    pub fn has_active_invite_at(&self, now_unix: i64) -> Result<bool> {
        let found: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM peer_invites
                WHERE consumed_at IS NULL AND expires_at > ?1
            )",
            params![now_unix],
            |row| row.get(0),
        )?;
        Ok(found != 0)
    }

    /// Returns `true` if there is at least one unexpired, unconsumed invite right now.
    pub fn has_active_invite(&self) -> Result<bool> {
        self.has_active_invite_at(Utc::now().timestamp())
    }

    /// Updates a contact's trust tier, optional scope, and optional `max_auto_hops`.
    pub fn update_contact_policy(
        &self,
        peer_id: &str,
        tier: Option<TrustTier>,
        allowed_scope: Option<Option<&str>>,
        max_auto_hops: Option<u8>,
    ) -> Result<PeerContact> {
        let mut contact = self
            .get_contact(peer_id)?
            .ok_or_else(|| PeerError::ContactNotFound(peer_id.to_string()))?;
        if let Some(t) = tier {
            contact.trust_tier = t;
        }
        if let Some(scope_opt) = allowed_scope {
            contact.allowed_scope = scope_opt.map(ToString::to_string);
        }
        if let Some(hops) = max_auto_hops {
            contact.max_auto_hops = hops;
        }
        self.conn.execute(
            "UPDATE peer_contacts
             SET trust_tier = ?1, allowed_scope = ?2, max_auto_hops = ?3
             WHERE peer_id = ?4",
            params![
                contact.trust_tier.as_str(),
                contact.allowed_scope,
                i64::from(contact.max_auto_hops),
                peer_id
            ],
        )?;
        Ok(contact)
    }

    /// Counts stored messages matching `status`.
    pub fn count_messages_by_status(&self, status: &str) -> Result<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM peer_messages WHERE status = ?1",
            params![status],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Counts outbound messages with `status = 'sent'` created at or after
    /// `cutoff_unix` (used by the hourly autonomous-turn budget).
    pub fn count_sent_since(&self, cutoff_unix: i64) -> Result<u32> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM peer_messages
             WHERE direction = 'outbound' AND status = 'sent' AND created_at >= ?1",
            params![cutoff_unix],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
    }

    /// Lists stored messages matching `status` ordered chronologically (oldest first).
    pub fn list_messages_by_status(
        &self,
        status: &str,
        limit: usize,
    ) -> Result<Vec<PeerMessageRow>> {
        let sql = if limit > 0 {
            "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                    subject, body, artifacts_json, created_at, delivered_at
             FROM peer_messages
             WHERE status = ?1
             ORDER BY created_at ASC, rowid ASC
             LIMIT ?2"
        } else {
            "SELECT msg_id, thread_id, peer_id, direction, kind, hop, status,
                    subject, body, artifacts_json, created_at, delivered_at
             FROM peer_messages
             WHERE status = ?1
             ORDER BY created_at ASC, rowid ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut out = Vec::new();
        if limit > 0 {
            let rows = stmt.query_map(params![status, limit as i64], row_to_message)?;
            for item in rows {
                out.push(item??);
            }
        } else {
            let rows = stmt.query_map(params![status], row_to_message)?;
            for item in rows {
                out.push(item??);
            }
        }
        Ok(out)
    }
}

fn row_to_contact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<PeerContact>> {
    let peer_id: String = row.get(0)?;
    let display_name: String = row.get(1)?;
    let relay_url: String = row.get(2)?;
    let id_pk: String = row.get(3)?;
    let enc_pk: String = row.get(4)?;
    let tier_str: String = row.get(5)?;
    let allowed_scope: Option<String> = row.get(6)?;
    let status_str: String = row.get(7)?;
    let max_auto_hops: i64 = row.get(8)?;
    let created_at: i64 = row.get(9)?;
    let last_seen_at: Option<i64> = row.get(10)?;

    Ok((|| {
        Ok(PeerContact {
            peer_id,
            display_name,
            relay_url,
            id_pk,
            enc_pk,
            trust_tier: TrustTier::from_str(&tier_str)?,
            allowed_scope,
            status: PeerStatus::from_str(&status_str)?,
            max_auto_hops: u8::try_from(max_auto_hops).unwrap_or(DEFAULT_MAX_HOPS),
            created_at,
            last_seen_at,
        })
    })())
}

fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<PeerMessageRow>> {
    let msg_id: String = row.get(0)?;
    let thread_id: String = row.get(1)?;
    let peer_id: String = row.get(2)?;
    let direction_str: String = row.get(3)?;
    let kind_str: String = row.get(4)?;
    let hop: i64 = row.get(5)?;
    let status: String = row.get(6)?;
    let subject: Option<String> = row.get(7)?;
    let body: String = row.get(8)?;
    let artifacts_json: String = row.get(9)?;
    let created_at: i64 = row.get(10)?;
    let delivered_at: Option<i64> = row.get(11)?;

    Ok((|| {
        Ok(PeerMessageRow {
            msg_id,
            thread_id,
            peer_id,
            direction: MessageDirection::from_str(&direction_str)?,
            kind: MessageKind::from_str(&kind_str)?,
            hop: u8::try_from(hop).unwrap_or(0),
            status,
            subject,
            body,
            artifacts_json,
            created_at,
            delivered_at,
        })
    })())
}
