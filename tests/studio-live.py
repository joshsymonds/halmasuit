"""Run tests/studio/run /absolute/path/to/bin/halmasuit-studio [--software].

Run once per renderer. --fixtures-only checks dependencies without a Studio build.
All clients run outside the dev shell with a fresh HOME and XDG_RUNTIME_DIR.
"""

import argparse
import json
import os
import selectors
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "studio"))
from fixtures import SHADER, child, display, media, pixels, wait


def evaluate(module):
    return json.loads(subprocess.check_output(
        ["nix", "eval", "--impure", "--raw", "--file", Path(__file__).with_name("studio") / "export.nix"],
        env=dict(os.environ, STUDIO_EXPORT=str(module)), timeout=90,
    ))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--software", action="store_true")
    selection.add_argument("--private-display", help="absolute socket path of a disposable Wayland compositor")
    parser.add_argument("--phase-b", action="store_true", help="reuse the production VM video and fallback fixtures")
    parser.add_argument("--fixtures-only", action="store_true")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Python assertions must be enabled")
    if not args.fixtures_only and not args.binary:
        parser.error("supply the installed halmasuit-studio binary")
    # Nix build directories can exceed the Unix socket path limit.
    with tempfile.TemporaryDirectory(prefix="studio-", dir="/tmp") as tmp:
        root = Path(tmp)
        with display(root, args.software, args.private_display) as env:
            shader, image, video = media(root, args.phase_b)
            if args.fixtures_only:
                assert pixels(image) != pixels(video)
                module = root / "fixture.nix"
                module.write_text("""{ services.halmasuit.wallpaper = {
                    type = "video"; source = ./motion.mp4; fallback = ./fallback.png;
                    cues.lock.source = ./motion.mp4;
                }; }""")
                config = evaluate(module)
                assert config["cues"]["lock"]["source"] == config["source"]
                assert Path(config["fallback"]).read_bytes() == image.read_bytes()
                print("Fixture self-test only. Studio was not exercised.")
                return
            studio = Studio(args.binary.absolute(), root, env)
            exercise(studio, shader, image, video, args.software)


class Studio:
    def __init__(self, binary, root, env):
        self.binary = binary
        self.root = root
        self.options = dict(cwd=root, env=env)
        self.target = None

    def cli(self, *args, rejected=False):
        proc = subprocess.run([self.binary, *args], **self.options, capture_output=True,
                              timeout=10, text=True)
        if rejected:
            assert proc.returncode and (proc.stderr or proc.stdout), (args, proc)
            return
        assert proc.returncode == 0, (args, proc.stderr, proc.stdout[:500])
        return json.loads(proc.stdout)

    def targets(self):
        rows = self.cli("list")
        assert isinstance(rows, list)
        ids = {row["target"] if isinstance(row, dict) else row for row in rows}
        assert len(ids) == len(rows)
        return ids

    def start(self, process, previous):
        def new_window():
            assert process.poll() is None, "Studio exited before registration"
            return self.targets() - previous

        target, = wait("window registration", new_window)
        self.target = target
        self.call("pause")
        return target

    def call(self, op="status", *, reject=False, **kwargs):
        command = json.dumps(dict(op=op, **kwargs), default=str)
        proc = subprocess.run([self.binary, "attach", self.target, command],
                              **self.options, capture_output=True, text=True, timeout=10)
        if reject and proc.returncode and not proc.stdout:
            assert proc.stderr.strip(), command
            return
        reply = json.loads(proc.stdout)
        if reject:
            assert reply.get("error"), command
            return
        assert proc.returncode == 0 and not reply.get("error"), (command, reply.get("error"), proc.stderr)
        assert reply["target"] == self.target
        assert reply["rendered_revision"] <= reply["revision"]
        assert isinstance(reply["frame"], int)
        return reply

    def until(self, description, condition, timeout=20):
        def check():
            state = self.call()
            return state if condition(state) else None

        return wait(description, check, timeout)

    def rendered(self):
        return self.until("paused frame for current revision", lambda s: (
            not s["playing"] and not s["diagnostic"] and s["rendered_revision"] == s["revision"]
        ))

    def job(self, op, **kwargs):
        assert self.call(op, **kwargs)["busy"], op
        state = self.until(op, lambda s: not s.get("busy", False) and s["job"]
                           and not s["job"].get("busy", False), 90)
        job = state["job"]
        assert not job.get("error"), job
        return job

    def parity(self):
        state = self.rendered()
        live, still = self.root / "live.png", self.root / "capture.png"
        for path in (live, still):
            path.unlink(missing_ok=True)
        self.call("viewport", path=live)
        self.job("capture", path=still)
        end = self.call()
        for field in ("ms", "revision", "rendered_revision", "heads", "width", "height",
                      "playing", "rendered_source"):
            assert state[field] == end[field], field
        a, b = pixels(live), pixels(still)
        assert live.read_bytes()[16:24] == still.read_bytes()[16:24]
        assert a == b, f"viewport/capture mismatch at {state['ms']} ms"
        print("pixel match", state["ms"], "ms", state["heads"], "heads", state["active"], flush=True)
        return a


