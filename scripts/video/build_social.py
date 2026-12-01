#!/usr/bin/env python3
"""A short square clip for X (and other feeds) from the feature tour frames.

Reads the clean frames and timings that build_tour.py leaves in its output
folder (seq/, tour_map.json) and cuts a ~50 s, 1080x1080 clip: one short
headline per beat over a framed, slowly zooming crop of the app. It is made to
work muted: the headline carries the message.

    python3 scripts/video/build_social.py --tour <build_tour --out> --out <folder>
"""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import BRAND, LOGO, NAVY, NAVY2, SANS, SERIF, SKY, mix_voice, narrate, page, render  # noqa: E402

FPS = 30
S = 1080
APP = (40, 300, 1000, 750)  # x, y, w, h of the app window (4:3)
RADIUS = 22
XFADE = 6

# chapter, caption index, offset into that caption (s; negative: from its end), duration (s), playback speed,
# crop at start and end as (x, y, width) in 1920x1080 source pixels (height = width * 3/4),
# headline (an <em> part is highlighted).
BEATS = [
    ("02-jobs", 0, 0.4, 3.2, 1.0, (0, 0, 1440), (120, 40, 1300), "Switching PMS or CRS vendors? <em>Migrate through their APIs.</em>"),
    ("03-upload", 2, 0.0, 3.6, 1.0, (240, 60, 1440), (330, 120, 1200), "Upload a file. <em>The template is picked for you.</em>"),
    ("03-upload", 4, 0.0, 3.4, 1.0, (240, 60, 1440), (330, 160, 1200), "Every record is checked <em>before anything is sent.</em>"),
    ("07-designer", 1, 1.2, 4.0, 1.0, (240, 180, 1160), (300, 220, 1040), "Link file fields to API fields. <em>See every value.</em>"),
    ("07-designer", 4, -4.4, 4.0, 1.0, (100, 150, 1000), (150, 220, 880), "One field can feed many. <em>Add a step on any link.</em>"),
    ("07-designer", 8, 0.3, 3.6, 1.0, (480, 40, 1440), (640, 80, 1280), "Python steps, sandboxed. <em>Encryption built in.</em>"),
    ("02-jobs", 2, 0.0, 3.6, 1.0, (200, 150, 1200), (300, 230, 1000), "Parallel jobs <em>share each API's rate limit.</em>"),
    ("04-job-page", 6, 0.2, 3.6, 1.0, (480, 0, 1440), (480, 40, 1300), "See exactly <em>what was sent and what came back.</em>"),
    ("05-edit-retry", 3, 0.0, 4.2, 1.6, (480, 0, 1440), (480, 60, 1240), "A record failed? <em>Fix it and retry.</em>"),
    ("06-exceptions", 1, 0.5, 3.6, 1.0, (0, 40, 1440), (100, 100, 1240), "Exceptions grouped by cause. <em>Fix once.</em>"),
    ("10-packages", 5, 0.3, 3.6, 1.0, (420, 200, 1100), (540, 270, 900), "Packages and plans run <em>in dependency order.</em>"),
    ("04-job-page", 9, 0.2, 3.4, 1.0, (240, 40, 1440), (300, 100, 1240), "Reconcile <em>what the destination actually holds.</em>"),
    ("13-executive", 1, 0.2, 3.4, 1.0, (0, 0, 1440), (120, 60, 1240), "Leadership gets <em>a read-only progress view.</em>"),
    ("14-activity", 2, 0.4, 3.4, 1.0, (480, 60, 1440), (600, 100, 1280), "Every action audited, <em>before and after.</em>"),
]
END_SECS = 4.2


