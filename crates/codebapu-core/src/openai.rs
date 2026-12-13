use async_trait::async_trait;
use futures::TryStreamExt;
use serde::Deserialize;
use serde_json::json;

use crate::{
    stream::{check_status, lines},
    AgentMessage, AssistantTurn, ChatRequest, Delta, FimRequest, ModelInfo, Provider, ProviderError, TokenStream, ToolCall,
    ToolSpec,
};

/// Any server that speaks the OpenAI chat-completions API: llama.cpp
/// (`llama-server`), LM Studio, vLLM, LocalAI, or a cloud provider.
/// The endpoint includes the version prefix, e.g. `http://localhost:1234/v1`.
pub struct OpenAiCompatibleProvider {
    client: reqwest::Client,
    base: String,
    api_key: Option<String>,
    /// Sent as `max_tokens` on chats, for servers whose default is too short.
    max_tokens: Option<u32>,
    /// Turns a reasoning model's thinking on or off through its chat
    /// template (`chat_template_kwargs.enable_thinking`, as NVIDIA NIM and
    /// vLLM take it). None sends nothing.
    thinking: Option<bool>,
}

impl OpenAiCompatibleProvider {
    pub fn new(client: reqwest::Client, endpoint: &str, api_key: Option<String>) -> Self {
        Self { client, base: endpoint.trim_end_matches('/').to_owned(), api_key, max_tokens: None, thinking: None }
    }

    /// Asks for answers up to this long (reasoning models spend tokens thinking).
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Asks reasoning models to think first (true) or answer directly (false).
    pub fn with_thinking(mut self, thinking: bool) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Adds the settings every chat request shares.
    fn chat_options(&self, body: &mut serde_json::Value) {
        if let Some(n) = self.max_tokens {
            body["max_tokens"] = json!(n);
        }
        if let Some(t) = self.thinking {
            body["chat_template_kwargs"] = json!({ "enable_thinking": t });
        }
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) if !key.is_empty() => rb.bearer_auth(key),
            _ => rb,
        }
    }
}

#[derive(Deserialize)]
struct Models {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingData>,
}

#[derive(Deserialize)]
struct EmbeddingData {
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct ToolChatResponse {
    #[serde(default)]
    choices: Vec<ToolChatChoice>,
}

#[derive(Deserialize)]
struct ToolChatChoice {
    message: ToolChatMessage,
}

#[derive(Deserialize)]
struct ToolChatMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<OpenAiToolCall>,
}

#[derive(Deserialize)]
struct OpenAiToolCall {
    #[serde(default)]
    id: Option<String>,
    function: OpenAiFunction,
}

#[derive(Deserialize)]
struct OpenAiFunction {
    name: String,
    /// A JSON document in a string, per the OpenAI API.
    #[serde(default)]
    arguments: String,
}

fn openai_message(m: &AgentMessage) -> serde_json::Value {
    let mut v = json!({ "role": m.role, "content": m.content });
    if !m.tool_calls.is_empty() {
        v["tool_calls"] = m
            .tool_calls
            .iter()
            .enumerate()
            .map(|(i, c)| {
                json!({
                    "id": c.id.clone().unwrap_or_else(|| format!("call_{i}")),
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments.to_string() },
                })
            })
            .collect();
    }
    if let Some(id) = &m.tool_call_id {
        v["tool_call_id"] = json!(id);
    }
    v
}

#[derive(Deserialize)]
struct Completion {
    #[serde(default)]
    choices: Vec<CompletionChoice>,
}

#[derive(Deserialize)]
struct CompletionChoice {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    error: Option<serde_json::Value>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct Choice {
    delta: Option<StreamDelta>,
}

#[derive(Deserialize)]
struct StreamDelta {
    content: Option<String>,
    /// Reasoning, as vLLM, NVIDIA NIM and others stream it.
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
}

/// Parses one server-sent-events line into the text it carries, if any.
pub(crate) fn parse_sse_line(line: &str) -> Result<Option<Delta>, ProviderError> {
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(None); // blank lines, comments, `event:` fields
    };
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    let chunk: Chunk = serde_json::from_str(data)?;
    if let Some(err) = chunk.error {
        return Err(ProviderError::Api(err.to_string()));
    }
    let Some(d) = chunk.choices.into_iter().next().and_then(|c| c.delta) else {
        // The last chunk of a stream asked for with include_usage.
        return Ok(chunk.usage.map(|u| Delta::Usage { prompt_tokens: u.prompt_tokens, completion_tokens: u.completion_tokens }));
    };
    Ok(match (d.content.filter(|c| !c.is_empty()), d.reasoning_content.filter(|r| !r.is_empty())) {
        (Some(text), _) => Some(Delta::Text(text)),
        (None, Some(reasoning)) => Some(Delta::Thinking(reasoning)),
        (None, None) => None,
    })
}

