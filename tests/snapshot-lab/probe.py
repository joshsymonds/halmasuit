"""Local, pre-boot savevm/loadvm experiment for the headless protocol VM shape."""

import json
import os
import socket
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

TIMEOUT = 15
DISK = "machine.qcow2"
SHARES = ("nix-store", "shared", "xchg")


def pinned_tools():
    # Resolve just the two packages. Do not evaluate the project flake, fetch
    # inputs or build missing outputs. The lock's NAR hash names the local tree.
    lock = json.loads((Path(__file__).resolve().parents[2] / "flake.lock").read_text())
    nodes = lock["nodes"]
    pin = nodes[nodes[lock["root"]]["inputs"]["nixpkgs"]]["locked"]
    source = subprocess.check_output(
        [
            "nix-store",
            "--print-fixed-path",
            "--recursive",
            "sha256",
            pin["narHash"],
            "source",
        ],
        text=True,
    ).strip()
    if not Path(source).is_dir():
        raise SystemExit(f"Missing local nixpkgs {pin['rev']} at {source}")
    expression = f"""
      let pkgs = import {source} {{ system = "x86_64-linux"; config = {{}}; overlays = []; }};
      in {{ qemu = pkgs.qemu_test.outPath; virtiofsd = pkgs.virtiofsd.outPath; }}
    """
    paths = json.loads(
        subprocess.check_output(
            ["nix", "eval", "--offline", "--impure", "--json", "--expr", expression]
        )
    )
    print(f"nixpkgs {pin['rev']}", flush=True)
    for path in paths.values():
        if not Path(path).is_dir():
            raise SystemExit(f"Missing local package {path}")
        print(path, flush=True)
    return Path(paths["qemu"]) / "bin", Path(paths["virtiofsd"]) / "bin/virtiofsd"


def listen(stack, path, *, for_backend=False):
    sock = stack.enter_context(socket.socket(socket.AF_UNIX))
    if not for_backend:
        sock.settimeout(TIMEOUT)
    sock.bind(str(path))
    sock.listen(1)
    return sock


def launch(stack, work, args, pass_fds=()):
    proc = subprocess.Popen(
        args, cwd=work, env={}, stdin=subprocess.DEVNULL, pass_fds=pass_fds
    )

    def cleanup():
        if proc.poll() is None:
            proc.kill()
        proc.wait()

    stack.callback(cleanup)
    return proc


def share_devices(stack, work, virtiofsd):
    # Only synthetic directories, including the one tagged "nix-store".
    devices = []
    for tag in SHARES:
        sock = listen(stack, work / f"{tag}.sock", for_backend=True)
        launch(
            stack,
            work,
            [
                virtiofsd,
                f"--fd={sock.fileno()}",
                f"--shared-dir={work.parent / tag}",
                "--sandbox=none",
                "--no-announce-submounts",
                "--log-level=error",
                "--translate-uid=host:65534:0:1",
                "--translate-gid=host:65534:0:1",
                "--readonly" if tag == "nix-store" else "--writeback",
                "--cache=always" if tag == "nix-store" else "--cache=auto",
            ],
            pass_fds=(sock.fileno(),),
        )
        devices.extend(
            [
                "-chardev",
                f"socket,id={tag},path={tag}.sock",
                "-device",
                f"vhost-user-fs-pci,chardev={tag},tag={tag}",
            ]
        )
    return devices


def channel(stack, listener):
    stream = stack.enter_context(listener.accept()[0])
    stream.settimeout(TIMEOUT)
    return stack.enter_context(stream.makefile("rwb", buffering=0))


def qmp(stream, command, **arguments):
    request = {"execute": command, "arguments": arguments}
    stream.write(json.dumps(request).encode() + b"\n")
    while True:
        reply = json.loads(stream.readline())
        if "event" not in reply:
            break
    if "error" in reply:
        raise RuntimeError(f"{request}: {reply['error']}")
    return reply["return"]


def vm_args(drive):
    # qemu-vm.nix supplies one RNG, the Python driver adds another.
    # All tokens are fixed here, including the two possible drive paths.
    return f"""
        -S -nodefaults -no-user-config -display none -nic none -cpu max -m 32
        -machine q35,accel=tcg,smm=on,memory-backend=mem0
        -object memory-backend-memfd,id=mem0,size=32M,share=on
        -drive {drive},id=drive1,if=none
        -device virtio-blk-pci,drive=drive1,serial=root
        -device virtio-gpu-pci -device virtio-keyboard
        -usb -device usb-tablet,bus=usb-bus.0
        -device virtio-rng-pci -device virtio-rng-pci
        -device virtio-serial -chardev socket,id=shell,path=shell
        -device virtconsole,chardev=shell
        -qmp unix:qmp -qtest unix:ram -qtest-log /dev/null
    """.split()


