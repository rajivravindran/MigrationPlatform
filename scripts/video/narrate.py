#!/usr/bin/env python3
"""Text to speech for the video narration (Kokoro, offline, Apache-2.0 weights).

Run with a Python that has `kokoro-onnx` and `soundfile` installed, and the
model files next to --model-dir (kokoro-v1.0.onnx, voices-v1.0.bin from
https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0):

    narrate.py --model-dir <dir> --jobs lines.json --out <dir>

lines.json: [{"id": "...", "text": "..."}]. Writes <out>/<id>.wav (24 kHz mono)
and <out>/durations.json; lines already spoken with the same text are reused.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

import soundfile as sf
from kokoro_onnx import Kokoro


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--model-dir", required=True, type=Path)
    ap.add_argument("--jobs", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--voice", default="af_heart")
    ap.add_argument("--speed", type=float, default=1.0)
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    index_path = args.out / "durations.json"
    index = json.loads(index_path.read_text()) if index_path.exists() else {}
    tts = None
    for job in json.loads(args.jobs.read_text()):
        key = hashlib.sha1(f"{args.voice}|{args.speed}|{job['text']}".encode()).hexdigest()[:16]
        wav = args.out / f"{job['id']}.wav"
        if index.get(job["id"], {}).get("key") == key and wav.exists():
            continue
        if tts is None:
            tts = Kokoro(str(args.model_dir / "kokoro-v1.0.onnx"), str(args.model_dir / "voices-v1.0.bin"))
        samples, rate = tts.create(job["text"], voice=args.voice, speed=args.speed, lang="en-us")
        sf.write(wav, samples, rate)
        index[job["id"]] = {"key": key, "secs": len(samples) / rate, "rate": rate, "text": job["text"]}
        index_path.write_text(json.dumps(index, indent=1))
    print(f"narration: {len(index)} lines")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
