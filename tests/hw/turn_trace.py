"""Summarize each desktop swap and connector in a compositor journal.

Enable HALMASUIT_LAB_FLIP_TIMING=1 and HALMASUIT_LAB_TURN_TRACE=1.
journalctl -b -u halmasuit.service -o cat | python3 tests/hw/turn_trace.py

The interval ending at or after promotion belongs to the desktop. Stage
times can overlap. Missing frame timings mean attribution was unavailable.
"""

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


def summarize(lines):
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
        if message not in ("turn flip", "turn trace end"):
            continue
        key = fields["desktop_us"], fields["connector"]
        group = groups.setdefault(key, {"rows": [], "end": None})
        if message == "turn flip":
            group["rows"].append(fields)
        else:
            group["end"] = fields

    for (desktop, connector), group in sorted(groups.items()):
        rows, end = group["rows"], group["end"]
        continuous = all(a["gap_end_us"] == b["gap_start_us"]
                         for a, b in zip(rows, rows[1:]))
        yield {
            "connector": connector,
            "desktop_us": desktop,
            "complete": bool(end and not end["overflow"] and end["flips"] == len(rows)
                             and continuous),
            "expected_flips": end["flips"] if end else None,
            "overflow": end["overflow"] if end else None,
            "pre": phase([r for r in rows if r["gap_end_us"] < desktop], desktop),
            "post": phase([r for r in rows if r["gap_end_us"] >= desktop], desktop),
        }


if __name__ == "__main__":
    reports = list(summarize(sys.stdin))
    if not reports:
        sys.exit("No turn trace found")
    print(json.dumps(reports, indent=2))
    if not all(report["complete"] for report in reports):
        sys.exit("Incomplete turn trace")
