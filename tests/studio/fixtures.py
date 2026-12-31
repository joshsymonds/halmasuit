"""Local deterministic media and a private Wayland display for installed Studio."""

import configparser
import contextlib
import os
import shutil
import subprocess
import time
from pathlib import Path

from PIL import Image

SHADER = """void mainImage(out vec4 color, in vec2 fragCoord) {
    color = vec4(fragCoord.xy / iResolution.xy, 0.25, 1.0);
}
"""


def desktop_command(binary, env):
    # Keep the package prefix intact. In a symlinkJoin the launcher and
    # desktop file resolve to different store outputs.
    entry = binary.parent.parent / "share/applications/org.halmasuit.Studio.desktop"
    desktop = configparser.ConfigParser(interpolation=None)
    desktop.optionxform = str
    with entry.open(encoding="utf-8") as source:
        desktop.read_file(source)
    fields = desktop["Desktop Entry"]
    assert fields["Type"] == "Application", entry
    assert fields["Exec"] == "halmasuit-studio open %f", (entry, fields["Exec"])
    # A desktop launch without a selected file drops the standalone %f.
    command = fields["Exec"].split()[:-1]
    env["PATH"] = os.pathsep.join((str(binary.parent), env["PATH"]))
    found = shutil.which(command[0], path=env["PATH"])
    assert found and binary.samefile(found), (binary, found)
    return command


def wait(description, probe, timeout=20):
    end = time.monotonic() + timeout
    while True:
        result = probe()
        if result:
            return result
        if time.monotonic() >= end:
            raise TimeoutError(description)
        time.sleep(0.05)


def ffmpeg(*args):
    return subprocess.check_output(
        ["ffmpeg", "-nostdin", "-v", "error", "-y", *args], timeout=15
    )


# Frame numbers at 14 and 20 seconds, relative to each active cue at 12 fps.
MARKERS = {
    frame: 8 + 12 * column
    for column, frame in enumerate((168, 132, 108, 72, 12, 240, 204, 180, 144, 84, 48, 6))
}


def marked_clip(path):
    # Preserve motion around a central strip. Each requested frame lights a
    # different column so even the 1/48 shutdown contribution is measurable.
    filters = ["drawbox=0:36:160:18:black:fill"]
    for frame, left in MARKERS.items():
        filters.append(f"drawbox={left}:36:12:18:white:fill:enable='eq(n,{frame})'")
    ffmpeg("-f", "lavfi", "-i", "testsrc2=s=160x90:r=12:d=21", "-vf", ",".join(filters),
           "-c:v", "libx264", "-crf", "0", "-g", "12", path)


def pixels(path):
    if path.suffix == ".png":
        with Image.open(path) as image:
            data = image.convert("RGB").tobytes()
    else:
        data = ffmpeg("-i", path, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-")
    assert data and len(data) % 3 == 0, f"invalid RGB frame at {path}"
    return data


def check_content(rgb, state, solid=None):
    """Check each head independently, even when both readbacks agree."""
    width, height, heads = state["width"], state["height"], state["heads"]
    assert len(rgb) == width * heads * height * 3
    frame = Image.frombytes("RGB", (width * heads, height), rgb)
    if solid is not None:
        # Decode the actual fixture, including ffmpeg's color conversion.
        expected = pixels(solid)[:3]
        for (low, high), channel in zip(frame.getextrema(), expected, strict=True):
            assert channel - 2 <= low <= high <= channel + 2, (solid, channel, low, high)
        return
    for head in range(heads):
        bounds = (head * width, 0, (head + 1) * width, height)
        extrema = frame.crop(bounds).getextrema()
        assert any(low != high for low, high in extrema), (
            "uniform frame", state["rendered_source"], state["ms"], head, extrema)


def media(root, phase_b):
    shader = root / "plain.glsl"
    shader.write_text(SHADER)
    image = root / "fallback.png"
    clip = root / "motion.mp4"
    if phase_b:
        sources = subprocess.check_output([
            "nix", "build", "--no-link", "--print-out-paths", "--impure", "--expr",
            """let pkgs = import (builtins.getFlake (toString ./.)).inputs.nixpkgs {};
                   inputs = import ./tests/phase-b-inputs.nix { inherit pkgs; };
               in [ inputs.videoFixture inputs.fallbackFixture ]""",
        ], timeout=180, text=True).splitlines()
        assert len(sources) == 2
        for path in sources:
            shutil.copyfile(path, image if path.endswith(".png") else clip)
        assert image.is_file() and clip.is_file()
        return shader, image, clip
    ffmpeg("-f", "lavfi", "-i", "color=purple:s=160x90", "-frames:v", "1", image)
    ffmpeg("-f", "lavfi", "-i", "testsrc2=s=160x90:r=12:d=2", "-c:v", "libx264",
           "-pix_fmt", "yuv420p", "-g", "6", clip)
    return shader, image, clip


@contextlib.contextmanager
def child(*args, **kwargs):
    process = subprocess.Popen(args, **kwargs)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


@contextlib.contextmanager
def display(root, software, private_display):
    runtime = root / "run"
    runtime.mkdir(mode=0o700)
    env = {k: os.environ[k] for k in ("LANG", "USER", "XDG_DATA_DIRS") if k in os.environ}
    env.update(HOME=str(root), XDG_RUNTIME_DIR=str(runtime), WAYLAND_DISPLAY="studio-test",
               WINIT_UNIX_BACKEND="wayland", PATH="/usr/bin:/bin:/run/current-system/sw/bin")
    if private_display:
        # An explicitly supplied, disposable GLES compositor. Do not inherit
        # the caller's runtime directory or enumerate any existing windows.
        display_path = Path(private_display)
        if not display_path.is_absolute() or not display_path.is_socket():
            raise ValueError("expected the absolute socket path of a private compositor")
        env["WAYLAND_DISPLAY"] = str(display_path)
        if node := os.environ.get("HALMASUIT_PREVIEW_RENDER_NODE"):
            env["HALMASUIT_PREVIEW_RENDER_NODE"] = node
        yield env
        return
    if software:
        env["LIBGL_ALWAYS_SOFTWARE"] = "1"
    weston = shutil.which("weston")
    if not weston:
        raise FileNotFoundError("weston")
    with child(weston, "--backend=headless", "--renderer=pixman", "--no-config",
               "--idle-time=0", "--width=1440", "--height=900", "--socket=studio-test",
               env=env, cwd=root) as server:
        def ready():
            if server.poll() is not None:
                raise RuntimeError("Weston exited during startup")
            return (runtime / "studio-test").is_socket()

        wait("private Wayland socket", ready)
        yield env
