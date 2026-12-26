use async_trait::async_trait;
use futures::TryStreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::{
    completion::{qwen_repo_prompt, uses_qwen_fim},
    stream::{check_status, lines},
    AgentMessage, AssistantTurn, ChatRequest, FimRequest, ModelInfo, Provider, ProviderError, RunningModel,
    Delta, TokenStream, ToolCall, ToolSpec,
};

/// Tokens that end a Qwen repository-level completion.
const QWEN_STOPS: [&str; 5] = ["<|file_sep|>", "<|fim_pad|>", "<|endoftext|>", "<|im_end|>", "<|repo_name|>"];

/// Ollama's native API (`/api/chat`, `/api/tags`).
pub struct OllamaProvider {
    client: reqwest::Client,
    base: String,
    /// Architecture facts by model digest: they never change for a digest.
    shapes: std::sync::Mutex<HashMap<String, Shape>>,
    /// Context length for chats (`num_ctx`); None leaves the model's own.
    context: Option<u32>,
}

/// Ollama's context length when neither the model nor the request sets one.
pub const DEFAULT_CONTEXT: u64 = 4096;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Shape {
    pub kv_bytes_per_token: Option<u64>,
    pub context_length: Option<u64>,
    pub trained_context: Option<u64>,
}

/// Reads the attention cache size per token and the context the model runs
/// with from an `/api/show` answer. The cache holds keys and values (2) for
/// every layer and key-value head, in 16-bit floats (2 bytes).
pub(crate) fn shape_from_show(show: &Value) -> Shape {
    let info = show.get("model_info").and_then(Value::as_object);
    let arch = info.and_then(|i| i.get("general.architecture")).and_then(Value::as_str).unwrap_or("");
    let num = |key: &str| info.and_then(|i| i.get(&format!("{arch}.{key}"))).and_then(Value::as_u64);
    let kv_bytes_per_token = (|| {
        let layers = num("block_count")?;
        let heads = num("attention.head_count")?.max(1);
        let kv_heads = num("attention.head_count_kv").unwrap_or(heads);
        let key = num("attention.key_length").or_else(|| Some(num("embedding_length")? / heads))?;
        let value = num("attention.value_length").unwrap_or(key);
        Some(layers * kv_heads * (key + value) * 2)
    })();
    // A num_ctx line in the model's parameters overrides the default.
    let configured = show
        .get("parameters")
        .and_then(Value::as_str)
        .and_then(|p| p.lines().find_map(|l| l.strip_prefix("num_ctx")?.trim().parse::<u64>().ok()));
    let trained = num("context_length");
    let context_length = match (configured, trained) {
        (Some(c), _) => Some(c),
        (None, Some(t)) => Some(t.min(DEFAULT_CONTEXT)),
        (None, None) => kv_bytes_per_token.map(|_| DEFAULT_CONTEXT),
    };
    Shape { kv_bytes_per_token, context_length, trained_context: trained }
}

impl OllamaProvider {
    pub fn new(client: reqwest::Client, endpoint: &str) -> Self {
        Self { client, base: endpoint.trim_end_matches('/').to_owned(), shapes: Default::default(), context: None }
    }

    /// Runs chats with this context length (in tokens).
    pub fn with_context(mut self, tokens: Option<u32>) -> Self {
        self.context = tokens.filter(|&t| t > 0);
        self
    }

    /// Chat options: the temperature, and the context length when set.
    fn options(&self, temperature: Option<f32>) -> Value {
        let mut o = json!({});
        if let Some(t) = temperature {
            o["temperature"] = json!(t);
        }
        if let Some(c) = self.context {
            o["num_ctx"] = json!(c);
        }
        o
    }

    async fn shape(&self, name: &str, digest: &str) -> Shape {
        if let Some(s) = self.shapes.lock().unwrap().get(digest) {
            return *s;
        }
        let shown = async {
            let resp = self.client.post(format!("{}/api/show", self.base)).json(&json!({ "model": name })).send().await.ok()?;
            resp.error_for_status().ok()?.json::<Value>().await.ok()
        };
        let Some(show) = shown.await else { return Shape::default() };
        let shape = shape_from_show(&show);
        if !digest.is_empty() {
            self.shapes.lock().unwrap().insert(digest.to_owned(), shape);
        }
        shape
    }
}

