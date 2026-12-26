# Changelog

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
