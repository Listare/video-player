"""Run strict physical-GPU tests on Linux or Windows. No downloaded media."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile

BACKENDS = ["d3d11va", "d3d12", "vulkan"] if sys.platform == "win32" else ["vaapi", "vulkan"]


def generate(directory, fmt):
    codec = (["-c:v", "libx264", "-pix_fmt", "yuv420p"] if fmt == "nv12" else
             ["-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-x265-params",
              "pools=2:log-level=error"])
    subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi",
                    "-i", "testsrc2=size=640x360:rate=24:duration=2", *codec,
                    "-g", "12", "-bf", "0", "-color_range", "tv", "-colorspace", "bt709",
                    str(directory / f"{fmt}.mp4")], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend", action="append", choices=BACKENDS)
    parser.add_argument("--adapter", default="", help="GPU name substring")
    parser.add_argument("--fallback-only", action="store_true")
    args = parser.parse_args()
    failures = []
    with tempfile.TemporaryDirectory() as directory:
        for fmt in ["nv12", "p010"]:
            generate(Path(directory), fmt)
        for backend in args.backend or BACKENDS:
            env = dict(os.environ, VIDEO_PLAYER_FIXTURES=directory, VIDEO_PLAYER_GPU=backend,
                       VIDEO_PLAYER_ADAPTER=args.adapter)
            test = "physical_gpu::fallback" if args.fallback_only else "physical_gpu::"
            result = subprocess.run(
                ["cargo", "test", "--locked", "-p", "video-player-wgpu-27", "-p",
                 "video-player-wgpu-30", "--no-default-features", "--no-fail-fast",
                 "--lib", test, "--", "--ignored", "--nocapture", "--test-threads=1"],
                cwd=Path(__file__).resolve().parents[1], env=env)
            if result.returncode:
                failures.append(backend)
    if failures:
        sys.exit("GPU tests failed for " + ", ".join(failures))


if __name__ == "__main__":
    main()
