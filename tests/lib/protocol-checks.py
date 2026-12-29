"""Shared by the standalone protocol gates and their single-boot sweep."""

import json
import logging
import re
import shlex
import time

import visual


def invocation(machine, unit):
    value = machine.succeed(f"systemctl show -P InvocationID {shlex.quote(unit)}").strip()
    assert re.fullmatch("[0-9a-f]{32}", value), f"expected one live {unit}, got {value!r}"
    return value


def wait_marker(machine, source, marker):
    machine.wait_until_succeeds(
        f"journalctl -b --no-pager -o cat _SYSTEMD_INVOCATION_ID={source} "
        f"| grep -F -- {shlex.quote(marker)}",
        timeout=30,
    )


class ProtocolLog:
    """Full streams from frame zero. Both journal clocks are guest monotonic µs."""

    def __init__(self, raw, renderer, greeter):
        self.client = []
        self.renderer = []
        self.events = []
        self.frames = []
        for line in raw.splitlines():
            record = json.loads(line)
            source = record["_SYSTEMD_INVOCATION_ID"]
            stamp = int(record["__MONOTONIC_TIMESTAMP"])
            message = record["MESSAGE"]
            if source == greeter:
                self.client.append((stamp, message))
            elif source == renderer:
                self.renderer.append(message)
                # Same nested tracing JSON as visual.introspect_events. Retain
                # the journal timestamp for the commit aggregation assertions.
                if message.startswith("{"):
                    payload = json.loads(message).get("fields", {}).get("json")
                    if payload:
                        event = json.loads(payload)
                        self.events.append(event)
                        if event["event"] == "frame_rendered":
                            self.frames.append(stamp)

    def marker(self, prefix):
        matches = [(t, msg) for t, msg in self.client if msg.startswith(prefix)]
        assert len(matches) == 1, f"expected one {prefix!r}, got {matches}"
        return matches[0]


def sync_subsurface(log):
    # R3: use the client's actual sequence, even if the host was descheduled
    # through a phase. Allow one second for the initial mapping to settle.
    # The count must then stay flat throughout the entire sync-only window.
    prefix = "subsurface-test-client: "
    initial, _ = log.marker(prefix + "initial mapping committed")
    child, _ = log.marker(prefix + "PHASE 2")
    parent, _ = log.marker(prefix + "PHASE 3")
    settled = initial + 1_000_000
    assert settled < child < parent, f"invalid commit timeline: {log.client}"
    assert not any(msg.startswith(prefix + "PHASE 4") for _, msg in log.client), (
        "client exited before parent repaint was verified"
    )
    phase1 = sum(t <= settled for t in log.frames)
    phase2 = sum(t <= parent for t in log.frames)
    assert phase1 > 0 and phase2 == phase1, (
        f"expected stable frame count through sync-only commit, got {phase1} → {phase2}; "
        f"commits={log.client}, frames={log.frames}"
    )
    # The caller polls until the parent has actually triggered a render.
    return len(log.frames) > phase2


def deferred_configure(log):
    # R4: no configure at creation, then one on the first empty commit.
    before, first = log.marker("DEFERRED_CONFIGURE_PHASE1:")
    after, second = log.marker("DEFERRED_CONFIGURE_PHASE2:")
    assert before <= after, (first, second)
    assert first == "DEFERRED_CONFIGURE_PHASE1: configure_received=false", first
    assert second == "DEFERRED_CONFIGURE_PHASE2: configure_received=true", second

    # R6 output enter, R10 dmabuf, R9 presentation (+ actual feedback),
    # and every Phase B global probed by the raw Wayland client.
    for marker in (
        "SURFACE_ENTER_OBSERVED",
        "DMABUF_GLOBAL_BOUND",
        "PRESENTATION_GLOBAL_BOUND",
        "PRESENTATION_FEEDBACK_OBSERVED",
        "VIEWPORTER_GLOBAL_BOUND",
        "FRACTIONAL_SCALE_GLOBAL_BOUND",
        "SINGLE_PIXEL_BUFFER_GLOBAL_BOUND",
        "POINTER_GESTURES_GLOBAL_BOUND",
        "TABLET_MANAGER_GLOBAL_BOUND",
        "XDG_DECORATION_GLOBAL_BOUND",
        "XDG_ACTIVATION_GLOBAL_BOUND",
        "IDLE_INHIBIT_GLOBAL_BOUND",
        "KEYBOARD_SHORTCUTS_INHIBIT_GLOBAL_BOUND",
        "CURSOR_SHAPE_GLOBAL_BOUND",
        "XDG_FOREIGN_GLOBAL_BOUND",
        "XDG_WM_DIALOG_GLOBAL_BOUND",
        "XDG_TOPLEVEL_ICON_GLOBAL_BOUND",
        "WL_DATA_DEVICE_MANAGER_GLOBAL_BOUND",
        "PRIMARY_SELECTION_GLOBAL_BOUND",
        "TEXT_INPUT_GLOBAL_BOUND",
    ):
        _, message = log.marker(marker + ":")
        assert message == f"{marker}: true", message
    return True


