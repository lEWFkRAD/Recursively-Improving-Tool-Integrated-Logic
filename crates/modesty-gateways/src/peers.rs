//! Gateway HTTP routes for Modesty peer-to-peer agent messaging (Slice 2).
//!
//! All handlers run behind `build_router`'s existing token/cookie auth,
//! Host header guard, Origin CSRF guard, and security headers middleware.

use std::str::FromStr;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use modesty_core::ModestyRuntime;
use modesty_peer::{
    decode_compressed_pubkey_bytes, generate_invite_token, seal_envelope, ContactCard,
    InnerPayload, MessageDirection, MessageKind, PayloadMeta, PeerContact, PeerError,
    PeerMessageRow, PeerStatus, TrustTier, DEFAULT_MAX_HOPS, MAX_TTL_SECS,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::peers_worker::{
    audit_peer_event, load_peer_config, open_identity_and_store, peer_http_client,
    relay_post_envelope, save_peer_config, PeerWorkerRegistry,
};

const DEFAULT_INVITE_TTL_SECS: i64 = 86_400;

fn json_no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn err_json(status: StatusCode, msg: impl Into<String>) -> Response {
    json_no_store(status, json!({ "ok": false, "error": msg.into() }))
}

fn contact_json(identity: &modesty_peer::PeerIdentity, c: &PeerContact) -> Value {
    let fingerprint = decode_compressed_pubkey_bytes(&c.id_pk)
        .ok()
        .map(|pk| identity.safety_fingerprint_with(&pk));
    json!({
        "peer_id": c.peer_id,
        "display_name": c.display_name,
        "relay_url": c.relay_url,
        "id_pk": c.id_pk,
        "enc_pk": c.enc_pk,
        "trust_tier": c.trust_tier.as_str(),
        "allowed_scope": c.allowed_scope,
        "status": c.status.as_str(),
        "max_auto_hops": c.max_auto_hops,
        "created_at": c.created_at,
        "last_seen_at": c.last_seen_at,
        "safety_fingerprint": fingerprint,
    })
}

fn message_json(m: &PeerMessageRow) -> Value {
    let artifacts: Value = serde_json::from_str(&m.artifacts_json).unwrap_or_else(|_| json!([]));
    json!({
        "msg_id": m.msg_id,
        "thread_id": m.thread_id,
        "peer_id": m.peer_id,
        "direction": m.direction.as_str(),
        "kind": m.kind.as_str(),
        "hop": m.hop,
        "status": m.status,
        "subject": m.subject,
        "body": m.body,
        "artifacts": artifacts,
        "created_at": m.created_at,
        "delivered_at": m.delivered_at,
    })
}

#[derive(Debug, Default, Deserialize)]
pub struct PeerConfigReq {
    pub relay_url: Option<String>,
    pub display_name: Option<String>,
    pub allow_http_local: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CardQuery {
    pub label: Option<String>,
    pub tier: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AddPeerReq {
    pub card_uri: String,
    #[serde(default)]
    pub trust_tier: Option<String>,
    #[serde(default)]
    pub allowed_scope: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ApprovePeerReq {
    pub trust_tier: Option<String>,
    pub allowed_scope: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdatePeerReq {
    pub trust_tier: Option<String>,
    pub allowed_scope: Option<Option<String>>,
    pub max_auto_hops: Option<u8>,
    pub block: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct MessagesQuery {
    pub thread_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct SendPeerReq {
    pub body: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub hop: Option<u8>,
    #[serde(default)]
    pub draft_only: Option<bool>,
}

/// `GET /api/peers/status`
pub async fn api_peers_status(
    State(rt): State<Arc<ModestyRuntime>>,
    State(workers): State<Arc<PeerWorkerRegistry>>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let cfg = load_peer_config(&data_dir);
    let (peer_id, contact_count, pending_inbound_count, draft_count) = {
        let (identity, store) = match open_identity_and_store(&data_dir) {
            Ok(pair) => pair,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let contacts = store.list_contacts().unwrap_or_default();
        let pending_inbound = contacts
            .iter()
            .filter(|c| c.status == PeerStatus::PendingInbound)
            .count();
        let drafts = store
            .count_messages_by_status("draft_pending_approval")
            .unwrap_or(0);
        (
            identity.peer_id().to_string(),
            contacts.len(),
            pending_inbound,
            drafts,
        )
    };
    let worker = workers.worker_status(&data_dir).await;

    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "peer_id": peer_id,
            "display_name": cfg.display_name,
            "relay_url": cfg.relay_url,
            "allow_http_local": cfg.allow_http_local,
            "enabled": cfg.enabled,
            "worker": worker,
            "contact_count": contact_count,
            "pending_inbound_count": pending_inbound_count,
            "draft_count": draft_count,
        }),
    )
}

/// `POST /api/peers/config`
pub async fn api_peers_configure(
    State(rt): State<Arc<ModestyRuntime>>,
    State(workers): State<Arc<PeerWorkerRegistry>>,
    Json(req): Json<PeerConfigReq>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let mut cfg = load_peer_config(&data_dir);
    if let Some(relay_url) = req.relay_url {
        cfg.relay_url = relay_url;
    }
    if let Some(display_name) = req.display_name {
        let trimmed = display_name.trim().to_string();
        if !trimmed.is_empty() {
            cfg.display_name = trimmed;
        }
    }
    if let Some(allow_http_local) = req.allow_http_local {
        cfg.allow_http_local = allow_http_local;
    }
    if let Some(enabled) = req.enabled {
        cfg.enabled = enabled;
    }

    let saved = match save_peer_config(&data_dir, &cfg) {
        Ok(c) => c,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, e.to_string()),
    };

    if saved.enabled && !saved.relay_url.is_empty() {
        workers.ensure_peer_worker_started(rt.clone()).await;
    } else {
        workers.stop_peer_worker(&data_dir).await;
    }

    let peer_id = open_identity_and_store(&data_dir)
        .map(|(id, _)| id.peer_id().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    audit_peer_event(&rt, "peer_config_updated", &peer_id, "-", "config", true);

    let worker = workers.worker_status(&data_dir).await;
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "peer_id": peer_id,
            "config": saved,
            "worker": worker,
        }),
    )
}

fn mint_card_for_runtime(
    rt: &ModestyRuntime,
    q: &CardQuery,
) -> Result<(ContactCard, String), (StatusCode, String)> {
    let data_dir = rt.data_dir_path();
    let cfg = load_peer_config(&data_dir);
    if cfg.relay_url.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "peer relay_url is not configured (POST /api/peers/config first)".to_string(),
        ));
    }
    let tier = match q.tier.as_deref() {
        Some(raw) => TrustTier::from_str(raw)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid tier: {e}")))?,
        None => TrustTier::AskFirst,
    };
    let (identity, store) = open_identity_and_store(&data_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let label = q.label.as_deref().unwrap_or("card");
    let inv = store
        .create_invite(label, tier, DEFAULT_INVITE_TTL_SECS)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let card = ContactCard::create(
        &identity,
        &cfg.display_name,
        &cfg.relay_url,
        &inv,
        cfg.allow_http_local,
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let uri = card.to_uri();
    Ok((card, uri))
}

fn render_card_qr_svg(uri: &str) -> Result<String, (StatusCode, String)> {
    let code = qrcode::QrCode::new(uri.as_bytes()).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not build peer card QR code".to_string(),
        )
    })?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(240, 240)
        .dark_color(qrcode::render::svg::Color("#0A0F1C"))
        .light_color(qrcode::render::svg::Color("#FFFFFF"))
        .build())
}

