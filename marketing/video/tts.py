"""Generates the narration for each video format with a neural voice.

For every scene: an MP3 from edge-tts with word timings. Then one WAV per
format with the scenes back to back (plus a short pause after each), and
timeline.json with each scene's start, duration and caption words.

    python tts.py            # both formats
    python tts.py reel       # one format
"""

import asyncio
import json
import subprocess
import sys
from pathlib import Path

import edge_tts

HERE = Path(__file__).parent
OUT = HERE / "out"
LEAD_IN = 0.5  # silence before the first line
GAP = 0.7  # pause after each scene's line
TAIL = 1.5  # time to linger on the last scene


def duration(path: Path) -> float:
    r = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(path)],
        capture_output=True, text=True, check=True,
    )
    return float(r.stdout.strip())


async def speak(text: str, voice: str, rate: str, mp3: Path) -> list[dict]:
    """Writes the audio and returns the words with their times in seconds.
    The service sometimes drops a connection: retry a few times."""
    for attempt in range(5):
        try:
            return await speak_once(text, voice, rate, mp3)
        except edge_tts.exceptions.EdgeTTSException as e:
            if attempt == 4:
                raise
            print(f"    voice service hiccup ({type(e).__name__}), retrying…")
            await asyncio.sleep(2 * (attempt + 1))
    raise AssertionError("unreachable")


async def speak_once(text: str, voice: str, rate: str, mp3: Path) -> list[dict]:
    words = []
    comm = edge_tts.Communicate(text, voice, rate=rate, boundary="WordBoundary")
    with mp3.open("wb") as f:
        async for chunk in comm.stream():
            if chunk["type"] == "audio":
                f.write(chunk["data"])
            elif chunk["type"] == "WordBoundary":
                words.append({
                    "text": chunk["text"],
                    "start": chunk["offset"] / 1e7,
                    "end": (chunk["offset"] + chunk["duration"]) / 1e7,
                })
    return words


async def build(name: str, fmt: dict, voice: str, rate: str) -> None:
    folder = OUT / name
    folder.mkdir(parents=True, exist_ok=True)
    timeline = []
    t = LEAD_IN
    parts = []
    for i, scene in enumerate(fmt["scenes"]):
        mp3 = folder / f"scene{i:02}.mp3"
        words = await speak(scene["say"], voice, rate, mp3)
        spoken = duration(mp3)
        last = i == len(fmt["scenes"]) - 1
        length = spoken + (TAIL if last else GAP) + (LEAD_IN if i == 0 else 0)
        start = 0.0 if i == 0 else t
        voice_at = LEAD_IN if i == 0 else 0.0
        timeline.append({
            **scene,
            "start": round(start, 3),
            "duration": round(length, 3),
            "words": [{**w, "start": round(start + voice_at + w["start"], 3), "end": round(start + voice_at + w["end"], 3)} for w in words],
        })
        parts.append((mp3, voice_at, length))
        t = start + length
        print(f"  {name} scene {i}: {scene['type']:<10} {length:5.2f}s")

    # One track: each scene's audio, delayed to its start, padded to its length.
    wav = folder / "narration.wav"
    inputs, filters = [], []
    for i, (mp3, delay, length) in enumerate(parts):
        inputs += ["-i", str(mp3)]
        filters.append(
            f"[{i}:a]aresample=48000,adelay={int(delay * 1000)}:all=1,apad,atrim=0:{length:.3f}[a{i}]"
        )
    filters.append("".join(f"[a{i}]" for i in range(len(parts))) + f"concat=n={len(parts)}:v=0:a=1[out]")
    subprocess.run(
        ["ffmpeg", "-y", "-v", "error", *inputs, "-filter_complex", ";".join(filters), "-map", "[out]", "-ac", "2", str(wav)],
        check=True,
    )
    total = sum(p[2] for p in parts)
    (folder / "timeline.json").write_text(json.dumps({
        "width": fmt["width"], "height": fmt["height"], "captions": fmt["captions"],
        "duration": round(total, 3), "scenes": timeline,
    }, indent=1), encoding="utf-8")
    write_srt(folder / f"codebapu-{name}.srt", timeline)
    print(f"  {name}: {total:.1f}s of narration")


def write_srt(path: Path, timeline: list[dict]) -> None:
    """Captions for uploading to YouTube: a few words per line."""
    def stamp(s: float) -> str:
        ms = int(round(s * 1000))
        return f"{ms // 3600000:02}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02},{ms % 1000:03}"

    cues = []
    for scene in timeline:
        words = scene["words"]
        for i in range(0, len(words), 7):
            group = words[i:i + 7]
            cues.append((group[0]["start"], group[-1]["end"], " ".join(w["text"] for w in group)))
    path.write_text(
        "\n".join(f"{n}\n{stamp(a)} --> {stamp(b)}\n{text}\n" for n, (a, b, text) in enumerate(cues, 1)),
        encoding="utf-8",
    )


async def main() -> None:
    script = json.loads((HERE / "script.json").read_text(encoding="utf-8"))
    wanted = sys.argv[1:] or list(script["formats"])
    for name in wanted:
        await build(name, script["formats"][name], script["voice"], script["rate"])


if __name__ == "__main__":
    asyncio.run(main())
