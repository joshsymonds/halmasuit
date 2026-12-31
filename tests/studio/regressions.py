"""Interactions between the installed command, document, scene and worker."""

import fcntl
import io
import json
import os
import selectors
import shutil
import socket
import struct
import termios
import time
from pathlib import Path

from PIL import Image

from fixtures import MARKERS, SHADER, ffmpeg, marked_clip


def watch_recovery(event, paused):
    deadline = time.monotonic() + 15
    dropped = 0
    while True:
        assert time.monotonic() < deadline, "watch did not reach paused frame"
        item = event(deadline)
        if item["op"] == "gap":
            assert item["dropped"] > 0
            dropped += item["dropped"]
        elif item["op"] == "frame" and item["revision"] == paused["revision"]:
            assert item["frame"] == paused["frame"]
            assert item["rendered_ms"] == paused["rendered_ms"]
            return dropped


def slow_watch(app):
    """Leave the server's peer unread until a full history has passed."""
    runtime = Path(app.options["env"]["XDG_RUNTIME_DIR"])
    app.call("seek", ms=0)
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(10)
        conn.connect(str(runtime / "halmasuit-studio" / app.target))
        conn.sendall(b'{"op":"watch"}\n')
        playing = app.call("play")
        queued = 0
        last_growth = playing["frame"]

        def stalled(state):
            nonlocal queued, last_growth
            available, = struct.unpack("i", fcntl.ioctl(conn, termios.FIONREAD, bytes(4)))
            if available != queued:
                queued = available
                last_growth = state["frame"]
            # ipc.rs retains 32 events. Allow for a pending partial write
            # and a draw that has not reached publish() yet.
            return queued and state["playing"] and state["frame"] - last_growth >= 40

        advanced = app.until("watch queue stalled across 40 draws", stalled, 35)
        assert advanced["ms"] > playing["ms"]
        paused = app.call("pause")
        assert paused["frame"] >= advanced["frame"] and not paused["playing"]
        with conn.makefile("rb") as stream:
            def event(deadline):
                conn.settimeout(max(0, deadline - time.monotonic()))
                line = stream.readline()
                assert line, "slow watch disconnected"
                return json.loads(line)

            dropped = watch_recovery(event, paused)
        assert dropped > 0, f"slow watch never reported dropped events ({queued} bytes queued)"
        print("watch recovered after dropping", dropped, flush=True)


def slow_viewport(app, *, closing=None):
    """Hold a viewport write across edits or an attached close request."""
    previous = app.rendered()
    runtime = Path(app.options["env"]["XDG_RUNTIME_DIR"])
    fifo = app.root / ("closing.png" if closing else "viewport.png")
    os.mkfifo(fifo)
    with socket.socket(socket.AF_UNIX) as conn, selectors.DefaultSelector() as events:
        conn.settimeout(10)
        conn.connect(str(runtime / "halmasuit-studio" / app.target))
        with os.fdopen(os.open(fifo, os.O_RDONLY | os.O_NONBLOCK), "rb", buffering=0) as pixels:
            capacity = fcntl.fcntl(pixels, fcntl.F_SETPIPE_SZ, 4096)
            events.register(pixels, selectors.EVENT_READ)
            conn.sendall((json.dumps(dict(op="viewport", path=str(fifo))) + "\n").encode())
            assert events.select(10), "viewport write did not start"
            # A full pipe holds the writer. Playhead commands and the
            # profile lease must remain available until we drain it.
            if closing:
                app.call("close", discard=True)
                # Hold past the normal 100 ms close grace period.
                time.sleep(0.3)
                assert closing.poll() is None, "closed with a blocked viewport writer"
            else:
                changed = app.call("step", frames=1)
                assert changed["frame"] > previous["frame"]
                app.job("profile", frames=1, warmup=0)
            png = bytearray()
            while True:
                assert events.select(10), "viewport writer stalled"
                chunk = pixels.read(65536)
                if not chunk:
                    break
                png.extend(chunk)
            assert len(png) > capacity, "PNG did not fill the fixture pipe"
            assert png.endswith(b"\x00\x00\x00\x00IEND\xaeB\x60\x82"), "incomplete viewport PNG"
            with Image.open(io.BytesIO(png), formats=["PNG"]) as image:
                assert image.size == (previous["width"] * previous["heads"], previous["height"])
                image.verify()
        with conn.makefile("rb") as response:
            reply = json.loads(response.readline())
        assert not reply.get("error"), reply.get("error")
        for key in ("frame", "rendered_ms", "rendered_layout", "rendered_revision"):
            assert reply["result"][key] == reply[key] == previous[key], key