/// `GET /api/peers/card`
pub async fn api_peers_card(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<CardQuery>,
) -> Response {
    let (card, uri) = match mint_card_for_runtime(&rt, &q) {
        Ok(v) => v,
        Err((status, msg)) => return err_json(status, msg),
    };
    let svg = match render_card_qr_svg(&uri) {
        Ok(s) => s,
        Err((status, msg)) => return err_json(status, msg),
    };
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "peer_id": card.id,
            "name": card.name,
            "relay": card.relay,
            "uri": uri,
            "svg": svg,
            "invite_ttl_secs": DEFAULT_INVITE_TTL_SECS,
        }),
    )
}

/// `GET /api/peers/card.svg`
pub async fn api_peers_card_svg(
    State(rt): State<Arc<ModestyRuntime>>,
    Query(q): Query<CardQuery>,
) -> Response {
    let (_, uri) = match mint_card_for_runtime(&rt, &q) {
        Ok(v) => v,
        Err((status, msg)) => {
            return (status, [(header::CACHE_CONTROL, "no-store")], msg).into_response();
        }
    };
    let svg = match render_card_qr_svg(&uri) {
        Ok(s) => s,
        Err((status, msg)) => {
            return (status, [(header::CACHE_CONTROL, "no-store")], msg).into_response();
        }
    };
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        svg,
    )
        .into_response()
}

