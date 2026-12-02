//! Turn-completion push notifications (APNs) for the native apps.
//!
//! Device tokens register through `POST /api/push/register` and persist
//! in `<data_dir>/push_tokens.json`. The APNs signing material lives
//! outside the repo: `<data_dir>/apns_key.p8` (the portal-downloaded
//! key) plus `<data_dir>/apns.json` — `{"key_id": "...", "team_id":
//! "..."}`. Without those files, sending quietly no-ops, so the gateway
//! is safe to run before the key is installed.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use tokio::sync::Mutex;

const APNS_TOPIC: &str = "com.onyxisystems.modesty";
const APNS_HOST: &str = "https://api.push.apple.com";

fn tokens_path(data_dir: &Path) -> PathBuf {
    data_dir.join("push_tokens.json")
}

/// Store a device token (deduplicated). Called by the register route.
pub fn register_token(data_dir: &Path, token: &str) {
    let token = token.trim();
    if token.is_empty() {
        return;
    }
    let mut tokens = load_tokens(data_dir);
    if !tokens.iter().any(|t| t == token) {
        tokens.push(token.to_string());
        if let Ok(text) = serde_json::to_string_pretty(&tokens) {
            let _ = std::fs::write(tokens_path(data_dir), text);
        }
    }
}

fn load_tokens(data_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(tokens_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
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

static JWT_CACHE: OnceLock<Mutex<Option<(String, u64)>>> = OnceLock::new();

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
    let client = reqwest::Client::new();
    for token in tokens {
        let url = format!("{APNS_HOST}/3/device/{token}");
        match client
            .post(&url)
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", APNS_TOPIC)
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