def subscription(app):
    with child(app.binary, "attach", app.target, "watch", stdout=subprocess.PIPE, pipesize=4096,
               **app.options) as watcher, selectors.DefaultSelector() as events:
        events.register(watcher.stdout, selectors.EVENT_READ)
        pending = bytearray()

        def event(deadline):
            while b"\n" not in pending:
                assert events.select(max(0, deadline - time.monotonic())), "watch timed out"
                chunk = os.read(watcher.stdout.fileno(), 65536)
                assert chunk, "watch disconnected"
                pending.extend(chunk)
            line, _, tail = pending.partition(b"\n")
            pending[:] = tail
            return json.loads(line)

        deadline = time.monotonic() + 15
        event(deadline)
        before = app.rendered()
        key = "frontSunCount"
        assert before["manifest"]["controls"][key]["type"] == "integer"
        assert before["values"][key] == 3
        app.call("set", key=key, value=3.5, reject=True)
        edited = app.call("set", key=key, value=7, revision=before["revision"])
        revision = edited["revision"]
        assert revision > before["revision"]
        while event(deadline).get("revision", -1) < revision:
            assert time.monotonic() < deadline
        app.call("set", key=key, value=2, revision=before["revision"], reject=True)
        current = app.rendered()
        assert current["values"][key] == 7 and current["frame"] > before["frame"]
        assert current["dirty"] and current["revision"] == revision
        app.call("console", line="undo")
        assert app.rendered()["values"][key] == 3
        # Stop reading a small pipe while frames advance, then reconnect to
        # the stream of current revisions without blocking normal requests.
        app.call("play")
        time.sleep(1)
        paused = app.call("pause")
        assert paused["frame"] > current["frame"]
        deadline = time.monotonic() + 15
        while event(deadline).get("revision", -1) < paused["revision"]:
            assert time.monotonic() < deadline
    app.call("redo")
    assert app.rendered()["values"][key] == 7


def timeline(app):
    cues = dict(boot=0, luks=3000, greeter=5000, desktop=8000,
                lock=13000, unlock=16000, shutdown=19500)
    for phase, ms in cues.items():
        assert app.call("cue", phase=phase)["ms"] == ms
    for phase, ms in reversed(cues.items()):
        assert app.call("seek", ms=ms)["phase"].lower() == phase
        if ms:
            assert app.call("seek", ms=ms - 1)["phase"].lower() != phase
    assert app.call("seek", ms=24000)["phase"].lower() == "shutdown"
    app.call("layout", width=320, height=180, heads=2, hz=60)
    app.call("cue", phase="desktop")
    app.call("step", frames=1)
    assert 8016 <= app.call()["ms"] <= 8017
    app.call("step", frames=-1)
    assert app.call()["ms"] == 8000
    assert app.call()["manifest"]["controls"]["tiltMax"]["unit"] == "rad"
    app.call("set", key="tiltMax", value=0.1575)
    app.call("cue", phase="lock")
    assert app.call()["values"]["tiltMax"] == 0.1575
    app.call("reset", key="tiltMax")
    assert app.call()["values"]["tiltMax"] == 0.19
    app.call("nativeTurns", value=True)
    app.call("set", phase="lock", key="frontSunCount", value=2,
             duration_ms=800, delay_ms=100, easing="linear")
    app.call("seek", ms=13500)
    assert app.rendered()["heads"] == 2
    first = app.parity()
    app.call("seek", ms=23500)
    app.call("seek", ms=13500)
    assert app.parity() == first
    app.call("nativeTurns", value=False)
    scaled = app.parity()
    assert scaled != first, "turn variant did not affect the intermediate frame"
    app.call("nativeTurns", value=True)
    assert app.parity() == first
    app.call("layout", width=320, height=180, heads=1, hz=60)


def monitoring(app, software):
    # Compare elapsed playback per observed frame with the same CLI sampling
    # cadence. This includes presentation throttling, never a GPU timer.
    readings = {False: [], True: []}
    for enabled in (False, True, True, False):
        app.call("seek", ms=8200)
        app.call("monitor", value=enabled)
        app.call("play")
        time.sleep(0.3)
        start = app.call()
        now = time.monotonic()
        time.sleep(1)
        end = app.call()
        elapsed = time.monotonic() - now
        app.call("pause")
        frames = end["frame"] - start["frame"]
        assert frames > 0 and end["monitor"] is enabled and end["ms"] > start["ms"]
        readings[enabled].append(elapsed * 1000 / frames)
        if enabled:
            metrics = end["metrics"]
            print("live metrics", json.dumps(metrics), flush=True)
            if software:
                assert "gpu_ns" in metrics and metrics["gpu_ns"] is None, metrics
    off, on = [sum(values) / len(values) for values in readings.values()]
    print(json.dumps(dict(playback_ms_per_frame_off=off, playback_ms_per_frame_on=on,
                          monitoring_delta_ms=on - off)), flush=True)


