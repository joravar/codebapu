# Roadmap

CodeBapu's aim: the local AI coding assistant that sets itself up for your hardware and works with the models you can run. What's next, roughly in order:

## Now
- First-run setup: install or start Ollama, and download models picked for your RAM and GPU
- Agent mode that stops when it is stuck, and warns when the model is too small to be reliable
- Larger context for Agent mode, sized to your memory

## Next
- **Checkpoints:** restore the workspace to any point in an agent run
- **Plan mode:** a read-only mode where the agent proposes a plan before it edits
- **MCP client:** use Model Context Protocol servers as tools
- **Per-category auto-approve:** reads, edits and commands, each on its own toggle
- **Updatable model picks:** refresh the recommended models without a new release

## Later
- Appear as a model provider in VS Code's own chat
- Neovim front end on the same engine (started in `editors/neovim`)

Ideas and votes: [Discussions](https://github.com/joravar/codebapu/discussions). Want to help? Look for [good first issue](https://github.com/joravar/codebapu/labels/good%20first%20issue).
