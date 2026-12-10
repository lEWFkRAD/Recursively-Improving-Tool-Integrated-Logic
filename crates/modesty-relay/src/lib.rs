//! Zero-knowledge HTTP/SSE mailbox relay for Modesty peer-to-peer messaging
//! (see `docs/peer-messaging-spec.md`, section 5).

pub mod store;
mod updates;

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures_util::stream;
use modesty_peer::{
    decode_compressed_pubkey_bytes, derive_peer_id, verify_relay_auth, OuterEnvelope,
    ENVELOPE_VERSION, MAX_ENVELOPE_BYTES, MAX_TTL_SECS,
};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, Notify};

pub use store::{EnqueueOutcome, RelayStore, StoredEnvelope};

const CHALLENGE_TTL_SECS: u64 = 60;
const SESSION_TTL_SECS: u64 = 3600;
const MAX_PENDING_CHALLENGES: usize = 10_000;
const MAX_PENDING_CHALLENGES_PER_PEER: usize = 5;
const MAX_ACTIVE_SESSIONS: usize = 50_000;
const MAX_ACTIVE_SESSIONS_PER_PEER: usize = 8;
const MAX_RATE_LIMITER_KEYS: usize = 100_000;
const MAX_ACK_BATCH: usize = 1_000;
const SSE_BATCH_SIZE: usize = 256;
const SSE_KEEPALIVE_SECS: u64 = 25;
const SWEEP_INTERVAL_SECS: u64 = 60;
const RATE_WINDOW_SECS: u64 = 60;
const SMALL_JSON_BODY_LIMIT: usize = 64 * 1024;

/// Configuration for the `modesty-relay` HTTP/SSE server.
#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub bind_addr: SocketAddr,
    pub db_path: PathBuf,
    pub public_host: String,
    pub max_envelope_bytes: usize,
    pub max_ttl_secs: u64,
    pub max_msgs_per_mailbox: usize,
    pub max_bytes_per_mailbox: usize,
    pub rate_limit_per_min: u32,
    pub auth_rate_limit_per_min: u32,
    pub mailbox_rate_limit_per_min: u32,
    pub trusted_proxies: HashSet<IpAddr>,
    pub allowed_peers: Option<HashSet<String>>,
    pub updates_dir: Option<PathBuf>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8795),
            db_path: PathBuf::from("./relay.db"),
            public_host: "localhost".to_string(),
            max_envelope_bytes: MAX_ENVELOPE_BYTES,
            max_ttl_secs: u64::from(MAX_TTL_SECS),
            max_msgs_per_mailbox: 500,
            max_bytes_per_mailbox: 32 * 1024 * 1024,
            rate_limit_per_min: 30,
            auth_rate_limit_per_min: 20,
            mailbox_rate_limit_per_min: 120,
            trusted_proxies: HashSet::new(),
            allowed_peers: None,
            updates_dir: None,
        }
    }
}

#[derive(Debug, Clone)]
struct AuthChallenge {
    peer_id: String,
    ik: String,
    created_at: Instant,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
struct AuthSession {
    peer_id: String,
    token_hash: [u8; 32],
    created_at: Instant,
    expires_at: Instant,
}

/// Statistics returned by a periodic sweep pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepStats {
    pub expired_envelopes: usize,
    pub expired_challenges: usize,
    pub expired_sessions: usize,
    pub pruned_rate_keys: usize,
    pub pruned_channels: usize,
}

/// Shared runtime state for `modesty-relay`.
pub struct RelayState {
    pub config: RelayConfig,
    pub store: RelayStore,
    started_at: Instant,
    challenges: Mutex<HashMap<String, AuthChallenge>>,
    sessions: Mutex<HashMap<[u8; 32], AuthSession>>,
    rate_limiter: Mutex<HashMap<String, VecDeque<Instant>>>,
    auth_rate_limiter: Mutex<HashMap<String, VecDeque<Instant>>>,
    mailbox_rate_limiter: Mutex<HashMap<String, VecDeque<Instant>>>,
    notifiers: Mutex<HashMap<String, Arc<Notify>>>,
}

impl RelayState {
    /// Open a persistent SQLite WAL relay state using `config.db_path`.
    pub fn open(config: RelayConfig) -> Result<Self> {
        let store = RelayStore::open(&config.db_path)?;
        Ok(Self::from_store(config, store))
    }

