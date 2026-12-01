#!/usr/bin/env python3
"""A one-minute promo for PMS software companies (owners and CTOs), 1080x1350.

Problem first (a new hotel's data is stuck in another vendor's PMS), then the
product, then eight proof points cut from the feature tour video, then a call
to action. Every beat has a headline, so it works muted; an AI voice reads it.

    python3 scripts/video/build_promo.py --tour <feature tour .mp4> --out <dir> \
        --tts-python <python with kokoro-onnx> --tts-models <dir>
"""
from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import BRAND, LOGO, NAVY, NAVY2, SANS, SERIF, SKY, mix_voice, narrate, page, render  # noqa: E402

FPS = 30
W, H = 1080, 1350
WIN = (40, 400, 1000, 860)  # x, y, w, h of the app window
RADIUS = 24
XFADE = 6
AMBER = "#fbbf24"
SPEED = 1.15

# Problem: lines shown one after another while the voice reads.
PROBLEM = [
    (["You just signed", "a new hotel."], "You just signed a new hotel."),
    (["Their data is <em>stuck</em>", "in another vendor's PMS."],
     "But years of guests, stays and rates are stuck in another vendor's PMS."),
    (["One-off scripts.", "Spreadsheets.", "A <em>risky</em> cutover."],
     "So your team writes one-off scripts, juggles spreadsheets, and plans a risky cutover."),
    (["One bad record", "and go-live <em>slips.</em>"], "One bad record, and go-live slips."),
]
REVEAL_VO = "Migration Platform moves it into your system, through your own APIs."

# kicker, headline, voice, tour time (s), playback speed, crop start/end (x, y, width; height = width * 0.86)
FEATURES = [
    ("Map once", "Map their fields to your API. <em>Reuse it for every hotel.</em>",
     "Map their fields to your API once, and reuse it for every hotel.", 310.0, 1.0, (240, 110, 1120), (300, 150, 1020)),
    ("Transform", "Clean data on the way. <em>Python and encryption built in.</em>",
     "Clean data on the way, with built-in steps, Python, and encryption.", 393.0, 1.0, (600, 80, 1150), (660, 120, 1060)),
    ("Validate", "Every record checked <em>before anything is sent.</em>",
     "Every record is checked before a single call is made.", 113.5, 1.0, (420, 120, 1080), (470, 150, 1000)),
    ("Scale", "Parallel jobs, <em>inside your rate limits.</em>",
     "Jobs run in parallel, without breaking your API's rate limits.", 69.5, 1.0, (230, 40, 1150), (300, 120, 1000)),
    ("Recover", "Failures grouped by cause. <em>Fix once, retry all.</em>",
     "Failures are grouped by cause, so you fix once, and retry them all.", 260.5, 1.0, (200, 40, 1180), (260, 80, 1080)),
    ("Orchestrate", "Guests first, then stays. <em>The order is handled.</em>",
     "Guests first, then their stays. The order is handled for you.", 581.5, 1.0, (420, 160, 1000), (520, 220, 860)),
    ("Prove", "Proof of what landed, <em>with a full audit trail.</em>",
     "Reconciliation proves what actually landed, with a full audit trail.", 185.5, 1.0, (240, 60, 1180), (300, 100, 1060)),
    ("Go-live", "Everyone sees progress <em>and the go-live date.</em>",
     "And everyone, from your team to the hotel, sees progress and the go-live forecast.", 681.5, 1.0, (240, 40, 1200), (320, 90, 1060)),
]
END_VO = "Migration Platform. Onboard new hotels faster."
PROBLEM_BG = 258.0  # tour time of the exceptions screen used, blurred, behind the problem

BG_CSS = f"""body{{background:radial-gradient(1000px 900px at 85% 105%,{BRAND} 0%,rgba(30,64,175,0) 70%),
  linear-gradient(160deg,{NAVY} 0%,{NAVY2} 100%)}}
.brand{{position:fixed;left:56px;top:44px;display:flex;align-items:center;gap:12px;font:700 28px {SERIF};color:#e8eeff}}
.brand .logo{{width:42px;height:42px;border-radius:11px}}"""
BRAND_HTML = f'<div class="brand"><span class="logo">{LOGO}</span>Migration Platform</div>'


