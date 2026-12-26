"""Timestamped compositor frames shared by the EC2 lab and local VM."""

import argparse
from pathlib import Path
import subprocess
from typing import Any

import timeline

CONCAT_FRAMERATE = 1_000_000


def frame_path(frames_dir: Path, frame: dict[str, Any]) -> Path:
    return frames_dir / frame["output"] / f"{frame['seq']:08d}.png"


def _ffconcat_quote(path: str) -> str:
    return "'" + path.replace("'", "'\\''") + "'"


def concat_list(lines: list[dict[str, Any]], paths: list[Path]) -> str:
    """An ffconcat list that shows each frame for the microseconds until the next frame's mono_us."""
    text = ["ffconcat version 1.0"]
    for index, (frame, path) in enumerate(zip(lines, paths, strict=True)):
        text.append(f"file {_ffconcat_quote(str(path))}")
        text.append(f"option framerate {CONCAT_FRAMERATE}")
        if index + 1 < len(lines):
            text.append(f"duration {lines[index + 1]['mono_us'] - frame['mono_us']}us")
    return "\n".join(text) + "\n"


def encode(directory: Path) -> None:
    """Encode a single display at its original variable frame rate."""
    frames = directory.resolve() / "frames"
    lines = timeline.read_recorder_index(frames)
    if len({(f["output"], f["width"], f["height"]) for f in lines}) != 1:
        raise ValueError("expected one display with a constant size")
    for seq, frame in enumerate(lines):
        if frame["dropped"] or frame["seq"] != seq:
            raise ValueError(f"missing recorded frame at {seq}")
        if seq and frame["mono_us"] <= lines[seq - 1]["mono_us"]:
            raise ValueError(f"non-increasing time at {seq}")
    listing = directory / "frames.ffconcat"
    listing.write_text(concat_list(lines, [frame_path(frames, f) for f in lines]))
    movie = directory / "boot.mp4"
    subprocess.run([
        "ffmpeg", "-v", "error", "-nostdin", "-n", "-f", "concat", "-safe", "0",
        "-i", str(listing), "-fps_mode", "passthrough", "-enc_time_base", "demux",
        # The concat time base is in microseconds. Supply a nominal rate
        # for x264's H.264 level calculation so a browser can decode the
        # stream. Packet timestamps remain variable and are checked below.
        "-c:v", "libx264", "-x264-params", "fps=60/1",
        "-bf", "0", "-crf", "15", "-pix_fmt", "yuv420p",
        "-movflags", "+faststart", str(movie),
    ], check=True)
    pts = subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "packet=pts_time", "-of", "csv=p=0", str(movie),
    ], text=True).splitlines()
    origin = lines[0]["mono_us"]
    if [round(float(t) * 1_000_000) for t in pts] != [f["mono_us"] - origin for f in lines]:
        raise ValueError("movie timing differs from the recorder")
    print(f"{movie} · {len(lines)} frames · {pts[-1]} seconds")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    encode(parser.parse_args().directory)
