# CodeBapu for Neovim

A thin Lua front end to the CodeBapu engine, the same Rust binary the VS Code
extension uses. It needs Neovim 0.10 or newer.

## Install

1. Build the engine (`cargo build --release` in the repository) and put
   `target/release/codebapu` on your `PATH`, or pass its path to `setup`.
2. Add this folder to your plugin manager, e.g. with lazy.nvim:

   ```lua
   {
     dir = '/path/to/codebapu/editors/neovim',
     config = function()
       require('codebapu').setup({
         -- engine = '/path/to/codebapu',
         -- model = 'qwen2.5-coder:7b',          -- default: the hardware recommendation
         -- provider = { kind = 'ollama', endpoint = 'http://localhost:11434' },
       })
     end,
   }
   ```

## Commands

| Command | What it does |
| --- | --- |
| `:CodeBapuChat [question]` | Ask in a chat window on the right; with a range (`:'<,'>CodeBapuChat`) the lines are attached |
| `:CodeBapuEdit [instruction]` | Rewrite the selected lines, or write code below the cursor; `u` undoes it |
| `:CodeBapuAgent [task]` | Agent mode: reads, searches, edits and runs commands; every edit opens a diff tab and asks; risky commands ask |
| `:CodeBapuStop` | Stop the running chat or agent |
| `:CodeBapuNew` | Start a new chat |
| `:CodeBapuCommitMessage` | Write a commit message for the staged changes (into the `gitcommit` buffer, or the clipboard) |
| `<M-\>` in insert mode | Complete at the cursor |

The working directory is indexed in Neovim's cache folder, for the agent's
`search_code` tool. Project rules in `.codebapu/rules.md` or `AGENTS.md` apply
here too.
