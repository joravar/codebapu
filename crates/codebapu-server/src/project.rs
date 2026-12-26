//! Workspace, index and agent methods.
//!
//!   workspace/open   {root, indexDir}              -> IndexStatus   (loads the saved index)
//!   workspace/files  {}                            -> [path]        (for @-mentions)
//!   index/status     {}                            -> IndexStatus
//!   index/update     {paths?, embeddingModel?}     -> IndexStatus   (notifies index/progress {done, total})
//!   index/search     {query, k?}                   -> [Hit]
//!   agent/run        {model, messages, overlays?, maxSteps?, commandApproval?, allowedCommands?,
//!                     trustFileCommands?}
//!                    -> {text, finishReason}
//!                    notifies agent/event {runId, event}; asks the editor
//!                    agent/approveEdit {runId, edit} and
//!                    agent/approveCommand {runId, command, prefixes} -> {approved}

use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use futures::StreamExt;
use codebapu_core::{
    agent::{command_prefixes, DEFAULT_MAX_STEPS},
    edit_messages, extract_code, git,
    index::{normalized, query_text, UpdateHooks},
    ChatRequest, Delta, EditRequest,
    Agent, AgentEvent, AgentHost, AgentMessage, CodeSearch, EditProposal, Hit, Index, Workspace,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{ask_client, current_provider, local_provider, parse, reply, spawn_cancellable, Out, State};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenParams {
    root: String,
    index_dir: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateParams {
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    embedding_model: Option<String>,
}

fn default_k() -> usize {
    8
}

#[derive(Deserialize)]
struct SearchParams {
    query: String,
    #[serde(default = "default_k")]
    k: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentParams {
    model: String,
    messages: Vec<AgentMessage>,
    /// Unsaved editor contents by workspace-relative path.
    #[serde(default)]
    overlays: HashMap<String, String>,
    /// 0 for no limit.
    #[serde(default)]
    max_steps: Option<usize>,
    /// "risky" (the default): ask only before risky commands; "always": ask before every command.
    #[serde(default)]
    command_approval: Option<String>,
    /// Extra command prefixes that run without asking.
    #[serde(default)]
    allowed_commands: Vec<String>,
    /// Edits are auto-applied: also run file commands inside the workspace without asking.
    #[serde(default)]
    trust_file_commands: bool,
}

async fn workspace(st: &State) -> Result<Arc<Workspace>, String> {
    st.workspace.read().await.clone().ok_or_else(|| "no workspace folder is open".to_owned())
}

async fn index(st: &State) -> Result<Arc<Index>, String> {
    st.index.read().await.clone().ok_or_else(|| "no workspace folder is open".to_owned())
}

/// Searches the index. Falls back to keywords if the query cannot be embedded
/// (for example, the model server is not running).
pub async fn search(st: &State, query: &str, k: usize) -> Result<Vec<Hit>, String> {
    let index = index(st).await?;
    let mut vector = None;
    if let Some(model) = index.model()
        && let Ok(provider) = local_provider(st).await
        && let Ok(v) = provider.embed(model, &[query_text(model, query)]).await
    {
        vector = v.into_iter().next().map(normalized);
    }
    Ok(index.search(query, vector.as_deref(), k))
}

struct ServerSearch(Arc<State>);

#[async_trait]
impl CodeSearch for ServerSearch {
    async fn search(&self, query: &str, k: usize) -> Result<Vec<Hit>, String> {
        search(&self.0, query, k).await
    }
}

/// The editor, as seen by an agent run: approvals are requests to it, and
/// progress is notifications.
struct EditorHost {
    st: Arc<State>,
    tx: Out,
    run: Value,
}

#[async_trait]
impl AgentHost for EditorHost {
    async fn approve_edit(&self, edit: &EditProposal) -> Result<bool, String> {
        let r = ask_client(&self.st, &self.tx, "agent/approveEdit", json!({ "runId": self.run, "edit": edit })).await?;
        Ok(r.get("approved").and_then(Value::as_bool).unwrap_or(false))
    }

    async fn approve_command(&self, command: &str) -> Result<bool, String> {
        let r = ask_client(&self.st, &self.tx, "agent/approveCommand", json!({ "runId": self.run, "command": command, "prefixes": command_prefixes(command) })).await?;
        Ok(r.get("approved").and_then(Value::as_bool).unwrap_or(false))
    }

    async fn problems(&self, path: Option<&str>) -> Result<String, String> {
        let r = ask_client(&self.st, &self.tx, "editor/problems", json!({ "runId": self.run, "path": path })).await?;
        Ok(r.get("text").and_then(Value::as_str).unwrap_or("").to_owned())
    }

    fn event(&self, event: AgentEvent) {
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "method": "agent/event",
            "params": { "runId": self.run, "event": event },
        }));
    }
}