def problem_line_html(lines: list[str], show: int) -> str:
    css = f"""
.p{{position:fixed;left:70px;right:60px;top:0;bottom:0;display:flex;flex-direction:column;justify-content:center}}
.l{{font:700 92px/1.08 {SANS};color:#fff;letter-spacing:-.015em;text-shadow:0 4px 30px rgba(0,0,20,.6)}}
.l em{{font-style:normal;color:{AMBER}}}"""
    body = '<div class="p">' + "".join(
        f'<div class="l" style="visibility:{"visible" if i == show else "hidden"}">{l}</div>' for i, l in enumerate(lines)) + "</div>"
    return page(body, css, W, H)


def feature_chrome_html(n: int, kicker: str, headline: str) -> str:
    x, y, w, h = WIN
    css = BG_CSS + f"""
.k{{position:fixed;left:56px;top:122px;font:500 26px {SANS};letter-spacing:.14em;text-transform:uppercase;color:{SKY}}}
h1{{position:fixed;left:56px;right:56px;top:160px;height:210px;display:flex;align-items:center;
  font:700 64px/1.1 {SANS};letter-spacing:-.012em;color:#fff}}
h1 em{{font-style:normal;color:{SKY}}}
.win{{position:fixed;left:{x}px;top:{y}px;width:{w}px;height:{h}px;border-radius:{RADIUS}px;background:#fff;
  box-shadow:0 20px 56px rgba(0,0,10,.5),0 0 0 2px rgba(147,180,255,.35)}}"""
    body = (BRAND_HTML + f'<div class="k">{n:02d} · {kicker}</div><h1><span>{headline}</span></h1><div class="win"></div>')
    return page(body, css, W, H)


def reveal_html() -> str:
    css = BG_CSS + f"""
.c{{position:fixed;left:70px;right:70px;top:0;bottom:0;display:flex;flex-direction:column;justify-content:center}}
.logo.big{{width:140px;height:140px;border-radius:32px}}
h1{{font:700 120px/1.02 {SERIF};margin:48px 0 36px;color:#fff}}
p{{font:400 50px/1.3 {SANS};color:#d5e0ff}}
p em{{font-style:normal;color:{SKY};font-weight:500}}"""
    body = (f'<div class="c"><span class="logo big">{LOGO}</span><h1>Migration Platform</h1>'
            '<p>Moves a new hotel\'s data from their old PMS into <em>your</em> system, through <em>your own APIs</em>.</p></div>')
    return page(body, css, W, H)


def end_html() -> str:
    css = BG_CSS + f"""
.c{{position:fixed;left:70px;right:70px;top:0;bottom:0;display:flex;flex-direction:column;justify-content:center}}
h1{{font:700 104px/1.05 {SANS};color:#fff;letter-spacing:-.02em}}
h1 em{{font-style:normal;color:{SKY}}}
.s{{margin-top:34px;font:400 40px/1.4 {SANS};color:#d5e0ff}}
.b{{margin-top:70px;display:flex;align-items:center;gap:18px;font:700 44px {SERIF};color:#fff}}
.b .logo{{width:72px;height:72px;border-radius:18px}}
.cta{{margin-top:44px;align-self:flex-start;font:700 40px {SANS};color:{NAVY};background:{SKY};border-radius:999px;padding:18px 40px}}"""
    body = ('<div class="c"><h1>Onboard new hotels <em>faster.</em></h1>'
            '<div class="s">Map once. Check every record.<br>Prove what landed. Self-hosted.</div>'
            f'<div class="b"><span class="logo">{LOGO}</span>Migration Platform</div>'
            '<div class="cta">DM for a demo</div></div>')
    return page(body, css, W, H)


def ease(p: float) -> float:
    return p * p * (3 - 2 * p)


def plain(s: str) -> str:
    return re.sub(r"<[^>]+>", "", s)


