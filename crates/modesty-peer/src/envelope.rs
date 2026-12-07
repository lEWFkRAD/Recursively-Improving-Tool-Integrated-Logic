use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use chrono::Utc;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::Signature;
use p256::elliptic_curve::point::AffineCoordinates;
use p256::elliptic_curve::Generate;
use p256::SecretKey;
use p256::{AffinePoint, ProjectivePoint};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::card::ContactCard;
use crate::crypto::{
    decode_b64url, decode_compressed_pubkey_bytes, decode_p256_public_key, decode_verifying_key,
    encode_b64url, hkdf_sha256, public_key_compressed_bytes, PeerIdentity,
};
use crate::error::{PeerError, Result};

/// Current outer wire envelope version.
pub const ENVELOPE_VERSION: u8 = 1;
/// Hard cap on serialized outer envelope size (256 KiB).
pub const MAX_ENVELOPE_BYTES: usize = 256 * 1024;
/// Hard cap on ciphertext size for unauthenticated `Hello` envelopes (8 KiB).
pub const MAX_HELLO_CIPHERTEXT_BYTES: usize = 8 * 1024;
/// Maximum allowed envelope TTL (7 days).
pub const MAX_TTL_SECS: u32 = 604_800;
/// Maximum allowed live-delivery clock skew in seconds (+/- 300s).
pub const MAX_CLOCK_SKEW_SECS: i64 = 300;
/// Default maximum autonomous hops per thread.
pub const DEFAULT_MAX_HOPS: u8 = 6;
/// Maximum inline artifact payload size (192 KiB).
pub const MAX_ARTIFACT_BYTES: usize = 192 * 1024;

const ENVELOPE_SIG_DOMAIN: &[u8] = b"modesty-env-v1";
const E2E_INFO_PREFIX: &str = "modesty-e2e-v1";
const AAD_PREFIX: &str = "modesty-aad-v1";

/// Outer wire envelope visible to mailbox relays (spec section 4.1).
///
/// Relays see only routing metadata (`msg_id`, `to`, `from`, `sent_at`, `ttl_secs`)
/// and opaque AEAD ciphertext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OuterEnvelope {
    pub v: u8,
    pub msg_id: String,
    pub to: String,
    pub from: String,
    pub sent_at: i64,
    pub ttl_secs: u32,
    pub eph_pk: String,
    pub nonce: String,
    pub ciphertext: String,
    pub sig: String,
}

impl OuterEnvelope {
    /// Performs cheap structural & bounds checks without doing any cryptography.
    /// Suitable for relay ingress validation and early drop on daemon receipt.
    pub fn validate_basic(&self) -> Result<()> {
        if self.v != ENVELOPE_VERSION {
            return Err(PeerError::InvalidEnvelope(format!(
                "unsupported envelope version {}",
                self.v
            )));
        }
        if Uuid::parse_str(&self.msg_id).is_err() {
            return Err(PeerError::InvalidEnvelope(format!(
                "msg_id '{}' is not a valid UUID",
                self.msg_id
            )));
        }
        if !is_valid_peer_id_shape(&self.to) {
            return Err(PeerError::InvalidEnvelope(format!(
                "invalid recipient peer_id '{}'",
                self.to
            )));
        }
        if !is_valid_peer_id_shape(&self.from) {
            return Err(PeerError::InvalidEnvelope(format!(
                "invalid sender peer_id '{}'",
                self.from
            )));
        }
        if self.ttl_secs == 0 || self.ttl_secs > MAX_TTL_SECS {
            return Err(PeerError::InvalidEnvelope(format!(
                "ttl_secs {} out of range (1..={MAX_TTL_SECS})",
                self.ttl_secs
            )));
        }
        if self.sent_at <= 0 {
            return Err(PeerError::InvalidEnvelope(
                "sent_at must be a positive Unix timestamp".to_string(),
            ));
        }

        let eph_bytes = decode_b64url(&self.eph_pk)
            .map_err(|_| PeerError::InvalidEnvelope("invalid eph_pk base64url".to_string()))?;
        if eph_bytes.len() != 33 {
            return Err(PeerError::InvalidEnvelope(format!(
                "eph_pk must be 33 bytes, got {}",
                eph_bytes.len()
            )));
        }

        let nonce_bytes = decode_b64url(&self.nonce)
            .map_err(|_| PeerError::InvalidEnvelope("invalid nonce base64url".to_string()))?;
        if nonce_bytes.len() != 12 {
            return Err(PeerError::InvalidEnvelope(format!(
                "nonce must be 12 bytes, got {}",
                nonce_bytes.len()
            )));
        }

        let ct_bytes = decode_b64url(&self.ciphertext)
            .map_err(|_| PeerError::InvalidEnvelope("invalid ciphertext base64url".to_string()))?;
        if ct_bytes.len() < 16 {
            return Err(PeerError::InvalidEnvelope(
                "ciphertext shorter than Poly1305 tag".to_string(),
            ));
        }

        let sig_bytes = decode_b64url(&self.sig)
            .map_err(|_| PeerError::InvalidEnvelope("invalid sig base64url".to_string()))?;
        if sig_bytes.len() != 64 {
            return Err(PeerError::InvalidEnvelope(format!(
                "sig must be 64 bytes, got {}",
                sig_bytes.len()
            )));
        }

        let approx_size = serde_json::to_vec(self)?.len();
        if approx_size > MAX_ENVELOPE_BYTES {
            return Err(PeerError::EnvelopeTooLarge {
                size: approx_size,
                max: MAX_ENVELOPE_BYTES,
            });
        }

        Ok(())
    }

