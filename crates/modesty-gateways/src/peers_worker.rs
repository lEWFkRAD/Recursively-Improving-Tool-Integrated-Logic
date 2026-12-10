//! Peer-to-peer relay client, incoming envelope processor, and per-data-dir
//! background SSE inbox worker (Slice 2 + Slice 3 auto-reply wiring).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use modesty_core::ModestyRuntime;
use modesty_peer::{
    open_envelope, open_hello_envelope, seal_envelope, sha256_hex, InnerPayload, MessageDirection,
    MessageKind, OuterEnvelope, PayloadMeta, PeerContact, PeerError, PeerIdentity, PeerMessageRow,
    PeerStatus, PeerStore, TrustTier, DEFAULT_MAX_HOPS, MAX_TTL_SECS,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{watch, Mutex as TokioMutex};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use url::Url;

pub use modesty_core::peers::{
    load_peer_config, open_identity_and_store, peer_config_path, peer_db_path, peer_http_client,
    peer_identity_path, peer_sse_client, relay_post_envelope, save_peer_config,
    validate_and_resolve_relay_url, PeerRelayConfig,
};

const DEFAULT_PING_PONG_TTL_SECS: u32 = 300;
const SSE_INITIAL_BACKOFF_SECS: u64 = 1;
const SSE_MAX_BACKOFF_SECS: u64 = 30;
const SSE_MAX_BUFFER_BYTES: usize = 2 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 1. Audit logging (metadata hash only — never logs plaintext bodies)
// ---------------------------------------------------------------------------

pub fn audit_peer_event(
    rt: &ModestyRuntime,
    action: &str,
    peer_id: &str,
    msg_id: &str,
    kind: &str,
    ok: bool,
) {
    let meta = format!("{msg_id}|{peer_id}|{kind}");
    let hash = sha256_hex(meta.as_bytes());
    let summary = format!("peer={peer_id} kind={kind} ok={ok}");
    let decision = if ok { "allowed" } else { "denied" };
    let detail = format!("msg_id={msg_id} meta_sha256={hash}");
    rt.effects
        .record_custom_audit("peer", action, &summary, decision, ok, &detail);
}

// ---------------------------------------------------------------------------
// 2. Relay HTTP auth & ack helpers (SSRF-validated + redirect-disabled)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ChallengeResponse {
    nonce: String,
}

#[derive(Debug, Deserialize)]
struct SessionResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct AckResponse {
    #[serde(default)]
    deleted: usize,
}

/// Performs P-256 challenge-response authentication against `relay_url`
/// (`POST /v1/auth/challenge` -> sign -> `POST /v1/auth/session`).
pub async fn relay_authenticate(
    client: &reqwest::Client,
    relay_url: &str,
    allow_http_local: bool,
    identity: &PeerIdentity,
) -> Result<String> {
    let base = validate_and_resolve_relay_url(relay_url, allow_http_local).await?;
    let parsed = Url::parse(&base).context("invalid relay_url")?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("relay_url missing host"))?
        .to_string();

    let ch_resp = client
        .post(format!("{base}/v1/auth/challenge"))
        .json(&json!({
            "peer_id": identity.peer_id(),
            "ik": identity.id_pk_b64(),
        }))
        .send()
        .await
        .with_context(|| format!("POST {base}/v1/auth/challenge failed"))?;

    if !ch_resp.status().is_success() {
        let code = ch_resp.status();
        let body = ch_resp.text().await.unwrap_or_default();
        return Err(anyhow!("relay auth challenge HTTP {code}: {body}"));
    }

    let ch: ChallengeResponse = ch_resp
        .json()
        .await
        .context("failed to parse relay challenge response")?;
    if ch.nonce.trim().is_empty() {
        return Err(anyhow!("relay returned empty auth nonce"));
    }

    let sig = identity.sign_relay_auth(&host, &ch.nonce);
    let sess_resp = client
        .post(format!("{base}/v1/auth/session"))
        .json(&json!({
            "peer_id": identity.peer_id(),
            "ik": identity.id_pk_b64(),
            "nonce": ch.nonce,
            "sig": sig,
        }))
        .send()
        .await
        .with_context(|| format!("POST {base}/v1/auth/session failed"))?;

    if !sess_resp.status().is_success() {
        let code = sess_resp.status();
        let body = sess_resp.text().await.unwrap_or_default();
        return Err(anyhow!("relay auth session HTTP {code}: {body}"));
    }

    let sess: SessionResponse = sess_resp
        .json()
        .await
        .context("failed to parse relay session response")?;
    if sess.token.trim().is_empty() {
        return Err(anyhow!("relay returned empty session token"));
    }
    Ok(sess.token)
}