/// `GET /api/peers`
pub async fn api_peers_list(State(rt): State<Arc<ModestyRuntime>>) -> Response {
    let data_dir = rt.data_dir_path();
    let (identity, store) = match open_identity_and_store(&data_dir) {
        Ok(pair) => pair,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let contacts = match store.list_contacts() {
        Ok(list) => list,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let items: Vec<Value> = contacts
        .iter()
        .map(|c| contact_json(&identity, c))
        .collect();
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "peer_id": identity.peer_id(),
            "contacts": items,
        }),
    )
}

/// `POST /api/peers/add`
pub async fn api_peers_add(
    State(rt): State<Arc<ModestyRuntime>>,
    State(workers): State<Arc<PeerWorkerRegistry>>,
    Json(req): Json<AddPeerReq>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let cfg = load_peer_config(&data_dir);
    if cfg.relay_url.trim().is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "configure your own peer relay_url before adding a peer",
        );
    }
    if !cfg.enabled {
        return err_json(
            StatusCode::BAD_REQUEST,
            "peer messaging is disabled — enable your peer relay before adding a peer",
        );
    }
    // Ensure our own SSE worker is running so we will receive the peer's HelloAck.
    workers.ensure_peer_worker_started(rt.clone()).await;

    let tier = match req.trust_tier.as_deref() {
        Some(raw) => match TrustTier::from_str(raw) {
            Ok(t) => t,
            Err(e) => return err_json(StatusCode::BAD_REQUEST, format!("invalid trust_tier: {e}")),
        },
        None => TrustTier::AskFirst,
    };

    // Strip accidental CR/LF line-wrapping from SMS/email/chat copy-paste before parsing.
    let cleaned_uri: String = req
        .card_uri
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n'))
        .collect();
    let card = match ContactCard::from_uri(&cleaned_uri, cfg.allow_http_local) {
        Ok(c) => c,
        Err(e) => {
            return err_json(
                StatusCode::BAD_REQUEST,
                format!("invalid contact card: {e}"),
            )
        }
    };

    let now = Utc::now().timestamp();
    let thread_id = format!("thr_hello_{}", Uuid::new_v4().simple());

    // Prepare contact and sealed Hello envelope in a tight synchronous block.
    let (contact, contact_val, fp, env, payload_subject, payload_body) = {
        let (identity, store) = match open_identity_and_store(&data_dir) {
            Ok(pair) => pair,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if card.id == identity.peer_id() {
            return err_json(StatusCode::BAD_REQUEST, "cannot add self as a peer");
        }
        // Prevent silently overwriting Active or Blocked contacts.
        if let Ok(Some(existing)) = store.get_contact(&card.id) {
            if matches!(existing.status, PeerStatus::Active | PeerStatus::Blocked) {
                return err_json(
                    StatusCode::CONFLICT,
                    format!(
                        "peer '{}' already exists with status '{}'",
                        card.id,
                        existing.status.as_str()
                    ),
                );
            }
        }

        let contact = PeerContact {
            peer_id: card.id.clone(),
            display_name: card.name.clone(),
            relay_url: card.relay.clone(),
            id_pk: card.ik.clone(),
            enc_pk: card.ek.clone(),
            trust_tier: tier,
            allowed_scope: req.allowed_scope.clone(),
            status: PeerStatus::PendingOutbound,
            max_auto_hops: DEFAULT_MAX_HOPS,
            created_at: now,
            last_seen_at: None,
        };

        let my_card_inv = generate_invite_token();
        let my_card = match ContactCard::create(
            &identity,
            &cfg.display_name,
            &cfg.relay_url,
            &my_card_inv,
            cfg.allow_http_local,
        ) {
            Ok(c) => c,
            Err(e) => return err_json(StatusCode::BAD_REQUEST, e.to_string()),
        };

        let payload = InnerPayload {
            kind: MessageKind::Hello,
            thread_id: thread_id.clone(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: None,
            subject: Some("Peer handshake".to_string()),
            body: format!("{} wants to connect.", cfg.display_name),
            artifacts: Vec::new(),
            meta: PayloadMeta::default(),
            card_uri: Some(my_card.to_uri()),
            invite_token: Some(card.inv.clone()),
        };
        let env = match seal_envelope(&identity, &card.id, &card.ek, &payload, MAX_TTL_SECS) {
            Ok(e) => e,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };

        let fp = decode_compressed_pubkey_bytes(&card.ik)
            .ok()
            .map(|pk| identity.safety_fingerprint_with(&pk));
        let contact_val = contact_json(&identity, &contact);
        (contact, contact_val, fp, env, payload.subject, payload.body)
    };

    // Deliver Hello to the peer's relay BEFORE persisting contact as PendingOutbound.
    let client = peer_http_client();
    if let Err(e) = relay_post_envelope(&client, &card.relay, cfg.allow_http_local, &env).await {
        audit_peer_event(
            &rt,
            "peer_hello_send_failed",
            &card.id,
            &env.msg_id,
            "hello",
            false,
        );
        return err_json(
            StatusCode::BAD_GATEWAY,
            format!("failed to post Hello to peer relay: {e}"),
        );
    }

    if let Ok((_, store)) = open_identity_and_store(&data_dir) {
        if let Err(e) = store.upsert_contact(&contact) {
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        let row = PeerMessageRow {
            msg_id: env.msg_id.clone(),
            thread_id,
            peer_id: card.id.clone(),
            direction: MessageDirection::Outbound,
            kind: MessageKind::Hello,
            hop: 0,
            status: "sent".to_string(),
            subject: payload_subject,
            body: payload_body,
            artifacts_json: "[]".to_string(),
            created_at: now,
            delivered_at: Some(now),
        };
        let _ = store.save_message(&row);
    }
    audit_peer_event(&rt, "peer_hello_sent", &card.id, &env.msg_id, "hello", true);

    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "contact": contact_val,
            "msg_id": env.msg_id,
            "safety_fingerprint": fp,
        }),
    )
}

