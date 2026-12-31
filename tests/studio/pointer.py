"""A persistent virtual pointer on the presentation fixture's private Sway socket."""

import socket
import struct
import time
from contextlib import contextmanager


@contextmanager
def pointer(root, display, width, height):
    if display.parent != root or not display.is_socket() or display.is_symlink():
        raise ValueError("Expected the socket of this disposable display")

    with socket.socket(socket.AF_UNIX) as wire:
        wire.settimeout(4)
        wire.connect(str(display))

        def words(*args):
            return struct.pack(f"={len(args)}I", *args)

        def send(obj, opcode, payload=b""):
            wire.sendall(words(obj, (8 + len(payload)) << 16 | opcode) + payload)

        send(1, 1, words(2))  # wl_display.get_registry
        send(1, 0, words(3))  # wl_display.sync
        bound = False
        while True:
            sender, opcode, size = struct.unpack("=IHH", wire.recv(8, socket.MSG_WAITALL))
            data = wire.recv(size - 8, socket.MSG_WAITALL)
            if sender == 3:
                break
            if sender == 2 and opcode == 0:
                length = struct.unpack_from("=I", data, 4)[0]
                if data[8:7 + length] == b"zwlr_virtual_pointer_manager_v1":
                    send(2, 0, data[:-4] + words(1, 4))
                    bound = True
        if not bound:
            raise RuntimeError("Sway did not advertise the virtual pointer")
        send(4, 0, words(0, 5))

        def event(opcode, *values):
            send(5, opcode, words(int(time.monotonic() * 1000) % 2**32, *values))
            send(5, 4)  # frame
            time.sleep(0.12)

        def click(x, y):
            event(1, x, y, width, height)
            event(2, 272, 1)
            event(2, 272, 0)

        yield click
