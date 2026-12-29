# Two real PAM logins share one display. A parked login keeps its
# session leader, Wayland endpoint and window until its own logout.
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-vm-client,
  systemLock ? false,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };

  # wev maps an xdg_toplevel and binds wl_keyboard. Keep the broker's
  # leader distinct from the window PID. Append so a second launch for
  # the same user is observable even if the old window is still alive.
  desktop = pkgs.writeShellScript "fast-switch-desktop" ''
    set -eu
    umask 077
    WAYLAND_DEBUG=client ${pkgs.wev}/bin/wev > /dev/null 2> "$HOME/desktop.wire" &
    window=$!
    printf "%s" "$XDG_SESSION_ID" > "$HOME/session.id"
    printf '%s %s %s\n' "$$" "$window" "$WAYLAND_DISPLAY" >> "$HOME/desktop"
    # Closing this desktop's only window ends the login.
    wait "$window" || test "$?" -eq 143
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-fast-switch" + pkgs.lib.optionalString systemLock "-lock";
  skipTypeCheck = true;

  nodes.machine = { ... }: {
    imports = [
      ../nix/module.nix
      ./lib/test-user.nix
    ];

    services.halmasuit = {
      enable = true;
      fastUserSwitching = true;
      inherit systemLock;
      package = halmasuit;
      session.package = halmasuit-session;
      wallpaper = { type = "image"; source = ./fixtures/wallpaper.png; };
      greeterCommand = "${pkgs.writeShellScript "fast-switch-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1
        export HALMASUIT_TESTCLIENT_LAYER=top
        export HALMASUIT_TESTCLIENT_TAG=$$
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
      ''}";
    };

    # Both primary groups must meet the broker's UID_MIN floor.
    users.users.test.group = "test";
    users.groups.test.gid = 1000;
    users.users.alice = {
      isNormalUser = true;
      uid = 1001;
      group = "alice";
      password = "testpassword";
    };
    users.groups.alice.gid = 1001;
    environment.systemPackages = [ halmasuit-vm-client ];

    virtualisation = {
      memorySize = 2048;
      cores = 2;
      qemu.options = [
        "-vga none"
        "-device virtio-gpu-pci"
        "-device virtio-keyboard-pci"
      ];
    };
  };

  testScript = ''
    import json
    import re
    import sys
    from typing import NamedTuple

    sys.path.insert(0, "${driverInputs.visual}")
    import visual

    class Desktop(NamedTuple):
        leader: int
        window: int
        display: str
        inode: int

    def identity(user):
        leader, window, display = machine.succeed(f"cat /home/{user}/desktop").split()
        leader, window = int(leader), int(window)
        sid = machine.succeed(f"cat /home/{user}/session.id")
        assert re.fullmatch(r"[a-zA-Z0-9]+", sid), sid
        info = machine.succeed(f"loginctl show-session {sid} -p Seat -p VTNr -p Type -p Name")
        assert set(info.splitlines()) == {"Seat=", "VTNr=0", "Type=wayland", f"Name={user}"}, info
        assert re.fullmatch(r"/run/halmasuit/session-[0-9a-f]{32}", display), display
        machine.succeed(
            f"test -S {display}",
            f"test $(stat -c %U /proc/{leader}) = {user}",
            f"test $(stat -c %U /proc/{window}) = {user}",
            f"test $(awk '/^PPid:/ {{print $2}}' /proc/{window}/status) = {leader}",
        )
        return Desktop(leader, window, display, int(machine.succeed(f"stat -c %i {display}")))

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
            f"test $(journalctl -b -u halmasuit -o cat | grep -cF {name}) -ge {count}",
            timeout=60,
        )

    foreground = []

    def check_history(opened, ended):
        events = visual.introspect_events(machine)
        names = [e["event"] for e in events]
        changes = [i for i, name in enumerate(names) if name == "foreground_changed"]
        actual = [events[i]["to"] for i in changes]
        assert actual == foreground, (actual, foreground)
        greeters = [e["pid"] for e in events if e["event"] == "greeter_spawned"]
        assert len(set(greeters)) == len(greeters) == foreground.count("greeter"), greeters
        assert names.count("session_ended") == ended, names.count("session_ended")
        # Each new session needs both signals before promotion, in either
        # order. Reauthentication must produce neither signal.
        for name in ("session_opened", "session_client_first_frame"):
            indices = [i for i, event in enumerate(names) if event == name]
            assert len(indices) == opened, (name, indices)
            for n, index in enumerate(indices):
                assert changes[2 * n] < index < changes[2 * n + 1], (name, index, changes)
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
            "--cmd ${desktop} --timeout 30 2>&1 >/dev/null"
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
            f"-ge {count}", timeout=30,
        )

    def check_keys(user, expected):
        trace = machine.succeed(f"grep -E 'wl_keyboard.*[.](enter|leave|key)[(]' /home/{user}/desktop.wire")
        focused = False
        received = []
        for event, args in re.findall(r"wl_keyboard[@#]\d+\.(enter|leave|key)\((.*)\)", trace):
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

    def login(user, key, code, opened, ended=0, original=None):
        authenticate(user, user)
        foreground.append("session")
        wait_event("foreground_changed", len(foreground))
        check_history(opened, ended)
        wait_keyboard(user, "enter", 2 if original else 1)
        current = identity(user)
        if original:
            assert current == original, (original, current)
        assert_window(current)
        machine.send_key(key)
        wait_keyboard(user, f"key[(].*, {code}, 0[)]")  # release before the next chord
        return current

    def park(user, desktop, opened):
        machine.send_key("ctrl-alt-f12")
        wait_keyboard(user, "leave")
        pid = greeter(opened, 0)
        if ${if systemLock then "True" else "False"}:
            machine.succeed(
                f"grep -azx HALMASUIT_LOCK_USER={user} /proc/{pid}/environ >/dev/null",
                f"grep -azx HALMASUIT_FAST_USER_SWITCHING=1 /proc/{pid}/environ >/dev/null",
            )
        assert identity(user) == desktop
        return pid

    def logout(desktop, ended):
        machine.succeed(f"kill -TERM {desktop.window}")
        greeter(2, ended)
        machine.wait_until_succeeds(
            f"test ! -e {desktop.display} && test ! -d /proc/{desktop.leader} "
            f"&& test ! -d /proc/{desktop.window}", timeout=30,
        )

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")
    greeter(0, 0)
    main_pid = "systemctl show -P MainPID halmasuit.service"
    compositor = int(machine.succeed(main_pid))
    assert compositor > 1
    for user, password in (("test", "test"), ("alice", "testpassword")):
        machine.succeed(
            f"printf %s {password} | install -m600 -o halmasuit-greeter /dev/stdin /run/{user}.pw"
        )

    with subtest("Park the first login and open a distinct desktop"):
        first = login("test", "a", 30, opened=1)
        check_keys("test", ["enter", 30])
        park("test", first, opened=1)
        second = login("alice", "b", 48, opened=2)
        assert second.display != first.display
        assert identity("test") == first
        check_keys("test", ["enter", 30, "leave"])
        check_keys("alice", ["enter", 48])

    if ${if systemLock then "True" else "False"}:
        with subtest("Locking a parked login leaves the other user in control"):
            machine.succeed(
                f"runuser -u test -- env HALMASUIT_DISPLAY={first.display} halmasuitctl lock | grep -x locked",
                f"runuser -u alice -- env HALMASUIT_DISPLAY={second.display} halmasuitctl status | grep -x unlocked",
            )
            machine.fail(f"runuser -u test -- env HALMASUIT_DISPLAY={second.display} halmasuitctl lock")
            assert_window(second)

    with subtest("A wrong password leaves both desktops parked"):
        pid = park("alice", second, opened=2)
        authenticate("test", "alice", reject=True)
        machine.send_key("g")
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: key press keysym=0x67'",
            timeout=30,
        )
        assert check_history(2, 0) == pid
        assert identity("test") == first and identity("alice") == second
        check_keys("test", ["enter", 30, "leave"])
        check_keys("alice", ["enter", 48, "leave"])

    with subtest("PAM restores the original desktop and only it receives input"):
        login("test", "c", 46, opened=2, original=first)
        check_keys("test", ["enter", 30, "leave", "enter", 46])
        check_keys("alice", ["enter", 48, "leave"])

    with subtest("First logout preserves Alice through restore and final logout"):
        logout(first, ended=1)
        assert identity("alice") == second
        login("alice", "d", 32, opened=2, ended=1, original=second)
        check_keys("alice", ["enter", 48, "leave", "enter", 32])
        logout(second, ended=2)

    check_history(2, 2)
    assert int(machine.succeed(main_pid)) == compositor
    visual.assert_no_flash_stream(machine)
  '';
}
