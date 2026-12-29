"""VM-only seat-lab output service. One event loop, no audio subprocess or shared graph."""

import ctypes as c
import errno
import os
import socket
import struct
import sys
import time
from array import array
from pathlib import Path
from select import select

libc = c.CDLL(None)
PATH = Path("/run/seat-playback/pcm")
SEAT: bytes = b"seat-lab"
sd: c.CDLL


def peer_uid(sock):
    return struct.unpack(
        "3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
    )[1]


def peer_session(sock):
    # Linux SO_PEERPIDFD pins the connecting process even across PID reuse.
    fd = sock.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_PEERPIDFD", 77))
    try:
        return string(sd.sd_pidfd_get_session, fd)
    finally:
        os.close(fd)


def string(function, key):
    result = c.c_char_p()
    if function(key, c.byref(result)) < 0:
        return None
    try:
        return result.value
    finally:
        libc.free(result)


class Login:
    def __init__(self, uid, leader):
        self.uid = uid
        self.leader = leader
        self.sid = string(sd.sd_pidfd_get_session, leader)

    def placed(self):
        if SEAT == b"seat0":
            return sd.sd_session_get_seat(self.sid, None) == -errno.ENODATA
        return string(sd.sd_session_get_seat, self.sid) == SEAT

    def valid(self):
        user = c.c_uint()
        return (
            self.sid
            and not select([self.leader], [], [], 0)[0]
            and string(sd.sd_pidfd_get_session, self.leader) == self.sid
            and sd.sd_session_get_uid(self.sid, c.byref(user)) == 0
            and user.value == self.uid
            and self.placed()
            and string(sd.sd_session_get_service, self.sid) == b"halmasuit"
            and string(sd.sd_session_get_state, self.sid) in (b"online", b"active")
        )

    def selected(self):
        sid, uid = c.c_char_p(), c.c_uint()
        if SEAT == b"seat0":
            return (
                self.valid()
                and sd.sd_seat_get_active(SEAT, None, c.byref(uid)) == -errno.ENODATA
            )
        if sd.sd_seat_get_active(SEAT, c.byref(sid), c.byref(uid)) < 0:
            return False
        try:
            return sid.value == self.sid and uid.value == self.uid and self.valid()
        finally:
            libc.free(sid)


