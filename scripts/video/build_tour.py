#!/usr/bin/env python3
"""Assemble the feature tour video from the chapter recordings.

Input: the recordings of apps/web/e2e/feature-video.spec.ts (one folder per
chapter with frames/ and timeline.json). Output, in --out:

- migration-platform-feature-tour.mp4  1920x1080, 30 fps, captions burned in
- migration-platform-feature-tour.srt  the captions as subtitles
- chapters.txt                         chapter start times (YouTube format)
- tour_map.json, seq/                  clean frames and timings (for build_social.py)

    python3 scripts/video/build_tour.py --rec <recordings> --out <folder>
"""
from __future__ import annotations

import argparse
import bisect
import json
import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import BRAND, LOGO, NAVY, NAVY2, SANS, SERIF, SKY, esc, mix_voice, narrate, page, render  # noqa: E402

FPS = 30
W, H = 1920, 1080
FADE = 12  # frames of cross-fade between a card and a recording

CHAPTERS = [
    ("01-sign-in", "Sign in and workspaces", "One workspace per kind of user. Your role decides what you can do."),
    ("02-jobs", "Jobs", "What is running right now, and everything that ran."),
    ("03-upload", "Upload a file", "One dialog starts every job, and checks the whole file before anything is sent."),
    ("04-job-page", "The job page", "Live progress, every record's request and response, and reconciliation."),
    ("05-edit-retry", "Edit and retry", "Fix a failed test record without touching the source file."),
    ("06-exceptions", "Exceptions", "Every record that needs a decision, grouped by cause."),
    ("07-designer", "Template designer", "Link file fields to destination fields, and add steps on the way."),
    ("08-python", "Python library", "Plug-and-play Python functions, versioned and sandboxed."),
    ("09-versions", "Template versions", "Compare versions, roll back with a reason, and see every change."),
    ("10-packages", "Packages, plans and dependencies", "Files that depend on each other run in the right order."),
    ("11-schedules", "Schedules and watched sources", "Pick up new files from a bucket or an SFTP folder automatically."),
    ("12-notifications", "Notifications and SLA targets", "Tell people when work needs them, and when a deadline is at risk."),
    ("13-executive", "Executive overview", "Read-only progress and forecast for leadership."),
    ("14-activity", "Activity", "Who did what, when, and what changed."),
    ("15-releases", "Releases", "Move templates and plans from Development to UAT to Production."),
    ("16-admin", "Administration", "Credentials, data keys, service accounts and the AI provider."),
    ("17-agents", "Agents and automation", "AI agents use the same API through the MCP server, with guardrails."),
    ("18-observability", "Observability", "Metrics, logs and traces, out of the box."),
]

AGENT_CAPTIONS = [
    "Agents and CI pipelines use the same API as people: through the MCP server, as a service account with a scoped key.",
    "They can design and validate templates, dry-run, upload, preflight, start test jobs and read exceptions.",
    "A live job needs a template version a person published. Everything an agent does is in Activity, under its own name.",
]

# Caption text changed after recording: (chapter, caption index) -> text.
CAPTION_OVERRIDES = {
    ("04-job-page", 3): "On the right: records per second against the destination's quota. This demo destination allows one per second.",
}

INTRO_SECS, CARD_SECS, OUTRO_SECS = 5.0, 3.0, 5.0
VOICE_SPEED = 1.12


def read_secs(text: str) -> float:
    """How long a caption must stay up to be read comfortably."""
    return 1.2 + len(text.split()) / 2.8


VOICE: dict[str, float] = {}  # narration line id -> seconds (empty: no voice-over)


def need_secs(line_id: str, text: str) -> float:
    """How long a caption stays up: long enough to read, and to say."""
    v = VOICE.get(line_id)
    return max(read_secs(text), v + 0.45) if v is not None else read_secs(text)


# ---------------------------------------------------------------- HTML