    /// Create an in-memory relay state (useful for unit and integration tests).
    pub fn open_in_memory(config: RelayConfig) -> Result<Self> {
        let store = RelayStore::open_in_memory()?;
        Ok(Self::from_store(config, store))
    }

    fn from_store(config: RelayConfig, store: RelayStore) -> Self {
        Self {
            config,
            store,
            started_at: Instant::now(),
            challenges: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            rate_limiter: Mutex::new(HashMap::new()),
            auth_rate_limiter: Mutex::new(HashMap::new()),
            mailbox_rate_limiter: Mutex::new(HashMap::new()),
            notifiers: Mutex::new(HashMap::new()),
        }
    }

    /// Relay uptime in whole seconds.
    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    /// Returns true if `peer_id` is permitted by `allowed_peers` (or if no allowlist is configured).
    fn is_peer_allowed(&self, peer_id: &str) -> bool {
        match &self.config.allowed_peers {
            Some(set) => set.contains(peer_id),
            None => true,
        }
    }

    /// Obtain (or create) the wakeup notifier for `recipient`'s mailbox.
    fn get_or_create_notifier(&self, recipient: &str) -> Arc<Notify> {
        let mut notifiers = self.notifiers.lock().expect("notifiers mutex poisoned");
        Arc::clone(
            notifiers
                .entry(recipient.to_string())
                .or_insert_with(|| Arc::new(Notify::new())),
        )
    }

    /// Wake any live SSE streams listening on `recipient`'s mailbox.
    fn notify_mailbox(&self, recipient: &str) {
        let notifier = {
            let notifiers = self.notifiers.lock().expect("notifiers mutex poisoned");
            notifiers.get(recipient).cloned()
        };
        if let Some(notifier) = notifier {
            notifier.notify_waiters();
        }
    }

    /// Sliding-window rate limit check with bounded key map capacity.
    fn check_window_limit(
        limiter: &Mutex<HashMap<String, VecDeque<Instant>>>,
        key: &str,
        limit: u32,
    ) -> bool {
        if limit == 0 {
            return true;
        }
        let now = Instant::now();
        let cutoff = now
            .checked_sub(Duration::from_secs(RATE_WINDOW_SECS))
            .unwrap_or(now);
        let mut map = limiter.lock().expect("rate_limiter mutex poisoned");

        if !map.contains_key(key) && map.len() >= MAX_RATE_LIMITER_KEYS {
            prune_rate_map(&mut map, cutoff);
            if map.len() >= MAX_RATE_LIMITER_KEYS {
                return false;
            }
        }

        let deque = map.entry(key.to_string()).or_default();
        while let Some(&ts) = deque.front() {
            if ts <= cutoff {
                deque.pop_front();
            } else {
                break;
            }
        }
        if deque.len() >= limit as usize {
            return false;
        }
        deque.push_back(now);
        true
    }

    /// Sliding-window per-IP rate limit check for `POST /v1/envelopes`.
    fn check_rate_limit(&self, client_key: &str) -> bool {
        Self::check_window_limit(
            &self.rate_limiter,
            client_key,
            self.config.rate_limit_per_min,
        )
    }

    /// Sliding-window per-IP rate limit check for `/v1/auth/challenge` and `/v1/auth/session`.
    fn check_auth_rate_limit(&self, client_key: &str) -> bool {
        Self::check_window_limit(
            &self.auth_rate_limiter,
            client_key,
            self.config.auth_rate_limit_per_min,
        )
    }

    /// Sliding-window per-recipient mailbox rate limit check for `POST /v1/envelopes`.
    fn check_mailbox_rate_limit(&self, recipient: &str) -> bool {
        let effective_limit = if self.config.mailbox_rate_limit_per_min == 0 {
            0
        } else {
            self.config
                .mailbox_rate_limit_per_min
                .max(self.config.rate_limit_per_min.saturating_mul(4))
        };
        Self::check_window_limit(&self.mailbox_rate_limiter, recipient, effective_limit)
    }