def probe(qemu, virtiofsd, root, attempt, *, raw=False):
    # A new QEMU and new sockets for every attempt, same qcow2 and exports.
    work = root / ("raw-control" if raw else str(attempt))
    work.mkdir()
    drive = "file=../control.raw,format=raw" if raw else f"file=../{DISK},format=qcow2"
    with ExitStack() as stack:
        monitor = listen(stack, work / "qmp")
        memory = listen(stack, work / "ram")
        shell = listen(stack, work / "shell")
        devices = share_devices(stack, work, virtiofsd)
        proc = launch(
            stack, work, [qemu / "qemu-system-x86_64", *vm_args(drive), *devices]
        )
        control = channel(stack, monitor)
        ram = channel(stack, memory)
        if "QMP" not in json.loads(control.readline()):
            raise RuntimeError("Missing QMP greeting")
        qmp(control, "qmp_capabilities")
        # Keep the driver-side socket open without sending any commands.
        stack.enter_context(shell.accept()[0])
        blockers = qmp(control, "query-migrate").get("blocked-reasons")
        if blockers:
            raise RuntimeError(f"Migration blockers: {blockers}")

        # QTest touches synthetic guest RAM without running even one vCPU.
        ram.write(f"writeb 0x100000 {42 + attempt}\n".encode())
        if ram.readline().strip() != b"OK":
            raise RuntimeError("QTest write failed")
        check_ram(ram, 42 + attempt)
        command = "loadvm baseline" if attempt else "savevm baseline"
        start = time.monotonic()
        response = qmp(control, "human-monitor-command", **{"command-line": command})
        elapsed = time.monotonic() - start
        # HMP failures can be strings inside a successful QMP response.
        if raw:
            if (
                response.strip()
                != "Error: Device 'drive1' is writable but does not support snapshots"
            ):
                raise RuntimeError(f"Unexpected raw control result: {response!r}")
            print(f"Raw control rejected as expected: {response.strip()}")
        elif response:
            raise RuntimeError(f"{command}: {response}")
        else:
            check_ram(ram, 42)
            print(f"{command} {elapsed:.3f}s, RAM marker 42")
        if qmp(control, "query-status")["running"]:
            raise RuntimeError("VM did not stay paused")
        qmp(control, "quit")
        if proc.wait(timeout=TIMEOUT):
            raise RuntimeError("QEMU exited unsuccessfully")


def check_ram(ram, expected):
    ram.write(b"readb 0x100000\n")
    status, value = ram.readline().split()
    if status != b"OK" or int(value, 0) != expected:
        raise RuntimeError(f"Expected RAM byte {expected}, got {status} {value}")


def main():
    if os.geteuid() == 0:
        raise SystemExit("Run as an unprivileged user")
    qemu, virtiofsd = pinned_tools()
    with tempfile.TemporaryDirectory(prefix="snapshot-", dir="/dev/shm") as tmp:
        root = Path(tmp)
        for tag in SHARES:
            (root / tag).mkdir()
        marker = root / "shared" / "marker"

        def disk_tool(tool, *args):
            return subprocess.check_output(
                [qemu / tool, *args], cwd=root, timeout=TIMEOUT, env={}
            )

        disk_tool("qemu-img", "create", "-q", "-f", "raw", "control.raw", "16M")
        probe(qemu, virtiofsd, root, 0, raw=True)
        disk_tool("qemu-img", "create", "-q", "-f", "qcow2", DISK, "16M")
        for attempt in range(3):
            # Verify the dirty disk independently, only while QEMU is down.
            pattern = 42 + attempt
            disk_tool(
                "qemu-io",
                "-f",
                "qcow2",
                "-c",
                f"write -q -P {pattern} 0 512",
                "-c",
                f"read -q -P {pattern} 0 512",
                DISK,
            )
            marker.write_text(str(pattern))
            probe(qemu, virtiofsd, root, attempt)
            disk_tool("qemu-io", "-f", "qcow2", "-c", "read -q -P 42 0 512", DISK)
            info = json.loads(disk_tool("qemu-img", "info", "--output=json", DISK))
            (snapshot,) = info["snapshots"]
            if snapshot["name"] != "baseline" or snapshot["vm-state-size"] <= 0:
                raise RuntimeError(f"Missing baseline VM state: {snapshot}")
            if marker.read_text() != str(pattern):
                raise RuntimeError("Unexpected change to host share")
            print(
                f"qcow2 marker 42, host share marker {pattern}, "
                f"VM state {snapshot['vm-state-size']} bytes"
            )
        print("Pre-boot restore passed. Writable shares remain outside rollback.")


if __name__ == "__main__":
    main()