/// `POST /api/peers/:peer_id/approve`
pub async fn api_peers_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(peer_id): Path<String>,
    body: Option<Json<ApprovePeerReq>>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let cfg = load_peer_config(&data_dir);
    let req = body.map(|Json(b)| b).unwrap_or_default();

    // Validate request parameters BEFORE mutating any database state!
    let tier_opt = match req.trust_tier.as_deref() {
        Some(raw) => match TrustTier::from_str(raw) {
            Ok(t) => Some(t),
            Err(e) => return err_json(StatusCode::BAD_REQUEST, format!("invalid trust_tier: {e}")),
        },
        None => None,
    };
    let scope_opt = req.allowed_scope.as_deref().map(Some);

    let (updated_contact, contact_val, thread_id, env, payload_subject, payload_body) = {
        let (identity, store) = match open_identity_and_store(&data_dir) {
            Ok(pair) => pair,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let contact = match store.get_contact(&peer_id) {
            Ok(Some(c)) => c,
            Ok(None) => return err_json(StatusCode::NOT_FOUND, "peer not found"),
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if contact.status != PeerStatus::PendingInbound {
            return err_json(
                StatusCode::CONFLICT,
                format!(
                    "peer status is '{}', expected 'pending_inbound'",
                    contact.status.as_str()
                ),
            );
        }

        // Require the inbound Hello row AND a valid single-use invite token.
        let recent = store.list_peer_messages(&peer_id, 20).unwrap_or_default();
        let Some(hello_row) = recent
            .iter()
            .rev()
            .find(|m| m.direction == MessageDirection::Inbound && m.kind == MessageKind::Hello)
        else {
            return err_json(
                StatusCode::CONFLICT,
                "cannot approve peer: inbound Hello handshake record missing",
            );
        };
        let inv_token = serde_json::from_str::<Value>(&hello_row.artifacts_json)
            .ok()
            .and_then(|v| {
                v.get("invite_token")
                    .and_then(|s| s.as_str())
                    .map(str::to_string)
            })
            .filter(|s| !s.trim().is_empty());
        let Some(inv) = inv_token else {
            return err_json(
                StatusCode::CONFLICT,
                "cannot approve peer: handshake invite token missing",
            );
        };

        // Strictly consume single-use invite bound to this peer_id (different peers fail!).
        if let Err(e) = store.consume_invite(&inv, &peer_id) {
            return err_json(
                StatusCode::CONFLICT,
                format!("invite validation failed: {e}"),
            );
        }

        let _ = store.update_message_status(
            &hello_row.msg_id,
            "approved",
            Some(Utc::now().timestamp()),
        );
        if let Err(e) = store.approve_contact(&peer_id) {
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }

        let updated_contact = if tier_opt.is_some() || scope_opt.is_some() {
            match store.update_contact_policy(&peer_id, tier_opt, scope_opt, None) {
                Ok(c) => c,
                Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        } else {
            match store.get_contact(&peer_id) {
                Ok(Some(c)) => c,
                _ => contact.clone(),
            }
        };

        let thread_id = hello_row.thread_id.clone();
        let payload = InnerPayload {
            kind: MessageKind::HelloAck,
            thread_id: thread_id.clone(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: Some(hello_row.msg_id.clone()),
            subject: Some("Handshake accepted".to_string()),
            body: format!("{} accepted your connection.", cfg.display_name),
            artifacts: Vec::new(),
            meta: PayloadMeta::default(),
            card_uri: None,
            invite_token: None,
        };
        let env = match seal_envelope(
            &identity,
            &updated_contact.peer_id,
            &updated_contact.enc_pk,
            &payload,
            MAX_TTL_SECS,
        ) {
            Ok(e) => e,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };

        let contact_val = contact_json(&identity, &updated_contact);
        (
            updated_contact,
            contact_val,
            thread_id,
            env,
            payload.subject,
            payload.body,
        )
    };

    let client = peer_http_client();
    if let Err(e) = relay_post_envelope(
        &client,
        &updated_contact.relay_url,
        cfg.allow_http_local,
        &env,
    )
    .await
    {
        audit_peer_event(
            &rt,
            "peer_hello_ack_failed",
            &peer_id,
            &env.msg_id,
            "hello_ack",
            false,
        );
        return err_json(
            StatusCode::BAD_GATEWAY,
            format!("contact approved locally, but failed to post HelloAck: {e}"),
        );
    }

    let now = Utc::now().timestamp();
    if let Ok((_, store)) = open_identity_and_store(&data_dir) {
        let row = PeerMessageRow {
            msg_id: env.msg_id.clone(),
            thread_id,
            peer_id: peer_id.clone(),
            direction: MessageDirection::Outbound,
            kind: MessageKind::HelloAck,
            hop: 0,
            status: "sent".to_string(),
            subject: payload_subject,
            body: payload_body,
            artifacts_json: "[]".to_string(),
            created_at: now,
            delivered_at: Some(now),
        };
        let _ = store.save_message(&row);
    }
    audit_peer_event(
        &rt,
        "peer_handshake_approved",
        &peer_id,
        &env.msg_id,
        "hello_ack",
        true,
    );

    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "contact": contact_val,
            "msg_id": env.msg_id,
        }),
    )
}