def extract(tour: Path, t: float, secs: float, out: Path) -> list[Path]:
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-ss", f"{t:.3f}", "-i", str(tour), "-t", f"{secs:.3f}",
                    "-vf", "fps=30", "-q:v", "2", str(out / "%05d.jpg")], check=True)
    return sorted(out.glob("*.jpg"))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--tour", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--tts-python", required=True)
    ap.add_argument("--tts-models", required=True, type=Path)
    ap.add_argument("--preview", action="store_true")
    args = ap.parse_args()
    work = args.out / "work-promo"
    work.mkdir(parents=True, exist_ok=True)

    # Voice.
    lines = [{"id": f"p{i}", "text": vo} for i, (_, vo) in enumerate(PROBLEM)]
    lines += [{"id": "reveal", "text": REVEAL_VO}]
    lines += [{"id": f"f{i}", "text": f[2]} for i, f in enumerate(FEATURES)]
    lines += [{"id": "end", "text": END_VO}]
    voice = narrate(lines, work / "voice", args.tts_python, args.tts_models, speed=SPEED)

    # Pictures.
    jobs = []
    for i, (pl, _) in enumerate(PROBLEM):
        for j in range(len(pl)):
            jobs.append({"out": str(work / f"p{i}-{j}.png"), "w": W, "h": H, "html": problem_line_html(pl, j), "transparent": True})
    for i, f in enumerate(FEATURES):
        jobs.append({"out": str(work / f"f{i}.png"), "w": W, "h": H, "html": feature_chrome_html(i + 1, f[0], f[1])})
    jobs += [{"out": str(work / "pbg.png"), "w": W, "h": H, "html": page("", BG_CSS, W, H)},
             {"out": str(work / "reveal.png"), "w": W, "h": H, "html": reveal_html()},
             {"out": str(work / "end.png"), "w": W, "h": H, "html": end_html()}]
    for j in jobs:
        Path(j["out"]).unlink(missing_ok=True)
    render(jobs, work)

    frames: list[Image.Image] = []  # composed lazily, written as we go
    seq = work / "seq"
    shutil.rmtree(seq, ignore_errors=True)
    seq.mkdir()
    placements: list[tuple[str, float]] = []
    count = 0
    last: Image.Image | None = None
    bar_total = [0]

    def emit(im: Image.Image, fade_from: Image.Image | None, k: int):
        nonlocal count, last
        if fade_from is not None and k < XFADE:
            im = Image.blend(fade_from, im, (k + 1) / (XFADE + 1))
        last = im
        im.save(seq / f"{count:05d}.jpg", quality=94)
        count += 1

    def dur(line_id: str, pad: float, minimum: float = 0.0) -> int:
        return round(max(minimum, voice[line_id] + pad) * FPS)

    # Problem, over the blurred, darkened exceptions screen, slowly zooming.
    p_frames = [dur(f"p{i}", 0.35, 1.9) for i in range(len(PROBLEM))]
    bg_src = extract(args.tour, PROBLEM_BG, 2.0, work / "bg")
    base = Image.open(bg_src[len(bg_src) // 2]).convert("RGB")
    navy = Image.open(work / "pbg.png").convert("RGB")
    total_p = sum(p_frames)
    t0 = 0
    prev_end = None
    for i, (pl, vo) in enumerate(PROBLEM):
        placements.append((f"p{i}", t0 / FPS + (0.05 if i == 0 else 0.15)))
        line_imgs = [Image.open(work / f"p{i}-{j}.png") for j in range(len(pl))]
        # Each line appears when the voice reaches it (by share of characters).
        chars = [len(plain(l)) for l in pl]
        # The first card is complete from the first frame (it is often the preview image).
        starts = [0 if i == 0 else round((0.15 + voice[f"p{i}"] * sum(chars[:j]) / sum(chars)) * FPS) for j in range(len(pl))]
        for k in range(p_frames[i]):
            g = t0 + k
            z = 1.0 + 0.12 * g / max(1, total_p)
            chh = 1080 / z
            cw = chh * W / H
            bg = base.resize((W, H), Image.LANCZOS, box=((1920 - cw) / 2, (1080 - chh) / 2, (1920 + cw) / 2, (1080 + chh) / 2))
            bg = Image.blend(navy, bg.filter(ImageFilter.GaussianBlur(10)), 0.06)
            for j, li in enumerate(line_imgs):
                a = (k - starts[j]) / 7
                if a <= 0 and i != 0:
                    continue
                a = 1.0 if i == 0 else min(1.0, a)
                dy = round((1 - ease(a)) * 36)
                layer = li if a >= 1 else Image.eval(li.getchannel("A"), lambda v, a=a: int(v * a))
                if a >= 1:
                    bg.paste(li, (0, dy), li)
                else:
                    bg.paste(li.convert("RGB"), (0, dy), layer)
            emit(bg, None, k)
        t0 += p_frames[i]
    # Reveal.
    reveal = Image.open(work / "reveal.png").convert("RGB")
    nrev = dur("reveal", 0.6, 3.0)
    placements.append(("reveal", count / FPS + 0.25))
    prev = last
    for k in range(nrev):
        z = 1.0 + 0.03 * k / nrev
        im = reveal.resize((round(W * z), round(H * z)), Image.LANCZOS).crop(
            (round((W * z - W) / 2), round((H * z - H) / 2), round((W * z - W) / 2) + W, round((H * z - H) / 2) + H))
        emit(im, prev, k)

    # Features.
    x0, y0, ww, wh = WIN
    mask = Image.new("L", (ww, wh), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, ww - 1, wh - 1), RADIUS, fill=255)
    ratio = wh / ww
    for i, (kicker, head, vo, t, speed, c0, c1) in enumerate(FEATURES):
        nf = dur(f"f{i}", 0.45, 3.0)
        src = extract(args.tour, t, nf / FPS * speed + 0.2, work / f"src{i}")
        chrome = Image.open(work / f"f{i}.png").convert("RGB")
        placements.append((f"f{i}", count / FPS + 0.2))
        prev = last
        picks = [nf // 2] if args.preview else range(nf)
        for k in picks:
            s = Image.open(src[min(len(src) - 1, round(k * speed))]).convert("RGB")
            p = ease(k / max(1, nf - 1))
            cx, cy, cw = (c0[q] + (c1[q] - c0[q]) * p for q in range(3))
            chh = cw * ratio
            cx, cy = min(max(0, cx), 1920 - cw), min(max(0, cy), 1080 - chh)
            crop = s.resize((ww, wh), Image.LANCZOS, box=(cx, cy, cx + cw, cy + chh))
            im = chrome.copy()
            im.paste(crop, (x0, y0), mask)
            if args.preview:
                im.save(args.out / f"promo-f{i}.jpg", quality=88)
                continue
            emit(im, prev, k)
    if args.preview:
        return 0

    # End.
    end = Image.open(work / "end.png").convert("RGB")
    nend = dur("end", 2.2, 4.5)
    placements.append(("end", count / FPS + 0.3))
    prev = last
    for k in range(nend):
        emit(end.copy(), prev, k)

    # Progress bar on every frame.
    for n, f in enumerate(sorted(seq.glob("*.jpg"))):
        im = Image.open(f).convert("RGB")
        d = ImageDraw.Draw(im)
        d.rectangle((0, H - 8, W, H), fill=(19, 38, 94))
        d.rectangle((0, H - 8, int(W * (n + 1) / count), H), fill=(147, 180, 255))
        im.save(f, quality=94)

    wav = work / "voice-track.wav"
    mix_voice(placements, work / "voice", count / FPS, wav)
    video = args.out / "migration-platform-promo.mp4"
    subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-framerate", str(FPS), "-i", str(seq / "%05d.jpg"), "-i", str(wav),
                    "-filter_complex", "[0:v]format=yuv420p[v];[1:a]loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000,"
                    "aformat=sample_fmts=fltp:channel_layouts=stereo[a]", "-map", "[v]", "-map", "[a]",
                    "-c:v", "libx264", "-preset", "slow", "-crf", "19", "-profile:v", "high", "-r", str(FPS),
                    "-c:a", "aac", "-b:a", "160k", "-t", f"{count / FPS:.3f}", "-movflags", "+faststart", str(video)], check=True)
    subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-i", str(video), "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
                    "-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac", "-b:a", "96k", "-shortest",
                    "-movflags", "+faststart", str(args.out / "migration-platform-promo-no-voice.mp4")], check=True)
    (args.out / "promo-script.txt").write_text("".join(
        f"[{t:5.1f}s] {next(l['text'] for l in lines if l['id'] == i)}\n" for i, t in placements))
    print(f"{video}: {count / FPS:.1f} s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
