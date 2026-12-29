"""Capture a serialized fullscreen Wayland workload or report a paired VM run."""

import argparse
from html import escape
from itertools import pairwise
import json
import math
import os
from pathlib import Path
import subprocess
import tempfile


def analyze(rows, meta):
    frames = meta["frames"]
    warmup = meta.get("warmup", 0)
    if frames < 2 or warmup < 0 or len(rows) != frames + warmup or meta["mode_millihz"] <= 0:
        raise ValueError("Incomplete capture or missing output mode")
    period = 1e12 / meta["mode_millihz"]
    samples, clocks, seq = [], [], []
    previous = last_stamp = variable = 0
    hardware = not meta.get("vm", False)
    for index, row in enumerate(rows, 1):
        if row["frame"] != index or row["submit_ns"] <= previous:
            raise ValueError(f"Out-of-order submission {index}")
        previous = row["submit_ns"]
        if row["result"] == "discarded":
            samples.append(None)
            continue
        if row["result"] != "presented" or row["output"] != meta["output"]:
            raise ValueError(f"Unexpected output or result at frame {index}")
        stamp = row["presented_ns"]
        if not previous <= stamp <= row["received_ns"] or stamp <= last_stamp:
            raise ValueError(f"Invalid presentation clock at frame {index}")
        last_stamp = stamp
        samples.append((stamp - previous) / 1e6)
        if index <= warmup:
            continue
        if row["refresh_ns"] == 0:
            # wp_presentation v1 has no way to distinguish variable from unknown.
            variable += 1
        elif abs(row["refresh_ns"] - period) > period * 0.005:
            raise ValueError(f"Output refresh changed at frame {index}")
        hardware &= (row["flags"] & 7) == 7 and row["sequence"] > 0
        seq.append(row["sequence"])
        clocks.append(stamp)
    startup, samples = samples[:warmup], samples[warmup:]

    if len(clocks) < 2:
        raise ValueError("Need at least two presented frames")
    steps = [b - a for a, b in pairwise(seq)]
    hardware &= min(steps) > 0
    skipped = sum(step - 1 for step in steps) if hardware else None
    discarded = frames - len(seq)
    ordered = sorted(ms for ms in samples if ms is not None)
    return dict(**meta, startup=startup, samples=samples, variable=variable, skipped=skipped, discarded=discarded,
                consecutive=(not discarded and not skipped) if hardware else None,
                within=sum(ms <= period / 1e6 for ms in ordered), period_ms=period / 1e6,
                p50_ms=ordered[math.ceil(len(seq) * .50) - 1],
                p99_ms=ordered[math.ceil(len(seq) * .99) - 1],
                frequency_hz=(len(seq) - 1) * 1e9 / (clocks[-1] - clocks[0]))


def check_mode(native, hosted):
    for key in ("output", "mode_millihz", "size", "frames", "warmup", "vm", "niri", "probe"):
        if native.get(key) != hosted.get(key):
            raise ValueError(f"Unmatched {key}. Use the same monitor, build and workload.")


def compare(native, hosted):
    check_mode(native, hosted)
    for run in (native, hosted):
        if run["variable"] not in (0, run["frames"] - run["discarded"]):
            raise ValueError("Refresh policy changed during measurement. Repeat with a stable refresh policy.")
    if bool(native["variable"]) != bool(hosted["variable"]):
        raise ValueError("Refresh policies differ or are unknown. Match both refresh policies.")
    return {k: hosted[k] - native[k] for k in ("p50_ms", "p99_ms")}


def chart(samples, scale, period, offset=0):
    width = 960
    unit = width / len(samples)
    def y(ms):
        return 148 - 138 * ms / scale
    bars = []
    for i, ms in enumerate(samples):
        color = "#ff8793" if ms is None else "#ffce85" if ms > period else "#69e6cb"
        top = y(scale if ms is None else ms)
        label = "discarded" if ms is None else f"{ms:.3f} ms"
        bars.append(f'<rect x="{i * unit:.3f}" y="{top:.3f}" width="{unit:.3f}" '
                    f'height="{148 - top:.3f}" fill="{color}"><title>Frame {offset+i+1} · {label}</title></rect>')
    line = y(period)
    return (f'<svg viewBox="0 0 960 160" role="img" aria-label="Submission to presentation, milliseconds">'
            + ''.join(bars) + f'<path d="M0 {line}h960" stroke="#eee" stroke-dasharray="6 3"/></svg>')