#[derive(Debug)]
enum AckError {
    Unauthorized,
    Other(anyhow::Error),
}

async fn relay_ack_inner(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    msg_ids: &[String],
) -> std::result::Result<usize, AckError> {
    if msg_ids.is_empty() {
        return Ok(0);
    }
    let resp = client
        .post(format!("{base}/v1/mailbox/ack"))
        .bearer_auth(token)
        .json(&json!({ "msg_ids": msg_ids }))
        .send()
        .await
        .map_err(|e| AckError::Other(anyhow!("POST {base}/v1/mailbox/ack failed: {e}")))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(AckError::Unauthorized);
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(AckError::Other(anyhow!("relay ack HTTP {status}: {body}")));
    }
    let ack: AckResponse = resp
        .json()
        .await
        .map_err(|e| AckError::Other(anyhow!("failed to parse ack response: {e}")))?;
    Ok(ack.deleted)
}

/// Acknowledges delivered `msg_ids` on `relay_url` (`POST /v1/mailbox/ack`).
pub async fn relay_ack_messages(
    client: &reqwest::Client,
    relay_url: &str,
    allow_http_local: bool,
    token: &str,
    msg_ids: &[String],
) -> Result<usize> {
    if msg_ids.is_empty() {
        return Ok(0);
    }
    let base = validate_and_resolve_relay_url(relay_url, allow_http_local).await?;
    match relay_ack_inner(client, &base, token, msg_ids).await {
        Ok(n) => Ok(n),
        Err(AckError::Unauthorized) => Err(anyhow!("relay ack HTTP 401 Unauthorized")),
        Err(AckError::Other(e)) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// 3. Incoming envelope processor
// ---------------------------------------------------------------------------

/// A sealed outbound envelope the caller should deliver after the synchronous
/// processing step completes so no `&PeerStore` is held across `.await`.
#[derive(Debug, Clone)]
pub struct PendingRelaySend {
    pub relay_url: String,
    pub envelope: OuterEnvelope,
}

/// Metadata passed to `modesty_core::peers::run_scoped_peer_auto_reply` when an
/// inbound message arrives from an active peer with autonomous reply enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReplyTrigger {
    pub peer_id: String,
    pub thread_id: String,
    pub msg_id: String,
    pub hop: u8,
    pub max_hops: u8,
    pub subject: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundOutcome {
    Duplicate,
    DroppedBlocked,
    DroppedUnknown,
    HelloPending {
        peer_id: String,
    },
    HandshakeComplete {
        peer_id: String,
    },
    PingReceived {
        peer_id: String,
    },
    PongReceived {
        peer_id: String,
    },
    MessageReceived {
        peer_id: String,
        msg_id: String,
        kind: String,
        auto_reply: Option<AutoReplyTrigger>,
    },
    ThreadStopped {
        peer_id: String,
    },
}

#[derive(Debug)]
pub enum ProcessEnvelopeError {
    /// Cryptographic, schema, or recipient mismatch error that will never succeed on retry.
    Permanent(anyhow::Error),
    /// Transient local I/O or SQLite error; caller must NOT ACK the relay.
    Transient(anyhow::Error),
}

impl std::fmt::Display for ProcessEnvelopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Permanent(e) | Self::Transient(e) => write!(f, "{e}"),
        }
    }
}

fn classify_peer_err(e: PeerError) -> ProcessEnvelopeError {
    match e {
        PeerError::Store(_) | PeerError::Io(_) => ProcessEnvelopeError::Transient(anyhow!(e)),
        other => ProcessEnvelopeError::Permanent(anyhow!(other)),
    }
}

