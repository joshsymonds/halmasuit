"""Review Hexrain's system-unlock turn in the raw 1280 x 800 QEMU stream."""

import json
from pathlib import Path
import sys


def check_turn(samples):
    # The fixture has an empty desktop. Ignore the top bar and average
    # blue minus red over a grid. Gray is near zero, blue above 20. A stale
    # blue desktop followed by a gray frame fails even if both are bright.
    if not samples or abs(samples[0][1]) > 4 or samples[-1][1] < 15:
        raise ValueError("Expected a gray lock screen and a blue desktop")
    peak = samples[0]
    for index, blue in samples:
        if blue < peak[1] - 8:
            raise ValueError(
                f"Wallpaper reversed from {peak[1]:.1f} at frame {peak[0]} "
                f"to {blue:.1f} at frame {index}"
            )
        if blue > peak[1]:
            peak = index, blue
    if not any(5 <= blue <= 13 for _, blue in samples):
        raise ValueError("No intermediate wallpaper colors during unlock")


def review(folder):
    stamps = [int(line.split()[0]) for line in (folder / "frames.tsv").read_text().splitlines()]
    events = [json.loads(row) for row in (folder / "marks.jsonl").read_text().splitlines()]
    marks = {event["event"]: event["us"] for event in events}
    stop = marks.get("shutdown", marks["end"])
    size = 1280 * 800 * 4
    if (folder / "frames.rgba").stat().st_size != len(stamps) * size:
        raise ValueError("Raw frame count differs from the timestamp index")
    samples = []
    with (folder / "frames.rgba").open("rb") as raw:
        for index, stamp in enumerate(stamps):
            if marks["reauthenticate"] <= stamp < stop:
                raw.seek(index * size)
                frame = raw.read(size)
                start = 64 * 1280 * 4
                red = frame[start::4 * 317]
                blue = frame[start + 2::4 * 317]
                samples.append((index, (sum(blue) - sum(red)) / len(red)))
    check_turn(samples)
    print(f"Hexrain unlock passed across {len(samples)} consecutive display updates")


if __name__ == "__main__":
    review(Path(sys.argv[1]))