def document(runs):
    first = next(iter(runs.values()))
    peak = max(max(ms for ms in run["samples"] if ms is not None) for run in runs.values())
    scale = max(first["period_ms"] * 1.25, peak)
    size = " × ".join(map(str, first["size"]))
    label = "Software VM" if first.get("vm") else "Wayland fullscreen probe"
    body = [f"""<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Halmasuit · Presentation timing</title>
<style>
*{{box-sizing:border-box}}body{{margin:0 auto;padding:5vw 4vw;background:#0b0e18;color:#ebf0fd;
max-width:1080px;font:16px/1.5 system-ui}}h1{{font-size:clamp(28px,5vw,56px);letter-spacing:-.04em;margin:.2em 0}}
header,b{{color:#69e6cb}}h2{{margin-bottom:8px}}section{{padding:12px 0 22px;border-top:1px solid #384155}}
p,small{{color:#b6c2d6}}svg{{width:100%;background:#131a28;margin:14px 0 4px}}
strong{{font-size:24px;display:block}}.grid{{display:flex;gap:10px 32px;flex-wrap:wrap}}
.grid div{{color:#b6c2d6}}strong{{color:#ebf0fd;font-variant-numeric:tabular-nums}}
</style><header>HALMASUIT &nbsp; / &nbsp; {label}</header>
<h1>From commit to display flip</h1>
<p>{escape(first["output"])} · {size} · {first["mode_millihz"]/1000:g} Hz · {first["period_ms"]:.3f} ms per nominal refresh</p>"""]
    for key, run in runs.items():
        title = "Niri on Halmasuit" if key == "hosted" else "Standalone Niri"
        count = run["frames"]
        startup = run["startup"]
        offset = len(startup)
        period = run["period_ms"]
        skipped = run["skipped"]
        result = {True: "One presentation per consecutive refresh",
                  False: "Gaps or discarded frames",
                  None: "Consecutive refreshes unverified"}[run["consecutive"]]
        body.append(f'<section><h2>{title}</h2>')
        if startup:
            limit = max(scale, max(ms or 0 for ms in startup))
            body.append(f'<details><summary>First {offset} frames · {startup.count(None)} discarded during startup'
                        f' · excluded from comparison</summary>{chart(startup, limit, period)}</details>')
            result = "Steady state · " + result
        body.append(f'<p>{result}</p><div class="grid">')
        for value, term in [(f'{count-run["discarded"]} / {count}', "Presented"),
                            (f'{run["within"]} / {count}', "Within one period"),
                            (f'{run["p50_ms"]:.3f} ms', "Median"),
                            (f'{run["p99_ms"]:.3f} ms', "99th percentile"),
                            ("Unknown" if skipped is None else skipped, "Skipped refreshes")]:
            body.append(f'<div><strong>{value}</strong>{term}</div>')
        body.append('</div>' + chart(run["samples"], scale, period, offset))
        body.append(f'<small>Frames {offset+1}–{offset+count} · scale 0–{scale:.2f} ms · {run["discarded"]} discarded · '
                    f'{run["variable"]} variable or unknown refresh reports</small></section>')
    if len(runs) == 2 and not first.get("vm"):
        try:
            delta = compare(runs["native"], runs["hosted"])
            body.append(f'<b>Hosted minus standalone</b> &nbsp; Median {delta["p50_ms"]:+.3f} ms · '
                        f'99th percentile {delta["p99_ms"]:+.3f} ms')
        except ValueError as exc:
            body.append(f'<b>Comparison unavailable.</b> {escape(str(exc))}')
    if first.get("vm"):
        body.append("<b>Virtual display. The guest clock can exceed the configured refresh rate. "
                    "These timings cannot establish hardware performance or an A/B latency difference.</b>")
    body.append("""<p>The dashed line marks one nominal refresh. Amber frames took longer.
Red bars indicate discarded submissions. Hover over a bar for its timing.</p>
<p>One fullscreen client changes a 64 × 64 patch and waits for presentation feedback
and a frame callback before submitting again. Times start just before the client commits
and end at the reported presentation timestamp. Percentiles include every presented sample in the measurement window.
Consecutive delivery requires hardware timestamps, hardware completion, synchronized presentation
and advancing refresh counters. The probe measures neither input-to-photon latency nor game throughput.</p></html>""")
    return "".join(body)