def popup(log):
    _, line = log.marker("POPUP_CONFIGURE:")
    match = re.fullmatch(r"POPUP_CONFIGURE: x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)", line)
    assert match, f"malformed popup geometry: {line!r}"
    x, y, width, height = map(int, match.groups())
    print(f"popup at ({x}, {y}), size {width}x{height}")
    assert width > 0 and height > 0, f"zero-size popup: {line}"
    # R5: Smithay can supply valid positioner geometry even when the
    # compositor fails to register the popup. Require its Ok branch too.
    assert any("POPUP_TRACKED:" in msg for msg in log.renderer), (
        "missing successful PopupManager::track_popup in compositor journal"
    )
    return True


CHECKS = {
    "visual-sync-subsurface": ("subsurface-test-client: PHASE 3", sync_subsurface),
    "visual-deferred-configure": ("PRESENTATION_FEEDBACK_OBSERVED:", deferred_configure),
    "visual-popup": ("POPUP_CONFIGURE:", popup),
}


def reset(machine, selector, name):
    # A plain systemctl stop releases DRM and closes the supervisor lease.
    # Drain the whole greeter cgroup and reset both start limits so a
    # crashing case cannot exhaust the next one's service or socket.
    units = "halmasuit.service halmasuit-greeter.socket"
    machine.succeed(f"systemctl stop {units}")
    machine.wait_until_succeeds(
        "test $(systemctl show -P NConnections halmasuit-greeter.socket) = 0 "
        "&& remaining=$(systemctl list-units --no-legend 'halmasuit-greeter@*.service') "
        '&& test -z "$remaining"',
        timeout=30,
    )
    machine.succeed(f"systemctl reset-failed {units}")
    machine.succeed(f"ln -sfn /run/{name} {selector}")
    # Starting the compositor pulls in its ordered greeter socket.
    machine.succeed("systemctl start halmasuit.service")


def check_protocol(machine, name):
    marker, check = CHECKS[name]
    machine.wait_for_unit("halmasuit.service", timeout=60)
    renderer = invocation(machine, "halmasuit.service")
    wait_marker(machine, renderer, "scanout_active")
    wait_marker(machine, renderer, "greeter_spawned")
    greeter = invocation(machine, "halmasuit-greeter@*.service")
    wait_marker(machine, greeter, marker)

    # Matching two values of the same journal field selects their union.
    # Include startup in every audit, even when the client has already mapped.
    deadline = time.monotonic() + 10
    while True:
        raw = machine.succeed(
            "journalctl -b --no-pager --all -o json --output-fields=MESSAGE,_SYSTEMD_INVOCATION_ID "
            f"_SYSTEMD_INVOCATION_ID={renderer} _SYSTEMD_INVOCATION_ID={greeter}"
        )
        log = ProtocolLog(raw, renderer, greeter)
        if check(log):
            break
        assert time.monotonic() < deadline, "no render after parent commit"
        time.sleep(0.1)

    # Reject crashes/retries, even if the replacement logged valid markers.
    assert invocation(machine, "halmasuit.service") == renderer, "compositor restarted"
    assert invocation(machine, "halmasuit-greeter@*.service") == greeter, "greeter replaced"
    machine.succeed("test $(systemctl show -P NRestarts halmasuit.service) = 0")
    assert any(
        e["event"] == "phase_entered" and e["phase"] == "scanout_active"
        for e in log.events
    ), "no scanout_active phase in compositor events"
    spawns = [e["pid"] for e in log.events if e["event"] == "greeter_spawned"]
    assert len(spawns) == 1, f"expected a single greeter, got {spawns}"
    machine.succeed(f"test /proc/{spawns[0]}/exe -ef /run/{name}")
    visual.assert_no_flash_stream(machine, events=log.events)


def run_protocols(machine, subtest, selector, cases):
    machine.start()
    machine.wait_for_unit("multi-user.target")
    failures = []
    for index, name in enumerate(cases):
        try:
            with subtest(name):
                if index:
                    reset(machine, selector, name)
                check_protocol(machine, name)
        except Exception as error:
            # Let the driver record the failed subtest, then run the rest.
            logging.getLogger("visual-protocols").exception("%s failed", name)
            failures.append(f"{name}: {error}")
    if failures:
        raise AssertionError("\n".join(failures))
