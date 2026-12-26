# CodeBapu

**Your Code. Your AI. Your Machine.** An offline-first AI coding assistant for VS Code. Everything runs on your computer, through [Ollama](https://ollama.com) or any OpenAI-compatible local server (LM Studio, llama.cpp). Nothing is sent anywhere unless you allow a remote endpoint.

![CodeBapu chat, inline completions and an inline edit](images/demo.gif)

*Real time, on a laptop CPU with no GPU: `qwen2.5-coder:7b` for chat and edits, `qwen2.5-coder:1.5b` for completions.*

## Features

- **Chat** in the right sidebar. The open file, or your selection, is attached when the file chip is on. Chats are saved per workspace.

  ![Chat in the right sidebar with the selected lines attached](images/chat.png)

- **@-mentions**: type `@` to attach a file, `@tabs` for every open tab, `@workspace` to search the whole project, `@problems` for errors, `@diff` for your changes, or `@sym:Name` for a function or type.
- **Next-step suggestions**: after each answer, the chat box shows your likely next message as grey text; press *Tab* to use it, or just type something else.
- **Agent mode**: switch the composer to *Agent* and describe a change. CodeBapu reads and searches your code, proposes edits as diffs, and runs commands such as your tests. Read-only, build, test and lint commands run at once; risky ones (deleting, installing, pushing...) wait for you to click *Run*, or *Always allow* to stop asking for that command in this workspace. With *auto-apply edits* on, file commands inside the project (`del`, `mkdir`, `copy`, `echo > file`) run without asking too. Edits wait for *Apply*, unless you tick *auto-apply edits*, which applies them at once with *View diff* and *Undo* in the chat.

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

## Getting started

1. Install [Ollama](https://ollama.com) and pull models, for example:
   ```
   ollama pull qwen2.5-coder:7b        # chat
   ollama pull qwen2.5-coder:1.5b      # completions
   ollama pull embeddinggemma          # workspace search
   ```
   For Agent mode, a model that calls tools well, such as `qwen3-coder:30b`, works best. Set it with `codebapu.agent.model`.
2. Open the CodeBapu view in the secondary (right) sidebar.

If another extension also offers inline completions (for example Continue or Copilot), turn one of them off so they do not compete.

## NVIDIA Nemotron Ultra (cloud)

Run **CodeBapu: Use NVIDIA Nemotron Ultra (cloud, API key)** and paste a key from [build.nvidia.com](https://build.nvidia.com). Chat and Agent mode then use `nvidia/nemotron-3-ultra-550b-a55b` on NVIDIA's servers, while inline completions and workspace search keep running on local Ollama, so your code is only sent when you chat. Nemotron answers directly, without thinking first; turn thinking on with `codebapu.nvidia.thinking` for hard problems. **CodeBapu: Switch Provider** (or the bottom of the chat's model menu) takes you back to local models.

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