/// Processes one inbound envelope synchronously (zero `.await` while holding `&PeerStore`).
///
/// Marks `msg_id` as seen ONLY after processing succeeds so transient SQLite errors
/// never permanently discard an envelope.
pub fn process_incoming_envelope(
    rt: &ModestyRuntime,
    identity: &PeerIdentity,
    store: &PeerStore,
    allow_http_local: bool,
    env: &OuterEnvelope,
    pending_reply: &mut Option<PendingRelaySend>,
) -> std::result::Result<InboundOutcome, ProcessEnvelopeError> {
    if env.to != identity.peer_id() {
        return Err(ProcessEnvelopeError::Permanent(anyhow!(
            "envelope recipient '{}' does not match local peer '{}'",
            env.to,
            identity.peer_id()
        )));
    }
    env.validate_basic().map_err(classify_peer_err)?;
    let now = Utc::now().timestamp();
    env.validate_timestamp(now, true)
        .map_err(classify_peer_err)?;

    // Check dedup first without inserting; insert only after processing succeeds.
    if store.is_msg_seen(&env.msg_id).map_err(classify_peer_err)? {
        return Ok(InboundOutcome::Duplicate);
    }

    let contact_opt = store.get_contact(&env.from).map_err(classify_peer_err)?;
    let outcome = match contact_opt {
        Some(contact) if contact.status == PeerStatus::Blocked => {
            audit_peer_event(
                rt,
                "peer_drop_blocked",
                &env.from,
                &env.msg_id,
                "unknown",
                false,
            );
            InboundOutcome::DroppedBlocked
        }
        None => {
            if !store.has_active_invite().map_err(classify_peer_err)? {
                audit_peer_event(
                    rt,
                    "peer_drop_unknown",
                    &env.from,
                    &env.msg_id,
                    "unknown",
                    false,
                );
                InboundOutcome::DroppedUnknown
            } else {
                let opened = open_hello_envelope(identity, env, allow_http_local, |inv| {
                    store.validate_invite(inv).map(|_| ())
                });
                match opened {
                    Ok((payload, card)) => {
                        let inv_token = payload.invite_token.as_deref().unwrap_or("");
                        let invite_row = store
                            .validate_invite(inv_token)
                            .map_err(classify_peer_err)?;
                        let contact = PeerContact {
                            peer_id: card.id.clone(),
                            display_name: card.name.clone(),
                            relay_url: card.relay.clone(),
                            id_pk: card.ik.clone(),
                            enc_pk: card.ek.clone(),
                            trust_tier: invite_row.default_tier,
                            allowed_scope: None,
                            status: PeerStatus::PendingInbound,
                            max_auto_hops: DEFAULT_MAX_HOPS,
                            created_at: now,
                            last_seen_at: Some(now),
                        };
                        store.upsert_contact(&contact).map_err(classify_peer_err)?;

                        let artifacts_json = json!({
                            "invite_token": inv_token,
                            "card_uri": payload.card_uri,
                        })
                        .to_string();
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: card.id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: MessageKind::Hello,
                            hop: payload.hop,
                            status: "pending_approval".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json,
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_hello_received",
                            &card.id,
                            &env.msg_id,
                            MessageKind::Hello.as_str(),
                            true,
                        );
                        InboundOutcome::HelloPending { peer_id: card.id }
                    }
                    Err(e) => {
                        debug!(
                            from = %env.from,
                            msg_id = %env.msg_id,
                            error = %e,
                            "dropped invalid envelope from unknown sender"
                        );
                        audit_peer_event(
                            rt,
                            "peer_drop_unknown",
                            &env.from,
                            &env.msg_id,
                            "unknown",
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    }
                }
            }
        }
        Some(contact) => {
            let payload =
                open_envelope(identity, &contact.id_pk, env).map_err(classify_peer_err)?;
            let kind_str = payload.kind.as_str();
            match payload.kind {
                MessageKind::HelloAck => {
                    if contact.status == PeerStatus::PendingOutbound {
                        store
                            .approve_contact(&contact.peer_id)
                            .map_err(classify_peer_err)?;
                        let _ = store.touch_contact_seen(&contact.peer_id);
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: contact.peer_id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: MessageKind::HelloAck,
                            hop: payload.hop,
                            status: "delivered".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json: "[]".to_string(),
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_handshake_complete",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            true,
                        );
                        InboundOutcome::HandshakeComplete {
                            peer_id: contact.peer_id,
                        }
                    } else {
                        audit_peer_event(
                            rt,
                            "peer_drop_unexpected_hello_ack",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    }
                }
                MessageKind::Ping => {
                    store
                        .touch_contact_seen(&contact.peer_id)
                        .map_err(classify_peer_err)?;
                    if contact.status == PeerStatus::Active {
                        let pong_payload = InnerPayload {
                            kind: MessageKind::Pong,
                            thread_id: payload.thread_id.clone(),
                            hop: payload.hop.saturating_add(1),
                            max_hops: payload.max_hops,
                            reply_to: Some(env.msg_id.clone()),
                            subject: None,
                            body: String::new(),
                            artifacts: Vec::new(),
                            meta: PayloadMeta::default(),
                            card_uri: None,
                            invite_token: None,
                        };
                        match seal_envelope(
                            identity,
                            &contact.peer_id,
                            &contact.enc_pk,
                            &pong_payload,
                            DEFAULT_PING_PONG_TTL_SECS,
                        ) {
                            Ok(pong_env) => {
                                // Leave `pending_reply` populated so the async worker sends it!
                                *pending_reply = Some(PendingRelaySend {
                                    relay_url: contact.relay_url.clone(),
                                    envelope: pong_env,
                                });
                            }
                            Err(e) => {
                                warn!(
                                    peer_id = %contact.peer_id,
                                    error = %e,
                                    "failed to seal Pong reply"
                                );
                            }
                        }
                    }
                    InboundOutcome::PingReceived {
                        peer_id: contact.peer_id,
                    }
                }
                MessageKind::Pong => {
                    store
                        .touch_contact_seen(&contact.peer_id)
                        .map_err(classify_peer_err)?;
                    InboundOutcome::PongReceived {
                        peer_id: contact.peer_id,
                    }
                }
                MessageKind::Stop => {
                    if contact.status != PeerStatus::Active {
                        audit_peer_event(
                            rt,
                            "peer_drop_inactive",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    } else {
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: contact.peer_id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: MessageKind::Stop,
                            hop: payload.hop,
                            status: "stopped".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json: serde_json::to_string(&payload.artifacts)
                                .unwrap_or_else(|_| "[]".to_string()),
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_thread_stopped",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            true,
                        );
                        InboundOutcome::ThreadStopped {
                            peer_id: contact.peer_id,
                        }
                    }
                }
                MessageKind::Question
                | MessageKind::Reply
                | MessageKind::TaskHandoff
                | MessageKind::Artifact => {
                    if contact.status != PeerStatus::Active {
                        audit_peer_event(
                            rt,
                            "peer_drop_inactive",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            false,
                        );
                        InboundOutcome::DroppedUnknown
                    } else {
                        store
                            .touch_contact_seen(&contact.peer_id)
                            .map_err(classify_peer_err)?;
                        let row = PeerMessageRow {
                            msg_id: env.msg_id.clone(),
                            thread_id: payload.thread_id.clone(),
                            peer_id: contact.peer_id.clone(),
                            direction: MessageDirection::Inbound,
                            kind: payload.kind,
                            hop: payload.hop,
                            status: "received".to_string(),
                            subject: payload.subject.clone(),
                            body: payload.body.clone(),
                            artifacts_json: serde_json::to_string(&payload.artifacts)
                                .unwrap_or_else(|_| "[]".to_string()),
                            created_at: now,
                            delivered_at: Some(now),
                        };
                        store.save_message(&row).map_err(classify_peer_err)?;
                        audit_peer_event(
                            rt,
                            "peer_message_received",
                            &contact.peer_id,
                            &env.msg_id,
                            kind_str,
                            true,
                        );

                        let auto_reply =
                            if matches!(payload.kind, MessageKind::Question | MessageKind::Reply)
                                && contact.trust_tier != TrustTier::AskFirst
                            {
                                Some(AutoReplyTrigger {
                                    peer_id: contact.peer_id.clone(),
                                    thread_id: payload.thread_id.clone(),
                                    msg_id: env.msg_id.clone(),
                                    hop: payload.hop,
                                    max_hops: payload.max_hops,
                                    subject: payload.subject.clone(),
                                    body: payload.body.clone(),
                                })
                            } else {
                                None
                            };

                        InboundOutcome::MessageReceived {
                            peer_id: contact.peer_id,
                            msg_id: env.msg_id.clone(),
                            kind: kind_str.to_string(),
                            auto_reply,
                        }
                    }
                }
                MessageKind::Hello => {
                    let inv_token = payload
                        .invite_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match (contact.status, inv_token) {
                        // Mutual/simultaneous add: we already explicitly added this peer
                        // (PendingOutbound) and they sent a cryptographically signed Hello
                        // carrying a valid single-use invite token from us. Complete the
                        // handshake automatically and send HelloAck so neither side deadlocks.
                        (PeerStatus::PendingOutbound, Some(inv))
                            if store.consume_invite(inv, &contact.peer_id).is_ok() =>
                        {
                            store
                                .approve_contact(&contact.peer_id)
                                .map_err(classify_peer_err)?;
                            let row = PeerMessageRow {
                                msg_id: env.msg_id.clone(),
                                thread_id: payload.thread_id.clone(),
                                peer_id: contact.peer_id.clone(),
                                direction: MessageDirection::Inbound,
                                kind: MessageKind::Hello,
                                hop: payload.hop,
                                status: "approved".to_string(),
                                subject: payload.subject.clone(),
                                body: payload.body.clone(),
                                artifacts_json: "[]".to_string(),
                                created_at: now,
                                delivered_at: Some(now),
                            };
                            store.save_message(&row).map_err(classify_peer_err)?;

                            let cfg = load_peer_config(&rt.data_dir_path());
                            let ack_payload = InnerPayload {
                                kind: MessageKind::HelloAck,
                                thread_id: payload.thread_id.clone(),
                                hop: 0,
                                max_hops: DEFAULT_MAX_HOPS,
                                reply_to: Some(env.msg_id.clone()),
                                subject: Some("Handshake accepted".to_string()),
                                body: format!("{} accepted your connection.", cfg.display_name),
                                artifacts: Vec::new(),
                                meta: PayloadMeta::default(),
                                card_uri: None,
                                invite_token: None,
                            };
                            match seal_envelope(
                                identity,
                                &contact.peer_id,
                                &contact.enc_pk,
                                &ack_payload,
                                MAX_TTL_SECS,
                            ) {
                                Ok(ack_env) => {
                                    *pending_reply = Some(PendingRelaySend {
                                        relay_url: contact.relay_url.clone(),
                                        envelope: ack_env,
                                    });
                                }
                                Err(e) => {
                                    warn!(
                                        peer_id = %contact.peer_id,
                                        error = %e,
                                        "failed to seal mutual HelloAck reply"
                                    );
                                }
                            }
                            audit_peer_event(
                                rt,
                                "peer_handshake_complete",
                                &contact.peer_id,
                                &env.msg_id,
                                kind_str,
                                true,
                            );
                            InboundOutcome::HandshakeComplete {
                                peer_id: contact.peer_id,
                            }
                        }
                        // Refreshed Hello while still PendingInbound (e.g. peer re-sent with a
                        // fresh invite after an earlier invite expired).
                        (PeerStatus::PendingInbound, Some(inv))
                            if store.validate_invite(inv).is_ok() =>
                        {
                            store
                                .touch_contact_seen(&contact.peer_id)
                                .map_err(classify_peer_err)?;
                            let artifacts_json = json!({
                                "invite_token": inv,
                                "card_uri": payload.card_uri,
                            })
                            .to_string();
                            let row = PeerMessageRow {
                                msg_id: env.msg_id.clone(),
                                thread_id: payload.thread_id.clone(),
                                peer_id: contact.peer_id.clone(),
                                direction: MessageDirection::Inbound,
                                kind: MessageKind::Hello,
                                hop: payload.hop,
                                status: "pending_approval".to_string(),
                                subject: payload.subject.clone(),
                                body: payload.body.clone(),
                                artifacts_json,
                                created_at: now,
                                delivered_at: Some(now),
                            };
                            store.save_message(&row).map_err(classify_peer_err)?;
                            audit_peer_event(
                                rt,
                                "peer_hello_received",
                                &contact.peer_id,
                                &env.msg_id,
                                kind_str,
                                true,
                            );
                            InboundOutcome::HelloPending {
                                peer_id: contact.peer_id,
                            }
                        }
                        _ => {
                            audit_peer_event(
                                rt,
                                "peer_drop_duplicate_hello",
                                &contact.peer_id,
                                &env.msg_id,
                                kind_str,
                                false,
                            );
                            InboundOutcome::DroppedUnknown
                        }
                    }
                }
            }
        }
    };

    // Persist dedup marker only after processing succeeded.
    store
        .mark_msg_seen(&env.msg_id)
        .map_err(classify_peer_err)?;
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// 4. Per-data-dir background SSE inbox worker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct PeerWorkerStatus {
    pub running: bool,
    pub connected: bool,
    pub relay_url: Option<String>,
    pub last_error: Option<String>,
    pub last_seq_id: Option<i64>,
}

