# Models picked for your hardware

CodeBapu reads your RAM and GPU and picks:

| Role | Typical pick | Why |
|---|---|---|
| Chat and edits | `qwen2.5-coder:7b` (4.7 GB) on a laptop, `qwen3-coder:30b` on a 24 GB GPU | The largest coder that runs comfortably |
| Completions | `qwen2.5-coder:1.5b` (1 GB) | Small enough to answer while you type |
| Workspace search | `embeddinggemma` (0.6 GB) | Search the project by meaning |

You see the list and the total size before anything downloads. **CodeBapu: Hardware Report** explains each rating.

**Agent mode** needs a 14B+ model that calls tools well. On a machine without a big GPU, CodeBapu says so and offers NVIDIA's cloud models for Agent mode only.
