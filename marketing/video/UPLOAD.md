# Posting the CodeBapu videos

Rendered files (in `out/`, not committed):

| File | Use |
|---|---|
| `codebapu-youtube.mp4` | YouTube, 1920×1080, ~1:39 |
| `youtube/codebapu-youtube.srt` | YouTube captions (upload under *Subtitles*) |
| `codebapu-reel.mp4` | Instagram Reels, YouTube Shorts, TikTok, LinkedIn, X: 1080×1920, ~30 s, captions burned in |

Re-render after changing `script.json` or `scenes.html`:

```
python tts.py            # narration + timings (needs internet for the neural voice)
node render.js reel
node render.js youtube
node render.js youtube --preview 10,30   # still frames to check a change
```

## AI disclosure

The narration is an AI voice (Microsoft neural TTS) and the visuals are animated recreations of CodeBapu's UI.
- **YouTube:** when uploading, under *Altered or synthetic content*, answer **Yes** (it uses a synthetic voice). Saying so in the description builds trust too.
- **Instagram/TikTok:** turn on the **AI-generated** label (Instagram: *Advanced settings → AI label*; TikTok: *More options → AI-generated content*).

## YouTube

**Title** (pick one):
- CodeBapu: a free AI coding assistant that runs 100% on your machine
- Offline AI coding in VS Code: CodeBapu (free, open source, Ollama)

**Description:**

```
CodeBapu is a free, open-source AI coding assistant for VS Code that runs models locally with Ollama: your code never leaves your machine.

• Picks models that fit your GPU and memory
• Chat with your codebase (@workspace, files, symbols)
• Local code completions: press Tab
• Ctrl+I inline edits with a reviewable diff
• Agent mode: reads, edits and runs your tests; risky commands ask first
• Suggests your next step
• Offline with Ollama, or NVIDIA Nemotron Ultra in the cloud with your own key; switch back in one click
• Rust engine · Windows, macOS, Linux · x64 and ARM

Install: search "CodeBapu" in VS Code, or
https://marketplace.visualstudio.com/items?itemName=sarvaiya.codebapu
Source (MIT): https://github.com/joravar/codebapu

Chapters
0:00 CodeBapu: AI that stays on your machine
0:24 Models that fit your hardware & chat
0:40 Local completions & Ctrl+I edits
0:53 Agent mode
1:12 Ollama offline or Nemotron Ultra in the cloud

This video was made with AI: synthetic narration and animated UI recreations.

#vscode #ollama #localllm #ai #coding #opensource
```

**Tags:** codebapu, vs code extension, offline ai, local llm, ollama, ai coding assistant, copilot alternative, open source, privacy, rust

**Thumbnail idea:** the orange CodeBapu icon left, big text right: "AI coding. 100% offline." Make it with a still: `node render.js youtube --preview 6` and add the text in any editor.

## Reel / Shorts / TikTok

**Caption:**

```
An AI coding assistant that never leaves your machine 🔒
CodeBapu: free, open source, runs on your GPU with Ollama.
Search "CodeBapu" in VS Code 👇
#vscode #ai #coding #programming #ollama #opensource #developer #localllm
```

Post with trending but quiet background music from the app's own library if you like; the narration is already mixed in.
