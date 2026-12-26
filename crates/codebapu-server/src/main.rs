//! CodeBapu engine. Speaks newline-delimited JSON-RPC 2.0 on stdin/stdout,
//! so any editor front end (VS Code today, others later) can drive it.
//!
//! Requests:
//!   initialize / configure  {provider: ProviderConfig, local?: ProviderConfig} -> {name, version}
//!                           `local` serves completions and embeddings (e.g. Ollama while chat uses a cloud model)
//!   models                  {}                              -> [{name, sizeBytes?, ...}]
//!   system                  {local?}                        -> SystemReport (hardware, model fit, recommendation)
//!   chat                    {model, messages, temperature?} -> {finishReason}
//!   complete                {model, prefix, suffix, path?, related?} -> {text, cached}  (inline completion)
//!   history/open            {dir}                           -> null    (folder for saved conversations)
//!   history/list            {}                              -> [{id, title, updatedMs, messageCount}]
//!   history/get             {id}                            -> Conversation
//!   history/save            {conversation}                  -> {id, title}  (id assigned when empty)
//!   history/delete          {id}                            -> null
//!   history/clear           {}                              -> {deleted}
//!   shutdown                {}                              -> null
//!   setup/plan              {}                              -> {ollama, endpoint, plan: SetupPlan}  (what to download here)
//!   models/pull             {model}                         -> null; notifies pull/progress {id, model, status, completed?, total?}
//!   edit, git/*, workspace/*, index/*, agent/*: see project.rs
//! Requests from the engine to the editor (the editor answers with the same id):
//!   agent/approveEdit, agent/approveCommand, editor/problems
//! Notifications to the engine:
//!   cancel                  {id}    stops a running chat or completion; it then answers {finishReason: "cancelled"}
//! Notifications from the engine:
//!   chat/delta              {id, text}
//!   chat/thinking           {id, text}  the model's reasoning, before its answer
//!   chat/usage              {id, promptTokens, completionTokens}  at the end, when the server reports it
//!   engine/notice           {text}  something the user should know once, e.g. a model substituted

mod project;

use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use codebapu_core::{
    build_provider, build_report, clean_completion, Delta, detect_hardware, fim_request, ollama_running, plan_completion,
    pull_model, setup_plan, ChatRequest, CompletionRequest, Conversation, ConversationStore, Index, Provider,
    ProviderConfig, ProviderKind, Workspace,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, Mutex, RwLock},
    task::AbortHandle,
};

type Out = mpsc::UnboundedSender<Value>;

/// A request or notification from the editor, or its answer to one of ours.
#[derive(Deserialize)]
struct Incoming {
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Value,
    result: Option<Value>,
    error: Option<Value>,
}

#[derive(Deserialize, Clone)]
struct ConfigureParams {
    provider: ProviderConfig,
    #[serde(default)]
    local: Option<ProviderConfig>,
}

#[derive(Deserialize, Default)]
struct SystemParams {
    #[serde(default)]
    local: bool,
}

#[derive(Deserialize)]
struct CancelParams {
    id: Value,
}

/// Recent completions, so typing back over the same spot answers instantly.
#[derive(Default)]
struct CompletionCache {
    map: HashMap<u64, String>,
    order: VecDeque<u64>,
}

impl CompletionCache {
    const CAPACITY: usize = 256;

    fn key(req: &CompletionRequest) -> u64 {
        let mut h = DefaultHasher::new();
        (&req.model, &req.prefix, &req.suffix).hash(&mut h);
        h.finish()
    }

    fn get(&self, key: u64) -> Option<String> {
        self.map.get(&key).cloned()
    }

