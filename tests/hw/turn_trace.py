"""Summarize each desktop swap and connector in a compositor journal.

Enable HALMASUIT_LAB_FLIP_TIMING=1 and HALMASUIT_LAB_TURN_TRACE=1.
journalctl -b -u halmasuit.service -o cat | python3 tests/hw/turn_trace.py

The interval ending at or after promotion belongs to the desktop. Stage
times can overlap. Missing frame timings mean attribution was unavailable.
"""

import argparse
import json
import sys


STAGES = ("prev_dispatch_us", "dispatch_us", "scene_us", "draw_us", "sync_us",
          "queue_us", "deferred_submit_us", "kms_us", "feed_sample_us", "feed_ready_us")


def percentile(values, percent):
    return sorted(values)[(percent * len(values) - 1) // 100]


def phase(rows, desktop):
    if not rows:
        return {"flips": 0}
    gaps = [row["gap_us"] for row in rows]
    stages = {}
    for key in STAGES:
        values = [row[key] for row in rows if key in row]
        if values:
            stages[key] = percentile(values, 95)
    worst = max(rows, key=lambda row: row["gap_us"])
    return {
        "flips": len(rows),
        "p50_gap_us": percentile(gaps, 50),
        "p95_gap_us": percentile(gaps, 95),
        "max_gap_us": worst["gap_us"],
        "stage_p95": stages,
        "worst_end_relative_us": worst["gap_end_us"] - desktop,
        "worst": {key: value for key, value in worst.items()
                  if key not in ("message", "desktop_us", "connector")},
    }


def dispatch_overlaps(groups, desktop, worst):
    """Find render work between the preceding flip and its callback entry."""
    start = worst["gap_start_us"]
    end = start + worst.get("prev_dispatch_us", 0)
    for (swap, head), group in groups.items():
        if swap != desktop:
            continue
        # Old captures only timed the draw stage of a completed frame.
        # Do not mix those estimates with exact call boundaries.
        if "renders" in (group["end"] or {}):
            source = "render_frame"
            spans = ((r["start_us"], r["end_us"]) for r in group["calls"])
        else:
            source = "draw_us"
            spans = ((r["scene_start_us"] + r["scene_us"],
                      r["scene_start_us"] + r["scene_us"] + r["draw_us"])
                     for r in group["rows"]
                     if {"scene_start_us", "scene_us", "draw_us"} <= r.keys())
        for left, right in spans:
            overlap = min(end, right) - max(start, left)
            if overlap > 0:
                yield dict(connector=head, start_relative_us=left - desktop,
                           overlap_us=overlap, source=source)


def service_markers(text, desktop):
    """Read systemctl show output recorded during the same boot."""
    markers = []
    for block in text.strip().split("\n\n"):
        fields = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
        for name, key in (("exec", "ExecMainStartTimestampMonotonic"),
                          ("active", "ActiveEnterTimestampMonotonic")):
            stamp = int(fields.get(key, 0))
            if stamp and -1_000_000 <= stamp - desktop <= 4_000_000:
                markers.append(dict(unit=fields["Id"], event=name, relative_us=stamp - desktop))
    return sorted(markers, key=lambda item: item["relative_us"])


def summarize(lines, services=None):
    groups = {}
    for line in lines:
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(event, dict) or event.get("target") != "halmasuit::drm":
            continue
        fields = event.get("fields", {})
        message = fields.get("message")
        if message not in ("turn flip", "turn render", "turn trace end"):
            continue
        key = fields["desktop_us"], fields["connector"]
        group = groups.setdefault(key, {"rows": [], "calls": [], "end": None})
        if message == "turn flip":
            group["rows"].append(fields)
        elif message == "turn render":
            group["calls"].append(fields)
        else:
            group["end"] = fields

    for (desktop, connector), group in sorted(groups.items()):
        rows, end = group["rows"], group["end"]
        continuous = all(a["gap_end_us"] == b["gap_start_us"]
                         for a, b in zip(rows, rows[1:]))
        startup = phase([r for r in rows if desktop <= r["gap_end_us"] < desktop + 600_000],
                        desktop)
        if startup["flips"]:
            startup["dispatch_overlaps"] = list(dispatch_overlaps(groups, desktop, startup["worst"]))
        calls = group["calls"]
        report = {
            "connector": connector,
            "startup": startup,
            "desktop_us": desktop,
            "complete": bool(end and not end["overflow"] and end["flips"] == len(rows)
                             and end.get("renders", 0) == len(calls) and continuous),
            "expected_flips": end["flips"] if end else None,
            "overflow": end["overflow"] if end else None,
            "pre": phase([r for r in rows if r["gap_end_us"] < desktop], desktop),
            "post": phase([r for r in rows if r["gap_end_us"] >= desktop], desktop),
        }
        if calls or (end and "renders" in end):
            report["render_calls"] = [
                dict(start_relative_us=r["start_us"] - desktop,
                     wall_us=r["end_us"] - r["start_us"],
                     **{k: r[k] for k in ("cpu_us", "voluntary", "involuntary") if k in r})
                for r in calls
            ]
        if services is not None:
            report["services"] = service_markers(services, desktop)
        yield report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--services", type=argparse.FileType("r"),
                        help="systemctl --user show timing fields from the same boot")
    args = parser.parse_args()
    reports = list(summarize(sys.stdin, args.services.read() if args.services else None))
    if not reports:
        sys.exit("No turn trace found")
    print(json.dumps(reports, indent=2))
    if not all(report["complete"] for report in reports):
        sys.exit("Incomplete turn trace")