/// `PATCH /api/peers/:peer_id`
pub async fn api_peers_update(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(peer_id): Path<String>,
    Json(req): Json<UpdatePeerReq>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let (identity, store) = match open_identity_and_store(&data_dir) {
        Ok(pair) => pair,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if req.block == Some(true) {
        if let Err(e) = store.block_contact(&peer_id) {
            let code = match e {
                PeerError::ContactNotFound(_) => StatusCode::NOT_FOUND,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            return err_json(code, e.to_string());
        }
        audit_peer_event(&rt, "peer_blocked", &peer_id, "-", "policy", true);
        let contact = store.get_contact(&peer_id).ok().flatten();
        return json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "blocked": true,
                "contact": contact.as_ref().map(|c| contact_json(&identity, c)),
            }),
        );
    }

    let tier_opt = match req.trust_tier.as_deref() {
        Some(raw) => match TrustTier::from_str(raw) {
            Ok(t) => Some(t),
            Err(e) => return err_json(StatusCode::BAD_REQUEST, format!("invalid trust_tier: {e}")),
        },
        None => None,
    };
    let scope_opt = req.allowed_scope.as_ref().map(|inner| inner.as_deref());
    let updated =
        match store.update_contact_policy(&peer_id, tier_opt, scope_opt, req.max_auto_hops) {
            Ok(c) => c,
            Err(PeerError::ContactNotFound(msg)) => return err_json(StatusCode::NOT_FOUND, msg),
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    audit_peer_event(&rt, "peer_policy_updated", &peer_id, "-", "policy", true);

    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "contact": contact_json(&identity, &updated),
        }),
    )
}