def caption_html(tag: str, text: str, badge: str | None) -> str:
    css = f"""
.wrap{{position:fixed;left:0;right:0;bottom:44px;display:flex;justify-content:center}}
.box{{max-width:1500px;background:rgba(10,20,52,.93);border-radius:18px;padding:16px 32px 20px;
  box-shadow:0 10px 34px rgba(5,10,30,.28)}}
.tag{{font:500 19px {SANS};letter-spacing:.1em;text-transform:uppercase;color:{SKY};margin-bottom:6px}}
.txt{{font:400 37px/1.3 {SANS};color:#fff}}
.badge{{position:fixed;top:96px;right:30px;font:500 24px {SANS};color:#fff;background:rgba(10,20,52,.88);
  border-radius:999px;padding:8px 18px}}"""
    body = ""
    if text:
        body += f'<div class="wrap"><div class="box"><div class="tag">{esc(tag)}</div><div class="txt">{esc(text)}</div></div></div>'
    if badge:
        body += f'<div class="badge">&#9654;&#9654; {esc(badge)}</div>'
    return page(body, css, W, H)


def progress_dots(current: int) -> str:
    out = []
    for i in range(1, len(CHAPTERS) + 1):
        c = "#fff" if i == current else (SKY if i < current else "rgba(255,255,255,.16)")
        out.append(f'<i style="background:{c}"></i>')
    return "".join(out)


CARD_CSS = f"""
body{{background:radial-gradient(1400px 900px at 85% 110%,{BRAND} 0%,rgba(30,64,175,0) 70%),
  linear-gradient(140deg,{NAVY} 0%,{NAVY2} 100%)}}
.brand{{position:fixed;left:120px;top:84px;display:flex;align-items:center;gap:18px;font:700 34px {SERIF}}}
.brand .logo{{width:58px;height:58px}}
.main{{position:fixed;left:160px;right:160px;top:340px}}
.num{{font:500 34px {SANS};color:{SKY};letter-spacing:.06em}}
.num b{{color:#fff;font-weight:500}}
h1{{font:700 104px/1.05 {SERIF};margin:18px 0 30px;letter-spacing:-.01em}}
p{{font:300 44px/1.35 {SANS};color:#d5e0ff;max-width:1400px}}
.dots{{position:fixed;left:160px;bottom:110px;display:flex;gap:10px}}
.dots i{{display:block;width:62px;height:7px;border-radius:4px}}
"""


def chapter_card_html(n: int, title: str, sub: str) -> str:
    body = (f'<div class="brand"><span class="logo">{LOGO}</span>Migration Platform</div>'
            f'<div class="main"><div class="num"><b>{n:02d}</b> / {len(CHAPTERS)}</div><h1>{esc(title)}</h1><p>{esc(sub)}</p></div>'
            f'<div class="dots">{progress_dots(n)}</div>')
    return page(body, CARD_CSS, W, H)


def intro_html() -> str:
    css = CARD_CSS + f"""
.hero{{position:fixed;left:160px;right:160px;top:250px}}
.hero .logo{{width:120px;height:120px;border-radius:28px}}
.hero h1{{font-size:150px;margin:44px 0 34px}}
.hero p{{font-size:50px;max-width:1500px}}
.kicker{{position:fixed;left:160px;bottom:120px;font:500 30px {SANS};letter-spacing:.12em;text-transform:uppercase;color:{SKY}}}"""
    body = (f'<div class="hero"><span class="logo">{LOGO}</span><h1>Migration Platform</h1>'
            '<p>Move data from one system to another through its APIs, for example from one vendor\'s PMS or CRS '
            'to another\'s, with retries, live progress, reconciliation and a full audit trail.</p></div>'
            '<div class="kicker">Feature tour · 18 chapters</div>')
    return page(body, css, W, H)


def outro_html() -> str:
    css = CARD_CSS + f"""
.hero{{position:fixed;left:160px;right:160px;top:270px}}
.hero .logo{{width:110px;height:110px;border-radius:26px}}
.hero h1{{font-size:132px;margin:40px 0 30px}}
.hero p{{font-size:48px}}
.roles{{margin-top:44px;font:400 36px {SANS};color:{SKY}}}
.note{{position:fixed;left:160px;bottom:110px;font:300 28px {SANS};color:#aebde6}}"""
    body = (f'<div class="hero"><span class="logo">{LOGO}</span><h1>Migration Platform</h1>'
            '<p>Self-hosted. Built for migration teams.</p>'
            '<div class="roles">Operators · Designers · Coordinators · Executives · Administrators</div></div>'
            '<div class="note">Recorded on the November 2026 release candidate, with synthetic demo data.</div>')
    return page(body, css, W, H)


