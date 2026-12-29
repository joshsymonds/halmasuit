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
    # Leave the blue-to-graphite turn visible through switch-root.
    # Exercise the kernel tail during real rootfs startup traffic.
    machine.wait_for_console_text("rootfs_ready", timeout=timedelta(seconds=60))
    machine.send_key("ctrl-alt-k")
    time.sleep(6)
    machine.send_key("esc")
    pid = phase_b_testscript.check_boot(
        machine, visual, cell_name="hexrain-shader", lukshape="side-volume",
        no_flash_mode="strict", interactive=True, greeter_ready=greeter_ready,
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
    phase_b_testscript.check_firmware_takeover(machine, pid)
    if os.environ.get("HALMASUIT_LAB_CAMERA_SYNC") == "1":
        markers = machine.succeed(
            f"journalctl -b _PID={pid} -o json --no-pager "
            "--grep='camera sync|handoff submit|handoff complete|firmware dissolve|flip cadence' "
            "--output-fields=MESSAGE,_PID,_SYSTEMD_UNIT"
        )
        (out / "journal.json").write_text(markers)
        edges = [
            json.loads(json.loads(line)["MESSAGE"])["fields"]["visible"]
            for line in markers.splitlines() if "camera sync" in line
        ]
        assert edges == [True, False], edges
        windows = [
            json.loads(json.loads(line)["MESSAGE"])["fields"]
            for line in markers.splitlines() if "flip cadence" in line
        ]
        assert windows, "missing completed DRM flip measurements"
        for w in windows:
            elapsed = w["flip_us"] - w["start_us"]
            assert elapsed >= 1_000_000 and 0 < w["max_gap_us"] <= elapsed, w
            assert w["intervals"] > 0 and w["connector"], w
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
    phase_b_testscript.enter(machine, "testpassword")
    machine.wait_until_succeeds(lock + "isLocked | grep -x false", timeout=timedelta(seconds=30))
    mark("Unlock")
    time.sleep(3)
    wayland_handover.assert_lock_cycle(machine.succeed("cat " + wire))
    visual.assert_no_flash_stream(machine)
    mark("Shutdown")
    console = shutdown_testscript.shutdown_and_check(machine, pid, assert_frame_advancement=True)
    assert "halmasuit-niri.service: State 'stop-sigterm' timed out" not in console
