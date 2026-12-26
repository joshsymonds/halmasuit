"""One uninterrupted compositor recording, including both root pivots."""

from datetime import timedelta
import json
import os
from pathlib import Path
import shutil
import time

import phase_b_testscript
import shutdown_testscript
import visual
import wayland_handover


def export_firmware(film):
    source = Path(os.environ["HALMASUIT_CAPTURE_RUN"]) / "firmware"
    dest = film / "firmware"
    # Only the BGRT and its screen dimensions belong in the guest.
    (dest / "boot_params").mkdir(parents=True)
    params = bytearray(4096)
    params[0x12:0x16] = (source / "boot_params/data").read_bytes()[0x12:0x16]
    (dest / "boot_params/data").write_bytes(params)
    for name in ("image", "type", "status", "xoffset", "yoffset"):
        bgrt = Path("acpi/bgrt") / name
        (dest / bgrt).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / bgrt, dest / bgrt)


def run(machine, dms, niri, volume):
    out = Path(os.environ["HALMASUIT_CAPTURE_DIR"])
    film = Path(machine.shared_dir) / "film"
    export_firmware(film)
    shutil.copyfile(volume, machine.state_dir / "empty0.qcow2")
    try:
        record(machine, dms, niri, out)
    except Exception:
        # The guest can still be writing until the driver cleans up.
        # Preserve the partial capture without removing its live files.
        if (film / "frames").exists():
            shutil.copytree(film / "frames", out / "frames")
        raise
    shutil.move(film / "frames", out / "frames")


def record(machine, dms, niri, out):
    def enter(text):
        # QEMU sendkey holds a key across frames. Slow guest readbacks can
        # delay the release past Qt's repeat timer. Deliver a tap in one
        # input batch, with normal inter-key spacing and a real keyboard.
        for key in [*text, "ret"]:
            events = [
                {"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": key}}}
                for down in (True, False)
            ]
            machine.qmp_client.send("input-send-event", {"events": events})
            time.sleep(0.14)

    def mark(name):
        uptime = machine.succeed("cut -d' ' -f1 /proc/uptime").strip()
        with (out / "chapters.jsonl").open("a") as log:
            print(json.dumps({"chapter": name, "seconds": float(uptime)}), file=log)

    def greeter_ready(machine):
        # The transparent greeter never produces a static scene hash.
        machine.wait_until_succeeds(
            "journalctl -b -o cat | grep 'client_first_frame.*overlay'", timeout=timedelta(seconds=45)
        )
        mark("Login")
        time.sleep(4)

    machine.start()
    machine.wait_for_console_text("luks_prompt_shown", timeout=timedelta(seconds=60))
    # ask-password can precede the map event. The console reads forward only.
    time.sleep(2)
    machine.send_chars("luks-test-unlock-secret", delay=timedelta(milliseconds=80))
    machine.send_key("ret")
    machine.wait_for_console_text("key size 512 bits for device /dev/vdb", timeout=timedelta(seconds=60))
    # Exercise the outer compositor's console while the desktop is
    # still starting. Real boot traffic should advance the kernel tail.
    machine.send_key("ctrl-alt-k")
    time.sleep(6)
    machine.send_key("esc")
    pid = phase_b_testscript.check_boot(
        machine, visual, cell_name="hexrain-shader", lukshape="side-volume",
        no_flash_mode="strict", interactive=True, greeter_ready=greeter_ready, enter=enter,
    )

    # The bus records the caller's identity at connect time. Both names
    # must be registered after the compositor drops privileges.
    uid = machine.succeed(f"awk '/^Uid:/ {{ print $3 }}' /proc/{pid}/status").strip()
    assert uid != "0"
    for name in ("org.halmasuit.Compositor1", "org.halmasuit"):
        owner = machine.succeed(
            "busctl --system call org.freedesktop.DBus /org/freedesktop/DBus "
            f"org.freedesktop.DBus GetConnectionUnixUser s {name}"
        )
        assert owner.strip() == f"u {uid}", (name, owner)
    boot = machine.succeed(f"journalctl -b _PID={pid} -o cat | grep -F 'firmware dissolve'")
    assert boot.count("firmware dissolve started") == 1, boot
    assert boot.count("firmware dissolve finished") == 1, boot
    updates = machine.succeed(
        f"journalctl -b _PID={pid} -o cat | grep KERNEL_LOG_UPDATE"
    )
    assert updates.count("Some(") >= 2, updates
    machine.succeed(f"journalctl -b _PID={pid} -o cat | grep OVERLAY_CLOSE")
    user = "systemd-run --user -M alice@ --quiet --pipe --wait --collect "
    lock = user + dms + " ipc call lock "
    # DMS gives the bar its own namespace. A generic Quickshell surface
    # can be the wallpaper or a popup and says nothing about the bar.
    layers = user + niri + " msg layers"
    # Report a broken IPC command immediately, before waiting for DMS.
    machine.succeed(layers)
    machine.wait_until_succeeds(layers + " | grep -E 'dms:(bar|dankisland)'", timeout=timedelta(seconds=90))
    print(machine.succeed(layers))
    machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=timedelta(seconds=45))
    mark("Desktop")
    time.sleep(3)
    machine.succeed(lock + "lock")
    machine.wait_until_succeeds(lock + "isLocked | grep -x true", timeout=timedelta(seconds=30))
    # The locker can report locked while only the host wallpaper is
    # visible. Wait for keyboard enter on the actual lock surface.
    runtime = machine.succeed("id -u alice").strip()
    wire = f"/run/user/{runtime}/dms.wire"
    machine.wait_until_succeeds(
        r"""awk -F', ' '/get_lock_surface\(/ { surface=$2 }
            /^wl_keyboard.*\.enter\(/ && surface && $2 == surface { ready=1 }
            END { exit !ready }' """ + wire, timeout=timedelta(seconds=30)
    )
    mark("Lock")
    time.sleep(3)
    enter("testpassword")
    machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=timedelta(seconds=30))
    mark("Unlock")
    time.sleep(3)
    wayland_handover.assert_lock_cycle(machine.succeed("cat " + wire))
    visual.assert_no_flash_stream(machine)
    mark("Shutdown")
    console = shutdown_testscript.shutdown_and_check(machine, pid, assert_frame_advancement=True)
    assert "halmasuit-niri.service: State 'stop-sigterm' timed out" not in console
