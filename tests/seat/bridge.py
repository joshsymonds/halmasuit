"""Unprivileged login-side adapter. No ALSA descriptors or other users' graphs."""

import os
import socket
import subprocess
import time
from select import select


def play(sock):
    sock.connect("/run/seat-playback/pcm")
    greeting = sock.recv(2)
    if greeting not in (b"+", b"="):
        return
    if greeting == b"+":
        # The caller can only request its own session on this fixed seat.
        # The output service independently checks the actual seat and pidfd.
        subprocess.run(
            [
                "busctl",
                "--system",
                "call",
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
                "ActivateSessionOnSeat",
                "ss",
                "self",
                "seat-lab",
            ],
            check=True,
            timeout=3,
        )
    sock.send(b"+")
    with subprocess.Popen(
        [
            "pw-record",
            "--target",
            "lab-sink",
            "--raw",
            "--rate",
            "48000",
            "--channels",
            "2",
            "--format",
            "s16",
            "--latency",
            "10ms",
            "-P",
            "{ stream.capture.sink = true }",
            "-",
        ],
        stdout=subprocess.PIPE,
    ) as monitor:
        try:
            while sock not in select([sock, monitor.stdout], [], [])[0]:
                data = os.read(monitor.stdout.fileno(), 1920)
                if not data:
                    return
                sock.send(data)
        finally:
            monitor.kill()


leader = os.getppid()
while os.getppid() == leader:
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as client:
        try:
            play(client)
        except (FileNotFoundError, ConnectionError):
            pass
    time.sleep(0.2)