def agents_screen_html() -> str:
    tools = ["whoami", "list_templates", "validate_template", "create_template", "publish_template",
             "list_python_modules", "dry_run_template", "upload_file", "preflight_file", "start_job",
             "get_job_progress", "pause_job · resume_job · cancel_job", "list_exceptions", "suggest_mapping"]
    cfg = """{
  "mcpServers": {
    "migration-platform": {
      "command": "node",
      "args": [".../apps/mcp-server/dist/.../index.js"],
      "env": {
        "MIGRATION_API_URL": "http://localhost:8080",
        "MIGRATION_API_KEY": "mpk_…"
      }
    }
  }
}"""
    css = f"""
body{{background:linear-gradient(140deg,{NAVY} 0%,{NAVY2} 100%)}}
.brand{{position:fixed;left:100px;top:70px;display:flex;align-items:center;gap:16px;font:700 30px {SERIF}}}
.brand .logo{{width:50px;height:50px}}
.cols{{position:fixed;left:100px;right:100px;top:170px;display:grid;grid-template-columns:1.25fr 1fr;gap:48px}}
.panel{{background:rgba(255,255,255,.06);border:1px solid rgba(147,180,255,.25);border-radius:22px;padding:34px 40px}}
.h{{font:500 22px {SANS};letter-spacing:.1em;text-transform:uppercase;color:{SKY};margin-bottom:22px}}
pre{{font:400 27px/1.45 'JetBrains Mono','DejaVu Sans Mono',monospace;color:#e6ecff;white-space:pre}}
.k{{color:#9ecbff}} .s{{color:#ffd58a}}
ul{{list-style:none;columns:1}}
li{{font:400 27px/1.6 'DejaVu Sans Mono',monospace;color:#e6ecff}}
li::before{{content:"›  ";color:{SKY}}}
.guard{{margin-top:26px;font:400 25px/1.4 {SANS};color:#c9d6ff}}"""
    body = (f'<div class="brand"><span class="logo">{LOGO}</span>Migration Platform · MCP server</div>'
            f'<div class="cols"><div class="panel"><div class="h">Agent host configuration</div><pre>{esc(cfg)}</pre>'
            '<div class="guard">Scoped key per service account · live jobs only on versions a person published · '
            'every action in Activity</div></div>'
            f'<div class="panel"><div class="h">Tools</div><ul>{"".join(f"<li>{esc(t)}</li>" for t in tools)}</ul></div></div>')
    return page(body, css, W, H)


# ---------------------------------------------------------------- timeline

class Seg:
    __slots__ = ("s0", "s1", "olen", "cap", "rate")

    def __init__(self, s0: float, s1: float, olen: float, cap: int, rate: float):
        self.s0, self.s1, self.olen, self.cap, self.rate = s0, s1, olen, cap, rate


def chapter_segments(tl: dict, cid: str = "") -> tuple[list[Seg], list[str]]:
    """Output segments of one recording: cuts dropped, speed-ups applied,
    and each caption held long enough to read."""
    caps: list[str] = []
    segs: list[Seg] = []
    cur, cutting, rate, cap = tl["t0"], False, 1.0, -1
    events = sorted(tl["cues"], key=lambda c: c["t"]) + [{"t": tl["t1"], "kind": "end"}]
    for ev in events:
        t = max(ev["t"], cur)
        if t > cur and not cutting:
            segs.append(Seg(cur, t, (t - cur) / rate, cap, rate))
        cur = t
        k = ev["kind"]
        if k == "cut":
            cutting = True
        elif k == "uncut":
            cutting = False
        elif k == "speed":
            rate = float(ev["factor"])
        elif k == "hold" and not cutting:
            segs.append(Seg(cur, cur, float(ev["secs"]), cap, 1.0))
        elif k == "cap":
            caps.append(CAPTION_OVERRIDES.get((cid, len(caps)), ev["text"]))
            cap = len(caps) - 1
    # Hold the last frame of a caption that is not up long enough.
    out: list[Seg] = []
    for i, s in enumerate(segs):
        out.append(s)
        last_of_cap = i == len(segs) - 1 or segs[i + 1].cap != s.cap
        if last_of_cap and s.cap >= 0:
            shown = sum(x.olen for x in segs if x.cap == s.cap)
            pad = FADE / FPS if s.cap in (0, len(caps) - 1) else 0.0
            need = need_secs(f"{cid}-{s.cap}", caps[s.cap]) + pad - shown
            if need > 0:
                out.append(Seg(s.s1, s.s1, need, s.cap, 1.0))
    return out, caps