class Output:
    """One nonblocking USB playback handle. Drop queued frames, never drain on park."""

    def __init__(self):
        self.pcm = None
        self.retry = 0

    def close(self):
        if self.pcm:
            alsa.snd_pcm_drop(self.pcm)
            alsa.snd_pcm_close(self.pcm)
            self.pcm = None
            print("PCM closed")

    def write(self, block, devices, route):
        target = devices.sync(self)
        if target is None:
            return
        if not self.pcm:
            if time.monotonic() < self.retry:
                return
            self.retry = time.monotonic() + 0.25
            handle = c.c_void_p()
            # PLAYBACK, NONBLOCK. Discovered QEMU device and s16le stereo at 48 kHz.
            if alsa.snd_pcm_open(c.byref(handle), target.hardware, 0, 1) < 0:
                return
            if not target.matches(alsa, handle):
                alsa.snd_pcm_close(handle)
                return
            self.pcm = handle
            if (
                alsa.snd_pcm_set_params(
                    handle, alsa.snd_pcm_format_value(b"S16_LE"), 3, 2, 48000, 0, 60000
                )
                < 0
            ):
                self.close()
                return
            # Recheck after configuration, before writing the first sample.
            if (
                devices.sync(self) != target
                or not route.eligible()
                or select([route.gate], [], [], 0)[0]
            ):
                self.close()
                return
            print("PCM opened", target.hardware)
        frames = alsa.snd_pcm_writei(self.pcm, block, c.c_ulong(len(block) // 4))
        if frames == -errno.EPIPE and alsa.snd_pcm_prepare(self.pcm) == 0:
            return
        if frames < 0 and frames != -errno.EAGAIN:
            self.close()


class Route:
    def __init__(self, generation, login, delivery, gate, recovering):
        self.generation = generation
        self.delivery = delivery
        self.recovering = recovering
        self.login = login
        self.gate = gate
        self.listener = None
        self.client = None
        self.confirmed = False
        self.deadline = time.monotonic() + 30
        self.output = Output()

    def eligible(self):
        # Only a fresh authentication can ask the adapter to change seats.
        if self.recovering or self.confirmed:
            return self.login.selected()
        return self.login.valid()

    def close(self, *, disconnected=False):
        if not disconnected:
            # Retire this activation across future reconnects too. shutdown
            # affects the broker's retained delivery endpoint. Never reuse a
            # withdrawn route even if logind later selects the same login.
            self.delivery.shutdown(socket.SHUT_WR)
        self.output.close()
        if self.client:
            self.client.close()
        if self.listener:
            self.listener.close()
            PATH.unlink(missing_ok=True)
        print("route retired", self.login.sid)
        os.close(self.login.leader)
        self.delivery.close()
        try:
            self.gate.send(b"-")  # Cutoff acknowledgement on this latch only.
        except ConnectionError:
            pass
        self.gate.close()

    def presented(self):
        try:
            ready = self.gate.recv(2)
        except ConnectionError:
            return False
        return ready == b"+" and not select([self.gate], [], [], 0)[0]

    def listen(self):
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        self.listener.bind(str(PATH))
        PATH.chmod(0o666)
        self.listener.listen(8)
        self.listener.setblocking(False)
        print("presented", self.login.sid)

    def step(self, ready, devices):
        if self.gate in ready or (
            not self.confirmed and time.monotonic() > self.deadline
        ):
            return False
        if not self.eligible():
            print("selection lost", self.login.sid)
            return False
        if self.listener in ready:
            try:
                client, _ = self.listener.accept()
            except BlockingIOError:
                return True
            try:
                if (
                    not self.client
                    and peer_uid(client) == self.login.uid
                    and peer_session(client) == self.login.sid
                ):
                    client.setblocking(False)
                    client.send(b"=" if self.recovering or SEAT == b"seat0" else b"+")
                    self.client = client
            except OSError:
                pass  # A peer can leave before credential lookup or send.
            finally:
                if client is not self.client:
                    client.close()
        if self.client in ready:
            try:
                block = self.client.recv(1921)
            except OSError:
                return False
            if not self.confirmed:
                if block != b"+" or not self.login.selected():
                    print("activation not confirmed", self.login.sid)
                    return False
                self.confirmed = True
                print("confirmed", self.login.sid)
            elif not block or len(block) > 1920 or len(block) % 4:
                return False
            else:
                self.output.write(block, devices, self)
        return True


class Handoff:
    """One ordered broker connection. No state survives its loss."""

    def __init__(self, broker, devices=None):
        self.devices = devices
        self.broker = broker
        self.serial = 0
        self.pending = []
        self.live = None

    def revoke(self, generation=None, *, disconnected=False):
        for route in self.pending.copy():
            if generation is None or route.generation == generation:
                self.pending.remove(route)
                route.close(disconnected=disconnected)
        if self.live and (generation is None or self.live.generation == generation):
            self.live.close(disconnected=disconnected)
            self.live = None

    def supersede(self):
        for route in self.pending.copy():
            if not route.recovering:
                self.pending.remove(route)
                route.close()

    def receive(self):
        # Python's recv_fds can ignore the flags argument. Request CLOEXEC
        # in recvmsg itself and own even truncated rights until disposal.
        rights = array("i")
        data, control, flags, _ = self.broker.recvmsg(
            64, socket.CMSG_SPACE(2 * rights.itemsize), socket.MSG_CMSG_CLOEXEC
        )
        for level, kind, payload in control:
            if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS):
                rights.frombytes(payload)
        fds = list(rights)
        try:
            if flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC):
                raise ValueError("truncated broker record")
            if not data:
                return False
            match data.split():
                case [b"begin"] if not fds:
                    self.supersede()
                case [b"end", key] if not fds and key.isdigit():
                    self.revoke(int(key))
                case [op, serial, key, uid] if (
                    op in (b"offer", b"recover")
                    and len(fds) == 2
                    and all(n.isdigit() for n in (serial, key, uid))
                    and int(serial) > self.serial
                ):
                    self.serial = int(serial)
                    self.offer(int(key), int(uid), fds, op == b"recover")
                case _:
                    raise ValueError("stale or invalid broker record")
            return True
        finally:
            for fd in fds:
                os.close(fd)

    def offer(self, generation, uid, fds, recovering):
        if not recovering:
            self.supersede()
        login = Login(uid, fds[1])
        delivery = socket.socket(fileno=fds[0])
        fds.pop(0)
        delivery.setblocking(False)
        # A recovery cannot cause selection. Check before delivering a
        # fresh latch, again before listen, and through the PCM handshake.
        if not (login.selected() if recovering else login.valid()):
            print(
                "recovery refused" if recovering else "invalid login",
                generation,
                login.sid,
            )
            delivery.shutdown(socket.SHUT_WR)
            delivery.close()
            return
        gate, display = socket.socketpair()
        gate.setblocking(False)
        display.setblocking(False)
        try:
            with display:
                socket.send_fds(delivery, [b"?"], [display.fileno()])
        except (ConnectionError, BlockingIOError):
            gate.close()
            delivery.close()
            return
        print(
            "recovery offered" if recovering else "grant offered",
            self.serial,
            generation,
            login.sid,
        )
        self.pending.append(Route(generation, login, delivery, gate, recovering))
        fds.clear()  # Route owns the leader until retirement.

    def dispatch(self):
        watch = [self.broker]
        if self.devices and self.devices.receiver.fileno() >= 0:
            watch.append(self.devices.receiver)
        if self.live:
            watch.extend((self.live.gate, self.live.listener, self.live.login.leader))
            if self.live.client:
                watch.append(self.live.client)
        for route in self.pending:
            watch.extend((route.gate, route.login.leader))
        ready = select(watch, [], [], 0.02 if self.live or self.pending else None)[0]
        # Rebuild watches after control changes. Process withdrawal before
        # presentation even when both latches are readable in this turn.
        if self.broker in ready:
            return self.receive()
        if self.devices:
            self.devices.sync(self.live.output if self.live else None)
        if self.live and not self.live.step(ready, self.devices):
            self.live.close()
            self.live = None
        for route in self.pending.copy():
            expired = time.monotonic() > route.deadline or not route.eligible()
            if not expired and route.gate not in ready:
                continue
            self.pending.remove(route)
            if expired or not route.presented() or self.live:
                route.close()
                continue
            self.live = route
            route.listen()
        return True

    def run(self):
        try:
            while self.dispatch():
                pass
        except ConnectionError:
            pass
        except Exception:
            self.revoke()
            raise
        self.revoke(disconnected=True)


if __name__ == "__main__":
    if sys.argv[4] not in ("seat-lab", "seat0"):
        raise ValueError("unknown lab topology")
    SEAT = sys.argv[4].encode()
    sd = c.CDLL(sys.argv[1])
    alsa = c.CDLL(sys.argv[2])
    alsa.snd_pcm_writei.restype = c.c_long
    PATH.unlink(missing_ok=True)
    listener = socket.socket(fileno=3)
    # Isolated Python imports only the packaged discovery adapter.
    sys.path.insert(0, str(Path(__file__).parent))
    from devices.adapter import discovery

    with discovery(sys.argv[3], SEAT) as devices:
        while True:
            connection, _ = listener.accept()
            with connection:
                if peer_uid(connection) == 0:
                    try:
                        Handoff(connection, devices).run()
                    except (ValueError, ConnectionError) as error:
                        print("control lost", error)
