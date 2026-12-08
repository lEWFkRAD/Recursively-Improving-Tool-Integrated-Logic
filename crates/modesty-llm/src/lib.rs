//! Modesty LLM wire client, provider adaptation, SSE/TIR event parsing, and transport traits.

pub mod client;
pub mod error;
pub mod events;
pub(crate) mod request;
pub mod sse;
pub mod stream_helpers;
pub mod tool_adapt;
pub mod transport;
pub mod types;

pub use client::BasaltClient;
pub use error::{
    is_context_overflow_error, is_context_overflow_text, is_retryable_transient_error, LlmError,
};
pub use events::{
    AskUserResponse, BasaltStatus, GoalLogEntry, GoalState, PlanState, PlanStep, StreamEvent,
    TirEventParser, TodoItem,
};
pub use stream_helpers::{
    clean_generated_session_title, decode_partial_json_string, detect_stream_repetition_loop,
    extract_live_html_draft,
};
pub use tool_adapt::{ModelFamily, ModelProfile, ProviderKind};
pub use transport::{BoxFuture, LlmTransport};
pub use types::{
    BasaltRequestOptions, ChatMessage, LlmClientConfig, ModelInfo, RouterApiKeys, ThinkingLevel,
    ToolCall, TurnCompletion,
};