struct WorkerSlot {
    relay_url: String,
    allow_http_local: bool,
    shutdown_tx: watch::Sender<bool>,
    status: Arc<TokioMutex<PeerWorkerStatus>>,
    handle: JoinHandle<()>,
}

/// Per-gateway registry of active peer SSE inbox workers (owned by [`crate::AppState`]).
#[derive(Default)]
pub struct PeerWorkerRegistry {
    slots: TokioMutex<HashMap<PathBuf, WorkerSlot>>,
}

impl Drop for PeerWorkerRegistry {
    fn drop(&mut self) {
        if let Ok(mut reg) = self.slots.try_lock() {
            for (_, slot) in reg.drain() {
                let _ = slot.shutdown_tx.send(true);
                slot.handle.abort();
            }
        }
    }
}

impl PeerWorkerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn worker_status(&self, data_dir: &Path) -> PeerWorkerStatus {
        let status_arc = {
            let reg = self.slots.lock().await;
            reg.get(data_dir).map(|slot| slot.status.clone())
        };
        match status_arc {
            Some(arc) => arc.lock().await.clone(),
            None => PeerWorkerStatus::default(),
        }
    }

    pub async fn stop_peer_worker(&self, data_dir: &Path) {
        let slot_opt = {
            let mut reg = self.slots.lock().await;
            reg.remove(data_dir)
        };
        if let Some(slot) = slot_opt {
            let _ = slot.shutdown_tx.send(true);
            slot.handle.abort();
            let mut st = slot.status.lock().await;
            st.running = false;
            st.connected = false;
        }
    }

    pub async fn ensure_peer_worker_started(&self, rt: Arc<ModestyRuntime>) {
        let data_dir = rt.data_dir_path();
        let cfg = load_peer_config(&data_dir);

        if !cfg.enabled || cfg.relay_url.trim().is_empty() {
            self.stop_peer_worker(&data_dir).await;
            return;
        }

        let relay_url = cfg.relay_url.trim().trim_end_matches('/').to_string();
        let allow_http_local = cfg.allow_http_local;

        let mut reg = self.slots.lock().await;
        if let Some(existing) = reg.get(&data_dir) {
            if existing.relay_url == relay_url
                && existing.allow_http_local == allow_http_local
                && !existing.handle.is_finished()
            {
                return;
            }
            if let Some(old) = reg.remove(&data_dir) {
                let _ = old.shutdown_tx.send(true);
                old.handle.abort();
            }
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let status = Arc::new(TokioMutex::new(PeerWorkerStatus {
            running: true,
            connected: false,
            relay_url: Some(relay_url.clone()),
            last_error: None,
            last_seq_id: None,
        }));

        let task_status = status.clone();
        let task_relay_url = relay_url.clone();
        let handle = tokio::spawn(async move {
            run_peer_worker_loop(
                rt,
                task_relay_url,
                allow_http_local,
                shutdown_rx,
                task_status,
            )
            .await;
        });

        reg.insert(
            data_dir,
            WorkerSlot {
                relay_url,
                allow_http_local,
                shutdown_tx,
                status,
                handle,
            },
        );
    }
}

