"""Check the native Studio window on a disposable headless GLES Sway output.

Set WLR_RENDER_DRM_DEVICE or HALMASUIT_PREVIEW_RENDER_NODE to select a
render node for both processes. Set both to select them independently.
"""

import argparse
import json
import os
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from legacy import legacy_project
from pointer import pointer


@contextmanager
def child(*args, env):
    process = subprocess.Popen(args, env=env, cwd=env["HOME"])
    try:
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=3)


def wait(description, process, probe):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"{process.args[0]} exited with {process.returncode}")
        result = probe()
        if result:
            return result
        time.sleep(0.1)
    raise TimeoutError(description)


def capture(env, *regions):
    data = subprocess.check_output(
        ["grim", "-o", "HEADLESS-1", "-t", "ppm", "-"], env=env, timeout=5
    )
    header = b"P6\n1252 1432\n255\n"
    if not data.startswith(header) or len(data) != len(header) + 1252 * 1432 * 3:
        raise ValueError(f"unexpected grim output {data[:24]!r}")

    def sample(left, top, right, bottom):
        # Sample every fourth pixel on both axes in grim's packed RGB output.
        pixels = []
        for y in range(top, bottom, 4):
            row = len(header) + 3 * 1252 * y
            for x in range(left, right, 4):
                i = row + 3 * x
                pixels.append(data[i:i + 3])
        return pixels

    if regions:
        return tuple(sample(*region) for region in regions)

    # In a tall tile the inspector sits below the full-width preview.
    # Stay inside the image, clear of controls, telemetry and the timeline.
    return sample(80, 260, 1160, 615), sample(50, 964, 1190, 1280)


def colors(pixels):
    # Ignore low-bit noise on otherwise blank surfaces.
    return len({(r >> 4, g >> 4, b >> 4) for r, g, b in pixels})


def difference(boot, desktop):
    changed = sum(any(abs(a - b) >= 16 for a, b in zip(p, q))
                  for p, q in zip(boot, desktop, strict=True))
    return changed / len(boot)


def paused(phase, ms, attach, process, env, boot=None):
    attach(json.dumps({"op": "seek", "ms": ms}))
    last = None
    detail = "waiting for paused render"

    def probe():
        nonlocal last, detail
        state = attach("status")
        if state["diagnostic"]:
            raise RuntimeError(state["diagnostic"])
        if (state["playing"] or state["phase"] != phase or state["ms"] != ms
                or state["rendered_ms"] != ms or state["rendered_revision"] != state["revision"]):
            last = None
            return None

        # A completed render can precede presentation. Retry stale output
        # and require the same viewport twice while the inspector stays live.
        view, chrome = capture(env)
        view_colors, chrome_colors = colors(view), colors(chrome)
        detail = f"{view_colors} preview colors, {chrome_colors} inspector colors"
        stable = view == last
        last = view
        if min(view_colors, chrome_colors) < 32:
            return None
        if boot is not None:
            changed = difference(boot, view)
            detail += f", {changed:.1%} preview pixels changed from Boot"
            if changed < 0.25:
                return None
        return view if stable else None

    try:
        pixels = wait(f"stable {phase} window at {ms} ms", process, probe)
    except TimeoutError as error:
        raise TimeoutError(f"{error} ({detail})") from None
    print(f"{phase} at {ms} ms, {detail}", flush=True)
    return pixels


def sign_in_frame(env, selected):
    # Inside the Sign in arrow, clear of Sign out and the Desktop card.
    # graph.rs changes both fill and ink on selection. Hover only adds a
    # teal outline. Read the cue and the inspector from the same frame.
    arrow, canvas = capture(env, (508, 612, 544, 652), (700, 156, 912, 262))
    fill, ink = ((49, 43, 37), (244, 198, 134)) if selected else (
        (16, 23, 33), (116, 217, 204)
    )

    def matches(color, tolerance):
        return sum(all(abs(a - b) <= tolerance for a, b in zip(pixel, color))
                   for pixel in arrow)

    if matches(fill, 4) > len(arrow) // 2 and matches(ink, 16) >= 2:
        return canvas
    return None


