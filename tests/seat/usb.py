"""Disposable QEMU headset and downstream WAV capture. No policy decisions."""

import array
import os
import re
import struct
import sys


class Headset:
    def __init__(self, machine, path="/tmp/seat.wav"):
        self.machine = machine
        self.path = path
        self.card = None
        self.segment = 0
        self.offset = 44  # QEMU's PCM WAV header
        self.inode = None
        self.displaced = None

    def read(self):
        pcm = array.array("h")
        while True:
            # Check for the next segment before reading the current one.
            # Reopening comes after close, so this includes the entire tail.
            following = os.path.exists(f"{self.path}.{self.segment + 1}")
            pcm.frombytes(self.read_segment())
            if not following:
                break
            self.segment += 1
            self.inode = None
            self.offset = 44
        if sys.byteorder != "little":
            pcm.byteswap()
        return pcm

    def read_segment(self):
        path = self.path if not self.segment else f"{self.path}.{self.segment}"
        with open(path, "rb") as f:
            stat = os.fstat(f.fileno())
            if self.inode is None:
                self.inode = stat.st_ino
                header = f.read(44)
                assert header[:4] == b"RIFF" and header[36:40] == b"data", header
                assert struct.unpack_from("<HHI", header, 20) == (1, 2, 48000), header
                assert int.from_bytes(header[34:36], "little") == 16
            assert stat.st_ino == self.inode and stat.st_size >= self.offset, stat
            f.seek(self.offset)
            data = f.read((stat.st_size - self.offset) // 4 * 4)
            self.offset += len(data)
        return data

    def attach(self):
        print(
            self.machine.send_monitor_command(
                "device_add usb-audio,bus=hotplug.0,id=headset,audiodev=sound"
            )
        )
        # Resolve the sole USB device afresh. snd-dummy (capture) and
        # snd-aloop (the old slot) have no USB identity.
        find = "grep -ilx 46f4:0002 /proc/asound/card*/usbid"
        self.machine.wait_until_succeeds(find, timeout=15)
        path = self.machine.succeed(find).strip()
        match = re.fullmatch(r"/proc/asound/card([0-9]+)/usbid", path)
        assert match, path
        self.card = int(match[1])
        self.control = f"controlC{self.card}"
        self.playback = f"pcmC{self.card}D0p"
        self.status = f"/proc/asound/card{self.card}/pcm0p/sub0/status"
        self.machine.wait_until_succeeds(
            f"test -c /dev/snd/{self.control} && test -c /dev/snd/{self.playback}",
            timeout=15,
        )
        self.machine.succeed("udevadm settle")
        for node in (self.control, self.playback):
            self.machine.succeed(
                f"test $(stat -c %U /dev/snd/{node}) = seat-output",
                f"! udevadm info -n /dev/snd/{node} | grep -w uaccess",
            )
        print(self.machine.succeed("cat /proc/asound/cards; ls -l /dev/snd"))
        if self.displaced is not None:
            assert self.card != self.displaced, ("USB did not renumber", self.card)

    def detach(self, *, renumber=False):
        print(self.machine.send_monitor_command("device_del headset"))
        self.machine.wait_until_succeeds(
            f"test ! -e /dev/snd/{self.control} && test ! -e /dev/snd/{self.playback}",
            timeout=15,
        )
        self.machine.succeed("udevadm settle")
        if renumber:
            # Keep the old node numbers occupied by a root-only non-USB card.
            self.displaced = self.card
            self.machine.succeed(
                f"modprobe snd-aloop index={self.card}",
                "udevadm settle",
                f"test -c /dev/snd/{self.playback}",
            )
        self.card = None

    def closed(self):
        if self.card is not None:
            self.machine.succeed(f"grep -x closed {self.status}")
        if self.displaced is not None:
            self.machine.succeed(
                f"grep -x closed /proc/asound/card{self.displaced}/pcm0p/sub0/status"
            )

    def denied(self):
        private = ["pcmC1D0c"]
        if self.displaced is not None:
            private.extend([f"controlC{self.displaced}", f"pcmC{self.displaced}D0p"])
        for account in ("test", "alice", "seat-output"):
            nodes = (
                private
                if account == "seat-output"
                else [*private, self.control, self.playback]
            )
            groups = "--clear-groups" if account == "seat-output" else "--init-groups"
            for node in nodes:
                result, output = self.machine.execute(
                    f"setpriv --reuid={account} --regid={account} {groups} sh -c "
                    f"'exec 3<>/dev/snd/{node}' 2>&1"
                )
                assert result != 0 and "Permission denied" in output, (
                    account,
                    node,
                    result,
                    output,
                )
