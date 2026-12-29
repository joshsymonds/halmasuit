"""Read-only local observer for design/playback-measurements.md."""

import argparse
import json
import os
import re
import sys
import time
from pathlib import Path


def stat(path):
    # comm may itself contain spaces and closing parentheses. State is field 3.
    fields = path.read_bytes().rsplit(b") ", 1)[1].split()
    if fields[0] in (b"Z", b"X"):
        raise ValueError(f"{path} exited")
    return int(fields[19]), int(fields[11]) + int(fields[12])


def snapshot(process):
    start, ticks = stat(process / "stat")
    threads = {}
    for task in (process / "task").iterdir():
        born, _ = stat(task / "stat")
        counters = tuple(map(int, (task / "schedstat").read_text().split()))
        if len(counters) != 3 or not any(counters):
            raise ValueError(f"unavailable schedstat for {task}")
        threads[task.name, born] = counters
    if not threads or stat(process / "stat")[0] != start:
        raise ValueError(f"{process} changed during snapshot")
    return start, ticks, threads


def delta(before, after, elapsed_ns, hz, wait_enabled):
    start, ticks, threads = before
    end, final_ticks, final = after
    if start != end or threads.keys() != final.keys():
        raise ValueError("process or thread set changed")
    totals = [0, 0, 0]
    for key, counters in threads.items():
        for i, value in enumerate(counters):
            diff = final[key][i] - value
            if diff < 0:
                raise ValueError("scheduler counter regressed")
            totals[i] += diff
    if final_ticks < ticks:
        raise ValueError("process CPU regressed")
    runtime, wait, slices = totals
    return {
        "start_ticks": start,
        "threads": len(threads),
        "process_cpu_ms": (final_ticks - ticks) * 1000 / hz,
        "runtime_ns": runtime,
        "core_percent": 100 * runtime / elapsed_ns,
        "runqueue_ns": wait if wait_enabled else None,
        "timeslices": slices,
    }


def tgid(pid):
    status = Path(f"/proc/{pid}/status").read_text(errors="replace")
    return int(
        next(
            line.split()[1] for line in status.splitlines() if line.startswith("Tgid:")
        )
    )


def pcm(path, owner):
    try:
        status = path.read_text().strip()
    except FileNotFoundError:
        return "absent", None
    if status == "closed":
        return status, None
    fields = {
        key.strip(): value.strip()
        for key, _, value in (line.partition(":") for line in status.splitlines())
    }
    # ALSA may report the thread that opened the substream.
    if tgid(int(fields["owner_pid"])) != owner:
        raise ValueError("unexpected PCM owner")
    state = fields["state"]
    return state, int(fields["hw_ptr"]) if state == "RUNNING" else None


def recovery(read, seconds):
    start = time.monotonic_ns()
    if read()[0] != "RUNNING":
        raise ValueError("start replug with playback running")
    print("Unplug and reconnect the lab DAC once", file=sys.stderr, flush=True)
    previous = start
    edges = {}
    first_ptr = None
    while True:
        time.sleep(0.02)
        begin = time.monotonic_ns()
        state, ptr = read()
        now = time.monotonic_ns()
        if now - start > seconds * 1_000_000_000:
            return {"edges_ns": edges, "timeout": True}
        if state == "absent":
            if "present" in edges:
                raise ValueError("second disconnect")
            edges.setdefault("absent", [previous, now])
        elif "absent" in edges:
            edges.setdefault("present", [previous, now])
            if state == "RUNNING":
                running = edges.setdefault("running", [previous, now])
                if first_ptr is None:
                    first_ptr = ptr
                elif ptr != first_ptr:
                    present = edges["present"]
                    bounds = [max(0, running[0] - present[1]), running[1] - present[0]]
                    return {
                        "edges_ns": edges,
                        "progress_ns": now,
                        "timeout": False,
                        "present_to_running_ns": bounds,
                    }
            elif first_ptr is not None:
                raise ValueError("PCM stopped before progress")
        # Bracket each transition from before the preceding read through
        # the end of the new read, including any scheduling delay.
        previous = begin


def measure(args, pids):
    path = Path("/proc/asound") / args.card / "pcm0p/sub0/status"
    owner = pids.get("output", pids["pipewire"])

    def read():
        return pcm(path, owner)

    processes = {role: Path(f"/proc/{pid}") for role, pid in pids.items()}
    if args.phase == "replug":

        def identities():
            return {role: stat(p / "stat")[0] for role, p in processes.items()}

        before = identities()
        result = recovery(read, args.seconds)
        if before != identities():
            raise ValueError("process replaced during replug")
        return result

    def sample():
        state, ptr = read()
        if state == "absent" or (args.phase == "play" and state != "RUNNING"):
            raise ValueError(f"unexpected PCM state {state}")
        begin = time.monotonic_ns()
        data = {role: snapshot(p) for role, p in processes.items()}
        end = time.monotonic_ns()
        return (begin + end) // 2, end - begin, state, ptr, data

    hz = os.sysconf("SC_CLK_TCK")
    enabled = Path("/proc/sys/kernel/sched_schedstats")
    wait = enabled.exists() and enabled.read_text().strip() == "1"
    start, span, state, ptr, before = sample()
    time.sleep(args.seconds)
    end, last_span, last_state, last_ptr, after = sample()
    if state != last_state or (args.phase == "play" and ptr == last_ptr):
        raise ValueError("PCM state changed or hardware pointer did not advance")
    rows = {
        role: delta(before[role], after[role], end - start, hz, wait)
        for role in processes
    }
    return {
        "start_ns": start,
        "elapsed_ns": end - start,
        "scan_ns": [span, last_span],
        "pcm": state,
        "hz": hz,
        "processes": rows,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arm", required=True, choices=["stock", "native"])
    parser.add_argument("phase", choices=["idle", "play", "replug"])
    parser.add_argument("--card", required=True, help="stable ALSA card ID")
    parser.add_argument("--seconds", type=int, default=60)
    roles = ["pipewire", "wireplumber", "player", "adapter", "output"]
    for role in roles:
        parser.add_argument("--" + role, type=int, metavar="PID")
    args = parser.parse_args()
    if args.seconds <= 0 or not re.fullmatch(r"[A-Za-z0-9_-]+", args.card):
        parser.error("expected positive duration and an ALSA card ID")
    required = ["pipewire", "wireplumber"]
    if args.phase != "idle":
        required.append("player")
    if args.arm == "native":
        required.extend(["adapter", "output"])
    pids = {role: vars(args)[role] for role in roles if vars(args)[role] is not None}
    if set(pids) != set(required) or len(set(pids.values())) != len(required):
        parser.error("supply distinct process IDs for " + ", ".join(required))
    try:
        if any(pid <= 0 or tgid(pid) != pid for pid in pids.values()):
            parser.error("supply process leaders only")
        result = measure(args, pids)
    except (OSError, ValueError, KeyError) as error:
        parser.error(str(error))
    print(
        json.dumps(
            dict(
                arm=args.arm,
                phase=args.phase,
                card=args.card,
                seconds=args.seconds,
                pids=pids,
                **result,
            ),
            indent=2,
        )
    )
    return int(result.get("timeout", False))


if __name__ == "__main__":
    sys.exit(main())