    /// Validates `sent_at` against `now_unix` for either live delivery (`+/- 300s`) or
    /// queued delivery (not more than 300s in the future, and not older than `ttl_secs`).
    pub fn validate_timestamp(&self, now_unix: i64, allow_queued: bool) -> Result<()> {
        if self.sent_at > now_unix + MAX_CLOCK_SKEW_SECS {
            return Err(PeerError::ClockSkew {
                sent_at: self.sent_at,
                now: now_unix,
            });
        }
        if allow_queued {
            let expires_at = self.sent_at.saturating_add(i64::from(self.ttl_secs));
            if now_unix > expires_at {
                return Err(PeerError::EnvelopeExpired);
            }
        } else if now_unix - self.sent_at > MAX_CLOCK_SKEW_SECS {
            return Err(PeerError::ClockSkew {
                sent_at: self.sent_at,
                now: now_unix,
            });
        }
        Ok(())
    }

    /// Computes the SHA-256 metadata hash of this envelope (useful for audit logging).
    pub fn metadata_hash_hex(&self) -> String {
        let digest = envelope_signing_digest(self);
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }
}

/// Allowed inner payload message kinds (spec section 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Hello,
    HelloAck,
    Ping,
    Pong,
    Question,
    Reply,
    TaskHandoff,
    Artifact,
    Stop,
}

impl MessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "hello",
            Self::HelloAck => "hello_ack",
            Self::Ping => "ping",
            Self::Pong => "pong",
            Self::Question => "question",
            Self::Reply => "reply",
            Self::TaskHandoff => "task_handoff",
            Self::Artifact => "artifact",
            Self::Stop => "stop",
        }
    }
}

impl std::fmt::Display for MessageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MessageKind {
    type Err = PeerError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "hello" => Ok(Self::Hello),
            "hello_ack" => Ok(Self::HelloAck),
            "ping" => Ok(Self::Ping),
            "pong" => Ok(Self::Pong),
            "question" => Ok(Self::Question),
            "reply" => Ok(Self::Reply),
            "task_handoff" => Ok(Self::TaskHandoff),
            "artifact" => Ok(Self::Artifact),
            "stop" => Ok(Self::Stop),
            other => Err(PeerError::InvalidEnvelope(format!(
                "unknown message kind '{other}'"
            ))),
        }
    }
}

/// Optional inline artifact attached to an `InnerPayload` (<= 192 KiB total).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerArtifact {
    pub name: String,
    pub mime_type: String,
    pub content: String,
}

/// Optional structured metadata inside an `InnerPayload`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PayloadMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_agent: Option<String>,
    #[serde(default)]
    pub requires_human: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Value>,
}