def capture(directory, label, output, frames):
    head = json.loads(subprocess.check_output(["niri", "msg", "-j", "outputs"]))[output]
    if head["current_mode"] is None:
        raise ValueError(f"{output} is disabled")
    if (head.get("make") == "Halmasuit") != (label == "hosted"):
        raise ValueError("Capture label does not match the running Niri output")
    mode = head["modes"][head["current_mode"]]
    client = "halmasuit-toplevel-test-client"
    # Predetermine the same startup window for both sessions before any
    # data arrives. Keep all records, including discarded startup frames.
    warmup = math.ceil(mode["refresh_rate"] / 1000)
    metadata = dict(output=output, frames=frames, warmup=warmup, size=[mode["width"], mode["height"]],
                    mode_millihz=mode["refresh_rate"], vm=False,
                    niri=json.loads(subprocess.check_output(["niri", "msg", "-j", "version"]))["compositor"],
                    probe=os.environ.get("HALMASUIT_PROBE_VERSION", "development"))
    if (directory / "pacing.json").exists():
        raise ValueError("Choose a directory separate from VM results.")
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"{label}.jsonl"
    if path.exists():
        raise ValueError(f"{path} already exists. Choose a fresh directory.")
    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        trace = Path(tmp) / "frames.jsonl"
        subprocess.run([client], check=True, env=dict(os.environ,
                       HALMASUIT_TIMING_FILE=str(trace), HALMASUIT_TIMING_FRAMES=str(frames + warmup),
                       HALMASUIT_TIMING_EXPECT_OUTPUT=output))
        analyze(read_rows(trace), metadata)
        trace.rename(path)
    path.with_suffix(".json").write_text(json.dumps(metadata, indent=2) + "\n")


def read_rows(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def report(directory):
    vm = directory / "pacing.json"
    modes = json.loads(vm.read_text()) if vm.exists() else {}
    runs = {}
    for label in ("native", "hosted"):
        trace = directory / f"{label}.jsonl"
        if not trace.exists():
            continue
        if modes:
            mode = modes[label]
            metadata = {k: mode[k] for k in ("output", "mode_millihz", "size")}
            metadata.update(vm=True, frames=mode["presented"] + mode["discarded"])
        else:
            metadata = json.loads(trace.with_suffix(".json").read_text())
        runs[label] = analyze(read_rows(trace), metadata)
    if not runs:
        raise ValueError("No frame captures in this directory")
    if len(runs) == 2:
        check_mode(runs["native"], runs["hosted"])
    html = directory / "index.html"
    html.write_text(document(runs))
    print(html)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(required=True, dest="action")
    record = sub.add_parser("capture")
    record.add_argument("label", choices=["native", "hosted"])
    record.add_argument("output")
    record.add_argument("directory", type=Path)
    record.add_argument("--frames", type=int, default=600)
    sub.add_parser("report").add_argument("directory", type=Path)
    args = cli.parse_args()
    try:
        directory = args.directory.resolve()
        if args.action == "capture":
            if not 2 <= args.frames <= 10000:
                cli.error("Use 2 to 10000 frames.")
            capture(directory, args.label, args.output, args.frames)
        report(directory)
    except (KeyError, ValueError, OSError, subprocess.CalledProcessError) as exc:
        cli.error(str(exc))


if __name__ == "__main__":
    main()
