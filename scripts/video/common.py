"""Shared look for the feature video and the social clip: colours, fonts, HTML."""
from __future__ import annotations

import html
import json
import os
import subprocess
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
NAVY = "#0b1638"
NAVY2 = "#13265e"
BRAND = "#1e40af"
SKY = "#93b4ff"
SANS = "Ubuntu, 'Liberation Sans', sans-serif"
SERIF = "P052, 'Palatino Linotype', Palatino, Georgia, serif"

LOGO = (
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" '
    'stroke-linejoin="round"><rect width="8" height="8" x="3" y="3" rx="2"/><path d="M7 11v4a2 2 0 0 0 2 2h4"/>'
    '<rect width="8" height="8" x="13" y="13" rx="2"/></svg>'
)


def esc(s: str) -> str:
    return html.escape(s, quote=True)


def page(body: str, css: str, w: int, h: int, bg: str = "transparent") -> str:
    return f"""<!doctype html><html><head><meta charset="utf-8"><style>
*{{box-sizing:border-box;margin:0;padding:0}}
html,body{{width:{w}px;height:{h}px;background:{bg};overflow:hidden;-webkit-font-smoothing:antialiased}}
body{{font-family:{SANS};color:#fff}}
.logo{{display:inline-grid;place-items:center;border-radius:14px;background:rgba(147,180,255,.18);
  box-shadow:inset 0 0 0 1.5px rgba(147,180,255,.45);color:{SKY}}}
.logo svg{{width:55%;height:55%}}
{css}</style></head><body>{body}</body></html>"""


def render(jobs: list[dict], work: Path) -> None:
    """Render HTML jobs to PNG with Chromium (scripts/video/render.cjs)."""
    todo = [j for j in jobs if not Path(j["out"]).exists()]
    if not todo:
        return
    spec = work / "render-jobs.json"
    spec.write_text(json.dumps(todo))
    env = dict(os.environ, NODE_PATH=str(REPO / "apps/web/node_modules"))
    subprocess.run(["node", str(REPO / "scripts/video/render.cjs"), str(spec)], check=True, env=env)


SPOKEN = [
    (r"\.tar\.gz\b", "tar dot G Z"), (r"\.zip\b", "zip"), (r"\.py\b", "dot P Y"),
    (r"\bUAT\b", "U A T"), (r"\bCI\b", "C I"), (r"\bCRMs\b", "CRM systems"), (r"\bid\b", "I D"),
    (r"PII-redacted", "P I I redacted"), (r"OpenAI-compatible", "Open A I compatible"),
    (r"\(S3 or MinIO\)", ", S3 or MinIO,"), (r"^\+ Step adds", "The Step button adds"),
    (r"\bcutover\b", "cut-over"), (r"<[^>]+>", ""), (r"→", "to"), (r"·", ","), (r"Files to APIs", "Files to A P Is"),
]


def spoken(text: str) -> str:
    """Caption text as the narrator should say it."""
    import re

    for pat, rep in SPOKEN:
        text = re.sub(pat, rep, text)
    return text


def narrate(lines: list[dict], out: Path, tts_python: str, models: Path, speed: float = 1.08) -> dict[str, float]:
    """Speak each {"id", "text"} line (scripts/video/narrate.py); returns id -> seconds."""
    out.mkdir(parents=True, exist_ok=True)
    spec = out / "lines.json"
    spec.write_text(json.dumps([{"id": l["id"], "text": spoken(l["text"])} for l in lines]))
    subprocess.run([tts_python, str(REPO / "scripts/video/narrate.py"), "--model-dir", str(models),
                    "--jobs", str(spec), "--out", str(out), "--speed", str(speed)], check=True)
    index = json.loads((out / "durations.json").read_text())
    return {l["id"]: index[l["id"]]["secs"] for l in lines}


def mix_voice(placements: list[tuple[str, float]], voice_dir: Path, total_secs: float, wav_out: Path) -> None:
    """Lay each narration line at its start time on one track and save it as WAV."""
    import wave

    import numpy as np

    rate = 24000
    track = np.zeros(int((total_secs + 1) * rate), dtype=np.float32)
    for line_id, start in placements:
        with wave.open(str(voice_dir / f"{line_id}.wav")) as w:
            rate = w.getframerate()
            raw = w.readframes(w.getnframes())
            width = w.getsampwidth()
        data = (np.frombuffer(raw, dtype=np.int16).astype(np.float32) / 32768.0) if width == 2 else \
            np.frombuffer(raw, dtype=np.int32).astype(np.float32) / 2147483648.0
        i = int(start * rate)
        j = min(len(track), i + len(data))
        track[i:j] += data[: j - i]
    pcm = (np.clip(track, -1, 1) * 32767).astype(np.int16)
    with wave.open(str(wav_out), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm.tobytes())
