"""Report completed primary-plane paths per connector from journalctl -o cat."""

import argparse
import json
import sys
from pathlib import Path

import frame_report

FALLBACK = ("gpu_scene", "gpu_buffer", "gpu_format", "gpu_rejected", "gpu_other")
COUNTS = ("intervals", "direct_primary", "gpu_composed", "cpu_copy", "unattributed", *FALLBACK)


def probe_bounds(rows, metadata):
    """Bracket whole windows with steady-state inner presentation timestamps."""
    frame_report.analyze(rows, metadata)
    if any(row["flags"] & 8 for row in rows if row["result"] == "presented"):
        raise ValueError("Unexpected inner zero-copy feedback for the hosted SHM probe")
    times = [r["presented_ns"] // 1000 for r in rows[metadata["warmup"]:]
             if r["result"] == "presented"]
    return times[0], times[-1]


def summarize(lines, bounds=None):
    reports = {}
    for line in lines:
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(event, dict) or event.get("target") != "halmasuit::drm":
            continue
        row = event.get("fields")
        if not isinstance(row, dict) or row.get("message") != "flip cadence":
            continue
        name = row.get("connector")
        if not isinstance(name, str) or not name:
            raise ValueError("Missing connector")
        for key in ("start_us", "flip_us", *COUNTS):
            if type(row.get(key)) is not int or row[key] < 0:
                raise ValueError(f"{name} missing or invalid {key}")
        if (not row["intervals"] or not 0 < row["start_us"] < row["flip_us"]
                or row["gpu_composed"] != sum(row[k] for k in FALLBACK)
                or row["intervals"] != (row["direct_primary"] + row["gpu_composed"]
                                       + row["cpu_copy"] + row["unattributed"])):
            raise ValueError(f"{name} inconsistent cadence window")
        if bounds and (row["start_us"] < bounds[0] or row["flip_us"] > bounds[1]):
            continue
        if name not in reports:
            reports[name] = dict.fromkeys(COUNTS, 0)
            reports[name].update(windows=0, direct_windows=0, start_us=row["start_us"],
                                 flip_us=row["start_us"])
        report = reports[name]
        if row["start_us"] != report["flip_us"]:
            raise ValueError(f"{name} discontinuous cadence windows")
        report["flip_us"] = row["flip_us"]
        report["windows"] += 1
        report["direct_windows"] += int(row["direct_primary"] > 0)
        for key in COUNTS:
            report[key] += row[key]
    if not reports:
        raise ValueError("No flip cadence windows found")
    return reports


def check(reports, connector, path, minimum):
    report = reports.get(connector)
    if not report or minimum < 1 or report["windows"] < minimum:
        raise ValueError(f"{connector} requires at least {minimum} windows")
    if report["unattributed"]:
        raise ValueError(f"{connector} has unattributed flips")
    if path == "direct":
        if report["direct_windows"] != report["windows"]:
            raise ValueError(f"{connector} needs completed direct scanout in each window")
    elif report[{"gpu": "gpu_composed", "copy": "cpu_copy"}[path]] != report["intervals"]:
        raise ValueError(f"{connector} expected only {path} completions")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", type=Path, help="same-boot hosted frame-report directory")
    parser.add_argument("--connector")
    parser.add_argument("--expect", choices=("direct", "gpu", "copy"))
    parser.add_argument("--min-windows", type=int, default=1)
    args = parser.parse_args()
    if args.connector and args.capture:
        parser.error("--capture already specifies the measured connector")
    if (args.connector or args.min_windows != 1) and not args.expect:
        parser.error("checks require --expect")
    if args.expect and not (args.connector or args.capture):
        parser.error("--expect requires --connector or --capture")
    try:
        bounds = None
        if args.capture:
            metadata = json.loads((args.capture / "hosted.json").read_text())
            args.connector = metadata["output"]
            bounds = probe_bounds(frame_report.read_rows(args.capture / "hosted.jsonl"), metadata)
        summaries = summarize(sys.stdin, bounds)
        if args.capture and args.connector not in summaries:
            raise ValueError("No whole windows for the captured connector")
        print(json.dumps(summaries, indent=2, sort_keys=True))
        if args.expect:
            check(summaries, args.connector, args.expect, args.min_windows)
    except (ValueError, KeyError, OSError) as error:
        sys.exit(str(error))
