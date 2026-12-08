//! Modesty secrets vault: encrypted, scope-aware secret storage.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use rand::rand_core::UnwrapErr;
use rand::Rng;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("vault locked or wrong passphrase")]
    BadPassphrase,
    #[error("secret not found: {0}")]
    NotFound(String),
    #[error("scope denied: {0}")]
    ScopeDenied(String),
    #[error("invalid handle: {0}")]
    InvalidHandle(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("other: {0}")]
    Other(String),
}

// Legacy argon2 0.5 defaults for decrypting v1 envelopes that omitted params.
const LEGACY_ARGON2_M_KIB: u32 = 19_456;
const LEGACY_ARGON2_T_COST: u32 = 2;
const LEGACY_ARGON2_P_COST: u32 = 1;

// RFC 9106 / OWASP offline-vault Argon2id parameters for newly created vaults.
const DEFAULT_ARGON2_M_KIB: u32 = 65_536;
const DEFAULT_ARGON2_T_COST: u32 = 3;
const DEFAULT_ARGON2_P_COST: u32 = 4;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct KdfParams {
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self {
            m_kib: DEFAULT_ARGON2_M_KIB,
            t_cost: DEFAULT_ARGON2_T_COST,
            p_cost: DEFAULT_ARGON2_P_COST,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    kdf: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kdf_params: Option<KdfParams>,
    salt_b64: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Serialize, Deserialize)]
struct VaultPayload {
    entries: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct VaultPayloadRef<'a> {
    entries: &'a BTreeMap<String, String>,
}

fn envelope_aad(version: u32, kdf: &str, kdf_params: Option<KdfParams>, salt_b64: &str) -> Vec<u8> {
    let p_str = match kdf_params {
        Some(p) => format!("{}:{}:{}", p.m_kib, p.t_cost, p.p_cost),
        None => String::new(),
    };
    format!("modesty-vault|v{version}|{kdf}|{p_str}|{salt_b64}").into_bytes()
}

fn key_from_passphrase(
    passphrase: &str,
    salt: &[u8; 16],
    kdf_params: KdfParams,
) -> Result<Zeroizing<[u8; 32]>, SecretError> {
    // Sanity bounds against DoS from tampered envelopes (max 1 GiB, 20 iters, 16 lanes).
    if kdf_params.m_kib < 8
        || kdf_params.m_kib > 1_048_576
        || kdf_params.t_cost == 0
        || kdf_params.t_cost > 20
        || kdf_params.p_cost == 0
        || kdf_params.p_cost > 16
    {
        return Err(SecretError::Other("invalid argon2id kdf_params".into()));
    }
    let params = Params::new(
        kdf_params.m_kib,
        kdf_params.t_cost,
        kdf_params.p_cost,
        Some(32),
    )
    .map_err(|e| SecretError::Other(e.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|e| SecretError::Other(e.to_string()))?;
    Ok(key)
}

fn encrypt_payload(
    key: &[u8; 32],
    payload: &[u8],
    aad: &[u8],
) -> Result<([u8; 24], Vec<u8>), SecretError> {
    let cipher =
        XChaCha20Poly1305::new_from_slice(key).map_err(|e| SecretError::Other(e.to_string()))?;
    let mut nonce_bytes = [0u8; 24];
    UnwrapErr(rand::rngs::SysRng).fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from(nonce_bytes);
    let ct = cipher
        .encrypt(&nonce, Payload { msg: payload, aad })
        .map_err(|e| SecretError::Other(e.to_string()))?;
    Ok((nonce_bytes, ct))
}

fn zeroize_bytes(bytes: &mut [u8]) {
    bytes.zeroize();
}

fn zeroize_string(s: &mut String) {
    s.zeroize();
}

fn decrypt_payload(
    key: &[u8; 32],
    nonce_bytes: &[u8],
    ct: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    if nonce_bytes.len() != 24 {
        return Err(SecretError::Other(format!(
            "corrupted vault nonce: expected 24 bytes, got {}",
            nonce_bytes.len()
        )));
    }
    let cipher =
        XChaCha20Poly1305::new_from_slice(key).map_err(|e| SecretError::Other(e.to_string()))?;
    let nonce = XNonce::try_from(nonce_bytes)
        .map_err(|_| SecretError::Other("corrupted vault nonce length".to_string()))?;
    cipher
        .decrypt(&nonce, Payload { msg: ct, aad })
        .map(Zeroizing::new)
        .map_err(|_| SecretError::BadPassphrase)
}

/// Best-effort owner-only file/directory permission hardening.
/// On Unix, applies `0o600` to files and `0o700` to directories.
/// On Windows, strips inherited ACLs and grants Full Control only to the current user SID.
pub fn restrict_path_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::sync::OnceLock;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        static USER_SID: OnceLock<Option<String>> = OnceLock::new();
        let sid = USER_SID.get_or_init(|| {
            let out = std::process::Command::new("whoami")
                .args(["/user", "/fo", "csv", "/nh"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let line = text.lines().next()?.trim();
            let last = line.rsplit(',').next()?.trim().trim_matches('"');
            if last.starts_with("S-1-")
                && last
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'S' | b'-'))
            {
                Some(last.to_string())
            } else {
                None
            }
        });
        if let Some(sid) = sid {
            let grant = if path.is_dir() {
                format!("*{sid}:(OI)(CI)(F)")
            } else {
                format!("*{sid}:(F)")
            };
            let _ = std::process::Command::new("icacls")
                .arg(path)
                .args(["/inheritance:r", "/grant:r", &grant, "/Q"])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

fn write_atomic_private(path: &Path, data: &[u8]) -> Result<(), SecretError> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("vault");

    let mut rng = UnwrapErr(rand::rngs::SysRng);
    let (mut file, tmp_path) = {
        let mut attempt = 0u32;
        loop {
            let mut rand_bytes = [0u8; 8];
            rng.fill_bytes(&mut rand_bytes);
            let suffix = u64::from_ne_bytes(rand_bytes);
            let candidate = parent.join(format!(".{base_name}.{suffix:016x}.tmp"));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => break (f, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(SecretError::Io(e)),
            }
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(SecretError::Io(e));
        }
    }

    if let Err(e) = file.write_all(data).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(SecretError::Io(e));
    }
    drop(file);

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(SecretError::Io(e));
    }
    #[cfg(windows)]
    restrict_path_to_owner(path);
    // POSIX crash-consistency: fsync parent directory so rename survives power loss.
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub struct SecretVault {
    path: Option<PathBuf>,
    key: [u8; 32],
    salt: [u8; 16],
    kdf: String,
    kdf_params: Option<KdfParams>,
    entries: BTreeMap<String, String>,
}

