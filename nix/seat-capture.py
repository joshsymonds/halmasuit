"""One requested stream for this login. Never reconnect or renew consent."""

import os
import pwd
import socket
import struct
import sys

# Each camera frame spans 20 packets. Audio is one 10 ms packet.
SOURCES = {
    "camera": ("seat-camera", "frames", 30_720, 20, "C"),
    "microphone": ("seat-mic", "pcm", 960, 1, "M"),
}


def capture(source):
    service, route, size, count, key = SOURCES[source]
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as peer:
        peer.connect(f"/run/{service}/{route}")
        credentials = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
        if struct.unpack("=iII", credentials)[1] != pwd.getpwnam(service).pw_uid:
            raise SystemExit("Unexpected capture provider")
        if peer.recv(8) != b"request":
            raise SystemExit("No capture grant for this login")
        print(
            f"Use Ctrl+Alt+Shift+{key} to share the {source} with this login or stop sharing.",
            file=sys.stderr,
        )
        while True:
            frame = bytearray()
            for _ in range(count):
                packet = peer.recv(size + 1)
                if not packet:
                    return
                if len(packet) != size:
                    raise SystemExit("Invalid capture packet")
                frame.extend(packet)
            sys.stdout.buffer.write(frame)
            sys.stdout.buffer.flush()


if __name__ == "__main__":
    if os.geteuid() == 0 or sys.stdout.isatty() or sys.argv[1:] not in (["camera"], ["microphone"]):
        raise SystemExit("Use the desktop capture command")
    try:
        capture(sys.argv[1])
    except KeyboardInterrupt:
        pass
    except OSError as error:
        raise SystemExit(f"Capture unavailable ({error})") from None