def chrome_html(headline: str) -> str:
    x, y, w, h = APP
    css = f"""
body{{background:radial-gradient(900px 700px at 90% 105%,{BRAND} 0%,rgba(30,64,175,0) 70%),
  linear-gradient(150deg,{NAVY} 0%,{NAVY2} 100%)}}
.brand{{position:fixed;left:48px;top:34px;display:flex;align-items:center;gap:12px;font:700 27px {SERIF};color:#e8eeff}}
.brand .logo{{width:40px;height:40px;border-radius:10px}}
h1{{position:fixed;left:48px;right:48px;top:96px;height:190px;display:flex;align-items:center;
  font:700 58px/1.12 {SANS};letter-spacing:-.01em;color:#fff}}
h1 em{{font-style:normal;color:{SKY}}}
.win{{position:fixed;left:{x}px;top:{y}px;width:{w}px;height:{h}px;border-radius:{RADIUS}px;background:#fff;
  box-shadow:0 18px 50px rgba(0,0,10,.45),0 0 0 2px rgba(147,180,255,.35)}}"""
    body = (f'<div class="brand"><span class="logo">{LOGO}</span>Migration Platform</div>'
            f'<h1><span>{headline}</span></h1><div class="win"></div>')
    return page(body, css, S, S)


def end_html() -> str:
    css = f"""
body{{background:radial-gradient(900px 700px at 90% 105%,{BRAND} 0%,rgba(30,64,175,0) 70%),
  linear-gradient(150deg,{NAVY} 0%,{NAVY2} 100%)}}
.c{{position:fixed;left:80px;right:80px;top:250px}}
.logo{{width:120px;height:120px;border-radius:28px}}
h1{{font:700 104px/1.05 {SERIF};margin:46px 0 30px}}
p{{font:400 46px/1.3 {SANS};color:#d5e0ff}}
.tags{{margin-top:46px;font:500 30px/1.5 {SANS};color:{SKY}}}"""
    body = (f'<div class="c"><span class="logo">{LOGO}</span><h1>Migration Platform</h1>'
            '<p>Move data from one system to another, through its APIs.</p>'
            '<div class="tags">One vendor\'s PMS or CRS to another\'s · retries · reconciliation · audit trail</div></div>')
    return page(body, css, S, S)