/// `DELETE /api/peers/:peer_id`
pub async fn api_peers_delete(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(peer_id): Path<String>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let (_, store) = match open_identity_and_store(&data_dir) {
        Ok(pair) => pair,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if let Err(e) = store.delete_contact(&peer_id) {
        let code = match e {
            PeerError::ContactNotFound(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        return err_json(code, e.to_string());
    }
    audit_peer_event(&rt, "peer_deleted", &peer_id, "-", "policy", true);
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "deleted": true,
            "peer_id": peer_id,
        }),
    )
}

/// `GET /api/peers/:peer_id/messages`
pub async fn api_peers_messages(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(peer_id): Path<String>,
    Query(q): Query<MessagesQuery>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let (_, store) = match open_identity_and_store(&data_dir) {
        Ok(pair) => pair,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let rows = if let Some(tid) = q.thread_id.as_deref() {
        match store.list_thread_messages(tid) {
            Ok(list) => list.into_iter().filter(|m| m.peer_id == peer_id).collect(),
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    } else {
        match store.list_peer_messages(&peer_id, q.limit.unwrap_or(50)) {
            Ok(list) => list,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    };

    let items: Vec<Value> = rows.iter().map(message_json).collect();
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "peer_id": peer_id,
            "messages": items,
        }),
    )
}

/// `GET /api/peers/drafts`
pub async fn api_peers_drafts(State(rt): State<Arc<ModestyRuntime>>) -> Response {
    let data_dir = rt.data_dir_path();
    let (_, store) = match open_identity_and_store(&data_dir) {
        Ok(pair) => pair,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let drafts = match store.list_messages_by_status("draft_pending_approval", 100) {
        Ok(list) => list,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let items: Vec<Value> = drafts.iter().map(message_json).collect();
    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "drafts": items,
        }),
    )
}

