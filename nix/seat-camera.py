"""One presentation per connection. Never reconnect on behalf of a parked client."""

import os
import pwd
import socket
import struct
import sys

ROUTE = "/run/seat-camera/frames"
CHUNK = 30_720


def approve(connection, expected):
    """Keep this approval alive only while the operator holds the connection."""
    connection.settimeout(5)
    challenge = connection.recv(21)
    if len(challenge) != 20 or struct.unpack_from("=I", challenge)[0] != expected:
        raise SystemExit("No matching camera request")
    connection.sendall(challenge[4:])
    connection.settimeout(None)
    print(f"Camera approved for UID {expected}. Press Ctrl+C to withdraw.", flush=True)
    if connection.recv(1):
        raise SystemExit("Unexpected data on camera approval socket")


def capture(connection):
    if connection.recv(8) != b"request":
        raise SystemExit("No camera grant for this login")
    print(f"Waiting for camera approval for UID {os.getuid()}", file=sys.stderr)
    while True:
        frame = bytearray()
        for _ in range(20):
            packet = connection.recv(CHUNK + 1)
            if not packet:
                return
            if len(packet) != CHUNK:
                raise SystemExit("Invalid camera packet")
            frame.extend(packet)
        sys.stdout.buffer.write(frame)
        sys.stdout.buffer.flush()


def main():
    operator = os.geteuid() == 0
    if operator:
        if len(sys.argv) != 3 or sys.argv[1] != "--approve" or not sys.argv[2].isdecimal():
            raise SystemExit("Supply --approve UID from an administrator terminal")
    elif len(sys.argv) != 1 or sys.stdout.isatty():
        raise SystemExit("Run halmasuit-camera from the presented login")
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as connection:
        connection.connect(ROUTE)
        credentials = connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
        if struct.unpack("=iII", credentials)[1] != pwd.getpwnam("seat-camera").pw_uid:
            raise SystemExit("Unexpected camera provider")
        if operator:
            approve(connection, int(sys.argv[2]))
        else:
            capture(connection)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
    except OSError as error:
        raise SystemExit(f"Camera unavailable ({error})") from None
