"""VM-only capture owner. Only synthetic source timestamps cross the socket."""

import ctypes
import os
import secrets
import socket
import struct
import sys
import time
from array import array
from contextlib import ExitStack
from pathlib import Path
from select import select

sys.path.insert(0, str(Path(__file__).parent))
import playback

ROUTE = Path("/run/seat-camera/frames")
DEVICE = Path("/dev/video0")
SIZE = 320 * 180 * 2


def still_live(login, watches):
    return login.selected() and not select(watches, [], [], 0)[0]


def stream(login, watches, client, consent):
    # A slow consumer cannot block withdrawal. No reusable frame pool,
    # no mapping shared with a recipient, no retry after a source error.
    watches = [*watches, client, consent]
    if not still_live(login, watches):
        return
    if (
        Path("/sys/class/video4linux/video0/name").read_text().strip()
        != "Halmasuit-Lab"
    ):
        return
    since = time.monotonic_ns()
    with open(DEVICE, "rb", buffering=0, opener=nonblocking) as camera:
        last = since
        while still_live(login, watches):
            # The first nonblocking read starts the V4L2 read queue.
            # Polling an unopened queue alone never starts delivery.
            frame = camera.read(SIZE)
            if frame is None:
                ready = select([camera, *watches], [], [], 1)[0]
                if not ready:
                    print("no synthetic frames, closing source")
                    return
                if ready != [camera]:
                    return
                continue
            if len(frame) != SIZE or frame[:8] != b"SEATTEST":
                print("invalid synthetic frame", len(frame))
                return
            stamp = struct.unpack_from("=Q", frame, 8)[0]
            if stamp <= last:
                continue
            last = stamp
            if not still_live(login, watches):
                return
            try:
                client.send(frame[8:16], socket.MSG_DONTWAIT)
            except BlockingIOError:
                pass


def nonblocking(path, flags):
    return os.open(path, flags | os.O_NONBLOCK | os.O_NOFOLLOW)


def presented(login, watches, listener):
    # The VM driver stands in for consent on one source, one activation
    # and one in-session requester. Revoking either connection ends it.
    with ExitStack() as active:
        client = None
        while still_live(login, watches):
            waited = [*watches, listener]
            if client:
                waited.append(client)
            ready = select(waited, [], [], 1)[0]
            if not ready:
                continue
            if ready != [listener]:
                return
            candidate, _ = listener.accept()
            uid = playback.peer_uid(candidate)
            if (
                uid == login.uid
                and client is None
                and playback.peer_session(candidate) == login.sid
            ):
                client = active.enter_context(candidate)
                client.send(b"request", socket.MSG_DONTWAIT)
            elif uid == 0 and client:
                active.enter_context(candidate)
                token = secrets.token_bytes(16)
                candidate.send(
                    struct.pack("=I", login.uid) + token, socket.MSG_DONTWAIT
                )
                if select([candidate, client, *watches], [], [], 2)[0] != [candidate]:
                    return
                if candidate.recv(17) == token:
                    stream(login, watches, client, candidate)
                return
            else:
                candidate.close()


def activate(broker):
    if playback.peer_uid(broker) != 0:
        return
    with ExitStack() as resources:
        data, messages, flags, _ = broker.recvmsg(
            4, socket.CMSG_SPACE(8), socket.MSG_CMSG_CLOEXEC
        )
        rights = array("i")
        for level, kind, payload in messages:
            if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS):
                rights.frombytes(payload)
        for fd in rights:
            resources.callback(os.close, fd)
        if (
            len(data) != 4
            or len(rights) != 2
            or flags & (socket.MSG_CTRUNC | socket.MSG_TRUNC)
        ):
            return
        (uid,) = struct.unpack("=I", data)
        login = playback.Login(uid, rights[1])
        if not login.selected():
            return
        gate, display = socket.socketpair()
        resources.enter_context(gate)
        with display:
            delivery = socket.socket(fileno=rights[0])
            try:
                socket.send_fds(delivery, [b"C"], [display.fileno()])
            finally:
                delivery.detach()
        watches = [gate, broker, login.leader]
        try:
            if select(watches, [], [], 30)[0] != [gate] or gate.recv(2) != b"+":
                return
            if still_live(login, watches):
                with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as listener:
                    listener.bind(str(ROUTE))
                    ROUTE.chmod(0o666)
                    listener.listen(8)
                    presented(login, watches, listener)
        finally:
            ROUTE.unlink(missing_ok=True)
            gate.send(b"-", socket.MSG_DONTWAIT)


if __name__ == "__main__":
    playback.SEAT = b"seat0"
    playback.sd = ctypes.CDLL(sys.argv[1])
    ROUTE.unlink(missing_ok=True)
    with socket.socket(fileno=3) as incoming:
        while True:
            with incoming.accept()[0] as connection:
                try:
                    activate(connection)
                except OSError as error:
                    print("camera ended", error)