    /// Authenticate a raw bearer token using SHA-256 + constant-time digest verification.
    /// Returns `(peer_id, expires_at)` if valid and unexpired.
    fn authenticate_token(&self, token: &str) -> Option<(String, Instant)> {
        if token.is_empty() {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("sessions mutex poisoned");
        let expired = {
            let sess = sessions.get(&digest)?;
            if sess.token_hash.ct_eq(&digest).unwrap_u8() != 1 {
                return None;
            }
            if now > sess.expires_at {
                true
            } else {
                return Some((sess.peer_id.clone(), sess.expires_at));
            }
        };
        if expired {
            sessions.remove(&digest);
        }
        None
    }

    /// Sweep expired SQLite envelopes, expired auth challenges/sessions, stale rate-limit
    /// entries, and idle recipient wakeup notifiers.
    pub fn sweep(&self) -> Result<SweepStats> {
        let now_ts = chrono::Utc::now().timestamp();
        let expired_envelopes = self.store.sweep_expired(now_ts)?;
        let now = Instant::now();

        let expired_challenges = {
            let mut map = self.challenges.lock().expect("challenges mutex poisoned");
            let before = map.len();
            map.retain(|_, c| now <= c.expires_at);
            before - map.len()
        };

        let expired_sessions = {
            let mut map = self.sessions.lock().expect("sessions mutex poisoned");
            let before = map.len();
            map.retain(|_, s| now <= s.expires_at);
            before - map.len()
        };

        let cutoff = now
            .checked_sub(Duration::from_secs(RATE_WINDOW_SECS))
            .unwrap_or(now);
        let pruned_rate_keys = {
            let mut pruned = 0usize;
            for limiter in [
                &self.rate_limiter,
                &self.auth_rate_limiter,
                &self.mailbox_rate_limiter,
            ] {
                let mut map = limiter.lock().expect("rate_limiter mutex poisoned");
                pruned += prune_rate_map(&mut map, cutoff);
            }
            pruned
        };

        let pruned_channels = {
            let mut map = self.notifiers.lock().expect("notifiers mutex poisoned");
            let before = map.len();
            map.retain(|_, notifier| Arc::strong_count(notifier) > 1);
            before - map.len()
        };

        Ok(SweepStats {
            expired_envelopes,
            expired_challenges,
            expired_sessions,
            pruned_rate_keys,
            pruned_channels,
        })
    }
}

fn prune_rate_map(map: &mut HashMap<String, VecDeque<Instant>>, cutoff: Instant) -> usize {
    let before = map.len();
    map.retain(|_, deque| {
        while let Some(&ts) = deque.front() {
            if ts <= cutoff {
                deque.pop_front();
            } else {
                break;
            }
        }
        !deque.is_empty()
    });
    before - map.len()
}

/// Spawns a background tokio task that sweeps expired envelopes, challenges, and sessions every 60s.
pub fn spawn_sweeper(state: Arc<RelayState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(SWEEP_INTERVAL_SECS));
        // Skip the immediate first tick so startup does not double-sweep.
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(err) = state.sweep() {
                tracing::warn!("modesty-relay sweep error: {err:#}");
            }
        }
    })
}

/// Build the Axum router implementing the `modesty-relay` v1 HTTP/SSE protocol.
pub fn build_router(state: Arc<RelayState>) -> Router {
    let envelope_limit = state.config.max_envelope_bytes;

    let envelope_route = Router::new()
        .route("/v1/envelopes", post(post_envelope))
        .layer(DefaultBodyLimit::max(envelope_limit));

    let control_routes = Router::new()
        .route("/v1/auth/challenge", post(post_auth_challenge))
        .route("/v1/auth/session", post(post_auth_session))
        .route("/v1/mailbox/stream", get(get_mailbox_stream))
        .route("/v1/mailbox/ack", post(post_mailbox_ack))
        .route("/healthz", get(get_healthz))
        .route("/health", get(get_healthz))
        .route("/v1/updates/manifest", get(updates::get_updates_manifest))
        .route("/v1/updates/check", get(updates::get_updates_check))
        .route(
            "/v1/updates/download/{platform}/{version}/{filename}",
            get(updates::get_updates_download),
        )
        .layer(DefaultBodyLimit::max(SMALL_JSON_BODY_LIMIT));

    Router::new()
        .merge(envelope_route)
        .merge(control_routes)
        .with_state(state)
}

// ---- Wire request / response DTOs ----