def ease(p: float) -> float:
    return p * p * (3 - 2 * p)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--tour", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--preview", action="store_true", help="only write the middle frame of each beat")
    ap.add_argument("--tts-python", help="Python with kokoro-onnx: adds an AI voice-over")
    ap.add_argument("--tts-models", type=Path, help="folder with kokoro-v1.0.onnx and voices-v1.0.bin")
    args = ap.parse_args()
    tmap = json.loads((args.tour / "tour_map.json").read_text())
    seq = args.tour / "seq"
    work = args.out / "work-social"
    work.mkdir(parents=True, exist_ok=True)

    jobs = [{"out": str(work / f"chrome-{i:02d}.png"), "w": S, "h": S, "html": chrome_html(b[7])} for i, b in enumerate(BEATS)]
    jobs.append({"out": str(work / "end.png"), "w": S, "h": S, "html": end_html()})
    for j in jobs:
        Path(j["out"]).unlink(missing_ok=True)
    render(jobs, work)

    x0, y0, w, h = APP
    mask = Image.new("L", (w, h), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, w - 1, h - 1), RADIUS, fill=255)
    mask = mask.filter(ImageFilter.GaussianBlur(0.6))

    voice: dict[str, float] = {}
    if args.tts_python:
        lines = [{"id": f"x-{i:02d}", "text": b[7]} for i, b in enumerate(BEATS)]
        lines.append({"id": "x-end", "text": "Migration Platform. Move data from one system to another, through its APIs."})
        voice = narrate(lines, work / "voice", args.tts_python, args.tts_models, speed=1.1)
    beat_frames = [round(max(b[3], voice.get(f"x-{i:02d}", 0) + 0.6) * FPS) for i, b in enumerate(BEATS)]
    end_frames = round(max(END_SECS, voice.get("x-end", 0) + 1.2) * FPS)
    total = sum(beat_frames) + end_frames
    placements: list[tuple[str, float]] = []
    composed: list[Image.Image | None] = []
    out_seq = work / "seq"
    shutil.rmtree(out_seq, ignore_errors=True)
    out_seq.mkdir(parents=True)
    n_out = 0

    def bar(im: Image.Image, n: int) -> Image.Image:
        d = ImageDraw.Draw(im)
        d.rectangle((0, S - 8, S, S), fill=(19, 38, 94))
        d.rectangle((0, S - 8, int(S * (n + 1) / total), S), fill=(147, 180, 255))
        return im

    prev_last: Image.Image | None = None
    for bi, (cid, ci, off, dur, speed, c0, c1, _) in enumerate(BEATS):
        ch = tmap["chapters"][cid]
        cap = ch["captions"][ci]
        # A negative offset counts back from the end of the caption.
        g0 = (cap["end"] if off < 0 else cap["start"]) + round(off * FPS)
        chrome = Image.open(work / f"chrome-{bi:02d}.png").convert("RGB")
        nf = beat_frames[bi]
        if voice:
            placements.append((f"x-{bi:02d}", n_out / FPS + 0.2))
        picks = range(nf // 2, nf // 2 + 1) if args.preview else range(nf)
        for k in picks:
            g = min(ch["rec_end"] - 1, g0 + round(k * speed))
            src = Image.open(seq / f"{g + 1:06d}.jpg").convert("RGB")
            p = ease(k / max(1, nf - 1))
            cx, cy, cw = (c0[i] + (c1[i] - c0[i]) * p for i in range(3))
            ch_ = cw * 3 / 4
            cx, cy = min(max(0, cx), 1920 - cw), min(max(0, cy), 1080 - ch_)
            crop = src.resize((w, h), Image.LANCZOS, box=(cx, cy, cx + cw, cy + ch_))
            frame = chrome.copy()
            frame.paste(crop, (x0, y0), mask)
            if args.preview:
                frame.save(args.out / f"beat-{bi:02d}.jpg", quality=90)
                continue
            if k < XFADE and prev_last is not None:
                frame = Image.blend(prev_last, frame, (k + 1) / (XFADE + 1))
            bar(frame, n_out).save(out_seq / f"{n_out + 1:06d}.jpg", quality=94)
            n_out += 1
            if k == nf - 1:
                prev_last = frame
    if args.preview:
        return 0
    end = Image.open(work / "end.png").convert("RGB")
    if voice:
        placements.append(("x-end", n_out / FPS + 0.35))
    for k in range(end_frames):
        frame = Image.blend(prev_last, end, (k + 1) / (XFADE + 1)) if k < XFADE and prev_last else end.copy()
        bar(frame, n_out).save(out_seq / f"{n_out + 1:06d}.jpg", quality=94)
        n_out += 1

    def encode(video: Path, audio: list[str], afilter: str) -> None:
        subprocess.run([
            "ffmpeg", "-y", "-loglevel", "error", "-framerate", str(FPS), "-i", str(out_seq / "%06d.jpg"), *audio,
            "-filter_complex", "[0:v]format=yuv420p[v]" + afilter, "-map", "[v]", "-map", "[a]", "-c:v", "libx264", "-preset", "slow", "-crf", "19", "-profile:v", "high",
            "-r", str(FPS), "-c:a", "aac", "-b:a", "160k", "-t", f"{n_out / FPS:.3f}", "-movflags", "+faststart", str(video)], check=True)
        print(f"{video}: {n_out / FPS:.1f} s")

    silent = ["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"]
    if voice:
        wav = work / "voice-track.wav"
        mix_voice(placements, work / "voice", n_out / FPS, wav)
        encode(args.out / "migration-platform-x.mp4", ["-i", str(wav)],
               ";[1:a]loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[a]")
        encode(args.out / "migration-platform-x-no-voice.mp4", silent, ";[1:a]anull[a]")
    else:
        encode(args.out / "migration-platform-x.mp4", silent, ";[1:a]anull[a]")
    return 0


if __name__ == "__main__":
    sys.exit(main())
