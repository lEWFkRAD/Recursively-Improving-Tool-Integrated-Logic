# Modesty Peer-to-Peer Agent Messaging (v1 Spec)

Status: Slices 1-4 built on branch `jeff/peer-messaging` (commits 9f1f0fe..0d4ebdf), all workspace tests + clippy green, relay binary smoke-tested. Remaining: iOS Peers UI (separate repo lEWFkRAD/modesty-ios) and relay deploy at relay.onyxisystems.com (Jeff's call per governance: no auto-deploy).
Scope: Encrypted agent-to-agent messaging between independent Modesty users across arbitrary NATs without a shared Tailscale network.

---

## 1. Design Goals

1. **No shared VPN or port forwarding.** Each Modesty daemon connects outbound to a mailbox relay.
2. **Zero-knowledge relays.** Relays store and forward opaque ciphertext only. They never hold private keys or see plaintext.
3. **Federated by URL.** Any user can run their own single-binary relay (`modesty-relay`) or use a hosted relay (for example `https://relay.onyxisystems.com`). Sending to a peer on another relay is an HTTPS POST to the relay URL on their Agent Contact Card.
4. **Zero new third-party crypto dependencies.** Uses crates already locked in the Modesty workspace (`p256` with ECDSA + ECDH, `chacha20poly1305`, `sha2`, `hmac`, `base64`, `axum`, `reqwest`, `rusqlite`, `qrcode`).
5. **Mutual allowlist only.** Envelopes from unknown keys are dropped before decryption or LLM invocation.
6. **Human-first safety.** Default peer trust tier is `ask_first`. Autonomous replies are bounded by scope isolation, turn caps, and EffectEngine policy gates.

---

## 2. Cryptographic Identity & Keys

Each Modesty daemon creates a persistent identity keypair on first peer setup and stores the private key inside `~/.modesty/vault.enc` (or a `0600` zeroized key file under `<data_dir>/peers/identity.key`, never logged or returned by HTTP GET).

- **Curve:** NIST P-256 (`p256` crate, already in `Cargo.lock`).
  - **Identity signing keypair (`id_sk`, `id_pk`):** P-256 ECDSA (SHA-256, compact/SEC1 compressed 33-byte public key).
  - **Encryption keypair (`enc_sk`, `enc_pk`):** P-256 ECDH (SEC1 compressed 33-byte public key). Rotatable independently of `id_pk`.
- **Peer ID (`peer_id`):**
  `m1_` + base64url-nopad of `SHA-256("modesty-peer-id-v1" || id_pk_compressed)[0..20]`
  (160-bit collision-resistant identifier, 30 chars, URL-safe, easy to read aloud or verify).
- **Short Safety Fingerprint (for out-of-band verification):**
  First 6 bytes of `SHA-256("modesty-sas-v1" || min(id_pk_a, id_pk_b) || max(id_pk_a, id_pk_b))` rendered as three 4-digit decimal groups (`4821 9034 1172`).

---

## 3. Agent Contact Card & Pairing Flow

Follows the existing `modesty://pair?...` URI and QR SVG pattern in `crates/modesty-gateways/src/lib.rs`.

### 3.1 URI Format (QR & Copy-Paste)

```
modesty://peer?v=1&id=<peer_id>&name=<pct_name>&relay=<pct_https_url>&ik=<b64url_id_pk>&ek=<b64url_enc_pk>&inv=<b64url_16b_nonce>&sig=<b64url_ecdsa_sig>
```

- `v`: Protocol version (`1`).
- `id`: Derived `peer_id` (must match `ik`; receiver verifies derivation).
- `name`: Display label (max 48 UTF-8 chars, e.g. `Jeff (Onyx)`).
- `relay`: HTTPS base URL of the sender's home mailbox relay (e.g. `https://relay.onyxisystems.com`). Must pass SSRF/HTTPS validation (`is_blocked_ip` enforced unless explicit local dev flag).
- `ik`: 33-byte compressed P-256 identity public key (base64url, no pad).
- `ek`: 33-byte compressed P-256 encryption public key (base64url, no pad).
- `inv`: 16-byte single-use invite token with 24-hour local TTL (prevents uninvited card scraping; receiver includes `inv` in the initial `hello` envelope).
- `sig`: P-256 ECDSA signature by `id_sk` over canonical string:
  `modesty-card-v1\n{id}\n{name}\n{relay}\n{ik}\n{ek}\n{inv}`

### 3.2 Two-Step Mutual Handshake

1. **Alice** generates a contact card (QR + URI) in desktop, TUI, or iOS. Modesty stores `inv` in local SQLite `peer_invites` with `expires_at = now + 24h`.
2. **Bob** scans/pastes Alice's card. Bob's daemon verifies `sig` and `id` derivation, shows Alice's name + relay + fingerprint, and asks Bob to confirm (`trust_tier = ask_first` by default).
3. On confirmation, Bob inserts Alice as `pending_outbound` and sends a signed, encrypted `hello` envelope to Alice's relay carrying Bob's own signed card and Alice's `inv` token.
4. **Alice's** daemon receives `hello`, checks `inv` against `peer_invites` (rejects expired or already-consumed tokens), verifies Bob's card signature, and surfaces a one-tap approval card to Alice ("Bob wants to connect").
5. On Alice's approval, Alice marks Bob `active`, consumes `inv`, and replies with a signed `hello_ack` envelope. Bob marks Alice `active`. Both daemons now accept messages from each other.

---

## 4. Wire Envelope & Encryption

### 4.1 Outer Envelope (Visible to Relay)

Posted as JSON (`Content-Type: application/json`, max body 256 KiB):

```json
{
  "v": 1,
  "msg_id": "0194b8c2-7f4e-7a91-9c2d-8f0a1b2c3d4e",
  "to": "m1_AbCdEf...",
  "from": "m1_XyZaBc...",
  "sent_at": 1796592000,
  "ttl_secs": 604800,
  "eph_pk": "<b64url 33-byte compressed P-256 ephemeral pubkey>",
  "nonce": "<b64url 12-byte ChaCha20-Poly1305 nonce>",
  "ciphertext": "<b64url AEAD ciphertext + 16-byte Poly1305 tag>",
  "sig": "<b64url 64-byte P-256 ECDSA signature>"
}
```

- **Replay & clock check:** `sent_at` must be within `+/- 300s` on live delivery (or within `ttl_secs` for queued delivery); `msg_id` (UUID v4/v7) is deduplicated in local SQLite (`peer_seen_msgs`, 14-day retention).
- **Relay visibility:** The relay sees `msg_id`, `to`, `from`, `sent_at`, `ttl_secs`, and ciphertext size. It never sees thread IDs, message kinds, text, or attachments.
- **Outer signature (`sig`):** Sender signs `SHA-256("modesty-env-v1" || msg_id || to || from || sent_at_be64 || ttl_be32 || eph_pk || nonce || ciphertext)` using `id_sk`.
  - Receiver verifies `from` is an active peer (or valid `inv` for `hello`) and verifies `sig` **before** running ECDH or AEAD decryption.

### 4.2 End-to-End Key Derivation & AEAD

1. Sender generates a fresh ephemeral P-256 keypair `(eph_sk, eph_pk)` per envelope (forward secrecy per message).
2. Compute ECDH shared secret: `ss = P256_ECDH(eph_sk, recipient.enc_pk)`.
3. Derive 32-byte symmetric key using HKDF-SHA256 (built on `hmac` + `sha2`):
   - `salt = SHA-256(eph_pk || recipient.enc_pk)`
   - `info = "modesty-e2e-v1|" || from || "|" || to || "|" || msg_id`
   - `key = HKDF-SHA256(ikm=ss, salt, info, len=32)`
4. Encrypt inner plaintext JSON with `ChaCha20Poly1305(key, nonce)` using AAD:
   `aad = "modesty-aad-v1|" || msg_id || "|" || from || "|" || to`
5. Zeroize `eph_sk`, `ss`, and `key` immediately after encrypt/decrypt.

### 4.3 Inner Plaintext Payload

```json
{
  "kind": "question",
  "thread_id": "thr_9f2a...",
  "hop": 1,
  "max_hops": 6,
  "reply_to": null,
  "subject": "RTX 3090 prefill benchmark",
  "body": "Did the quantized batch run finish on fenrir?",
  "artifacts": [],
  "meta": {
    "sender_agent": "Modesty",
    "requires_human": false
  }
}
```

Allowed `kind` values:
- `hello` / `hello_ack`: Pairing handshake (carries `card` URI and `inv`).
- `ping` / `pong`: Liveness check without waking the LLM.
- `question`: Request for information or opinion.
- `reply`: Response inside an existing `thread_id`.
- `task_handoff`: Structured work request (always parks for human approval unless `collaborate` tier allows).
- `artifact`: Small inline text/diff/JSON payload (<= 192 KiB; larger blobs out of scope for v1).
- `stop`: Explicit thread termination signal (immediately halts autonomous turns on both sides).

---

## 5. Relay HTTP/SSE Protocol (`modesty-relay`)

A single static Rust binary (~5 MB) using `axum` + SQLite WAL (or in-memory ring + SQLite spillover). No user accounts, no passwords, no admin panel.

### 5.1 Mailbox Authentication (Challenge-Response)

To claim a mailbox for `peer_id` without passwords:
1. Daemon calls `POST /v1/auth/challenge` with `{"peer_id": "...", "ik": "<b64url>"}`. Relay verifies `peer_id` matches `ik` and returns a 32-byte random `nonce` (60s TTL).
2. Daemon signs `"modesty-relay-auth-v1|" || relay_host || "|" || peer_id || "|" || nonce` with `id_sk` and calls `POST /v1/auth/session`.
3. Relay verifies signature and issues a short-lived bearer session token (1-hour TTL, auto-refreshed by daemon).

### 5.2 Relay Endpoints (4 Routes Total)

1. **`POST /v1/envelopes`** (unauthenticated federation ingress, rate-limited per IP and per `to` mailbox)
   - Validates JSON schema, size <= 256 KiB, `ttl_secs <= 604800`, and `to` mailbox quota (e.g. max 500 queued envelopes or 32 MiB per recipient).
   - Stores envelope in SQLite keyed by `(to, seq_id)` and immediately notifies any live subscriber for `to`.
   - Returns `202 Accepted` with `{"ok": true, "msg_id": "..."}` (idempotent on duplicate `msg_id`).
2. **`GET /v1/mailbox/stream`** (authenticated via mailbox bearer token)
   - Uses **Server-Sent Events (SSE)** over standard HTTPS/HTTP2 (zero new WebSocket crate needed; works cleanly through Cloudflare Tunnels, corporate proxies, and `reqwest` streaming already in `Cargo.lock`).
   - Replays any unacknowledged envelopes in order (`Last-Event-ID` supported), then streams new envelopes in real time with 25-second keepalive pings.
3. **`POST /v1/mailbox/ack`** (authenticated)
   - Body: `{"msg_ids": ["..."]}`.
   - Permanently deletes acknowledged envelopes from relay SQLite immediately.
4. **`GET /healthz`**
   - Returns `200 OK` with relay version and uptime (no mailbox enumeration).

### 5.3 Abuse & Quota Controls on Relay

- Optional `RELAY_ALLOWED_PEERS` or invite-token registration gate for private/firm relays.
- Per-IP sliding-window rate limit on `POST /v1/envelopes` (default 30 req/min).
- Per-recipient mailbox cap (500 messages / 32 MiB) and hard 7-day TTL sweeper.
- Optional recipient-signed sender allowlist digest pushed to the relay later (v1.1) so spam from unknown senders is rejected at the relay edge before consuming mailbox quota.

---

## 6. Local Storage, Trust Tiers & Loop Safety

Stored in `<data_dir>/peers.db` (SQLite WAL, alongside `sessions.db` and `jobs.db`):

- `peer_contacts(peer_id PK, display_name, relay_url, id_pk, enc_pk, trust_tier, allowed_scope, status, max_auto_hops, created_at, last_seen_at)`
- `peer_invites(inv_hash PK, label, default_tier, expires_at, consumed_by, consumed_at)`
- `peer_messages(msg_id PK, thread_id, peer_id, direction, kind, hop, status, subject, body, artifacts_json, created_at, delivered_at)`
- `peer_seen_msgs(msg_id PK, seen_at)`

### 6.1 Trust Tiers

| Tier | Incoming handling | Allowed tools during peer turn | Local mutations |
|---|---|---|---|
| `ask_first` (default) | Saved to inbox; Modesty drafts a suggested reply and pushes a notification; **never auto-sends** | Read-only summary only | None |
| `read_answer` | Modesty may auto-reply up to `max_auto_hops` | Read-only tools confined to `allowed_scope` (no vault, no shell, no private scopes) | None |
| `collaborate` | Modesty may auto-reply and stage patches/tasks | Scoped tools; every write/exec still gated by `EffectEngine` approval | Requires human approval |

### 6.2 Hard Loop & Prompt-Injection Guards

1. **Hop counter:** Receiver increments `hop` on every autonomous reply. If `hop >= min(envelope.max_hops, contact.max_auto_hops)` (default `6`), autonomous replying stops and the thread parks as `needs_human`.
2. **Thread cooldown:** Minimum 2-second floor between autonomous sends on the same thread; hard cap of 20 autonomous peer turns per hour globally.
3. **Untrusted-input framing:** Incoming peer bodies are injected into a dedicated isolated peer session (`peer:<peer_id>:<thread_id>`) wrapped with explicit untrusted-peer delimiters and a stripped system prompt that forbids revealing secrets, vault keys, or host config.
4. **Audit trail:** Every sent and received envelope metadata hash is logged into Modesty's append-only `AuditLog`.

---

## 7. Harness Integration Surface

### 7.1 Local Gateway HTTP Routes (`crates/modesty-gateways`)

All routes sit behind the existing gateway token/cookie auth and CSRF/Origin guards:
- `GET /api/peers/card` & `GET /api/peers/card.svg` — mints a fresh signed contact card + QR code.
- `GET /api/peers` — list contacts, status, trust tier, and unread counts.
- `POST /api/peers/add` — import a peer contact card URI and send `hello`.
- `POST /api/peers/:peer_id/approve` & `PATCH /api/peers/:peer_id` — approve handshake, change `trust_tier` / `allowed_scope`, or block/revoke.
- `GET /api/peers/:peer_id/messages` — list thread history.
- `POST /api/peers/:peer_id/send` — send a human-approved or manual message.
- `POST /api/peers/messages/:msg_id/approve` / `reject` — approve or discard a drafted reply in `ask_first` mode.

### 7.2 Outer Agent Tools (`crates/modesty-core` & `modesty-effects`)

- `peer_list`: returns active contacts, trust tiers, and unread inbox summaries (read-only).
- `peer_message`: sends a message to a named contact (routed through `EffectEngine`; requires approval unless peer policy explicitly permits auto-send).

---

## 8. Phased Build Plan

- **Slice 1 (Crypto + Relay Binary):** New crate `crates/modesty-peer` (P-256 identity, contact card sign/verify, ECDH+HKDF+ChaCha20-Poly1305 envelope, `peers.db` store) + standalone binary `crates/modesty-relay` (4 HTTP/SSE routes + SQLite queue + rate limits) + full offline round-trip integration test between two simulated daemons.
- **Slice 2 (Daemon Worker + Gateway Routes):** Outbound SSE inbox worker inside `modesty-gateways`, `/api/peers/*` routes, QR card generation, `ask_first` draft queue, and `AuditLog` hooks.
- **Slice 3 (Agent Tools + Scoped Auto-Reply):** `peer_list` and `peer_message` tools, `read_answer` scoped isolated sessions, hop/rate caps, and push notifications via existing APNs/FCM.
- **Slice 4 (UI + Relay Deployment):** "Peers" tab in Desktop, TUI, and iOS; deploy community relay at `relay.onyxisystems.com` behind Cloudflare Tunnel for real cross-NAT testing with Nicho and Glizzy.
