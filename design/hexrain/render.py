"""Render both cuts with Halmasuit's existing offscreen wallpaper preview."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

# Stage 0 is black, 1 is blue, 2 is stone and 3 is the everyday desktop.
# Quick routes directly from the desktop to shutdown as a live poweroff would.
CUTS = {
    "study": [
        (0.25, 2),
        (2.55, 3.9),
        (5.4, 6.75),
        (9.5, 10.7),
        (12, 13.2),
        (13.9, 15.75),
    ],
    "quick": [
        (0, 1.05),
        (1.05, 1.87),
        (2.5, 3.36),
        (5.5, 5.96),
        (5.96, 6.42),
        (6.42, 6.88),
    ],
}

FPS = 60
WIDTH, HEIGHT = 1920, 1080


def stage(cut, seconds):
    position = 0
    for i, (start, end) in enumerate(CUTS[cut]):
        progress = max(0, min(1, (seconds - start) / (end - start)))
        position += progress if i < 3 else -progress
    return min(3, max(0, position))


def render(preview, bundle, out, cut, workers):
    with TemporaryDirectory() as temp:
        root = Path(temp)

        def frame(index):
            path = root / f"{index}.png"
            subprocess.run(
                [
                    preview,
                    "--preview",
                    "--wallpaper",
                    bundle,
                    path,
                    f"{WIDTH}x{HEIGHT}",
                    "1",
                    str(round(index * 1000 / FPS)),
                    str(stage(cut, index / FPS)),
                ],
                check=True,
            )
            data = path.read_bytes()
            path.unlink()
            return data

        count = round(CUTS[cut][-1][-1]) * FPS
        with (
            ThreadPoolExecutor(workers) as pool,
            subprocess.Popen(
                [
                    "ffmpeg",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-framerate",
                    str(FPS),
                    "-f",
                    "image2pipe",
                    "-c:v",
                    "png",
                    "-i",
                    "-",
                    "-vf",
                    "scale=out_color_matrix=bt709,format=yuv420p",
                    "-colorspace",
                    "bt709",
                    "-color_trc",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "6",
                    "-crf",
                    "15",
                    "-preset",
                    "fast",
                    "-g",
                    str(FPS // 2),
                    "-movflags",
                    "+faststart",
                    out / f"{cut}.mp4",
                ],
                stdin=subprocess.PIPE,
            ) as encoder,
        ):
            for index, data in enumerate(pool.map(frame, range(count))):
                encoder.stdin.write(data)
                if index % FPS == 0:
                    print(cut, index, "/", count, flush=True)
            encoder.stdin.close()
            if encoder.wait():
                raise RuntimeError("Video encoding failed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("preview", type=Path)
    parser.add_argument("shaders", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--workers", type=int, default=4)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    for name in CUTS:
        render(args.preview, args.shaders, args.output, name, args.workers)
    shutil.copyfile(Path(__file__).with_name("index.html"), args.output / "index.html")
