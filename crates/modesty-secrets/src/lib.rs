//! Modesty secrets vault: encrypted, scope-aware secret storage.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use argon2::Argon2;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::{aead::{Aead, KeyInit}, XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use thiserror::Error;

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

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    kdf: String,
    salt_b64: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Serialize, Deserialize)]
struct VaultPayload {
    entries: BTreeMap<String, String>,
}

fn key_from_passphrase(passphrase: &str, salt: &[u8; 16]) -> Result<[u8; 32], SecretError> {
    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|e| SecretError::Other(e.to_string()))?;
    Ok(key)
}

fn encrypt_payload(key: &[u8; 32], payload: &[u8]) -> Result<([u8; 24], Vec<u8>), SecretError> {
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| SecretError::Other(e.to_string()))?;
    let mut nonce_bytes = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, payload)
        .map_err(|e| SecretError::Other(e.to_string()))?;
    Ok((nonce_bytes, ct))
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, mutable reference to a single byte owned by `bytes`.
        unsafe {
            std::ptr::write_volatile(b as *mut u8, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn zeroize_string(s: &mut String) {
    // SAFETY: Overwriting UTF-8 bytes with ASCII NUL (0x00) preserves valid UTF-8.
    let bytes = unsafe { s.as_bytes_mut() };
    zeroize_bytes(bytes);
    s.clear();
}

fn decrypt_payload(key: &[u8; 32], nonce_bytes: &[u8], ct: &[u8]) -> Result<Vec<u8>, SecretError> {
    if nonce_bytes.len() != 24 {
        return Err(SecretError::Other(format!(
            "corrupted vault nonce: expected 24 bytes, got {}",
            nonce_bytes.len()
        )));
    }
    let cipher = XChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| SecretError::Other(e.to_string()))?;
    let nonce = XNonce::from_slice(nonce_bytes);
    cipher
        .decrypt(nonce, ct)
        .map_err(|_| SecretError::BadPassphrase)
}

fn write_atomic_private(path: &Path, data: &[u8]) -> Result<(), SecretError> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("vault");

    let mut rng = rand::rngs::OsRng;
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

    if let Err(e) = file.write_all(data).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(SecretError::Io(e));
    }
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(SecretError::Io(e));
        }
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(SecretError::Io(e));
    }
    Ok(())
}

pub struct SecretVault {
    path: Option<PathBuf>,
    key: [u8; 32],
    salt: [u8; 16],
    kdf: String,
    entries: BTreeMap<String, String>,
}

