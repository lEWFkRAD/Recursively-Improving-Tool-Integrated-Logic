use thiserror::Error;

/// Unified error type for `modesty-peer`.
#[derive(Debug, Error)]
pub enum PeerError {
    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("invalid key material: {0}")]
    InvalidKey(String),

    #[error("signature verification failed")]
    InvalidSignature,

    #[error("invalid contact card: {0}")]
    InvalidCard(String),

    #[error("invalid relay URL: {0}")]
    InvalidRelayUrl(String),

    #[error("invalid envelope: {0}")]
    InvalidEnvelope(String),

    #[error("envelope recipient mismatch: expected {expected}, got {actual}")]
    RecipientMismatch { expected: String, actual: String },

    #[error("envelope sender mismatch: expected {expected}, got {actual}")]
    SenderMismatch { expected: String, actual: String },

    #[error("envelope clock skew out of bounds (sent_at={sent_at}, now={now})")]
    ClockSkew { sent_at: i64, now: i64 },

    #[error("envelope expired")]
    EnvelopeExpired,

    #[error("envelope exceeds maximum size ({size} > {max} bytes)")]
    EnvelopeTooLarge { size: usize, max: usize },

    #[error("invalid invite token: {0}")]
    InvalidInvite(String),

    #[error("invite token has expired")]
    InviteExpired,

    #[error("invite token has already been consumed")]
    InviteConsumed,

    #[error("peer contact not found: {0}")]
    ContactNotFound(String),

    #[error("peer contact is blocked: {0}")]
    ContactBlocked(String),

    #[error("sqlite store error: {0}")]
    Store(#[from] rusqlite::Error),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Convenience result alias for `modesty-peer`.
pub type Result<T> = std::result::Result<T, PeerError>;