#[async_trait]
impl Provider for OpenAiCompatibleProvider {
    fn id(&self) -> &'static str {
        "openai-compatible"
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let resp = self.auth(self.client.get(format!("{}/models", self.base))).send().await?;
        let models: Models = check_status(resp).await?.json().await?;
        Ok(models.data.into_iter().map(|m| ModelInfo { name: m.id, ..Default::default() }).collect())
    }

    /// Legacy `/completions` with `suffix`. Servers that ignore `suffix`
    /// still complete from the prefix alone.
    async fn fill_in_middle(&self, req: FimRequest) -> Result<String, ProviderError> {
        let body = json!({
            "model": req.model,
            "prompt": req.prefix,
            "suffix": req.suffix,
            "max_tokens": req.max_tokens,
            "temperature": 0.2,
            "stop": req.stop,
            "stream": false,
        });
        let rb = self.client.post(format!("{}/completions", self.base)).json(&body);
        let completion: Completion = check_status(self.auth(rb).send().await?).await?.json().await?;
        Ok(completion.choices.into_iter().next().map(|c| c.text).unwrap_or_default())
    }

    async fn chat_tools(
        &self,
        model: &str,
        messages: &[AgentMessage],
        tools: &[ToolSpec],
    ) -> Result<AssistantTurn, ProviderError> {
        let messages: Vec<_> = messages.iter().map(openai_message).collect();
        let tools: Vec<_> = tools
            .iter()
            .map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.parameters } }))
            .collect();
        let mut body = json!({ "model": model, "messages": messages, "tools": tools, "temperature": 0.2, "stream": false });
        self.chat_options(&mut body);
        let rb = self.client.post(format!("{}/chat/completions", self.base)).json(&body);
        let r: ToolChatResponse = check_status(self.auth(rb).send().await?).await?.json().await?;
        let Some(choice) = r.choices.into_iter().next() else { return Ok(AssistantTurn::default()) };
        Ok(AssistantTurn {
            content: choice.message.content.unwrap_or_default(),
            tool_calls: choice
                .message
                .tool_calls
                .into_iter()
                .map(|c| ToolCall {
                    id: c.id,
                    name: c.function.name,
                    arguments: serde_json::from_str(&c.function.arguments).unwrap_or(serde_json::Value::Null),
                })
                .collect(),
        })
    }

    async fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        let body = json!({ "model": model, "input": inputs });
        let rb = self.client.post(format!("{}/embeddings", self.base)).json(&body);
        let r: EmbeddingResponse = check_status(self.auth(rb).send().await?).await?.json().await?;
        // Normalize, so a dot product is a cosine like Ollama's vectors.
        Ok(r.data.into_iter().map(|d| crate::index::normalized(d.embedding)).collect())
    }

    async fn chat_stream(&self, req: ChatRequest) -> Result<TokenStream, ProviderError> {
        let mut body = json!({
            "model": req.model,
            "messages": req.messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        self.chat_options(&mut body);
        let rb = self.client.post(format!("{}/chat/completions", self.base)).json(&body);
        let resp = self.auth(rb).send().await?;
        let stream = lines(check_status(resp).await?)
            .try_filter_map(|line| async move { parse_sse_line(&line) });
        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_nvidia_models_not_to_think() {
        let p = OpenAiCompatibleProvider::new(reqwest::Client::new(), "http://localhost:1/v1", None).with_thinking(false);
        let mut body = json!({});
        p.chat_options(&mut body);
        assert_eq!(body["chat_template_kwargs"], json!({ "enable_thinking": false }));
        // Other servers get nothing they might reject.
        let plain = OpenAiCompatibleProvider::new(reqwest::Client::new(), "http://localhost:1/v1", None);
        let mut body = json!({});
        plain.chat_options(&mut body);
        assert_eq!(body, json!({}));
    }

    #[test]
    fn parses_sse() {
        let l = r#"data: {"choices":[{"index":0,"delta":{"content":"Hel"}}]}"#;
        assert_eq!(parse_sse_line(l).unwrap(), Some(Delta::Text("Hel".into())));
        let r = r#"data: {"choices":[{"index":0,"delta":{"content":null,"reasoning_content":"Let me"}}]}"#;
        assert_eq!(parse_sse_line(r).unwrap(), Some(Delta::Thinking("Let me".into())));
        assert_eq!(parse_sse_line("data: [DONE]").unwrap(), None);
        assert_eq!(parse_sse_line("").unwrap(), None);
        assert_eq!(parse_sse_line(": keep-alive").unwrap(), None);
        let role_only = r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#;
        assert_eq!(parse_sse_line(role_only).unwrap(), None);
    }

    #[test]
    fn surfaces_errors() {
        let e = parse_sse_line(r#"data: {"error":{"message":"boom"}}"#).unwrap_err();
        assert!(e.to_string().contains("boom"));
    }
}