/// End-to-end encrypted inner plaintext payload (spec section 4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InnerPayload {
    pub kind: MessageKind,
    pub thread_id: String,
    #[serde(default)]
    pub hop: u8,
    #[serde(default = "default_max_hops")]
    pub max_hops: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub artifacts: Vec<PeerArtifact>,
    #[serde(default)]
    pub meta: PayloadMeta,
    /// Sender's signed `modesty://peer?...` contact card URI (used in `Hello` / `HelloAck`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_uri: Option<String>,
    /// Recipient's single-use invite token echoed back in `Hello`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_token: Option<String>,
}

fn default_max_hops() -> u8 {
    DEFAULT_MAX_HOPS
}

impl InnerPayload {
    /// Convenience constructor for a `hello` handshake payload.
    pub fn hello(sender_card: &ContactCard, recipient_invite_token: impl Into<String>) -> Self {
        Self {
            kind: MessageKind::Hello,
            thread_id: format!("thr_{}", Uuid::new_v4().simple()),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to: None,
            subject: Some("Peer handshake".to_string()),
            body: String::new(),
            artifacts: Vec::new(),
            meta: PayloadMeta {
                sender_agent: Some("Modesty".to_string()),
                requires_human: true,
                extra: None,
            },
            card_uri: Some(sender_card.to_uri()),
            invite_token: Some(recipient_invite_token.into()),
        }
    }

    /// Convenience constructor for a `hello_ack` handshake acceptance payload.
    pub fn hello_ack(
        sender_card: &ContactCard,
        thread_id: impl Into<String>,
        reply_to: Option<String>,
    ) -> Self {
        Self {
            kind: MessageKind::HelloAck,
            thread_id: thread_id.into(),
            hop: 0,
            max_hops: DEFAULT_MAX_HOPS,
            reply_to,
            subject: Some("Peer handshake accepted".to_string()),
            body: String::new(),
            artifacts: Vec::new(),
            meta: PayloadMeta {
                sender_agent: Some("Modesty".to_string()),
                requires_human: false,
                extra: None,
            },
            card_uri: Some(sender_card.to_uri()),
            invite_token: None,
        }
    }
}