/// Progress of an `ollama pull`: what it is doing, and bytes done of the layer it is on.
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct PullProgress {
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(default, skip_serializing)]
    error: Option<String>,
}

/// Downloads a model into the Ollama server at `endpoint` (`/api/pull`),
/// reporting progress as it goes.
pub async fn pull_model(
    endpoint: &str,
    model: &str,
    mut progress: impl FnMut(&PullProgress) + Send,
) -> Result<(), ProviderError> {
    let client = reqwest::Client::new();
    let url = format!("{}/api/pull", endpoint.trim_end_matches('/'));
    let resp = client.post(url).json(&json!({ "model": model, "stream": true })).send().await?;
    let mut lines = std::pin::pin!(lines(check_status(resp).await?));
    let mut last = String::new();
    while let Some(line) = lines.try_next().await? {
        if line.trim().is_empty() {
            continue;
        }
        let p: PullProgress = serde_json::from_str(&line)?;
        if let Some(e) = p.error {
            return Err(ProviderError::Api(e));
        }
        last.clone_from(&p.status);
        progress(&p);
    }
    if last == "success" { Ok(()) } else { Err(ProviderError::Api(format!("the download stopped early ({last})"))) }
}

/// True when an Ollama server answers at `endpoint`.
pub async fn ollama_running(endpoint: &str) -> bool {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(3)).build();
    let Ok(client) = client else { return false };
    let url = format!("{}/api/version", endpoint.trim_end_matches('/'));
    client.get(url).send().await.is_ok_and(|r| r.status().is_success())
}

#[derive(Deserialize)]
struct Tags {
    models: Vec<Tag>,
}

#[derive(Deserialize)]
struct Tag {
    name: String,
    #[serde(default)]
    digest: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    details: Option<TagDetails>,
    #[serde(default)]
    capabilities: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TagDetails {
    parameter_size: Option<String>,
    quantization_level: Option<String>,
}

impl From<Tag> for ModelInfo {
    fn from(t: Tag) -> Self {
        let supports_fim = t.capabilities.as_ref().map(|c| c.iter().any(|x| x == "insert"));
        let supports_tools = t.capabilities.as_ref().map(|c| c.iter().any(|x| x == "tools"));
        let embedding_only = t
            .capabilities
            .as_ref()
            .is_some_and(|c| c.iter().any(|x| x == "embedding") && !c.iter().any(|x| x == "completion"));
        let details = t.details;
        ModelInfo {
            name: t.name,
            size_bytes: t.size,
            parameter_size: details.as_ref().and_then(|d| d.parameter_size.clone()).filter(|s| !s.is_empty()),
            quantization: details.and_then(|d| d.quantization_level).filter(|s| !s.is_empty()),
            supports_fim,
            supports_tools,
            embedding_only,
            ..Default::default()
        }
    }
}

#[derive(Deserialize)]
struct EmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

#[derive(Deserialize)]
struct ToolChatResponse {
    message: ToolChatMessage,
}

#[derive(Deserialize)]
struct ToolChatMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Vec<OllamaToolCall>,
}

#[derive(Deserialize)]
struct OllamaToolCall {
    #[serde(default)]
    id: Option<String>,
    function: OllamaFunction,
}

#[derive(Deserialize)]
struct OllamaFunction {
    name: String,
    #[serde(default)]
    arguments: serde_json::Value,
}

fn ollama_message(m: &AgentMessage) -> serde_json::Value {
    let mut v = json!({ "role": m.role, "content": m.content });
    if !m.tool_calls.is_empty() {
        v["tool_calls"] = m
            .tool_calls
            .iter()
            .map(|c| json!({ "function": { "name": c.name, "arguments": c.arguments } }))
            .collect();
    }
    if let Some(name) = &m.tool_name {
        v["tool_name"] = json!(name);
    }
    v
}

#[derive(Deserialize)]
struct Generated {
    #[serde(default)]
    response: String,
}

#[derive(Deserialize)]
struct Ps {
    models: Vec<PsModel>,
}

#[derive(Deserialize)]
struct PsModel {
    name: String,
    size: u64,
    #[serde(default)]
    size_vram: u64,
}

#[derive(Deserialize)]
struct Chunk {
    message: Option<ChunkMessage>,
    error: Option<String>,
    #[serde(default)]
    done: bool,
    prompt_eval_count: Option<u64>,
    eval_count: Option<u64>,
}

