"""Run tests/studio/run /absolute/path/to/bin/halmasuit-studio [--software].

Run once per renderer. --fixtures-only checks dependencies without a Studio build.
All clients run outside the dev shell with a fresh HOME and XDG_RUNTIME_DIR.
"""

import argparse
import json
import os
import struct
import subprocess
import sys
import tempfile
import time
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "studio"))
import journeys
from legacy import legacy_project
import regressions
from fixtures import SHADER, check_content, child, desktop_command, display, ffmpeg, media, pixels, wait


def evaluate(module, *, alternate=""):
    return json.loads(subprocess.check_output(
        ["nix", "eval", "--impure", "--raw", "--file", Path(__file__).with_name("studio") / "export.nix"],
        env=dict(os.environ, STUDIO_EXPORT=str(module), STUDIO_ALTERNATE_CLIP=str(alternate)), timeout=90,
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
            studio = Studio(args.binary.absolute(), root, env, args.software)
            exercise(studio, shader, image, video)


class Studio:
    def __init__(self, binary, root, env, software):
        self.software = software
        self.desktop = desktop_command(binary, env)
        self.binary = self.desktop[0]
        self.root = root
        self.options = dict(cwd=root, env=env)
        self.target = None

    def cli(self, *args, rejected=False):
        proc = subprocess.run([self.binary, *args], **self.options, capture_output=True,
                              timeout=10, text=True)
        if rejected:
            assert proc.returncode > 0 and (proc.stderr or proc.stdout), (args, proc)
            return
        assert proc.returncode == 0, (args, proc.stderr, proc.stdout[:500])
        return json.loads(proc.stdout)

    def targets(self):
        rows = self.cli("list")
        assert isinstance(rows, list)
        ids = {row["target"] if isinstance(row, dict) else row for row in rows}
        assert len(ids) == len(rows)
        return ids

    def start(self, process, previous, *, pause=True):
        def new_window():
            assert process.poll() is None, "Studio exited before registration"
            return self.targets() - previous

        target, = wait("window registration", new_window)
        self.target = target
        if pause:
            self.call("pause")
        return target

    def call(self, op="status", *, reject=False, **kwargs):
        command = json.dumps(dict(op=op, **kwargs), default=str)
        proc = subprocess.run([self.binary, "attach", self.target, command],
                              **self.options, capture_output=True, text=True, timeout=10)
        if reject:
            assert proc.returncode > 0, (command, proc.returncode)
        if reject and not proc.stdout:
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

    @staticmethod
    def ready(s):
        return (
            not s["playing"] and not s["diagnostic"] and s["rendered_revision"] == s["revision"]
            and s["rendered_ms"] == s["ms"]
        )

    def rendered(self):
        return self.until("paused frame for current revision", self.ready)

    def job(self, op, **kwargs):
        start = self.call(op, **kwargs)
        assert start["busy"], op
        state = self.until(op, lambda s: not s.get("busy", False) and s["job"]
                           and not s["job"].get("busy", False), 90)
        job = state["job"]
        assert not job.get("error"), job
        assert job["op"] == op
        for key in ("ms", "frame", "revision"):
            assert job[key] == start[key], (key, job[key], start[key])
        assert job["layout"] == {k: start[k] for k in ("width", "height", "heads", "hz")}
        self.check_device(start["metrics"], job["device"])
        return state

    def check_device(self, live, offline):
        for device in (live, offline):
            assert device["software"] is self.software, (live, offline)
            if not self.software:
                node = Path(device["render_node"])
                assert node.is_char_device() and node.resolve() == node and node.match("/dev/dri/renderD*")
        if not self.software:
            assert live["render_node"] == offline["render_node"], (live, offline)
            requested = self.options["env"].get("HALMASUIT_PREVIEW_RENDER_NODE")
            if requested:
                assert live["render_node"] == str(Path(requested).resolve(strict=True))

    def parity(self, state=None, *, solid=None):
        if state is None:
            state = self.rendered()
        assert self.ready(state)
        live, still = self.root / "live.png", self.root / "capture.png"
        for path in (live, still):
            path.unlink(missing_ok=True)
        viewport = self.call("viewport", path=live)["result"]
        for field in ("frame", "rendered_revision"):
            assert viewport[field] == state[field]
        end = self.job("capture", path=still)
        assert end["job"]["capture"] == str(still)
        for field in ("ms", "rendered_ms", "frame", "revision", "rendered_revision", "heads", "width", "height", "hz",
                      "playing", "rendered_source"):
            assert state[field] == end[field], field
        a, b = pixels(live), pixels(still)
        width, height = state["width"] * state["heads"], state["height"]
        for path in (live, still):
            assert struct.unpack(">II", path.read_bytes()[16:24]) == (width, height)
        check_content(a, state, solid)
        assert a == b, f"viewport/capture mismatch at {state['ms']} ms"
        print("pixel match", state["ms"], "ms", state["heads"], "heads", state["active"], flush=True)
        return a


def subscription(app):
    app.call("layout", width=160, height=90, heads=1, hz=60)
    # Drain even while a synchronous CLI command is in flight. The IPC
    # partial-write test forces a gap under controlled backpressure.
    latest = deque(maxlen=1)

    def drain(stream):
        for line in stream:
            item = json.loads(line)
            if item["op"] == "gap":
                assert item["dropped"] > 0
            elif item["op"] == "frame":
                latest.append(item)

    # Stop the child before joining its reader, including on assertion failure.
    with ThreadPoolExecutor(max_workers=1) as pool, child(
        app.binary, "attach", app.target, "watch", stdout=subprocess.PIPE, **app.options
    ) as watcher:
        reader = pool.submit(drain, watcher.stdout)

        def watched(revision):
            def ready():
                if reader.done():
                    reader.result()
                    raise AssertionError("watch disconnected")
                frame = latest[-1] if latest else None
                return frame if frame and frame["revision"] >= revision else None

            return wait(f"watch frame for revision {revision}", ready, 15)

        watched(0)
        before = app.rendered()
        key = "frontSunCount"
        assert before["manifest"]["controls"][key]["type"] == "integer"
        assert before["values"][key] == 3
        app.call("set", key=key, value=3.5, reject=True)
        edited = app.call("set", key=key, value=7, revision=before["revision"])
        revision = edited["revision"]
        assert revision > before["revision"]
        assert watched(revision)["revision"] == revision
        app.call("set", key=key, value=2, revision=before["revision"], reject=True)
        current = app.rendered()
        assert current["values"][key] == 7 and current["frame"] > before["frame"]
        assert current["dirty"] and current["revision"] == revision
        app.call("console", line="undo")
        assert app.rendered()["values"][key] == 3
        app.call("seek", ms=0)
        playing = app.call("play")

        def advanced_enough(state):
            return state["playing"] and state["frame"] > playing["frame"] and state["ms"] > playing["ms"]

        advanced = app.until("playback with CLI watch", advanced_enough, 35)
        paused = app.call("pause")
        assert paused["frame"] >= advanced["frame"] and not paused["playing"]
        frame = watched(paused["revision"])
        for field in ("revision", "frame", "rendered_ms"):
            assert frame[field] == paused[field], field
    app.call("redo")
    assert app.rendered()["values"][key] == 7


def timeline(app):
    app.call("retime", phase="greeter", ms=6000)
    app.call("retime", phase="greeter", ms=8000, reject=True)
    assert app.call("cue", phase="greeter")["ms"] == 6000
    assert app.call("seek", ms=5999)["phase"] == "luks"
    app.call("seek", ms=7100)
    state = app.rendered()
    assert abs(state["sampled"]["hexrain"]["stage"] - (1 + 1100 / 3000)) < 1e-6
    clear = app.parity(state)
    app.call("chrome", phase="greeter", mode="failure")
    assert app.parity() == clear
    app.call("undo")
    app.call("undo")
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
    assert 8016 <= app.call("step", frames=1)["ms"] <= 8017
    back = app.call("step", frames=-1)
    assert back["ms"] == 8000
    assert back["manifest"]["controls"]["tiltMax"]["unit"] == "rad"
    app.call("set", key="tiltMax", value=0.1575)
    assert app.call("cue", phase="lock")["values"]["tiltMax"] == 0.1575
    assert app.call("reset", key="tiltMax")["values"]["tiltMax"] == 0.19
    app.call("nativeTurns", value=True)
    app.call("set", phase="lock", key="frontSunCount", value=2,
             duration_ms=800, delay_ms=100, easing="linear")
    app.call("seek", ms=13500)
    state = app.rendered()
    assert (state["width"], state["height"], state["heads"]) == (320, 180, 2)
    assert state["sampled"]["hexrain"]["frontSunCount"] == 4.5
    first = app.parity(state)
    stride = 640 * 3
    left, right = (b"".join(first[i:i + stride // 2] for i in range(offset, len(first), stride))
                   for offset in (0, stride // 2))
    assert left != right
    app.call("seek", ms=23500)
    app.call("seek", ms=13500)
    assert app.parity() == first
    app.call("nativeTurns", value=False)
    scaled = app.parity()
    assert scaled != first, "turn variant did not affect the intermediate frame"
    app.call("nativeTurns", value=True)
    assert app.parity() == first
    app.call("layout", width=320, height=180, heads=1, hz=60)


def monitoring(app):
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
            if app.software:
                assert "gpu_ns" in metrics and metrics["gpu_ns"] is None, metrics
            assert metrics["success"] and metrics["revision"] == end["rendered_revision"]
            if metrics["gpu_ns"] is not None:
                assert metrics["gpu_success"] and metrics["gpu_revision"] <= metrics["revision"]
                assert metrics["gpu_frame"] < metrics["frame"]
    off, on = [sum(values) / len(values) for values in readings.values()]
    print(json.dumps(dict(playback_ms_per_frame_off=off, playback_ms_per_frame_on=on,
                          monitoring_delta_ms=on - off)), flush=True)


def profiling(app):
    app.call("seek", ms=8500)
    initial = app.rendered()
    profile = app.job("profile", frames=4, warmup=1)
    assert profile["job"]["points"]
    if app.software:
        assert all(point["gpu"] is None for point in profile["job"]["points"])
    sweep = app.job("sweep", key="frontSunCount", min=4, max=6, step=2, frames=4, warmup=1)
    assert [p["value"] for p in sweep["job"]["points"]] == [4, 6]
    assert sweep["draft"] == initial["draft"]
    app.call("set", key="frontSunCount", value=9)
    app.call("layout", hz=120)
    app.call("seek", ms=9400)
    replay = app.call("replay", point=1, index=3)
    at = 8500 + 3 * 1000 / 60
    assert replay["ms"] == at and replay["hz"] == 60
    assert replay["values"]["frontSunCount"] == 6
    first = app.parity()
    app.call("seek", ms=9400)
    app.call("set", key="frontSunCount", value=9)
    app.call("set", key="frontSunCount", value=6)
    app.call("seek", ms=at)
    assert app.parity() == first
    cancellation(app)


def cancellation(app):
    app.call("seek", ms=8500)
    initial = app.rendered()
    started = app.call("sweep", key="frontSunCount", min=1, max=10, step=1, frames=120, warmup=1)
    assert started["busy"] and started["job"]["op"] == "sweep"
    edited = app.call("set", key="frontSunCount", value=8)
    assert edited["busy"] and edited["revision"] > initial["revision"]
    app.call("cancel")
    stopped = app.until("cancellation", lambda s: not s.get("busy") and not (s["job"] or {}).get("busy"))
    job = stopped["job"]
    assert job["op"] == "sweep" and job["revision"] == initial["revision"]
    assert job["cancel_requested"] is True and job["cancelled"] is True, job
    assert "cancel" in job["error"].lower() and "points" not in job
    assert stopped["draft"] == edited["draft"]
    assert app.rendered()["values"]["frontSunCount"] == 8


def shader_recovery(app, shader):
    app.call("import", path=shader, type="shader")
    good = app.rendered()
    assert good["source_text"] == SHADER
    original = before = app.parity(good)
    for atomic, blue in ((False, "0.5"), (True, "0.75")):
        def write(text):
            path = shader.with_suffix(".tmp") if atomic else shader
            path.write_text(text)
            if atomic:
                path.replace(shader)

        write(f"void mainImage( {{ invalid GLSL // {blue}")
        failed = app.until("failed shader build", lambda s: s["diagnostic"])
        assert failed["revision"] > failed["rendered_revision"] == good["rendered_revision"]
        assert failed["rendered_source"] == good["rendered_source"]
        assert not failed["playing"]
        retained = app.root / "retained.png"
        retained.unlink(missing_ok=True)
        app.call("viewport", path=retained)
        assert pixels(retained) == before
        assert failed["rendered_ms"] == good["ms"]
        assert failed["frame"] == good["frame"]
        source = SHADER.replace("0.25", blue)
        write(source)
        good = app.until("shader hot reload", lambda s: s["source_text"] == source
                         and app.ready(s))
        after = app.parity(good)
        assert after != before
        assert max(abs(channel - 255 * float(blue)) for channel in after[2::3]) <= 1
        before = after
    app.call("source", text=SHADER)
    assert app.rendered()["dirty"]
    assert app.parity() == original

    # The last good local source stays usable while its file is missing.
    # A different cue must not inherit this watch's diagnostic.
    missing = shader.with_suffix(".away")
    shader.rename(missing)
    try:
        app.until("local shader disappeared", lambda s: s["reload_error"])
        app.call("cue", phase="lock")
        assert not app.rendered()["reload_error"]
    finally:
        missing.rename(shader)
    app.call("seek", ms=9500)
    assert app.rendered()["source_text"] == SHADER


def project(app, shader, image, video):
    app.call("cue", phase="desktop")
    app.call("seek", ms=9500)
    shader_recovery(app, shader)
    app.call("assign", phase="desktop", effect="wipe", ms=600)
    app.call("cue", phase="lock")
    fallback = app.call("import", path=image, type="image")["result"]
    app.call("assign", phase="lock", effect="crossfade", ms=450)
    effects(app, image)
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
    failed = app.call()
    assert failed["draft"] == state["draft"] and failed["dirty"]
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
    app.call("assign", phase="all", type="video", source=phases[5]["source"], effect="auto")
    dest = app.root / "video-export"
    app.call("export", path=dest)
    config = evaluate(dest / "default.nix")
    assert config["loop"] is True
    assert Path(config["fallback"]).read_bytes() == image.read_bytes()
    assert Path(config["source"]).read_bytes() == video.read_bytes()
    assert not list(dest.rglob("*.glsl"))
    # Greeter and Lock switch away, Desktop and Unlock switch back.
    alternate = app.root / "alternate.mp4"
    ffmpeg("-f", "lavfi", "-i", "color=blue:s=160x90:r=12:d=2", "-c:v", "libx264", alternate)
    app.call("cue", phase="lock")
    clip = app.call("import", path=alternate, type="video")["result"]
    app.call("video", loop=False, fallback=fallback)
    app.call("assign", phase="greeter", type="video", source=clip, effect="auto")
    switches = app.root / "video-switches"
    app.call("export", path=switches)
    assert evaluate(switches / "default.nix", alternate=alternate)["source"] == config["source"]
    app.call("close", reject=True)
    app.call("save", path=app.root / "video.json")


def effects(app, image):
    # Compare against the two opaque endpoints. SHADER is time independent.
    app.call("seek", ms=12999)
    outgoing = app.parity()
    app.call("seek", ms=13450)
    incoming = app.parity(solid=image)
    assert incoming != outgoing
    app.call("seek", ms=13180)
    crossfade = app.parity()
    app.call("assign", phase="lock", effect="wipe")
    wipe = app.parity()
    app.call("assign", phase="lock", effect="dip")
    dip = app.parity()
    app.call("assign", phase="lock", effect="cut")
    cut = app.parity(solid=image)
    assert len({crossfade, wipe, dip, cut}) == 4
    assert cut == incoming
    # 180 / 450 = 40%. Allow rounding of normalized GLES color channels.
    assert max(abs(c - (0.6 * a + 0.4 * b))
               for a, b, c in zip(outgoing, incoming, crossfade, strict=True)) <= 2
    assert max(abs(d - 0.2 * a) for a, d in zip(outgoing, dip, strict=True)) <= 2
    for row in range(180):
        start = row * 320 * 3
        edge = start + 128 * 3
        end = start + 320 * 3
        assert wipe[start:end] == incoming[start:edge] + outgoing[edge:end]
    app.call("assign", phase="lock", effect="crossfade")
    assert app.parity() == crossfade


def hexrain_export(app, native):
    source = app.call("nativeTurns", value=native)
    if native:
        # Only the linked program establishes turn mode. Comments are inert.
        assert source["file"] == "chrome_hexrain.frag"
        app.call("source", text=source["source_text"] + "\n// turnPitch is unused here\n")
    state = app.rendered()
    assert state["sampled"]["hexrain"]["stage"] == 2.25
    live = app.parity(state)
    # A warm radeonsi shader variant used to round differently on a repeat draw.
    again = app.call("seek", ms=13500)
    assert again["frame"] > state["frame"]
    repeated = app.root / "repeat.png"
    repeated.unlink(missing_ok=True)
    assert app.call("viewport", path=repeated)["result"]["frame"] == again["frame"]
    assert pixels(repeated) == live
    state = again
    dest = app.root / ("export" if native else "scaled-export")
    report = app.call("export", path=dest)["result"]
    assert report["nativeTurns"] is native and report["revision"] == state["revision"]
    module, = dest.rglob("*.nix")
    assert report["module"] == str(module) and module == dest / "default.nix"
    config = evaluate(module)
    assert config["type"] == "hexrain"
    bundle = Path(config["source"])
    assert bundle.parent == Path("/nix/store") and bundle.is_dir()
    assert {p.name for p in bundle.iterdir()} == {*state["files"], "scene.json"}
    scene = json.loads((bundle / "scene.json").read_text())
    assert scene["shader"]["frontSunCount"] == 3
    track = config["uniforms"]["stage"]
    target = dict(value=1.5, duration_ms=1000, delay_ms=0)
    event = "halmasuit.visual.locked"
    assert track == dict(kind="event_track", initial=0, targets={event: target})

    # File-mode capture replaces scene controls from its draft. Reconstruct
    # the edits solely from the evaluated assets and require full scene equality.
    draft = app.root / "evaluated.json"
    lock = dict(track["targets"][event], easing="linear")
    edits = dict(base={}, phases=dict(lock=dict(stage=lock)))
    draft.write_text(json.dumps(dict(format="halmasuit-studio-draft", version=1,
                                     controls=dict(hexrain=edits), nativeTurns=native)))
    assert app.cli("scene", "--draft", draft, "--phase", "lock") == scene
    output = app.root / f"{dest.name}.png"
    rendered = app.cli("capture", output, "--draft", draft, "--bundle", bundle,
                       "--phase", "lock", "--progress", "0.5", "--ms", "13500",
                       "--size", "320x180", "--heads", "2", "--hz", "60")
    assert rendered["bundle"] == str(bundle) and rendered["values"]["stage"] == 2.25
    assert rendered["nativeTurns"] is native
    app.check_device(state["metrics"], rendered["device"])
    assert pixels(output) == live
    if native:
        assert (bundle / state["file"]).read_text() == state["source_text"]
        app.call("undo")
    else:
        # Emulate a source build resolving a native bundle for a scaled draft.
        env = dict(app.options["env"], HALMASUIT_STUDIO_HEXRAIN_SCALED=str(app.root / "export/hexrain"))
        wrong = app.root / "wrong.png"
        result = subprocess.run([app.binary, "capture", wrong, "--draft", draft,
                                 "--phase", "lock", "--progress", "0.5"],
                                env=env, cwd=app.root, capture_output=True, timeout=15)
        assert result.returncode and b"nativeTurns" in result.stderr and not wrong.exists()
    return live


def export(app):
    app.call("cue", phase="desktop")
    for source in ("hanami", "horizon"):
        app.call("assign", phase="all", type="shader", source=source)
        app.call("seek", ms=9700)
        state = app.rendered()
        assert state["rendered_source"] == source
        app.parity(state)
    app.call("assign", phase="all", type="shader", source="hexrain")
    app.call("set", key="frontSunCount", value=5)
    dest = app.root / "base-export"
    app.call("export", path=dest)
    base = evaluate(dest / "default.nix")
    assert base["type"] == "hexrain"
    assert json.loads((Path(base["source"]) / "scene.json").read_text())["shader"]["frontSunCount"] == 5
    app.call("reset", key="frontSunCount")
    app.call("set", phase="lock", key="stage", value=1.5,
             duration_ms=1000, delay_ms=0, easing="linear")
    app.call("layout", width=320, height=180, heads=2, hz=60)
    app.call("seek", ms=13500)
    native = hexrain_export(app, True)
    scaled = hexrain_export(app, False)
    assert native != scaled
    app.call("layout", width=320, height=180, heads=1, hz=60)
    app.call("nativeTurns", value=True)
    app.call("cue", phase="desktop")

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
    app.call("seek", ms=10000)
    app.call("set", key="stripes", value=9, phase="desktop", duration_ms=0)
    sweep = app.job("sweep", key="stripes", min=4, max=6, phase="desktop", frames=1, warmup=0)
    assert sweep["job"]["phase"] == "desktop"
    for point, value in enumerate((4, 5, 6)):
        app.call("replay", point=point, index=0)
        replay = app.rendered()
        assert replay["sampled"][replay["active"]]["stripes"] == value
    app.call("reset", key="stripes", phase="desktop")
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


def exercise(app, shader, image, video):
    assert not app.targets()
    app.cli("attach", "missing", '{"op":"status"}', rejected=True)
    # A valid offline edit must fail at attachment, even for a well-formed
    # target ID that reaches the socket connect path.
    for target in ("missing", "0" * 16):
        app.cli("attach", target, "set", "frontSunCount", "6", rejected=True)
        assert not (app.root / "halmasuit-studio.json").exists()
    with child(*app.desktop, **app.options) as window:
        first = app.start(window, set(), pause=False)
        journeys.exercise(app, evaluate)
        legacy = legacy_project(app.root)
        opened = app.call("open", path=legacy, discard=True)
        assert opened["end_ms"] == 24000 and "journeys" not in opened["draft"]
        app.call("pause")
        app.call("cue", phase="desktop")
        subscription(app)
        timeline(app)
        monitoring(app)
        profiling(app)
        regressions.slow_viewport(app)
        app.call("save", path=app.root / "first.json")
        with child(app.binary, "open", legacy, **app.options) as other:
            second = app.start(other, {first})
            assert app.targets() == {first, second}
            app.cli("attach", '{"op":"status"}', rejected=True)
            app.call("cue", phase="boot")
            app.target = first
            assert app.call()["phase"].lower() == "desktop"
            app.target = second
            export(app)
            app.call("save", path=app.root / "second.json")
            app.target = first
            regressions.shared_editor(app, second, shader)
            app.target = second
            regressions.close_with_queued_edit(app)
            assert other.wait(timeout=10) == 0
            app.cli("attach", second, '{"op":"status"}', rejected=True)
        assert app.targets() == {first}
        app.target = first
        project(app, shader, image, video)
        regressions.revisions(app, shader)
        regressions.overlap(app, video)
        regressions.shared_clip(app)
        regressions.replace_media(app, image, video)
        # Restore the same detailed frame that filled the first viewport pipe.
        app.call("open", path=app.root / "first.json", discard=True)
        app.call("seek", ms=8500)
        regressions.slow_viewport(app, closing=window)
        assert window.wait(timeout=10) == 0
    assert not app.targets()
    assert not (app.root / "halmasuit-studio.json").exists()


if __name__ == "__main__":
    main()
