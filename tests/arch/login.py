"""Run in the booted Arch guest with the packaged greeter, PAM and Niri."""

import json
import os
import pwd
import subprocess
import tempfile
from pathlib import Path

import visual


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def property_of(unit, key):
    return output("systemctl", "show", "--value", "-p", key, unit)


def renderer():
    pid = int(property_of("halmasuit.service", "MainPID"))
    assert pid > 0
    assert property_of("halmasuit.service", "NRestarts") == "0"
    proc = Path(f"/proc/{pid}")
    account = pwd.getpwnam("halmasuit-compositor")
    assert proc.stat().st_uid == account.pw_uid != 0
    tasks = list((proc / "task").glob("*/status"))
    assert tasks
    for task in tasks:
        flags = dict(line.split(":", 1) for line in task.read_text().splitlines())
        for key in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"):
            assert int(flags[key], 16) == 0, (task, key)
    return pid


def auth(password, expected):
    greeter = pwd.getpwnam("halmasuit-greeter")
    with tempfile.NamedTemporaryFile(dir="/run") as secret:
        secret.write(password.encode())
        secret.flush()
        os.fchown(secret.fileno(), greeter.pw_uid, greeter.pw_gid)
        # The fixture client writes every wire message to stdout.
        result = subprocess.run(
            [
                "setpriv",
                "--reuid",
                greeter.pw_name,
                "--regid",
                str(greeter.pw_gid),
                "--init-groups",
                "/usr/local/bin/halmasuit-vm-client",
                "full-auth",
                "/run/halmasuit/greetd.sock",
                "test",
                "--password-file",
                secret.name,
                "--cmd",
                "/usr/bin/halmasuit-niri-session",
                "--timeout",
                "60",
            ],
            check=False,
            stdout=subprocess.DEVNULL,
        )
    assert result.returncode == expected, (result.returncode, expected)


def verify(events, phase):
    transitions = [e["to"] for e in events if e["event"] == "foreground_changed"]
    assert transitions == ["greeter", "session"], transitions
    names = [e["event"] for e in events]
    swap = names.index("foreground_changed", names.index("foreground_changed") + 1)
    for key in ("session_opened", "session_client_first_frame"):
        assert names.count(key) == 1 and names.index(key) < swap, key
    assert "session_ended" not in names
    ids = [e["frame_id"] for e in events if e["event"] == "frame_rendered"]
    phases = [e["phase"] for e in events if e["event"] == "phase_entered"]
    assert phases.count("scanout_active") == 1, phases
    if phase == "early":
        boundary = [
            p
            for p in phases
            if p in {"initramfs_init", "scanout_active", "rootfs_ready"}
        ]
        assert boundary == ["initramfs_init", "scanout_active", "rootfs_ready"], phases
    else:
        assert "initramfs_init" not in phases, phases
    if phase == "audit":
        visual.assert_no_flash_stream(None, events=events)
        assert ids == list(range(len(ids))), "missing or duplicate frame IDs"
        assert "frame_rendered" in names[:swap] and "frame_rendered" in names[swap:]
    else:
        assert not ids, "production compositor shipped frame_audit"


def login(journal, phase):
    account = json.loads(Path("user.json").read_text())
    events = []
    pids = set()
    before = None
    swapped = False
    for line in journal:
        entry = json.loads(line)
        message = entry.get("MESSAGE")
        if not isinstance(message, str) or not message.startswith("{"):
            continue
        inner = json.loads(message).get("fields", {}).get("json")
        if not inner:
            continue
        event = json.loads(inner)
        events.append(event)
        pids.add(int(entry["_PID"]))
        name = event["event"]
        if name == "client_first_frame" and event["role"] == "overlay":
            assert before is None
            before = renderer()
            print(f"Greeter painted, renderer PID {before}")
            auth("invalid-" + account["password"], 2)
            auth(account["password"], 0)
        if name == "foreground_changed" and event["to"] == "session":
            assert before is not None
            swapped = True
        if swapped and (phase != "audit" or name == "frame_rendered"):
            break
    assert swapped
    assert pids == {before}, f"renderer PID changed during {phase} boot: {pids}"
    print(f"{phase} boot, renderer PID {before}, {len(events)} events")
    verify(events, phase)
    sessions = output("loginctl", "show-user", "test", "-p", "Sessions", "--value")
    assert any(
        output("loginctl", "show-session", sid, "-p", "Service", "--value")
        == "halmasuit"
        for sid in sessions.split()
    ), sessions
    pid = int(output("pgrep", "-x", "-u", "test", "niri"))
    proc = Path(f"/proc/{pid}")
    assert (proc / "exe").resolve() == Path("/usr/lib/halmasuit/bin/niri")
    assert proc.stat().st_uid == proc.stat().st_gid == account["uid"]
    after = renderer()
    assert before == after, (before, after)
    print(f"PASS renderer PID {after}, Niri PID {pid}, PAM sessions {sessions}")


if __name__ == "__main__":
    if not __debug__ or not Path("/dev/disk/by-id/virtio-hs-input").is_block_device():
        raise SystemExit("requires unoptimized Python in the test VM")
    with subprocess.Popen(
        ["journalctl", "-b", "-u", "halmasuit", "-o", "json", "--follow", "--no-tail"],
        text=True,
        stdout=subprocess.PIPE,
    ) as stream:
        try:
            login(stream.stdout, Path("phase").read_text().strip())
        finally:
            stream.terminate()
