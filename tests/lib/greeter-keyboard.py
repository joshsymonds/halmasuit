"""Production keyboard VM contracts, also run individually by their flake checks."""

import logging
import re
import time


def invocation(machine, unit):
    # Reject absent or multiple greeter instances. Each socket activation
    # runs its own supervisor, whose journal stream the clients inherit.
    value = machine.succeed(f"systemctl show -P InvocationID '{unit}'").strip()
    assert re.fullmatch(r"[0-9a-f]{32}", value), f"{unit} invocation: {value!r}"
    return value


def journal(invocation_id):
    return f"journalctl -b -o cat --no-pager _SYSTEMD_INVOCATION_ID={invocation_id}"


def check_input(machine, clients):
    # Wait for wl_keyboard and focus before injecting real QEMU evdev keys.
    for event in ("keyboard capability acquired", "keyboard enter"):
        machine.wait_until_succeeds(
            f"{clients} | grep -Fx 'layer-shell-test-client: {event}'", timeout=30
        )
    for _ in range(5):
        machine.send_key("a")
        time.sleep(0.4)
    machine.wait_until_succeeds(
        f"{clients} | grep -Fx 'layer-shell-test-client: key press keysym=0x61'",
        timeout=30,
    )


TYPED = "abcdefghijklmnopqrst"
TAGGED = r"layer-shell-test-client\[(A|B)\]: "


def assert_focus(lines):
    # Read both clients' enters and presses from the same journal snapshot.
    presses = {"A": [], "B": []}
    entered = set()
    for line in lines:
        match = re.match(TAGGED, line)
        if not match:
            continue
        tag = match[1]
        event = line[match.end() :]
        if event == "keyboard enter":
            entered.add(tag)
        elif event.startswith("key press"):
            key = re.fullmatch(r"key press keysym=0x([0-9a-f]+)", event)
            assert key, f"malformed press: {line!r}"
            presses[tag].append(int(key[1], 16))

    print(f"halmasuit-greeter-focus: presses {presses}, entered {entered}")
    assert len(entered) == 1, f"expected one focused greeter surface, got {entered}"
    focused = next(iter(entered))
    other = "B" if focused == "A" else "A"
    assert not presses[other], f"keys split between greeter surfaces: {presses}"
    assert presses[focused] == [ord(c) for c in TYPED], f"wrong keysyms: {presses}"


def check_focus(machine, clients):
    for tag in ("A", "B"):
        for event in ("painted", "keyboard capability acquired"):
            machine.wait_until_succeeds(
                f"{clients} | grep -F 'layer-shell-test-client[{tag}]: {event}'",
                timeout=60,
            )
    machine.wait_until_succeeds(
        f"{clients} | grep -E '{TAGGED}keyboard enter'", timeout=30
    )
    machine.send_chars(TYPED)
    machine.wait_until_succeeds(
        f"test $({clients} | grep -cE '{TAGGED}key press keysym=') -ge {len(TYPED)}",
        timeout=60,
    )
    assert_focus(machine.succeed(clients).splitlines())


def restart_for(machine, name):
    # Release DRM and wait for PID 1 to retire the entire previous greeter
    # tree before changing the fixture. A failed first start can hit the
    # service's restart limit, which must not block the next contract.
    machine.succeed("systemctl stop halmasuit.service")
    machine.wait_until_succeeds(
        "test $(systemctl show -P NConnections halmasuit-greeter.socket) = 0",
        timeout=30,
    )
    machine.succeed(
        "systemctl reset-failed halmasuit.service",
        f"echo {name} > /run/greeter-contract",
        "chmod 0644 /run/greeter-contract",
        "systemctl start halmasuit.service",
    )


def run_contracts(machine, subtest, names):
    checks = {"halmasuit-input": check_input, "halmasuit-greeter-focus": check_focus}
    machine.start()
    machine.wait_for_unit("multi-user.target")
    failures = []
    seen = set()
    for index, name in enumerate(names):
        try:
            with subtest(name):
                if index:
                    restart_for(machine, name)
                machine.wait_for_unit("halmasuit.service")
                renderer = invocation(machine, "halmasuit.service")
                machine.wait_until_succeeds(
                    f"{journal(renderer)} | grep -F scanout_active", timeout=30
                )
                machine.wait_until_succeeds(
                    "test $(systemctl show -P NConnections halmasuit-greeter.socket) = 1 "
                    "&& systemctl is-active 'halmasuit-greeter@*.service'",
                    timeout=30,
                )
                greeter = invocation(machine, "halmasuit-greeter@*.service")
                assert renderer not in seen and greeter not in seen, (
                    "reused service invocation"
                )
                seen.update((renderer, greeter))
                checks[name](machine, journal(greeter))
                assert invocation(machine, "halmasuit.service") == renderer, (
                    "renderer restarted"
                )
                assert invocation(machine, "halmasuit-greeter@*.service") == greeter, (
                    "greeter changed"
                )
                print(f"{name}: ALL ASSERTIONS PASSED")
        except Exception as error:
            if len(names) == 1:
                raise
            logging.getLogger("greeter-contracts").exception("%s failed", name)
            failures.append(f"{name}: {error!r}")
    if failures:
        raise AssertionError("\n".join(failures))