def profiling(app):
    app.call("seek", ms=8500)
    initial = app.rendered()
    job = app.job("profile", frames=4, warmup=1)
    assert job["points"]
    job = app.job("sweep", key="frontSunCount", min=4, max=6, step=2, frames=4, warmup=1)
    assert [p["value"] for p in job["points"]] == [4, 6]
    assert app.call()["draft"] == initial["draft"]
    app.call("set", key="frontSunCount", value=9)
    replay = app.call("replay", point=1, index=0)
    at = replay["ms"]
    first = app.parity()
    app.call("seek", ms=9400)
    app.call("set", key="frontSunCount", value=6)
    app.call("seek", ms=at)
    assert app.parity() == first
    app.call("seek", ms=8500)
    app.call("sweep", key="frontSunCount", min=1, max=10, step=1, frames=120, warmup=1)
    draft = app.call()["draft"]
    app.call("cancel")
    stopped = app.until("cancellation", lambda s: not s.get("busy") and not (s["job"] or {}).get("busy"))
    assert stopped["draft"] == draft


def shader_recovery(app, shader):
    app.call("import", path=shader, type="shader")
    good = app.rendered()
    assert good["source_text"] == SHADER
    for atomic, blue in ((False, "0.5"), (True, "0.75")):
        def write(text):
            path = shader.with_suffix(".tmp") if atomic else shader
            path.write_text(text)
            if atomic:
                path.replace(shader)

        before = app.parity()
        write("void mainImage( { invalid GLSL")
        failed = app.until("failed shader build", lambda s: s["diagnostic"])
        assert failed["revision"] > failed["rendered_revision"] == good["rendered_revision"]
        assert failed["rendered_source"] == good["rendered_source"]
        assert not failed["playing"]
        retained = app.root / "retained.png"
        retained.unlink(missing_ok=True)
        app.call("viewport", path=retained)
        assert pixels(retained) == before
        source = SHADER.replace("0.25", blue)
        write(source)
        good = app.until("shader hot reload", lambda s: s["source_text"] == source
                         and not s["diagnostic"] and s["revision"] == s["rendered_revision"])
        assert app.parity() != before
    app.call("source", text=SHADER)
    assert app.rendered()["dirty"]
    app.parity()


def project(app, shader, image, video):
    app.call("cue", phase="desktop")
    app.call("seek", ms=9500)
    shader_recovery(app, shader)
    app.call("assign", phase="desktop", effect="wipe", ms=600)
    app.call("cue", phase="lock")
    fallback = app.call("import", path=image, type="image")["result"]
    app.call("assign", phase="lock", effect="crossfade", ms=450)
    # At exactly half the duration a dip is intentionally black.
    app.call("seek", ms=13180)
    crossfade = app.parity()
    for effect in ("wipe", "dip", "cut"):
        app.call("assign", phase="lock", effect=effect)
        assert app.parity() != crossfade, effect
    app.call("assign", phase="lock", effect="crossfade")
    assert app.parity() == crossfade
    app.call("cue", phase="unlock")
    app.call("import", path=video, type="video")
    app.call("video", loop=False, fallback=fallback)
    app.call("video", loop="never", reject=True)
    app.call("assign", phase="unlock", effect="cut", ms=0)
    app.call("seek", ms=17999)
    last = app.parity()
    app.call("seek", ms=18300)
    assert app.parity() == last
    app.call("video", loop=True)
    looped = app.parity()
    assert looped != last
    app.call("seek", ms=16300)
    frame = app.parity()
    assert frame == looped
    app.call("seek", ms=16800)
    assert app.parity() != frame
    app.call("seek", ms=16300)
    assert app.parity() == frame
    state = app.rendered()
    assert state["export_errors"]
    app.call("export", path=app.root / "mixed", reject=True)
    app.call("save", path=image / "bad.json", reject=True)
    assert app.call()["draft"] == state["draft"] and app.call()["dirty"]
    path = app.root / "mixed.json"
    app.call("save", path=path)
    saved = json.loads(path.read_text())
    phases = saved["phases"]
    for index, kind, effect in [(3, "shader", "wipe"), (4, "image", "crossfade"),
                                (5, "video", "cut")]:
        entry = phases[index]
        assert (entry["type"], entry["effect"]) == (kind, effect)
        asset = saved["assets"][entry["source"]]
        assert not Path(asset["path"]).is_absolute()
        assert (path.parent / asset["path"]).is_file()
    saved["future"] = {"keep": [1, 2]}
    path.write_text(json.dumps(saved))
    app.call("open", path=path)
    app.call("seek", ms=16300)
    assert app.parity() == frame
    assert app.call()["draft"]["phases"] == phases
    app.call("save", path=path)
    assert json.loads(path.read_text())["future"] == saved["future"]
    app.call("assign", phase="lock", ms=750)
    changed = app.call()["draft"]
    external = json.dumps(dict(saved, future={"keep": [3]})).encode()
    path.write_bytes(external)
    app.call("save", path=path, reject=True)
    assert path.read_bytes() == external and app.call()["draft"] == changed
    app.call("save", path=app.root / "resolved.json")
    app.call("assign", phase="all", type="video", effect="auto")
    dest = app.root / "video-export"
    app.call("export", path=dest)
    config = evaluate(dest / "default.nix")
    assert config["loop"] is True
    assert Path(config["fallback"]).read_bytes() == image.read_bytes()
    assert Path(config["source"]).read_bytes() == video.read_bytes()
    assert not list(dest.rglob("*.glsl"))
    app.call("close", reject=True)
    app.call("save", path=app.root / "video.json")


