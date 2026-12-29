"""Profile a settled gallery desktop through Halmasuit's offscreen profiler."""

import argparse
import hashlib
import json
import statistics
import subprocess
import tempfile
from pathlib import Path

DESKTOP = "halmasuit.visual.desktop"
PAIRS = 120
ROUNDS = 3


def desktop_config(manifest, shader):
    """Seed tracks at rest. The profiler advances iTime without firing cues."""
    config = json.loads(manifest)
    if config["type"] != "shader" or config["source"] != "main.glsl":
        raise ValueError("expected a main.glsl backdrop")
    config["source"] = str(shader.resolve())
    for name, binding in config.get("uniforms", {}).items():
        if binding["kind"] == "event_track":
            targets = binding["targets"]
            if DESKTOP in targets:
                binding["initial"] = targets[DESKTOP]["value"]
            elif targets.keys() - {"halmasuit.visual.shutdown"}:
                raise ValueError(f"cannot infer settled desktop value for {name}")
        elif binding["kind"].startswith("event_"):
            raise ValueError(f"{name} requires a live cue history")
    return config


def gpu_times(report):
    device = report["device"]
    if device["mesa_software"] is not False or device["timer_bits"] <= 0:
        raise ValueError(f"expected a hardware renderer with a GL timer, got {device}")
    if (report["heads"], report["head_size"], report["scene_hz"]) != (
        2,
        [2560, 1440],
        120,
    ):
        raise ValueError("expected two 1440p heads at scene rate 120 Hz")
    if (
        report["warmup_pairs"] < 1
        or report["pairs"] != PAIRS
        or len(report["samples"]) != ROUNDS
    ):
        raise ValueError("unexpected workload")
    times = []
    for i, sample in enumerate(report["samples"], 1):
        if (sample["case"], sample["round"], sample["submissions"]) != (
            "desktop",
            i,
            PAIRS * 2,
        ):
            raise ValueError(f"incomplete round {i}")
        elapsed = sample["gl_elapsed_ns"]
        if sample["disjoint"] or elapsed is None or elapsed <= 0:
            raise ValueError(f"invalid GPU timer in round {i}")
        times.append(elapsed / PAIRS / 1_000_000)
    return times


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--binary", default="target/release/halmasuit")
    args = parser.parse_args()
    manifest = (args.source / "wallpaper.json").read_bytes()
    shader = (args.source / "main.glsl").read_bytes()
    with tempfile.TemporaryDirectory() as tmp:
        glsl = Path(tmp) / "main.glsl"
        glsl.write_bytes(shader)
        config = Path(tmp) / "desktop.json"
        config.write_text(json.dumps(desktop_config(manifest, glsl)))
        report = json.loads(
            subprocess.check_output(
                [
                    args.binary,
                    "--preview",
                    "--profile",
                    config,
                    str(PAIRS),
                    str(ROUNDS),
                    "desktop",
                ]
            )
        )
    report["backdrop"] = args.source.name
    report["sha256"] = {
        "wallpaper.json": hashlib.sha256(manifest).hexdigest(),
        "main.glsl": hashlib.sha256(shader).hexdigest(),
    }
    times = gpu_times(report)
    report["gpu_ms_per_pair"] = times
    report["median_gpu_ms_per_pair"] = statistics.median(times)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
