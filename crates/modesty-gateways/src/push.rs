//! Turn-completion push notifications (APNs) for the native apps.
//!
//! Device tokens register through `POST /api/push/register` and persist
//! in `<data_dir>/push_tokens.json`. The APNs signing material lives
//! outside the repo: `<data_dir>/apns_key.p8` (the portal-downloaded
//! key) plus `<data_dir>/apns.json` — `{"key_id": "...", "team_id":
//! "..."}`. Without those files, sending quietly no-ops, so the gateway
//! is safe to run before the key is installed.

use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use tokio::sync::Mutex;

const DEFAULT_APNS_TOPIC: &str = "com.example.modesty";
const APNS_HOST: &str = "https://api.push.apple.com";
const MAX_PUSH_TOKENS: usize = 32;

fn apns_topic() -> String {
    std::env::var("MODESTY_APNS_TOPIC")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_APNS_TOPIC.to_string())
}

static TOKENS_LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
static PUSH_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static JWT_CACHE: OnceLock<Mutex<Option<(String, u64)>>> = OnceLock::new();

fn tokens_lock() -> &'static StdMutex<()> {
    TOKENS_LOCK.get_or_init(|| StdMutex::new(()))
}

fn push_client() -> &'static reqwest::Client {
    PUSH_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

fn tokens_path(data_dir: &Path) -> PathBuf {
    data_dir.join("push_tokens.json")
}

/// Validate an APNs device token: strict 64-200 character lowercase hex string.
pub fn is_valid_apns_token(token: &str) -> bool {
    let len = token.len();
    (64..=200).contains(&len)
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Store a validated device token (deduplicated, capped at `MAX_PUSH_TOKENS`,
/// protected by a mutex, written atomically). Returns `false` if the token is invalid.
pub fn register_token(data_dir: &Path, token: &str) -> bool {
    let token = token.trim();
    if !is_valid_apns_token(token) {
        return false;
    }
    let _guard = tokens_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut tokens: Vec<String> = load_tokens_unlocked(data_dir)
        .into_iter()
        .filter(|t| is_valid_apns_token(t) && t != token)
        .collect();
    tokens.push(token.to_string());
    if tokens.len() > MAX_PUSH_TOKENS {
        let excess = tokens.len() - MAX_PUSH_TOKENS;
        tokens.drain(0..excess);
    }
    if let Ok(text) = serde_json::to_string_pretty(&tokens) {
        let _ = write_tokens_atomic(data_dir, &text);
    }
    true
}

fn write_tokens_atomic(data_dir: &Path, content: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let target = tokens_path(data_dir);
    let tmp = data_dir.join(format!("push_tokens.json.tmp.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn load_tokens_unlocked(data_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(tokens_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|t| is_valid_apns_token(t))
        .take(MAX_PUSH_TOKENS)
        .collect()
}

fn load_tokens(data_dir: &Path) -> Vec<String> {
    let _guard = tokens_lock().lock().unwrap_or_else(|e| e.into_inner());
    load_tokens_unlocked(data_dir)
}

struct ApnsConfig {
    key_id: String,
    team_id: String,
    key_pem: String,
}

fn load_config(data_dir: &Path) -> Option<ApnsConfig> {
    let text = std::fs::read_to_string(data_dir.join("apns.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let key_pem = std::fs::read_to_string(data_dir.join("apns_key.p8")).ok()?;
    Some(ApnsConfig {
        key_id: value.get("key_id")?.as_str()?.to_string(),
        team_id: value.get("team_id")?.as_str()?.to_string(),
        key_pem,
    })
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// The APNs provider JWT (ES256), cached for ~50 minutes (Apple allows
/// reuse for up to an hour).
async fn apns_jwt(cfg: &ApnsConfig) -> Option<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let cache = JWT_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock().await;
        if let Some((jwt, issued)) = guard.as_ref() {
            if now.saturating_sub(*issued) < 3000 {
                return Some(jwt.clone());
            }
        }
    }
    let header = serde_json::json!({"alg": "ES256", "kid": cfg.key_id, "typ": "JWT"});
    let claims = serde_json::json!({"iss": cfg.team_id, "iat": now});
    let signing_input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(claims.to_string().as_bytes())
    );
    let key = SigningKey::from_pkcs8_pem(&cfg.key_pem).ok()?;
    let signature: Signature = key.sign(signing_input.as_bytes());
    let jwt = format!("{}.{}", signing_input, b64url(&signature.to_bytes()));
    let mut guard = cache.lock().await;
    *guard = Some((jwt.clone(), now));
    Some(jwt)
}

/// Send a "turn finished" alert to every registered device. Best
/// effort: any failure is logged and swallowed so a push problem can
/// never disturb a turn.
pub async fn notify_turn_done(data_dir: PathBuf, session_id: String) {
    let Some(cfg) = load_config(&data_dir) else {
        return;
    };
    let tokens = load_tokens(&data_dir);
    if tokens.is_empty() {
        return;
    }
    let Some(jwt) = apns_jwt(&cfg).await else {
        tracing::warn!("push: could not build the APNs JWT");
        return;
    };
    let payload = serde_json::json!({
        "aps": {
            "alert": {"title": "Modesty", "body": "Your turn finished."},
            "sound": "default"
        },
        "session_id": session_id
    });
    let client = push_client();
    for token in tokens {
        if !is_valid_apns_token(&token) {
            continue;
        }
        let url = format!("{APNS_HOST}/3/device/{token}");
        match client
            .post(&url)
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", apns_topic())
            .header("apns-push-type", "alert")
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                tracing::warn!("push: APNs answered {status}: {body}");
            }
            Err(e) => {
                tracing::warn!("push: APNs request failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apns_token_validation_strict_lowercase_hex() {
        let valid_64 = "0123456789abcdef".repeat(4);
        assert_eq!(valid_64.len(), 64);
        assert!(is_valid_apns_token(&valid_64));

        let valid_200 = "a".repeat(200);
        assert!(is_valid_apns_token(&valid_200));

        // Too short / too long
        assert!(!is_valid_apns_token(&"a".repeat(63)));
        assert!(!is_valid_apns_token(&"a".repeat(201)));
        // Uppercase rejected
        assert!(!is_valid_apns_token(&"A".repeat(64)));
        // Non-hex / path traversal rejected
        assert!(!is_valid_apns_token(&format!("{}../evil", "a".repeat(60))));
        assert!(!is_valid_apns_token(&format!("{}g", "a".repeat(63))));
        assert!(!is_valid_apns_token(""));
    }

    #[test]
    fn register_token_rejects_invalid_and_caps_at_32() {
        let tmp = std::env::temp_dir().join(format!("modesty-push-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        assert!(!register_token(&tmp, "not-a-valid-token"));
        assert!(!register_token(&tmp, "../../etc/passwd"));
        assert!(!tokens_path(&tmp).exists());

        for i in 0..40u32 {
            let tok = format!("{:064x}", i + 1);
            assert!(register_token(&tmp, &tok));
        }
        // Re-registering an existing token deduplicates
        let tok_last = format!("{:064x}", 40u32);
        assert!(register_token(&tmp, &tok_last));

        let stored = load_tokens(&tmp);
        assert_eq!(stored.len(), MAX_PUSH_TOKENS);
        assert_eq!(stored.first().unwrap(), &format!("{:064x}", 9u32));
        assert_eq!(stored.last().unwrap(), &tok_last);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
