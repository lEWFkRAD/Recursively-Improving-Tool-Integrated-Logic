use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use modesty_peer::{
    open_envelope, open_hello_envelope, seal_envelope, ContactCard, InnerPayload, MessageDirection,
    MessageKind, OuterEnvelope, PayloadMeta, PeerContact, PeerIdentity, PeerMessageRow, PeerStatus,
    PeerStore, TrustTier, DEFAULT_MAX_HOPS,
};
use modesty_relay::{build_router, RelayConfig, RelayState};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::timeout;

// ---- Test Harness: Ephemeral modesty-relay Server ----

struct TestRelay {
    base_url: String,
    public_host: String,
    _dir: TempDir,
    server_task: JoinHandle<()>,
}

impl TestRelay {
    async fn start(mut config: RelayConfig) -> Self {
        let dir = TempDir::new().expect("create temp dir for relay db");
        config.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        config.db_path = dir.path().join("relay.db");
        let public_host = config.public_host.clone();

        let state = Arc::new(RelayState::open(config).expect("open RelayState"));
        let app = build_router(Arc::clone(&state));
        let listener = TcpListener::bind(state.config.bind_addr)
            .await
            .expect("bind ephemeral 127.0.0.1:0 listener");
        let addr = listener.local_addr().expect("read bound local_addr");

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        Self {
            base_url: format!("http://{addr}"),
            public_host,
            _dir: dir,
            server_task,
        }
    }