/// Seals and signs an `InnerPayload` into an `OuterEnvelope` encrypted for `recipient_ek_b64`.
///
/// Per spec section 4.1–4.2:
/// 1. Generates a fresh ephemeral P-256 keypair `(eph_sk, eph_pk)` for per-message forward secrecy.
/// 2. Computes ECDH shared secret `ss = P256_ECDH(eph_sk, recipient_ek)`.
/// 3. Derives 32-byte key via `HKDF-SHA256(ikm=ss, salt=SHA256(eph_pk || recipient_ek), info="modesty-e2e-v1|{from}|{to}|{msg_id}")`.
/// 4. Encrypts JSON payload with `ChaCha20Poly1305(key, nonce)` using AAD `"modesty-aad-v1|{msg_id}|{from}|{to}"`.
/// 5. Signs `SHA-256("modesty-env-v1" || msg_id || to || from || sent_at_be64 || ttl_be32 || eph_pk || nonce || ciphertext)` with `sender.id_sk`.
/// 6. Zeroizes ephemeral secret material immediately.
pub fn seal_envelope(
    sender: &PeerIdentity,
    recipient_id: &str,
    recipient_ek_b64: &str,
    payload: &InnerPayload,
    ttl_secs: u32,
) -> Result<OuterEnvelope> {
    if !is_valid_peer_id_shape(recipient_id) {
        return Err(PeerError::InvalidEnvelope(format!(
            "invalid recipient peer_id '{recipient_id}'"
        )));
    }
    if ttl_secs == 0 || ttl_secs > MAX_TTL_SECS {
        return Err(PeerError::InvalidEnvelope(format!(
            "ttl_secs {ttl_secs} out of range (1..={MAX_TTL_SECS})"
        )));
    }

    let artifact_bytes: usize = payload.artifacts.iter().map(|a| a.content.len()).sum();
    if artifact_bytes > MAX_ARTIFACT_BYTES {
        return Err(PeerError::EnvelopeTooLarge {
            size: artifact_bytes,
            max: MAX_ARTIFACT_BYTES,
        });
    }

    let recipient_ek = decode_p256_public_key(recipient_ek_b64)?;
    let recipient_ek_compressed = public_key_compressed_bytes(&recipient_ek);

    let msg_id = Uuid::new_v4().to_string();
    let from = sender.peer_id().to_string();
    let to = recipient_id.to_string();
    let sent_at = Utc::now().timestamp();

    // Ephemeral P-256 keypair for forward secrecy.
    let eph_sk = SecretKey::generate_from_rng(&mut UnwrapErr(SysRng));
    let eph_pk_compressed = public_key_compressed_bytes(&eph_sk.public_key());
    let eph_pk_b64 = encode_b64url(&eph_pk_compressed);

    // ECDH + HKDF-SHA256 (raw x-coordinate of scalar * peer_point per SEC1/NIST SP 800-56A).
    let mut ss_bytes = p256_ecdh_raw_x(&eph_sk, recipient_ek.as_affine())?;
    drop(eph_sk);
    let mut sym_key = Zeroizing::new(derive_e2e_key(
        ss_bytes.as_slice(),
        &eph_pk_compressed,
        &recipient_ek_compressed,
        &from,
        &to,
        &msg_id,
    ));
    ss_bytes.zeroize();

    // Fresh 12-byte random nonce.
    let mut nonce_bytes = [0u8; 12];
    UnwrapErr(SysRng).fill_bytes(&mut nonce_bytes);
    let nonce_b64 = encode_b64url(&nonce_bytes);

    // AEAD encrypt with bound AAD.
    let mut plaintext = Zeroizing::new(serde_json::to_vec(payload)?);
    let aad = build_aad(&msg_id, &from, &to);
    let cipher = ChaCha20Poly1305::new(&Key::from(*sym_key));
    let ciphertext_bytes = cipher
        .encrypt(
            &Nonce::from(nonce_bytes),
            Payload {
                msg: plaintext.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|e| PeerError::Crypto(format!("AEAD encryption failed: {e}")))?;
    plaintext.zeroize();
    sym_key.zeroize();

    let ciphertext_b64 = encode_b64url(&ciphertext_bytes);

    let mut env = OuterEnvelope {
        v: ENVELOPE_VERSION,
        msg_id,
        to,
        from,
        sent_at,
        ttl_secs,
        eph_pk: eph_pk_b64,
        nonce: nonce_b64,
        ciphertext: ciphertext_b64,
        sig: String::new(),
    };

    let digest = envelope_signing_digest(&env);
    let sig_bytes = sender.sign_bytes(&digest);
    env.sig = encode_b64url(&sig_bytes);

    env.validate_basic()?;
    Ok(env)
}

/// Verifies an outer envelope's ECDSA signature against a known sender's `id_pk`.
///
/// Must always be called **before** running ECDH or AEAD decryption for known peers.
pub fn verify_envelope_signature(env: &OuterEnvelope, sender_ik_b64: &str) -> Result<()> {
    env.validate_basic()?;

    let sender_ik_bytes = decode_compressed_pubkey_bytes(sender_ik_b64)?;
    let expected_from = crate::crypto::derive_peer_id(&sender_ik_bytes);
    if expected_from
        .as_bytes()
        .ct_eq(env.from.as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(PeerError::SenderMismatch {
            expected: expected_from,
            actual: env.from.clone(),
        });
    }

    let vk = decode_verifying_key(sender_ik_b64)?;
    let sig_bytes = decode_b64url(&env.sig)?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|_| PeerError::InvalidSignature)?;
    let digest = envelope_signing_digest(env);
    vk.verify(&digest, &signature)
        .map_err(|_| PeerError::InvalidSignature)
}

/// Verifies and decrypts an `OuterEnvelope` from an already-known sender (`sender_ik_b64`).
///
/// Order of operations (strictly enforces verify-before-decrypt):
/// 1. Validates basic structure and `env.to == recipient.peer_id()`.
/// 2. Verifies `env.sig` using `sender_ik_b64` (rejects forged envelopes before ECDH/AEAD).
/// 3. Derives ECDH + HKDF symmetric key and decrypts with ChaCha20-Poly1305 + AAD.
/// 4. Parses `InnerPayload` JSON and zeroizes key/plaintext buffers.
pub fn open_envelope(
    recipient: &PeerIdentity,
    sender_ik_b64: &str,
    env: &OuterEnvelope,
) -> Result<InnerPayload> {
    if env
        .to
        .as_bytes()
        .ct_eq(recipient.peer_id().as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(PeerError::RecipientMismatch {
            expected: recipient.peer_id().to_string(),
            actual: env.to.clone(),
        });
    }

    // Strictly verify outer signature BEFORE ECDH or AEAD decryption.
    verify_envelope_signature(env, sender_ik_b64)?;

    decrypt_inner_payload(recipient, env)
}

