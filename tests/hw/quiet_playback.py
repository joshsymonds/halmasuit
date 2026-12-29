"""Compare a private PipeWire ALSA sink with the lab adapter and PCM writer.

Run via quiet-playback.sh. There is no broker or session grant in this test.
"""

import json
import math
import os
import socket
import struct
import subprocess
import sys
import time
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace

import playback_metrics


def launch(stack, *command, **kw):
    child = subprocess.Popen(command, **kw)

    def cleanup():
        if child.poll() is None:
            child.terminate()
            child.wait(timeout=3)

    stack.callback(cleanup)
    return child


def signal(seconds):
    # 16 / 32768 peak, with a single 300 ms burst. The rest is silence.
    period = 14400
    result = bytearray(seconds * 48000 * 4)
    for i in range(period):
        level = round(
            16
            * math.sin(math.tau * 440 * i / 48000)
            * math.sin(math.pi * i / period) ** 2
        )
        struct.pack_into("<hh", result, (264000 + i) * 4, level, level)
    return result


def attach(stack, binaries):
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as listener:
        listener.bind("/run/seat-playback/pcm")
        listener.listen(1)
        listener.settimeout(4)
        adapter = launch(stack, binaries / "halmasuit-audio")
        conn, _ = listener.accept()
        with conn:
            conn.settimeout(4)
            creds = struct.unpack(
                "3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            )
            if creds[:2] != (adapter.pid, os.getuid()):
                raise RuntimeError("unexpected adapter")
            conn.sendall(b"=")
            if conn.recv(2) != b"+":
                raise RuntimeError("adapter handshake failed")
            conn.settimeout(None)
            output = launch(stack, binaries / "quiet-output", stdin=conn)
    return adapter, output


def trial(stack, arm, card, seconds):
    home = Path(os.environ["RUNTIME_DIRECTORY"])
    if (
        os.getuid() == 0
        or home.stat().st_mode & 0o077
        or not home.samefile("/run/seat-playback")
    ):
        raise RuntimeError("expected a private test unit")
    os.environ.update(
        HOME=str(home), XDG_RUNTIME_DIR=str(home), XDG_CONFIG_HOME=str(home / ".config")
    )
    native = arm == "native"
    factory = (
        "factory.name = support.null-audio-sink"
        if native
        else (
            f'factory.name = api.alsa.pcm.sink api.alsa.path = "hw:{card},0" api.alsa.soft-mixer = true'
        )
    )
    conf = home / ".config/pipewire/pipewire.conf.d"
    conf.mkdir(parents=True)
    (conf / "lab.conf").write_text(
        f"""
context.objects = [
  {{ factory = adapter args = {{
    {factory}
    node.name = lab-sink
    media.class = Audio/Sink
    audio.format = S16LE
    audio.channels = 2
    audio.rate = 48000
    audio.position = [ FL FR ]
  }} }}
]
"""
    )
    adapter = output = None
    raw = home / "signal.raw"
    raw.write_bytes(signal(seconds + 9))
    server = launch(stack, "pipewire")
    for _ in range(80):
        if (home / "pipewire-0").exists():
            break
        time.sleep(0.05)
    manager = launch(stack, "wireplumber", "-p", "policy")
    # Let the policy manager retire its temporary startup workers.
    time.sleep(16)
    pids = {"pipewire": server.pid, "wireplumber": manager.pid}
    if native:
        adapter, output = attach(stack, Path(__file__).parent)
        pids.update(adapter=adapter.pid, output=output.pid)
    time.sleep(0.5)
    with raw.open("rb") as source:
        player = launch(
            stack,
            "pw-play",
            "--target=lab-sink",
            "--latency=10ms",
            "--raw",
            "--format=s16",
            "--rate=48000",
            "--channels=2",
            "-",
            stdin=source,
        )
    pids["player"] = player.pid
    time.sleep(1)
    subprocess.run(["pw-top", "-b", "-n", "2"], timeout=3, check=True)
    # Let transient client threads from pw-top retire before sampling.
    time.sleep(3)
    status = Path("/proc/asound") / card / "pcm0p/sub0/status"
    params = status.with_name("hw_params").read_text()
    print(arm, params, status.read_text(), flush=True)
    if "channels: 2" not in params or "rate: 48000 " not in params:
        raise RuntimeError("unexpected hardware configuration")
    measurements = playback_metrics.measure(
        SimpleNamespace(card=card, phase="play", seconds=seconds), pids
    )
    print(json.dumps({"arm": arm, **measurements}), flush=True)
    if player.wait(timeout=8) != 0:
        raise RuntimeError("player failed")
    if adapter is not None and output is not None:
        adapter.terminate()
        adapter.wait(timeout=3)
        if output.wait(timeout=3) != 0:
            raise RuntimeError("output failed")


if __name__ == "__main__":
    with ExitStack() as pool:
        trial(pool, sys.argv[1], sys.argv[2], int(sys.argv[3]))