    fn put(&mut self, key: u64, text: String) {
        if self.map.insert(key, text).is_none() {
            self.order.push_back(key);
            if self.order.len() > Self::CAPACITY
                && let Some(old) = self.order.pop_front()
            {
                self.map.remove(&old);
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

#[derive(Default)]
struct State {
    provider: RwLock<Option<Arc<dyn Provider>>>,
    /// For completions and embeddings, when they should not use `provider`.
    local: RwLock<Option<Arc<dyn Provider>>>,
    /// The chat context length the editor asked for, for memory estimates.
    context_length: RwLock<Option<u32>>,
    /// The settings `provider` and `local` were built from.
    config: RwLock<Option<ConfigureParams>>,
    running: Mutex<HashMap<String, AbortHandle>>,
    completions: Mutex<CompletionCache>,
    history: RwLock<Option<Arc<ConversationStore>>>,
    workspace: RwLock<Option<Arc<Workspace>>>,
    index: RwLock<Option<Arc<Index>>>,
    index_update: Mutex<()>,
    /// Our requests to the editor that wait for an answer.
    asking: Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
    next_ask: AtomicU64,
}

/// Sends a request to the editor and waits for its answer.
async fn ask_client(st: &State, tx: &Out, method: &str, params: Value) -> Result<Value, String> {
    let id = format!("engine-{}", st.next_ask.fetch_add(1, Ordering::Relaxed));
    let (send, answer) = oneshot::channel();
    st.asking.lock().await.insert(id.clone(), send);
    let _ = tx.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    answer.await.map_err(|_| "the editor did not answer".to_owned())?
}

#[derive(Deserialize)]
struct HistoryOpenParams {
    dir: String,
}

#[derive(Deserialize)]
struct IdParams {
    id: String,
}

#[derive(Deserialize)]
struct SaveParams {
    conversation: Conversation,
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("bad params: {e}"))
}

/// Saved conversations. File work runs off the async threads.
async fn history(st: Arc<State>, method: String, params: Value) -> Result<Value, String> {
    if method == "history/open" {
        let p: HistoryOpenParams = parse(params)?;
        let store = tokio::task::spawn_blocking(move || ConversationStore::open(p.dir))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("cannot open the conversation folder: {e}"))?;
        *st.history.write().await = Some(Arc::new(store));
        return Ok(Value::Null);
    }
    let store = st.history.read().await.clone().ok_or("history not opened: send history/open first")?;
    tokio::task::spawn_blocking(move || {
        let io = |e: std::io::Error| e.to_string();
        match method.as_str() {
            "history/list" => Ok(json!(store.list().map_err(io)?)),
            "history/get" => {
                let p: IdParams = parse(params)?;
                Ok(json!(store.get(&p.id).map_err(io)?))
            }
            "history/save" => {
                let p: SaveParams = parse(params)?;
                let saved = store.save(p.conversation).map_err(io)?;
                Ok(json!({ "id": saved.id, "title": saved.title }))
            }
            "history/delete" => {
                let p: IdParams = parse(params)?;
                store.delete(&p.id).map_err(io)?;
                Ok(Value::Null)
            }
            "history/clear" => Ok(json!({ "deleted": store.clear().map_err(io)? })),
            other => Err(format!("unknown method: {other}")),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

fn reply(tx: &Out, id: Option<Value>, result: Result<Value, String>) {
    let Some(id) = id else { return };
    let msg = match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": e } }),
    };
    let _ = tx.send(msg);
}

async fn current_provider(st: &State) -> Result<Arc<dyn Provider>, String> {
    st.provider
        .read()
        .await
        .clone()
        .ok_or_else(|| "engine not configured: send initialize first".to_owned())
}

/// The provider for completions and embeddings: the local one when set.
async fn local_provider(st: &State) -> Result<Arc<dyn Provider>, String> {
    if let Some(p) = st.local.read().await.clone() {
        return Ok(p);
    }
    current_provider(st).await
}

async fn stream_chat(p: Arc<dyn Provider>, req: ChatRequest, id: &Value, tx: &Out) -> Result<Value, String> {
    let mut tokens = p.chat_stream(req).await.map_err(|e| e.to_string())?;
    while let Some(chunk) = tokens.next().await {
        let (method, text) = match chunk.map_err(|e| e.to_string())? {
            Delta::Text(t) => ("chat/delta", t),
            Delta::Thinking(t) => ("chat/thinking", t),
            Delta::Usage { prompt_tokens, completion_tokens } => {
                let params = json!({ "id": id, "promptTokens": prompt_tokens, "completionTokens": completion_tokens });
                let _ = tx.send(json!({ "jsonrpc": "2.0", "method": "chat/usage", "params": params }));
                continue;
            }
        };
        let _ = tx.send(json!({ "jsonrpc": "2.0", "method": method, "params": { "id": id, "text": text } }));
    }
    Ok(json!({ "finishReason": "stop" }))
}

async fn complete(st: Arc<State>, p: Arc<dyn Provider>, req: CompletionRequest) -> Result<Value, String> {
    let key = CompletionCache::key(&req);
    if let Some(text) = st.completions.lock().await.get(key) {
        return Ok(json!({ "text": text, "cached": true }));
    }
    let plan = plan_completion(&req.suffix);
    let suffix = req.suffix.clone();
    let raw = p.fill_in_middle(fim_request(req, &plan)).await.map_err(|e| e.to_string())?;
    let text = clean_completion(&raw, &suffix, &plan);
    st.completions.lock().await.put(key, text.clone());
    Ok(json!({ "text": text, "cached": false }))
}

/// Runs `work` as a task that `cancel` can stop, and replies with its result.
async fn spawn_cancellable<F>(st: &Arc<State>, tx: Out, id: Value, work: F)
where
    F: Future<Output = Result<Value, String>> + Send + 'static,
{
    let key = id.to_string();
    // Hold the lock while spawning so the task cannot finish and remove its
    // entry before the entry exists.
    let mut running = st.running.lock().await;
    let st2 = st.clone();
    let key2 = key.clone();
    let task = tokio::spawn(async move {
        let result = work.await;
        st2.running.lock().await.remove(&key2);
        reply(&tx, Some(id), result);
    });
    running.insert(key, task.abort_handle());
}

/// `context`: the context length chats run with, when set, for the estimate.
async fn system_report(p: Arc<dyn Provider>, context: Option<u32>) -> Result<Value, String> {
    let hardware = tokio::task::spawn_blocking(detect_hardware);
    let (models, running) = tokio::join!(p.list_models(), p.running());
    let mut models = models.map_err(|e| e.to_string())?;
    if let Some(ctx) = context {
        for m in models.iter_mut().filter(|m| m.kv_bytes_per_token.is_some()) {
            m.context_length = Some(u64::from(ctx));
        }
    }
    let running = running.unwrap_or_default(); // older servers lack /api/ps
    let hardware = hardware.await.map_err(|e| e.to_string())??;
    serde_json::to_value(build_report(hardware, models, running)).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct PullParams {
    model: String,
}

/// The Ollama server models are downloaded into: the local one when chat
/// uses the cloud, else the main one when it is Ollama.
async fn ollama_endpoint(st: &State) -> Option<String> {
    let cfg = st.config.read().await.clone()?;
    [cfg.local, Some(cfg.provider)]
        .into_iter()
        .flatten()
        .find(|c| c.kind == ProviderKind::Ollama)
        .map(|c| if c.endpoint.is_empty() { "http://localhost:11434".to_owned() } else { c.endpoint })
}

/// Whether Ollama answers, and the models to download for this machine.
async fn plan_setup(st: &State) -> Result<Value, String> {
    let endpoint = ollama_endpoint(st).await;
    let running = match &endpoint {
        Some(e) => ollama_running(e).await,
        None => false,
    };
    let installed: Vec<String> = if running {
        match local_provider(st).await {
            Ok(p) => p.list_models().await.map(|m| m.into_iter().map(|m| m.name).collect()).unwrap_or_default(),
            Err(_) => vec![],
        }
    } else {
        vec![]
    };
    let hardware = tokio::task::spawn_blocking(detect_hardware).await.map_err(|e| e.to_string())??;
    let plan = setup_plan(&hardware, &installed);
    Ok(json!({ "ollama": running, "endpoint": endpoint, "plan": plan }))
}

/// The provider for an Agent-mode run. With Ollama and no context length
/// set, the run gets a larger context sized to this machine, since the
/// agent's prompt and tools overflow Ollama's 4K default.
pub(crate) async fn agent_provider(st: &State, model: &str) -> Result<(Arc<dyn Provider>, Option<u64>), String> {
    let provider = current_provider(st).await?;
    let Some(mut cfg) = st.config.read().await.clone().map(|c| c.provider) else { return Ok((provider, None)) };
    if cfg.kind != ProviderKind::Ollama || cfg.context_length.is_some_and(|c| c > 0) {
        return Ok((provider, None));
    }
    let (models, hardware) = tokio::join!(provider.list_models(), tokio::task::spawn_blocking(detect_hardware));
    let (Ok(models), Ok(Ok(hardware))) = (models, hardware) else { return Ok((provider, None)) };
    let Some(info) = models.iter().find(|m| m.name == model || m.name.strip_suffix(":latest") == Some(model)) else {
        return Ok((provider, None));
    };
    let ctx = codebapu_core::agent_context(info, &hardware);
    if ctx <= info.context_length.unwrap_or(4096) {
        return Ok((provider, None));
    }
    cfg.context_length = Some(ctx as u32);
    let sized = build_provider(&cfg).map_err(|e| e.to_string())?;
    Ok((sized, Some(ctx)))
}

async fn handle(msg: Incoming, st: Arc<State>, tx: Out) {
    let id = msg.id;
    let Some(method) = msg.method else {
        // An answer to one of our requests.
        let Some(key) = id.as_ref().and_then(Value::as_str) else { return };
        if let Some(waiting) = st.asking.lock().await.remove(key) {
            let answer = match msg.error {
                Some(e) => Err(e.get("message").and_then(Value::as_str).unwrap_or("editor error").to_owned()),
                None => Ok(msg.result.unwrap_or(Value::Null)),
            };
            let _ = waiting.send(answer);
        }
        return;
    };
    match method.as_str() {
        "initialize" | "configure" => {
            let result = serde_json::from_value::<ConfigureParams>(msg.params)
                .map_err(|e| e.to_string())
                .and_then(|p| {
                    let main = build_provider(&p.provider).map_err(|e| e.to_string())?;
                    let local = p.local.as_ref().map(build_provider).transpose().map_err(|e| e.to_string())?;
                    Ok((main, local, p.provider.context_length.filter(|&c| c > 0), p))
                });
            let result = match result {
                Ok((provider, local, context, config)) => {
                    *st.config.write().await = Some(config);
                    *st.context_length.write().await = context;
                    *st.provider.write().await = Some(provider);
                    *st.local.write().await = local;
                    st.completions.lock().await.clear();
                    Ok(json!({ "name": "codebapu", "version": env!("CARGO_PKG_VERSION") }))
                }
                Err(e) => Err(e),
            };
            reply(&tx, id, result);
        }
        "models" => {
            let provider = current_provider(&st).await;
            tokio::spawn(async move {
                let result = match provider {
                    Ok(p) => p.list_models().await.map(|m| json!(m)).map_err(|e| e.to_string()),
                    Err(e) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "system" => {
            let local = serde_json::from_value::<SystemParams>(msg.params).unwrap_or_default().local;
            let provider = if local { local_provider(&st).await } else { current_provider(&st).await };
            // Completions keep the models' default context; chats use the setting.
            let context = if local && st.local.read().await.is_some() { None } else { *st.context_length.read().await };
            tokio::spawn(async move {
                let result = match provider {
                    Ok(p) => system_report(p, context).await,
                    Err(e) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "chat" => {
            let Some(id) = id else { return };
            let req = match serde_json::from_value::<ChatRequest>(msg.params) {
                Ok(r) => r,
                Err(e) => return reply(&tx, Some(id), Err(format!("bad chat params: {e}"))),
            };
            let provider = match current_provider(&st).await {
                Ok(p) => p,
                Err(e) => return reply(&tx, Some(id), Err(e)),
            };
            let (id2, tx2) = (id.clone(), tx.clone());
            spawn_cancellable(&st, tx, id, async move { stream_chat(provider, req, &id2, &tx2).await }).await;
        }
        "complete" => {
            let Some(id) = id else { return };
            let req = match serde_json::from_value::<CompletionRequest>(msg.params) {
                Ok(r) => r,
                Err(e) => return reply(&tx, Some(id), Err(format!("bad complete params: {e}"))),
            };
            let provider = match local_provider(&st).await {
                Ok(p) => p,
                Err(e) => return reply(&tx, Some(id), Err(e)),
            };
            let st2 = st.clone();
            spawn_cancellable(&st, tx, id, complete(st2, provider, req)).await;
        }
        "cancel" => {
            let Ok(p) = serde_json::from_value::<CancelParams>(msg.params) else { return };
            let mut running = st.running.lock().await;
            if let Some(handle) = running.remove(&p.id.to_string()) {
                handle.abort();
                reply(&tx, Some(p.id), Ok(json!({ "finishReason": "cancelled" })));
            }
        }
        "setup/plan" => {
            let st = st.clone();
            tokio::spawn(async move { reply(&tx, id, plan_setup(&st).await) });
        }
        "models/pull" => {
            let Some(id) = id else { return };
            let model = match parse::<PullParams>(msg.params) {
                Ok(p) => p.model,
                Err(e) => return reply(&tx, Some(id), Err(e)),
            };
            let Some(endpoint) = ollama_endpoint(&st).await else {
                return reply(&tx, Some(id), Err("downloading models needs Ollama; it is not the provider in use".into()));
            };
            let (id2, tx2) = (id.clone(), tx.clone());
            spawn_cancellable(&st, tx, id, async move {
                pull_model(&endpoint, &model, |p| {
                    let mut params = json!(p);
                    params["id"] = id2.clone();
                    params["model"] = json!(model);
                    let _ = tx2.send(json!({ "jsonrpc": "2.0", "method": "pull/progress", "params": params }));
                })
                .await
                .map(|()| Value::Null)
                .map_err(|e| e.to_string())
            })
            .await;
        }
        m if m.starts_with("history/") => {
            let method = m.to_owned();
            tokio::spawn(async move { reply(&tx, id, history(st, method, msg.params).await) });
        }
        m if m == "edit" || m.starts_with("git/") || m.starts_with("workspace/") || m.starts_with("index/") || m.starts_with("agent/") => {
            project::handle(m, id, msg.params, st, tx).await;
        }
        other => reply(&tx, id, Err(format!("unknown method: {other}"))),
    }
}

#[tokio::main]
async fn main() {
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let notices = tx.clone();
    codebapu_core::set_notice_handler(move |text| {
        let _ = notices.send(json!({ "jsonrpc": "2.0", "method": "engine/notice", "params": { "text": text } }));
    });
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(msg) = rx.recv().await {
            let line = format!("{msg}\n");
            if out.write_all(line.as_bytes()).await.is_err() || out.flush().await.is_err() {
                break;
            }
        }
    });

    let state = Arc::new(State::default());
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Incoming = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("codebapu: ignoring malformed message: {e}");
                continue;
            }
        };
        if msg.method.as_deref() == Some("shutdown") {
            reply(&tx, msg.id, Ok(Value::Null));
            break;
        }
        handle(msg, state.clone(), tx.clone()).await;
    }

    for (_, handle) in state.running.lock().await.drain() {
        handle.abort();
    }
    drop(tx);
    let _ = writer.await;
}