def shared_editor(app, peer, shader):
    """Run with two live windows. Switch the profiling window to a local shader."""
    original = app.target
    state = app.call()
    app.call("console", line=f"seek 5 --revision {state['revision'] - 1}", reject=True)
    assert app.call()["ms"] == state["ms"]
    app.call("seek", ms=12950)
    playing = app.call("play")
    lock = app.until("automatic Lock cue", lambda s: s["phase"] == "lock")
    assert lock["revision"] > playing["revision"]
    app.call("set", key="frontSunCount", value=4, revision=playing["revision"], reject=True)
    app.target = peer
    app.call("profile", frames=65535)
    app.until("profile isolation", lambda s: s["profiling"])
    app.target = original
    frozen = app.until("peer frozen", lambda s: s["profiling"])
    assert app.call()["frame"] == frozen["frame"]
    app.target = peer
    # A late worker result cannot be replayed into a new project.
    app.call("open", path=shader, discard=True)
    done = app.until("interrupted old worker", lambda s: not s["busy"])
    assert not done["job"]
    app.call("replay", point=0, index=0, reject=True)
    app.target = original
    app.until("peer resumed", lambda s: s["frame"] > frozen["frame"])
    app.call("seek", ms=8500)
    # Hold a peer's shared lease until the attached cancel has completed.
    # A worker blocked in lock() cannot report cancellation in this interval.
    runtime = Path(app.options["env"]["XDG_RUNTIME_DIR"])
    with (runtime / "halmasuit-studio/sample").open("rb") as sample:
        fcntl.flock(sample, fcntl.LOCK_SH)
        started = app.call("profile", frames=1, warmup=0)
        app.until("waiting for peer paint", lambda s: s["profiling"] and s["busy"])
        app.call("cancel")
        report = app.until("cancel with peer painting", lambda s: not s["busy"])["job"]
        assert report["cancelled"] and report["revision"] == started["revision"], report


def revisions(app, shader):
    malformed = app.root / "bad-pass.json"
    malformed.write_text(json.dumps(dict(format="halmasuit-studio-draft", version=1,
        assets={"hexrain": dict(type="shader", name="hexrain", files=[])})))
    app.call("open", path=malformed, reject=True)
    app.call("save", path=app.root / "bad-draft.glsl", reject=True)
    large = app.root / "padded.glsl"
    large.write_text(SHADER + "//" + "x" * (600 * 1024))
    state = app.call("open", path=large, discard=True)
    assert state["compact"] and "draft" not in state
    moved = app.call("seek", ms=4000, revision=state["revision"])
    assert moved["revision"] == state["revision"] + 1
    assert app.call()["ms"] == 4000
    app.call("open", path=shader)
    good = app.rendered()
    failed = app.call("source", text="void broken(")
    assert failed["diagnostic"] and failed["rendered_revision"] < failed["revision"]
    resized = app.call("layout", width=good["width"] + 2)
    assert resized["width"] != good["width"] and resized["diagnostic"]
    retained = app.call("viewport", path=app.root / "retained.png")
    for key in ("frame", "rendered_revision", "rendered_layout", "rendered_assets"):
        assert retained["result"][key] == retained[key] == good[key], key
    assert retained["rendered_layout"]["width"] == good["width"]
    app.call("layout", width=good["width"])
    dest = app.root / "rejected"
    app.call("export", path=dest, reject=True)
    assert not dest.exists()
    app.call("undo")
    app.rendered()
    app.job("profile", frames=2, warmup=1)
    app.call("open", path=large)
    app.call("replay", point=0, index=0, reject=True)


