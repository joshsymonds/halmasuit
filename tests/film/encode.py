"""Encode every QEMU flush in order at its original host presentation time."""

from fractions import Fraction
import heapq
import json
import math
from pathlib import Path
import sys

import av

US = Fraction(1, 1_000_000)


def describe(stamps, costs, marks):
    def p95(values):
        return sorted(values)[math.ceil(len(values) * 0.95) - 1]

    def window(start, stop):
        # Include stalls spanning a boundary in both affected windows.
        indices = [i for i, (a, b) in enumerate(zip(stamps, stamps[1:]))
                   if a < stop and b > start]
        if not indices:
            raise ValueError("Missing display updates during the recording")
        gaps = [stamps[i + 1] - stamps[i] for i in indices]
        return dict(
            intervals=len(gaps),
            fps=round(len(gaps) * 1e6 / sum(gaps), 2),
            p95_us=p95(gaps),
            max_us=max(gaps),
            worst_at_us=stamps[indices[gaps.index(max(gaps))]] - stamps[0],
            over_60hz=sum(gap * 60 > 1_000_000 for gap in gaps),
            over_two_periods=sum(gap * 60 > 2_000_000 for gap in gaps),
        )

    steps = ["greeter", "username", "password", "submit", "session", "bar", "desktop"]
    if "locked" in marks and "shutdown" not in marks:
        steps = ["locked", "reauthenticate", "resumed"]
    elif "shutdown" in marks:
        steps = ["prompt", "unlock", *steps, "lock", "locked", "reauthenticate", "resumed", "shutdown"]
    steps.append("end")
    return dict(
        frames=len(stamps),
        duration_us=marks["end"] - stamps[0],
        final_hold_us=marks["end"] - stamps[-1],
        readback_p95_us=p95(costs),
        readback_max_us=max(costs),
        marks_us={key: marks[key] - stamps[0] for key in steps},
        whole=window(stamps[0], stamps[-1]),
        stages={key: window(marks[key], marks[end]) for key, end in zip(steps, steps[1:])},
    )


def inspect(pixels):
    # A stride coprime to the width visits different columns on each row.
    # Use this only to rank review points. Confirm black on every RGB byte.
    sample = b"".join(pixels[channel::4 * 317] for channel in range(3))
    black = not any(sample) and not any(any(pixels[channel::4]) for channel in range(3))
    return sample, black


def encode(folder):
    rows = (folder / "frames.tsv").read_text().splitlines()
    stamps, costs = zip(*(map(int, row.split()) for row in rows), strict=True)
    events = [json.loads(row) for row in (folder / "marks.jsonl").read_text().splitlines()]
    marks = {event["event"]: event["us"] for event in events}
    report = describe(stamps, costs, marks)
    with (folder / "driver.log").open("rb") as log:
        report["display_timeouts"] = sum(
            b"Failed to call update: Timeout was reached" in line for line in log
        )
    flips = [json.loads(row)["fields"] for row in (folder / "flips.jsonl").read_text().splitlines()]
    handoff, = [event for event in flips if event["message"] == "desktop flip gap"]
    report["guest_desktop_flip_gap_us"] = handoff["gap_us"]
    pts = [stamp - stamps[0] for stamp in stamps]
    ends = dict(zip(pts, pts[1:] + [report["duration_us"]]))
    if len(ends) != len(pts) or any(end <= start for start, end in ends.items()):
        raise ValueError("Non-monotonic display times")
    if (folder / "frames.rgba").stat().st_size != len(pts) * 1280 * 800 * 4:
        raise ValueError("Raw frame count differs from the timestamp index")
    movie = folder / "uncut.mp4"
    with (folder / "frames.rgba").open("rb") as raw, av.open(
        str(movie), "w", options={"movflags": "+faststart"}
    ) as output:
        stream = output.add_stream("libx264", rate=60)
        stream.width, stream.height = 1280, 800
        stream.pix_fmt = "yuv420p"
        stream.codec_context.time_base = stream.time_base = US
        stream.options = {"crf": "15", "preset": "fast", "bf": "0", "threads": "6"}

        def write(frame):
            for packet in stream.encode(frame):
                packet.duration = ends[packet.pts] - packet.pts
                output.mux(packet)

        changes = []
        previous = None
        report["black_frames"] = []
        for index, stamp in enumerate(pts):
            pixels = raw.read(1280 * 800 * 4)
            sample, black = inspect(pixels)
            if black:
                report["black_frames"].append(dict(
                    frame=index, at_us=stamp, duration_us=ends[stamp] - stamp
                ))
            if previous is not None:
                delta = sum(abs(a - b) for a, b in zip(sample, previous, strict=True))
                changes.append((delta / len(sample), index, stamp))
            previous = sample
            frame = av.VideoFrame(1280, 800, "rgba")
            frame.planes[0].update(pixels)
            frame.pts, frame.time_base = stamp, US
            write(frame)
        write(None)
        report["largest_changes"] = [
            dict(frame=index, at_us=stamp, mean_rgb_delta=round(delta, 3))
            for delta, index, stamp in heapq.nlargest(10, changes)
        ]

    with av.open(str(movie)) as container:
        track = container.streams.video[0]
        if (track.width, track.height) != (1280, 800) or track.time_base != US:
            raise ValueError("Unexpected geometry or time base")
        if track.duration != report["duration_us"]:
            raise ValueError("Encoded duration differs from the take")
        if [frame.pts for frame in container.decode(track)] != pts:
            raise ValueError("Decoded frame times differ from QEMU")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    encode(Path(sys.argv[1]))