impl Drop for SecretVault {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.key);
        zeroize_bytes(&mut self.salt);
        for v in self.entries.values_mut() {
            zeroize_string(v);
        }
        self.entries.clear();
    }
}

impl std::fmt::Debug for SecretVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretVault")
            .field("path", &self.path)
            .field("kdf", &self.kdf)
            .field("entries_count", &self.entries.len())
            .finish()
    }
}

impl SecretVault {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            key: [0u8; 32],
            salt: [0u8; 16],
            kdf: "memory".to_string(),
            kdf_params: None,
            entries: BTreeMap::new(),
        }
    }

    fn decrypt_envelope(env: &Envelope, key: &[u8; 32]) -> Result<VaultPayload, SecretError> {
        if env.version != 1 && env.version != 2 {
            return Err(SecretError::Other(format!(
                "unsupported vault envelope version: {}",
                env.version
            )));
        }
        let ct = B64
            .decode(&env.ciphertext_b64)
            .map_err(|e| SecretError::Other(e.to_string()))?;
        let nonce = B64
            .decode(&env.nonce_b64)
            .map_err(|e| SecretError::Other(e.to_string()))?;
        let aad = if env.version >= 2 {
            envelope_aad(env.version, &env.kdf, env.kdf_params, &env.salt_b64)
        } else {
            Vec::new()
        };
        let plain = decrypt_payload(key, &nonce, &ct, &aad)?;
        serde_json::from_slice::<VaultPayload>(&plain)
            .map_err(|e| SecretError::Other(e.to_string()))
    }

    pub fn open_or_create_with_passphrase(
        path: impl AsRef<Path>,
        passphrase: &str,
    ) -> Result<Self, SecretError> {
        let path = path.as_ref().to_path_buf();
        if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            let env: Envelope =
                serde_json::from_str(&raw).map_err(|e| SecretError::Other(e.to_string()))?;
            if env.kdf != "argon2id" {
                return Err(SecretError::Other(format!(
                    "vault KDF mismatch: expected 'argon2id', found '{}'",
                    env.kdf
                )));
            }
            let salt: [u8; 16] = B64
                .decode(&env.salt_b64)
                .map_err(|e| SecretError::Other(e.to_string()))?
                .try_into()
                .map_err(|_| SecretError::Other("bad salt".into()))?;
            let kdf_params = env.kdf_params.unwrap_or(KdfParams {
                m_kib: LEGACY_ARGON2_M_KIB,
                t_cost: LEGACY_ARGON2_T_COST,
                p_cost: LEGACY_ARGON2_P_COST,
            });
            let key = key_from_passphrase(passphrase, &salt, kdf_params)?;
            let payload = Self::decrypt_envelope(&env, &key)?;
            Ok(Self {
                path: Some(path),
                key: *key,
                salt,
                kdf: "argon2id".to_string(),
                kdf_params: Some(kdf_params),
                entries: payload.entries,
            })
        } else {
            if passphrase.is_empty() {
                return Err(SecretError::Other(
                    "vault passphrase must not be empty".into(),
                ));
            }
            let mut salt = [0u8; 16];
            UnwrapErr(rand::rngs::SysRng).fill_bytes(&mut salt);
            let kdf_params = KdfParams::default();
            let key = key_from_passphrase(passphrase, &salt, kdf_params)?;
            let vault = Self {
                path: Some(path),
                key: *key,
                salt,
                kdf: "argon2id".to_string(),
                kdf_params: Some(kdf_params),
                entries: BTreeMap::new(),
            };
            vault.save()?;
            Ok(vault)
        }
    }

    pub fn open_or_create_auto(
        data_dir: impl AsRef<Path>,
        passphrase: Option<&str>,
    ) -> Result<Self, SecretError> {
        let data_dir = data_dir.as_ref();
        std::fs::create_dir_all(data_dir)?;
        restrict_path_to_owner(data_dir);
        let vault_path = data_dir.join("vault.enc");

        if let Some(pw) = passphrase {
            return Self::open_or_create_with_passphrase(&vault_path, pw);
        }

        let key_path = data_dir.join("master.key");
        let key: Zeroizing<[u8; 32]> = {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&key_path) {
                Ok(mut f) => {
                    let mut k = Zeroizing::new([0u8; 32]);
                    UnwrapErr(rand::rngs::SysRng).fill_bytes(&mut *k);
                    if let Err(e) = f.write_all(&*k).and_then(|_| f.sync_all()) {
                        drop(f);
                        let _ = std::fs::remove_file(&key_path);
                        return Err(SecretError::Io(e));
                    }
                    drop(f);
                    #[cfg(windows)]
                    restrict_path_to_owner(&key_path);
                    if let Ok(dir) = std::fs::File::open(data_dir) {
                        let _ = dir.sync_all();
                    }
                    k
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = std::fs::symlink_metadata(&key_path)?;
                    if meta.file_type().is_symlink() {
                        return Err(SecretError::Other(
                            "master.key must not be a symlink".into(),
                        ));
                    }
                    let mut raw = Zeroizing::new(std::fs::read(&key_path)?);
                    if raw.len() != 32 {
                        return Err(SecretError::Other("bad master key".into()));
                    }
                    let mut arr = Zeroizing::new([0u8; 32]);
                    arr.copy_from_slice(&raw);
                    raw.zeroize();
                    arr
                }
                Err(e) => return Err(SecretError::Io(e)),
            }
        };

        if vault_path.exists() {
            let raw = std::fs::read_to_string(&vault_path)?;
            let env: Envelope =
                serde_json::from_str(&raw).map_err(|e| SecretError::Other(e.to_string()))?;
            if env.kdf != "keyfile" {
                return Err(SecretError::Other(format!(
                    "vault KDF mismatch: expected 'keyfile', found '{}'",
                    env.kdf
                )));
            }
            let payload = Self::decrypt_envelope(&env, &key)?;
            let salt: [u8; 16] = B64
                .decode(&env.salt_b64)
                .ok()
                .and_then(|v| v.try_into().ok())
                .unwrap_or([0u8; 16]);
            Ok(Self {
                path: Some(vault_path),
                key: *key,
                salt,
                kdf: "keyfile".to_string(),
                kdf_params: None,
                entries: payload.entries,
            })
        } else {
            let mut salt = [0u8; 16];
            UnwrapErr(rand::rngs::SysRng).fill_bytes(&mut salt);
            let vault = Self {
                path: Some(vault_path),
                key: *key,
                salt,
                kdf: "keyfile".to_string(),
                kdf_params: None,
                entries: BTreeMap::new(),
            };
            vault.save()?;
            Ok(vault)
        }
    }

    pub fn save(&self) -> Result<(), SecretError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let payload = VaultPayloadRef {
            entries: &self.entries,
        };
        let plain = Zeroizing::new(
            serde_json::to_vec(&payload).map_err(|e| SecretError::Other(e.to_string()))?,
        );
        let version = 2u32;
        let salt_b64 = B64.encode(self.salt);
        let aad = envelope_aad(version, &self.kdf, self.kdf_params, &salt_b64);
        let (nonce, ct) = encrypt_payload(&self.key, &plain, &aad)?;
        let env = Envelope {
            version,
            kdf: self.kdf.clone(),
            kdf_params: self.kdf_params,
            salt_b64,
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
        };
        let raw =
            serde_json::to_string_pretty(&env).map_err(|e| SecretError::Other(e.to_string()))?;
        write_atomic_private(path, raw.as_bytes())?;
        Ok(())
    }

    fn key_for(scope: &str, name: &str) -> String {
        format!("{}/{}", scope, name)
    }

    pub fn set(&mut self, scope: &str, name: &str, value: &str) -> Result<(), SecretError> {
        if scope.is_empty() || name.is_empty() || scope.contains('/') || name.contains('/') {
            return Err(SecretError::InvalidHandle(format!("{}/{}", scope, name)));
        }
        let k = Self::key_for(scope, name);
        let prev = self.entries.insert(k.clone(), value.to_string());
        if let Err(e) = self.save() {
            // Roll back in-memory state if persistence failed
            match prev {
                Some(old) => {
                    if let Some(mut failed) = self.entries.insert(k, old) {
                        zeroize_string(&mut failed);
                    }
                }
                None => {
                    if let Some(mut failed) = self.entries.remove(&k) {
                        zeroize_string(&mut failed);
                    }
                }
            }
            return Err(e);
        }
        if let Some(mut old) = prev {
            zeroize_string(&mut old);
        }
        Ok(())
    }

    pub fn remove(&mut self, scope: &str, name: &str) -> Result<bool, SecretError> {
        let k = Self::key_for(scope, name);
        let Some(mut prev) = self.entries.remove(&k) else {
            return Ok(false);
        };
        if let Err(e) = self.save() {
            self.entries.insert(k, prev);
            return Err(e);
        }
        zeroize_string(&mut prev);
        Ok(true)
    }

    pub fn list_handles(&self) -> Vec<String> {
        self.entries
            .keys()
            .map(|k| format!("secret://{}", k))
            .collect()
    }

    pub fn resolve_handle(
        &self,
        handle: &str,
        allowed_scopes: &[String],
    ) -> Result<String, SecretError> {
        let rest = handle
            .strip_prefix("secret://")
            .ok_or_else(|| SecretError::InvalidHandle(handle.to_string()))?;
        let mut parts = rest.splitn(2, '/');
        let scope = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if scope.is_empty() || name.is_empty() || name.contains('/') {
            return Err(SecretError::InvalidHandle(handle.to_string()));
        }
        if !allowed_scopes.iter().any(|s| s == scope) {
            return Err(SecretError::ScopeDenied(scope.to_string()));
        }
        let key = Self::key_for(scope, name);
        self.entries
            .get(&key)
            .cloned()
            .ok_or_else(|| SecretError::NotFound(handle.to_string()))
    }

    pub fn get_unscoped(&self, scope: &str, name: &str) -> Option<&str> {
        self.entries
            .get(&Self::key_for(scope, name))
            .map(|s| s.as_str())
    }

    pub fn resolve_env_map(
        &self,
        env_refs: &BTreeMap<String, String>,
        allowed_scopes: &[String],
    ) -> Result<BTreeMap<String, String>, SecretError> {
        let mut out = BTreeMap::new();
        for (env_var, handle) in env_refs {
            let v = self.resolve_handle(handle, allowed_scopes)?;
            out.insert(env_var.clone(), v);
        }
        Ok(out)
    }

    pub fn redactor(&self) -> SecretRedactor {
        let literals: Vec<String> = self
            .entries
            .values()
            .filter(|v| v.len() >= 6)
            .cloned()
            .collect();
        SecretRedactor::new(literals)
    }
}

