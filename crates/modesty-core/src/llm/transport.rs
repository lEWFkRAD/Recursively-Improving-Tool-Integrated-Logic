//! Abstract LLM transport trait enabling deterministic in-memory testing of turn loops.

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::config::{ModelInfo, ThinkingLevel};
use crate::events::{BasaltStatus, StreamEvent};
use crate::store::ChatMessage;
use crate::tool_adapt::ModelProfile;

use super::{BasaltRequestOptions, TurnCompletion};

/// Boxed `Send` future alias so [`LlmTransport`] is object-safe without proc-macro crates.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport abstraction over LLM inference backends (Basalt/Barbatos, Local OpenAI,
/// OpenRouter, Nous, Gemini, or deterministic in-memory test doubles).
pub trait LlmTransport: Send + Sync {
    fn stream_chat_with_options<'a>(
        &'a self,
        model: &'a str,
        thinking_level: ThinkingLevel,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        opts: &'a BasaltRequestOptions,
        tx: UnboundedSender<StreamEvent>,
    ) -> BoxFuture<'a, Result<TurnCompletion>>;

    fn fetch_models<'a>(&'a self, fallback_model: &'a str) -> BoxFuture<'a, Vec<ModelInfo>>;

    fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus>;

    fn model_profile(&self, model: &str) -> ModelProfile;
}