async fn open(st: &State, p: OpenParams) -> Result<Value, String> {
    let (ws, index) = tokio::task::spawn_blocking(move || {
        let ws = Workspace::open(&p.root).map_err(|e| format!("cannot open {}: {e}", p.root))?;
        Ok::<_, String>((ws, Index::open(p.index_dir)))
    })
    .await
    .map_err(|e| e.to_string())??;
    let status = index.status();
    *st.workspace.write().await = Some(Arc::new(ws));
    *st.index.write().await = Some(Arc::new(index));
    Ok(json!(status))
}

/// Indexing runs in the background: it reports progress, makes partial
/// results searchable, and steps aside while the person waits on a model.
struct IndexHooks<'a> {
    st: &'a State,
    tx: &'a Out,
}

#[async_trait]
impl UpdateHooks for IndexHooks<'_> {
    fn progress(&self, done: usize, total: usize) {
        let _ = self.tx.send(json!({ "jsonrpc": "2.0", "method": "index/progress", "params": { "done": done, "total": total } }));
    }

    fn checkpoint(&self, index: &Index) {
        // Searches take a read lock briefly; if one holds it, the next checkpoint will do.
        if let Ok(mut current) = self.st.index.try_write() {
            *current = Some(Arc::new(index.clone()));
        }
    }

    async fn idle(&self) {
        // Chats, completions and agent runs are what the person is waiting for.
        while !self.st.running.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
}

async fn update(st: &State, tx: &Out, p: UpdateParams) -> Result<Value, String> {
    // One update at a time; searches keep using the old index meanwhile.
    let _one = st.index_update.lock().await;
    let ws = workspace(st).await?;
    let mut next = (*index(st).await?).clone();
    let provider = match &p.embedding_model {
        Some(_) => Some(local_provider(st).await?),
        None => None,
    };
    let embedder = provider.as_deref().zip(p.embedding_model.as_deref());
    let hooks = IndexHooks { st, tx };
    let status = next.update_with(&ws, embedder, p.paths, &hooks).await?;
    *st.index.write().await = Some(Arc::new(next));
    Ok(json!(status))
}

async fn run_agent(st: Arc<State>, tx: Out, run: Value, p: AgentParams) -> Result<Value, String> {
    let ws = workspace(&st).await?;
    ws.set_overlays(p.overlays);
    let (provider, context) = crate::agent_provider(&st, &p.model).await?;
    let has_index = st.index.read().await.as_ref().is_some_and(|i| i.status().chunks > 0);
    let search = ServerSearch(st.clone());
    let host = EditorHost { st: st.clone(), tx, run };
    let agent = Agent {
        provider: provider.as_ref(),
        model: &p.model,
        ws: &ws,
        search: if has_index { Some(&search) } else { None },
        host: &host,
        max_steps: p.max_steps.unwrap_or(DEFAULT_MAX_STEPS).min(1000),
        ask_every_command: p.command_approval.as_deref() == Some("always"),
        allowed_commands: &p.allowed_commands,
        trust_file_commands: p.trust_file_commands,
    };
    let text = agent.run(p.messages).await?;
    Ok(json!({ "text": text, "finishReason": "stop", "contextLength": context }))
}

/// Rewrites a selection (or writes code at the cursor): streams `chat/delta`
/// for progress, answers `{text}` with just the code.
async fn run_edit(st: Arc<State>, tx: Out, id: Value, req: EditRequest) -> Result<Value, String> {
    let provider = current_provider(&st).await?;
    let rules = match st.workspace.read().await.clone() {
        Some(ws) => tokio::task::spawn_blocking(move || ws.rules()).await.unwrap_or(None),
        None => None,
    };
    let chat = ChatRequest { model: req.model.clone(), messages: edit_messages(&req, rules.as_deref()), temperature: Some(0.2) };
    let mut tokens = provider.chat_stream(chat).await.map_err(|e| e.to_string())?;
    let mut reply = String::new();
    while let Some(chunk) = tokens.next().await {
        // Reasoning still shows progress, but is not part of the code.
        let (text, answer) = match chunk.map_err(|e| e.to_string())? {
            Delta::Text(t) => (t, true),
            Delta::Thinking(t) => (t, false),
            Delta::Usage { .. } => continue,
        };
        let _ = tx.send(json!({ "jsonrpc": "2.0", "method": "chat/delta", "params": { "id": id, "text": text } }));
        if answer {
            reply.push_str(&text);
        }
    }
    Ok(json!({ "text": extract_code(&reply, &req.selection) }))
}