def audition(attach, process, env, root, display):
    """Selecting Sign in loops the edge, leaving the actual Greeter frame alone."""
    before = root / "before.png"
    during = root / "during.png"
    state = wait("Main greeter", process, lambda: ready(attach("status")))
    attach(json.dumps({"op": "viewport", "path": str(before)}))
    with pointer(root, display, 1252, 1432) as click:
        click(646, 29)  # Lifecycle
        wait("unselected Sign in arrow", process, lambda: sign_in_frame(env, False))
        click(525, 631)  # Sign in
        first = wait("selected Sign in arrow", process, lambda: sign_in_frame(env, True))

        def sample():
            frame = sign_in_frame(env, True)
            if frame is None:
                raise RuntimeError("Sign in lost selection during audition")
            return frame

        # Selection can precede the new texture. After visible movement,
        # anchor the comparison on a held endpoint of the clip.
        wait("moving transition", process, lambda: difference(first, sample()) > 0.2)
        previous = None

        def held():
            nonlocal previous
            frame = sample()
            stable = previous is not None and difference(previous, frame) < 0.01
            previous = frame
            return frame if stable else None

        endpoint = wait("held Sign in frame", process, held)

        def changed():
            return difference(endpoint, sample())

        # A single cut or a one-shot transition cannot establish looping.
        wait("Sign in departure", process, lambda: changed() > 0.2)
        wait("Sign in return", process, lambda: changed() < 0.05)
        wait("Sign in second departure", process, lambda: changed() > 0.2)
        now = attach(json.dumps({"op": "viewport", "path": str(during)}))
        for field in ("scenario", "ms", "revision", "draft", "rendered_ms", "sampled"):
            assert state[field] == now[field], field
        assert before.read_bytes() == during.read_bytes()
        click(1024, 170)  # Play in Simulator
        wait("Play in Simulator", process, lambda: attach("status")["playing"])
        attach("pause")


def ready(state):
    if state["diagnostic"]:
        raise RuntimeError(state["diagnostic"])
    if state["scenario"] == "Main" and state["rendered_ms"] == state["ms"] == 8500:
        return state
    return None


def check_window(binary, process, env, root, display):
    def cli(*args):
        return json.loads(subprocess.check_output([binary, *args], env=env, timeout=5))

    target, = wait("Studio registration", process, lambda: cli("list"))

    def attach(command):
        state = cli("attach", target, command)
        if state.get("error"):
            raise RuntimeError(state["error"])
        return state

    audition(attach, process, env, root, display)
    attach(json.dumps({"op": "open", "path": str(legacy_project(root))}))
    boot = paused("boot", 1500, attach, process, env)
    paused("desktop", 8500, attach, process, env, boot)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("studio", type=Path)
    parser.add_argument("sway", type=Path, help="unwrapped Sway executable")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="hs-", dir="/tmp") as tmp:
        root = Path(tmp)
        config = root / "config"
        config.write_text(
            "xwayland disable\ndefault_border none\nswaybg_command -\n"
            "output HEADLESS-1 mode 1252x1432\n"
        )
        # No inherited display, socket descriptor, runtime directory or Sway IPC.
        sway_node = os.environ.get("WLR_RENDER_DRM_DEVICE")
        preview_node = os.environ.get("HALMASUIT_PREVIEW_RENDER_NODE")
        env = dict(PATH=os.environ["PATH"], HOME=tmp, XDG_RUNTIME_DIR=tmp, TMPDIR=tmp,
                   WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="gles2",
                   WLR_RENDER_DRM_DEVICE=sway_node or preview_node or "/dev/dri/renderD128")
        with child(args.sway.absolute(), "--unsupported-gpu", "-c", config, env=env) as sway:
            def sockets():
                return [p for p in root.glob("wayland-*") if not p.is_symlink() and p.is_socket()]

            display, = wait("private Sway socket", sway, sockets)
            client = dict(env, WAYLAND_DISPLAY=str(display))
            if preview_node or sway_node:
                client["HALMASUIT_PREVIEW_RENDER_NODE"] = preview_node or sway_node
            binary = args.studio.absolute()
            with child(binary, "open", env=client) as studio:
                check_window(binary, studio, client, root, display)


if __name__ == "__main__":
    main()
