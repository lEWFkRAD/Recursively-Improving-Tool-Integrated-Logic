//! Typed error classification for LLM transport and provider HTTP responses.

use thiserror::Error;

/// Structured errors returned by LLM providers and transport layers.
#[derive(Debug, Error)]
pub enum LlmError {
    /// Provider rejected the request because the prompt/history exceeded context window limits.
    #[error("{provider} returned HTTP {status} (context overflow): {body}")]
    ContextOverflow {
        provider: String,
        status: u16,
        body: String,
    },

    /// Provider did not respond with headers within the allowed timeout.
    #[error("{provider} timed out waiting {secs}s for response headers")]
    Timeout { provider: String, secs: u64 },

    /// Provider SSE stream stalled without delivering any `data:` payload frames
    /// (including streams that only emit comment keepalives such as `: OPENROUTER PROCESSING`).
    #[error("{provider} SSE stream stalled for {secs}s with no data payload")]
    StreamStalled { provider: String, secs: u64 },

    /// Required API credentials or proxy configuration are missing for the selected route.
    #[error("{detail}")]
    MissingCredentials { provider: String, detail: String },

    /// Provider returned a non-2xx HTTP status (other than context overflow).
    #[error("{provider} returned HTTP {status}{}", if .body.is_empty() { String::new() } else { format!(": {}", .body) })]
    HttpStatus {
        provider: String,
        status: u16,
        body: String,
    },

    /// Low-level HTTP/network transport error.
    #[error("{provider} request failed: {message}")]
    Transport { provider: String, message: String },

    /// Request was cancelled before completion.
    #[error("LLM request cancelled")]
    Cancelled,
}

impl LlmError {
    /// Classify a non-success HTTP status + body snippet into a typed [`LlmError`].
    pub fn classify_http_status(
        provider: impl Into<String>,
        status: u16,
        body: impl Into<String>,
    ) -> Self {
        let provider = provider.into();
        let body = body.into();
        if is_context_overflow_text(&body) {
            Self::ContextOverflow {
                provider,
                status,
                body,
            }
        } else {
            Self::HttpStatus {
                provider,
                status,
                body,
            }
        }
    }

    pub fn is_context_overflow(&self) -> bool {
        matches!(self, Self::ContextOverflow { .. })
    }

    /// True when the error represents a transient network/upstream stall or gateway failure
    /// that is safe to retry automatically with backoff.
    pub fn is_retryable_transient(&self) -> bool {
        match self {
            Self::Timeout { .. } | Self::StreamStalled { .. } | Self::Transport { .. } => true,
            Self::HttpStatus { status, .. } => {
                matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 520 | 522 | 524 | 529)
            }
            Self::ContextOverflow { .. } | Self::MissingCredentials { .. } | Self::Cancelled => {
                false
            }
        }
    }
}

/// Check whether an [`anyhow::Error`] is a transient transport/stall/gateway error that
/// can be retried automatically.
pub fn is_retryable_transient_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<LlmError>()
        .is_some_and(LlmError::is_retryable_transient)
}

/// Detect provider context-window overflow messages from HTTP error bodies.
pub fn is_context_overflow_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("max_context_tokens")
        || lower.contains("context_length")
        || lower.contains("context length")
        || lower.contains("prompt length")
        || lower.contains("prompt is too long")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("exceeds the maximum number of tokens")
        || lower.contains("token count exceeds")
        || lower.contains("exceeds the context window")
        || lower.contains("reduce the length of the messages")
        // Barbatos / Qwen4SlotStateGpu wording:
        // "context overflow in prefill: pos=327220 + rows=512 > max_ctx=327680"
        || lower.contains("context overflow")
        || lower.contains("max_ctx")
        || lower.contains("overflow in prefill")
}

/// Check whether an [`anyhow::Error`] represents a context-window overflow.
///
/// Prefers the typed [`LlmError::ContextOverflow`] variant and falls back to
/// inspecting wrapped error messages if a transport returned an untyped error.
pub fn is_context_overflow_error(err: &anyhow::Error) -> bool {
    if let Some(llm_err) = err.downcast_ref::<LlmError>() {
        return llm_err.is_context_overflow();
    }
    is_context_overflow_text(&err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_http_status_identifies_context_overflow_variants() {
        let e1 = LlmError::classify_http_status(
            "basalt",
            400,
            "context overflow in prefill: pos=327220 + rows=512 > max_ctx=327680",
        );
        assert!(matches!(e1, LlmError::ContextOverflow { status: 400, .. }));
        assert!(is_context_overflow_error(&anyhow::Error::new(e1)));

        let e2 = LlmError::classify_http_status(
            "openrouter",
            400,
            "This model's maximum context length is 128000 tokens",
        );
        assert!(matches!(e2, LlmError::ContextOverflow { .. }));

        let e3 = LlmError::classify_http_status("gemini", 429, "Resource has been exhausted");
        assert!(matches!(e3, LlmError::HttpStatus { status: 429, .. }));
        assert!(!is_context_overflow_error(&anyhow::Error::new(e3)));
    }

    #[test]
    fn transient_retry_classification_covers_stalls_timeouts_and_5xx() {
        assert!(is_retryable_transient_error(&anyhow::Error::new(
            LlmError::StreamStalled {
                provider: "nous".into(),
                secs: 90,
            }
        )));
        assert!(is_retryable_transient_error(&anyhow::Error::new(
            LlmError::Timeout {
                provider: "nous portal/api".into(),
                secs: 90,
            }
        )));
        assert!(is_retryable_transient_error(&anyhow::Error::new(
            LlmError::Transport {
                provider: "nous portal/api".into(),
                message: "connection reset".into(),
            }
        )));
        for code in [408, 429, 500, 502, 503, 504, 520, 522, 524, 529] {
            let e = LlmError::classify_http_status("nous", code, "temporary");
            assert!(
                is_retryable_transient_error(&anyhow::Error::new(e)),
                "HTTP {code} should be retryable"
            );
        }
        for phrase in [
            "prompt is too long: 210000 tokens > 200000 maximum",
            "The input token count exceeds the maximum number of tokens allowed",
            "This request exceeds the context window for this model",
            "Please reduce the length of the messages",
        ] {
            let e = LlmError::classify_http_status("cloud", 400, phrase);
            assert!(
                is_context_overflow_error(&anyhow::Error::new(e)),
                "expected context overflow for: {phrase}"
            );
        }
        for code in [400, 401, 403, 404, 422] {
            let e = LlmError::classify_http_status("nous", code, "bad request");
            assert!(
                !is_retryable_transient_error(&anyhow::Error::new(e)),
                "HTTP {code} must not be retried"
            );
        }
    }
}