#[derive(Debug, Deserialize)]
struct AuthChallengeReq {
    peer_id: String,
    ik: String,
}

#[derive(Debug, Serialize)]
struct AuthChallengeResp {
    nonce: String,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct AuthSessionReq {
    peer_id: String,
    ik: String,
    nonce: String,
    sig: String,
}

#[derive(Debug, Serialize)]
struct AuthSessionResp {
    token: String,
    expires_in: u64,
}

#[derive(Debug, Serialize)]
struct EnqueueResp {
    ok: bool,
    msg_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    seq_id: Option<i64>,
    duplicate: bool,
}

#[derive(Debug, Deserialize)]
struct AckReq {
    msg_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
struct AckResp {
    ok: bool,
    deleted: usize,
}

#[derive(Debug, Serialize)]
struct HealthzResp {
    ok: bool,
    service: &'static str,
    version: &'static str,
    build_git_sha: &'static str,
    build_commit_at: &'static str,
    uptime_secs: u64,
}

#[derive(Debug, Serialize)]
struct ErrorResp {
    ok: bool,
    error: String,
}

fn error_response(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorResp {
            ok: false,
            error: msg.into(),
        }),
    )
        .into_response()
}

fn random_b64url_32() -> String {
    let mut bytes = [0u8; 32];
    UnwrapErr(SysRng).fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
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

fn extract_client_ip(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: &HeaderMap,
    trusted_proxies: &HashSet<IpAddr>,
) -> String {
    let peer_ip = addr.ip();
    if !trusted_proxies.contains(&peer_ip) {
        return peer_ip.to_string();
    }

    if let Some(cf_ip) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(parsed) = cf_ip.parse::<IpAddr>() {
            return parsed.to_string();
        }
    }

    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        for raw in xff.rsplit(',') {
            let trimmed = raw.trim();
            if let Ok(parsed) = trimmed.parse::<IpAddr>() {
                if !trusted_proxies.contains(&parsed) {
                    return parsed.to_string();
                }
            }
        }
    }

    peer_ip.to_string()
}

// ---- Handlers ----

async fn post_auth_challenge(
    State(state): State<Arc<RelayState>>,
    connect_info: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<AuthChallengeReq>,
) -> Response {
    let client_ip = extract_client_ip(connect_info, &headers, &state.config.trusted_proxies);
    if !state.check_auth_rate_limit(&client_ip) {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "auth rate limit exceeded");
    }

    let pk_bytes = match decode_compressed_pubkey_bytes(&req.ik) {
        Ok(b) => b,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, format!("invalid ik: {e}")),
    };
    let expected_peer_id = derive_peer_id(&pk_bytes);
    if expected_peer_id
        .as_bytes()
        .ct_eq(req.peer_id.as_bytes())
        .unwrap_u8()
        != 1
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "peer_id does not match identity public key",
        );
    }

    if !state.is_peer_allowed(&req.peer_id) {
        return error_response(
            StatusCode::FORBIDDEN,
            "peer_id is not allowed on this relay",
        );
    }

    let nonce = random_b64url_32();
    let now = Instant::now();
    let expires_at = now + Duration::from_secs(CHALLENGE_TTL_SECS);

    {
        let mut challenges = state.challenges.lock().expect("challenges mutex poisoned");
        if challenges.len() >= MAX_PENDING_CHALLENGES {
            challenges.retain(|_, c| now <= c.expires_at);
        }
        // Evict expired or excess pending challenges for this peer_id (max 5 pending per peer).
        let mut peer_challenges: Vec<(String, Instant)> = challenges
            .iter()
            .filter(|(_, c)| c.peer_id == req.peer_id)
            .map(|(k, c)| (k.clone(), c.created_at))
            .collect();
        // First drop expired ones for this peer.
        let mut active_peer_challenges = Vec::with_capacity(peer_challenges.len());
        for (k, created_at) in peer_challenges.drain(..) {
            if challenges.get(&k).is_some_and(|c| now > c.expires_at) {
                challenges.remove(&k);
            } else {
                active_peer_challenges.push((k, created_at));
            }
        }
        if active_peer_challenges.len() >= MAX_PENDING_CHALLENGES_PER_PEER {
            active_peer_challenges.sort_by_key(|(_, created_at)| *created_at);
            let to_evict = active_peer_challenges.len() + 1 - MAX_PENDING_CHALLENGES_PER_PEER;
            for (old_nonce, _) in active_peer_challenges.into_iter().take(to_evict) {
                challenges.remove(&old_nonce);
            }
        }
        if challenges.len() >= MAX_PENDING_CHALLENGES {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too many pending auth challenges",
            );
        }
        challenges.insert(
            nonce.clone(),
            AuthChallenge {
                peer_id: req.peer_id,
                ik: req.ik,
                created_at: now,
                expires_at,
            },
        );
    }

    (
        StatusCode::OK,
        Json(AuthChallengeResp {
            nonce,
            expires_in: CHALLENGE_TTL_SECS,
        }),
    )
        .into_response()
}

