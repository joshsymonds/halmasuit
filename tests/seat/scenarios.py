"""Exercise the same PAM, window and playback contract for each lab provider."""

import json
import re
import time
from typing import NamedTuple

import visual
from audio import POLARITY, TONES, Audio


class Desktop(NamedTuple):
    leader: int
    window: int
    display: str
    inode: int
    sid: str


def run(
    machine,
    subtest,
    device,
    topology,
    *,
    desktop,
    return_client,
    python,
    tone_command,
    wpctl,
    system_lock,
    scenario,
    camera=None,
):
    players = {}
    foreground = []

    def session_id(user):
        sid = machine.succeed(f"cat /home/{user}/session.id").strip()
        assert re.fullmatch(r"[a-zA-Z0-9]+", sid), sid
        return sid

    def selected(user):
        topology.selected(session_id(user))

    def check_policy(user, desktop, selected_on_peripheral):
        sid = machine.succeed(f"cat /home/{user}/session.id").strip()
        assert re.fullmatch(r"[a-zA-Z0-9]+", sid)
        window = desktop.window
        status = machine.succeed(
            f"loginctl show-session {sid} -p Active -p Seat -p State -p Service"
        )
        print(user, status)
        local = bool(topology.seat)
        active = not local or selected_on_peripheral
        assert set(status.splitlines()) == {
            "Service=halmasuit",
            "Seat=seat-lab" if local else "Seat=",
            "Active=yes" if active else "Active=no",
            "State=active" if active else "State=online",
        }, status
        start = machine.succeed(f"awk '{{print $22}}' /proc/{window}/stat").strip()
        uid = machine.succeed(f"id -u {user}").strip()
        for action, expected in (
            ("inhibit-delay-sleep", 0),
            ("chvt", 0 if local else 2),
            ("suspend-multiple-sessions", 0 if local and active else 2),
        ):
            rc, msg = machine.execute(
                f"pkcheck --process {window},{start},{uid} "
                f"--action-id org.freedesktop.login1.{action}"
            )
            print(user, action, rc)
            assert rc == expected, (user, status, action, rc, msg)

    def identity(user):
        leader, window, display = machine.succeed(f"cat /home/{user}/desktop").split()
        leader, window = int(leader), int(window)
        sid = session_id(user)
        info = machine.succeed(
            f"loginctl show-session {sid} -p Seat -p VTNr -p Type -p Name"
        )
        assert set(info.splitlines()) == {
            f"Seat={topology.seat}",
            "VTNr=0",
            "Type=wayland",
            f"Name={user}",
        }, info
        assert re.fullmatch(r"/run/halmasuit/session-[0-9a-f]{32}", display), display
        machine.succeed(
            f"test -S {display}",
            f"test $(stat -c %U /proc/{leader}) = {user}",
            f"test $(stat -c %U /proc/{window}) = {user}",
            f"test $(awk '/^PPid:/ {{print $2}}' /proc/{window}/status) = {leader}",
        )
        return Desktop(
            leader, window, display, int(machine.succeed(f"stat -c %i {display}")), sid
        )

    def assert_window(desktop):
        # ListWindows gets the client's PID from SO_PEERCRED.
        reply = machine.succeed(
            "busctl --system --json=short call org.halmasuit.Compositor1 "
            "/org/halmasuit/Compositor1 org.halmasuit.Compositor1 ListWindows"
        )
        windows = json.loads(reply)["data"][0]
        assert desktop.window in [pid for pid, _, _ in windows], (desktop, windows)

    def wait_event(name, count):
        machine.wait_until_succeeds(
            f"test $(journalctl -b -u halmasuit -o cat | grep -cF '{name}') -ge {count}",
            timeout=60,
        )

    def check_history(opened, ended):
        events = visual.introspect_events(machine)
        names = [e["event"] for e in events]
        changes = [i for i, name in enumerate(names) if name == "foreground_changed"]
        actual = [events[i]["to"] for i in changes]
        assert actual == foreground, (actual, foreground)
        greeters = [e["pid"] for e in events if e["event"] == "greeter_spawned"]
        assert len(set(greeters)) == len(greeters) == foreground.count("greeter"), (
            greeters
        )
        assert names.count("session_ended") == ended, names.count("session_ended")
        # Each new session needs both signals before promotion, in either
        # order. Reauthentication must produce neither signal.
        for name in ("session_opened", "session_client_first_frame"):
            indices = [i for i, event in enumerate(names) if event == name]
            assert len(indices) == opened, (name, indices)
            for n, index in enumerate(indices):
                assert changes[2 * n] < index < changes[2 * n + 1], (
                    name,
                    index,
                    changes,
                )
        return greeters[-1]

    def greeter(opened, ended):
        foreground.append("greeter")
        wait_event("foreground_changed", len(foreground))
        wait_event("greeter_spawned", foreground.count("greeter"))
        if ended:
            wait_event("session_ended", ended)
        pid = check_history(opened, ended)
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: keyboard enter'",
            timeout=30,
        )
        return pid

    def authenticate(user, password, *, reject=False):
        # Keep the client's conversation transcript (including answers)
        # out of the driver log. Exit 2 specifically denotes auth_error.
        status, error = machine.execute(
            "runuser -u halmasuit-greeter -- halmasuit-vm-client full-auth "
            f"/run/halmasuit/greetd.sock {user} --password-file /run/{password}.pw "
            f"--cmd {desktop} --timeout 30 2>&1 >/dev/null"
        )
        if reject:
            assert status == 2 and "auth_failed:" in error, (status, error)
        else:
            assert status == 0, (status, error)

    # Only synthetic probes go through the keyboard. Inspect client-side
    # wl_keyboard deliveries, including any queued while parked.
    def wait_keyboard(user, pattern, count=1):
        machine.wait_until_succeeds(
            f"test $(grep -Ec 'wl_keyboard[@#][0-9]+[.]{pattern}' /home/{user}/desktop.wire) "
            f"-ge {count}",
            timeout=30,
        )

    def check_keys(user, expected):
        trace = machine.succeed(
            f"grep -E 'wl_keyboard.*[.](enter|leave|key)[(]' /home/{user}/desktop.wire"
        )
        focused = False
        received = []
        for event, args in re.findall(
            r"wl_keyboard[@#]\d+\.(enter|leave|key)\((.*)\)", trace
        ):
            if event != "key":
                focused = event == "enter"
                received.append(event)
                continue
            # Even a modifier or a release must never reach a parked client.
            assert focused, (user, trace)
            _, _, code, pressed = map(int, args.split(","))
            if pressed and code not in (29, 56, 88):  # Ctrl, Alt, F12
                received.append(code)
        assert received == expected, (user, received, expected)

    def process(unit):
        pid = int(machine.succeed(f"systemctl show -P MainPID {unit}.service"))
        assert pid > 1, (unit, pid)
        return pid

    def check_players():
        # The socket-activated broker may idle-exit only after final logout.
        if live:
            assert process("halmasuit-session") == broker
        assert process("halmasuit") == compositor
        for user, pid in players.items():
            machine.succeed(f"test $(pgrep -u {user} -x pw-play) = {pid}")

    def quiet():
        check_players()
        machine.succeed("test ! -S /run/seat-playback/pcm")
        device.closed()
        audio.silence()
        machine.succeed("test ! -S /run/seat-playback/pcm")
        device.closed()
        print("Silent, previous writers still alive", players)

    def graph_command(user):
        return (
            f"setpriv --reuid={user} --regid={user} --init-groups "
            f"env HOME=/home/{user} XDG_RUNTIME_DIR=/run/user/$(id -u {user})"
        )

    def tone(user):
        assert user not in players
        uid = machine.succeed(f"id -u {user}").strip()
        run = graph_command(user)
        machine.wait_until_succeeds(
            f"{run} {wpctl} inspect @DEFAULT_AUDIO_SINK@ | grep lab-sink"
        )
        machine.succeed(
            f"systemd-run --unit=tone-{user} --uid={user} --setenv=XDG_RUNTIME_DIR=/run/user/{uid} "
            f"{tone_command} {TONES[user]} {POLARITY[user]}"
        )
        machine.wait_until_succeeds(f"pgrep -u {user} -x pw-play")
        players[user] = int(machine.succeed(f"pgrep -u {user} -x pw-play"))

    def samples(user):
        check_players()
        try:
            audio.audible(user)
            selected(user)
        except AssertionError:
            # Preserve the original sample assertion even if the device
            # or private graph has already gone away.
            _, details = machine.execute(
                "journalctl -b -u seat-playback -u halmasuit-session -o cat; "
                "ls -l /dev/snd; cat /proc/asound/cards /proc/asound/card*/pcm*p/sub*/status; "
                "journalctl -k -b -o cat | grep -E 'clocksource|stall|underrun' | tail -8; "
                f"timeout 3 {graph_command(user)} {wpctl} status"
            )
            print(details)
            raise
        check_players()

    def held_return(user, key):
        # Exercise both halves of the SAME successful conversation.
        # Only the test driver can release the root-owned marker in /run.
        unit = f"return-{key}"
        marker = f"/run/{unit}.ready"
        machine.succeed(
            f"test ! -e {marker}",
            f"systemd-run --unit={unit} --uid=halmasuit-greeter "
            f"{python} -I {return_client} {user} {marker} {desktop}",
        )
        journal = f"journalctl -b -u {unit}.service -o cat"
        machine.wait_until_succeeds(f"{journal} | grep -Fx 'PAM complete'", timeout=30)
        quiet()
        both_alive()
        audio.allow(user)
        machine.succeed(f"touch {marker}")
        machine.wait_until_succeeds(
            f"{journal} | grep -Fx 'Return complete'", timeout=30
        )

    def login(user, key, code, opened, ended=0, original=None, *, hold=False):
        before = len(visual.introspect_events(machine))
        if hold:
            held_return(user, key)
        else:
            if original:
                audio.allow(user)
            authenticate(user, user)
        if user == "alice" and not original:
            wait_event("session_opened", 2)
            machine.wait_until_succeeds("test -s /home/alice/session.id")
            selected(user)  # Already auto-activated on the peripheral seat.
            device.denied()
            tone(user)
            quiet()
            assert not any(
                e["event"] == "session_client_first_frame"
                for e in visual.introspect_events(machine)[before:]
            )
            audio.allow(user)
            machine.succeed("rm /run/delay-first-paint")
        foreground.append("session")
        wait_event("foreground_changed", len(foreground))
        check_history(opened, ended)
        wait_keyboard(user, "enter", 2 if original else 1)
        current = identity(user)
        if original:
            assert current == original, (original, current)
        assert_window(current)
        machine.send_key(key)
        wait_keyboard(user, f"key[(].*, {code}, 0[)]")
        return current

    def stall():
        pid = process("seat-playback")
        machine.succeed("systemctl kill --signal=STOP seat-playback.service")
        machine.wait_until_succeeds(
            f"grep -E '^State:[[:space:]]+T' /proc/{pid}/status", timeout=5
        )
        return pid

    def check_cover():
        events = visual.introspect_events(machine)
        # The old desktop already lost focus. The next greeter must
        # still be withheld until every required cutoff completes.
        assert [e["to"] for e in events if e["event"] == "foreground_changed"] == [
            *foreground,
            "greeter",
        ]
        assert sum(e["event"] == "greeter_spawned" for e in events) == foreground.count(
            "greeter"
        )

    def park(user, original, opened, *, fault=None):
        if fault:
            service = stall()
            covers = int(
                machine.succeed(
                    "journalctl -b -u halmasuit -o cat | grep -cF 'system lock presented' || true"
                )
            )
        leaves = int(
            machine.succeed(
                f"grep -Ec 'wl_keyboard[@#][0-9]+[.]leave' /home/{user}/desktop.wire || true"
            )
        )
        machine.send_key("ctrl-alt-f12")
        wait_keyboard(user, "leave", leaves + 1)
        if fault:
            # Require a *new* scanout barrier. A stalled owner cannot
            # yield the seat merely by exceeding a deadline.
            wait_event("system lock presented", covers + 1)
            time.sleep(0.4)
            check_cover()
            assert process("seat-playback") == service
            if fault == "crash":
                machine.succeed(
                    "systemctl kill --signal=KILL seat-playback.service",
                    "systemctl stop seat-playback.socket seat-playback.service",
                )
                machine.wait_until_succeeds(f"test ! -e /proc/{service}", timeout=10)
                # Start strict silence at loss, including the wait for greeter input.
                audio.silence()
            else:
                machine.succeed("systemctl kill --signal=CONT seat-playback.service")
        pid = greeter(opened, 0)
        if system_lock:
            machine.succeed(
                f"grep -azx HALMASUIT_LOCK_USER={user} /proc/{pid}/environ >/dev/null",
                f"grep -azx HALMASUIT_FAST_USER_SWITCHING=1 /proc/{pid}/environ >/dev/null",
            )
        assert identity(user) == original
        quiet()
        return pid

    def logout(original, ended):
        live.remove(original)
        machine.succeed(f"kill -TERM {original.window}")
        greeter(2, ended)
        machine.wait_until_succeeds(
            f"test ! -e {original.display} && test ! -d /proc/{original.leader} "
            f"&& test ! -d /proc/{original.window}",
            timeout=30,
        )
        quiet()
        # Require actual zero samples at normal logout, even if QEMU
        # then stops the WAV clock until a subsequent physical reopen.
        print("Trailing silent stereo frames at logout", ended, audio.trailing_silence)
        assert audio.trailing_silence >= 48, (
            audio.trailing_silence
        )  # one USB millisecond

    def reconnect(user, *, renumber=False):
        device.detach(renumber=renumber)
        device.attach()
        device.denied()
        samples(user)

    def cancel_return():
        machine.succeed(
            f"runuser -u halmasuit-greeter -- {python} -I {return_client} alice"
        )

    def both_alive():
        assert identity("test") == first and identity("alice") == second
        check_players()
        check_history(2, 0)

    def stop_and_restart(user):
        previous = process("seat-playback")
        # Stop socket activation too. The old instance must relinquish
        # PCM, and both players must stay alive through the outage.
        machine.succeed("systemctl stop seat-playback.socket seat-playback.service")
        quiet()
        audio.allow(user)
        machine.succeed("systemctl start seat-playback.socket")
        machine.wait_until_succeeds(
            "systemctl is-active seat-playback.service", timeout=15
        )
        assert process("seat-playback") != previous
        samples(user)
        machine.succeed(
            "journalctl -b -u seat-playback -o cat | grep 'recovery offered'"
        )

    def restart(previous):
        machine.succeed("systemctl start seat-playback.service")
        assert process("seat-playback") != previous
        quiet()

    greeter(0, 0)
    compositor = process("halmasuit")
    for user, password in (("test", "test"), ("alice", "testpassword")):
        machine.succeed(
            f"printf %s {password} | install -m600 -o halmasuit-greeter /dev/stdin /run/{user}.pw"
        )

    with subtest("Park the first login and open a distinct desktop"):
        machine.succeed("touch /run/hold-bridge")
        first = login("test", "a", 30, opened=1)
        broker = process("halmasuit-session")
        live = {first}
        # Same UID outside the authenticated logind session. The legitimate
        # bridge is deliberately held back so the route is still unclaimed.
        machine.wait_until_succeeds("test -S /run/seat-playback/pcm", timeout=10)
        machine.succeed(
            f"setpriv --reuid=test --regid=test --init-groups {python} -c '"
            "import socket; s=socket.socket(socket.AF_UNIX,socket.SOCK_SEQPACKET); s.settimeout(2); "
            's.connect("/run/seat-playback/pcm"); assert s.recv(1)==b""' + "'",
            "rm /run/hold-bridge",
        )
        device.attach()
        selected("test")
        device.denied()
        tone("test")
        audio = Audio(device.read, "test")
        samples("test")
        with subtest("An idle stream releases hardware and resumes on the same grant"):
            service = process("seat-playback")
            machine.succeed(
                f"test $(stat -c %u /proc/{service}) = $(id -u seat-output)",
                f"grep -Eq '^CapBnd:[[:space:]]+0+$' /proc/{service}/status",
                f"grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/{service}/status",
            )
            adapter = int(machine.succeed("pgrep -u test -x halmasuit-audio"))
            machine.succeed(f"kill -STOP {adapter}")
            try:
                machine.wait_until_succeeds(
                    f"grep -x closed {device.status}", timeout=10
                )
                machine.succeed("test -S /run/seat-playback/pcm")
                audio.silence()
                device.closed()
                audio.allow("test")
            finally:
                machine.succeed(f"kill -CONT {adapter}")
            samples("test")
            assert process("seat-playback") == service
        check_keys("test", ["enter", 30])
        if camera:
            camera.start("test", "first")
            machine.succeed("kill -STOP $(cat /home/test/camera.pid)")
        park("test", first, opened=1, fault="stall")
        if camera:
            camera.closed()
        machine.succeed("touch /run/delay-first-paint")
        second = login("alice", "b", 48, opened=2)
        live.add(second)
        selected("alice")
        device.denied()
        samples("alice")
        reconnect("alice")
        if camera:
            camera.start("alice", "second")
            machine.succeed("kill -CONT $(cat /home/test/camera.pid)")
            camera.check("test", "first", before="second")
            machine.succeed("systemctl stop approve-second")
            camera.check("alice", "second")
            camera.closed()
            samples("alice")
        assert second.display != first.display
        both_alive()
        check_keys("test", ["enter", 30, "leave"])
        check_keys("alice", ["enter", 48])

    if system_lock:
        with subtest("Locking a parked login leaves the other user in control"):
            machine.succeed(
                f"runuser -u test -- env HALMASUIT_DISPLAY={first.display} halmasuitctl lock | grep -x locked",
                f"runuser -u alice -- env HALMASUIT_DISPLAY={second.display} halmasuitctl status | grep -x unlocked",
            )
            machine.fail(
                f"runuser -u test -- env HALMASUIT_DISPLAY={second.display} halmasuitctl lock"
            )
            assert_window(second)

    with subtest("A wrong password leaves both desktops parked"):
        pid = park("alice", second, opened=2)
        authenticate("test", "alice", reject=True)
        quiet()
        machine.send_key("g")
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: key press keysym=0x67'",
            timeout=30,
        )
        assert check_history(2, 0) == pid
        assert identity("test") == first and identity("alice") == second
        check_policy("test", first, False)
        check_policy("alice", second, True)
        check_keys("test", ["enter", 30, "leave"])
        check_keys("alice", ["enter", 48, "leave"])

    with subtest("A queued successful but cancelled return cannot create a route"):
        cancel_return()
        quiet()
        stalled = stall()
        cancel_return()
        quiet()
        machine.succeed("systemctl kill --signal=CONT seat-playback.service")
        assert process("seat-playback") == stalled
        quiet()
        both_alive()

    with subtest("PAM restores the original desktop and only it receives input"):
        login("test", "c", 46, opened=2, original=first)
        selected("test")
        device.denied()
        samples("test")
        reconnect("test")
        check_policy("test", first, True)
        check_policy("alice", second, False)
        check_keys("test", ["enter", 30, "leave", "enter", 46])
        check_keys("alice", ["enter", 48, "leave"])

    with subtest("An ordinary lock retains output, including after hotplug"):
        if camera:
            camera.start("test", "returned")
            owner = process("seat-camera")
            covers = int(
                machine.succeed(
                    "journalctl -b -u halmasuit -o cat | grep -cF 'system lock presented'"
                )
            )
            machine.succeed("systemctl kill --signal=STOP seat-camera")
            camera.wait(f"grep -E '^State:[[:space:]]+T' /proc/{owner}/status")
            machine.succeed(
                f"systemd-run --unit=camera-lock --uid=test --setenv=HALMASUIT_DISPLAY={first.display} "
                "$(command -v halmasuitctl) lock"
            )
            wait_event("system lock presented", covers + 1)
            machine.succeed(
                f"runuser -u test -- env HALMASUIT_DISPLAY={first.display} halmasuitctl status | grep -x pending",
                f'test -n "$(find /proc/{owner}/fd -lname /dev/video0)"',
            )
            check_cover()
            machine.succeed("systemctl kill --signal=CONT seat-camera")
        machine.succeed(
            f"runuser -u test -- env HALMASUIT_DISPLAY={first.display} halmasuitctl lock | grep -x locked"
        )
        greeter(2, 0)
        if camera:
            camera.check("test", "returned")
            camera.closed()
        samples("test")
        cancel_return()
        selected("test")
        check_history(2, 0)
        samples("test")
        reconnect("test")
        login("test", "e", 18, opened=2, original=first)
        samples("test")
        if camera:
            camera.wait("tail -1 /home/test/camera.log | grep -x request")
            camera.no_reader()

    with subtest("Check external seat activation and enforce cutoff"):
        # Fault injection only. No driver activation in any success path.
        topology.interfere(second.sid)
        if not topology.seat:
            # No seat can be selected. Verify A survived the rejected
            # activation before deliberately disconnecting A's bridge.
            samples("test")
            machine.succeed("pkill -KILL -u test -x halmasuit-audio")
        machine.wait_until_succeeds("test ! -S /run/seat-playback/pcm")
        quiet()
        device.denied()
        assert_window(first)
        check_history(2, 0)
        park("test", first, opened=2)
        login("test", "f", 33, opened=2, original=first)
        selected("test")
        samples("test")

    alice_keys = ["enter", 48, "leave"]
    if scenario == "renumber":
        with subtest("Rediscover the playing headset under a different card number"):
            reconnect("test", renumber=True)
            both_alive()
            assert_window(first)

    if scenario == "recovery":
        with subtest("Recover the visible desktop with the original broker"):
            stop_and_restart("test")
            both_alive()
            assert_window(first)
            park("test", first, opened=2)
            cancel_return()
            quiet()
            login("test", "j", 36, opened=2, original=first, hold=True)
            both_alive()
            samples("test")

    if scenario == "combined":
        with subtest(
            "Service dies during withdrawal with both original players running"
        ):
            previous = process("seat-playback")
            park("test", first, opened=2, fault="crash")
            both_alive()
            authenticate("test", "alice", reject=True)
            quiet()
            # Neither a replacement service nor the returning device may
            # resurrect the withdrawn route, even with A still selected.
            device.detach(renumber=True)
            restart(previous)
            device.attach()
            device.denied()
            quiet()
            cancel_return()
            quiet()
            both_alive()

        with subtest("Only fresh PAM and promotion recover audio with the same broker"):
            login("alice", "h", 35, opened=2, original=second, hold=True)
            both_alive()
            samples("alice")
            park("alice", second, opened=2)
            alice_keys += ["enter", 35, "leave"]
            check_keys("alice", alice_keys)
            login("test", "i", 23, opened=2, original=first, hold=True)
            both_alive()
            samples("test")

    with subtest("First logout preserves Alice through restore and final logout"):
        logout(first, ended=1)
        assert identity("alice") == second
        login("alice", "d", 32, opened=2, ended=1, original=second)
        check_keys("alice", [*alice_keys, "enter", 32])
        selected("alice")
        device.denied()
        samples("alice")
        stop_and_restart("alice")
        assert_window(second)
        logout(second, ended=2)

    check_history(2, 2)
    assert process("halmasuit") == compositor
    visual.assert_no_flash_stream(machine)
