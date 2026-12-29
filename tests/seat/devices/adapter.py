"""Optional seat-lab discovery adapter. Only the route owner may open PCM."""

import ctypes as c
import os
import socket
import subprocess
import time
from contextlib import contextmanager
from dataclasses import dataclass


class PollFd(c.Structure):
    _fields_ = [("fd", c.c_int), ("events", c.c_short), ("revents", c.c_short)]


@dataclass(frozen=True)
class Target:
    generation: int
    card: int
    device: int
    dev: int
    ino: int
    rdev: int

    @property
    def hardware(self):
        return f"hw:{self.card},{self.device}".encode("ascii")

    def matches(self, alsa, handle):
        """Require one direct hardware descriptor before the first write."""
        poll = PollFd(-1)
        if (
            alsa.snd_pcm_poll_descriptors_count(handle) != 1
            or alsa.snd_pcm_poll_descriptors(handle, c.byref(poll), 1) != 1
        ):
            return False
        try:
            info = os.fstat(poll.fd)
        except OSError:
            return False
        return info.st_nlink > 0 and (info.st_dev, info.st_ino, info.st_rdev) == (
            self.dev,
            self.ino,
            self.rdev,
        )


def decode(packet):
    if packet == b"-":
        return None
    fields = packet.split(b" ")
    if len(fields) != 6 or not all(1 <= len(f) <= 20 and f.isdigit() for f in fields):
        raise ValueError("invalid discovery record")
    target = Target(*map(int, fields))
    if (
        not target.generation
        or max(target.card, target.device) >= 2**32
        or max(target.generation, target.dev, target.ino, target.rdev) >= 2**64
    ):
        raise ValueError("out-of-range discovery record")
    return target


class Devices:
    """One private, ordered monitor stream for the lifetime of the service."""

    def __init__(self, receiver):
        self.receiver = receiver
        receiver.setblocking(False)
        self.current = None
        self.deadline = 0

    def sync(self, output):
        """Dispatch even while PCM is idle. May close output, never open it."""
        candidate = None
        if self.receiver.fileno() >= 0:
            candidate = self.current
            try:
                # Bound dispatch even under continuous churn. Never use an
                # intermediate snapshot when more updates may be queued.
                for _ in range(16):
                    candidate = decode(self.receiver.recv(128))
                    self.deadline = time.monotonic() + 2.5
                candidate = None
            except BlockingIOError:
                pass
            except (OSError, ValueError):
                self.receiver.close()
                candidate = None
        if time.monotonic() >= self.deadline:
            candidate = None
        if candidate != self.current:
            if output is not None:
                output.close()
            self.current = candidate
        return candidate


@contextmanager
def discovery(binary, seat):
    """Start before accepting the broker. Inherit no listener or route fds."""
    receiver, writer = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    with (
        receiver,
        writer,
        subprocess.Popen(
            [binary, seat], stdin=subprocess.DEVNULL, stdout=writer, close_fds=True
        ) as child,
    ):
        writer.close()
        try:
            yield Devices(receiver)
        finally:
            child.kill()