def replace_media(app, image, video):
    for kind, path in (("image", image), ("video", video)):
        app.call("import", type=kind, path=path, phase="all")
        app.call("seek", ms=500)
        before = app.parity(solid=image if kind == "image" else None)
        other = path.with_name("replacement" + path.suffix)
        args = ["-frames:v", "1"] if kind == "image" else ["-c:v", "libx264"]
        ffmpeg("-f", "lavfi", "-i", "color=orange:s=160x90:r=12:d=2", *args, other)
        other.replace(path)
        # The paused preview has not reloaded. A capture cannot silently
        # stamp replacement pixels with the old displayed frame.
        stale = app.root / f"stale-{kind}.png"
        start = app.call("capture", path=stale)
        report = app.until("stale capture rejected", lambda s: not s["busy"])["job"]
        assert report["error"] and report["frame"] == start["frame"], report
        assert not stale.exists()
        app.call("reload")
        orange = app.parity(solid=path)
        assert before != orange, kind

    # A fresh asset ID at the same path must also see replacement pixels.
    other = video.with_name("reimport.mp4")
    ffmpeg("-f", "lavfi", "-i", "color=blue:s=160x90:r=12:d=2", "-c:v", "libx264", other)
    other.replace(video)
    app.call("import", type="video", path=video, phase="all")
    assert orange != app.parity(solid=video), "reimported video"


def overlap(app, clip):
    for phase in ("boot", "luks", "greeter", "desktop", "lock"):
        copy = app.root / f"{phase}.mp4"
        shutil.copyfile(clip, copy)
        app.call("import", phase=phase, path=copy, type="video")
        app.call("assign", phase=phase, effect="crossfade", ms=24000)
    app.call("seek", ms=13700)
    state = app.rendered()
    assert len(set(state["rendered_source"])) == 5
    app.parity(state)


def check_origins(rgb, ms):
    # Each successive 24 s crossfade attenuates every earlier layer.
    expected = dict.fromkeys(MARKERS, 0)
    for start in (0, 3000, 5000, 8000, 13000, 16000, 19500):
        if start >= ms:
            break
        alpha = (ms - start) / 24000 if start else 1
        for frame in expected:
            expected[frame] *= 1 - alpha
        expected[(ms - start) * 12 // 1000] = 255 * alpha
    assert len(rgb) == 320 * 180 * 3
    # Sample the center of each 12 px marker in the doubled viewport.
    for frame, left in MARKERS.items():
        offset = (90 * 320 + 2 * (left + 6)) * 3
        sample = rgb[offset:offset + 3]
        # Allow rounding through seven normalized GLES blends.
        assert max(abs(channel - expected[frame]) for channel in sample) <= 3, (
            ms, frame, list(sample), expected[frame])


def shared_clip(app):
    path = app.root / "shared.mp4"
    marked_clip(path)
    app.call("layout", width=320, height=180, heads=1, hz=60)
    app.call("seek", ms=0)
    for phase in ("boot", "luks", "greeter", "desktop", "lock", "unlock", "shutdown"):
        app.call("import", phase=phase, path=path, type="video")
        app.call("assign", phase=phase, effect="crossfade", ms=24000)
    seen = {}
    for ms, layers in ((14000, 5), (20000, 7), (14000, 5)):
        app.call("seek", ms=ms)
        state = app.rendered()
        assert len(set(state["rendered_source"])) == layers
        rgb = app.parity(state)
        check_origins(rgb, ms)
        assert seen.setdefault(ms, rgb) == rgb, ms


def close_with_queued_edit(app):
    # Queue both requests before waiting for either response.
    path = Path(app.options["env"]["XDG_RUNTIME_DIR"]) / "halmasuit-studio" / app.target
    with socket.socket(socket.AF_UNIX) as close, socket.socket(socket.AF_UNIX) as edit:
        for conn, command in ((close, dict(op="close")), (edit, dict(op="source", text=SHADER + "// queued"))):
            conn.settimeout(10)
            conn.connect(str(path))
            conn.sendall((json.dumps(command) + "\n").encode())
        with close.makefile("rb") as reply:
            assert not json.loads(reply.readline()).get("error")
        with edit.makefile("rb") as reply:
            line = reply.readline()
            if line:
                assert "closing" in json.loads(line)["error"]