#[derive(Deserialize)]
struct ChunkMessage {
    #[serde(default)]
    content: String,
    /// Reasoning, from thinking models (qwen3, gpt-oss, ...).
    #[serde(default)]
    thinking: String,
}

/// Parses one NDJSON line of `/api/chat` into the text it carries, if any.
pub(crate) fn parse_line(line: &str) -> Result<Option<Delta>, ProviderError> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let chunk: Chunk = serde_json::from_str(line)?;
    if let Some(err) = chunk.error {
        return Err(ProviderError::Api(err));
    }
    if chunk.done
        && let (Some(prompt_tokens), Some(completion_tokens)) = (chunk.prompt_eval_count, chunk.eval_count)
    {
        return Ok(Some(Delta::Usage { prompt_tokens, completion_tokens }));
    }
    Ok(chunk.message.and_then(|m| {
        if !m.content.is_empty() {
            Some(Delta::Text(m.content))
        } else if !m.thinking.is_empty() {
            Some(Delta::Thinking(m.thinking))
        } else {
            None
        }
    }))
}

#[async_trait]
impl Provider for OllamaProvider {
    fn id(&self) -> &'static str {
        "ollama"
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let resp = self.client.get(format!("{}/api/tags", self.base)).send().await?;
        let tags: Tags = check_status(resp).await?.json().await?;
        let shapes = futures::future::join_all(tags.models.iter().map(|t| self.shape(&t.name, &t.digest))).await;
        Ok(tags
            .models
            .into_iter()
            .zip(shapes)
            .map(|(t, shape)| ModelInfo {
                kv_bytes_per_token: shape.kv_bytes_per_token,
                context_length: shape.context_length,
                trained_context: shape.trained_context,
                ..ModelInfo::from(t)
            })
            .collect())
    }

    async fn fill_in_middle(&self, req: FimRequest) -> Result<String, ProviderError> {
        let body = if uses_qwen_fim(&req.model) {
            // The model's own repository-level format, sent raw: it sees the
            // other open files, which the plain template cannot carry.
            let mut stop = req.stop.clone();
            stop.extend(QWEN_STOPS.iter().map(|s| s.to_string()));
            json!({
                "model": req.model,
                "prompt": qwen_repo_prompt(&req),
                "raw": true,
                "stream": false,
                "options": { "num_predict": req.max_tokens, "temperature": 0.2, "top_p": 0.9, "stop": stop },
            })
        } else {
            // Ollama only applies the model's fill-in-the-middle template when
            // a suffix is present, so never send an empty one.
            let suffix = if req.suffix.is_empty() { "\n".to_owned() } else { req.suffix };
            json!({
                "model": req.model,
                "prompt": req.prefix,
                "suffix": suffix,
                "stream": false,
                "options": { "num_predict": req.max_tokens, "temperature": 0.2, "top_p": 0.9, "stop": req.stop },
            })
        };
        let resp = self.client.post(format!("{}/api/generate", self.base)).json(&body).send().await?;
        let generated: Generated = check_status(resp).await?.json().await?;
        Ok(generated.response)
    }

    async fn chat_tools(
        &self,
        model: &str,
        messages: &[AgentMessage],
        tools: &[ToolSpec],
    ) -> Result<AssistantTurn, ProviderError> {
        let messages: Vec<_> = messages.iter().map(ollama_message).collect();
        let tools: Vec<_> = tools
            .iter()
            .map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.parameters } }))
            .collect();
        let body = json!({ "model": model, "messages": messages, "tools": tools, "stream": false, "options": self.options(Some(0.2)) });
        let resp = self.client.post(format!("{}/api/chat", self.base)).json(&body).send().await?;
        let r: ToolChatResponse = check_status(resp).await?.json().await?;
        Ok(AssistantTurn {
            content: r.message.content,
            tool_calls: r
                .message
                .tool_calls
                .into_iter()
                .map(|c| ToolCall { id: c.id, name: c.function.name, arguments: c.function.arguments })
                .collect(),
        })
    }

    async fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        let body = json!({ "model": model, "input": inputs, "truncate": true });
        let resp = self.client.post(format!("{}/api/embed", self.base)).json(&body).send().await?;
        let r: EmbedResponse = check_status(resp).await?.json().await?;
        Ok(r.embeddings)
    }

    async fn running(&self) -> Result<Vec<RunningModel>, ProviderError> {
        let resp = self.client.get(format!("{}/api/ps", self.base)).send().await?;
        let ps: Ps = check_status(resp).await?.json().await?;
        Ok(ps
            .models
            .into_iter()
            .map(|m| RunningModel { name: m.name, size_bytes: m.size, gpu_bytes: m.size_vram })
            .collect())
    }

    async fn chat_stream(&self, req: ChatRequest) -> Result<TokenStream, ProviderError> {
        let body = json!({ "model": req.model, "messages": req.messages, "stream": true, "options": self.options(req.temperature) });
        let resp = self.client.post(format!("{}/api/chat", self.base)).json(&body).send().await?;
        let stream = lines(check_status(resp).await?)
            .try_filter_map(|line| async move { parse_line(&line) });
        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_attention_cache_size() {
        // qwen3-coder:30b as Ollama describes it.
        let show = json!({ "model_info": {
            "general.architecture": "qwen3moe",
            "qwen3moe.block_count": 48,
            "qwen3moe.attention.head_count": 32,
            "qwen3moe.attention.head_count_kv": 4,
            "qwen3moe.attention.key_length": 128,
            "qwen3moe.attention.value_length": 128,
            "qwen3moe.context_length": 262144,
        }, "parameters": "temperature 0.7" });
        let s = shape_from_show(&show);
        assert_eq!(s.kv_bytes_per_token, Some(48 * 4 * 256 * 2));
        assert_eq!(s.context_length, Some(DEFAULT_CONTEXT));

        // No key_length: head size is the embedding width over the heads; num_ctx wins.
        let show = json!({ "model_info": {
            "general.architecture": "qwen2",
            "qwen2.block_count": 28,
            "qwen2.attention.head_count": 12,
            "qwen2.attention.head_count_kv": 2,
            "qwen2.embedding_length": 1536,
            "qwen2.context_length": 32768,
        }, "parameters": "num_ctx                        8192
stop \"x\"" });
        let s = shape_from_show(&show);
        assert_eq!(s.kv_bytes_per_token, Some(28 * 2 * 256 * 2));
        assert_eq!(s.context_length, Some(8192));

        assert_eq!(shape_from_show(&json!({})), Shape::default());
    }

    #[test]
    fn parses_content_and_done() {
        let l = r#"{"model":"m","message":{"role":"assistant","content":"Hi"},"done":false}"#;
        assert_eq!(parse_line(l).unwrap(), Some(Delta::Text("Hi".into())));
        let t = r#"{"message":{"role":"assistant","content":"","thinking":"Hmm"},"done":false}"#;
        assert_eq!(parse_line(t).unwrap(), Some(Delta::Thinking("Hmm".into())));
        let done = r#"{"model":"m","message":{"role":"assistant","content":""},"done":true}"#;
        assert_eq!(parse_line(done).unwrap(), None);
        let usage = r#"{"message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":120,"eval_count":30}"#;
        assert_eq!(parse_line(usage).unwrap(), Some(Delta::Usage { prompt_tokens: 120, completion_tokens: 30 }));
        assert_eq!(parse_line("").unwrap(), None);
    }

    #[test]
    fn reads_tag_details() {
        let t: Tag = serde_json::from_str(
            r#"{"name":"qwen2.5-coder:7b","size":4683087332,"details":{"parameter_size":"7.6B","quantization_level":"Q4_K_M"},"capabilities":["completion","tools"]}"#,
        )
        .unwrap();
        let m = ModelInfo::from(t);
        assert_eq!(m.size_bytes, Some(4683087332));
        assert_eq!(m.parameter_size.as_deref(), Some("7.6B"));
        assert!(!m.embedding_only);
        assert_eq!(m.supports_fim, Some(false));
        let e: Tag = serde_json::from_str(r#"{"name":"nomic-embed-text","capabilities":["embedding"]}"#).unwrap();
        assert!(ModelInfo::from(e).embedding_only);
    }

    #[test]
    fn surfaces_errors() {
        let e = parse_line(r#"{"error":"model 'x' not found"}"#).unwrap_err();
        assert!(e.to_string().contains("not found"));
    }
}
