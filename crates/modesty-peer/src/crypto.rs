use std::fs;
use std::path::Path;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::elliptic_curve::Generate;
use p256::{PublicKey, SecretKey};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::error::{PeerError, Result};

type HmacSha256 = Hmac<Sha256>;

const PEER_ID_DOMAIN: &[u8] = b"modesty-peer-id-v1";
const SAS_DOMAIN: &[u8] = b"modesty-sas-v1";
const RELAY_AUTH_DOMAIN: &str = "modesty-relay-auth-v1";

/// Encodes raw bytes as unpadded URL-safe base64.
pub fn encode_b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes unpadded URL-safe base64 bytes.
pub fn decode_b64url(input: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(input)
        .map_err(|e| PeerError::InvalidKey(format!("invalid base64url: {e}")))
}

/// Decodes a base64url-encoded 33-byte SEC1 compressed P-256 public key.
pub fn decode_compressed_pubkey_bytes(b64: &str) -> Result<[u8; 33]> {
    let bytes = decode_b64url(b64)?;
    if bytes.len() != 33 {
        return Err(PeerError::InvalidKey(format!(
            "expected 33-byte compressed P-256 key, got {} bytes",
            bytes.len()
        )));
    }
    let mut out = [0u8; 33];
    out.copy_from_slice(&bytes);
    // Validate point is on curve and compressed.
    let _ = PublicKey::from_sec1_bytes(&out)
        .map_err(|e| PeerError::InvalidKey(format!("invalid P-256 SEC1 point: {e}")))?;
    Ok(out)
}

/// Decodes a base64url-encoded 33-byte SEC1 compressed P-256 public key into a `PublicKey`.
pub fn decode_p256_public_key(b64: &str) -> Result<PublicKey> {
    let raw = decode_compressed_pubkey_bytes(b64)?;
    PublicKey::from_sec1_bytes(&raw)
        .map_err(|e| PeerError::InvalidKey(format!("invalid P-256 public key: {e}")))
}

/// Decodes a base64url-encoded 33-byte SEC1 compressed P-256 identity key into a `VerifyingKey`.
pub fn decode_verifying_key(b64: &str) -> Result<VerifyingKey> {
    let raw = decode_compressed_pubkey_bytes(b64)?;
    VerifyingKey::from_sec1_bytes(&raw)
        .map_err(|e| PeerError::InvalidKey(format!("invalid P-256 verifying key: {e}")))
}

/// Encodes a P-256 `PublicKey` as a 33-byte SEC1 compressed byte array.
pub fn public_key_compressed_bytes(pk: &PublicKey) -> [u8; 33] {
    let encoded = pk.to_sec1_point(true);
    let mut out = [0u8; 33];
    out.copy_from_slice(encoded.as_bytes());
    out
}

/// Encodes a P-256 `VerifyingKey` as a 33-byte SEC1 compressed byte array.
pub fn verifying_key_compressed_bytes(vk: &VerifyingKey) -> [u8; 33] {
    let encoded = vk.to_sec1_point(true);
    let mut out = [0u8; 33];
    out.copy_from_slice(encoded.as_bytes());
    out
}

/// Derives the canonical peer identifier from a 33-byte SEC1 compressed identity public key:
/// `m1_` + base64url-nopad(`SHA-256("modesty-peer-id-v1" || id_pk_compressed)[0..20]`).
pub fn derive_peer_id(id_pk_compressed_33: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PEER_ID_DOMAIN);
    hasher.update(id_pk_compressed_33);
    let digest = hasher.finalize();
    format!("m1_{}", encode_b64url(&digest[..20]))
}

/// Computes the symmetric out-of-band short safety fingerprint (SAS) between two identity keys:
/// three 4-digit decimal groups derived from the first 6 bytes of
/// `SHA-256("modesty-sas-v1" || min(id_pk_a, id_pk_b) || max(id_pk_a, id_pk_b))`.
pub fn safety_fingerprint(id_pk_a: &[u8], id_pk_b: &[u8]) -> String {
    let (first, second) = if id_pk_a <= id_pk_b {
        (id_pk_a, id_pk_b)
    } else {
        (id_pk_b, id_pk_a)
    };
    let mut hasher = Sha256::new();
    hasher.update(SAS_DOMAIN);
    hasher.update(first);
    hasher.update(second);
    let digest = hasher.finalize();
    let g1 = u16::from_be_bytes([digest[0], digest[1]]) % 10_000;
    let g2 = u16::from_be_bytes([digest[2], digest[3]]) % 10_000;
    let g3 = u16::from_be_bytes([digest[4], digest[5]]) % 10_000;
    format!("{g1:04} {g2:04} {g3:04}")
}