#[derive(Clone)]
pub struct SecretRedactor {
    literals: Vec<String>,
}

impl std::fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("literals_count", &self.literals.len())
            .finish()
    }
}

impl Drop for SecretRedactor {
    fn drop(&mut self) {
        for lit in &mut self.literals {
            zeroize_string(lit);
        }
        self.literals.clear();
    }
}

impl SecretRedactor {
    pub fn new(literals: Vec<String>) -> Self {
        let mut literals: Vec<String> = literals.into_iter().filter(|l| l.len() >= 6).collect();
        // Sort longest-first so shorter substring secrets never break longer matches.
        literals.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        literals.dedup();
        Self { literals }
    }

    pub fn default_patterns() -> Self {
        Self {
            literals: Vec::new(),
        }
    }

    /// Register an additional secret literal for scrubbing (MOD-50 section 5). Used to
    /// register resolved router API keys (e.g. Gemini env fallbacks) immediately on
    /// resolution, before any request is built, so no error or debug trace can leak them.
    pub fn add_literal(&mut self, literal: &str) {
        if literal.len() < 6 {
            return;
        }
        let lit = literal.to_string();
        if self.literals.iter().any(|l| l == &lit) {
            return;
        }
        self.literals.push(lit);
        // Re-sort longest-first so shorter substring secrets never break longer matches.
        self.literals
            .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    }

