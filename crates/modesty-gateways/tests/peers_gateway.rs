//! End-to-end Slice 2 integration tests: two real `modesty-gateways` HTTP servers
//! communicating through a real `modesty-relay` HTTP/SSE server over ephemeral loopback ports.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use modesty_core::{ModestyConfig, ModestyRuntime};
use modesty_gateways::peers_worker::PeerWorkerRegistry;
use modesty_relay::{build_router as build_relay_router, RelayConfig, RelayState};
use modesty_secrets::SecretVault;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct TestRelay {
    url: String,
    _dir: TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl TestRelay {
    async fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let cfg = RelayConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            db_path: dir.path().join("relay.db"),
            public_host: "127.0.0.1".to_string(),
            rate_limit_per_min: 1000,
            auth_rate_limit_per_min: 1000,
            mailbox_rate_limit_per_min: 1000,
            ..RelayConfig::default()
        };
        let state = Arc::new(RelayState::open(cfg).unwrap());
        let app = build_relay_router(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Self {
            url: format!("http://{addr}"),
            _dir: dir,
            task,
        }
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct TestGateway {
    base_url: String,
    data_dir: std::path::PathBuf,
    peer_workers: Arc<PeerWorkerRegistry>,
    _dir: TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl TestGateway {
    async fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            cwd: dir.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let data_dir = rt.data_dir_path();
        let state = modesty_gateways::AppState::new(rt);
        let peer_workers = state.peer_workers.clone();
        let app = modesty_gateways::build_router_with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            data_dir,
            peer_workers,
            _dir: dir,
            task,
        }
    }
}

impl Drop for TestGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn poll_until<F, Fut>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    false
}

