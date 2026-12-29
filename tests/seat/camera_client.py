"""VM requester within a real PAM session, or the driver's consent stand-in."""

import os
import socket
import struct
import sys
import time
from pathlib import Path

PATH = "/run/seat-camera/frames"


def approve(uid):
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as control:
        control.connect(PATH)
        challenge = control.recv(21)
        assert len(challenge) == 20 and struct.unpack_from("=I", challenge)[0] == uid
        print(time.monotonic_ns(), flush=True)
        control.sendall(challenge[4:])
        assert control.recv(1) == b""


def requester():
    leader = os.getppid()
    home = Path.home()
    (home / "camera.pid").write_text(str(os.getpid()))
    while os.getppid() == leader:
        time.sleep(0.1)
        with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as client:
            try:
                client.connect(PATH)
                if client.recv(8) != b"request":
                    continue
                with (home / "camera.log").open("a", buffering=1) as log:
                    print("request", file=log)
                    while data := client.recv(9):
                        (stamp,) = struct.unpack("=Q", data)
                        print(stamp, file=log)
                    print("closed", file=log)
            except (FileNotFoundError, ConnectionError):
                pass


def denied():
    for access in (os.O_RDONLY, os.O_WRONLY, os.O_RDWR):
        try:
            fd = os.open("/dev/video0", access | os.O_NONBLOCK)
        except PermissionError:
            continue
        os.close(fd)
        raise AssertionError("direct camera access")


if __name__ == "__main__":
    if sys.argv[1:] == ["denied"]:
        denied()
    elif len(sys.argv) == 2:
        approve(int(sys.argv[1]))
    else:
        requester()