    async fn start_default() -> Self {
        let cfg = RelayConfig {
            public_host: "127.0.0.1".to_string(),
            ..RelayConfig::default()
        };
        Self::start(cfg).await
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

// ---- Test Harness: Simulated Modesty Peer Daemon ----

struct SimulatedPeer {
    name: String,
    identity: PeerIdentity,
    store: PeerStore,
    _dir: TempDir,
}

impl SimulatedPeer {
    fn new(name: &str) -> Self {
        let dir = TempDir::new().expect("create temp dir for peer");
        let id_path = dir.path().join("identity.key");
        let db_path = dir.path().join("peers.db");
        let identity = PeerIdentity::load_or_create(&id_path).expect("create PeerIdentity");
        let store = PeerStore::open(&db_path).expect("open PeerStore");
        Self {
            name: name.to_string(),
            identity,
            store,
            _dir: dir,
        }
    }

    fn peer_id(&self) -> &str {
        self.identity.peer_id()
    }

    fn mint_invite_and_card(
        &self,
        relay_url: &str,
        label: &str,
        tier: TrustTier,
    ) -> (String, ContactCard, String) {
        let inv = self
            .store
            .create_invite(label, tier, 3600)
            .expect("create invite");
        let card = ContactCard::create(&self.identity, &self.name, relay_url, &inv, true)
            .expect("create ContactCard");
        let uri = card.to_uri();
        (inv, card, uri)
    }

    fn save_message_row(
        &self,
        msg_id: &str,
        peer_id: &str,
        direction: MessageDirection,
        payload: &InnerPayload,
        status: &str,
    ) {
        let now = Utc::now().timestamp();
        let row = PeerMessageRow {
            msg_id: msg_id.to_string(),
            thread_id: payload.thread_id.clone(),
            peer_id: peer_id.to_string(),
            direction,
            kind: payload.kind,
            hop: payload.hop,
            status: status.to_string(),
            subject: payload.subject.clone(),
            body: payload.body.clone(),
            artifacts_json: serde_json::to_string(&payload.artifacts).unwrap(),
            created_at: now,
            delivered_at: Some(now),
        };
        self.store.save_message(&row).expect("save_message");
    }
}

// ---- Wire Helpers & Incremental SSE Reader ----

#[derive(Debug, Deserialize)]
struct ChallengeResp {
    nonce: String,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct SessionResp {
    token: String,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct EnqueueResp {
    ok: bool,
    msg_id: String,
    seq_id: Option<i64>,
    duplicate: bool,
}

#[derive(Debug, Deserialize)]
struct AckResp {
    ok: bool,
    deleted: usize,
}

#[derive(Debug, Clone)]
struct SseEvent {
    id: Option<String>,
    event: Option<String>,
    data: String,
}

struct SseReader {
    resp: reqwest::Response,
    buf: String,
}

impl SseReader {
    fn from_response(resp: reqwest::Response) -> Self {
        Self {
            resp,
            buf: String::new(),
        }
    }

    fn try_pop_event(&mut self) -> Option<SseEvent> {
        loop {
            // Normalize CRLF -> LF so block splitting is uniform across HTTP stacks.
            if self.buf.contains("\r\n") {
                self.buf = self.buf.replace("\r\n", "\n");
            }
            let sep = self.buf.find("\n\n")?;
            let block = self.buf[..sep].to_string();
            self.buf.drain(..sep + 2);

            let mut id = None;
            let mut event = None;
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if line.starts_with(':') || line.is_empty() {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("id:") {
                    id = Some(rest.trim_start().to_string());
                } else if let Some(rest) = line.strip_prefix("event:") {
                    event = Some(rest.trim_start().to_string());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_string());
                }
            }

            if !data_lines.is_empty() || id.is_some() || event.is_some() {
                return Some(SseEvent {
                    id,
                    event,
                    data: data_lines.join("\n"),
                });
            }
        }
    }

    async fn next_event(&mut self, wait: Duration) -> Option<SseEvent> {
        timeout(wait, async {
            loop {
                if let Some(ev) = self.try_pop_event() {
                    return Some(ev);
                }
                match self.resp.chunk().await {
                    Ok(Some(chunk)) => {
                        let text = String::from_utf8_lossy(&chunk);
                        self.buf.push_str(&text);
                    }
                    Err(e) => panic!("SSE stream error: {e}"),
                    Ok(None) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }
}

async fn request_challenge(
    client: &Client,
    base_url: &str,
    peer: &PeerIdentity,
) -> reqwest::Response {
    client
        .post(format!("{base_url}/v1/auth/challenge"))
        .json(&json!({
            "peer_id": peer.peer_id(),
            "ik": peer.id_pk_b64(),
        }))
        .send()
        .await
        .expect("POST /v1/auth/challenge")
}

async fn authenticate(client: &Client, relay: &TestRelay, peer: &PeerIdentity) -> String {
    let ch_resp = request_challenge(client, &relay.base_url, peer).await;
    assert_eq!(ch_resp.status(), StatusCode::OK, "challenge should succeed");
    let ch: ChallengeResp = ch_resp.json().await.expect("parse ChallengeResp");
    assert!(!ch.nonce.is_empty());
    assert!(ch.expires_in > 0);

    let sig = peer.sign_relay_auth(&relay.public_host, &ch.nonce);
    let sess_resp = client
        .post(format!("{}/v1/auth/session", relay.base_url))
        .json(&json!({
            "peer_id": peer.peer_id(),
            "ik": peer.id_pk_b64(),
            "nonce": ch.nonce,
            "sig": sig,
        }))
        .send()
        .await
        .expect("POST /v1/auth/session");
    assert_eq!(
        sess_resp.status(),
        StatusCode::OK,
        "session auth should succeed"
    );
    let sess: SessionResp = sess_resp.json().await.expect("parse SessionResp");
    assert!(!sess.token.is_empty());
    assert!(sess.expires_in > 0);
    sess.token
}

async fn post_envelope(
    client: &Client,
    base_url: &str,
    env: &OuterEnvelope,
) -> (StatusCode, EnqueueResp) {
    let resp = client
        .post(format!("{base_url}/v1/envelopes"))
        .json(env)
        .send()
        .await
        .expect("POST /v1/envelopes");
    let status = resp.status();
    let body: EnqueueResp = resp.json().await.expect("parse EnqueueResp");
    (status, body)
}

async fn open_sse(
    client: &Client,
    base_url: &str,
    token: &str,
    last_event_id: Option<&str>,
) -> SseReader {
    let mut req = client
        .get(format!("{base_url}/v1/mailbox/stream"))
        .bearer_auth(token);
    if let Some(id) = last_event_id {
        req = req.header("Last-Event-ID", id);
    }
    let resp = req.send().await.expect("GET /v1/mailbox/stream");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "SSE stream should return 200 OK"
    );
    SseReader::from_response(resp)
}

async fn ack_messages(client: &Client, base_url: &str, token: &str, msg_ids: &[&str]) -> AckResp {
    let resp = client
        .post(format!("{base_url}/v1/mailbox/ack"))
        .bearer_auth(token)
        .json(&json!({ "msg_ids": msg_ids }))
        .send()
        .await
        .expect("POST /v1/mailbox/ack");
    assert_eq!(resp.status(), StatusCode::OK, "ACK should return 200 OK");
    resp.json().await.expect("parse AckResp")
}

// ---- Scenario 1: Pairing, Live SSE, Offline Queue, ACK, Question/Reply, Last-Event-ID ----

#[tokio::test]
async fn e2e_pairing_live_sse_offline_queue_and_ack() {
    let relay = TestRelay::start_default().await;
    let client = Client::new();

    // 1. Healthz probe
    let health_resp = client
        .get(format!("{}/healthz", relay.base_url))
        .send()
        .await
        .expect("GET /healthz");
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health: Value = health_resp.json().await.expect("parse healthz JSON");
    assert_eq!(health["ok"], json!(true));
    assert_eq!(health["service"], json!("modesty-relay"));

    // 2. Create Alice & Bob simulated daemons
    let alice = SimulatedPeer::new("Alice");
    let bob = SimulatedPeer::new("Bob");

    // 3. Alice mints an invite + signed ContactCard URI; Bob parses & verifies Alice's card
    let (_alice_inv, alice_card, alice_card_uri) =
        alice.mint_invite_and_card(&relay.base_url, "for-bob", TrustTier::ReadAnswer);
    let parsed_alice_card =
        ContactCard::from_uri(&alice_card_uri, true).expect("Bob parses & verifies Alice card");
    assert_eq!(parsed_alice_card, alice_card);

    // Bob records Alice as PendingOutbound and mints his own ContactCard to embed in Hello
    let bob_contact_alice = PeerContact::new(
        &parsed_alice_card.id,
        &parsed_alice_card.name,
        &parsed_alice_card.relay,
        &parsed_alice_card.ik,
        &parsed_alice_card.ek,
        PeerStatus::PendingOutbound,
    );
    bob.store
        .upsert_contact(&bob_contact_alice)
        .expect("Bob stores pending Alice contact");
    let (_bob_inv, bob_card, _bob_card_uri) =
        bob.mint_invite_and_card(&relay.base_url, "self-card", TrustTier::AskFirst);

    // 4. Bob authenticates via challenge-response and opens a live SSE stream
    let bob_token = authenticate(&client, &relay, &bob.identity).await;
    let mut bob_sse = open_sse(&client, &relay.base_url, &bob_token, None).await;

    // 5. Bob sends encrypted Hello to Alice while Alice is OFFLINE
    let hello_payload = InnerPayload::hello(&bob_card, &parsed_alice_card.inv);
    let hello_thread_id = hello_payload.thread_id.clone();
    let hello_env = seal_envelope(
        &bob.identity,
        &parsed_alice_card.id,
        &parsed_alice_card.ek,
        &hello_payload,
        3600,
    )
    .expect("seal Hello envelope");
    let (status, enq) = post_envelope(&client, &relay.base_url, &hello_env).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(enq.ok);
    assert!(!enq.duplicate);
    assert_eq!(enq.msg_id, hello_env.msg_id);
    let hello_seq_id = enq.seq_id.expect("seq_id assigned for Hello");

    // 6. Alice comes online, authenticates, opens SSE, and receives queued Hello with id == seq_id
    let alice_token = authenticate(&client, &relay, &alice.identity).await;
    let mut alice_sse = open_sse(&client, &relay.base_url, &alice_token, None).await;

    let hello_ev = alice_sse
        .next_event(Duration::from_secs(3))
        .await
        .expect("Alice receives queued Hello over SSE");
    assert_eq!(hello_ev.event.as_deref(), Some("envelope"));
    assert_eq!(
        hello_ev.id.as_deref(),
        Some(hello_seq_id.to_string().as_str())
    );

    let received_hello_env: OuterEnvelope =
        serde_json::from_str(&hello_ev.data).expect("parse Hello OuterEnvelope");
    assert_eq!(received_hello_env.msg_id, hello_env.msg_id);

    // Alice opens Hello, verifies invite, consumes invite in PeerStore, approves Bob
    let (opened_hello, verified_bob_card) =
        open_hello_envelope(&alice.identity, &received_hello_env, true, |inv_tok| {
            alice.store.validate_invite(inv_tok).map(|_| ())
        })
        .expect("Alice verifies and decrypts Hello");
    assert_eq!(opened_hello.kind, MessageKind::Hello);
    assert_eq!(opened_hello.thread_id, hello_thread_id);
    assert_eq!(verified_bob_card, bob_card);

    let consumed_inv = alice
        .store
        .consume_invite(
            opened_hello.invite_token.as_deref().unwrap(),
            &verified_bob_card.id,
        )
        .expect("Alice consumes invite");
    assert_eq!(consumed_inv.consumed_by.as_deref(), Some(bob.peer_id()));
    // Re-using the same single-use invite must now fail
    assert!(alice
        .store
        .consume_invite(
            opened_hello.invite_token.as_deref().unwrap(),
            &verified_bob_card.id,
        )
        .is_err());

    let mut alice_contact_bob = PeerContact::new(
        &verified_bob_card.id,
        &verified_bob_card.name,
        &verified_bob_card.relay,
        &verified_bob_card.ik,
        &verified_bob_card.ek,
        PeerStatus::PendingInbound,
    );
    alice_contact_bob.trust_tier = consumed_inv.default_tier;
    alice
        .store
        .upsert_contact(&alice_contact_bob)
        .expect("Alice inserts pending Bob");
    alice
        .store
        .approve_contact(bob.peer_id())
        .expect("Alice approves Bob");
    assert_eq!(
        alice
            .store
            .get_contact(bob.peer_id())
            .unwrap()
            .unwrap()
            .status,
        PeerStatus::Active
    );

    // Alice ACKs the Hello message
    let ack = ack_messages(&client, &relay.base_url, &alice_token, &[&hello_env.msg_id]).await;
    assert!(ack.ok);
    assert_eq!(ack.deleted, 1);

    // Alice sends HelloAck to Bob
    let hello_ack_payload = InnerPayload::hello_ack(
        &alice_card,
        &hello_thread_id,
        Some(hello_env.msg_id.clone()),
    );
    let hello_ack_env = seal_envelope(
        &alice.identity,
        bob.peer_id(),
        &verified_bob_card.ek,
        &hello_ack_payload,
        3600,
    )
    .expect("seal HelloAck");
    let (status, ack_enq) = post_envelope(&client, &relay.base_url, &hello_ack_env).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(ack_enq.msg_id, hello_ack_env.msg_id);

    // 7. Bob receives HelloAck in real time on his already-open SSE stream, opens, marks Alice Active, ACKs
    let hello_ack_ev = bob_sse
        .next_event(Duration::from_secs(3))
        .await
        .expect("Bob receives HelloAck live over SSE");
    assert_eq!(hello_ack_ev.event.as_deref(), Some("envelope"));
    let received_hello_ack_env: OuterEnvelope =
        serde_json::from_str(&hello_ack_ev.data).expect("parse HelloAck OuterEnvelope");
    let opened_hello_ack = open_envelope(
        &bob.identity,
        &parsed_alice_card.ik,
        &received_hello_ack_env,
    )
    .expect("Bob verifies & opens HelloAck");
    assert_eq!(opened_hello_ack.kind, MessageKind::HelloAck);
    assert_eq!(opened_hello_ack.thread_id, hello_thread_id);
    assert_eq!(
        opened_hello_ack.reply_to.as_deref(),
        Some(hello_env.msg_id.as_str())
    );

    bob.store
        .approve_contact(alice.peer_id())
        .expect("Bob marks Alice Active");
    assert_eq!(
        bob.store
            .get_contact(alice.peer_id())
            .unwrap()
            .unwrap()
            .status,
        PeerStatus::Active
    );
    let bob_ack = ack_messages(
        &client,
        &relay.base_url,
        &bob_token,
        &[&hello_ack_env.msg_id],
    )
    .await;
    assert_eq!(bob_ack.deleted, 1);

    // 8. Live Question (Alice -> Bob) and Reply (Bob -> Alice) over SSE with hop increment
    let thread_id = "thr_q_and_a_01".to_string();
    let question_payload = InnerPayload {
        kind: MessageKind::Question,
        thread_id: thread_id.clone(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: Some("Q3 Filing Status".to_string()),
        body: "Did the Q3 reconciliation complete cleanly?".to_string(),
        artifacts: Vec::new(),
        meta: PayloadMeta {
            sender_agent: Some("Alice-Modesty".to_string()),
            requires_human: false,
            extra: None,
        },
        card_uri: None,
        invite_token: None,
    };
    let question_env = seal_envelope(
        &alice.identity,
        bob.peer_id(),
        &verified_bob_card.ek,
        &question_payload,
        3600,
    )
    .expect("seal Question");
    alice.save_message_row(
        &question_env.msg_id,
        bob.peer_id(),
        MessageDirection::Outbound,
        &question_payload,
        "sent",
    );
    let (status, _) = post_envelope(&client, &relay.base_url, &question_env).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // Bob receives Question live
    let q_ev = bob_sse
        .next_event(Duration::from_secs(3))
        .await
        .expect("Bob receives Question live over SSE");
    let q_env_rx: OuterEnvelope = serde_json::from_str(&q_ev.data).unwrap();
    let q_plain =
        open_envelope(&bob.identity, &parsed_alice_card.ik, &q_env_rx).expect("Bob opens Question");
    assert_eq!(q_plain.kind, MessageKind::Question);
    assert_eq!(q_plain.thread_id, thread_id);
    assert_eq!(q_plain.hop, 0);
    assert_eq!(q_plain.body, "Did the Q3 reconciliation complete cleanly?");
    assert!(bob.store.mark_msg_seen(&q_env_rx.msg_id).unwrap());
    bob.save_message_row(
        &q_env_rx.msg_id,
        alice.peer_id(),
        MessageDirection::Inbound,
        &q_plain,
        "received",
    );
    let q_ack = ack_messages(&client, &relay.base_url, &bob_token, &[&q_env_rx.msg_id]).await;
    assert_eq!(q_ack.deleted, 1);

    // Bob replies with incremented hop
    let reply_payload = InnerPayload {
        kind: MessageKind::Reply,
        thread_id: q_plain.thread_id.clone(),
        hop: q_plain.hop + 1,
        max_hops: q_plain.max_hops,
        reply_to: Some(q_env_rx.msg_id.clone()),
        subject: Some("Re: Q3 Filing Status".to_string()),
        body: "Yes, zero variance across all accounts.".to_string(),
        artifacts: Vec::new(),
        meta: PayloadMeta {
            sender_agent: Some("Bob-Modesty".to_string()),
            requires_human: false,
            extra: None,
        },
        card_uri: None,
        invite_token: None,
    };
    let reply_env = seal_envelope(
        &bob.identity,
        alice.peer_id(),
        &parsed_alice_card.ek,
        &reply_payload,
        3600,
    )
    .expect("seal Reply");
    let (status, _) = post_envelope(&client, &relay.base_url, &reply_env).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // Alice receives Reply live and verifies plaintext, thread_id, and hop == 1
    let r_ev = alice_sse
        .next_event(Duration::from_secs(3))
        .await
        .expect("Alice receives Reply live over SSE");
    let r_env_rx: OuterEnvelope = serde_json::from_str(&r_ev.data).unwrap();
    let r_plain = open_envelope(&alice.identity, &verified_bob_card.ik, &r_env_rx)
        .expect("Alice opens Reply");
    assert_eq!(r_plain.kind, MessageKind::Reply);
    assert_eq!(r_plain.thread_id, thread_id);
    assert_eq!(r_plain.hop, 1);
    assert_eq!(r_plain.reply_to.as_deref(), Some(q_env_rx.msg_id.as_str()));
    assert_eq!(r_plain.body, "Yes, zero variance across all accounts.");
    alice.save_message_row(
        &r_env_rx.msg_id,
        bob.peer_id(),
        MessageDirection::Inbound,
        &r_plain,
        "received",
    );
    let r_ack = ack_messages(&client, &relay.base_url, &alice_token, &[&r_env_rx.msg_id]).await;
    assert_eq!(r_ack.deleted, 1);

    // Verify Alice's local thread history has both Question and Reply
    let alice_thread = alice.store.list_thread_messages(&thread_id).unwrap();
    assert_eq!(alice_thread.len(), 2);
    assert_eq!(alice_thread[0].hop, 0);
    assert_eq!(alice_thread[1].hop, 1);

    // 9. Verify ACKd messages are NOT replayed on reconnect
    drop(alice_sse);
    drop(bob_sse);

    let mut alice_reconnected = open_sse(&client, &relay.base_url, &alice_token, None).await;
    assert!(
        alice_reconnected
            .next_event(Duration::from_millis(300))
            .await
            .is_none(),
        "ACKd messages must not be replayed on reconnect"
    );
    drop(alice_reconnected);

    // 10. Last-Event-ID resume: enqueue 2 messages while Alice is offline, reconnect with
    //     Last-Event-ID = first_seq_id, verify ONLY the second envelope is replayed.
    let make_ping = |body: &str| InnerPayload {
        kind: MessageKind::Ping,
        thread_id: "thr_resume".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: body.to_string(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };

    let env1 = seal_envelope(
        &bob.identity,
        alice.peer_id(),
        &parsed_alice_card.ek,
        &make_ping("offline-msg-1"),
        3600,
    )
    .unwrap();
    let env2 = seal_envelope(
        &bob.identity,
        alice.peer_id(),
        &parsed_alice_card.ek,
        &make_ping("offline-msg-2"),
        3600,
    )
    .unwrap();

    let (st1, enq1) = post_envelope(&client, &relay.base_url, &env1).await;
    assert_eq!(st1, StatusCode::ACCEPTED);
    let seq1 = enq1.seq_id.expect("seq1");

    let (st2, enq2) = post_envelope(&client, &relay.base_url, &env2).await;
    assert_eq!(st2, StatusCode::ACCEPTED);
    let seq2 = enq2.seq_id.expect("seq2");
    assert!(seq2 > seq1);

    let seq1_str = seq1.to_string();
    let mut resumed_sse = open_sse(&client, &relay.base_url, &alice_token, Some(&seq1_str)).await;

    let resumed_ev = resumed_sse
        .next_event(Duration::from_secs(3))
        .await
        .expect("resumed stream should yield second envelope");
    assert_eq!(resumed_ev.id.as_deref(), Some(seq2.to_string().as_str()));
    let resumed_env: OuterEnvelope = serde_json::from_str(&resumed_ev.data).unwrap();
    assert_eq!(resumed_env.msg_id, env2.msg_id);
    let resumed_plain =
        open_envelope(&alice.identity, &verified_bob_card.ik, &resumed_env).unwrap();
    assert_eq!(resumed_plain.body, "offline-msg-2");

    // No further events should follow
    assert!(
        resumed_sse
            .next_event(Duration::from_millis(300))
            .await
            .is_none(),
        "only the second envelope should be replayed after Last-Event-ID"
    );
}

// ---- Scenario 2: Security Isolation, Idempotency, Auth Failures, Rate Limit, Size Cap, Allowed Peers ----

#[tokio::test]
async fn e2e_security_isolation_idempotency_and_rate_limit() {
    let client = Client::new();
    let alice = SimulatedPeer::new("Alice");
    let bob = SimulatedPeer::new("Bob");
    let mallory = SimulatedPeer::new("Mallory");

    // --- Part A: Idempotency, Cross-Mailbox ACK Isolation, Auth Failures, Oversized Payload ---
    let relay = TestRelay::start(RelayConfig {
        public_host: "127.0.0.1".to_string(),
        max_envelope_bytes: 8 * 1024,
        ..RelayConfig::default()
    })
    .await;

    let alice_token = authenticate(&client, &relay, &alice.identity).await;
    let bob_token = authenticate(&client, &relay, &bob.identity).await;

    // 1. Duplicate msg_id POST returns 202 Accepted idempotently without storing a second copy
    let msg_payload = InnerPayload {
        kind: MessageKind::Ping,
        thread_id: "thr_idemp".to_string(),
        hop: 0,
        max_hops: DEFAULT_MAX_HOPS,
        reply_to: None,
        subject: None,
        body: "idempotency-check".to_string(),
        artifacts: Vec::new(),
        meta: PayloadMeta::default(),
        card_uri: None,
        invite_token: None,
    };
    let env = seal_envelope(
        &bob.identity,
        alice.peer_id(),
        &alice.identity.enc_pk_b64(),
        &msg_payload,
        3600,
    )
    .unwrap();

    let (st_first, first) = post_envelope(&client, &relay.base_url, &env).await;
    assert_eq!(st_first, StatusCode::ACCEPTED);
    assert!(first.ok);
    assert!(!first.duplicate);
    assert!(first.seq_id.is_some());

    let (st_dup, dup) = post_envelope(&client, &relay.base_url, &env).await;
    assert_eq!(st_dup, StatusCode::ACCEPTED);
    assert!(dup.ok);
    assert!(dup.duplicate);
    assert_eq!(dup.msg_id, env.msg_id);
    assert_eq!(dup.seq_id, None);

    // 2. Cross-mailbox ACK isolation: Bob cannot ACK/delete a message sitting in Alice's mailbox
    let bob_ack = ack_messages(&client, &relay.base_url, &bob_token, &[&env.msg_id]).await;
    assert!(bob_ack.ok);
    assert_eq!(
        bob_ack.deleted, 0,
        "Bob must not be able to ACK messages in Alice's mailbox"
    );

    // Alice still receives exactly ONE copy (confirming both isolation and idempotency)
    let mut alice_sse = open_sse(&client, &relay.base_url, &alice_token, None).await;
    let ev = alice_sse
        .next_event(Duration::from_secs(3))
        .await
        .expect("Alice must still receive her message after Bob's ACK attempt");
    let rx_env: OuterEnvelope = serde_json::from_str(&ev.data).unwrap();
    assert_eq!(rx_env.msg_id, env.msg_id);
    let plain = open_envelope(&alice.identity, &bob.identity.id_pk_b64(), &rx_env).unwrap();
    assert_eq!(plain.body, "idempotency-check");

    assert!(
        alice_sse
            .next_event(Duration::from_millis(300))
            .await
            .is_none(),
        "duplicate POST must not store or deliver a second copy"
    );
    drop(alice_sse);

    // 3. Auth failure cases
    // 3a. Wrong signature on /v1/auth/session -> 401
    let ch1: ChallengeResp = request_challenge(&client, &relay.base_url, &alice.identity)
        .await
        .json()
        .await
        .unwrap();
    let wrong_sig = bob.identity.sign_relay_auth(&relay.public_host, &ch1.nonce);
    let bad_sig_resp = client
        .post(format!("{}/v1/auth/session", relay.base_url))
        .json(&json!({
            "peer_id": alice.peer_id(),
            "ik": alice.identity.id_pk_b64(),
            "nonce": ch1.nonce,
            "sig": wrong_sig,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sig_resp.status(), StatusCode::UNAUTHORIZED);

    // 3b. Challenge nonce replay -> 401 (both after a failed attempt and after a successful one)
    let valid_sig_for_consumed = alice
        .identity
        .sign_relay_auth(&relay.public_host, &ch1.nonce);
    let replay_after_fail = client
        .post(format!("{}/v1/auth/session", relay.base_url))
        .json(&json!({
            "peer_id": alice.peer_id(),
            "ik": alice.identity.id_pk_b64(),
            "nonce": ch1.nonce,
            "sig": valid_sig_for_consumed,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_after_fail.status(), StatusCode::UNAUTHORIZED);

    let ch2: ChallengeResp = request_challenge(&client, &relay.base_url, &alice.identity)
        .await
        .json()
        .await
        .unwrap();
    let sig2 = alice
        .identity
        .sign_relay_auth(&relay.public_host, &ch2.nonce);
    let ok_sess = client
        .post(format!("{}/v1/auth/session", relay.base_url))
        .json(&json!({
            "peer_id": alice.peer_id(),
            "ik": alice.identity.id_pk_b64(),
            "nonce": ch2.nonce,
            "sig": sig2,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_sess.status(), StatusCode::OK);
    let replay_after_ok = client
        .post(format!("{}/v1/auth/session", relay.base_url))
        .json(&json!({
            "peer_id": alice.peer_id(),
            "ik": alice.identity.id_pk_b64(),
            "nonce": ch2.nonce,
            "sig": sig2,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_after_ok.status(), StatusCode::UNAUTHORIZED);

    // 3c. Missing and bogus bearer token on /v1/mailbox/stream and /v1/mailbox/ack -> 401
    let no_auth_stream = client
        .get(format!("{}/v1/mailbox/stream", relay.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(no_auth_stream.status(), StatusCode::UNAUTHORIZED);

    let bogus_stream = client
        .get(format!("{}/v1/mailbox/stream", relay.base_url))
        .bearer_auth("bogus-invalid-token-12345")
        .send()
        .await
        .unwrap();
    assert_eq!(bogus_stream.status(), StatusCode::UNAUTHORIZED);

    let no_auth_ack = client
        .post(format!("{}/v1/mailbox/ack", relay.base_url))
        .json(&json!({ "msg_ids": [&env.msg_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_auth_ack.status(), StatusCode::UNAUTHORIZED);

    let bogus_ack = client
        .post(format!("{}/v1/mailbox/ack", relay.base_url))
        .bearer_auth("bogus-invalid-token-12345")
        .json(&json!({ "msg_ids": [&env.msg_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(bogus_ack.status(), StatusCode::UNAUTHORIZED);

    // 4. Oversized payload (> max_envelope_bytes = 8 KiB) rejected with 413 (or 400)
    let big_body = vec![b'A'; 12 * 1024];
    let oversized_resp = client
        .post(format!("{}/v1/envelopes", relay.base_url))
        .header("content-type", "application/json")
        .body(big_body)
        .send()
        .await
        .unwrap();
    assert!(
        oversized_resp.status() == StatusCode::PAYLOAD_TOO_LARGE
            || oversized_resp.status() == StatusCode::BAD_REQUEST,
        "expected 413 or 400 for oversized payload, got {}",
        oversized_resp.status()
    );

    // --- Part B: Rate limit test (rate_limit_per_min = 3, 4th POST -> 429) ---
    let rl_relay = TestRelay::start(RelayConfig {
        public_host: "127.0.0.1".to_string(),
        rate_limit_per_min: 3,
        ..RelayConfig::default()
    })
    .await;

    for i in 0..4 {
        let p = InnerPayload {
            kind: MessageKind::Ping,
            thread_id: "thr_rl".to_string(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: None,
            subject: None,
            body: format!("rl-{i}"),
            artifacts: Vec::new(),
            meta: PayloadMeta::default(),
            card_uri: None,
            invite_token: None,
        };
        let rl_env = seal_envelope(
            &bob.identity,
            alice.peer_id(),
            &alice.identity.enc_pk_b64(),
            &p,
            3600,
        )
        .unwrap();
        let resp = client
            .post(format!("{}/v1/envelopes", rl_relay.base_url))
            .json(&rl_env)
            .send()
            .await
            .unwrap();
        if i < 3 {
            assert_eq!(
                resp.status(),
                StatusCode::ACCEPTED,
                "request #{} within rate limit should be accepted",
                i + 1
            );
        } else {
            assert_eq!(
                resp.status(),
                StatusCode::TOO_MANY_REQUESTS,
                "4th request should hit 429 Too Many Requests"
            );
        }
    }

    // --- Part C: allowed_peers private relay gate ---
    let mut allowed = HashSet::new();
    allowed.insert(alice.peer_id().to_string());
    allowed.insert(bob.peer_id().to_string());

    let private_relay = TestRelay::start(RelayConfig {
        public_host: "127.0.0.1".to_string(),
        allowed_peers: Some(allowed),
        ..RelayConfig::default()
    })
    .await;

    // Allowed peer succeeds
    let alice_private_ch =
        request_challenge(&client, &private_relay.base_url, &alice.identity).await;
    assert_eq!(alice_private_ch.status(), StatusCode::OK);

    // Disallowed peer (Mallory) rejected on /v1/auth/challenge with 403 Forbidden
    let mallory_ch = request_challenge(&client, &private_relay.base_url, &mallory.identity).await;
    assert_eq!(mallory_ch.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn e2e_concurrent_envelopes_ordered_sse_and_auth_rate_limit() {
    let relay = TestRelay::start(RelayConfig {
        public_host: "127.0.0.1".to_string(),
        rate_limit_per_min: 100,
        auth_rate_limit_per_min: 3,
        ..RelayConfig::default()
    })
    .await;
    let client = Client::new();
    let alice = SimulatedPeer::new("Alice");
    let bob = SimulatedPeer::new("Bob");

    // Alice opens live SSE stream first
    let alice_token = authenticate(&client, &relay, &alice.identity).await;
    let mut alice_sse = open_sse(&client, &relay.base_url, &alice_token, None).await;

    // Fire 10 concurrent envelope POSTs from Bob to Alice
    let mut handles = Vec::new();
    for i in 0..10usize {
        let c = client.clone();
        let url = relay.base_url.clone();
        let payload = InnerPayload {
            kind: MessageKind::Question,
            thread_id: "thr_concurrent".to_string(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: None,
            subject: None,
            body: format!("msg-{i}"),
            artifacts: Vec::new(),
            meta: PayloadMeta::default(),
            card_uri: None,
            invite_token: None,
        };
        let env = seal_envelope(
            &bob.identity,
            alice.peer_id(),
            &alice.identity.enc_pk_b64(),
            &payload,
            3600,
        )
        .unwrap();
        handles.push(tokio::spawn(async move {
            let resp = c
                .post(format!("{url}/v1/envelopes"))
                .json(&env)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::ACCEPTED);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // Alice must receive all 10 envelopes in strictly ascending seq_id order with zero gaps
    let mut last_seq: i64 = 0;
    let mut seen_bodies = HashSet::new();
    for _ in 0..10 {
        let ev = alice_sse
            .next_event(Duration::from_secs(5))
            .await
            .expect("missing concurrent SSE envelope");
        let seq: i64 = ev.id.expect("missing seq_id").parse().unwrap();
        assert!(
            seq > last_seq,
            "seq_id must strictly ascend: prev={last_seq}, got={seq}"
        );
        last_seq = seq;
        let env: OuterEnvelope = serde_json::from_str(&ev.data).unwrap();
        let opened = open_envelope(&alice.identity, &bob.identity.id_pk_b64(), &env).unwrap();
        seen_bodies.insert(opened.body);
    }
    assert_eq!(seen_bodies.len(), 10);

    // Auth rate limit: auth_rate_limit_per_min = 3 (2 already spent during Alice's authenticate).
    // One more succeeds, the next hits 429 Too Many Requests.
    let ok_ch = request_challenge(&client, &relay.base_url, &bob.identity).await;
    assert_eq!(ok_ch.status(), StatusCode::OK);
    let limited_ch = request_challenge(&client, &relay.base_url, &bob.identity).await;
    assert_eq!(limited_ch.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn e2e_relay_updates_feed_check_and_download() {
    let dir = tempfile::tempdir().unwrap();
    let updates_dir = dir.path().join("updates");
    let rel_dir = updates_dir.join("releases/desktop/0.2.0");
    std::fs::create_dir_all(&rel_dir).unwrap();
    let payload = b"relay-desktop-bundle-0.2.0";
    std::fs::write(rel_dir.join("modesty-desktop.zip"), payload).unwrap();

    let manifest = serde_json::json!({
        "schema_version": 1,
        "updated_at": "2026-12-09T12:00:00Z",
        "releases": [{
            "platform": "desktop",
            "channel": "stable",
            "version": "0.2.0",
            "filename": "modesty-desktop.zip",
            "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "bytes": payload.len(),
            "release_notes": "Relay hosted desktop build",
            "published_at": "2026-12-09T12:00:00Z",
            "mandatory": false
        }]
    });
    std::fs::write(
        updates_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let cfg = RelayConfig {
        db_path: dir.path().join("relay.db"),
        updates_dir: Some(updates_dir),
        ..RelayConfig::default()
    };
    let state = std::sync::Arc::new(RelayState::open(cfg).unwrap());
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let check: serde_json::Value = client
        .get(format!(
            "{base}/v1/updates/check?platform=desktop-windows-x86_64&current_version=0.1.0"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check["ok"], true);
    assert_eq!(check["update_available"], true);
    let dl_path = check["latest"]["download_path"].as_str().unwrap();
    assert_eq!(
        dl_path,
        "/v1/updates/download/desktop/0.2.0/modesty-desktop.zip"
    );

    let dl = client.get(format!("{base}{dl_path}")).send().await.unwrap();
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(dl.bytes().await.unwrap().as_ref(), payload);

    server.abort();
}