def sample(segs: list[Seg], frames: list[dict], base: Path) -> list[tuple[str, int, float]]:
    """(frame path, caption index, rate) for every output frame."""
    times = [f["t"] for f in frames]
    total = sum(s.olen for s in segs)
    n_out = max(1, round(total * FPS))
    res = []
    si, o_start = 0, 0.0
    for n in range(n_out):
        o = (n + 0.5) / FPS
        while si < len(segs) - 1 and o >= o_start + segs[si].olen:
            o_start += segs[si].olen
            si += 1
        s = segs[si]
        frac = 0.0 if s.olen <= 0 else min(1.0, (o - o_start) / s.olen)
        st = s.s0 + (s.s1 - s.s0) * frac
        k = max(0, bisect.bisect_right(times, st) - 1)
        res.append((str(base / frames[k]["f"]), s.cap, s.rate))
    return res


# ---------------------------------------------------------------- build

def fmt_srt(sec: float) -> str:
    ms = int(round(sec * 1000))
    return f"{ms // 3600000:02d}:{ms // 60000 % 60:02d}:{ms // 1000 % 60:02d},{ms % 1000:03d}"


def fmt_chapter(sec: float) -> str:
    s = int(sec)
    return f"{s // 60}:{s % 60:02d}" if s < 3600 else f"{s // 3600}:{s // 60 % 60:02d}:{s % 60:02d}"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rec", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--only", help="comma-separated chapter ids (for a quick look)")
    ap.add_argument("--tts-python", help="Python with kokoro-onnx: adds an AI voice-over")
    ap.add_argument("--tts-models", type=Path, help="folder with kokoro-v1.0.onnx and voices-v1.0.bin")
    ap.add_argument("--no-captions", action="store_true", help="do not burn the captions into the video (the .srt is still written)")
    args = ap.parse_args()
    out, work = args.out, args.out / "work"
    cards, caps_dir, blends = work / "cards", work / "captions", work / "blends"
    for d in (cards, caps_dir, blends):
        d.mkdir(parents=True, exist_ok=True)
    chapters = [c for c in CHAPTERS if not args.only or c[0] in args.only.split(",")]

    # Cards and the agents screen.
    jobs = [{"out": str(cards / "intro.png"), "w": W, "h": H, "html": intro_html()},
            {"out": str(cards / "outro.png"), "w": W, "h": H, "html": outro_html()},
            {"out": str(cards / "agents.png"), "w": W, "h": H, "html": agents_screen_html()},
            {"out": str(caps_dir / "blank.png"), "w": W, "h": H, "html": caption_html("", "", None), "transparent": True}]
    for i, (cid, title, sub) in enumerate(CHAPTERS, 1):
        jobs.append({"out": str(cards / f"{cid}.png"), "w": W, "h": H, "html": chapter_card_html(i, title, sub)})
    render(jobs, work)
    for png in cards.glob("*.png"):
        jpg = png.with_suffix(".jpg")
        if not jpg.exists():
            Image.open(png).convert("RGB").save(jpg, quality=95)

    # Narration: every caption, card and the intro and outro, spoken.
    lines = [{"id": "intro", "text": "Migration Platform moves data from one system to another through its APIs, for example "
              "from one vendor's PMS or CRS to another's, with retries, live progress, reconciliation and a full audit trail. "
              "Here is every feature."},
             {"id": "outro", "text": "Migration Platform. Self-hosted, and built for migration teams."}]
    for i, (cid, title, sub) in enumerate(CHAPTERS, 1):
        lines.append({"id": f"card-{cid}", "text": f"{title}."})
        if cid == "17-agents":
            lines += [{"id": f"{cid}-{k}", "text": t} for k, t in enumerate(AGENT_CAPTIONS)]
        elif (args.rec / cid / "timeline.json").exists():
            tl = json.loads((args.rec / cid / "timeline.json").read_text())
            texts = [c["text"] for c in tl["cues"] if c["kind"] == "cap"]
            lines += [{"id": f"{cid}-{k}", "text": CAPTION_OVERRIDES.get((cid, k), t)} for k, t in enumerate(texts)]
    voiced = bool(args.tts_python)
    if voiced:
        VOICE.update(narrate(lines, work / "voice", args.tts_python, args.tts_models, speed=VOICE_SPEED))
    placements: list[tuple[str, float]] = []

    # Output frames: (kind, data) and the caption overlay for each.
    frames: list[tuple] = []   # ("src", path) | ("blend", a, b, alpha)
    overlay: list[tuple] = []  # (chapter number, caption text, badge) or None
    tmap: dict = {"fps": FPS, "chapters": {}}
    srt: list[tuple[float, float, str]] = []
    marks: list[tuple[float, str]] = [(0.0, "Intro")]

    def hold(path: str, secs: float):
        for _ in range(round(secs * FPS)):
            frames.append(("src", path))
            overlay.append(None)

    def fade_in(n_frames: int):
        """Cross-fade the last FADE frames before the current end into what follows."""
        return len(frames) - n_frames

    hold(str(cards / "intro.jpg"), max(INTRO_SECS, VOICE.get("intro", 0) + 1.0))
    if voiced:
        placements.append(("intro", 0.5))
    for idx, (cid, title, sub) in enumerate(CHAPTERS, 1):
        if (cid, title, sub) not in chapters:
            continue
        card = str(cards / f"{cid}.jpg")
        marks.append((len(frames) / FPS, title))
        card_start = len(frames)
        hold(card, max(CARD_SECS, VOICE.get(f"card-{cid}", 0) + 0.9))
        if voiced:
            placements.append((f"card-{cid}", card_start / FPS + 0.35))
        if cid == "17-agents":
            samples = []
            for ci, text in enumerate(AGENT_CAPTIONS):
                pad = FADE / FPS if ci in (0, len(AGENT_CAPTIONS) - 1) else 0.0
                samples += [(str(cards / "agents.jpg"), ci, 1.0)] * round((need_secs(f"{cid}-{ci}", text) + 0.4 + pad) * FPS)
            texts = AGENT_CAPTIONS
        else:
            tl_path = args.rec / cid / "timeline.json"
            if not tl_path.exists():
                print(f"missing recording: {cid}", file=sys.stderr)
                continue
            tl = json.loads(tl_path.read_text())
            segs, texts = chapter_segments(tl, cid)
            samples = sample(segs, tl["frames"], args.rec / cid)
        # Cross-fade card -> recording over the first FADE frames of the recording.
        rec_start = len(frames)
        for k, (p, ci, rate) in enumerate(samples):
            if k < FADE:
                frames.append(("blend", card, p, (k + 1) / (FADE + 1)))
                overlay.append(None)
            else:
                frames.append(("src", p))
                text = "" if args.no_captions else (texts[ci] if ci >= 0 else "")
                badge = f"{rate:g}× speed" if rate > 1 else None
                overlay.append((idx, text, badge) if (text or badge) else None)
        # Cross-fade the end of the recording into the next card is done below.
        rec_end = len(frames)
        cap_ranges = []
        for k in range(len(samples)):
            ci = samples[k][1]
            g = rec_start + k
            if ci < 0:
                continue
            if cap_ranges and cap_ranges[-1]["idx"] == ci:
                cap_ranges[-1]["end"] = g + 1
            else:
                cap_ranges.append({"idx": ci, "text": texts[ci], "start": g, "end": g + 1})
        for c in cap_ranges:
            srt.append((max(c["start"], rec_start + FADE) / FPS, c["end"] / FPS, c["text"]))
            if voiced:
                placements.append((f"{cid}-{c['idx']}", max(c["start"], rec_start + FADE) / FPS + 0.1))
        tmap["chapters"][cid] = {"title": title, "card_start": card_start, "rec_start": rec_start, "rec_end": rec_end,
                                 "captions": cap_ranges}
        print(f"{cid}: {len(samples) / FPS:5.1f}s, {len(texts)} captions")

    # Fade the last frames of each recording into the next card.
    starts = sorted(v["card_start"] for v in tmap["chapters"].values())
    for cs in starts[1:]:
        nxt = frames[cs][1]
        for k in range(FADE):
            j = cs - FADE + k
            if frames[j][0] == "src":
                frames[j] = ("blend", frames[j][1], nxt, (k + 1) / (FADE + 1))
                overlay[j] = None
    marks.append((len(frames) / FPS, "Wrap-up"))
    outro_start = len(frames)
    hold(str(cards / "outro.jpg"), max(OUTRO_SECS, VOICE.get("outro", 0) + 1.5))
    if voiced:
        placements.append(("outro", outro_start / FPS + 0.5))
    for k in range(FADE):
        j = outro_start - FADE + k
        if frames[j][0] == "src":
            frames[j] = ("blend", frames[j][1], str(cards / "outro.jpg"), (k + 1) / (FADE + 1))
            overlay[j] = None

    # Caption overlays.
    names: dict[tuple, str] = {}
    jobs = []
    for ov in overlay:
        if ov and ov not in names:
            n, text, badge = ov
            p = caps_dir / f"cap-{len(names):04d}.png"
            names[ov] = str(p)
            p.unlink(missing_ok=True)
            jobs.append({"out": str(p), "w": W, "h": H, "transparent": True,
                         "html": caption_html(f"{n:02d} · {CHAPTERS[n - 1][1]}", text, badge)})
    render(jobs, work)

    # Frame sequences.
    seq, capseq = out / "seq", work / "capseq"
    for d in (seq, capseq):
        shutil.rmtree(d, ignore_errors=True)
        d.mkdir(parents=True)
    blank = str(caps_dir / "blank.png")
    cache: dict[str, Image.Image] = {}

    def img(p: str) -> Image.Image:
        if p not in cache:
            if len(cache) > 8:
                cache.clear()
            im = Image.open(p).convert("RGB")
            cache[p] = im if im.size == (W, H) else im.resize((W, H), Image.LANCZOS)
        return cache[p]

    for i, (fr, ov) in enumerate(zip(frames, overlay)):
        name = f"{i + 1:06d}"
        if fr[0] == "src":
            src = fr[1]
            if Image.open(src).size == (W, H):
                (seq / f"{name}.jpg").symlink_to(src)
            else:
                img(src).save(seq / f"{name}.jpg", quality=95)
        else:
            _, a, b, alpha = fr
            Image.blend(img(a), img(b), alpha).save(seq / f"{name}.jpg", quality=95)
        (capseq / f"{name}.png").symlink_to(names[ov] if ov else blank)

    video = out / "migration-platform-feature-tour.mp4"
    if voiced:
        wav = work / "voice-track.wav"
        mix_voice(placements, work / "voice", len(frames) / FPS, wav)
        audio = ["-i", str(wav)]
        afilter = ";[2:a]loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[a]"
    else:
        audio = ["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"]
        afilter = ";[2:a]anull[a]"
    subprocess.run([
        "ffmpeg", "-y", "-loglevel", "error", "-framerate", str(FPS), "-i", str(seq / "%06d.jpg"),
        "-framerate", str(FPS), "-i", str(capseq / "%06d.png"), *audio,
        "-filter_complex", "[0:v][1:v]overlay=0:0:format=auto,format=yuv420p[v]" + afilter, "-map", "[v]", "-map", "[a]",
        "-c:v", "libx264", "-preset", "medium", "-crf", "18", "-profile:v", "high", "-r", str(FPS),
        "-c:a", "aac", "-b:a", "160k", "-t", f"{len(frames) / FPS:.3f}", "-movflags", "+faststart", str(video)], check=True)
    if voiced:
        # The same video without the voice, for your own narration.
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-i", str(video), "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
                        "-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac", "-b:a", "96k", "-shortest",
                        "-movflags", "+faststart", str(out / "migration-platform-feature-tour-no-voice.mp4")], check=True)
        (out / "narration-script.txt").write_text("".join(
            f"[{fmt_chapter(t)}] {next(l['text'] for l in lines if l['id'] == i)}\n" for i, t in sorted(placements, key=lambda x: x[1])))

    (out / "migration-platform-feature-tour.srt").write_text(
        "".join(f"{i}\n{fmt_srt(a)} --> {fmt_srt(b)}\n{t}\n\n" for i, (a, b, t) in enumerate(srt, 1)))
    (out / "chapters.txt").write_text("".join(f"{fmt_chapter(t)} {name}\n" for t, name in marks))
    tmap["frames"] = len(frames)
    (out / "tour_map.json").write_text(json.dumps(tmap, indent=1))
    print(f"{video}: {len(frames) / FPS / 60:.1f} min")
    return 0


if __name__ == "__main__":
    sys.exit(main())
