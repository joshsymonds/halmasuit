"""Render one gallery loop and its poster with the Halmasuit authoring CLI."""

import argparse
import hashlib
import json
import subprocess
import tempfile
from pathlib import Path

FPS = 60
END_MS = 12_500
FRAMES = END_MS * FPS // 1000
SIZE = (1152, 648)
# File stem and the still to use when autoplay is disabled.
GALLERY = {
    "aurora": ("aurora", 3400),
    "hanami": ("hanami", 6400),
    "horizon": ("horizon-lifecycle", 5200),
}


def frame_ms(index):
    # Round absolute presentation times once, never accumulate rounded deltas.
    return (index * 1000 + FPS // 2) // FPS


def render(binary, source, work):
    subprocess.run([binary, "backdrop", "validate", source], check=True)
    for index in range(FRAMES):
        ms = frame_ms(index)
        if index % FPS == 0:
            print(f"{source.name} {ms} ms", flush=True)
        frame = subprocess.run(
            [
                binary,
                "backdrop",
                "render",
                source,
                work / f"{index:04}.png",
                "--size",
                f"{SIZE[0]}x{SIZE[1]}",
                "--heads",
                "1",
                "--ms",
                str(ms),
            ],
            capture_output=True,
            check=False,
            text=True,
        )
        if frame.returncode:
            raise RuntimeError(f"render failed at {ms} ms\n{frame.stderr}")


def encode(work, movie, poster, poster_ms):
    ffmpeg = ["ffmpeg", "-nostdin", "-v", "error", "-n"]
    # Both shutdown effects end at black. Open from black without trimming
    # or retiming any of the seven cues. Tag the same matrix we encode with.
    subprocess.run(
        [
            *ffmpeg,
            "-framerate",
            str(FPS),
            "-i",
            work / "%04d.png",
            "-vf",
            "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,fade=in:d=0.35",
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "slow",
            "-crf",
            "16",
            "-threads",
            "6",
            "-x264-params",
            "aq-mode=3",
            "-g",
            str(2 * FPS),
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
            "-movflags",
            "+faststart",
            movie,
        ],
        check=True,
    )
    frame = poster_ms * FPS // 1000
    subprocess.run(
        [
            *ffmpeg,
            "-i",
            work / f"{frame:04}.png",
            "-frames:v",
            "1",
            "-c:v",
            "libwebp",
            "-quality",
            "94",
            "-compression_level",
            "6",
            poster,
        ],
        check=True,
    )


def verify(file):
    streams = json.loads(
        subprocess.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-show_streams",
                "-of",
                "json",
                file,
            ]
        )
    )["streams"]
    if len(streams) != 1:
        raise ValueError(f"expected one silent video stream in {file}")
    expected = {"codec_name": "webp", "width": SIZE[0], "height": SIZE[1]}
    if file.suffix == ".mp4":
        expected.update(
            codec_name="h264",
            pix_fmt="yuv420p",
            avg_frame_rate=f"{FPS}/1",
            nb_frames=str(FRAMES),
            color_space="bt709",
        )
    for key, value in expected.items():
        if streams[0].get(key) != value:
            raise ValueError(
                f"{file} expected {key}={value}, got {streams[0].get(key)}"
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "source", type=Path, help="gallery source directory under backdrops/"
    )
    parser.add_argument("output", type=Path)
    parser.add_argument("--binary", default="halmasuit")
    args = parser.parse_args()
    if args.source.name not in GALLERY:
        parser.error("expected a gallery directory named " + ", ".join(GALLERY))
    stem, poster_ms = GALLERY[args.source.name]
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.output) as tmp:
        work = Path(tmp)
        files = work / f"{stem}.mp4", work / f"{stem}.webp"
        for file in files:
            if (args.output / file.name).exists():
                parser.error(f"output already exists for {file.name}")
        # Freeze the inputs so a concurrent edit cannot change a running film.
        source = work / args.source.name
        source.mkdir()
        for name in ("wallpaper.json", "main.glsl"):
            data = (args.source / name).read_bytes()
            (source / name).write_bytes(data)
            print(hashlib.sha256(data).hexdigest(), args.source / name)
        render(args.binary, source, work)
        encode(work, *files, poster_ms)
        for file in files:
            verify(file)
        for file in files:
            path = args.output / file.name
            path.hardlink_to(file)
            print(hashlib.sha256(path.read_bytes()).hexdigest(), path)


if __name__ == "__main__":
    main()