#[derive(Debug, Default)]
struct ParsedSseEvent {
    id: Option<String>,
    event: Option<String>,
    data: Vec<String>,
}

/// Finds the earliest `\r\n\r\n` or `\n\n` delimiter inside a raw byte buffer
/// so multi-byte UTF-8 characters split across TCP chunks are never corrupted.
fn find_sse_delimiter_bytes(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n");
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(a), Some(b)) => {
            if a < b {
                Some((a, 2))
            } else {
                Some((b, 4))
            }
        }
        (Some(a), None) => Some((a, 2)),
        (None, Some(b)) => Some((b, 4)),
        (None, None) => None,
    }
}

fn parse_sse_block(block: &str) -> Option<ParsedSseEvent> {
    let mut ev = ParsedSseEvent::default();
    let mut saw_field = false;
    for raw_line in block.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        saw_field = true;
        if let Some(rest) = line.strip_prefix("id:") {
            ev.id = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("event:") {
            ev.event = Some(rest.trim_start().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            ev.data
                .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
    }
    if saw_field {
        Some(ev)
    } else {
        None
    }
}

async fn run_peer_worker_loop(
    rt: Arc<ModestyRuntime>,
    relay_url: String,
    allow_http_local: bool,
    mut shutdown: watch::Receiver<bool>,
    status: Arc<TokioMutex<PeerWorkerStatus>>,
) {
    let sse_client = peer_sse_client();
    let api_client = peer_http_client();
    let data_dir = rt.data_dir_path();
    let mut backoff_secs = SSE_INITIAL_BACKOFF_SECS;
    let mut last_seq_id: Option<i64> = None;

    loop {
        if *shutdown.borrow() {
            break;
        }

        let identity = match open_identity_and_store(&data_dir) {
            Ok((id, _)) => id,
            Err(e) => {
                warn!(error = %e, "peer worker failed to load identity/store");
                {
                    let mut st = status.lock().await;
                    st.connected = false;
                    st.last_error = Some(e.to_string());
                }
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
        };

        let base_url = match validate_and_resolve_relay_url(&relay_url, allow_http_local).await {
            Ok(b) => b,
            Err(e) => {
                warn!(relay = %relay_url, error = %e, "peer worker relay URL validation failed");
                {
                    let mut st = status.lock().await;
                    st.connected = false;
                    st.last_error = Some(e.to_string());
                }
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
        };

        let mut token =
            match relay_authenticate(&api_client, &base_url, allow_http_local, &identity).await {
                Ok(t) => t,
                Err(e) => {
                    warn!(relay = %base_url, error = %e, "peer worker auth failed");
                    {
                        let mut st = status.lock().await;
                        st.connected = false;
                        st.last_error = Some(e.to_string());
                    }
                    if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                        break;
                    }
                    backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                    continue;
                }
            };

        let mut req = sse_client
            .get(format!("{base_url}/v1/mailbox/stream"))
            .bearer_auth(&token)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(seq) = last_seq_id {
            req = req.header("Last-Event-ID", seq.to_string());
        }

        let resp = tokio::select! {
            _ = shutdown.changed() => break,
            r = req.send() => r,
        };

        let mut resp = match resp {
            Ok(r) => r,
            Err(e) => {
                warn!(relay = %base_url, error = %e, "peer worker SSE connect failed");
                {
                    let mut st = status.lock().await;
                    st.connected = false;
                    st.last_error = Some(e.to_string());
                }
                if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
                continue;
            }
        };

        if !resp.status().is_success() {
            let code = resp.status();
            let body = resp.text().await.unwrap_or_default();
            warn!(relay = %base_url, status = %code, "peer worker SSE stream rejected");
            {
                let mut st = status.lock().await;
                st.connected = false;
                st.last_error = Some(format!("SSE HTTP {code}: {body}"));
            }
            if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
                break;
            }
            backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
            continue;
        }

        backoff_secs = SSE_INITIAL_BACKOFF_SECS;
        info!(relay = %base_url, peer_id = %identity.peer_id(), "peer SSE stream connected");
        {
            let mut st = status.lock().await;
            st.connected = true;
            st.last_error = None;
        }

        let mut raw_buf: Vec<u8> = Vec::new();
        let mut stream_err: Option<String> = None;

        loop {
            let chunk_opt = tokio::select! {
                _ = shutdown.changed() => break,
                res = resp.chunk() => match res {
                    Ok(Some(bytes)) => Some(bytes),
                    Ok(None) => None,
                    Err(e) => {
                        stream_err = Some(format!("SSE read error: {e}"));
                        None
                    }
                }
            };

            let Some(bytes) = chunk_opt else {
                break;
            };

            raw_buf.extend_from_slice(&bytes);
            if raw_buf.len() > SSE_MAX_BUFFER_BYTES {
                stream_err = Some("SSE buffer exceeded maximum size".to_string());
                break;
            }

            while let Some((idx, delim_len)) = find_sse_delimiter_bytes(&raw_buf) {
                let block_bytes: Vec<u8> = raw_buf.drain(..idx + delim_len).collect();
                let block_str = match std::str::from_utf8(&block_bytes[..idx]) {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(error = %e, "non-UTF8 SSE event block dropped");
                        continue;
                    }
                };

                let Some(ev) = parse_sse_block(block_str) else {
                    continue;
                };

                let parsed_seq = ev.id.as_deref().and_then(|s| s.trim().parse::<i64>().ok());
                if ev.event.as_deref() != Some("envelope") {
                    if let Some(seq) = parsed_seq {
                        last_seq_id = Some(seq);
                        let mut st = status.lock().await;
                        st.last_seq_id = Some(seq);
                    }
                    continue;
                }

                let data_str = ev.data.join("\n");
                let env: OuterEnvelope = match serde_json::from_str(&data_str) {
                    Ok(e) => e,
                    Err(e) => {
                        warn!(error = %e, "failed to decode SSE envelope JSON");
                        continue;
                    }
                };

                let msg_id = env.msg_id.clone();
                let mut pending_reply: Option<PendingRelaySend> = None;
                let mut auto_reply_trigger: Option<AutoReplyTrigger> = None;
                let mut should_ack = false;

                // Open PeerStore tightly inside a sync block so it is dropped before any `.await`.
                let proc_res = {
                    match open_identity_and_store(&data_dir) {
                        Ok((_id, store)) => process_incoming_envelope(
                            &rt,
                            &identity,
                            &store,
                            allow_http_local,
                            &env,
                            &mut pending_reply,
                        ),
                        Err(e) => Err(ProcessEnvelopeError::Transient(e)),
                    }
                };

                match proc_res {
                    Ok(outcome) => {
                        info!(msg_id = %msg_id, outcome = ?outcome, "processed incoming peer envelope");
                        if let InboundOutcome::MessageReceived { auto_reply, .. } = outcome {
                            auto_reply_trigger = auto_reply;
                        }
                        should_ack = true;
                    }
                    Err(ProcessEnvelopeError::Permanent(e)) => {
                        warn!(msg_id = %msg_id, error = %e, "permanently rejected incoming peer envelope");
                        should_ack = true;
                    }
                    Err(ProcessEnvelopeError::Transient(e)) => {
                        warn!(msg_id = %msg_id, error = %e, "transient error processing envelope; skipping ACK for retry");
                        let mut st = status.lock().await;
                        st.last_error = Some(e.to_string());
                    }
                }

                // Deliver deferred reply envelope (e.g. Pong) outside the store borrow.
                if let Some(reply) = pending_reply {
                    if let Err(e) = relay_post_envelope(
                        &api_client,
                        &reply.relay_url,
                        allow_http_local,
                        &reply.envelope,
                    )
                    .await
                    {
                        warn!(error = %e, "failed to deliver deferred peer reply envelope");
                    }
                }

                if should_ack {
                    let ids = [msg_id];
                    let ack_ok = match relay_ack_inner(&api_client, &base_url, &token, &ids).await {
                        Ok(_) => true,
                        Err(AckError::Unauthorized) => {
                            // Session token expired while stream was open — re-auth once and retry ACK.
                            match relay_authenticate(
                                &api_client,
                                &base_url,
                                allow_http_local,
                                &identity,
                            )
                            .await
                            {
                                Ok(new_tok) => {
                                    token = new_tok;
                                    relay_ack_inner(&api_client, &base_url, &token, &ids)
                                        .await
                                        .is_ok()
                                }
                                Err(e) => {
                                    warn!(error = %e, "re-auth for peer ACK failed");
                                    false
                                }
                            }
                        }
                        Err(AckError::Other(e)) => {
                            warn!(relay = %base_url, error = %e, "failed to ACK relay message");
                            false
                        }
                    };

                    if ack_ok {
                        if let Some(seq) = parsed_seq {
                            last_seq_id = Some(seq);
                            let mut st = status.lock().await;
                            st.last_seq_id = Some(seq);
                        }
                    }
                }

                if let Some(trig) = auto_reply_trigger {
                    let rt_clone = rt.clone();
                    tokio::spawn(async move {
                        if let Err(e) = modesty_core::peers::run_scoped_peer_auto_reply(
                            rt_clone,
                            trig.peer_id,
                            trig.thread_id,
                            trig.msg_id,
                            trig.hop,
                            trig.max_hops,
                            trig.subject,
                            trig.body,
                        )
                        .await
                        {
                            warn!(error = %e, "scoped peer auto-reply failed");
                        }
                    });
                }
            }
        }

        if *shutdown.borrow() {
            break;
        }

        {
            let mut st = status.lock().await;
            st.connected = false;
            if let Some(err) = stream_err {
                st.last_error = Some(err);
            }
        }

        if sleep_or_shutdown(&mut shutdown, backoff_secs).await {
            break;
        }
        backoff_secs = (backoff_secs * 2).min(SSE_MAX_BACKOFF_SECS);
    }

    let mut st = status.lock().await;
    st.running = false;
    st.connected = false;
}

async fn sleep_or_shutdown(shutdown: &mut watch::Receiver<bool>, secs: u64) -> bool {
    tokio::select! {
        _ = shutdown.changed() => true,
        _ = tokio::time::sleep(Duration::from_secs(secs)) => *shutdown.borrow(),
    }
}
