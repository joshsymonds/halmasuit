"""Exercise logind suspend and wake a Q35 guest through QMP."""

import time


def suspend_and_wake(machine):
    """Require ACPI S3, a successful kernel resume and logind completion."""
    qmp = machine.qmp_client
    shell = machine.shell
    if qmp is None or shell is None:
        raise RuntimeError("suspend requires a connected NixOS QEMU test VM")

    # A failed sleep request also produces PrepareForSleep(false). Check
    # both kernel counters and monitor events for this exact transition.
    stats = "/sys/power/suspend_stats"
    machine.succeed("grep -F '[deep]' /sys/power/mem_sleep")
    before = int(machine.succeed(f"cat {stats}/success"))
    failed = int(machine.succeed(f"cat {stats}/fail"))
    cursor = machine.succeed(
        "journalctl -b -n1 --show-cursor -o cat | sed -n 's/^-- cursor: //p'"
    ).strip()
    assert cursor
    qmp.send("query-status")
    list(qmp.events())

    # Return control to the host before freezing the guest's shell. Only
    # send the hardware wake after QEMU confirms the suspended state.
    machine.succeed("systemd-run --on-active=2s systemctl suspend")
    deadline = time.monotonic() + 25
    while (status := qmp.send("query-status")["return"])["status"] != "suspended":
        if time.monotonic() >= deadline:
            raise RuntimeError(f"S3 not reached: {status}, {list(qmp.events())}")
        time.sleep(0.1)
    print("QEMU confirmed S3, sending wake")
    qmp.send("system_wakeup")
    deadline = time.monotonic() + 15
    events = []
    while "WAKEUP" not in events:
        status = qmp.send("query-status")
        events.extend(event["event"] for event in qmp.events())
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Guest did not wake: {status}, {events}")
        time.sleep(0.1)
    print(f"Wake events {events}, status {status}")
    assert [name for name in events if name in ("SUSPEND", "WAKEUP")] == [
        "SUSPEND",
        "WAKEUP",
    ]

    # Also bound the host read in case a resumed guest stalls.
    previous = shell.gettimeout()
    shell.settimeout(20)
    try:
        machine.wait_until_succeeds(
            f"journalctl -b -u systemd-logind --after-cursor='{cursor}' -o cat "
            """| grep -Fx "Operation 'suspend' finished." """,
            timeout=20,
        )
        machine.succeed(
            f"grep -x {before + 1} {stats}/success", f"grep -x {failed} {stats}/fail"
        )
    finally:
        shell.settimeout(previous)