/// Single-block HKDF-SHA256 (RFC 5869) producing a 32-byte key.
///
/// Extract: `PRK = HMAC-SHA256(salt, ikm)` (using 32 zero bytes if `salt` is empty).
/// Expand:  `T(1) = HMAC-SHA256(PRK, info || 0x01)`.
pub fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let default_salt = [0u8; 32];
    let effective_salt = if salt.is_empty() {
        &default_salt[..]
    } else {
        salt
    };

    let mut extract_mac =
        HmacSha256::new_from_slice(effective_salt).expect("HMAC-SHA256 accepts any key size");
    extract_mac.update(ikm);
    let mut prk: Zeroizing<[u8; 32]> = Zeroizing::new(extract_mac.finalize().into_bytes().into());

    let mut expand_mac =
        HmacSha256::new_from_slice(&prk[..]).expect("HMAC-SHA256 accepts any key size");
    expand_mac.update(info);
    expand_mac.update(&[0x01]);
    let okm: [u8; 32] = expand_mac.finalize().into_bytes().into();
    prk.zeroize();
    okm
}

/// Generates a random 16-byte invite token encoded as unpadded base64url.
pub fn generate_invite_token() -> String {
    let mut bytes = [0u8; 16];
    UnwrapErr(SysRng).fill_bytes(&mut bytes);
    encode_b64url(&bytes)
}

/// Returns the hex-encoded SHA-256 digest of a raw string (used for invite token storage).
pub fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Builds the canonical relay auth signing payload:
/// `"modesty-relay-auth-v1|" || relay_host || "|" || peer_id || "|" || nonce`.
pub fn relay_auth_message(relay_host: &str, peer_id: &str, nonce: &str) -> Vec<u8> {
    format!("{RELAY_AUTH_DOMAIN}|{relay_host}|{peer_id}|{nonce}").into_bytes()
}

/// Verifies a relay challenge-response authentication signature.
///
/// Checks that `peer_id` matches `derive_peer_id(id_pk)` and that `sig_b64` is a valid
/// 64-byte P-256 ECDSA signature over `relay_auth_message(relay_host, peer_id, nonce)`.
pub fn verify_relay_auth(
    id_pk_b64: &str,
    peer_id: &str,
    relay_host: &str,
    nonce: &str,
    sig_b64: &str,
) -> Result<()> {
    if relay_host.is_empty() || nonce.is_empty() {
        return Err(PeerError::Crypto(
            "relay_host and nonce must be non-empty".to_string(),
        ));
    }
    let pk_bytes = decode_compressed_pubkey_bytes(id_pk_b64)?;
    let expected_peer_id = derive_peer_id(&pk_bytes);
    if expected_peer_id
        .as_bytes()
        .ct_eq(peer_id.as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(PeerError::InvalidKey(format!(
            "peer_id {peer_id} does not match identity public key"
        )));
    }
    let vk = VerifyingKey::from_sec1_bytes(&pk_bytes)
        .map_err(|e| PeerError::InvalidKey(format!("invalid verifying key: {e}")))?;
    let sig_bytes = decode_b64url(sig_b64)?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| PeerError::InvalidSignature)?;
    let msg = relay_auth_message(relay_host, peer_id, nonce);
    vk.verify(&msg, &sig)
        .map_err(|_| PeerError::InvalidSignature)
}

/// On-disk JSON representation for a persisted `PeerIdentity`.
#[derive(Serialize, Deserialize)]
struct IdentityFile {
    v: u8,
    id_sk: String,
    enc_sk: String,
}

impl Drop for IdentityFile {
    fn drop(&mut self) {
        self.id_sk.zeroize();
        self.enc_sk.zeroize();
    }
}

/// Persistent cryptographic identity for a Modesty daemon.
///
/// Holds a P-256 ECDSA identity signing keypair (`id_sk`, `id_pk`) and an independently
/// rotatable P-256 ECDH encryption keypair (`enc_sk`, `enc_pk`).
pub struct PeerIdentity {
    id_sk: SigningKey,
    enc_sk: SecretKey,
    peer_id: String,
}

impl std::fmt::Debug for PeerIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerIdentity")
            .field("peer_id", &self.peer_id)
            .field("id_pk", &self.id_pk_b64())
            .field("enc_pk", &self.enc_pk_b64())
            .finish_non_exhaustive()
    }
}

impl PeerIdentity {
    /// Generates a fresh P-256 identity + encryption keypair from `SysRng`.
    pub fn generate() -> Self {
        let id_sk = SigningKey::generate_from_rng(&mut UnwrapErr(SysRng));
        let enc_sk = SecretKey::generate_from_rng(&mut UnwrapErr(SysRng));
        Self::from_keys(id_sk, enc_sk)
    }

    /// Constructs a `PeerIdentity` from raw 32-byte P-256 private scalars.
    pub fn from_raw_scalars(id_sk_bytes: &[u8; 32], enc_sk_bytes: &[u8; 32]) -> Result<Self> {
        let id_sk = SigningKey::from_slice(id_sk_bytes)
            .map_err(|e| PeerError::InvalidKey(format!("invalid id_sk scalar: {e}")))?;
        let enc_sk = SecretKey::from_slice(enc_sk_bytes)
            .map_err(|e| PeerError::InvalidKey(format!("invalid enc_sk scalar: {e}")))?;
        Ok(Self::from_keys(id_sk, enc_sk))
    }

