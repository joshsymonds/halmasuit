"""Drive one disposable continuity VM. All timing marks use the host clock."""

from datetime import timedelta
import json
import os
from pathlib import Path
import shutil
import time

import phase_b_testscript as boot
import visual


def run(machine, volume):
    minute = timedelta(minutes=1)
    out = Path(os.environ["FILM_DIR"])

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
    machine.succeed(journal + " | grep wallpaper_kind | grep -F hexrain")
    machine.fail("systemctl is-active greetd")
    for action in ("sleep", "shutdown"):
        machine.wait_until_succeeds(
            f"systemd-inhibit --list --no-pager | grep -E 'halmasuit.*{action}.*delay'",
            timeout=timedelta(seconds=30),
        )

    # Real-time lead-in while Quickshell creates the input controls.
    mark("greeter")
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
    (out / "record").unlink()
    mark("end")
    if not (out / "frames.tsv").stat().st_size:
        raise RuntimeError("No display updates, check listener.log")
    (out / "flips.jsonl").write_text(machine.succeed(
        journal + " | grep -E 'flip cadence|desktop flip gap'"
    ))
    events = visual.introspect_events(machine)
    foreground = [e["to"] for e in events if e["event"] == "foreground_changed"]
    assert foreground == ["greeter", "session"], foreground
    stages = [e["event_name"] for e in events
              if e["event"] == "wallpaper_uniform_applied" and e["uniform"] == "stage"]
    assert stages == ["halmasuit.visual.greeter", "halmasuit.visual.desktop"], stages
    assert not any(e["event"] == "frame_rendered" for e in events)
    assert boot.check_renderer_start(
        machine, from_initrd=True, interactive=True, frame_audit=False, timeout=minute
    ) == renderer
