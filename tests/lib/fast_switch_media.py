"""Guest-side device probes, capture clients and a numbered V4L2 source."""

import fcntl
import grp
import os
import pwd
import socket
import struct
import sys
import time
from pathlib import Path

ROUTES = {"camera": "/run/seat-camera/frames", "microphone": "/run/seat-mic/pcm"}
DEVICE = "/dev/video0"
FRAME = 640 * 480 * 2
CHUNK = 30_720


def opens(user, state):
    assert os.geteuid() == pwd.getpwnam(user).pw_uid
    if user in ("test", "alice"):
        groups = {grp.getgrgid(gid).gr_name for gid in os.getgroups()}
        assert {"audio", "video"} <= groups, (user, groups)

    for path, owner in (
        ("/dev/snd/controlC0", "seat-output"),
        ("/dev/snd/pcmC0D0p", "seat-output"),
        ("/dev/snd/pcmC0D0c", "seat-mic"),
        (DEVICE, "seat-camera"),
    ):
        if user == owner:
            # Only the approved provider should ever open the capture PCM.
            # Probe the other owners when idle so EBUSY is always a failure.
            if state == "idle" and user != "seat-mic":
                os.close(os.open(path, os.O_RDWR | os.O_NONBLOCK))
            continue
        for mode in (os.O_RDONLY, os.O_WRONLY, os.O_RDWR):
            try:
                fd = os.open(path, mode | os.O_NONBLOCK)
            except PermissionError:
                continue
            os.close(fd)
            raise AssertionError((user, path, mode))


def source():
    # Only the VM fixture writes the loopback device. Set the exact
    # single-plane output format on the writer's own descriptor.
    with open(DEVICE, "wb", buffering=0) as camera:
        # x86_64 linux/videodev2.h, VIDIOC_S_FMT, VIDEO_OUTPUT, FIELD_NONE.
        fmt = struct.pack("=I4xII4sIII176x", 2, 640, 480, b"YUYV", 1, 1280, FRAME)
        actual = fcntl.ioctl(camera, 0xC0D05605, fmt)
        assert actual[:32] == fmt[:32], actual
        frame = bytearray(FRAME)
        for number in range(1, 2**63):
            stamp = struct.pack("=Q", number)
            frame[:8] = frame[-8:] = stamp
            assert camera.write(frame) == FRAME
            pending = Path("/run/camera-pattern/current.tmp")
            pending.write_text(str(number))
            pending.rename("/run/camera-pattern/current")
            if number == 1:
                Path("/run/camera-pattern/ready").touch()
            time.sleep(0.1)


def receive_camera(peer):
    last = count = 0
    while True:
        for offset in range(0, FRAME, CHUNK):
            packet = peer.recv(CHUNK + 1)
            if not packet:
                # Withdrawal may interrupt a partially delivered frame.
                assert count >= 3, count
                print("closed", last)
                return
            assert len(packet) == CHUNK, len(packet)
            if offset == 0:
                number = struct.unpack_from("=Q", packet)[0]
        assert number > last and packet[-8:] == struct.pack("=Q", number)
        last = number
        count += 1
        if count == 1:
            first = number
        if count == 3:
            print("streaming", first)


def receive_microphone(peer):
    # Each seqpacket holds 10 ms of 48 kHz mono S16_LE. Read one extra
    # byte so a truncated oversized packet cannot pass the length check.
    count = 0
    while packet := peer.recv(961):
        assert len(packet) == 960, len(packet)
        count += 1
        if count == 3:
            print("streaming")
    assert count >= 3, count
    print("closed")


def client(device):
    # This process stays inside the original PAM session, even when parked.
    trigger = Path.home() / f"{device}.try"
    while True:
        if not trigger.exists():
            time.sleep(0.1)
            continue
        trigger.unlink()
        opens(pwd.getpwuid(os.geteuid()).pw_name, "active")
        with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as peer:
            peer.connect(ROUTES[device])
            packet = peer.recv(8)
            if not packet:
                print("denied")
                continue
            assert packet == b"request", packet
            print("request")
            if device == "camera":
                receive_camera(peer)
            else:
                receive_microphone(peer)


if __name__ == "__main__":
    commands = {"opens": opens, "source": source, "client": client}
    commands[sys.argv[1]](*sys.argv[2:])