    pub fn scrub(&self, text: &str) -> String {
        self.scrub_cow(text).into_owned()
    }

    /// Zero-allocation fast path when neither vault literals nor built-in secret patterns match.
    pub fn scrub_cow<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let mut cur: Cow<'a, str> = Cow::Borrowed(text);
        for lit in &self.literals {
            if cur.contains(lit.as_str()) {
                cur = Cow::Owned(cur.replace(lit.as_str(), "[REDACTED]"));
            }
        }
        match scrub_builtin_patterns(&cur) {
            Cow::Borrowed(_) => cur,
            Cow::Owned(s) => Cow::Owned(s),
        }
    }
}

/// Match `-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----` up to its matching `END` marker
/// (or up to a bounded window if truncated mid-stream/log so partial private keys never leak).
/// Bounded scan window prevents O(N^2) DoS on adversarial inputs.
fn match_pem_private_key(s: &str, pos: usize) -> Option<usize> {
    const MAX_PEM_HEADER_LABEL: usize = 64;
    const MAX_PEM_SCAN_BYTES: usize = 16_384;

    let rest = s.get(pos..)?.strip_prefix("-----BEGIN ")?;
    let header_window =
        &rest[..rest.floor_char_boundary(rest.len().min(MAX_PEM_HEADER_LABEL + 24))];
    let (pk_idx, pk_suffix_len) = if let Some(idx) = header_window.find("PRIVATE KEY-----") {
        (idx, "PRIVATE KEY-----".len())
    } else {
        let idx = header_window.find("PRIVATE KEY BLOCK-----")?;
        (idx, "PRIVATE KEY BLOCK-----".len())
    };
    if !header_window[..pk_idx]
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
    {
        return None;
    }
    let header_len = "-----BEGIN ".len() + pk_idx + pk_suffix_len;
    let after_header_full = &rest[pk_idx + pk_suffix_len..];
    let scan_limit =
        after_header_full.floor_char_boundary(after_header_full.len().min(MAX_PEM_SCAN_BYTES));
    let after_header = &after_header_full[..scan_limit];

    // Non-greedy scan within bounded window for the earliest valid `-----END ...PRIVATE KEY...-----`
    let mut search_offset = 0;
    while let Some(rel) = after_header[search_offset..].find("-----END ") {
        let end_start = search_offset + rel;
        let tail = &after_header[end_start + "-----END ".len()..];
        let end_win = &tail[..tail.floor_char_boundary(tail.len().min(MAX_PEM_HEADER_LABEL + 24))];
        let found_end = end_win
            .find("PRIVATE KEY-----")
            .map(|idx| (idx, "PRIVATE KEY-----".len()))
            .or_else(|| {
                end_win
                    .find("PRIVATE KEY BLOCK-----")
                    .map(|idx| (idx, "PRIVATE KEY BLOCK-----".len()))
            });
        if let Some((end_pk, end_sfx_len)) = found_end {
            if end_win[..end_pk]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
            {
                let total = header_len + end_start + "-----END ".len() + end_pk + end_sfx_len;
                return Some(pos + total);
            }
        }
        search_offset = end_start + "-----END ".len();
    }
    // Truncated PEM private key (e.g. clipped in 500-char audit preview or 12 KB shell cap):
    // redact through the base64/PEM body lines rather than leaking key material.
    let mut body_end = 0usize;
    let mut saw_body_line = false;
    for line in after_header.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if saw_body_line {
                break;
            }
            body_end += line.len();
            continue;
        }
        let is_pem_body = trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b':' | b' ')
        });
        if is_pem_body && trimmed.len() >= 16 {
            saw_body_line = true;
            body_end += line.len();
        } else {
            break;
        }
    }
    if saw_body_line {
        Some(pos + header_len + body_end)
    } else {
        None
    }
}