/// `POST /api/peers/:peer_id/send`
pub async fn api_peers_send(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(peer_id): Path<String>,
    Json(req): Json<SendPeerReq>,
) -> Response {
    let kind = match req.kind.as_deref() {
        Some(raw) => match MessageKind::from_str(raw) {
            Ok(k) => k,
            Err(e) => return err_json(StatusCode::BAD_REQUEST, format!("invalid kind: {e}")),
        },
        None => MessageKind::Question,
    };
    if !matches!(kind, MessageKind::Ping | MessageKind::Stop) && req.body.trim().is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "message body cannot be empty");
    }

    let scrubbed_body = rt.scrub(&req.body);
    let scrubbed_subject = req.subject.as_deref().map(|s| rt.scrub(s));

    let data_dir = rt.data_dir_path();
    let cfg = load_peer_config(&data_dir);
    let thread_id = req
        .thread_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("thr_{}", Uuid::new_v4().simple()));
    let hop = req.hop.unwrap_or(0);
    let now = Utc::now().timestamp();

    enum SendPlan {
        Draft(String),
        Deliver {
            relay_url: String,
            env: modesty_peer::OuterEnvelope,
        },
    }

    let plan = {
        let (identity, store) = match open_identity_and_store(&data_dir) {
            Ok(pair) => pair,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let contact = match store.get_contact(&peer_id) {
            Ok(Some(c)) => c,
            Ok(None) => return err_json(StatusCode::NOT_FOUND, "peer not found"),
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if contact.status != PeerStatus::Active {
            return err_json(
                StatusCode::CONFLICT,
                format!("peer is not active (status: '{}')", contact.status.as_str()),
            );
        }

        if req.draft_only == Some(true) {
            let msg_id = Uuid::new_v4().to_string();
            let row = PeerMessageRow {
                msg_id: msg_id.clone(),
                thread_id: thread_id.clone(),
                peer_id: peer_id.clone(),
                direction: MessageDirection::Outbound,
                kind,
                hop,
                status: "draft_pending_approval".to_string(),
                subject: scrubbed_subject.clone(),
                body: scrubbed_body.clone(),
                artifacts_json: "[]".to_string(),
                created_at: now,
                delivered_at: None,
            };
            if let Err(e) = store.save_message(&row) {
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            SendPlan::Draft(msg_id)
        } else {
            let payload = InnerPayload {
                kind,
                thread_id: thread_id.clone(),
                hop,
                max_hops: contact.max_auto_hops,
                reply_to: req.reply_to,
                subject: scrubbed_subject.clone(),
                body: scrubbed_body.clone(),
                artifacts: Vec::new(),
                meta: PayloadMeta::default(),
                card_uri: None,
                invite_token: None,
            };
            let env = match seal_envelope(
                &identity,
                &contact.peer_id,
                &contact.enc_pk,
                &payload,
                MAX_TTL_SECS,
            ) {
                Ok(e) => e,
                Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
            SendPlan::Deliver {
                relay_url: contact.relay_url,
                env,
            }
        }
    };

    match plan {
        SendPlan::Draft(msg_id) => {
            audit_peer_event(
                &rt,
                "peer_draft_created",
                &peer_id,
                &msg_id,
                kind.as_str(),
                true,
            );
            json_no_store(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "queued_draft": true,
                    "msg_id": msg_id,
                    "thread_id": thread_id,
                    "status": "draft_pending_approval",
                }),
            )
        }
        SendPlan::Deliver { relay_url, env } => {
            let client = peer_http_client();
            if let Err(e) =
                relay_post_envelope(&client, &relay_url, cfg.allow_http_local, &env).await
            {
                audit_peer_event(
                    &rt,
                    "peer_message_send_failed",
                    &peer_id,
                    &env.msg_id,
                    kind.as_str(),
                    false,
                );
                return err_json(
                    StatusCode::BAD_GATEWAY,
                    format!("failed to post envelope to peer relay: {e}"),
                );
            }

            if let Ok((_, store)) = open_identity_and_store(&data_dir) {
                let row = PeerMessageRow {
                    msg_id: env.msg_id.clone(),
                    thread_id: thread_id.clone(),
                    peer_id: peer_id.clone(),
                    direction: MessageDirection::Outbound,
                    kind,
                    hop,
                    status: "sent".to_string(),
                    subject: scrubbed_subject,
                    body: scrubbed_body,
                    artifacts_json: "[]".to_string(),
                    created_at: now,
                    delivered_at: Some(now),
                };
                if let Err(e) = store.save_message(&row) {
                    return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            }
            audit_peer_event(
                &rt,
                "peer_message_sent",
                &peer_id,
                &env.msg_id,
                kind.as_str(),
                true,
            );

            json_no_store(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "queued_draft": false,
                    "msg_id": env.msg_id,
                    "thread_id": thread_id,
                    "status": "sent",
                }),
            )
        }
    }
}

