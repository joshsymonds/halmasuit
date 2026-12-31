"""Compare actual Nix paths after isolated edits. Never build or boot a VM."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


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
        for index, field in enumerate(("drv", "out") if vm else ("drv", "out", "vendor")):
            actual = {k for k in original if original[k][index] != changed[k][index]}
            want = expected if field != "vendor" or vendor else set()
            if actual != want:
                raise AssertionError(f"{path} changed {field} for {actual}, expected {want}")

    studio = {"halmasuit-studio"}
    creators = studio | {"halmasuit-backdrop"}
    builds = creators | {"halmasuit", "halmasuit-debug"}
    compositor = {"login-flash", "visual-halmasuit-clear", "vt-cooperative-switch"}
    # Exercise the creator manifest and its vendor lock independently.
    edge = b'[dependencies.egui_glow]\nversion = "0.34"'
    edit("crates/halmasuit/Cargo.toml", edge.replace(b"0.34", b"0.34.1"),
         creators, set(), replace=edge)

    def glow_pin(version, checksum):
        return (
            f'name = "egui_glow"\nversion = "{version}"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            f'checksum = "{checksum}"'
        ).encode()

    current = glow_pin("0.34.3", "62b652957fa7e1ab01e8fecbfbf4e35f6e43a53fa98af8a562b50d5403cd44b9")
    alternate = glow_pin("0.34.2", "6caa4eca47cc2358e2c5ae60843a94118e338f87099c6af4170e6e968e8d77cb")
    edit("Cargo.lock", alternate, creators, set(), vendor=True, replace=current)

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
