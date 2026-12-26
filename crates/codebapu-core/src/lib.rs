//! CodeBapu core: a model-independent provider layer.
//!
//! Every backend (Ollama, llama.cpp, LM Studio, any OpenAI-compatible
//! endpoint, optional cloud) implements [`Provider`]. The rest of CodeBapu
//! only ever talks to the trait.

pub mod agent;
mod completion;
mod config;
mod edit;
mod error;
mod fit;
pub mod git;
mod hardware;
mod history;
pub mod index;
mod nvidia;
mod ollama;
mod openai;
mod provider;
mod stream;
pub mod workspace;

pub use completion::{clean as clean_completion, fim_request, plan as plan_completion, CompletionRequest, Plan};
pub use agent::{Agent, AgentEvent, AgentHost, CodeSearch, EditProposal};
pub use edit::{edit_messages, extract_code, EditRequest};
pub use config::{build_provider, ProviderConfig, ProviderKind, NVIDIA_DEFAULT_MODEL, NVIDIA_ENDPOINT};
pub use error::ProviderError;
pub use fit::{
    agent_advice, agent_context, assess, build_report, estimate_need, parameters_billions, recommend,
    recommend_completion, setup_plan, FitTier, ModelFit, Placement, Pull, SetupPlan, SystemReport,
    AGENT_MIN_BILLIONS, SMALL_COMPLETION_MODEL,
};
pub use hardware::{detect as detect_hardware, Gpu, Hardware};
pub use history::{make_title, Conversation, ConversationStore, ConversationSummary, StoredMessage};
pub use ollama::{ollama_running, pull_model, OllamaProvider, PullProgress};
pub use nvidia::{set_notice_handler, NvidiaProvider, NVIDIA_FALLBACK_MODELS};
pub use openai::OpenAiCompatibleProvider;
pub use index::{Chunk, Hit, Index, IndexStatus};
pub use workspace::{TextMatch, Workspace};
pub use provider::{
    AgentMessage, AssistantTurn, RelatedFile, ToolCall, ToolSpec,
    ChatRequest, FimRequest, Message, ModelInfo, Provider, Role, RunningModel, TokenStream, Delta};
