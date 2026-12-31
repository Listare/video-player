"""Benchmark core playback and enforce median latency budgets."""
import argparse
import json
import math
import os
from pathlib import Path
import subprocess
import tempfile

# Portable CI ceilings (ns). A same-machine baseline can tighten each ceiling.
LIMITS = {
    "parse_1000_cues": 5_000_000,
    "lookup_cue": 2_000,
    "probe": 5_000_000,
    "first_frame": 20_000_000,
    "decode_48_frames": 200_000_000,
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--save", type=Path, help="write median times in ns after success")
    parser.add_argument("--baseline", type=Path, help="compare with a previous --save file")
    parser.add_argument("--tolerance", type=float, default=0.25)
    args = parser.parse_args()
    if not math.isfinite(args.tolerance) or args.tolerance < 0:
        parser.error("expected a finite nonnegative tolerance")
    limits = LIMITS.copy()
    if args.baseline:
        baseline = json.loads(args.baseline.read_text())
        for name in limits:
            value = baseline.get(name)
            if type(value) is not int or value <= 0:
                parser.error(f"invalid baseline for {name}")
            limits[name] = min(limits[name], value * (1 + args.tolerance))

    with tempfile.TemporaryDirectory() as tmp:
        path = str(Path(tmp) / "video.mkv")
        subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi",
                        "-i", "testsrc2=size=320x180:rate=24:duration=2",
                        "-pix_fmt", "yuv420p", "-c:v", "ffv1", "-threads", "1", path], check=True)
        result = subprocess.run(
            ["cargo", "bench", "--locked", "-p", "video-player-core",
             "--no-default-features", "--bench", "playback"],
            cwd=Path(__file__).resolve().parents[1],
            env=dict(os.environ, VIDEO_PLAYER_BENCH_FILE=path),
            stdout=subprocess.PIPE, text=True, check=True)
    values = {}
    for line in result.stdout.splitlines():
        name, _, value = line.partition(" ")
        if name in limits:
            values[name] = int(value)
    failed = []
    for name, limit in limits.items():
        ns = values.get(name, 0)
        print(f"{name:20} {ns:12,d} ns   limit {limit:12,.0f} ns")
        if not 0 < ns <= limit:
            failed.append(name)
    if failed:
        raise SystemExit("Missing or over budget: " + ", ".join(failed))
    if args.save:
        args.save.write_text(json.dumps(values, indent=2) + "\n")


if __name__ == "__main__":
    main()
