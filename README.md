# CodeBapu

**Your Code. Your AI. Your Machine.**

An open-source, offline-first AI coding assistant for VS Code. The engine is
written in Rust; it runs on your machine and talks to a model server on your
machine. Nothing leaves it unless you turn on `codebapu.allowRemote`.

## Architecture

```
┌──────────────── VS Code ────────────────┐         ┌────────── codebapu (Rust) ──────────┐
│ editors/vscode   thin TypeScript shim   │ stdio   │ crates/codebapu-server              │
│  · chat view, right sidebar (media/)    │◄──────► │  · JSON-RPC 2.0, newline-delimited  │
│  · commands, settings, secret storage   │ JSON-RPC│  · streaming, cancellation          │
│  · no model logic                       │         │ crates/codebapu-core                │
└─────────────────────────────────────────┘         │  · trait Provider                   │
                                                    │  · OllamaProvider                   │
                                                    │  · OpenAiCompatibleProvider         │
                                                    │  · offline guard (loopback only)    │
                                                    └──────────────┬──────────────────────┘
                                                                   │ HTTP
                                        Ollama · llama.cpp · LM Studio · vLLM · cloud (opt-in)
```

VS Code can only load extensions written in JavaScript, so the shim is the
smallest piece of TypeScript that starts the engine and draws the UI. This is
the same split rust-analyzer uses. Because the engine speaks plain JSON-RPC on
stdio, other editors (Neovim, Zed, JetBrains) can reuse it later.

### Providers

| `codebapu.provider` | Covers | Default endpoint |
|---|---|---|
| `ollama` | Ollama native API | `http://localhost:11434` |
| `openai-compatible` | llama.cpp `llama-server`, LM Studio, vLLM, LocalAI, cloud providers | `http://localhost:1234/v1` |
| `nvidia` | NVIDIA's hosted API (build.nvidia.com); Nemotron 3.5 Super (`nvidia/nemotron-3.5-super-vl-120b-a12b`) by default | `https://integrate.api.nvidia.com/v1` |

