# Run models on this machine

CodeBapu runs AI models locally through **Ollama**, a free model server. Nothing you type or any code it reads leaves this computer.

**Set up local models** checks whether Ollama is installed and running:

- **Not installed:** CodeBapu shows the install command (`winget` on Windows, the official script on Linux) and runs it in a terminal you can watch. On macOS it opens the download page.
- **Installed but stopped:** CodeBapu starts it.

Prefer not to install anything yet? **Try NVIDIA cloud** uses NVIDIA's hosted Nemotron models with your own free API key from build.nvidia.com. Chats then go to NVIDIA, while completions and search stay local.
