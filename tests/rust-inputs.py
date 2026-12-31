"""Compare actual Nix paths after isolated edits. Never build or boot a VM."""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib


PACKAGES = [
    "halmasuit", "halmasuit-debug", "halmasuit-session",
    "halmasuit-backdrop", "halmasuit-studio", "halmasuit-luks", "halmasuit-vm-client",
]
GATES = ["login-flash", "visual-halmasuit-clear", "vt-cooperative-switch", "luks-unlock",
         "halmasuit-shutdown-probe-phase0"]


def keys(root, vm):
    group, names = ("checks", GATES) if vm else ("packages", PACKAGES)
    fields = ["drvPath", "outPath"]
    if not vm:
        # The Studio launcher uses the backdrop binary and its vendor tree.
        fields.append('(if name == "halmasuit-studio" then creator.cargoDeps.drvPath else cargoDeps.drvPath)')
        fields.append('(builtins.hashString "sha256" (if name == "halmasuit-studio" then creator.src else src).lockFileContents)')
    expression = """p: builtins.listToAttrs (map (name: {
        inherit name;
        value = with p.${name}; [ %s ];
    }) [ %s ])""" % (" ".join(fields), " ".join(map(json.dumps, names)))
    return json.loads(subprocess.check_output([
        "nix", "eval", "--json", f"path:{root}#{group}.x86_64-linux", "--apply", expression,
    ]))


def check(root, vm):
    original = keys(root, vm)

    def edit(path, change, packages, gates, *, vendor=False, replace=None):
        file = root / path
        before = file.read_bytes()
        if replace is not None:
            assert before.count(replace) == 1, path
            file.write_bytes(before.replace(replace, change))
        else:
            file.write_bytes(before + change)
        changed = keys(root, vm)
        file.write_bytes(before)
        expected = gates if vm else packages
        for index, field in enumerate(("drv", "out") if vm else ("drv", "out", "vendor", "lock")):
            actual = {k for k in original if original[k][index] != changed[k][index]}
            want = expected if field in ("drv", "out") or vendor else set()
            if actual != want:
                raise AssertionError(f"{path} changed {field} for {actual}, expected {want}")

    studio = {"halmasuit-studio"}
    creators = studio | {"halmasuit-backdrop"}
    builds = creators | {"halmasuit", "halmasuit-debug"}
    compositor = {"login-flash", "visual-halmasuit-clear", "vt-cooperative-switch"}
    # Exercise the creator manifest and vendor lock independently. Cargo
    # unifies features on shared dependencies across the workspace. These
    # pins enter through wayland-sys, wayland-backend and cc respectively.
    lock = (root / "Cargo.lock").read_bytes()
    packages = tomllib.loads(lock.decode())["package"]
    for name in ("dlib", "scoped-tls", "jobserver", "egui_glow"):
        package, = (pkg for pkg in packages if pkg["name"] == name)
        checksum = package["checksum"].encode()
        # Evaluation only. Flip a hex digit without fetching a fake pin.
        alternate = (b"1" if checksum.startswith(b"0") else b"0") + checksum[1:]
        edit("Cargo.lock", alternate, creators, set(), vendor=True, replace=checksum)

    # Simulate the creator stack converging on production's calloop.
    # Cargo then drops the version qualifier even on unchanged broker edges.
    production, = (pkg for pkg in packages if pkg["name"] == "halmasuit")
    retained, = (edge for edge in production["dependencies"] if edge.startswith("calloop "))
    blocks = lock.split(b"[[package]]")
    unified = blocks[0]
    for block in blocks[1:]:
        pkg = tomllib.loads(block.decode())
        if pkg["name"] != "calloop" or f'calloop {pkg["version"]}' == retained:
            unified += b"[[package]]" + block
    unified = re.sub(rb'"calloop [^"]+"', b'"calloop"', unified)
    edit("Cargo.lock", unified, creators, set(), vendor=True, replace=lock)

    # Change just the version requirement, even if the dependency was
    # reordered or written as an inline table. Keep the locked pin valid.
    manifest = "crates/halmasuit/Cargo.toml"
    contents = (root / manifest).read_text()
    expected = tomllib.loads(contents)
    dep = expected["dependencies"]["egui_glow"]
    requirement = dep["version"]
    pin, = (pkg["version"] for pkg in packages if pkg["name"] == "egui_glow")
    dep["version"] = f"={pin}" if requirement != f"={pin}" else f"^{pin}"
    for match in re.finditer(r"""(["'])""" + re.escape(requirement) + r"\1", contents):
        changed = contents[:match.start()] + json.dumps(dep["version"]) + contents[match.end():]
        if tomllib.loads(changed) == expected:
            edit(manifest, changed.encode(), creators, set(), replace=contents.encode())
            break
    else:
        raise AssertionError("could not isolate the egui_glow requirement")

    comment = b"\n// cache probe\n"
    edit("crates/halmasuit/src/backdrop/template/main.glsl", comment, creators, set())
    edit("hexrain/controls.json", b"\n", creators, set())
    edit("crates/halmasuit/src/studio_gl.rs", comment, creators, set())
    edit("crates/halmasuit/src/backdrop/studio/ui/inspector.rs", comment, creators, set())
    edit("packaging/org.halmasuit.Studio.svg", b"\n", studio, set())
    for name in ("hanami", "horizon"):
        edit(f"backdrops/{name}/main.glsl", comment, creators, set())
    edit("tests/fixtures/wallpaper-shader.glsl", comment, set(), {"vt-cooperative-switch"})
    edit("crates/halmasuit/tests/lifecycle.rs", comment, set(), set())
    edit("crates/halmasuit/src/frame_audit.rs", comment, {"halmasuit-debug"}, {"login-flash", "visual-halmasuit-clear"})
    edit("crates/halmasuit-greetd/src/lib.rs", comment, builds | {"halmasuit-vm-client"}, compositor)
    edit("crates/halmasuit-session-ipc/src/lib.rs", comment, builds | {"halmasuit-session"}, compositor)
    edit("crates/halmasuit-luks/prompt.png", b"x", {"halmasuit-luks"}, {"luks-unlock"})
    if vm:
        edit("tests/lib/visual.py", b"\n# cache probe\n", set(), {"login-flash", "visual-halmasuit-clear"})

    # Like the LUKS prompt change, add a build dependency already locked
    # elsewhere. Both source and vendor paths must change only for LUKS.
    lock = root / "Cargo.lock"
    contents = lock.read_text()
    head, marker, tail = contents.partition('name = "halmasuit-luks"')
    lock.write_text(head + marker + tail.replace('dependencies = [', 'dependencies = [\n "libc",', 1))
    edit("crates/halmasuit-luks/Cargo.toml", b"\n[build-dependencies.libc]\nworkspace = true\n",
         {"halmasuit-luks"}, {"luks-unlock"}, vendor=True)
    lock.write_text(contents)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vm", action="store_true", help="evaluate VM gates instead of packages")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        tree = Path(tmp)
        for path in subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0"):
            if path:
                (tree / path).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, tree / path, follow_symlinks=False)
        check(tree, args.vm)
