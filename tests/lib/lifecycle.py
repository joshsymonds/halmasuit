"""One cold greeter, one real PAM login, at most one leader kill."""

import shlex
from contextlib import contextmanager

import visual


FOREGROUND = "visual-foreground"
REVERT = "visual-revert"
PIDFD = "visual-pidfd-revert"
EXIT_SIGNALS = {
    REVERT: "session_ended",
    PIDFD: "session_leader_exited_via_pidfd",
}
JOURNAL = "journalctl -b -u halmasuit -o cat --no-pager"


def after_cursor(machine):
    # Bound even unstructured diagnostics (e.g. new_toplevel) to this step.
    last = machine.succeed(f"{JOURNAL} -n 1 --show-cursor").splitlines()[-1]
    assert last.startswith("-- cursor: "), last
    return f"{JOURNAL} --after-cursor={shlex.quote(last.removeprefix('-- cursor: '))}"


def main_pid(machine):
    pid = int(machine.succeed("systemctl show -P MainPID halmasuit.service"))
    assert pid > 1, pid
    return pid


def foregrounds(events):
    return [e["to"] for e in events if e["event"] == "foreground_changed"]


def assert_cold(events, pid):
    starts = [e["pid"] for e in events if e["event"] == "started"]
    assert starts == [pid], f"expected only compositor {pid}, got {starts}"
    assert foregrounds(events) == ["greeter"], foregrounds(events)
    greeters = [e["pid"] for e in events if e["event"] == "greeter_spawned"]
    assert len(greeters) == 1, f"expected one initial greeter, got {greeters}"
    prior = [e for e in events if e["event"].startswith("session_")]
    assert not prior, f"session events before the first login: {prior}"


def new_events(before, after):
    assert after[:len(before)] == before, "lost the start of the boot journal"
    return after[len(before):]


def assert_swap(name, cold, live, pid, current_pid):
    assert current_pid == pid, f"halmasuit restarted across swap: {pid} -> {current_pid}"
    login = new_events(cold, live)
    assert foregrounds(login) == ["session"], foregrounds(live)
    names = [e["event"] for e in login]
    assert "started" not in names and "greeter_spawned" not in names, names
    assert all(marker not in names for marker in EXIT_SIGNALS.values()), names
    if name == FOREGROUND:
        return

    # The swap retires this boot's greeter. Both keys can arrive in
    # either order, but promotion must follow both of them.
    greeter = next(e["pid"] for e in cold if e["event"] == "greeter_spawned")
    retired = [e["pid"] for e in login if e["event"] == "greeter_terminated"]
    assert retired == [greeter], f"expected retirement of {greeter}, got {retired}"
    assert names.count("session_opened") == 1, names
    opened = names.index("session_opened")
    if name == REVERT:
        assert "session_requested" in names and "session_client_first_frame" in names, names
        swap = names.index("foreground_changed")
        assert names.index("session_requested") < opened < swap, names
        assert names.index("session_client_first_frame") < swap, names
    elif name == PIDFD:
        # The poll-only descriptor crosses both SCM_RIGHTS hops on
        # SessionOpened. Registration may precede or follow promotion.
        assert "session_leader_pidfd_armed" in names, names
        assert names.index("session_leader_pidfd_armed") >= opened, names


def assert_revert(name, live, ended, pid, current_pid):
    assert current_pid == pid, f"halmasuit restarted across revert: {pid} -> {current_pid}"
    logout = new_events(live, ended)
    names = [e["event"] for e in logout]
    assert "started" not in names, names
    assert EXIT_SIGNALS[name] in names, f"{name} missing {EXIT_SIGNALS[name]}: {names}"
    assert foregrounds(logout) == ["greeter"], f"expected exactly one revert: {foregrounds(ended)}"