impl Drop for SecretVault {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.key);
        zeroize_bytes(&mut self.salt);
        for (_, v) in self.entries.iter_mut() {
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
            entries: BTreeMap::new(),
        }
    }

    pub fn open_or_create_with_passphrase(
        path: impl AsRef<Path>,
        passphrase: &str,
    ) -> Result<Self, SecretError> {
        let path = path.as_ref().to_path_buf();
        if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            let env: Envelope = serde_json::from_str(&raw)
                .map_err(|e| SecretError::Other(e.to_string()))?;
            let salt: [u8; 16] = B64
                .decode(&env.salt_b64)
                .map_err(|e| SecretError::Other(e.to_string()))?
                .try_into()
                .map_err(|_| SecretError::Other("bad salt".into()))?;
            let key = key_from_passphrase(passphrase, &salt)?;
            let ct = B64.decode(&env.ciphertext_b64)
                .map_err(|e| SecretError::Other(e.to_string()))?;
            let nonce = B64.decode(&env.nonce_b64)
                .map_err(|e| SecretError::Other(e.to_string()))?;
            let mut plain = decrypt_payload(&key, &nonce, &ct)?;
            let parsed = serde_json::from_slice::<VaultPayload>(&plain)
                .map_err(|e| SecretError::Other(e.to_string()));
            zeroize_bytes(&mut plain);
            let payload = parsed?;
            Ok(Self { path: Some(path), key, salt, kdf: env.kdf, entries: payload.entries })
        } else {
            let mut salt = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut salt);
            let key = key_from_passphrase(passphrase, &salt)?;
            let vault = Self { path: Some(path), key, salt, kdf: "argon2id".to_string(), entries: BTreeMap::new() };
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
        let vault_path = data_dir.join("vault.enc");

        if let Some(pw) = passphrase {
            return Self::open_or_create_with_passphrase(&vault_path, pw);
        }

        let key_path = data_dir.join("master.key");
        let key: [u8; 32] = if key_path.exists() {
            let raw = std::fs::read(&key_path)?;
            raw.try_into().map_err(|_| SecretError::Other("bad master key".into()))?
        } else {
            let mut k = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut k);
            write_atomic_private(&key_path, &k)?;
            k
        };

        if vault_path.exists() {
            let raw = std::fs::read_to_string(&vault_path)?;
            let env: Envelope = serde_json::from_str(&raw)
                .map_err(|e| SecretError::Other(e.to_string()))?;
            let ct = B64.decode(&env.ciphertext_b64)
                .map_err(|e| SecretError::Other(e.to_string()))?;
            let nonce = B64.decode(&env.nonce_b64)
                .map_err(|e| SecretError::Other(e.to_string()))?;
            let mut plain = decrypt_payload(&key, &nonce, &ct)?;
            let parsed = serde_json::from_slice::<VaultPayload>(&plain)
                .map_err(|e| SecretError::Other(e.to_string()));
            zeroize_bytes(&mut plain);
            let payload = parsed?;
            let salt: [u8; 16] = B64.decode(&env.salt_b64)
                .ok()
                .and_then(|v| v.try_into().ok())
                .unwrap_or([0u8; 16]);
            Ok(Self { path: Some(vault_path), key, salt, kdf: "keyfile".to_string(), entries: payload.entries })
        } else {
            let mut salt = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut salt);
            let vault = Self { path: Some(vault_path), key, salt, kdf: "keyfile".to_string(), entries: BTreeMap::new() };
            vault.save()?;
            Ok(vault)
        }
    }

    pub fn save(&self) -> Result<(), SecretError> {
        let Some(path) = &self.path else { return Ok(()) };
        let payload = VaultPayload { entries: self.entries.clone() };
        let mut plain = serde_json::to_vec(&payload)
            .map_err(|e| SecretError::Other(e.to_string()))?;
        let enc_res = encrypt_payload(&self.key, &plain);
        zeroize_bytes(&mut plain);
        let (nonce, ct) = enc_res?;
        let env = Envelope {
            version: 1,
            kdf: self.kdf.clone(),
            salt_b64: B64.encode(self.salt),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
        };
        let raw = serde_json::to_string_pretty(&env)
            .map_err(|e| SecretError::Other(e.to_string()))?;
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
        if let Some(mut prev) = self.entries.insert(Self::key_for(scope, name), value.to_string()) {
            zeroize_string(&mut prev);
        }
        self.save()?;
        Ok(())
    }

    pub fn remove(&mut self, scope: &str, name: &str) -> Result<bool, SecretError> {
        let k = Self::key_for(scope, name);
        let existed = if let Some(mut prev) = self.entries.remove(&k) {
            zeroize_string(&mut prev);
            true
        } else {
            false
        };
        if existed {
            self.save()?;
        }
        Ok(existed)
    }

    pub fn list_handles(&self) -> Vec<String> {
        self.entries.keys().map(|k| format!("secret://{}", k)).collect()
    }

    pub fn resolve_handle(&self, handle: &str, allowed_scopes: &[String]) -> Result<String, SecretError> {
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
        self.entries.get(&key).cloned().ok_or_else(|| SecretError::NotFound(handle.to_string()))
    }

    pub fn get_unscoped(&self, scope: &str, name: &str) -> Option<&str> {
        self.entries.get(&Self::key_for(scope, name)).map(|s| s.as_str())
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
        let literals: Vec<String> = self.entries.values().filter(|v| v.len() >= 6).cloned().collect();
        SecretRedactor::new(literals)
    }
}

#[derive(Debug, Clone)]
pub struct SecretRedactor {
    literals: Vec<String>,
}

impl SecretRedactor {
    pub fn new(literals: Vec<String>) -> Self {
        let literals = literals.into_iter().filter(|l| l.len() >= 6).collect();
        Self { literals }
    }

