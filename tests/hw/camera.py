"""Time apparent blackouts against kernel boot using the primary's 600 ms white pulse.

Use a steady shot with fixed exposure. Crop inside the panel, excluding the
bezel, and inside the white square on the primary, even for a second panel.
Coordinates are pixels after ffmpeg autorotation. Without crops, the monitor
fills the image. Sample the middle of the square rendered by camera_marker.
"""

import argparse
import json
import math
import subprocess
import sys
from collections.abc import Iterable, Iterator, Sequence
from itertools import chain
from pathlib import Path


def boot_sync(events: list[dict]) -> tuple[float, str, float]:
    edges = [
        e for e in events
        if e.get("kind") == "handoff" and e.get("detail") == "camera sync"
    ]
    if len(edges) != 2 or any(type(e.get("mono_us")) is not int for e in edges):
        raise ValueError("expected two camera sync edges with mono_us")
    start, end = sorted(edges, key=lambda e: e["mono_us"])
    connector = start["fields"]["connector"]
    duration = end["mono_us"] - start["mono_us"]
    if (start["fields"].get("visible") is not True or end["fields"].get("visible") is not False
            or connector != end["fields"]["connector"] or duration <= 0):
        raise ValueError("expected a complete camera pulse on one connector")
    return start["mono_us"] / 1_000_000, connector, duration / 1_000_000


def crop(roi: str, width: int, height: int) -> str:
    x, y, w, h = map(int, roi.split(":"))
    if min(x, y) < 0 or min(w, h) <= 0 or x + w > width or y + h > height:
        raise ValueError(f"ROI {roi} outside upright {width}x{height} video")
    return f"crop={w}:{h}:{x}:{y}:exact=1"


