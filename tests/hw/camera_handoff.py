"""Opt-in hardware check. Run with the helper and a stable camera path."""

import argparse
import re
import select
import shutil
import stat
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path


def request(client, expected, command=None):
    if command:
        print(command, file=client.stdin, flush=True)
    if not select.select([client.stdout], [], [], 8)[0]:
        raise TimeoutError(command)
    reply = client.stdout.readline().strip()
    if not re.fullmatch(expected, reply):
        raise RuntimeError(command, expected, reply)
    if command:
        print(command, reply)
    return reply


def client(stack, helper, device):
    process = stack.enter_context(
        subprocess.Popen(
            [
                "sudo",
                "-n",
                "systemd-run",
                "--quiet",
                "--pipe",
                "--wait",
                "--collect",
                "-p",
                "DynamicUser=yes",
                "-p",
                "SupplementaryGroups=video",
                "-p",
                "DevicePolicy=closed",
                "-p",
                f"DeviceAllow={device} rw",
                "-p",
                "RuntimeMaxSec=30",
                "-p",
                "ProtectSystem=strict",
                "-p",
                "ProtectHome=yes",
                "-p",
                "NoNewPrivileges=yes",
                "-p",
                "CapabilityBoundingSet=",
                "-p",
                "PrivateNetwork=yes",
                "-p",
                "TemporaryFileSystem=/run",
                "-p",
                f"BindReadOnlyPaths={helper}:/run/camera-owner",
                str(
                    Path(shutil.which("env") or "/usr/bin/env").parent.resolve(
                        strict=True
                    )
                    / "env"
                ),
                "/run/camera-owner",
                str(device),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
    )
    return process, request(process, r"ready [1-9][0-9]*").split()[1]


def handoff(owner, contender, *, exit_held):
    request(contender, "busy", "contend")
    start = time.monotonic()
    if exit_held:
        print("exit-held", file=owner.stdin, flush=True)
        if owner.wait(timeout=8):
            raise RuntimeError("unexpected owner exit")
    else:
        request(owner, "released", "release")
    request(contender, r"frame [1-9][0-9]* skipped [0-9]+", "acquire")
    print(
        "exit-held" if exit_held else "streamoff",
        "to first frame ms",
        round(1000 * (time.monotonic() - start), 1),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("helper", type=Path)
    parser.add_argument("camera", type=Path)
    args = parser.parse_args()
    device = args.camera.resolve(strict=True)
    if not re.fullmatch(r"/dev/video[0-9]+", str(device)) or not stat.S_ISCHR(
        device.stat().st_mode
    ):
        parser.error("expected a V4L2 device")
    busy = subprocess.run(["sudo", "-n", "fuser", "-s", str(device)], check=False)
    if busy.returncode != 1:
        parser.error("device is busy or ownership could not be checked")
    with ExitStack() as stack:
        a, first = client(stack, args.helper.resolve(strict=True), device)
        b, second = client(stack, args.helper.resolve(strict=True), device)
        if first == second or args.camera.resolve(strict=True) != device:
            raise RuntimeError("expected distinct accounts and a stable device")
        print("temporary owners", first, second)
        request(a, r"frame [1-9][0-9]* skipped [0-9]+", "acquire")
        handoff(a, b, exit_held=False)
        handoff(b, a, exit_held=True)
        request(a, "released", "release")
        a.stdin.close()
        if a.wait(timeout=8):
            raise RuntimeError("first owner did not finish cleanly")


if __name__ == "__main__":
    main()