#[derive(Deserialize)]
struct DiffParams {
    #[serde(default = "yes")]
    staged: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct CommitParams {
    model: String,
}

/// A commit message for the staged changes (or, if none, the unstaged ones).
async fn commit_message(st: Arc<State>, p: CommitParams) -> Result<Value, String> {
    let ws = workspace(&st).await?;
    let diff = git::diff(ws.root(), true).await?;
    if diff.text.trim().is_empty() {
        return Err("there are no changes to describe".into());
    }
    let recent = git::recent_subjects(ws.root()).await;
    let rules = { let ws = ws.clone(); tokio::task::spawn_blocking(move || ws.rules()).await.unwrap_or(None) };
    let chat = ChatRequest {
        model: p.model,
        messages: git::commit_message_prompt(&diff.text, &recent, rules.as_deref()),
        temperature: Some(0.2),
    };
    let provider = current_provider(&st).await?;
    let mut tokens = provider.chat_stream(chat).await.map_err(|e| e.to_string())?;
    let mut reply = String::new();
    while let Some(chunk) = tokens.next().await {
        if let Some(text) = chunk.map_err(|e| e.to_string())?.text() {
            reply.push_str(&text);
        }
    }
    Ok(json!({ "message": git::clean_commit_message(&reply), "staged": diff.staged }))
}

pub async fn handle(method: &str, id: Option<Value>, params: Value, st: Arc<State>, tx: Out) {
    match method {
        "git/diff" => {
            tokio::spawn(async move {
                let result = match (parse::<DiffParams>(params), workspace(&st).await) {
                    (Ok(p), Ok(ws)) => git::diff(ws.root(), p.staged)
                        .await
                        .map(|d| json!({ "diff": d.text, "staged": d.staged, "truncated": d.truncated })),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "git/commitMessage" => {
            let Some(id) = id else { return };
            let p = match parse::<CommitParams>(params) {
                Ok(p) => p,
                Err(e) => return reply(&tx, Some(id), Err(e)),
            };
            let st2 = st.clone();
            spawn_cancellable(&st, tx, id, commit_message(st2, p)).await;
        }
        "edit" => {
            let Some(id) = id else { return };
            let req = match parse::<EditRequest>(params) {
                Ok(r) => r,
                Err(e) => return reply(&tx, Some(id), Err(e)),
            };
            let (st2, tx2, id2) = (st.clone(), tx.clone(), id.clone());
            spawn_cancellable(&st, tx, id, run_edit(st2, tx2, id2, req)).await;
        }
        "workspace/rules" => {
            let ws = st.workspace.read().await.clone();
            let rules = match ws {
                Some(ws) => tokio::task::spawn_blocking(move || ws.rules()).await.unwrap_or(None),
                None => None,
            };
            reply(&tx, id, Ok(json!({ "rules": rules })));
        }
        "workspace/open" => {
            tokio::spawn(async move {
                let result = match parse::<OpenParams>(params) {
                    Ok(p) => open(&st, p).await,
                    Err(e) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "workspace/files" => {
            tokio::spawn(async move {
                let result = match workspace(&st).await {
                    Ok(ws) => tokio::task::spawn_blocking(move || ws.files("", 5_000))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map(|f| json!(f))),
                    Err(e) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "index/status" => {
            let result = index(&st).await.map(|i| json!(i.status()));
            reply(&tx, id, result);
        }
        "index/update" => {
            tokio::spawn(async move {
                let result = match parse::<UpdateParams>(params) {
                    Ok(p) => update(&st, &tx, p).await,
                    Err(e) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "index/search" => {
            tokio::spawn(async move {
                let result = match parse::<SearchParams>(params) {
                    Ok(p) => search(&st, &p.query, p.k.clamp(1, 50)).await.map(|h| json!(h)),
                    Err(e) => Err(e),
                };
                reply(&tx, id, result);
            });
        }
        "agent/run" => {
            let Some(id) = id else { return };
            let p = match parse::<AgentParams>(params) {
                Ok(p) => p,
                Err(e) => return reply(&tx, Some(id), Err(e)),
            };
            let (st2, tx2, run) = (st.clone(), tx.clone(), id.clone());
            spawn_cancellable(&st, tx, id, run_agent(st2, tx2, run, p)).await;
        }
        other => reply(&tx, id, Err(format!("unknown method: {other}"))),
    }
}