def measure(
    video: Path, marker: str | None, monitor: str | None, fps: float | None
) -> tuple[float, bytearray, bytearray, bytearray]:
    info = subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=width,height,avg_frame_rate:stream_side_data=rotation", "-of", "json", str(video),
    ])
    streams = json.loads(info)["streams"]
    if not streams:
        raise ValueError("no video stream")
    stream = streams[0]
    w, h = stream["width"], stream["height"]
    if any(side.get("rotation", 0) % 180 for side in stream.get("side_data_list", [])):
        w, h = h, w
    side = max(1, min(w, h) // 25)
    square = crop(marker or f"{w // 50 + side // 2}:{h // 50 + side // 2}:{side}:{side}", w, h)
    panel = crop(monitor or f"0:0:{w}:{h}", w, h)

    # Sample variable-rate footage on a regular clock. A capture-rate
    # override instead counts every original frame, ignoring playback PTS.
    clock = ""
    if fps is None:
        rate = stream["avg_frame_rate"]
        num, den = map(int, rate.split("/"))
        fps = num / den if den else 0
        clock = f",setpts=PTS-STARTPTS,fps={rate}"
    if not math.isfinite(fps) or fps <= 0:
        raise ValueError("supply a positive capture rate with --fps")

    # Stack a narrow marker strip and a grid of panel tile averages. Keep
    # just three bytes per frame so even long high-speed clips fit in memory.
    width, rows, strip = 96, 54, 2
    filters = (
        f"split[a][b];[a]{square},scale={width}:{strip}:flags=area,format=gray[m];"
        f"[b]{panel},scale={width}:{rows}:flags=area,format=gray[p];[m][p]vstack{clock}"
    )
    command = [
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-i", str(video), "-map", "0:v:0",
        "-vf", filters, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "gray", "-",
    ]
    pulse, mean, peak = bytearray(), bytearray(), bytearray()
    size = width * (rows + strip)
    with subprocess.Popen(command, stdout=subprocess.PIPE) as proc:
        assert proc.stdout is not None
        while data := proc.stdout.read(size):
            if len(data) != size:
                raise ValueError("incomplete ffmpeg frame")
            mark, tiles = data[:width * strip], data[width * strip:]
            pulse.append(sum(mark) // len(mark))
            mean.append(sum(tiles) // len(tiles))
            peak.append(max(tiles))
        if proc.wait():
            raise ValueError("ffmpeg decode failed")
    return fps, pulse, mean, peak


def runs(flags: Iterable[bool]) -> Iterator[tuple[int, int]]:
    """Half-open frame intervals, including runs touching either end."""
    start = None
    for i, active in enumerate(chain(flags, [False])):
        if active and start is None:
            start = i
        elif not active and start is not None:
            yield start, i
            start = None


def video_sync(
    pulse: Sequence[int], fps: float, frame: int | None = None, seconds: float | None = None,
    *, duration: float = 0.6,
) -> float:
    if frame is not None:
        seconds = frame / fps
    if seconds is None:
        # Use the actual completed flips. A stalled frame can extend the pulse.
        tolerance = max(0.075, 1.5 / fps)
        margin = max(1, round(0.1 * fps))
        candidates = []
        for a, b in runs(y >= 150 for y in pulse):
            if a == 0 or b == len(pulse) or abs((b - a) / fps - duration) > tolerance:
                continue
            left = min(pulse[max(0, a - margin):a])
            right = min(pulse[b:b + margin])
            if sum(pulse[a:b]) / (b - a) >= max(left, right) + 50:
                candidates.append(a)
        if len(candidates) != 1:
            raise ValueError(
                f"found {len(candidates)} complete white pulses, expected one "
                "(check --marker-roi and --fps or use --sync-frame / --sync-time)"
            )
        seconds = candidates[0] / fps
    if not 0 < seconds < len(pulse) / fps:
        raise ValueError("sync must be inside the video with pre-marker footage")
    return seconds


def dark_runs(
    mean: Sequence[int], peak: Sequence[int], before: int
) -> Iterator[tuple[int, int]]:
    # Estimate the black floor from the darker pre-pulse backgrounds. Bound
    # it so a bright desktop cannot make a dim shader count as black. Require
    # the brightest tile to collapse too, even for a tiny firmware logo/OSD.
    floor = min(12, sorted(mean[:before])[before // 10])
    lit = sorted(peak[:before])[before * 9 // 10]
    ceiling = floor + min(18, max(5, (lit - floor) // 4))
    return runs(avg <= floor + 4 and bright <= ceiling for avg, bright in zip(mean, peak))


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path, help="run directory or timeline.json")
    parser.add_argument("video", type=Path)
    parser.add_argument("--marker-roi", metavar="X:Y:W:H", help="inside the primary's white pulse")
    parser.add_argument("--monitor-roi", metavar="X:Y:W:H", help="one panel to measure")
    parser.add_argument("--fps", type=float, help="actual capture fps for slow motion")
    sync = parser.add_mutually_exclusive_group()
    sync.add_argument("--sync-frame", type=int, help="first white frame (zero-based at analysis fps)")
    sync.add_argument("--sync-time", type=float, help="pulse onset in capture seconds from video start")
    args = parser.parse_args(argv)
    try:
        source = args.run / "timeline.json" if args.run.is_dir() else args.run
        if args.run.is_dir() and not source.exists():
            from timeline import build_timeline
            events = build_timeline(args.run)["events"]
        else:
            events = json.loads(source.read_text())["events"]
        boot, connector, duration = boot_sync(events)
        fps, pulse, mean, peak = measure(
            args.video.resolve(strict=True), args.marker_roi, args.monitor_roi, args.fps
        )
        onset = video_sync(pulse, fps, args.sync_frame, args.sync_time, duration=duration)
        intervals = dark_runs(mean, peak, max(1, round(onset * fps)))
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"camera: {exc}", file=sys.stderr)
        return 2

    mode = "auto" if args.sync_frame is None and args.sync_time is None else "manual"
    print(f"{fps:g} fps · {mode} sync on {connector} at {onset:.3f}s = kernel boot{boot:+.3f}s")
    print("Apparent darkness only. Video cannot diagnose signal loss.")
    offset = boot - onset
    found = False
    for start, end in intervals:
        found = True
        print(
            f"dark {offset + start / fps:+.3f}..{offset + end / fps:+.3f}s "
            f"({(end - start) * 1000 / fps:.1f} ms)"
        )
    if not found:
        print("No dark intervals.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