**CodeBapu: Use NVIDIA Nemotron** asks for an API key (stored in VS Code
secret storage, separate from the OpenAI-compatible key) and switches chat and
Agent mode to it. Choosing `nvidia` allows NVIDIA's API host and no other
remote endpoint. Nemotron's thinking is off by default, so answers start
at once (`chat_template_kwargs.enable_thinking: false`); turn it on with
`codebapu.nvidia.thinking`. **CodeBapu: Switch Provider** (also at the bottom of the
chat's model menu) moves between local, NVIDIA and an OpenAI-compatible server.

When chat uses a server off this machine, inline completions and workspace
search keep running on local Ollama (`codebapu.local.enabled`,
`codebapu.local.endpoint`): the engine holds two providers, and completions and
embeddings use the local one, so code is never sent while you type.

Adding a backend means implementing `codebapu_core::Provider`
(`list_models`, `chat_stream`) and adding a `ProviderKind` variant.

### Engine protocol

One JSON object per line on stdin and stdout.

| Method | Params | Result |
|---|---|---|
| `initialize` / `configure` | `{provider: {kind, endpoint, apiKey?, allowRemote?, contextLength?}, local?}` | `{name, version}`; `local` serves completions and embeddings |
| `models` | | `[{name, sizeBytes?, parameterSize?, quantization?}]` |
| `system` | `{local?}` | hardware, every model rated against it, the recommended model, and a Markdown report |
| `chat` | `{model, messages: [{role, content}], temperature?}` | `{finishReason: "stop" \| "cancelled"}` |
| `complete` | `{model, prefix, suffix, path?, related?: [{path, text}]}` | `{text, cached}`: an inline completion, already trimmed to fit |
| `history/open` | `{dir}` | `null`: the folder for saved conversations |
| `history/list` | | `[{id, title, updatedMs, messageCount}]`, newest first |
| `history/get` / `history/delete` | `{id}` | the conversation / `null` |
| `history/save` | `{conversation}` | `{id, title}`; an empty id creates a new one |
| `history/clear` | | `{deleted}` |
| `workspace/open` | `{root, indexDir}` | index status: the folder tools and the index work in |
| `workspace/files` | | up to 5,000 paths, honouring `.gitignore` |
| `index/status` | | `{files, chunks, model, semantic}` |
| `index/update` | `{paths?, embeddingModel?}` | index status; all files when `paths` is absent |
| `index/search` | `{query, k?}` | `[{path, startLine, endLine, text, score}]` |
| `agent/run` | `{model, messages, overlays?, maxSteps?, commandApproval?, allowedCommands?}` | `{text, finishReason}` |
| `edit` | `{model, instruction, path, language, prefix, selection, suffix, diagnostics?}` | `{text}`: the replacement code |
| `workspace/rules` | | `{rules}`: `.codebapu/rules.md` or `AGENTS.md` |
| `git/diff` | `{staged?}` | `{diff, staged, truncated}` |
| `git/commitMessage` | `{model}` | `{message, staged}` |
| `cancel` (notification) | `{id}` | the chat, completion or agent run answers `cancelled` |
| `shutdown` | | `null` |

While a chat runs, the engine sends `chat/delta` notifications: `{id, text}`,
`chat/thinking` for the model's reasoning, and `chat/usage`
`{id, promptTokens, completionTokens}` at the end.
Indexing sends `index/progress` `{done, total}`; an agent run sends
`agent/event` `{runId, event}` and asks the editor, with requests of its own,
`agent/approveEdit` `{runId, edit: {path, before, after, created}}` and
`agent/approveCommand` `{runId, command}`. The editor answers `{approved}`;
for an edit, `true` means it has applied and saved it. The agent's
`get_problems` tool asks `editor/problems` `{runId, path?}`, answered `{text}`.

## Develop

Requires Rust (stable) and Node 20+.

```sh
cargo test                     # engine unit tests
cargo build                    # builds target/debug/codebapu(.exe)
cd editors/vscode
npm install
npm run compile
```

Open `editors/vscode` in VS Code and press F5 ("Run CodeBapu"). In the new
window the chat lives in the right-hand (secondary) sidebar: press
`Ctrl+Alt+B` to show it, or run **CodeBapu: Open Chat**. In development the shim finds the newest
engine in `target/debug` or `target/release`; a packaged extension ships it in
`editors/vscode/bin/`.

Commands: Open Chat, New Chat, Select Model, Use Recommended Model,
Hardware Report, Toggle Inline Completions, Select Completion Model, Set API
Key (kept in VS Code secret storage, never in settings), Restart Engine.

The "Run CodeBapu" launch starts VS Code with other installed extensions
turned off, so another assistant's completions do not compete with these.

## Saved chats

Each reply saves the conversation, and VS Code reopens the last one after a
restart. The **history** button in the chat's title bar lists this
workspace's chats, newest first, titled by their first question; its trash
button deletes one. **CodeBapu: Delete All Saved Chats** removes them all.

The engine writes one JSON file per chat (a temporary file, then a rename, so
a crash never leaves half a file) into VS Code's storage for the workspace,
never into the project. Chat ids are checked so a request cannot name a file
outside that folder. Turn saving off with `codebapu.chat.saveHistory`.

## Project-aware chat

Type `@` in the composer for suggestions: `@path/to/file` attaches that file
(the unsaved text if it is open), `@tabs` attaches every open tab, and
`@workspace` searches the index and attaches the best snippets, `@problems`
attaches the editor's errors and warnings, `@diff` your uncommitted changes,
and `@sym:Name` the code of a function or type (suggested from the language
servers as you type). Attachments are capped at 16,000 characters a file and
48,000 in all. Thinking models show their reasoning in a collapsible
**Thinking** section, and each reply ends with its token use and how full the
context is (`codebapu.contextLength` sets it; the hardware ratings follow).

### Project rules

`.codebapu/rules.md` (or, failing that, `AGENTS.md`) holds the project's own
instructions: style, where tests go, what never to touch. Chat, inline edits,
commit messages and Agent mode all follow them. **CodeBapu: Open Project
Rules** creates the file with a template.

## Inline edits and quick fixes

**Ctrl+I** (Cmd+I) in an editor asks what to change, then rewrites the
selected lines (or writes code at the cursor). The result appears in place,
highlighted, with **Accept** (Ctrl+Enter), **Reject** (Esc) and **Diff**
above it. The lightbulb offers **Fix with CodeBapu** on errors and warnings
(the messages go with the code), and, on a selection, **Edit**, **Add
documentation**, **Explain** and **Write tests**; the same commands are in the
editor's right-click **CodeBapu** menu.

## Git

The ✨ button in Source Control writes a commit message for the staged changes
(or, if none, all uncommitted ones), in the style of the project's recent
commits. **CodeBapu: Review Uncommitted Changes** asks the chat to review your
diff file by file.

### Workspace index

On startup the engine indexes the first workspace folder, honouring
`.gitignore`, and keeps it current as files are saved, created, renamed or
deleted. Code is split along syntax with tree-sitter (Rust, Python,
JavaScript, TypeScript, Go, Java, C, C++, C#; other text by paragraphs) into
300–1,500 character chunks. With an embedding model installed (the hardware
report picks the smallest, e.g. `embeddinggemma`) each chunk is embedded
locally and search ranks by cosine similarity plus a keyword bonus; without
one, by keywords. The index lives in VS Code's storage for the workspace, not
in the project.

Embedding a large project on a CPU takes a while, so indexing runs in the
background: it pauses whenever a chat, completion or agent run is waiting on
the model, saves every 20 seconds, and makes what it has searchable at once.
A restart picks up where it stopped. The status bar's database icon shows
progress; click it to update.

## Agent mode

Switch the composer from **Ask** to **Agent** and describe a change. The
engine gives the model these tools: `list_files`, `read_file` (numbered
lines, in ranges), `search_text` (regex), `search_code` (the index),
`edit_file` (replace one exact, unique passage), `write_file` (create or
rewrite a file) and `run_command` (120 s limit, output tail). Every edit opens a diff
and waits for **Apply** or **Reject**. Commands that only read, build, test
or lint (`git status`, `git diff`, `cargo test`, `npm test`, `pytest`, `tsc`,
`ls`, `grep`, ...) run at once; anything else (deleting files, installs,
network tools, `git commit`/`push`/`reset`, writing files with `>`, nested
`$(...)`) waits for **Run**, **Always allow** or **Skip**. **Always allow**
adds the command's prefix (e.g. `npm install`) to the workspace's
`codebapu.agent.allowedCommands`, so it never asks for it again; you can also
edit that list by hand. Set `codebapu.agent.commandApproval` to `always` to be
asked every time. The agent changes files with its edit tools, not the shell:
`write_file` creates a file or rewrites a whole one, as a reviewable diff. Steps show in the chat as they happen; **Stop** ends the run.
To skip the review of edits, tick **auto-apply edits** next to the mode
switch (`codebapu.agent.autoApproveEdits`): each edit is then applied at once
and shown in the chat with **View diff** and **Undo** (Undo restores the file
if it still holds what the agent wrote). With auto-apply on, file commands
inside the workspace (`del`, `mkdir`, `copy`, `move`, `echo > file`) also run
without asking, and so do fixers and formatters (`cargo clippy --fix`,
`cargo fmt`, `eslint --fix`, `prettier --write`, `black`...); paths outside
it, `..`, and the `.git` folder still ask. The
agent reads unsaved editor text, stops after `codebapu.agent.maxSteps` (100;
`0` for no limit) tool-calling turns, and refuses a call repeated three times unchanged. Its
`get_problems` tool reads the editor's Problems (compiler and linter results),
so it can check an edit without a full build.

When a run changes files, a card lists them with **Review all changes** (one
multi-file diff of everything the run did) and **Undo all** (restores every
file, newest edit first, leaving alone any file changed since).

Agent mode needs a model that calls tools reliably. `qwen3-coder:30b` fixed a
failing test end to end in testing; `qwen2.5-coder:7b` often describes the
fix instead of making it. Set `codebapu.agent.model` to use a different model
for the agent than for chat.

## Inline completions

Ghost text as you type: **Tab** accepts, **Esc** dismisses, **Alt+\\** asks
for one now. After a pause in typing (`codebapu.completions.debounceMs`,
300 ms) the shim sends up to 6,000 characters before the cursor and 2,000
after it. The engine then:

- completes just the rest of the line when code follows the cursor on it,
  otherwise up to 16 lines;
- trims the answer where the model starts repeating code that already follows
  the cursor (a closing `}` with the same indentation, or a `)` the answer did
  not open);
- caches recent answers, and cancels a request as soon as you type again.

Up to three other open files in the same language go with each request, those
the code names first, then visible editors. Qwen coder models get them in
their repository format (`<|file_sep|>` sections), so a completion can call a
function defined in another file.

The completion model is chosen separately from the chat model: the smallest
model rated good that can fill in the middle (Ollama's `insert` capability),
because completions must be fast. On a CPU-only machine with only a large one
installed, CodeBapu suggests `ollama pull qwen2.5-coder:1.5b`. The status bar
item shows the model and a spinner while it works; click it to turn
completions off, change the model, or refresh after pulling one.

## Hardware-aware model selection

The engine reads the machine (RAM, CPU, NVIDIA GPUs via `nvidia-smi`, AMD
and Intel Arc GPUs from the Windows display-adapter registry or Linux sysfs,
Apple Silicon unified memory; integrated GPUs count as CPU; on Windows on Arm
it reports the real CPU even when the engine runs under x64 emulation), and
asks Ollama for each model's size, architecture (`/api/show`) and what is
loaded now (`/api/ps`). Each model is rated:

| Rating | Rule |
|---|---|
| ✓ good | fits in 90% of GPU memory, or uses at most half the RAM |
| ⚠ tight | uses 50–80% of the RAM |
| ✕ too big | over 80% of the RAM |

Memory needed is the file size, plus the attention cache for the context the
model runs with (layers × key-value heads × head size × 2 × 2 bytes per token,
at the model's `num_ctx` or Ollama's default 4,096), plus 0.5 GB for the
runtime. When the architecture is unknown, 5% stands in for the cache. With `codebapu.model` empty, CodeBapu uses the largest coding model
rated good. The chat's model menu marks each model, the line under the input
says why the current one was picked, and **CodeBapu: Hardware Report** shows
the full reasoning plus whether loaded models are really on the GPU or CPU.
OpenAI-compatible servers do not report sizes, so their models are rated
unknown.

## Packaging

`editors/vscode/bin/` holds the engine for a platform-specific VSIX. On
Windows on Arm, a native engine (several times faster than x64 under
emulation) builds with [llvm-mingw](https://github.com/mstorsjo/llvm-mingw):

```sh
rustup target add aarch64-pc-windows-gnullvm
export CC_aarch64_pc_windows_gnullvm=aarch64-w64-mingw32-clang
export AR_aarch64_pc_windows_gnullvm=llvm-ar
export CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER=aarch64-w64-mingw32-clang
cargo build --release --target aarch64-pc-windows-gnullvm -p codebapu-server
cp target/aarch64-pc-windows-gnullvm/release/codebapu.exe editors/vscode/bin/
cd editors/vscode && npx @vscode/vsce package --target win32-arm64 --allow-missing-repository
code --install-extension codebapu-win32-arm64-0.1.0.vsix
```

Other targets work the same way (`--target win32-x64`, `linux-x64`,
`darwin-arm64`, ...) with that platform's engine in `bin/`.

`.github/workflows/release.yml` does this for every platform on a `v*` tag:
Windows x64 and Arm64, Linux x64 and Arm64, macOS Arm64 and Intel. It attaches
the VSIX files to the GitHub release and, with a `VSCE_PAT` secret (a
Marketplace token for the `codebapu` publisher), publishes them to the VS Code
Marketplace. `ci.yml` runs Clippy and the tests on all three systems.

## Other editors

The engine knows nothing about VS Code. `editors/neovim` is a Lua front end
to the same binary: chat, inline edits, Agent mode with approvals in diff
tabs, completion at the cursor and commit messages. See its README.

## Roadmap

1. JetBrains front end.
2. Signed builds (Windows Authenticode, macOS notarization).
3. Inline completions in Neovim as ghost text, not only on demand.

## License

MIT. See [LICENSE](LICENSE).
