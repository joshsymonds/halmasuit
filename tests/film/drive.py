"""Drive one disposable continuity VM. All timing marks use the host clock."""

from datetime import timedelta
import json
import os
from pathlib import Path
import shutil
import time

import phase_b_testscript as boot
import visual


def run(machine, volume, turn=""):
    minute = timedelta(minutes=1)
    out = Path(os.environ["FILM_DIR"])
    mode = "trace" if turn else os.environ.get("FILM_MODE", "login")

    def mark(name):
        with (out / "marks.jsonl").open("a") as log:
            print(json.dumps(dict(event=name, us=time.monotonic_ns() // 1000)), file=log)

    shutil.copyfile(volume, machine.state_dir / "empty0.qcow2")
    machine.start()
    machine.wait_for_console_text(
        r"(?s)\A(?=.*luks_prompt_shown.*centered, self-sized)(?=.*new ask-password request)",
        timeout=timedelta(seconds=90),
    )
    mark("prompt")
    if mode == "boot":
        (out / "record").touch()
        time.sleep(1)
    machine.send_chars("luks-test-unlock-secret", delay=timedelta(milliseconds=90))
    machine.send_key("ret")
    mark("unlock")
    machine.wait_for_unit("multi-user.target")
    machine.succeed("test -b /dev/mapper/test-luks-data")
    renderer = boot.check_renderer_start(
        machine, from_initrd=True, interactive=True, frame_audit=False, timeout=minute
    )
    boot.wait_for_greeter(machine, minute)
    journal = "journalctl -b -u halmasuit -o cat --no-pager"
    machine.wait_until_succeeds(journal + " | grep client_first_frame | grep -F overlay", timeout=minute)
    kind = "shader" if turn == "solid" else "hexrain"
    machine.succeed(journal + f" | grep wallpaper_kind | grep -F {kind}")
    machine.fail("systemctl is-active greetd")
    for action in ("sleep", "shutdown"):
        machine.wait_until_succeeds(
            f"systemd-inhibit --list --no-pager | grep -E 'halmasuit.*{action}.*delay'",
            timeout=timedelta(seconds=30),
        )

    # Real-time lead-in while Quickshell creates the input controls.
    mark("greeter")
    # Both modes validate active scanouts. The trace listener suppresses
    # pixel reads even while the display window is open.
    if mode in ("login", "trace"):
        (out / "record").touch()
    time.sleep(3)
    for field in ("username", "password"):
        mark(field)
        machine.send_chars("test", delay=timedelta(milliseconds=180))
        machine.send_key("ret")
        if field == "username":
            time.sleep(1)
    mark("submit")
    machine.wait_until_succeeds(
        journal + " | grep -F session_client_first_frame", timeout=timedelta(seconds=90)
    )
    mark("session")
    machine.succeed(
        "journalctl -b -u halmasuit-session -o cat | grep -F 'session opened for user test'"
    )
    user = "runuser -u test -- env XDG_RUNTIME_DIR=/run/user/1000 "
    for service in ("halmasuit-niri.service", "dms.service"):
        machine.wait_until_succeeds(user + "systemctl --user is-active " + service, timeout=minute)
    invoke = user + "systemd-run --user --quiet --collect --pipe --wait "
    machine.wait_until_succeeds(
        invoke + "niri msg layers | grep -E 'dms:(bar|dankisland)'", timeout=timedelta(seconds=90)
    )
    mark("bar")
    machine.wait_until_succeeds(invoke + "dms ipc call lock isLocked | grep -x false", timeout=minute)
    mark("desktop")
    time.sleep(4)
    if mode in ("login", "trace"):
        (out / "record").unlink()
        mark("end")
    if mode in ("login", "boot") and not (out / "frames.tsv").stat().st_size:
        raise RuntimeError("No display updates, check listener.log")
    (out / "flips.jsonl").write_text(machine.succeed(
        journal + " | grep -E 'flip cadence|desktop flip gap'"
    ))
    events = visual.introspect_events(machine)
    foreground = [e["to"] for e in events if e["event"] == "foreground_changed"]
    assert foreground == ["greeter", "session"], foreground
    stages = [e["event_name"] for e in events
              if e["event"] == "wallpaper_uniform_applied" and e["uniform"] == "stage"]
    expected = [] if turn == "solid" else ["halmasuit.visual.greeter", "halmasuit.visual.desktop"]
    assert stages == expected, stages
    assert not any(e["event"] == "frame_rendered" for e in events)
    assert boot.check_renderer_start(
        machine, from_initrd=True, interactive=True, frame_audit=False, timeout=minute
    ) == renderer
    if turn:
        machine.wait_until_succeeds(journal + " | grep -F 'turn trace end'", timeout=minute)
        machine.succeed(journal + " | grep -E 'turn flip|turn render|turn trace end' >/tmp/turn.jsonl")
        machine.copy_from_vm("/tmp/turn.jsonl")
        return
    if mode == "login":
        return

    ctl = invoke + "halmasuitctl "
    mark("lock")
    machine.succeed(ctl + "lock | grep -x locked")
    machine.wait_until_succeeds(journal + " | grep -F 'system lock presented'", timeout=minute)
    # The screen is secure before the new greeter accepts keystrokes.
    # Wait for its first buffered overlay, as in the continuity test.
    machine.wait_until_succeeds(
        journal + """ | awk '/greeter_spawned/ {n++} n==2 && /layer-shell commit/ &&
            /"role":"overlay"/ && /"has_buffer":true/ && /"foreground":"Greeter"/ {print}' | grep .""",
        timeout=minute,
    )
    if mode == "unlock":
        (out / "record").touch()
    mark("locked")
    time.sleep(3)
    machine.send_chars("test", delay=timedelta(milliseconds=180))
    mark("reauthenticate")
    machine.send_key("ret")
    machine.wait_until_succeeds(journal + " | grep -F 'resuming session'", timeout=minute)
    machine.wait_until_succeeds(ctl + "status | grep -x unlocked", timeout=minute)
    mark("resumed")
    time.sleep(3)
    assert boot.check_renderer_start(
        machine, from_initrd=True, interactive=True, frame_audit=False, timeout=minute
    ) == renderer
    (out / "through-resume.jsonl").write_text(machine.succeed(
        journal + " | grep -E 'flip cadence|desktop flip gap'"
    ))
    if mode == "boot":
        mark("shutdown")
        machine.shutdown()
    mark("end")
    (out / "record").unlink()
