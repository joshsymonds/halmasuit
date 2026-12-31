"""Compare actual Nix paths after isolated edits. Never build or boot a VM."""

import argparse
import json
import os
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


def keys(trees, vm):
    group, names = ("checks", GATES) if vm else ("packages", PACKAGES)
    fields = ["drvPath", "outPath"]
    if not vm:
        # The Studio launcher uses the backdrop binary and its vendor tree.
        fields.append('(if name == "halmasuit-studio" then creator.cargoDeps.drvPath else cargoDeps.drvPath)')
        fields.append('(builtins.hashString "sha256" (if name == "halmasuit-studio" then creator.src else src).lockFileContents)')
    # Each tree is a real flake. Bound the number of NixOS configurations
    # retained by one evaluator while sharing startup across edits.
    expression = """trees: map (tree:
      let p = (builtins.getFlake tree).%s.x86_64-linux;
      in builtins.listToAttrs (map (name: {
        inherit name;
        value = with p.${name}; [ %s ];
      }) [ %s ])) trees""" % (group, " ".join(fields), " ".join(map(json.dumps, names)))
    size = 3 if vm else len(trees)
    for start in range(0, len(trees), size):
        refs = [f"path:{tree}" for tree in trees[start:start + size]]
        yield from json.loads(subprocess.check_output([
            "nix", "eval", "--json", "--impure", "--expr",
            f"({expression}) (builtins.fromJSON (builtins.getEnv \"PROBE_TREES\"))",
        ], env={**os.environ, "PROBE_TREES": json.dumps(refs)}))


def add_edge(lock, parent, edge):
    head, marker, tail = lock.partition(f'name = "{parent}"\n'.encode())
    assert marker and b"dependencies = [" in tail.split(b"[[package]]", 1)[0], parent
    return head + marker + tail.replace(b"dependencies = [", b'dependencies = [\n "' + edge + b'",', 1)


def convergence(lock, split):
    # A fixed registry fixture independent of how many calloop versions
    # Cargo resolves today. Only the creator can reach the second version.
    for version in ([1, 2] if split else [1]):
        lock += f"""
[[package]]
name = "qualification-probe"
version = "{version}.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{str(version) * 64}"
""".encode()
    for parent in ("halmasuit", "halmasuit-session", "egui_glow"):
        edge = b"qualification-probe"
        if split:
            edge += b" 2.0.0" if parent == "egui_glow" else b" 1.0.0"
        lock = add_edge(lock, parent, edge)
    return lock


def check(root, vm):
    trees = [root]
    cases = []

    def snapshot(changes):
        tree = root.parent / str(len(trees))
        shutil.copytree(root, tree, symlinks=True, copy_function=os.link)
        for path, data in changes.items():
            # Break the hard link before writing so siblings stay pristine.
            (tree / path).unlink()
            (tree / path).write_bytes(data)
        trees.append(tree)
        return len(trees) - 1

    def edit(path, change, packages, gates, *, vendor=False, replace=None, label=None):
        before = (root / path).read_bytes()
        if replace is not None:
            assert before.count(replace) == 1, path
            data = before.replace(replace, change)
        else:
            data = before + change
        cases.append((label or path, 0, snapshot({path: data}), gates if vm else packages, vendor))

    studio = {"halmasuit-studio"}
    creators = studio | {"halmasuit-backdrop"}
    builds = creators | {"halmasuit", "halmasuit-debug"}
    compositor = {"login-flash", "visual-halmasuit-clear", "vt-cooperative-switch"}
    # Exercise the creator manifest and vendor lock independently. Cargo
    # unifies features on shared dependencies across the workspace. These
    # pins enter through wayland-sys, wayland-backend, cc and getrandom.
    # The compositor also resolves both web pins through zbus -> uuid.
    # Check shared checksum changes separately from the creator-only edges.
    lock = (root / "Cargo.lock").read_bytes()
    packages = tomllib.loads(lock.decode())["package"]
    for name in ("dlib", "scoped-tls", "jobserver", "js-sys", "wasm-bindgen", "egui_glow"):
        package, = (pkg for pkg in packages if pkg["name"] == name)
        checksum = package["checksum"].encode()
        # Evaluation only. Flip a hex digit without fetching a fake pin.
        alternate = (b"1" if checksum.startswith(b"0") else b"0") + checksum[1:]
        if name in ("js-sys", "wasm-bindgen"):
            edit("Cargo.lock", alternate, builds, compositor, vendor=True, replace=checksum, label=name)
            # Removing just this dependency of getrandom must leave the
            # production lock unchanged, even though uuid retains the pin.
            edge = f' "{name}",\n'.encode()
            block, = (part for part in lock.split(b"[[package]]")
                      if part.startswith(b'\nname = "getrandom"\n') and edge in part)
            edit("Cargo.lock", block.replace(edge, b""), creators, set(), vendor=True,
                 replace=block, label=f"getrandom -> {name}")
        else:
            edit("Cargo.lock", alternate, creators, set(), vendor=True, replace=checksum, label=name)

    split = snapshot({"Cargo.lock": convergence(lock, split=True)})
    unified = snapshot({"Cargo.lock": convergence(lock, split=False)})
    cases.append(("version convergence", split, unified, set() if vm else creators, True))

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
    manifest = "crates/halmasuit-luks/Cargo.toml"
    luks = snapshot({
        "Cargo.lock": add_edge(lock, "halmasuit-luks", b"libc"),
        manifest: (root / manifest).read_bytes() + b"\n[build-dependencies.libc]\nworkspace = true\n",
    })
    cases.append((manifest, 0, luks, {"luks-unlock"} if vm else {"halmasuit-luks"}, True))

    results = list(keys(trees, vm))
    fields = ("drv", "out") if vm else ("drv", "out", "vendor", "lock")
    for label, before, after, expected, vendor in cases:
        original, changed = results[before], results[after]
        for index, field in enumerate(fields):
            actual = {k for k in original if original[k][index] != changed[k][index]}
            want = expected if field in ("drv", "out") or vendor else set()
            if actual != want:
                raise AssertionError(f"{label} changed {field} for {actual}, expected {want}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vm", action="store_true", help="evaluate VM gates instead of packages")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        tree = Path(tmp) / "base"
        for path in subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0"):
            if path:
                (tree / path).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, tree / path, follow_symlinks=False)
        check(tree, args.vm)
