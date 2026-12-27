"""Measure inner wp_presentation events on one fixed-rate Niri output."""

import json
import math
import re
import shlex
from itertools import pairwise
from pathlib import Path


def _percentiles(samples):
    """Nearest rank, including the tails of small samples."""
    ordered = sorted(samples)
    return {
        f"p{p}": ordered[math.ceil(len(ordered) * p / 100) - 1] / 1_000_000
        for p in (50, 99)
    }


def summarize(lines, output, millihz, frames):
    rows = [json.loads(line) for line in lines]
    assert len(rows) == frames, (output, frames, len(rows))
    # A superseded commit can be discarded before earlier feedback arrives.
    last_submit = 0
    for frame, row in enumerate(sorted(rows, key=lambda r: r["frame"]), 1):
        assert type(row["frame"]) is int and row["frame"] == frame, row
        assert type(row["submit_ns"]) is int and row["submit_ns"] > last_submit, row
        last_submit = row["submit_ns"]

    times = []
    latencies = []
    delivery = []
    last_received = 0
    for row in rows:
        if row["result"] == "discarded":
            continue
        assert row["result"] == "presented" and row["output"] == output, (output, row)
        for key in ("presented_ns", "received_ns", "refresh_ns", "sequence", "flags"):
            assert type(row[key]) is int and row[key] >= 0, row
        presented = row["presented_ns"]
        assert row["submit_ns"] <= presented <= row["received_ns"], row
        assert row["received_ns"] >= last_received, row
        last_received = row["received_ns"]
        assert not times or presented > times[-1], (times[-1:], row)
        # DRM mode rates are rounded to mHz and feedback periods to ns.
        refresh = row["refresh_ns"]
        assert refresh > 0 and abs(1_000_000_000_000 / refresh - millihz) <= 1, (
            millihz,
            row,
        )
        times.append(presented)
        latencies.append(presented - row["submit_ns"])
        delivery.append(row["received_ns"] - presented)

    assert len(times) >= 2, f"{output}: only {len(times)}/{frames} presented"
    # Keep gaps across discards. Hz is observed cadence, independent of the mode.
    intervals = [b - a for a, b in pairwise(times)]
    return {
        "output": output,
        "mode_millihz": millihz,
        "presented": len(times),
        "discarded": frames - len(times),
        "frequency_hz": len(intervals) * 1_000_000_000 / sum(intervals),
        "interval_ms": _percentiles(intervals),
        "submit_to_present_ms": _percentiles(latencies),
        "present_to_receive_ms": _percentiles(delivery),
    }


def assert_relayed(lines, trace):
    """Match inner feedback to the exact outer event, independent of dispatch delay."""
    outer = set()
    for payload in re.findall(r"wp_presentation_feedback[@#]\d+\.presented\(([\d, ]+)\)", trace):
        hi, lo, ns, refresh, seq_hi, seq_lo, flags = map(int, payload.split(","))
        # Niri composites the app. Only the outer buffer can be zero-copy.
        outer.add((((hi << 32) | lo) * 1_000_000_000 + ns, refresh, (seq_hi << 32) | seq_lo, flags & 7))
    for line in lines:
        row = json.loads(line)
        if row["result"] == "presented":
            key = (row["presented_ns"], row["refresh_ns"], row["sequence"], row["flags"])
            assert key in outer, f"no matching host presentation for {row}"


def measure(vm, launch, client, path, output, millihz, frames):
    args = shlex.join(
        [
            f"HALMASUIT_TIMING_FILE={path}",
            f"HALMASUIT_TIMING_EXPECT_OUTPUT={output}",
            f"HALMASUIT_TIMING_FRAMES={frames}",
            client,
        ]
    )
    vm.succeed(f"{launch} {args}", timeout=120)
    vm.copy_from_vm(path)
    trace = vm.out_dir / Path(path).name
    summary = summarize(trace.read_text().splitlines(), output, millihz, frames)
    print(trace.name, json.dumps(summary, sort_keys=True))
    return summary
