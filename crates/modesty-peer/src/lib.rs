//! End-to-end encrypted peer-to-peer agent messaging primitives and local SQLite store
//! for Modesty (see `docs/peer-messaging-spec.md`).

pub mod card;
pub mod crypto;
pub mod envelope;
pub mod error;
pub mod store;
pub mod updates;

/// Parse an HTTP `Authorization: Bearer <token>` header value (case-insensitive scheme).
pub fn extract_bearer_token_str(raw: &str) -> Option<&str> {
    let (scheme, token) = raw.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

pub use card::{
    canonical_card_string, is_blocked_ip, validate_relay_url, ContactCard, CARD_VERSION,
    MAX_CARD_NAME_CHARS,
};
pub use crypto::{
    decode_b64url, decode_compressed_pubkey_bytes, decode_p256_public_key, decode_verifying_key,
    derive_peer_id, encode_b64url, generate_invite_token, hkdf_sha256, public_key_compressed_bytes,
    relay_auth_message, safety_fingerprint, sha256_hex, verify_relay_auth,
    verifying_key_compressed_bytes, PeerIdentity,
};
pub use envelope::{
    envelope_signing_digest, is_valid_peer_id_shape, open_envelope, open_hello_envelope,
    seal_envelope, verify_envelope_signature, InnerPayload, MessageKind, OuterEnvelope,
    PayloadMeta, PeerArtifact, DEFAULT_MAX_HOPS, ENVELOPE_VERSION, MAX_ARTIFACT_BYTES,
    MAX_CLOCK_SKEW_SECS, MAX_ENVELOPE_BYTES, MAX_TTL_SECS,
};
pub use error::{PeerError, Result};
pub use store::{
    can_auto_reply, can_auto_reply_at, InviteRow, LoopGuardBlock, MessageDirection, PeerContact,
    PeerMessageRow, PeerStatus, PeerStore, TrustTier, MAX_HOURLY_AUTO_TURNS, THREAD_COOLDOWN_SECS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use tempfile::TempDir;

    // ---- 1. Identity, persistence, peer_id, safety fingerprint, HKDF, relay auth ----

    #[test]
    fn identity_generate_save_reload_and_permissions() {
        let dir = TempDir::new().unwrap();
        let key_path = dir.path().join("peers").join("identity.key");

        let created = PeerIdentity::load_or_create(&key_path).unwrap();
        assert!(created.peer_id().starts_with("m1_"));
        assert_eq!(created.peer_id().len(), 30);
        assert!(is_valid_peer_id_shape(created.peer_id()));
        assert_eq!(
            derive_peer_id(&created.id_pk_compressed()),
            created.peer_id()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "identity key file must have 0600 permissions");
        }

        // Subsequent load_or_create must reload identical keys.
        let reloaded = PeerIdentity::load_or_create(&key_path).unwrap();
        assert_eq!(created.peer_id(), reloaded.peer_id());
        assert_eq!(created.id_pk_b64(), reloaded.id_pk_b64());
        assert_eq!(created.enc_pk_b64(), reloaded.enc_pk_b64());
    }

    #[test]
    fn safety_fingerprint_is_symmetric_and_formatted() {
        let alice = PeerIdentity::generate();
        let bob = PeerIdentity::generate();

        let fp_ab = safety_fingerprint(&alice.id_pk_compressed(), &bob.id_pk_compressed());
        let fp_ba = safety_fingerprint(&bob.id_pk_compressed(), &alice.id_pk_compressed());
        assert_eq!(fp_ab, fp_ba);
        assert_eq!(
            alice.safety_fingerprint_with(&bob.id_pk_compressed()),
            fp_ab
        );

        let parts: Vec<&str> = fp_ab.split(' ').collect();
        assert_eq!(parts.len(), 3);
        for p in parts {
            assert_eq!(p.len(), 4);
            assert!(p.chars().all(|c| c.is_ascii_digit()));
        }
    }

    #[test]
    fn hkdf_sha256_matches_rfc5869_test_case_1_first_32_bytes() {
        // RFC 5869 Appendix A.1 (first 32 bytes of 42-byte OKM == T(1))
        let ikm = [0x0bu8; 22];
        let salt = [
            0x00u8, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
        ];
        let info = [0xf0u8, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9];
        let okm = hkdf_sha256(&ikm, &salt, &info);
        let expected: [u8; 32] = [
            0x3c, 0xb2, 0x5f, 0x25, 0xfa, 0xac, 0xd5, 0x7a, 0x90, 0x43, 0x4f, 0x64, 0xd0, 0x36,
            0x2f, 0x2a, 0x2d, 0x2d, 0x0a, 0x90, 0xcf, 0x1a, 0x5a, 0x4c, 0x5d, 0xb0, 0x2d, 0x56,
            0xec, 0xc4, 0xc5, 0xbf,
        ];
        assert_eq!(okm, expected);
    }

    #[test]
    fn relay_auth_sign_and_verify_roundtrip() {
        let alice = PeerIdentity::generate();
        let bob = PeerIdentity::generate();
        let host = "relay.onyxisystems.com";
        let nonce = "a9f8e7d6c5b4a39281706f5e4d3c2b1a";

        let sig = alice.sign_relay_auth(host, nonce);
        verify_relay_auth(&alice.id_pk_b64(), alice.peer_id(), host, nonce, &sig).unwrap();

        // Wrong host
        assert!(verify_relay_auth(
            &alice.id_pk_b64(),
            alice.peer_id(),
            "evil.example.com",
            nonce,
            &sig
        )
        .is_err());
        // Wrong nonce
        assert!(verify_relay_auth(
            &alice.id_pk_b64(),
            alice.peer_id(),
            host,
            "different-nonce",
            &sig
        )
        .is_err());
        // Mismatched peer_id for ik
        assert!(verify_relay_auth(&alice.id_pk_b64(), bob.peer_id(), host, nonce, &sig).is_err());
        // Wrong key
        assert!(verify_relay_auth(&bob.id_pk_b64(), bob.peer_id(), host, nonce, &sig).is_err());
    }

    // ---- 2. Contact Card ----

    #[test]
    fn contact_card_sign_uri_roundtrip_and_tamper_rejection() {
        let alice = PeerIdentity::generate();
        let inv = generate_invite_token();
        let card = ContactCard::create(
            &alice,
            "Jeff (Onyx)",
            "https://relay.onyxisystems.com/",
            &inv,
            false,
        )
        .unwrap();
        assert_eq!(card.relay, "https://relay.onyxisystems.com");

        let uri = card.to_uri();
        assert!(uri.starts_with("modesty://peer?v=1&"));

        let parsed = ContactCard::from_uri(&uri, false).unwrap();
        assert_eq!(parsed, card);

        // Tamper name -> signature invalid
        let tampered_name = uri.replace("Jeff", "Mallory");
        assert!(matches!(
            ContactCard::from_uri(&tampered_name, false),
            Err(PeerError::InvalidSignature)
        ));

        // Tamper peer_id -> id derivation mismatch
        let bob = PeerIdentity::generate();
        let mut wrong_id_card = card.clone();
        wrong_id_card.id = bob.peer_id().to_string();
        assert!(matches!(
            ContactCard::from_uri(&wrong_id_card.to_uri(), false),
            Err(PeerError::InvalidCard(_))
        ));

        // Bad relay URLs rejected when allow_http_local=false
        assert!(
            ContactCard::create(&alice, "Alice", "http://relay.example.com", &inv, false).is_err()
        );
        assert!(
            ContactCard::create(&alice, "Alice", "http://127.0.0.1:8080", &inv, false).is_err()
        );
        assert!(
            ContactCard::create(&alice, "Alice", "https://127.0.0.1:8443", &inv, false).is_err()
        );
        assert!(ContactCard::create(&alice, "Alice", "https://10.0.0.5", &inv, false).is_err());
        assert!(
            ContactCard::create(&alice, "Alice", "https://169.254.169.254", &inv, false).is_err()
        );
        assert!(
            ContactCard::create(&alice, "Alice", "https://localhost:8443", &inv, false).is_err()
        );

        // Local dev relay allowed when allow_http_local=true
        let local_card =
            ContactCard::create(&alice, "Alice Local", "http://127.0.0.1:9999", &inv, true)
                .unwrap();
        let parsed_local = ContactCard::from_uri(&local_card.to_uri(), true).unwrap();
        assert_eq!(parsed_local, local_card);
        // Same local card rejected when allow_http_local=false
        assert!(ContactCard::from_uri(&local_card.to_uri(), false).is_err());

        // Name > 48 chars rejected
        let long_name = "a".repeat(49);
        assert!(ContactCard::create(
            &alice,
            &long_name,
            "https://relay.onyxisystems.com",
            &inv,
            false
        )
        .is_err());
    }

    // ---- 3. Envelope seal/open + tamper rejection ----

    #[test]
    fn envelope_seal_open_roundtrip_and_tamper_rejection() {
        let alice = PeerIdentity::generate();
        let bob = PeerIdentity::generate();
        let charlie = PeerIdentity::generate();

        let payload = InnerPayload {
            kind: MessageKind::Question,
            thread_id: "thr_9f2a1122".to_string(),
            hop: 1,
            max_hops: 6,
            reply_to: None,
            subject: Some("RTX 3090 prefill benchmark".to_string()),
            body: "Did the quantized batch run finish on fenrir?".to_string(),
            artifacts: vec![PeerArtifact {
                name: "summary.txt".to_string(),
                mime_type: "text/plain".to_string(),
                content: "prefill=1420 tok/s".to_string(),
            }],
            meta: PayloadMeta {
                sender_agent: Some("Modesty".to_string()),
                requires_human: false,
                extra: None,
            },
            card_uri: None,
            invite_token: None,
        };

        let env = seal_envelope(&alice, bob.peer_id(), &bob.enc_pk_b64(), &payload, 3600).unwrap();
        env.validate_basic().unwrap();
        env.validate_timestamp(Utc::now().timestamp(), false)
            .unwrap();

        let opened = open_envelope(&bob, &alice.id_pk_b64(), &env).unwrap();
        assert_eq!(opened, payload);

        // 1. Tamper ciphertext -> outer signature verification catches it before decrypt.
        let mut ct_tampered = env.clone();
        let mut ct_bytes = decode_b64url(&ct_tampered.ciphertext).unwrap();
        ct_bytes[0] ^= 0x01;
        ct_tampered.ciphertext = encode_b64url(&ct_bytes);
        assert!(matches!(
            open_envelope(&bob, &alice.id_pk_b64(), &ct_tampered),
            Err(PeerError::InvalidSignature)
        ));

        // 2. Re-sign tampered header (swapping msg_id) -> outer sig valid, but AAD/HKDF rejects!
        let mut aad_tampered = env.clone();
        aad_tampered.msg_id = uuid::Uuid::new_v4().to_string();
        let new_digest = envelope_signing_digest(&aad_tampered);
        aad_tampered.sig = encode_b64url(&alice.sign_bytes(&new_digest));
        assert!(matches!(
            open_envelope(&bob, &alice.id_pk_b64(), &aad_tampered),
            Err(PeerError::Crypto(_))
        ));

        // 3. Wrong sender key -> sender mismatch / invalid sig.
        assert!(matches!(
            open_envelope(&bob, &charlie.id_pk_b64(), &env),
            Err(PeerError::SenderMismatch { .. })
        ));

        // 4. Wrong recipient -> recipient mismatch.
        assert!(matches!(
            open_envelope(&charlie, &alice.id_pk_b64(), &env),
            Err(PeerError::RecipientMismatch { .. })
        ));

        // 5. Timestamp skew check.
        assert!(matches!(
            env.validate_timestamp(env.sent_at + MAX_CLOCK_SKEW_SECS + 10, false),
            Err(PeerError::ClockSkew { .. })
        ));
        // Still valid under queued delivery within ttl_secs.
        env.validate_timestamp(env.sent_at + 1000, true).unwrap();
        // Expired once past ttl_secs.
        assert!(matches!(
            env.validate_timestamp(env.sent_at + i64::from(env.ttl_secs) + 1, true),
            Err(PeerError::EnvelopeExpired)
        ));
    }

    // ---- 4. Hello handshake + single-use invite consumption & replay rejection ----

    #[test]
    fn hello_handshake_consumes_invite_and_rejects_replay() {
        let alice = PeerIdentity::generate();
        let bob = PeerIdentity::generate();
        let mallory = PeerIdentity::generate();

        let alice_store = PeerStore::open_in_memory().unwrap();
        let bob_store = PeerStore::open_in_memory().unwrap();

        // Step 1: Alice mints invite + contact card.
        let alice_inv = alice_store
            .create_invite("Bob laptop", TrustTier::AskFirst, 86_400)
            .unwrap();
        let alice_card = ContactCard::create(
            &alice,
            "Alice",
            "https://relay.alice.example",
            &alice_inv,
            false,
        )
        .unwrap();

        // Step 2: Bob verifies Alice's card, inserts Alice as pending_outbound, builds Bob's card.
        let verified_alice = ContactCard::from_uri(&alice_card.to_uri(), false).unwrap();
        bob_store
            .upsert_contact(&PeerContact::new(
                &verified_alice.id,
                &verified_alice.name,
                &verified_alice.relay,
                &verified_alice.ik,
                &verified_alice.ek,
                PeerStatus::PendingOutbound,
            ))
            .unwrap();

        let bob_inv = bob_store
            .create_invite("Alice ack", TrustTier::AskFirst, 86_400)
            .unwrap();
        let bob_card =
            ContactCard::create(&bob, "Bob", "https://relay.bob.example", &bob_inv, false).unwrap();

        // Step 3: Bob seals hello envelope to Alice carrying Bob's card & Alice's invite token.
        let hello_payload = InnerPayload::hello(&bob_card, &verified_alice.inv);
        let hello_env = seal_envelope(
            &bob,
            &verified_alice.id,
            &verified_alice.ek,
            &hello_payload,
            86_400,
        )
        .unwrap();

        // Step 4: Alice opens hello from unknown sender, validates invite, verifies card + outer sig.
        let (opened_hello, received_bob_card) =
            open_hello_envelope(&alice, &hello_env, false, |inv| {
                alice_store.validate_invite(inv).map(|_| ())
            })
            .unwrap();
        assert_eq!(opened_hello.kind, MessageKind::Hello);
        assert_eq!(received_bob_card, bob_card);

        // Alice approves Bob and consumes the single-use invite token.
        alice_store
            .upsert_contact(&PeerContact::new(
                &received_bob_card.id,
                &received_bob_card.name,
                &received_bob_card.relay,
                &received_bob_card.ik,
                &received_bob_card.ek,
                PeerStatus::PendingInbound,
            ))
            .unwrap();
        alice_store
            .consume_invite(
                opened_hello.invite_token.as_deref().unwrap(),
                &received_bob_card.id,
            )
            .unwrap();
        alice_store.approve_contact(&received_bob_card.id).unwrap();

        // Replay of the same invite by Mallory must be rejected as consumed.
        let mallory_card = ContactCard::create(
            &mallory,
            "Mallory",
            "https://relay.mallory.example",
            &generate_invite_token(),
            false,
        )
        .unwrap();
        let replay_hello = seal_envelope(
            &mallory,
            alice.peer_id(),
            &alice.enc_pk_b64(),
            &InnerPayload::hello(&mallory_card, &alice_inv),
            3600,
        )
        .unwrap();
        assert!(matches!(
            open_hello_envelope(&alice, &replay_hello, false, |inv| {
                alice_store.validate_invite(inv).map(|_| ())
            }),
            Err(PeerError::InviteConsumed)
        ));

        // Step 5: Alice replies with hello_ack; Bob verifies with Alice's stored ik and activates Alice.
        let ack_payload = InnerPayload::hello_ack(
            &alice_card,
            opened_hello.thread_id.clone(),
            Some(hello_env.msg_id.clone()),
        );
        let ack_env = seal_envelope(
            &alice,
            &received_bob_card.id,
            &received_bob_card.ek,
            &ack_payload,
            3600,
        )
        .unwrap();
        let alice_on_bob = bob_store.get_contact(alice.peer_id()).unwrap().unwrap();
        let opened_ack = open_envelope(&bob, &alice_on_bob.id_pk, &ack_env).unwrap();
        assert_eq!(opened_ack.kind, MessageKind::HelloAck);
        bob_store.approve_contact(alice.peer_id()).unwrap();
        assert_eq!(
            bob_store
                .get_contact(alice.peer_id())
                .unwrap()
                .unwrap()
                .status,
            PeerStatus::Active
        );
    }

    // ---- 5. PeerStore CRUD, dedup, message storage, and loop guard ----

    #[test]
    fn store_crud_dedup_messages_and_loop_guard() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("peers.db");
        let store = PeerStore::open(&db_path).unwrap();

        let peer = PeerIdentity::generate();
        let mut contact = PeerContact::new(
            peer.peer_id(),
            "Nicho",
            "https://relay.onyxisystems.com",
            peer.id_pk_b64(),
            peer.enc_pk_b64(),
            PeerStatus::PendingInbound,
        );
        store.upsert_contact(&contact).unwrap();
        assert_eq!(store.list_contacts().unwrap().len(), 1);

        // Approve & update tier
        store.approve_contact(peer.peer_id()).unwrap();
        store
            .update_trust_tier(peer.peer_id(), TrustTier::ReadAnswer, Some("work/public"))
            .unwrap();
        contact = store.get_contact(peer.peer_id()).unwrap().unwrap();
        assert_eq!(contact.status, PeerStatus::Active);
        assert_eq!(contact.trust_tier, TrustTier::ReadAnswer);
        assert_eq!(contact.allowed_scope.as_deref(), Some("work/public"));

        // Message storage & listing
        let m1 = PeerMessageRow {
            msg_id: uuid::Uuid::new_v4().to_string(),
            thread_id: "thr_01".to_string(),
            peer_id: peer.peer_id().to_string(),
            direction: MessageDirection::Inbound,
            kind: MessageKind::Question,
            hop: 1,
            status: "received".to_string(),
            subject: Some("Status".to_string()),
            body: "Ping?".to_string(),
            artifacts_json: "[]".to_string(),
            created_at: 1_700_000_001,
            delivered_at: None,
        };
        let m2 = PeerMessageRow {
            msg_id: uuid::Uuid::new_v4().to_string(),
            thread_id: "thr_01".to_string(),
            peer_id: peer.peer_id().to_string(),
            direction: MessageDirection::Outbound,
            kind: MessageKind::Reply,
            hop: 2,
            status: "queued".to_string(),
            subject: Some("Re: Status".to_string()),
            body: "Pong!".to_string(),
            artifacts_json: "[]".to_string(),
            created_at: 1_700_000_005,
            delivered_at: None,
        };
        store.save_message(&m1).unwrap();
        store.save_message(&m2).unwrap();
        assert_eq!(store.list_thread_messages("thr_01").unwrap().len(), 2);
        assert_eq!(
            store.list_peer_messages(peer.peer_id(), 1).unwrap().len(),
            1
        );
        assert_eq!(
            store.list_peer_messages(peer.peer_id(), 1).unwrap()[0].msg_id,
            m2.msg_id
        );

        assert!(store
            .update_message_status(&m2.msg_id, "delivered", Some(1_700_000_006))
            .unwrap());
        let thread = store.list_thread_messages("thr_01").unwrap();
        assert_eq!(thread[1].status, "delivered");
        assert_eq!(thread[1].delivered_at, Some(1_700_000_006));

        // Deduplication
        assert!(store.mark_msg_seen(&m1.msg_id).unwrap());
        assert!(!store.mark_msg_seen(&m1.msg_id).unwrap());
        let pruned = store
            .prune_seen_msgs_before(Utc::now().timestamp() + 10)
            .unwrap();
        assert_eq!(pruned, 1);
        assert!(store.mark_msg_seen(&m1.msg_id).unwrap());

        // Loop guard checks
        let now = 1_700_000_100;
        // Allowed under ReadAnswer, hop 2 < min(6, 6), cooldown clear, count < 20
        assert_eq!(
            can_auto_reply_at(&contact, 2, 6, Some(now - 5), 3, now),
            Ok(())
        );
        // Hop cap enforced via min(env_max_hops, contact.max_auto_hops)
        assert_eq!(
            can_auto_reply_at(&contact, 4, 4, None, 0, now),
            Err(LoopGuardBlock::HopLimitReached { hop: 4, limit: 4 })
        );
        assert_eq!(
            can_auto_reply_at(&contact, 6, 10, None, 0, now),
            Err(LoopGuardBlock::HopLimitReached { hop: 6, limit: 6 })
        );
        // Thread cooldown (< 2s)
        assert_eq!(
            can_auto_reply_at(&contact, 1, 6, Some(now - 1), 0, now),
            Err(LoopGuardBlock::ThreadCooldownActive {
                retry_after_secs: 1
            })
        );
        // Global hourly cap (20)
        assert_eq!(
            can_auto_reply_at(&contact, 1, 6, None, MAX_HOURLY_AUTO_TURNS, now),
            Err(LoopGuardBlock::HourlyGlobalCapReached {
                count: MAX_HOURLY_AUTO_TURNS,
                cap: MAX_HOURLY_AUTO_TURNS
            })
        );
        // AskFirst never auto-replies
        let mut ask_first_contact = contact.clone();
        ask_first_contact.trust_tier = TrustTier::AskFirst;
        assert_eq!(
            can_auto_reply_at(&ask_first_contact, 0, 6, None, 0, now),
            Err(LoopGuardBlock::TrustTierRequiresHuman)
        );
        // Blocked contact rejected
        store.block_contact(peer.peer_id()).unwrap();
        let blocked = store.get_contact(peer.peer_id()).unwrap().unwrap();
        assert_eq!(blocked.status, PeerStatus::Blocked);
        assert_eq!(
            can_auto_reply_at(&blocked, 0, 6, None, 0, now),
            Err(LoopGuardBlock::ContactNotActive(PeerStatus::Blocked))
        );
    }

    #[test]
    fn invite_expiry_is_rejected() {
        let store = PeerStore::open_in_memory().unwrap();
        let token = store
            .create_invite("short", TrustTier::AskFirst, 60)
            .unwrap();
        let now = Utc::now().timestamp();
        store.validate_invite_at(&token, now + 30).unwrap();
        assert!(matches!(
            store.validate_invite_at(&token, now + 120),
            Err(PeerError::InviteExpired)
        ));
    }

    #[test]
    fn contact_card_rejects_control_chars_and_trailing_dot_ssrf() {
        let alice = PeerIdentity::generate();
        let inv = generate_invite_token();

        // Newlines / control characters in relay URL or display name must fail.
        assert!(matches!(
            ContactCard::create(
                &alice,
                "Alice\nInjected",
                "https://relay.example.com",
                &inv,
                false,
            ),
            Err(PeerError::InvalidCard(_))
        ));
        assert!(matches!(
            ContactCard::create(
                &alice,
                "Alice",
                "https://relay.example.com/\ninjected",
                &inv,
                false,
            ),
            Err(PeerError::InvalidRelayUrl(_))
        ));

        // Trailing-dot SSRF bypass attempts must fail when allow_http_local == false.
        for bad_relay in [
            "https://localhost.",
            "https://foo.localhost.",
            "https://metadata.google.internal.",
            "https://nas.local.",
        ] {
            assert!(
                matches!(
                    validate_relay_url(bad_relay, false),
                    Err(PeerError::InvalidRelayUrl(_))
                ),
                "expected SSRF rejection for {bad_relay}"
            );
        }
    }

    #[test]
    fn oversized_hello_ciphertext_is_rejected_before_decrypt() {
        let alice = PeerIdentity::generate();
        let bob = PeerIdentity::generate();
        let inv = generate_invite_token();
        let bob_card =
            ContactCard::create(&bob, "Bob", "https://relay.example.com", &inv, false).unwrap();

        let big_payload = InnerPayload {
            kind: MessageKind::Hello,
            thread_id: "thr_big".to_string(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: None,
            subject: None,
            body: "x".repeat(12 * 1024),
            artifacts: Vec::new(),
            meta: PayloadMeta::default(),
            card_uri: Some(bob_card.to_uri()),
            invite_token: Some(inv.clone()),
        };

        let env = seal_envelope(
            &bob,
            alice.peer_id(),
            &alice.enc_pk_b64(),
            &big_payload,
            3600,
        )
        .unwrap();

        assert!(matches!(
            open_hello_envelope(&alice, &env, false, |_| Ok(())),
            Err(PeerError::EnvelopeTooLarge { .. })
        ));
    }
}
