"""Run python3 tests/rust-sources.py to check the flake's sources without compiling Rust."""

import json
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPOSITOR = "halmasuit"
SESSION = "halmasuit-session"
DRIVER = "halmasuit-session-pam-testdriver"
LUKS = "halmasuit-luks"
DECODER = "halmasuit-decoder"
PACKAGES = {COMPOSITOR, SESSION, DRIVER, LUKS, DECODER}


def output(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True)


def sources(root, system):
    # Evaluate the real package wiring, including any overrides.
    select = "p: { " + "".join(f"{p} = toString p.{p}.src; " for p in sorted(PACKAGES)) + "}"
    return json.loads(
        output("nix", "eval", "--offline", "--json", f"path:{root}#packages.{system}", "--apply", select)
    )


def targets(root):
    metadata = json.loads(
        output("cargo", "metadata", "--frozen", "--no-deps", "--format-version", "1", cwd=root)
    )
    return {
        (pkg["name"], target["name"], tuple(target["kind"]), Path(target["src_path"]).relative_to(root))
        for pkg in metadata["packages"]
        for target in pkg["targets"]
    }


def check(root):
    # Build just the small source trees. Check both inferred and explicit targets.
    expected = targets(root)
    for pkg in (SESSION, COMPOSITOR, LUKS):
        src = Path(
            output("nix", "build", "--offline", "--no-link", "--print-out-paths", f"path:{root}#{pkg}.src").strip()
        )
        assert (src / "Cargo.lock").read_bytes() == (root / "Cargo.lock").read_bytes()
        actual = targets(src)
        assert actual == expected, (pkg, actual ^ expected)
        for *_, file in actual:
            assert (src / file).is_file(), (pkg, file)

    # Edits accumulate in the scratch copy. Compare each step to its predecessor.
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    pam = manifest["patch"]["crates-io"]["pam-sys"]["path"]
    system = output("nix", "eval", "--impure", "--raw", "--expr", "builtins.currentSystem")
    previous = sources(root, system)
    for file, consumers in [
        ("crates/halmasuit/src/main.rs", {COMPOSITOR}),
        ("crates/halmasuit-session-ipc/src/lib.rs", {COMPOSITOR, SESSION, DRIVER}),
        (f"{pam}/wrapper.h", {SESSION, DRIVER}),  # transitive through session
        ("crates/halmasuit-decoder/ffmpeg_binding.rs", {DECODER}),
        ("tests/fixtures/wallpaper-shader.glsl", {COMPOSITOR}),
        ("crates/halmasuit/src/preview.rs", set()),
        ("xtask/Cargo.toml", PACKAGES),
        (".cargo/config.toml", PACKAGES),
        ("Cargo.lock", PACKAGES),
    ]:
        with (root / file).open("a") as handle:
            handle.write("\n")
        current = sources(root, system)
        changed = {p for p in PACKAGES if current[p] != previous[p]}
        assert changed == consumers, (file, changed, consumers)
        print(file, "->", sorted(changed))
        previous = current


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for file in output("git", "ls-files", "-z").split("\0"):
            if file:
                (root / file).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(ROOT / file, root / file, follow_symlinks=False)
        check(root)
