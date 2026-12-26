use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

use crate::ProviderError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub temperature: Option<f32>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub name: String,
    /// Size of the weights on disk, when the server reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// For example "7.6B".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameter_size: Option<String>,
    /// For example "Q4_K_M".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantization: Option<String>,
    /// Whether the model can fill in the middle (complete code at a cursor
    /// using the text after it too). None when the server does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_fim: Option<bool>,
    /// True for embedding-only models, which cannot chat.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub embedding_only: bool,
    /// Memory the attention cache takes per token of context, when the
    /// server describes the model's architecture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kv_bytes_per_token: Option<u64>,
    /// The context, in tokens, the server runs the model with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    /// The longest context the model was trained for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trained_context: Option<u64>,
    /// Whether the model calls tools natively (Agent mode needs this, or
    /// falls back to reading tool calls from its text). None when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
}

/// A fill-in-the-middle request, already shaped by [`crate::completion`].
#[derive(Debug, Clone)]
pub struct FimRequest {
    pub model: String,
    pub prefix: String,
    pub suffix: String,
    pub max_tokens: u32,
    pub stop: Vec<String>,
    /// Workspace-relative path of the file being edited, if known.
    pub path: Option<String>,
    /// Other files that give context (open tabs), most relevant last.
    pub related: Vec<RelatedFile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RelatedFile {
    pub path: String,
    pub text: String,
}

/// A tool the model may call, described with a JSON Schema for its arguments.
#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// Set by servers that pair calls with results (OpenAI-compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// One message in an agent conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    /// "system", "user", "assistant" or "tool".
    pub role: String,
    #[serde(default)]
    pub content: String,
    /// On an assistant message: the tools it asked to run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// On a tool message: which call this answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl AgentMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self { role: role.into(), content: content.into(), tool_calls: Vec::new(), tool_name: None, tool_call_id: None }
    }
}

/// What the model answered in one agent step.
#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
}

/// A model the server currently holds in memory.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningModel {
    pub name: String,
    pub size_bytes: u64,
    /// How much of it sits in GPU memory; the rest is in system RAM.
    pub gpu_bytes: u64,
}

/// A stream of text fragments, in order, as the model produces them.
/// A piece of a streamed reply: the answer, or the model's reasoning before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta {
    Text(String),
    Thinking(String),
    /// Tokens used, reported once at the end when the server says.
    Usage { prompt_tokens: u64, completion_tokens: u64 },
}

impl Delta {
    /// The answer text, or None for reasoning.
    pub fn text(self) -> Option<String> {
        match self {
            Delta::Text(t) => Some(t),
            Delta::Thinking(_) | Delta::Usage { .. } => None,
        }
    }
}

pub type TokenStream = BoxStream<'static, Result<Delta, ProviderError>>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// A short stable id, such as `ollama`.
    fn id(&self) -> &'static str;

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;

    async fn chat_stream(&self, request: ChatRequest) -> Result<TokenStream, ProviderError>;

    /// Completes code between `prefix` and `suffix`. Returns the raw text.
    async fn fill_in_middle(&self, request: FimRequest) -> Result<String, ProviderError>;

    /// One chat step that may call tools. Not streamed.
    async fn chat_tools(
        &self,
        model: &str,
        messages: &[AgentMessage],
        tools: &[ToolSpec],
    ) -> Result<AssistantTurn, ProviderError>;

    /// One vector per input, for semantic search.
    async fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, ProviderError>;

    /// Models loaded right now, if the server can say. Empty when unknown.
    async fn running(&self) -> Result<Vec<RunningModel>, ProviderError> {
        Ok(Vec::new())
    }
}