/// `POST /api/peers/messages/:msg_id/approve`
///
/// Atomically claims the draft (`draft_pending_approval` -> `sending`) before
/// posting to prevent double-send TOCTOU races.
pub async fn api_peers_message_approve(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(msg_id): Path<String>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let cfg = load_peer_config(&data_dir);

    let (msg, contact_relay, env) = {
        let (identity, store) = match open_identity_and_store(&data_dir) {
            Ok(pair) => pair,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let msg = match store.get_message(&msg_id) {
            Ok(Some(m)) => m,
            Ok(None) => return err_json(StatusCode::NOT_FOUND, "message not found"),
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if msg.direction != MessageDirection::Outbound || msg.status != "draft_pending_approval" {
            return err_json(
                StatusCode::CONFLICT,
                format!(
                    "message '{}' is not an outbound draft pending approval (status='{}')",
                    msg.msg_id, msg.status
                ),
            );
        }
        let contact = match store.get_contact(&msg.peer_id) {
            Ok(Some(c)) => c,
            Ok(None) => return err_json(StatusCode::NOT_FOUND, "peer not found"),
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if contact.status != PeerStatus::Active {
            return err_json(
                StatusCode::CONFLICT,
                format!("peer is not active (status: '{}')", contact.status.as_str()),
            );
        }

        // Atomic state transition prevents concurrent double-send.
        let claimed = match store.transition_message_status(
            &msg.msg_id,
            "draft_pending_approval",
            Some(MessageDirection::Outbound),
            "sending",
            None,
        ) {
            Ok(b) => b,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if !claimed {
            return err_json(
                StatusCode::CONFLICT,
                format!("draft '{}' is already being sent or resolved", msg.msg_id),
            );
        }

        let payload = InnerPayload {
            kind: msg.kind,
            thread_id: msg.thread_id.clone(),
            hop: msg.hop,
            max_hops: contact.max_auto_hops,
            reply_to: None,
            subject: msg.subject.clone(),
            body: msg.body.clone(),
            artifacts: Vec::new(),
            meta: PayloadMeta::default(),
            card_uri: None,
            invite_token: None,
        };
        let env = match seal_envelope(
            &identity,
            &contact.peer_id,
            &contact.enc_pk,
            &payload,
            MAX_TTL_SECS,
        ) {
            Ok(e) => e,
            Err(e) => {
                let _ = store.update_message_status(&msg.msg_id, "draft_pending_approval", None);
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
        };
        (msg, contact.relay_url, env)
    };

    let client = peer_http_client();
    if let Err(e) = relay_post_envelope(&client, &contact_relay, cfg.allow_http_local, &env).await {
        // Revert to draft_pending_approval so user can retry once relay recovers.
        if let Ok((_, store)) = open_identity_and_store(&data_dir) {
            let _ = store.transition_message_status(
                &msg.msg_id,
                "sending",
                Some(MessageDirection::Outbound),
                "draft_pending_approval",
                None,
            );
        }
        audit_peer_event(
            &rt,
            "peer_draft_approve_failed",
            &msg.peer_id,
            &msg.msg_id,
            msg.kind.as_str(),
            false,
        );
        return err_json(
            StatusCode::BAD_GATEWAY,
            format!("failed to deliver approved draft: {e}"),
        );
    }

    let now = Utc::now().timestamp();
    if let Ok((_, store)) = open_identity_and_store(&data_dir) {
        let _ = store.transition_message_status(
            &msg.msg_id,
            "sending",
            Some(MessageDirection::Outbound),
            "sent",
            Some(now),
        );
    }
    audit_peer_event(
        &rt,
        "peer_draft_approved",
        &msg.peer_id,
        &msg.msg_id,
        msg.kind.as_str(),
        true,
    );

    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "msg_id": msg.msg_id,
            "sent_envelope_id": env.msg_id,
            "status": "sent",
        }),
    )
}

/// `POST /api/peers/messages/:msg_id/reject`
pub async fn api_peers_message_reject(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(msg_id): Path<String>,
) -> Response {
    let data_dir = rt.data_dir_path();
    let (_, store) = match open_identity_and_store(&data_dir) {
        Ok(pair) => pair,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let msg = match store.get_message(&msg_id) {
        Ok(Some(m)) => m,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "message not found"),
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let transitioned = match store.transition_message_status(
        &msg.msg_id,
        "draft_pending_approval",
        None,
        "rejected",
        None,
    ) {
        Ok(b) => b,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if !transitioned {
        return err_json(
            StatusCode::CONFLICT,
            format!(
                "message '{}' is not pending approval (status='{}')",
                msg.msg_id, msg.status
            ),
        );
    }
    audit_peer_event(
        &rt,
        "peer_draft_rejected",
        &msg.peer_id,
        &msg.msg_id,
        msg.kind.as_str(),
        true,
    );

    json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "msg_id": msg.msg_id,
            "status": "rejected",
        }),
    )
}