def export(app):
    app.call("cue", phase="desktop")
    for source in ("hanami", "horizon"):
        app.call("assign", phase="all", type="shader", source=source)
        app.call("seek", ms=9700)
        assert app.rendered()["rendered_source"] == source
        app.parity()
    app.call("assign", phase="all", type="shader", source="hexrain")
    app.call("set", key="frontSunCount", value=5)
    dest = app.root / "export"
    app.call("export", path=dest)
    module, = dest.rglob("*.nix") if dest.is_dir() else [dest]
    config = evaluate(module)
    assert config["type"] == "hexrain"
    assert Path(config["source"]).exists()

    # Exercise the documented custom bindings with the real renderer and module.
    example = (Path(__file__).resolve().parents[1] / "design/studio/custom.md").read_text()
    folder = app.root / "stripes"
    folder.mkdir()
    shader = folder / "main.glsl"
    shader.write_text(example.split("```glsl\n")[1].split("```")[0])
    manifest = example.split("```json\n")[1].split("```")[0]
    (folder / "controls.json").write_text(manifest)
    assert app.cli("describe", shader)["controls"]["speed"]["default"] == 1.29
    app.call("import", type="shader", path=shader, phase="all")
    edited = shader.read_text().replace("0.6 + 0.4", "0.7 + 0.3")
    app.call("source", text=edited)
    app.call("set", key="speed", phase="lock", value=0,
             duration_ms=900, delay_ms=15, easing="linear")
    for phase in ("desktop", "unlock"):
        state = app.call("set", key="speed", phase=phase, value=1,
                         duration_ms=432, delay_ms=32, easing="linear")
        if phase == "desktop":
            assert "Unlock" in str(state["export_errors"]), state["export_errors"]
    app.parity()
    dest = app.root / "custom-export"
    app.call("export", path=dest)
    config = evaluate(dest / "default.nix")
    assert Path(config["source"]).read_text() == edited
    targets = config["uniforms"]["uSpeed"]["targets"]
    assert targets["halmasuit.visual.locked"] == dict(value=0, duration_ms=900, delay_ms=15)
    assert targets["halmasuit.visual.desktop"] == dict(value=1, duration_ms=432, delay_ms=32)


def exercise(app, shader, image, video, software):
    assert not app.targets()
    app.cli("attach", "missing", '{"op":"status"}', rejected=True)
    with child(app.binary, "open", **app.options) as window:
        first = app.start(window, set())
        app.call("cue", phase="desktop")
        subscription(app)
        timeline(app)
        monitoring(app, software)
        profiling(app)
        app.call("save", path=app.root / "first.json")
        with child(app.binary, "open", **app.options) as other:
            second = app.start(other, {first})
            assert app.targets() == {first, second}
            app.cli("attach", '{"op":"status"}', rejected=True)
            app.call("cue", phase="boot")
            app.target = first
            assert app.call()["phase"].lower() == "desktop"
            app.target = second
            export(app)
            app.call("save", path=app.root / "second.json")
            app.call("close")
            assert other.wait(timeout=10) == 0
            app.cli("attach", second, '{"op":"status"}', rejected=True)
        assert app.targets() == {first}
        app.target = first
        project(app, shader, image, video)
        app.call("close")
        assert window.wait(timeout=10) == 0
    assert not app.targets()
    assert not (app.root / "halmasuit-studio.json").exists()


if __name__ == "__main__":
    main()
