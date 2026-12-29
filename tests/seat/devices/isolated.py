"""Run the unmodified example in a private mount namespace with umockdev."""

import os
import select
import shutil
import sys
import time
from pathlib import Path


def sandbox(binary, preload):
    bwrap = shutil.which("bwrap")
    if not bwrap:
        raise SystemExit("bwrap is required")
    # Only Nix dependencies and the test files are visible in this lab.
    os.execv(
        bwrap,
        [
            bwrap,
            "--unshare-all",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/nix/store",
            "/nix/store",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/sys",
            "--tmpfs",
            "/run",
            "--symlink",
            "/tmp/mock/dev",
            "/dev",
            "--ro-bind",
            str(Path(binary).resolve()),
            "/monitor",
            "--ro-bind",
            str(Path(__file__).resolve().parent),
            "/lab",
            "--",
            str(Path(sys.executable).resolve()),
            "-B",
            "/lab/isolated.py",
            str(Path(preload).resolve()),
        ],
    )


ROOT = Path("/tmp/mock")


def add(card, device, minor, seat="fixture"):
    name = f"pcmC{card}D{device}p"
    parent = ROOT / f"sys/devices/sound/card{card}"
    node = parent / name
    node.mkdir(parents=True)
    for path in (parent, node):
        (path / "subsystem").symlink_to("/sys/class/sound")
    (parent / "uevent").touch()
    (ROOT / f"run/udev/data/+sound:card{card}").write_text(
        f"E:SOUND_INITIALIZED=1\nE:ID_SEAT={seat}\nE:ID_PATH=fixture-port\n"
    )
    (node / "uevent").write_text(f"MAJOR=116\nMINOR={minor}\nDEVNAME=snd/{name}\n")
    (ROOT / f"sys/dev/char/116:{minor}").symlink_to(
        f"../../devices/sound/card{card}/{name}"
    )
    (ROOT / f"dev/.node/snd_{name}").symlink_to(f"116:{minor}")
    (ROOT / f"dev/snd/controlC{card}").touch()
    pcm = ROOT / f"dev/snd/{name}"
    pcm.touch()
    return pcm


class Output:
    def __init__(self):
        self.open = False

    def close(self):
        self.open = False


def exercise(preload):
    if os.readlink("/dev") != "/tmp/mock/dev" or not __debug__:
        raise SystemExit("requires the isolated test harness and enabled assertions")
    from adapter import discovery

    for directory in ["sys/dev/char", "dev/.node", "dev/snd", "run/udev/data"]:
        (ROOT / directory).mkdir(parents=True)
    (ROOT / "dev/null").touch()
    os.environ.update(UMOCKDEV_DIR=str(ROOT), LD_PRELOAD=preload)
    add(4, 1, 19, seat="unrelated")
    first = add(7, 2, 17)
    output = Output()
    with discovery("/monitor", "fixture") as feed:

        def expect(hardware):
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                if select.select([feed.receiver], [], [], 0.25)[0]:
                    target = feed.sync(output)
                    assert feed.receiver.fileno() >= 0, "monitor lost"
                    if (target.hardware if target else None) == hardware:
                        assert not output.open
                        print("resolved", target)
                        return target
            raise AssertionError(f"expected {hardware!r}, got {feed.current!r}")

        old = expect(b"hw:7,2")
        output.open = True
        first.unlink()
        expect(None)
        second = add(13, 5, 21)
        new = expect(b"hw:13,5")
        assert new.generation > old.generation
        output.open = True
        second.unlink()
        second.touch()
        assert expect(b"hw:13,5").generation > new.generation


if __name__ == "__main__":
    if Path(__file__) == Path("/lab/isolated.py"):
        exercise(*sys.argv[1:])
    else:
        sandbox(*sys.argv[1:])