    fn from_keys(id_sk: SigningKey, enc_sk: SecretKey) -> Self {
        let id_pk_bytes = verifying_key_compressed_bytes(id_sk.verifying_key());
        let peer_id = derive_peer_id(&id_pk_bytes);
        Self {
            id_sk,
            enc_sk,
            peer_id,
        }
    }

    /// Saves this identity to `path` with `0600` permissions on Unix.
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut id_bytes: Zeroizing<Vec<u8>> = Zeroizing::new(self.id_sk.to_bytes().to_vec());
        let mut enc_bytes: Zeroizing<Vec<u8>> = Zeroizing::new(self.enc_sk.to_bytes().to_vec());

        let file_obj = IdentityFile {
            v: 1,
            id_sk: encode_b64url(&id_bytes),
            enc_sk: encode_b64url(&enc_bytes),
        };
        id_bytes.zeroize();
        enc_bytes.zeroize();

        let mut serialized = Zeroizing::new(serde_json::to_vec_pretty(&file_obj)?);

        // Write atomically via a random sibling temp file created with O_CREAT|O_EXCL
        // and 0600 permissions on Unix, sync to disk, then rename atomically over target.
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("identity.key");
        let tmp_name = format!("{file_name}.{}.tmp", Uuid::new_v4());
        let tmp_path = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => std::path::PathBuf::from(tmp_name),
        };
        let write_result = write_secret_file(&tmp_path, &serialized);
        serialized.zeroize();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    /// Loads an existing identity from `path`, or generates and persists a new one if absent.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            Self::load_from_file(path)
        } else {
            let identity = Self::generate();
            identity.save_to_file(path)?;
            Ok(identity)
        }
    }

    /// Loads an existing identity from `path`.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let mut raw = Zeroizing::new(fs::read(path)?);
        let parsed: IdentityFile = serde_json::from_slice(&raw)?;
        raw.zeroize();
        if parsed.v != 1 {
            return Err(PeerError::InvalidKey(format!(
                "unsupported identity file version {}",
                parsed.v
            )));
        }
        let mut id_vec = Zeroizing::new(decode_b64url(&parsed.id_sk)?);
        let mut enc_vec = Zeroizing::new(decode_b64url(&parsed.enc_sk)?);
        if id_vec.len() != 32 || enc_vec.len() != 32 {
            return Err(PeerError::InvalidKey(
                "identity key file contains invalid scalar length".to_string(),
            ));
        }
        let mut id_arr = Zeroizing::new([0u8; 32]);
        let mut enc_arr = Zeroizing::new([0u8; 32]);
        id_arr.copy_from_slice(&id_vec);
        enc_arr.copy_from_slice(&enc_vec);
        id_vec.zeroize();
        enc_vec.zeroize();
        Self::from_raw_scalars(&id_arr, &enc_arr)
    }

    /// Returns the derived `m1_...` peer identifier.
    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    /// Returns the 33-byte SEC1 compressed identity public key.
    pub fn id_pk_compressed(&self) -> [u8; 33] {
        verifying_key_compressed_bytes(self.id_sk.verifying_key())
    }

    /// Returns the base64url-encoded 33-byte SEC1 compressed identity public key.
    pub fn id_pk_b64(&self) -> String {
        encode_b64url(&self.id_pk_compressed())
    }

    /// Returns the 33-byte SEC1 compressed encryption public key.
    pub fn enc_pk_compressed(&self) -> [u8; 33] {
        public_key_compressed_bytes(&self.enc_sk.public_key())
    }

    /// Returns the base64url-encoded 33-byte SEC1 compressed encryption public key.
    pub fn enc_pk_b64(&self) -> String {
        encode_b64url(&self.enc_pk_compressed())
    }

    /// Returns a reference to the ECDSA `SigningKey`.
    pub fn signing_key(&self) -> &SigningKey {
        &self.id_sk
    }

    /// Returns a reference to the ECDH `SecretKey`.
    pub fn encryption_secret_key(&self) -> &SecretKey {
        &self.enc_sk
    }

    /// Signs arbitrary bytes with `id_sk`, returning a 64-byte compact ECDSA signature.
    pub fn sign_bytes(&self, message: &[u8]) -> [u8; 64] {
        let sig: Signature = self.id_sk.sign(message);
        sig.to_bytes().into()
    }

    /// Signs a relay challenge-response authentication request and returns base64url(sig).
    pub fn sign_relay_auth(&self, relay_host: &str, nonce: &str) -> String {
        let msg = relay_auth_message(relay_host, &self.peer_id, nonce);
        let sig_bytes = self.sign_bytes(&msg);
        encode_b64url(&sig_bytes)
    }

    /// Computes the safety fingerprint between this identity and a peer's 33-byte compressed `id_pk`.
    pub fn safety_fingerprint_with(&self, peer_id_pk_compressed: &[u8]) -> String {
        safety_fingerprint(&self.id_pk_compressed(), peer_id_pk_compressed)
    }
}

fn write_secret_file(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}