async fn post_auth_session(
    State(state): State<Arc<RelayState>>,
    connect_info: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<AuthSessionReq>,
) -> Response {
    let client_ip = extract_client_ip(connect_info, &headers, &state.config.trusted_proxies);
    if !state.check_auth_rate_limit(&client_ip) {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "auth rate limit exceeded");
    }

    let now = Instant::now();
    let challenge = {
        let mut challenges = state.challenges.lock().expect("challenges mutex poisoned");
        challenges.remove(&req.nonce)
    };

    let Some(challenge) = challenge else {
        return error_response(StatusCode::UNAUTHORIZED, "unknown or consumed nonce");
    };

    if now > challenge.expires_at {
        return error_response(StatusCode::UNAUTHORIZED, "challenge nonce expired");
    }

    if challenge
        .peer_id
        .as_bytes()
        .ct_eq(req.peer_id.as_bytes())
        .unwrap_u8()
        != 1
        || challenge.ik.as_bytes().ct_eq(req.ik.as_bytes()).unwrap_u8() != 1
    {
        return error_response(StatusCode::UNAUTHORIZED, "challenge identity mismatch");
    }

    if !state.is_peer_allowed(&req.peer_id) {
        return error_response(
            StatusCode::FORBIDDEN,
            "peer_id is not allowed on this relay",
        );
    }

    if let Err(e) = verify_relay_auth(
        &req.ik,
        &req.peer_id,
        &state.config.public_host,
        &req.nonce,
        &req.sig,
    ) {
        return error_response(
            StatusCode::UNAUTHORIZED,
            format!("relay auth signature invalid: {e}"),
        );
    }

    let token = random_b64url_32();
    let token_hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let expires_at = now + Duration::from_secs(SESSION_TTL_SECS);

    {
        let mut sessions = state.sessions.lock().expect("sessions mutex poisoned");
        if sessions.len() >= MAX_ACTIVE_SESSIONS {
            sessions.retain(|_, s| now <= s.expires_at);
        }
        // Enforce per-peer active session cap (max 8), evicting oldest sessions for this peer
        // so legitimate reconnects always succeed.
        let mut peer_sessions: Vec<([u8; 32], Instant)> = sessions
            .iter()
            .filter(|(_, s)| s.peer_id == req.peer_id)
            .map(|(k, s)| (*k, s.created_at))
            .collect();
        let mut active_peer_sessions = Vec::with_capacity(peer_sessions.len());
        for (k, created_at) in peer_sessions.drain(..) {
            if sessions.get(&k).is_some_and(|s| now > s.expires_at) {
                sessions.remove(&k);
            } else {
                active_peer_sessions.push((k, created_at));
            }
        }
        if active_peer_sessions.len() >= MAX_ACTIVE_SESSIONS_PER_PEER {
            active_peer_sessions.sort_by_key(|(_, created_at)| *created_at);
            let to_evict = active_peer_sessions.len() + 1 - MAX_ACTIVE_SESSIONS_PER_PEER;
            for (old_hash, _) in active_peer_sessions.into_iter().take(to_evict) {
                sessions.remove(&old_hash);
            }
        }
        if sessions.len() >= MAX_ACTIVE_SESSIONS {
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too many active relay sessions",
            );
        }
        sessions.insert(
            token_hash,
            AuthSession {
                peer_id: req.peer_id,
                token_hash,
                created_at: now,
                expires_at,
            },
        );
    }

    (
        StatusCode::OK,
        Json(AuthSessionResp {
            token,
            expires_in: SESSION_TTL_SECS,
        }),
    )
        .into_response()
}

