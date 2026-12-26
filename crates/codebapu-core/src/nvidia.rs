//! NVIDIA's hosted API, with a fallback for models an account cannot use.
//!
//! NVIDIA lists models in `/v1/models` that it does not serve to every
//! account: asking for one answers 404 "Function ...: Not found for account".
//! Instead of failing on the first message, CodeBapu retries with the next
//! Nemotron model, remembers the substitute, and says so once.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

use async_trait::async_trait;

use crate::{
    provider::{AgentMessage, AssistantTurn, ChatRequest, FimRequest, ModelInfo, Provider, TokenStream, ToolSpec},
    OpenAiCompatibleProvider, ProviderError,
};

/// Tried in order when the asked-for model is not available to the account.
pub const NVIDIA_FALLBACK_MODELS: &[&str] =
    &["nvidia/nemotron-3.5-super-vl-120b-a12b", "nvidia/nemotron-3.5-lightning-30b-a3b"];

type Notice = Box<dyn Fn(String) + Send + Sync>;
static NOTICE: OnceLock<Notice> = OnceLock::new();

/// Where short notices for the user go (the server forwards them to the editor).
pub fn set_notice_handler(f: impl Fn(String) + Send + Sync + 'static) {
    let _ = NOTICE.set(Box::new(f));
}

fn notice(text: String) {
    match NOTICE.get() {
        Some(f) => f(text),
        None => eprintln!("{text}"),
    }
}

/// NVIDIA answers 404 for a model it lists but does not serve to this account,
/// and for a model name it does not know.
fn unavailable(err: &ProviderError) -> bool {
    matches!(err, ProviderError::Status { status: 404, .. })
}

pub struct NvidiaProvider {
    inner: OpenAiCompatibleProvider,
    /// Asked-for model → the model that answered instead.
    substitutes: Mutex<HashMap<String, String>>,
}

impl NvidiaProvider {
    pub fn new(inner: OpenAiCompatibleProvider) -> Self {
        Self { inner, substitutes: Mutex::new(HashMap::new()) }
    }

    /// The model to send: the asked-for one, or the substitute found earlier.
    fn current(&self, model: &str) -> String {
        self.substitutes.lock().unwrap().get(model).cloned().unwrap_or_else(|| model.to_string())
    }

    /// Runs `call` with the asked-for model, then with each fallback while
    /// NVIDIA says the model is not available.
    async fn with_fallback<T, F, Fut>(&self, model: &str, call: F) -> Result<T, ProviderError>
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = Result<T, ProviderError>>,
    {
        let first = self.current(model);
        let err = match call(first.clone()).await {
            Err(e) if unavailable(&e) => e,
            other => return other,
        };
        for &candidate in NVIDIA_FALLBACK_MODELS.iter().filter(|&&c| c != first && c != model) {
            match call(candidate.to_string()).await {
                Err(e) if unavailable(&e) => continue,
                Err(e) => return Err(e),
                Ok(v) => {
                    self.substitutes.lock().unwrap().insert(model.to_string(), candidate.to_string());
                    notice(format!(
                        "NVIDIA does not serve {model} to this API key, so CodeBapu is using {candidate} instead. \
                         Pick another model in the chat's model list to change it."
                    ));
                    return Ok(v);
                }
            }
        }
        Err(ProviderError::Api(format!(
            "NVIDIA does not serve {model} to this API key, and neither of the fallback models answered. \
             Pick another model in the chat's model list, or check the key at build.nvidia.com. ({err})"
        )))
    }
}

#[async_trait]
impl Provider for NvidiaProvider {
    fn id(&self) -> &'static str {
        "nvidia"
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.inner.list_models().await
    }

    async fn chat_stream(&self, request: ChatRequest) -> Result<TokenStream, ProviderError> {
        let model = request.model.clone();
        let request = &request;
        self.with_fallback(&model, |m| {
            let mut r = request.clone();
            r.model = m;
            async move { self.inner.chat_stream(r).await }
        })
        .await
    }

    async fn fill_in_middle(&self, request: FimRequest) -> Result<String, ProviderError> {
        self.inner.fill_in_middle(request).await
    }

    async fn chat_tools(
        &self,
        model: &str,
        messages: &[AgentMessage],
        tools: &[ToolSpec],
    ) -> Result<AssistantTurn, ProviderError> {
        self.with_fallback(model, |m| async move { self.inner.chat_tools(&m, messages, tools).await }).await
    }

    async fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        self.inner.embed(model, inputs).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(code: u16) -> ProviderError {
        ProviderError::Status { status: code, body: "Function 'x': Not found for account 'y'".into() }
    }

    fn provider() -> NvidiaProvider {
        NvidiaProvider::new(OpenAiCompatibleProvider::new(reqwest::Client::new(), "http://localhost:1/v1", None))
    }

    #[tokio::test]
    async fn falls_back_and_remembers_the_substitute() {
        let p = provider();
        let tried = Mutex::new(Vec::new());
        let out = p
            .with_fallback("nvidia/nemotron-3-ultra-550b-a55b", |m| {
                tried.lock().unwrap().push(m.clone());
                async move { if m.contains("ultra") || m.contains("super") { Err(status(404)) } else { Ok(m) } }
            })
            .await
            .unwrap();
        assert_eq!(out, NVIDIA_FALLBACK_MODELS[1]);
        assert_eq!(tried.lock().unwrap().len(), 3);
        // The next call goes straight to the model that worked.
        assert_eq!(p.current("nvidia/nemotron-3-ultra-550b-a55b"), NVIDIA_FALLBACK_MODELS[1]);
    }

    #[tokio::test]
    async fn other_errors_are_not_retried() {
        let p = provider();
        let tried = Mutex::new(0);
        let err = p
            .with_fallback("m", |_| {
                *tried.lock().unwrap() += 1;
                async { Err::<(), _>(status(401)) }
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ProviderError::Status { status: 401, .. }));
        assert_eq!(*tried.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn says_so_when_no_model_answers() {
        let p = provider();
        let err = p.with_fallback("m", |_| async { Err::<(), _>(status(404)) }).await.unwrap_err();
        assert!(err.to_string().contains("does not serve m"));
    }
}