/// Opens an initial `Hello` handshake envelope from an unknown sender who is not yet in
/// `peer_contacts`.
///
/// # Security Model
/// Outer envelopes carry zero plaintext identity keys or invite tokens (relays cannot learn
/// who holds an invite or link contact cards). Therefore, for a `Hello` from an unknown peer:
/// 1. Verify structural bounds (`validate_basic`) and `env.to == recipient.peer_id()`.
/// 2. Perform ECDH with `recipient.enc_sk` + `env.eph_pk` and AEAD-decrypt the ciphertext
///    (only envelopes specifically encrypted to `recipient.enc_pk` with intact AAD succeed).
/// 3. Require `payload.kind == MessageKind::Hello`, non-empty `card_uri`, and non-empty
///    `invite_token`.
/// 4. Call `check_invite(invite_token)` (caller validates against local `peer_invites` before
///    trusting anything further; expired/unknown/consumed invites are immediately rejected).
/// 5. Parse and verify the embedded `ContactCard` (`card.verify(allow_http_local)`), ensuring
///    `card.id == env.from`.
/// 6. Finally, verify the **outer envelope signature** via `verify_envelope_signature(env, &card.ik)`.
///    This cryptographically proves that the holder of `card.id`'s private signing key signed
///    the exact outer envelope headers + ciphertext AND possessed a valid invite token.
pub fn open_hello_envelope<F>(
    recipient: &PeerIdentity,
    env: &OuterEnvelope,
    allow_http_local: bool,
    check_invite: F,
) -> Result<(InnerPayload, ContactCard)>
where
    F: FnOnce(&str) -> Result<()>,
{
    env.validate_basic()?;
    env.validate_timestamp(Utc::now().timestamp(), true)?;
    if env.ciphertext.len() > MAX_HELLO_CIPHERTEXT_BYTES {
        return Err(PeerError::EnvelopeTooLarge {
            size: env.ciphertext.len(),
            max: MAX_HELLO_CIPHERTEXT_BYTES,
        });
    }
    let decoded_ct = decode_b64url(&env.ciphertext)
        .map_err(|_| PeerError::InvalidEnvelope("invalid ciphertext base64url".to_string()))?;
    if decoded_ct.len() > MAX_HELLO_CIPHERTEXT_BYTES {
        return Err(PeerError::EnvelopeTooLarge {
            size: decoded_ct.len(),
            max: MAX_HELLO_CIPHERTEXT_BYTES,
        });
    }
    if env
        .to
        .as_bytes()
        .ct_eq(recipient.peer_id().as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(PeerError::RecipientMismatch {
            expected: recipient.peer_id().to_string(),
            actual: env.to.clone(),
        });
    }

    let payload = decrypt_inner_payload(recipient, env)?;
    if payload.kind != MessageKind::Hello {
        return Err(PeerError::InvalidEnvelope(format!(
            "expected 'hello' payload for unknown sender, got '{}'",
            payload.kind
        )));
    }

    let invite_token = payload.invite_token.as_deref().ok_or_else(|| {
        PeerError::InvalidInvite("hello payload missing invite_token".to_string())
    })?;
    check_invite(invite_token)?;

    let card_uri = payload
        .card_uri
        .as_deref()
        .ok_or_else(|| PeerError::InvalidCard("hello payload missing card_uri".to_string()))?;
    let card = ContactCard::from_uri(card_uri, allow_http_local)?;

    if card.id.as_bytes().ct_eq(env.from.as_bytes()).unwrap_u8() != 1 {
        return Err(PeerError::SenderMismatch {
            expected: card.id.clone(),
            actual: env.from.clone(),
        });
    }

    // Cryptographically bind the outer envelope to the sender's verified identity key.
    verify_envelope_signature(env, &card.ik)?;

    Ok((payload, card))
}