#[tokio::test]
async fn two_gateways_pair_send_drafts_ping_pong_and_block_invite_replay() {
    let relay_a = TestRelay::start().await;
    let relay_b = TestRelay::start().await;
    let alice = TestGateway::start().await;
    let bob = TestGateway::start().await;
    let charlie = TestGateway::start().await;
    let client = Client::new();

    // 1. Configure Alice on relay_a, Bob & Charlie on relay_b (cross-relay federation!).
    for (gw, name, relay_url) in [
        (&alice, "Alice", &relay_a.url),
        (&bob, "Bob", &relay_b.url),
        (&charlie, "Charlie", &relay_b.url),
    ] {
        let resp = client
            .post(format!("{}/api/peers/config", gw.base_url))
            .json(&json!({
                "relay_url": relay_url,
                "display_name": name,
                "allow_http_local": true,
                "enabled": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Wait for Alice and Bob SSE inbox workers to connect.
    for gw in [&alice, &bob] {
        let connected = poll_until(Duration::from_secs(5), || async {
            let v: Value = client
                .get(format!("{}/api/peers/status", gw.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v["worker"]["connected"].as_bool() == Some(true)
        })
        .await;
        assert!(connected, "SSE worker did not connect in time");
    }

    // 2. Alice mints a Contact Card JSON + SVG QR code.
    let card_resp: Value = client
        .get(format!("{}/api/peers/card", alice.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(card_resp["ok"], true);
    let alice_id = card_resp["peer_id"].as_str().unwrap().to_string();
    let alice_card_uri = card_resp["uri"].as_str().unwrap().to_string();
    assert!(alice_card_uri.starts_with("modesty://peer?"));

    let svg_resp = client
        .get(format!("{}/api/peers/card.svg", alice.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(svg_resp.status(), StatusCode::OK);
    let svg_text = svg_resp.text().await.unwrap();
    assert!(svg_text.contains("<svg"));

    // 3. Both Bob and Charlie attempt to add Alice using the SAME single-use invite URI.
    let bob_add = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_card_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_add.status(), StatusCode::OK);

    let charlie_add = client
        .post(format!("{}/api/peers/add", charlie.base_url))
        .json(&json!({ "card_uri": alice_card_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(charlie_add.status(), StatusCode::OK);

    let bob_id: String = client
        .get(format!("{}/api/peers/status", bob.base_url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["peer_id"]
        .as_str()
        .unwrap()
        .to_string();
    let charlie_id: String = client
        .get(format!("{}/api/peers/status", charlie.base_url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["peer_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait for Alice to receive both PendingInbound Hellos over SSE.
    let both_pending = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers", alice.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let arr = v["contacts"].as_array().cloned().unwrap_or_default();
        arr.iter()
            .any(|c| c["peer_id"] == bob_id && c["status"] == "pending_inbound")
            && arr
                .iter()
                .any(|c| c["peer_id"] == charlie_id && c["status"] == "pending_inbound")
    })
    .await;
    assert!(both_pending, "Alice did not receive pending Hellos");

    // 4. Alice approves Bob (consuming the single-use invite).
    let approve_bob = client
        .post(format!("{}/api/peers/{bob_id}/approve", alice.base_url))
        .json(&json!({ "trust_tier": "ask_first" }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_bob.status(), StatusCode::OK);

    // 5. Alice trying to approve Charlie with the SAME already-consumed invite MUST fail 409!
    let approve_charlie = client
        .post(format!("{}/api/peers/{charlie_id}/approve", alice.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        approve_charlie.status(),
        StatusCode::CONFLICT,
        "single-use invite must not approve a second distinct peer"
    );

    // Wait for Bob to receive Alice's HelloAck and upgrade Alice to Active.
    let bob_active = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers", bob.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["peer_id"] == alice_id && c["status"] == "active")
    })
    .await;
    assert!(bob_active, "Bob did not upgrade Alice to Active");

    // 6. Re-adding an already Active contact must return 409 Conflict (no overwrite).
    let readd = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_card_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(readd.status(), StatusCode::CONFLICT);

    // 7. Bob queues a draft, verifies /api/peers/drafts, approves it, and verifies duplicate approve fails 409.
    let draft_resp: Value = client
        .post(format!("{}/api/peers/{alice_id}/send", bob.base_url))
        .json(&json!({
            "subject": "Federated hello",
            "body": "Greetings from relay B to relay A!",
            "draft_only": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(draft_resp["queued_draft"], true);
    let draft_id = draft_resp["msg_id"].as_str().unwrap().to_string();

    let drafts_list: Value = client
        .get(format!("{}/api/peers/drafts", bob.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(drafts_list["drafts"].as_array().unwrap().len(), 1);

    let approve_draft_1 = client
        .post(format!(
            "{}/api/peers/messages/{draft_id}/approve",
            bob.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_draft_1.status(), StatusCode::OK);

    // Duplicate approval must fail with 409 Conflict (TOCTOU guard).
    let approve_draft_2 = client
        .post(format!(
            "{}/api/peers/messages/{draft_id}/approve",
            bob.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_draft_2.status(), StatusCode::CONFLICT);

    // Wait for Alice to receive Bob's decrypted message on /api/peers/:bob_id/messages.
    let alice_got_msg = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers/{bob_id}/messages", alice.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "Greetings from relay B to relay A!")
    })
    .await;
    assert!(alice_got_msg, "Alice never received Bob's approved draft");

    // 8. Ping -> Pong roundtrip: Bob sends Ping, Alice's worker sends Pong back, updating Bob's last_seen_at!
    let before_seen: Option<i64> = client
        .get(format!("{}/api/peers", bob.base_url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["contacts"][0]["last_seen_at"]
        .as_i64();
    tokio::time::sleep(Duration::from_secs(1)).await;

    let ping_resp = client
        .post(format!("{}/api/peers/{alice_id}/send", bob.base_url))
        .json(&json!({ "kind": "ping", "body": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ping_resp.status(), StatusCode::OK);

    let pong_seen = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers", bob.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let after = v["contacts"][0]["last_seen_at"].as_i64();
        match (before_seen, after) {
            (Some(b), Some(a)) => a > b,
            (None, Some(_)) => true,
            _ => false,
        }
    })
    .await;
    assert!(pong_seen, "Bob never received Pong reply from Alice");

    // Cleanly stop workers so background tasks don't linger.
    alice.peer_workers.stop_peer_worker(&alice.data_dir).await;
    bob.peer_workers.stop_peer_worker(&bob.data_dir).await;
    charlie
        .peer_workers
        .stop_peer_worker(&charlie.data_dir)
        .await;
}
#[tokio::test]
async fn mutual_simultaneous_add_completes_handshake_without_deadlock() {
    let relay = TestRelay::start().await;
    let alice = TestGateway::start().await;
    let bob = TestGateway::start().await;
    let client = Client::new();

    for (gw, name) in [(&alice, "Alice"), (&bob, "Bob")] {
        let resp = client
            .post(format!("{}/api/peers/config", gw.base_url))
            .json(&json!({
                "relay_url": relay.url,
                "display_name": name,
                "allow_http_local": true,
                "enabled": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Wait for SSE workers to connect before exchanging cards.
    for gw in [&alice, &bob] {
        let connected = poll_until(Duration::from_secs(5), || async {
            let v: Value = client
                .get(format!("{}/api/peers/status", gw.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v["worker"]["connected"].as_bool() == Some(true)
        })
        .await;
        assert!(connected, "SSE worker did not connect");
    }

    // Both mint cards; verify /api/peers/card includes the inline matching SVG.
    let alice_card: Value = client
        .get(format!("{}/api/peers/card", alice.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_card: Value = client
        .get(format!("{}/api/peers/card", bob.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(alice_card["svg"].as_str().unwrap_or("").contains("<svg"));
    assert!(bob_card["svg"].as_str().unwrap_or("").contains("<svg"));

    let alice_id = alice_card["peer_id"].as_str().unwrap().to_string();
    let bob_id = bob_card["peer_id"].as_str().unwrap().to_string();
    let alice_uri = alice_card["uri"].as_str().unwrap().to_string();
    let bob_uri = bob_card["uri"].as_str().unwrap().to_string();

    // Simulate line-wrapping from copy-pasting via chat/SMS.
    let mid = bob_uri.len() / 2;
    let wrapped_bob_uri = format!("{}\n{}", &bob_uri[..mid], &bob_uri[mid..]);

    // Both add each other concurrently (neither clicks Approve).
    let (r_a, r_b) = tokio::join!(
        client
            .post(format!("{}/api/peers/add", alice.base_url))
            .json(&json!({ "card_uri": wrapped_bob_uri, "trust_tier": "ask_first" }))
            .send(),
        client
            .post(format!("{}/api/peers/add", bob.base_url))
            .json(&json!({ "card_uri": alice_uri, "trust_tier": "ask_first" }))
            .send(),
    );
    assert_eq!(r_a.unwrap().status(), StatusCode::OK);
    assert_eq!(r_b.unwrap().status(), StatusCode::OK);

    // Both gateways must resolve the mutual Hello and become Active without deadlock.
    for (gw, expected_peer) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let active = poll_until(Duration::from_secs(5), || async {
            let v: Value = client
                .get(format!("{}/api/peers", gw.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            v["contacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["peer_id"] == expected_peer.as_str() && c["status"] == "active")
        })
        .await;
        assert!(
            active,
            "mutual add did not become active for {expected_peer}"
        );
    }

    // Verify encrypted messaging works immediately afterward.
    let send_resp = client
        .post(format!("{}/api/peers/{bob_id}/send", alice.base_url))
        .json(&json!({ "body": "Mutual add works!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(send_resp.status(), StatusCode::OK);

    let bob_got = poll_until(Duration::from_secs(5), || async {
        let v: Value = client
            .get(format!("{}/api/peers/{alice_id}/messages", bob.base_url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "Mutual add works!")
    })
    .await;
    assert!(bob_got, "Bob did not receive message after mutual add");

    alice.peer_workers.stop_peer_worker(&alice.data_dir).await;
    bob.peer_workers.stop_peer_worker(&bob.data_dir).await;
}

#[tokio::test]
async fn delete_contact_and_disabled_worker_guard() {
    let relay = TestRelay::start().await;
    let alice = TestGateway::start().await;
    let bob = TestGateway::start().await;
    let client = Client::new();

    // Alice enabled, Bob configured with relay_url but enabled=false.
    let r1 = client
        .post(format!("{}/api/peers/config", alice.base_url))
        .json(&json!({
            "relay_url": relay.url,
            "display_name": "Alice",
            "allow_http_local": true,
            "enabled": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);

    let r2 = client
        .post(format!("{}/api/peers/config", bob.base_url))
        .json(&json!({
            "relay_url": relay.url,
            "display_name": "Bob",
            "allow_http_local": true,
            "enabled": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);

    let alice_card: Value = client
        .get(format!("{}/api/peers/card", alice.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_id = alice_card["peer_id"].as_str().unwrap().to_string();
    let alice_uri = alice_card["uri"].as_str().unwrap().to_string();

    // Adding while disabled must fail with 400.
    let disabled_add = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_add.status(), StatusCode::BAD_REQUEST);
    let disabled_body: Value = disabled_add.json().await.unwrap();
    assert!(disabled_body["error"]
        .as_str()
        .unwrap_or("")
        .contains("disabled"));

    // Enable Bob and add Alice.
    let r3 = client
        .post(format!("{}/api/peers/config", bob.base_url))
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);

    let ok_add = client
        .post(format!("{}/api/peers/add", bob.base_url))
        .json(&json!({ "card_uri": alice_uri }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_add.status(), StatusCode::OK);

    // Delete the pending_outbound contact on Bob.
    let del1 = client
        .delete(format!("{}/api/peers/{alice_id}", bob.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del1.status(), StatusCode::OK);
    let del1_body: Value = del1.json().await.unwrap();
    assert_eq!(del1_body["deleted"], true);

    // Deleting again must return 404.
    let del2 = client
        .delete(format!("{}/api/peers/{alice_id}", bob.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), StatusCode::NOT_FOUND);

    let list: Value = client
        .get(format!("{}/api/peers", bob.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["contacts"].as_array().unwrap().is_empty());

    alice.peer_workers.stop_peer_worker(&alice.data_dir).await;
    bob.peer_workers.stop_peer_worker(&bob.data_dir).await;
}
