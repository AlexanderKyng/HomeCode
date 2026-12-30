use std::collections::BTreeMap;

use homecode_core::config::{LlamaServerConfig, ProtocolKind, ToolFormat};
use homecode_core::ir::{Message, Usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::mpsc;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("http transport error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("websocket error: {0}")]
    WebSocket(String),
    #[error("provider returned HTTP {status}: {body}")]
    Api { status: u16, body: String },
    #[error("invalid response payload: {0}")]
    Decode(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("llama-server slot error: {0}")]
    Slot(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    #[default]
    Auto,
    Required,
    None,
}

#[derive(Debug, Clone)]
pub struct ProviderEndpoint {
    pub provider_id: String,
    pub model_id: String,
    pub protocol: ProtocolKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub tool_format: ToolFormat,
    pub headers: BTreeMap<String, String>,
    pub llama_server: Option<LlamaServerConfig>,
    pub use_websocket: bool,
    /// Replay earlier reasoning input on subsequent turns when the model accepts it.
    pub replay_reasoning: bool,
    /// Mistral chat accepts reasoning as structured `thinking` content chunks.
    pub structured_reasoning_replay: bool,
    /// The resolved model picks its own sampling; omit temperature/top_p.
    pub picks_own_sampling: bool,
    pub supports_images: bool,
    pub max_images: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub session_id: String,
    pub is_subagent: bool,
    pub slot_id: Option<usize>,
    pub endpoint: ProviderEndpoint,
    pub system_blocks: Vec<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub tool_choice: ToolChoice,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub max_output_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    pub prompt_cache_key: Option<String>,
    pub store: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum LlmEvent {
    TextDelta(String),
    ReasoningStart,
    ReasoningDelta(String),
    ReasoningEnd {
        opaque_id: Option<String>,
        encrypted_content: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
        /// Provider-minted opaque data that must be replayed with the call.
        /// Gemini rejects the next turn when a functionCall drops its thoughtSignature.
        signature: Option<String>,
    },
    StepFinish {
        reason: String,
        usage: Usage,
    },
    Error(String),
    Done,
}

pub type EventReceiver = mpsc::Receiver<LlmEvent>;
pub type EventSender = mpsc::Sender<LlmEvent>;
