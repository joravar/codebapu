# Changelog

## 0.1.6

- **NVIDIA works on the first message again:** NVIDIA lists Nemotron 3 Ultra but does not serve it to every API key, which answered `HTTP 404 ... Not found for account`. The default is now Nemotron 3.5 Super (`nvidia/nemotron-3.5-super-vl-120b-a12b`).
- **Automatic fallback:** if NVIDIA does not serve the chosen model to your key, CodeBapu switches to another Nemotron model, tells you once, and keeps using it for the session. Chat, Agent mode and Ctrl+I edits all get this.
- The NVIDIA command and menu entries are now called *NVIDIA Nemotron*, without "Ultra".

## 0.1.5

- **Guided setup:** run *CodeBapu: Set Up Local Models*, or click *Set up local models* in the chat. It finds, starts or installs Ollama, then downloads a chat, completion and search model picked for your RAM and GPU. You see the sizes first, and a progress bar while they download.
- **Get started guide:** a four-step walkthrough. Its steps tick themselves off as you finish them.
- **Status bar:** a CodeBapu item opens the chat. It shows *Set up CodeBapu* while something is missing.
- **Agent mode stops when it is stuck:** after the same command fails twice, or three commands fail with no edit in between. It shows the last error and asks you how to go on.
- **Larger context for Agent mode:** with Ollama, each run uses up to a 32K context, as much as fits your memory, instead of Ollama's 4K default, which cut agent prompts short without warning.
- **Agent-mode warning:** with a model under 14B, or one without native tool calls, CodeBapu says so once. If a bigger installed model fits, one click makes it the Agent-mode model; otherwise it offers NVIDIA's cloud.
- **Hardware report:** a new *Good for* column shows which models can do completions and Agent mode.
- **Import rules from other assistants:** brings in rules from Continue, Cline, Roo Code, Kilo Code, Cursor, Windsurf and Copilot, and the Ollama models from Continue's config.
- **Rating prompt:** CodeBapu asks for a rating once, after a week and ten kept completions or edits. The counts stay on your machine.
- **Marketplace listing:** a clearer name and description, a privacy table, and a section for people coming from Continue, Roo Code or Tabby.

## 0.1.4

- The Marketplace page shows the extension at work: a demo GIF and screenshots.

## 0.1.3

- Installs on VS Code 1.106 and later (was 1.150).
- Also published to Open VSX, for Cursor, Windsurf and VSCodium.

## 0.1.2

- With auto-apply edits on, fixers and formatters (`cargo clippy --fix`, `cargo fmt`, `eslint --fix`, `prettier --write`, `black`, `ruff`, `go fmt`...) run without asking, like other edits.
- Commands with `|`, `&&` or `>` inside quotes (e.g. `cargo check 2>&1 | grep -E "(warning|error)"`) no longer ask for approval by mistake.
- Ghost text in the chat box: after each answer, CodeBapu suggests your likely next message; press Tab to use it (`codebapu.chat.suggestNext`).

## 0.1.1

- Agent mode asks before fewer commands, like Claude Code: with auto-apply edits on, file commands inside the workspace (`del`, `mkdir`, `copy`, `move`, `echo > file`) run without asking.
- New **Always allow** button on command approvals: stops asking for that command (e.g. `npm install`) in the workspace.
- The agent can rewrite a whole existing file as a reviewable diff, and no longer edits files through the shell.
- The agent's step limit is now 100 by default (`0` for no limit).
- A missing API key now offers **Set API Key** or **Use Offline Models** instead of only an error.

## 0.1.0

First release.

- Chat with local models through Ollama, or any OpenAI-compatible server; optional NVIDIA cloud models with your own API key.
- Hardware report: picks models that fit your GPU or RAM.
- Inline code completions from a small local model.
- Inline edits (Ctrl+I) with Accept / Reject / Diff, plus Fix, Explain, Add docs and Write tests actions.
- Workspace index with semantic search and @-mentions (@workspace, @tabs, @diff, @problems, files and symbols).
- Agent mode: reads, searches, edits and runs commands; safe commands run at once, risky ones ask first.
- Commit messages and change review from your git diff.