    pub fn default_patterns() -> Self {
        Self {
            literals: Vec::new(),
        }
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

/// Match `-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----`
/// starting at byte index `pos` in `s`. Returns end byte index if matched.
fn match_pem_private_key(s: &str, pos: usize) -> Option<usize> {
    let rest = s.get(pos..)?.strip_prefix("-----BEGIN ")?;
    let pk_idx = rest.find("PRIVATE KEY-----")?;
    if !rest[..pk_idx]
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b == b' ')
    {
        return None;
    }
    let header_len = "-----BEGIN ".len() + pk_idx + "PRIVATE KEY-----".len();
    let after_header = &rest[pk_idx + "PRIVATE KEY-----".len()..];
    // Non-greedy scan for the earliest valid `-----END [A-Z ]*PRIVATE KEY-----`
    let mut search_offset = 0;
    while let Some(rel) = after_header[search_offset..].find("-----END ") {
        let end_start = search_offset + rel;
        let tail = &after_header[end_start + "-----END ".len()..];
        if let Some(end_pk) = tail.find("PRIVATE KEY-----") {
            if tail[..end_pk]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b == b' ')
            {
                let total = header_len
                    + end_start
                    + "-----END ".len()
                    + end_pk
                    + "PRIVATE KEY-----".len();
                return Some(pos + total);
            }
        }
        search_offset = end_start + "-----END ".len();
    }
    None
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
    let mut j = i;
    let mut last_at: Option<usize> = None;
    while j < bytes.len() {
        let b = bytes[j];
        if b.is_ascii_whitespace()
            || matches!(
                b,
                b'/' | b'?' | b'#' | b'<' | b'>' | b'"' | b'\'' | b'\\' | b')' | b']' | b'`'
            )
        {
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
            if j - (i + 3) >= 16 { Some(j) } else { None }
        }
        b'g' if bytes[i..].starts_with(b"github_pat_") => {
            let start = i + "github_pat_".len();
            let mut j = start;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j - start >= 20 { Some(j) } else { None }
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
            if j - (i + 4) >= 20 { Some(j) } else { None }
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
            if j - (i + 5) >= 10 { Some(j) } else { None }
        }
        b'A' if is_word_boundary_before(bytes, i)
            && (bytes[i..].starts_with(b"AKIA") || bytes[i..].starts_with(b"ASIA")) =>
        {
            let mut j = i + 4;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit())
            {
                j += 1;
            }
            if j - (i + 4) >= 16 { Some(j) } else { None }
        }
        b'A' if is_word_boundary_before(bytes, i) && bytes[i..].starts_with(b"AIza") => {
            let mut j = i + 4;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            if j - (i + 4) >= 20 { Some(j) } else { None }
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
            if j - tok_start >= 16 { Some(j) } else { None }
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

// keep anyhow referenced for API compatibility
#[allow(dead_code)]
fn _ctx(e: anyhow::Error) -> SecretError {
    SecretError::Other(e.to_string())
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
        v.entries.insert("net/key".to_string(), "abc123secret".to_string());
        let allowed = vec!["net".to_string()];
        assert!(v.resolve_handle("secret://net/key", &allowed).is_ok());
        let err = v.resolve_handle("secret://other/key", &allowed).unwrap_err();
        assert!(matches!(err, SecretError::ScopeDenied(_)));
    }

    #[test]
    fn resolve_env_map_works() {
        let mut v = SecretVault::in_memory();
        v.entries.insert("app/a".to_string(), "value-a-123".to_string());
        v.entries.insert("app/b".to_string(), "value-b-123".to_string());
        let mut refs = BTreeMap::new();
        refs.insert("A".to_string(), "secret://app/a".to_string());
        refs.insert("B".to_string(), "secret://app/b".to_string());
        let allowed = vec!["app".to_string()];
        let map = v.resolve_env_map(&refs, &allowed).unwrap();
        assert_eq!(map.get("A").unwrap(), "value-a-123");
        assert_eq!(map.get("B").unwrap(), "value-b-123");
    }

    #[test]
    fn redactor_scrubs_literals_and_patterns() {
        let mut v = SecretVault::in_memory();
        v.entries.insert("app/k".to_string(), "my-unique-value-123".to_string());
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
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----";
        let combined = format!("⚡ {ghp} | {xox} | {bearer} | {pem} | tail");
        let out = r.scrub(&combined);
        assert!(!out.contains(ghp));
        assert!(!out.contains(xox));
        assert!(!out.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!out.contains("MIIEpAIBAAKCAQEA"));
        assert_eq!(out, "⚡ [REDACTED] | [REDACTED] | [REDACTED] | [REDACTED] | tail");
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
}