fn is_word_boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0 || !bytes[i - 1].is_ascii_alphanumeric()
}

fn looks_like_basic_b64_token(tok: &[u8]) -> bool {
    if tok.len() < 8 {
        return false;
    }
    if let Ok(decoded) = B64.decode(tok) {
        if decoded.contains(&b':')
            && decoded
                .iter()
                .all(|&b| b == b'\t' || (0x20..=0x7e).contains(&b))
        {
            return true;
        }
    }
    if tok.len() >= 12 {
        let has_b64_punct = tok.iter().any(|&b| matches!(b, b'=' | b'+' | b'/'));
        let has_upper = tok.iter().any(|b| b.is_ascii_uppercase());
        let has_lower = tok.iter().any(|b| b.is_ascii_lowercase());
        let has_digit = tok.iter().any(|b| b.is_ascii_digit());
        if has_b64_punct || (has_upper && has_lower && has_digit) {
            return true;
        }
    }
    false
}

/// Match `user:pass` immediately after `<scheme>://` up to the `@` before the host.
fn match_url_credentials_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i < 4 || &bytes[i - 3..i] != b"://" || !bytes[i - 4].is_ascii_alphanumeric() {
        return None;
    }
    let max_j = bytes.len().min(i + 512);
    let mut j = i;
    let mut last_at: Option<usize> = None;
    while j < max_j {
        let b = bytes[j];
        if b.is_ascii_whitespace() || matches!(b, b'/' | b'?' | b'#' | b'<' | b'>' | b',') {
            break;
        }
        if b == b'@' {
            last_at = Some(j);
        }
        j += 1;
    }
    let at_pos = last_at?;
    let userinfo = &bytes[i..at_pos];
    let colon = userinfo.iter().position(|&b| b == b':')?;
    // Require a non-empty password after ':'
    if colon + 1 < userinfo.len() {
        Some(at_pos)
    } else {
        None
    }
}