def golden(machine, journal, marker, scene):
    # Wait for a composited frame after the relevant buffer/swap. Mapping
    # the toplevel alone happens before its first buffer commit.
    machine.wait_until_succeeds(
        f"{journal} | awk '/{marker}/ {{seen=1}} seen && /frame_rendered/ "
        "{painted=1} END {exit !painted}'",
        timeout=60,
    )
    visual.assert_matches_golden(machine, scene)


def run(machine, subtest, session_cmd, cases):
    assert cases and set(cases) <= {FOREGROUND, REVERT, PIDFD}, cases
    failures = []
    shared = ", ".join(cases)

    @contextmanager
    def check(name, stage):
        # Keep exercising the other contracts even if an early observation
        # fails. Preserve every traceback and fail the driver at the end.
        label = f"{name} / {stage}"
        try:
            with subtest(label):
                yield
        except Exception as error:
            error.add_note(label)
            failures.append(error)
            print(f"FAIL {label}: {error}")

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")
    for marker in ("scanout_active", "client_first_frame", "foreground_changed"):
        with check(shared, marker):
            machine.wait_until_succeeds(f"{JOURNAL} | grep -qF {marker}", timeout=30)
    with check(shared, "D-Bus ready"):
        machine.wait_until_succeeds("busctl --system status org.halmasuit", timeout=30)

    if FOREGROUND in cases:
        with check(FOREGROUND, "greeter golden"):
            golden(machine, JOURNAL, "client_first_frame.*top", "foreground-greeter")

    pid = main_pid(machine)
    cold = visual.introspect_events(machine)
    for name in cases:
        with check(name, "cold start"):
            assert_cold(cold, pid)

    login = after_cursor(machine)
    machine.succeed("printf 'testpassword' > /tmp/alice.pw")
    machine.succeed("chown halmasuit-greeter:halmasuit-greeter /tmp/alice.pw")
    machine.succeed("chmod 600 /tmp/alice.pw")
    with check(shared, "full auth"):
        machine.succeed(
            "runuser -u halmasuit-greeter -- "
            "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
            f"--password-file /tmp/alice.pw --cmd {session_cmd} --timeout 20"
        )

    if FOREGROUND in cases:
        with check(FOREGROUND, "toplevel map"):
            machine.wait_until_succeeds(
                f"{login} | grep -qF 'xdg_toplevel mapped as fullscreen foreground'",
                timeout=60,
            )
        with check(FOREGROUND, "session golden"):
            golden(machine, login, "foreground_changed.*session", "foreground-session")
        with check(FOREGROUND, "no flash from frame zero"):
            visual.assert_no_flash_stream(machine)

    exits = [name for name in cases if name in EXIT_SIGNALS]
    for name in exits:
        marker = "session_client_first_frame" if name == REVERT else "session_leader_pidfd_armed"
        with check(name, "swap readiness"):
            machine.wait_until_succeeds(
                f"{login} | grep -qF {marker} && "
                f"{login} | grep -qF greeter_terminated && "
                f"{login} | grep -q 'foreground_changed.*session'",
                timeout=60,
            )

    live = visual.introspect_events(machine)
    for name in cases:
        with check(name, "swap"):
            assert_swap(name, cold, live, pid, main_pid(machine))

    if exits:
        logout = after_cursor(machine)
        with check(", ".join(exits), "kill session leader"):
            machine.succeed("pkill -KILL -u alice -f halmasuit-toplevel-test-client")
        # SessionEnded and the pidfd notification race with disconnect.
        # Wait independently, then count reverts after ALL observed signals.
        for name in exits:
            with check(name, "leader exit"):
                machine.wait_until_succeeds(
                    f"{logout} | grep -qF {EXIT_SIGNALS[name]} && "
                    f"{logout} | grep -q 'foreground_changed.*greeter'",
                    timeout=30,
                )
        ended = visual.introspect_events(machine)
        for name in exits:
            with check(name, "revert"):
                assert_revert(name, live, ended, pid, main_pid(machine))

    if failures:
        raise ExceptionGroup("session lifecycle failures", failures)
    for name in cases:
        print(f"{name}: ALL ASSERTIONS PASSED")
