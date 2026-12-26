# CodeBapu

**Your Code. Your AI. Your Machine.** A free, open-source AI coding assistant that runs on your computer: tab completions, chat, Agent mode and Ctrl+I edits, through [Ollama](https://ollama.com) or any OpenAI-compatible local server (LM Studio, llama.cpp, vLLM). No account, no subscription, no telemetry.

[Source](https://github.com/joravar/codebapu) · [Report a problem](https://github.com/joravar/codebapu/issues) · [Questions and ideas](https://github.com/joravar/codebapu/discussions) · MIT license

> **What you need:** [Ollama](https://ollama.com/download) (free) and about 7 GB of disk for the models. CodeBapu finds or installs Ollama and downloads models that fit your RAM and GPU. On first run, click **Set up local models** in the chat or the *Get started with CodeBapu* guide. Setup takes about 5–15 minutes, depending on your connection. Want to try it before downloading anything? Use NVIDIA's cloud models with your own free key.

![CodeBapu chat, inline completions and an inline edit](images/demo.gif)

*Real time, on a laptop CPU with no GPU: `qwen2.5-coder:7b` for chat and edits, `qwen2.5-coder:1.5b` for completions.*

## Features

- **Chat** in the right sidebar. The open file, or your selection, is attached when the file chip is on. Chats are saved per workspace.

  ![Chat in the right sidebar with the selected lines attached](images/chat.png)

- **@-mentions**: type `@` to attach a file, `@tabs` for every open tab, `@workspace` to search the whole project, `@problems` for errors, `@diff` for your changes, or `@sym:Name` for a function or type.
- **Next-step suggestions**: after each answer, the chat box shows your likely next message as grey text; press *Tab* to use it, or just type something else.
- **Agent mode**: switch the composer to *Agent* and describe a change. CodeBapu reads and searches your code, proposes edits as diffs, and runs commands such as your tests. Read-only, build, test and lint commands run at once; risky ones (deleting, installing, pushing...) wait for you to click *Run*, or *Always allow* to stop asking for that command in this workspace. With *auto-apply edits* on, file commands inside the project (`del`, `mkdir`, `copy`, `echo > file`) run without asking too. Edits wait for *Apply*, unless you tick *auto-apply edits*, which applies them at once with *View diff* and *Undo* in the chat. If commands keep failing, the agent stops and asks you instead of guessing again. Agent mode works best with a model of about 14B parameters or more that calls tools well, such as `qwen3-coder:30b`. With smaller models CodeBapu warns you and suggests a bigger model or NVIDIA's cloud.

  ![Agent mode proposing a new test file as a diff, waiting for Apply](images/agent.png)

- **Inline edits (Ctrl+I)**: describe a change to the selected lines and accept or reject it in place. The lightbulb offers **Fix with CodeBapu** on errors, and **Explain**, **Write tests** and **Add documentation** on a selection.

  ![An inline edit with Accept, Reject and Diff above the changed lines](images/inline-edit.png)

- **Git**: the ✨ button in Source Control writes your commit message; **Review Uncommitted Changes** reviews your diff.
- **Project rules**: put your conventions in `.codebapu/rules.md` (or `AGENTS.md`) and every chat, edit and agent run follows them.
- **Inline completions** as you type, using other open files as context.

  ![Ghost-text completion of a function body](images/completion.png)

- **Workspace index**: built on your machine and stored in VS Code's storage, never in your project. With an embedding model installed (`ollama pull embeddinggemma`) search is semantic; without one it is keyword search.
- **Hardware-aware models**: CodeBapu rates every installed model against your RAM and GPU (NVIDIA, AMD, Intel Arc, Apple Silicon) at its context size, and picks the best fit for chat, completions and search. Run **CodeBapu: Show Hardware Report** to see why.

  ![The hardware report rating each installed model against this machine](images/hardware.png)

## What leaves your machine

| | Local models (default) | NVIDIA cloud (opt-in) |
|---|---|---|
| Your code and chats | Stay on this computer | Chat and Agent messages go to NVIDIA |
| Inline completions | Local | Still local, never sent |
| Workspace index and search | Local, in VS Code's storage | Still local |
| Telemetry and accounts | None | None from CodeBapu; NVIDIA's API key and terms apply |

Endpoints that are not on this machine are refused unless you turn on `codebapu.allowRemote` or choose the NVIDIA provider.

## Getting started

**The easy way:** open the CodeBapu chat (right-hand sidebar, `Ctrl+Alt+B`) and click **Set up local models**, or run **CodeBapu: Set Up Local Models**. It finds, starts or installs Ollama, then shows the models it picked for this machine and their sizes before downloading them.

**By hand:**


1. Install [Ollama](https://ollama.com) and pull models, for example:
   ```
   ollama pull qwen2.5-coder:7b        # chat
   ollama pull qwen2.5-coder:1.5b      # completions
   ollama pull embeddinggemma          # workspace search
   ```
   For Agent mode, a model that calls tools well, such as `qwen3-coder:30b`, works best. Set it with `codebapu.agent.model`.
2. Open the CodeBapu view in the secondary (right) sidebar.

If another extension also offers inline completions (for example Continue or Copilot), turn one of them off so they do not compete.

## Coming from Continue, Roo Code or Tabby?

Continue's extension stopped getting updates in mid-2026, Roo Code shut down in May 2026 and Tabby was archived in December 2026. CodeBapu covers the same local workflow: tab completions from a local model, chat with @-mentions, an approval-based agent and inline edits.

- **CodeBapu: Import Rules from Other Assistants** copies `.clinerules`, `.roo/rules`, `.continue/rules`, `.cursorrules`, `.windsurfrules` and `.github/copilot-instructions.md` into `.codebapu/rules.md`. It also offers to reuse the Ollama models from your `~/.continue/config.yaml`.
- Your Ollama models are used as they are; nothing needs to be downloaded again.
- Turn off the other extension's inline completions so the two do not compete.

## NVIDIA Nemotron (cloud)

Run **CodeBapu: Use NVIDIA Nemotron (cloud, API key)** and paste a key from [build.nvidia.com](https://build.nvidia.com). Chat and Agent mode then use `nvidia/nemotron-3.5-super-vl-120b-a12b` on NVIDIA's servers (or another model from the chat's model menu; if NVIDIA does not serve a model to your key, CodeBapu switches to another Nemotron model and says so), while inline completions and workspace search keep running on local Ollama, so your code is only sent when you chat. Nemotron answers directly, without thinking first; turn thinking on with `codebapu.nvidia.thinking` for hard problems. **CodeBapu: Switch Provider** (or the bottom of the chat's model menu) takes you back to local models.

## Settings

| Setting | What it does |
| --- | --- |
| `codebapu.provider`, `codebapu.endpoint` | Ollama or an OpenAI-compatible server, and its address |
| `codebapu.allowRemote` | Allow an endpoint that is not on this machine (off by default) |
| `codebapu.model` | Chat model; empty follows the hardware recommendation |
| `codebapu.completions.enabled`, `.model`, `.debounceMs` | Inline completions |
| `codebapu.index.enabled`, `.embeddingModel` | Workspace index (`none` for keyword search only) |
| `codebapu.agent.model`, `.maxSteps`, `.autoApproveEdits`, `.commandApproval`, `.allowedCommands` | Agent mode |
| `codebapu.contextLength` | Context length for chats (0: the model's default) |
| `codebapu.local.enabled`, `.endpoint` | Keep completions and search on local Ollama while chat uses the cloud |
| `codebapu.chat.saveHistory` | Save chats for this workspace |

## License

MIT

---

Is CodeBapu useful to you? A short review helps other people find it: [VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=sarvaiya.codebapu&ssr=false#review-details) · [Open VSX](https://open-vsx.org/extension/sarvaiya/codebapu).