async fn post_envelope(
    State(state): State<Arc<RelayState>>,
    connect_info: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let client_ip = extract_client_ip(connect_info, &headers, &state.config.trusted_proxies);
    if !state.check_rate_limit(&client_ip) {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
    }

    if body.len() > state.config.max_envelope_bytes {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "envelope exceeds maximum size of {} bytes",
                state.config.max_envelope_bytes
            ),
        );
    }

    let env: OuterEnvelope = match serde_json::from_slice(&body) {
        Ok(env) => env,
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("invalid envelope JSON: {e}"),
            )
        }
    };

    if env.v != ENVELOPE_VERSION {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("unsupported envelope version {}", env.v),
        );
    }

    if env.msg_id.is_empty()
        || env.to.is_empty()
        || env.from.is_empty()
        || env.eph_pk.is_empty()
        || env.nonce.is_empty()
        || env.ciphertext.is_empty()
        || env.sig.is_empty()
    {
        return error_response(StatusCode::BAD_REQUEST, "envelope missing required fields");
    }

    if let Err(e) = env.validate_basic() {
        return error_response(StatusCode::BAD_REQUEST, format!("invalid envelope: {e}"));
    }

    let ttl_secs = u64::from(env.ttl_secs);
    if ttl_secs > state.config.max_ttl_secs {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!(
                "ttl_secs {} exceeds relay maximum {}",
                ttl_secs, state.config.max_ttl_secs
            ),
        );
    }

    if !state.is_peer_allowed(&env.to) {
        return error_response(
            StatusCode::FORBIDDEN,
            "recipient mailbox is not allowed on this relay",
        );
    }

    if !state.check_mailbox_rate_limit(&env.to) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "recipient mailbox rate limit exceeded",
        );
    }

    let payload_json = match std::str::from_utf8(&body) {
        Ok(s) => s,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "envelope must be valid UTF-8"),
    };

    let now_ts = chrono::Utc::now().timestamp();
    let outcome = match state.store.enqueue_at(
        &env.to,
        &env.from,
        &env.msg_id,
        payload_json,
        ttl_secs,
        state.config.max_msgs_per_mailbox,
        state.config.max_bytes_per_mailbox,
        now_ts,
    ) {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::error!("relay enqueue error: {e:#}");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage error");
        }
    };

    match outcome {
        EnqueueOutcome::Stored { seq_id } => {
            state.notify_mailbox(&env.to);
            (
                StatusCode::ACCEPTED,
                Json(EnqueueResp {
                    ok: true,
                    msg_id: env.msg_id,
                    seq_id: Some(seq_id),
                    duplicate: false,
                }),
            )
                .into_response()
        }
        EnqueueOutcome::Duplicate => (
            StatusCode::ACCEPTED,
            Json(EnqueueResp {
                ok: true,
                msg_id: env.msg_id,
                seq_id: None,
                duplicate: true,
            }),
        )
            .into_response(),
        EnqueueOutcome::MailboxFull => error_response(
            StatusCode::INSUFFICIENT_STORAGE,
            "recipient mailbox quota exceeded",
        ),
    }
}