/// Single-pass zero-regex scanner for built-in secret token patterns:
/// - `sk-[A-Za-z0-9_\-]{16,}`
/// - `gh[pousr]_[A-Za-z0-9_]{20,}` and `github_pat_[A-Za-z0-9_]{20,}`
/// - `xox[baprs]-[A-Za-z0-9\-]{10,}`
/// - `(AKIA|ASIA)[A-Z0-9]{16,}`
/// - `AIza[A-Za-z0-9_\-]{20,}`
/// - `(?i)bearer\s+[A-Za-z0-9._\-+/=]{16,}`
/// - `(?i)basic\s+<base64-creds>`
/// - `<scheme>://user:pass@host` (scrubs `user:pass`)
/// - `-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----`
fn match_pattern_at(s: &str, bytes: &[u8], i: usize) -> Option<usize> {
    if let Some(end) = match_url_credentials_at(bytes, i) {
        return Some(end);
    }

    match bytes[i] {
        b's' if bytes[i..].starts_with(b"sk-") => {
            let mut j = i + 3;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            if j - (i + 3) >= 16 {
                Some(j)
            } else {
                None
            }
        }
        b'g' if bytes[i..].starts_with(b"github_pat_") => {
            let start = i + "github_pat_".len();
            let mut j = start;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j - start >= 20 {
                Some(j)
            } else {
                None
            }
        }
        b'g' if bytes.len() >= i + 4
            && bytes[i + 1] == b'h'
            && matches!(bytes[i + 2], b'p' | b'o' | b'u' | b's' | b'r')
            && bytes[i + 3] == b'_' =>
        {
            let mut j = i + 4;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j - (i + 4) >= 20 {
                Some(j)
            } else {
                None
            }
        }
        b'x' if bytes.len() >= i + 5
            && bytes[i..].starts_with(b"xox")
            && matches!(bytes[i + 3], b'b' | b'a' | b'p' | b'r' | b's')
            && bytes[i + 4] == b'-' =>
        {
            let mut j = i + 5;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
                j += 1;
            }
            if j - (i + 5) >= 10 {
                Some(j)
            } else {
                None
            }
        }
        b'A' if is_word_boundary_before(bytes, i)
            && (bytes[i..].starts_with(b"AKIA") || bytes[i..].starts_with(b"ASIA")) =>
        {
            let mut j = i + 4;
            while j < bytes.len() && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit()) {
                j += 1;
            }
            if j - (i + 4) >= 16 {
                Some(j)
            } else {
                None
            }
        }
        b'A' if is_word_boundary_before(bytes, i) && bytes[i..].starts_with(b"AIza") => {
            let mut j = i + 4;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            if j - (i + 4) >= 20 {
                Some(j)
            } else {
                None
            }
        }
        b'B' | b'b'
            if is_word_boundary_before(bytes, i)
                && bytes.len() >= i + 6
                && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer") =>
        {
            let after = s.get(i + 6..)?;
            let mut ws_len = 0usize;
            for ch in after.chars() {
                if ch.is_whitespace() {
                    ws_len += ch.len_utf8();
                } else {
                    break;
                }
            }
            if ws_len == 0 {
                return None;
            }
            let tok_start = i + 6 + ws_len;
            let mut j = tok_start;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric()
                    || matches!(bytes[j], b'.' | b'_' | b'-' | b'+' | b'/' | b'='))
            {
                j += 1;
            }
            if j - tok_start >= 16 {
                Some(j)
            } else {
                None
            }
        }
        b'B' | b'b'
            if is_word_boundary_before(bytes, i)
                && bytes.len() >= i + 5
                && bytes[i..i + 5].eq_ignore_ascii_case(b"basic") =>
        {
            let after = s.get(i + 5..)?;
            let mut ws_len = 0usize;
            for ch in after.chars() {
                if ch.is_whitespace() {
                    ws_len += ch.len_utf8();
                } else {
                    break;
                }
            }
            if ws_len == 0 {
                return None;
            }
            let tok_start = i + 5 + ws_len;
            let mut j = tok_start;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric()
                    || matches!(bytes[j], b'+' | b'/' | b'=' | b'_' | b'-'))
            {
                j += 1;
            }
            if looks_like_basic_b64_token(&bytes[tok_start..j]) {
                Some(j)
            } else {
                None
            }
        }
        b'-' if bytes[i..].starts_with(b"-----BEGIN ") => match_pem_private_key(s, i),
        _ => None,
    }
}