fn p256_ecdh_raw_x(
    secret_key: &SecretKey,
    peer_point: &AffinePoint,
) -> Result<Zeroizing<[u8; 32]>> {
    let scalar = secret_key.to_nonzero_scalar();
    let shared_point = (ProjectivePoint::from(*peer_point) * *scalar).to_affine();
    if bool::from(p256::elliptic_curve::Group::is_identity(
        &ProjectivePoint::from(shared_point),
    )) {
        return Err(PeerError::Crypto(
            "ECDH produced point at infinity".to_string(),
        ));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    let x = shared_point.x();
    out.copy_from_slice(x.as_slice());
    Ok(out)
}

fn decrypt_inner_payload(recipient: &PeerIdentity, env: &OuterEnvelope) -> Result<InnerPayload> {
    let eph_pk = decode_p256_public_key(&env.eph_pk)?;
    let eph_pk_compressed = public_key_compressed_bytes(&eph_pk);
    let recipient_ek_compressed = recipient.enc_pk_compressed();

    let mut ss_bytes = p256_ecdh_raw_x(recipient.encryption_secret_key(), eph_pk.as_affine())?;
    let mut sym_key = Zeroizing::new(derive_e2e_key(
        ss_bytes.as_slice(),
        &eph_pk_compressed,
        &recipient_ek_compressed,
        &env.from,
        &env.to,
        &env.msg_id,
    ));
    ss_bytes.zeroize();

    let nonce_vec = decode_b64url(&env.nonce)?;
    if nonce_vec.len() != 12 {
        return Err(PeerError::InvalidEnvelope(
            "invalid nonce length".to_string(),
        ));
    }
    let ciphertext_bytes = decode_b64url(&env.ciphertext)?;
    let aad = build_aad(&env.msg_id, &env.from, &env.to);

    let cipher = ChaCha20Poly1305::new(&Key::from(*sym_key));
    let mut plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &Nonce::try_from(nonce_vec.as_slice())
                    .map_err(|_| PeerError::Crypto("invalid nonce length".to_string()))?,
                Payload {
                    msg: &ciphertext_bytes,
                    aad: &aad,
                },
            )
            .map_err(|_| PeerError::Crypto("AEAD decryption failed".to_string()))?,
    );
    sym_key.zeroize();

    let payload: InnerPayload = serde_json::from_slice(&plaintext)?;
    plaintext.zeroize();
    Ok(payload)
}

/// Computes `SHA-256("modesty-env-v1" || msg_id || to || from || sent_at_be64 || ttl_be32 || eph_pk || nonce || ciphertext)`
/// per spec section 4.1.
pub fn envelope_signing_digest(env: &OuterEnvelope) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(ENVELOPE_SIG_DOMAIN);
    hasher.update(env.msg_id.as_bytes());
    hasher.update(env.to.as_bytes());
    hasher.update(env.from.as_bytes());
    hasher.update(env.sent_at.to_be_bytes());
    hasher.update(env.ttl_secs.to_be_bytes());
    hasher.update(env.eph_pk.as_bytes());
    hasher.update(env.nonce.as_bytes());
    hasher.update(env.ciphertext.as_bytes());
    hasher.finalize().into()
}

fn derive_e2e_key(
    shared_secret: &[u8],
    eph_pk_compressed: &[u8; 33],
    recipient_ek_compressed: &[u8; 33],
    from: &str,
    to: &str,
    msg_id: &str,
) -> [u8; 32] {
    let mut salt_hasher = Sha256::new();
    salt_hasher.update(eph_pk_compressed);
    salt_hasher.update(recipient_ek_compressed);
    let salt: [u8; 32] = salt_hasher.finalize().into();

    let info = format!("{E2E_INFO_PREFIX}|{from}|{to}|{msg_id}");
    hkdf_sha256(shared_secret, &salt, info.as_bytes())
}

fn build_aad(msg_id: &str, from: &str, to: &str) -> Vec<u8> {
    format!("{AAD_PREFIX}|{msg_id}|{from}|{to}").into_bytes()
}

/// Validates the shape of a canonical `m1_` peer ID (30 chars: `m1_` + 27 base64url chars = 20 bytes).
pub fn is_valid_peer_id_shape(peer_id: &str) -> bool {
    let Some(rest) = peer_id.strip_prefix("m1_") else {
        return false;
    };
    if rest.len() != 27 {
        return false;
    }
    decode_b64url(rest).map(|b| b.len() == 20).unwrap_or(false)
}
