"""Shared NixOS test driver for the physical overlay and Compositor1."""

import json
import logging
import re
import shlex
from datetime import timedelta

OPEN = "OVERLAY_OPEN: diagnostic content composed"
CLOSE = "OVERLAY_CLOSE: diagnostic overlay hidden"
IDLE_TEXT = (
    "halmasuit diagnostic overlay\n(esc to close)\n\n"
    "phase:  scanout_active\nbroker: not_connected\n"
)


def invocation(unit):
    value = machine.succeed(f"systemctl show -p InvocationID --value {unit}").strip()
    assert re.fullmatch("[0-9a-f]{32}", value), (unit, value)
    return value


def cursor():
    # Flush pending messages before drawing a boundary for each input/action.
    machine.succeed("journalctl --sync")
    last = machine.succeed("journalctl -b -n 1 --no-pager -o json")
    return json.loads(last)["__CURSOR"]


def journal(instance, after=None):
    command = "journalctl -b --no-pager -o cat"
    if after is not None:
        command += f" --after-cursor={shlex.quote(after)}"
    return f"{command} _SYSTEMD_INVOCATION_ID={instance}"


def wait_for_marker(instance, marker, *, after=None, timeout=30):
    return machine.wait_until_succeeds(
        f"{journal(instance, after)} | grep -F {shlex.quote(marker)}",
        timeout=timeout,
    )


def wait_for_message(instance, message, after, timeout=30):
    matches = wait_for_marker(instance, message, after=after, timeout=timeout)
    fields = json.loads(matches)["fields"]
    assert fields["message"] == message, fields
    return fields


def records(instance):
    for line in machine.succeed(journal(instance)).splitlines():
        # Bootstrap and library diagnostics can be plain text.
        if line.startswith("{"):
            yield json.loads(line)


def check_lifecycle(instance):
    events = [
        json.loads(record["fields"]["json"])
        for record in records(instance)
        if record.get("target") == "halmasuit::event"
    ]
    assert any(e["event"] == "greeter_spawned" for e in events), events
    phases = [e["phase"] for e in events if e["event"] == "phase_entered"]
    # Rootfs-only boot ends here. Never filter out an unknown last phase.
    assert phases and phases[-1] == "scanout_active", phases
    return phases[-1]


def diagnostic_overlay(instance):
    # P4. Headless scanout is black. Exercise real evdev/libinput and
    # check the length of the restricted text on the open record itself.
    before_chord = cursor()
    machine.send_key("ctrl-alt-shift-esc")
    try:
        opened = wait_for_message(instance, OPEN, before_chord)
        assert opened["content_len"] == len(IDLE_TEXT) > 0, opened
    finally:
        # Dismiss even if the length check fails before the D-Bus case.
        before_esc = cursor()
        machine.send_key("esc")
    wait_for_message(instance, CLOSE, before_esc)

    # Reject extra toggles, including a close between the chord and bare Esc.
    fields = [r.get("fields", {}) for r in records(instance)]
    edges = [f["message"] for f in fields if f.get("message") in (OPEN, CLOSE)]
    assert edges == [OPEN, CLOSE], edges
    lengths = [f["content_len"] for f in fields if "content_len" in f]
    assert lengths == [len(IDLE_TEXT)], lengths


GDBUS = (
    "gdbus call --system --dest org.halmasuit.Compositor1 "
    "--object-path /org/halmasuit/Compositor1 --method org.halmasuit.Compositor1."
)
PUBLIC = (
    "runuser -u test -- busctl --system --json=short call org.halmasuit.Compositor1 "
    "/org/halmasuit/Compositor1 org.halmasuit.Compositor1 "
)


def counter(method):
    reply = machine.succeed(GDBUS + method).strip()
    match = re.fullmatch(r"\(uint64 (\d+),\)", reply)
    assert match, (method, reply)
    return int(match[1])


def assert_advances(method, first):
    print(f"Waiting for {method} to advance past {first}")
    retry(lambda _: counter(method) > first, timeout=timedelta(seconds=15))
    second = counter(method)
    assert second > first, (method, first, second)
    print(f"{method} advanced from {first} to {second}")


def check_windows():
    # P7. Bracket the public call with the real, sole foreground window.
    # Even root gets empty metadata slots. The PID comes from SO_PEERCRED.
    pid = int(
        machine.succeed("systemctl show -p MainPID --value test-toplevel.service")
    )
    assert pid > 0, pid
    expected = f"([(uint32 {pid}, '', '')],)"
    root = machine.succeed(GDBUS + "ListWindows").strip()
    assert root == expected, (root, expected)
    public = json.loads(machine.succeed(PUBLIC + "ListWindows"))
    assert public["type"] == "a(uss)" and public["data"] == [[]], public
    root = machine.succeed(GDBUS + "ListWindows").strip()
    assert root == expected, (root, expected)


def compositor1_dbus(instance):
    machine.wait_until_succeeds(GDBUS + "GetUptime", timeout=30)
    # A positive counter alone could come entirely from the previous case.
    first = counter("GetFrameCounter")
    before_client = cursor()
    machine.succeed("systemctl start test-toplevel.service")
    client = invocation("test-toplevel.service")
    wait_for_message(
        instance,
        "xdg_toplevel mapped as fullscreen foreground",
        before_client,
        timeout=60,
    )
    wait_for_marker(
        client, "toplevel-test-client: painted", after=before_client, timeout=60
    )
    assert_advances("GetFrameCounter", first)

    phase = check_lifecycle(instance)
    root_phase = machine.succeed(GDBUS + "GetPhase").strip()
    assert root_phase == f"('{phase}',)", (root_phase, phase)
    public_phase = json.loads(machine.succeed(PUBLIC + "GetPhase"))
    assert public_phase["data"] == [phase], (public_phase, phase)
    broker = machine.succeed(GDBUS + "GetBrokerStatus").strip()
    assert broker == "('not_connected',)", broker
    state = machine.succeed("systemctl show -P ActiveState halmasuit-session.service")
    assert state.strip() == "inactive", state

    check_windows()
    assert invocation("test-toplevel.service") == client
    assert_advances("GetUptime", counter("GetUptime"))


def run(names):
    checks = {
        "diagnostic-overlay": diagnostic_overlay,
        "compositor1-dbus": compositor1_dbus,
    }
    machine.start()
    machine.wait_for_unit("multi-user.target")
    # The driver rethrows subtest errors. Keep each traceback and fail
    # the check after every selected gate has had a chance to run.
    failures = []
    for name in names:
        try:
            with subtest(name):
                machine.wait_for_unit("halmasuit.service")
                instance = invocation("halmasuit.service")
                wait_for_marker(instance, "scanout_active")
                wait_for_marker(instance, "greeter_spawned")
                check_lifecycle(instance)
                checks[name](instance)
                assert invocation("halmasuit.service") == instance, (
                    "compositor restarted"
                )
        except Exception as exc:
            logging.getLogger("observability").exception(
                "Failed observability gate %s", name
            )
            exc.add_note(name)
            failures.append(exc)
    if failures:
        raise ExceptionGroup("Observability gates failed", failures)