fn scrub_builtin_patterns(s: &str) -> Cow<'_, str> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut last_copy = 0;
    let mut out: Option<String> = None;

    while i < len {
        if let Some(end) = match_pattern_at(s, bytes, i) {
            let buf = out.get_or_insert_with(|| String::with_capacity(len));
            buf.push_str(&s[last_copy..i]);
            buf.push_str("[REDACTED]");
            last_copy = end;
            i = end;
        } else {
            i += 1;
        }
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&s[last_copy..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyfile_auto_vault_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut v = SecretVault::open_or_create_auto(dir.path(), None).unwrap();
            v.set("app", "token", "supersecretvalue").unwrap();
        }
        let v = SecretVault::open_or_create_auto(dir.path(), None).unwrap();
        assert_eq!(v.get_unscoped("app", "token"), Some("supersecretvalue"));
        assert!(dir.path().join("master.key").exists());
    }

    #[test]
    fn passphrase_vault_and_wrong_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("vault.enc");
        {
            let mut v = SecretVault::open_or_create_with_passphrase(&p, "correct horse").unwrap();
            v.set("db", "password", "hunter2-secret").unwrap();
        }
        let v = SecretVault::open_or_create_with_passphrase(&p, "correct horse").unwrap();
        assert_eq!(v.get_unscoped("db", "password"), Some("hunter2-secret"));
        let err = SecretVault::open_or_create_with_passphrase(&p, "wrong").unwrap_err();
        assert!(matches!(err, SecretError::BadPassphrase));
    }

    #[test]
    fn scope_denial() {
        let mut v = SecretVault::in_memory();
        v.entries
            .insert("net/key".to_string(), "abc123secret".to_string());
        let allowed = vec!["net".to_string()];
        assert!(v.resolve_handle("secret://net/key", &allowed).is_ok());
        let err = v
            .resolve_handle("secret://other/key", &allowed)
            .unwrap_err();
        assert!(matches!(err, SecretError::ScopeDenied(_)));
    }

    #[test]
    fn resolve_env_map_works() {
        let mut v = SecretVault::in_memory();
        v.entries
            .insert("app/a".to_string(), "value-a-123".to_string());
        v.entries
            .insert("app/b".to_string(), "value-b-123".to_string());
        let mut refs = BTreeMap::new();
        refs.insert("A".to_string(), "secret://app/a".to_string());
        refs.insert("B".to_string(), "secret://app/b".to_string());
        let allowed = vec!["app".to_string()];
        let map = v.resolve_env_map(&refs, &allowed).unwrap();
        assert_eq!(map.get("A").unwrap(), "value-a-123");
        assert_eq!(map.get("B").unwrap(), "value-b-123");
    }

    #[test]
    fn add_literal_registers_resolved_key_for_scrubbing() {
        // MOD-50 section 5: env-resolved router keys must be scrubbable via add_literal.
        let mut r = SecretRedactor::default_patterns();
        r.add_literal("AIzaSy-TEST-gemini-key-1234567890");
        let out = r.scrub("leaked AIzaSy-TEST-gemini-key-1234567890 in error trace");
        assert!(!out.contains("AIzaSy-TEST-gemini-key-1234567890"));
        assert!(out.contains("[REDACTED]"));
        // Short values (<6 chars) are ignored.
        let mut r2 = SecretRedactor::default_patterns();
        r2.add_literal("abc");
        assert!(
            !r2.scrub("abc stays").contains("[REDACTED]") || r2.scrub("abc stays") == "abc stays"
        );
    }

    #[test]
    fn redactor_scrubs_literals_and_patterns() {
        let mut v = SecretVault::in_memory();
        v.entries
            .insert("app/k".to_string(), "my-unique-value-123".to_string());
        let r = v.redactor();
        let out = r.scrub("token is my-unique-value-123 and key sk-ABCDEFGHIJKLMNOPQRSTUVWX");
        assert!(!out.contains("my-unique-value-123"));
        assert!(!out.contains("sk-ABCDEFGHIJKLMNOPQRSTUVWX"));
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn redactor_scrubs_all_builtin_patterns_and_utf8() {
        let r = SecretRedactor::default_patterns();
        // Clean UTF-8 text returns Borrowed (zero allocation)
        let clean = "hello ⚡ world — no secrets here (sk-short)";
        assert!(matches!(r.scrub_cow(clean), Cow::Borrowed(_)));

        let ghp = "ghp_1234567890abcdefghij";
        let xox = "xoxb-1234567890-abcdef";
        let bearer = "Bearer   eyJhbGciOiJIUzI1NiJ9.payload";
        let pem =
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----";
        let combined = format!("⚡ {ghp} | {xox} | {bearer} | {pem} | tail");
        let out = r.scrub(&combined);
        assert!(!out.contains(ghp));
        assert!(!out.contains(xox));
        assert!(!out.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!out.contains("MIIEpAIBAAKCAQEA"));
        assert_eq!(
            out,
            "⚡ [REDACTED] | [REDACTED] | [REDACTED] | [REDACTED] | tail"
        );
    }

    #[test]
    fn corrupt_vault_nonce_returns_err_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let vault_path = dir.path().join("vault.enc");
        {
            let mut v = SecretVault::open_or_create_with_passphrase(&vault_path, "pw").unwrap();
            v.set("app", "k", "secret123").unwrap();
        }
        // Corrupt nonce_b64 to a 4-byte nonce instead of 24 bytes
        let raw = std::fs::read_to_string(&vault_path).unwrap();
        let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        val["nonce_b64"] = serde_json::Value::String(B64.encode([1u8, 2, 3, 4]));
        std::fs::write(&vault_path, serde_json::to_string_pretty(&val).unwrap()).unwrap();

        let err = SecretVault::open_or_create_with_passphrase(&vault_path, "pw").unwrap_err();
        assert!(
            err.to_string().contains("nonce"),
            "expected nonce error, got: {}",
            err
        );

        // Also verify auto/keyfile vault path rejects bad nonce without panicking
        let auto_dir = tempfile::tempdir().unwrap();
        {
            let mut v = SecretVault::open_or_create_auto(auto_dir.path(), None).unwrap();
            v.set("app", "k", "secret123").unwrap();
        }
        let auto_vault = auto_dir.path().join("vault.enc");
        let raw2 = std::fs::read_to_string(&auto_vault).unwrap();
        let mut val2: serde_json::Value = serde_json::from_str(&raw2).unwrap();
        val2["nonce_b64"] = serde_json::Value::String(B64.encode([9u8; 32]));
        std::fs::write(&auto_vault, serde_json::to_string_pretty(&val2).unwrap()).unwrap();

        let err2 = SecretVault::open_or_create_auto(auto_dir.path(), None).unwrap_err();
        assert!(
            err2.to_string().contains("nonce"),
            "expected nonce error on auto vault, got: {}",
            err2
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_private_writes_with_0600_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut v = SecretVault::open_or_create_auto(dir.path(), None).unwrap();
        v.set("app", "tok", "supersecret").unwrap();

        let key_mode = std::fs::metadata(dir.path().join("master.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let vault_mode = std::fs::metadata(dir.path().join("vault.enc"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(key_mode, 0o600);
        assert_eq!(vault_mode, 0o600);
    }

    #[test]
    fn zeroize_clears_key_and_secret_buffers() {
        let mut buf = [0xAAu8; 32];
        zeroize_bytes(&mut buf);
        assert_eq!(buf, [0u8; 32]);

        let mut s = String::from("top-secret-password");
        zeroize_string(&mut s);
        assert!(s.is_empty());
    }

    #[test]
    fn redactor_scrubs_expanded_secret_patterns() {
        let r = SecretRedactor::default_patterns();

        // Case-insensitive bearer including +, /, =
        let out_bearer = r.scrub("Authorization: bearer abcDEF0123456789+/== end");
        assert_eq!(out_bearer, "Authorization: [REDACTED] end");
        let out_bearer_upper = r.scrub("BEARER AbCdEfGhIjKlMnOpQrSt+1/2=");
        assert_eq!(out_bearer_upper, "[REDACTED]");

        // Basic <b64> credentials (and ensure prose like "Basic authentication" is NOT redacted)
        let out_basic = r.scrub("Authorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
        assert_eq!(out_basic, "Authorization: [REDACTED]");
        let out_basic_short = r.scrub("header: basic dXNlcjpwYXNz");
        assert_eq!(out_basic_short, "header: [REDACTED]");
        let benign_basic = "Basic authentication and basic configuration are supported";
        assert!(matches!(r.scrub_cow(benign_basic), Cow::Borrowed(_)));

        // AWS AKIA & ASIA keys
        let aws1 = "AKIAIOSFODNN7EXAMPLE";
        let aws2 = "ASIA1234567890ABCDEF";
        let out_aws = r.scrub(&format!("aws={aws1} temp={aws2}"));
        assert_eq!(out_aws, "aws=[REDACTED] temp=[REDACTED]");

        // GitHub tokens (github_pat_, gho_, ghu_, ghs_, ghr_)
        let gh_pat = "github_pat_11ABCDEFG0123456789_abcdefghijklmnop";
        let gho = "gho_1234567890abcdefghij";
        let ghu = "ghu_1234567890abcdefghij";
        let ghs = "ghs_1234567890abcdefghij";
        let ghr = "ghr_1234567890abcdefghij";
        let out_gh = r.scrub(&format!("{gh_pat} {gho} {ghu} {ghs} {ghr}"));
        assert_eq!(
            out_gh,
            "[REDACTED] [REDACTED] [REDACTED] [REDACTED] [REDACTED]"
        );

        // Google API key AIza
        let gkey = "AIzaFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE123";
        assert_eq!(r.scrub(&format!("key={gkey}")), "key=[REDACTED]");

        // URL credentials
        assert_eq!(
            r.scrub("curl https://alice:s3cr3tPass@api.example.com/v1"),
            "curl https://[REDACTED]@api.example.com/v1"
        );
        assert_eq!(
            r.scrub("db=postgres://admin:p@ssw0rd@db.internal:5432/app"),
            "db=postgres://[REDACTED]@db.internal:5432/app"
        );
        assert_eq!(
            r.scrub("cache=redis://:mysecretpw@127.0.0.1:6379/0"),
            "cache=redis://[REDACTED]@127.0.0.1:6379/0"
        );
        // Benign URLs without credentials must NOT be redacted
        let benign_url = "https://example.com:8080/users/alice@example.com";
        assert!(matches!(r.scrub_cow(benign_url), Cow::Borrowed(_)));
    }

    #[test]
    fn redactor_debug_does_not_leak_and_handles_overlaps_and_truncated_pem() {
        let r = SecretRedactor::new(vec![
            "secret123".to_string(),
            "secret123_super_long_tail".to_string(),
        ]);
        let dbg = format!("{:?}", r);
        assert!(!dbg.contains("secret123"), "Debug leaked secret: {dbg}");
        assert!(dbg.contains("literals_count: 2"));

        // Longest literal must match first so tail is not leaked
        let scrubbed = r.scrub("val=secret123_super_long_tail");
        assert_eq!(scrubbed, "val=[REDACTED]");

        // Truncated PEM private key (no END marker) must still redact key body
        let trunc_pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA1234567890abcdef\nXYZ9876543210abcdefghijklmnop";
        let out_pem = r.scrub(trunc_pem);
        assert!(
            !out_pem.contains("MIIEpAIBAAKCAQEA"),
            "truncated PEM leaked: {out_pem}"
        );

        // URL password containing ) must still be redacted
        assert_eq!(
            r.scrub("postgres://admin:p)ssword@db.host:5432/app"),
            "postgres://[REDACTED]@db.host:5432/app"
        );
    }

    #[test]
    fn vault_v2_aad_detects_envelope_tampering_and_persists_kdf_params() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("vault.enc");
        {
            let mut v =
                SecretVault::open_or_create_with_passphrase(&p, "strong-passphrase").unwrap();
            v.set("app", "k", "secret-val").unwrap();
        }
        let raw = std::fs::read_to_string(&p).unwrap();
        let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["version"], 2);
        assert!(val["kdf_params"]["m_kib"].as_u64().unwrap() >= 65536);

        // Tampering with version metadata must fail AEAD authentication
        val["kdf_params"]["t_cost"] = serde_json::json!(2);
        std::fs::write(&p, serde_json::to_string_pretty(&val).unwrap()).unwrap();
        assert!(SecretVault::open_or_create_with_passphrase(&p, "strong-passphrase").is_err());
    }
}