async fn get_mailbox_stream(State(state): State<Arc<RelayState>>, headers: HeaderMap) -> Response {
    let Some(token) = extract_bearer_token(&headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "missing bearer token");
    };
    let Some((peer_id, expires_at)) = state.authenticate_token(token) else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid or expired bearer token");
    };

    let after_seq_id = match headers.get("last-event-id") {
        Some(val) => match val.to_str().ok().and_then(|s| s.trim().parse::<i64>().ok()) {
            Some(seq) => seq,
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Last-Event-ID must be an integer seq_id",
                )
            }
        },
        None => 0,
    };

    let notifier = state.get_or_create_notifier(&peer_id);

    // Pre-flight check that SQLite is readable before committing to an HTTP 200 SSE stream.
    let initial_batch = match state
        .store
        .list_pending(&peer_id, after_seq_id, SSE_BATCH_SIZE)
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("relay list_pending error: {e:#}");
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage error");
        }
    };

    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    let task_state = Arc::clone(&state);
    let task_peer_id = peer_id;

    tokio::spawn(async move {
        let mut last_sent_seq = after_seq_id;
        let session_expiry = tokio::time::sleep_until(tokio::time::Instant::from_std(expires_at));
        tokio::pin!(session_expiry);

        // Flush an immediate SSE comment so reverse proxies (Cloudflare Tunnel, nginx)
        // deliver the HTTP 200 response headers immediately instead of buffering until
        // the first 25s keepalive tick.
        if tx
            .send(Ok(Event::default().comment("connected")))
            .await
            .is_err()
        {
            return;
        }

        // Emit the initial pre-fetched batch first, stopping cleanly if the session expires
        // or the client disconnects.
        for env in initial_batch {
            if env.seq_id <= last_sent_seq {
                continue;
            }
            last_sent_seq = env.seq_id;
            let event = Event::default()
                .id(env.seq_id.to_string())
                .event("envelope")
                .data(env.payload_json);
            tokio::select! {
                biased;
                () = &mut session_expiry => return,
                send_res = tx.send(Ok(event)) => {
                    if send_res.is_err() {
                        return;
                    }
                }
            }
        }

        loop {
            // Register the wakeup future BEFORE querying SQLite so any envelope committed
            // concurrently with our query wakes us without missing an event.
            let notified = notifier.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            // Drain all currently committed envelopes strictly after `last_sent_seq` in
            // ascending `seq_id` order.
            loop {
                let batch = match task_state.store.list_pending(
                    &task_peer_id,
                    last_sent_seq,
                    SSE_BATCH_SIZE,
                ) {
                    Ok(rows) => rows,
                    Err(e) => {
                        tracing::error!("relay stream list_pending error: {e:#}");
                        return;
                    }
                };
                if batch.is_empty() {
                    break;
                }
                let batch_len = batch.len();
                for env in batch {
                    if env.seq_id <= last_sent_seq {
                        continue;
                    }
                    last_sent_seq = env.seq_id;
                    let event = Event::default()
                        .id(env.seq_id.to_string())
                        .event("envelope")
                        .data(env.payload_json);
                    tokio::select! {
                        biased;
                        () = &mut session_expiry => return,
                        send_res = tx.send(Ok(event)) => {
                            if send_res.is_err() {
                                return;
                            }
                        }
                    }
                }
                if batch_len < SSE_BATCH_SIZE {
                    break;
                }
            }

            // Wait for either the next mailbox wakeup, session expiration, or client disconnect.
            tokio::select! {
                biased;
                () = &mut session_expiry => return,
                () = tx.closed() => return,
                () = notified => {}
            }
        }
    });

    let event_stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });

    (
        [
            (header::CACHE_CONTROL, "no-cache, no-store"),
            (
                header::HeaderName::from_static("x-accel-buffering"),
                "no",
            ),
        ],
        Sse::new(event_stream).keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(SSE_KEEPALIVE_SECS))
                .text("keepalive"),
        ),
    )
        .into_response()
}

async fn post_mailbox_ack(
    State(state): State<Arc<RelayState>>,
    headers: HeaderMap,
    Json(req): Json<AckReq>,
) -> Response {
    let Some(token) = extract_bearer_token(&headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "missing bearer token");
    };
    let Some((peer_id, _expires_at)) = state.authenticate_token(token) else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid or expired bearer token");
    };

    if req.msg_ids.len() > MAX_ACK_BATCH {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("ack batch exceeds maximum of {MAX_ACK_BATCH} msg_ids"),
        );
    }

    match state.store.ack(&peer_id, &req.msg_ids) {
        Ok(deleted) => (StatusCode::OK, Json(AckResp { ok: true, deleted })).into_response(),
        Err(e) => {
            tracing::error!("relay ack error: {e:#}");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage error")
        }
    }
}

async fn get_healthz(State(state): State<Arc<RelayState>>) -> Response {
    (
        StatusCode::OK,
        Json(HealthzResp {
            ok: true,
            service: "modesty-relay",
            version: env!("CARGO_PKG_VERSION"),
            build_git_sha: env!("MODESTY_BUILD_GIT_SHA"),
            build_commit_at: env!("MODESTY_BUILD_COMMIT_AT"),
            uptime_secs: state.uptime_secs(),
        }),
    )
        .into_response()
}
