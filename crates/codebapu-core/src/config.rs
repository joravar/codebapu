use std::{sync::Arc, time::Duration};

use serde::Deserialize;

use crate::{NvidiaProvider, OllamaProvider, OpenAiCompatibleProvider, Provider, ProviderError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    Ollama,
    OpenaiCompatible,
    /// NVIDIA's hosted API (build.nvidia.com): OpenAI-compatible, needs a key.
    Nvidia,
}

/// NVIDIA's hosted, OpenAI-compatible endpoint.
pub const NVIDIA_ENDPOINT: &str = "https://integrate.api.nvidia.com/v1";
/// The model CodeBapu uses on NVIDIA unless told otherwise.
pub const NVIDIA_DEFAULT_MODEL: &str = "nvidia/nemotron-3.5-super-vl-120b-a12b";
/// NVIDIA's own examples ask for this much; its reasoning models need room to think.
const NVIDIA_MAX_TOKENS: u32 = 16_384;

fn host(endpoint: &str) -> Option<String> {
    reqwest::Url::parse(endpoint).ok()?.host_str().map(str::to_ascii_lowercase)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub endpoint: String,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Offline-first: endpoints off this machine are refused unless set.
    #[serde(default)]
    pub allow_remote: bool,
    /// Context length for chats, in tokens (Ollama's `num_ctx`); None or 0
    /// keeps each model's default.
    #[serde(default)]
    pub context_length: Option<u32>,
    /// Lets reasoning models think before answering. Off unless asked:
    /// thinking makes every answer slower (NVIDIA's models think by default).
    #[serde(default)]
    pub thinking: bool,
}

fn is_loopback(endpoint: &str) -> Result<bool, ProviderError> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|e| ProviderError::Config(format!("endpoint {endpoint:?}: {e}")))?;
    Ok(match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    })
}

pub fn build_provider(cfg: &ProviderConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    // Choosing NVIDIA is consent to reach NVIDIA's API, and nothing else.
    let chosen_cloud = cfg.kind == ProviderKind::Nvidia && host(&cfg.endpoint) == host(NVIDIA_ENDPOINT);
    if cfg.kind == ProviderKind::Nvidia && cfg.api_key.as_deref().is_none_or(|k| k.trim().is_empty()) {
        return Err(ProviderError::Config(
            "NVIDIA needs an API key: get one at build.nvidia.com, then run \"CodeBapu: Set API Key\".".into(),
        ));
    }
    if !cfg.allow_remote && !chosen_cloud && !is_loopback(&cfg.endpoint)? {
        return Err(ProviderError::Config(format!(
            "{} is not on this machine. CodeBapu stays offline unless you turn on codebapu.allowRemote.",
            cfg.endpoint
        )));
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    Ok(match cfg.kind {
        ProviderKind::Ollama => Arc::new(OllamaProvider::new(client, &cfg.endpoint).with_context(cfg.context_length)),
        ProviderKind::OpenaiCompatible => Arc::new(OpenAiCompatibleProvider::new(
            client,
            &cfg.endpoint,
            cfg.api_key.clone(),
        )),
        ProviderKind::Nvidia => Arc::new(NvidiaProvider::new(
            OpenAiCompatibleProvider::new(client, &cfg.endpoint, cfg.api_key.clone())
                .with_max_tokens(NVIDIA_MAX_TOKENS)
                .with_thinking(cfg.thinking),
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(endpoint: &str, allow_remote: bool) -> ProviderConfig {
        ProviderConfig {
            kind: ProviderKind::Ollama,
            endpoint: endpoint.into(),
            api_key: None,
            allow_remote,
            context_length: None,
            thinking: false,
        }
    }

    #[test]
    fn local_endpoints_allowed() {
        for e in ["http://localhost:11434", "http://127.0.0.1:8080/v1", "http://[::1]:1234/v1"] {
            assert!(build_provider(&cfg(e, false)).is_ok(), "{e}");
        }
    }

    #[test]
    fn nvidia_needs_a_key_and_reaches_only_nvidia() {
        let nv = |endpoint: &str, key: Option<&str>| ProviderConfig {
            kind: ProviderKind::Nvidia,
            endpoint: endpoint.into(),
            api_key: key.map(Into::into),
            allow_remote: false,
            context_length: None,
            thinking: false,
        };
        assert!(build_provider(&nv(NVIDIA_ENDPOINT, Some("nvapi-x"))).is_ok());
        assert!(build_provider(&nv(NVIDIA_ENDPOINT, None)).is_err());
        assert!(build_provider(&nv(NVIDIA_ENDPOINT, Some("  "))).is_err());
        assert!(build_provider(&nv("https://example.com/v1", Some("nvapi-x"))).is_err());
    }

    #[test]
    fn remote_endpoints_need_opt_in() {
        assert!(build_provider(&cfg("https://api.openai.com/v1", false)).is_err());
        assert!(build_provider(&cfg("https://api.openai.com/v1", true)).is_ok());
        assert!(build_provider(&cfg("not a url", false)).is_err());
    }
}
