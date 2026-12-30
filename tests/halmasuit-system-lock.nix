# One PAM login, two independently connected desktops, two DRM heads.
# Exercise outer locking without enabling concurrent logins.
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-vm-client,
}:
let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };
  desktop = pkgs.writeShellScript "lock-desktop" ''
    set -eu
    export WAYLAND_DEBUG=client
    ${pkgs.wev}/bin/wev > /dev/null 2> "$HOME/first.wire" &
    primary=$!
    printf '%s %s %s %s\n' "$$" "$primary" "$WAYLAND_DISPLAY" "$XDG_SESSION_ID" >> "$HOME/login"
    wait "$primary" || test "$?" -eq 143
  '';
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-system-lock";
  skipTypeCheck = true;
  nodes.machine = {
    imports = [ ../nix/module.nix ./lib/test-user.nix ];
    services.halmasuit = {
      enable = true;
      multipleDesktops = true;
      systemLock = true;
      package = halmasuit;
      session.package = halmasuit-session;
      wallpaper = { type = "image"; source = ./fixtures/wallpaper.png; };
      greeterCommand = "${pkgs.writeShellScript "lock-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1
        export HALMASUIT_TESTCLIENT_LAYER=top
        export HALMASUIT_TESTCLIENT_TAG=$$
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
      ''}";
    };
    users.users.test.group = "test";
    users.groups.test.gid = 1000;
    users.users.alice = { isNormalUser = true; uid = 1001; group = "alice"; password = "other"; };
    users.groups.alice.gid = 1001;
    environment.systemPackages = [ halmasuit-vm-client pkgs.wev ];
    services.pipewire = {
      enable = true;
      audio.enable = true;
      pulse.enable = true;
    };
    boot.kernelParams = [ "video=Virtual-2:1024x768@60e" ];
    virtualisation = {
      memorySize = 2048;
      cores = 2;
      qemu.options = [
        "-vga none" "-device virtio-gpu-pci,max_outputs=2" "-device virtio-keyboard-pci"
        "-audiodev none,id=sound" "-device ich9-intel-hda" "-device hda-duplex,audiodev=sound"
      ];
    };
  };

  testScript = ''
    import re
    import sys
    sys.path.insert(0, "${driverInputs.visual}")
    import visual

    def authenticate(user="test", password="test", reject=False):
        rc, error = machine.execute(
            "runuser -u halmasuit-greeter -- halmasuit-vm-client full-auth "
            f"/run/halmasuit/greetd.sock {user} --password-file /run/{password}.pw "
            "--cmd ${desktop} --timeout 30 2>&1 >/dev/null"
        )
        if reject:
            assert rc == 2 and "auth_failed:" in error, (rc, error)
        else:
            assert rc == 0, (rc, error)

    def wait_for(marker, count=1):
        machine.wait_until_succeeds(
            f"test $(journalctl -b -u halmasuit -o cat | grep -cF '{marker}') -ge {count}", timeout=45
        )

    def keyboard(which, event, count=1):
        machine.wait_until_succeeds(
            f"test $(grep -Ec 'wl_keyboard[@#][0-9]+[.]{event}' /home/test/{which}.wire) -ge {count}",
            timeout=30,
        )

    # Exercise an actual ALSA open without creating another PAM session.
    def open_sound(user):
        return f"setpriv --reuid={user} --regid={user} --init-groups sh -c 'exec 3<>/dev/snd/controlC0'"

    def assert_seat_login(sid):
        # This VM uses the default tty1. Check the desktop's PAM session
        # directly since a seatless session can also report Active=yes.
        assert re.fullmatch(r"[a-zA-Z0-9]+", sid), sid
        info = machine.succeed(
            f"loginctl show-session {sid} -p Name -p Class -p Type -p Seat -p VTNr -p TTY -p Active"
        )
        assert set(info.splitlines()) == {
            "Name=test", "Class=user", "Type=wayland", "Seat=seat0", "VTNr=1", "TTY=tty1", "Active=yes"
        }, info
        machine.succeed(open_sound("test"))
        machine.fail(open_sound("alice"))

    def greeter(count):
        wait_for("greeter_spawned", count)
        pid = [e["pid"] for e in visual.introspect_events(machine) if e["event"] == "greeter_spawned"][-1]
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: keyboard enter'", timeout=30
        )
        machine.succeed(f"grep -azx HALMASUIT_LOCK_USER=test /proc/{pid}/environ >/dev/null")
        return pid

    machine.start()
    machine.wait_for_unit("multi-user.target")
    wait_for("greeter_spawned")
    machine.wait_until_succeeds("test -c /dev/snd/controlC0")
    machine.fail(open_sound("test"))
    compositor = machine.succeed("systemctl show -P MainPID halmasuit")
    for pw in ("test", "other"):
        machine.succeed(f"printf %s {pw} | install -m600 -o halmasuit-greeter /dev/stdin /run/{pw}.pw")
    authenticate()
    keyboard("first", "enter")
    identity = machine.succeed("cat /home/test/login")
    leader, primary, display, sid = identity.split()
    assert_seat_login(sid)
    assert re.fullmatch(r"/run/halmasuit/session-[0-9a-f]{32}", display), display
    hosted = f"runuser -u test -- env HALMASUIT_DISPLAY={display} "
    ctl = hosted + "halmasuitctl "
    switch = hosted + "halmasuit-desktop next"

    def check_playback():
        user = "setpriv --reuid=test --regid=test --init-groups env HOME=/home/test XDG_RUNTIME_DIR=/run/user/1000"
        machine.wait_until_succeeds(
            f"{user} ${pkgs.wireplumber}/bin/wpctl inspect @DEFAULT_AUDIO_SINK@ | grep -F 'alsa_output.'",
            timeout=30,
        )
        machine.succeed(f"head -c 19200 /dev/zero | timeout 10 {user} ${pkgs.pipewire}/bin/pw-play --raw -")

    with subtest("PipeWire plays to the emulated sound card as the logged-in user"):
        check_playback()

    with subtest("Select the second desktop and stop both clients before locking"):
        machine.succeed(
            hosted + f"WAYLAND_DISPLAY={display} WAYLAND_DEBUG=client sh -c "
            + "'echo $$ > /home/test/second.pid; exec wev 2>/home/test/second.wire' >/dev/null 2>&1 &"
        )
        wait_for("additional desktop ready")
        secondary = machine.succeed("cat /home/test/second.pid").strip()
        machine.fail(f"runuser -u alice -- env HALMASUIT_DISPLAY={display} halmasuitctl lock")
        machine.succeed(ctl + "status | grep -x unlocked", switch)
        keyboard("second", "enter")
        machine.succeed(f"kill -STOP {primary} {secondary}", ctl + "lock | grep -x locked")
        wait_for("system lock presented")
        machine.succeed("""journalctl -b -u halmasuit -o cat | grep 'system lock presented' | grep -F '"outputs":2'""")
        machine.succeed(f"kill -CONT {primary} {secondary}")
        keyboard("second", "leave")
        pid = greeter(2)
        assert_seat_login(sid)

    with subtest("UI crash, logind unlock and failed attempts keep both clients parked"):
        machine.succeed(f"kill -KILL {pid}")
        pid = greeter(3)
        machine.succeed(f"loginctl unlock-session {sid}")
        machine.fail(switch, ctl + "unlock")
        authenticate(password="other", reject=True)
        authenticate(user="alice", password="other", reject=True)
        machine.succeed(ctl + "status | grep -x locked")
        machine.send_key("g")
        machine.wait_until_succeeds(
            f"journalctl -b -o cat | grep -F 'layer-shell-test-client[{pid}]: key press keysym=0x67'"
        )
        machine.fail("grep -E 'wl_keyboard.*[.]key[(]' /home/test/*.wire")

    with subtest("Fresh PAM returns to the same second desktop"):
        authenticate()
        keyboard("second", "enter", 2)
        machine.succeed(ctl + "status | grep -x unlocked")
        machine.send_key("b")
        keyboard("second", "key[(].*, 48, 0[)]")
        machine.succeed(switch)
        keyboard("first", "enter", 2)

    with subtest("A logind lock targets the original login and still requires PAM"):
        # Leave diagnostics open across parking, then reopen them on
        # the lock greeter. Neither scene may add client or log text.
        machine.send_key("ctrl-alt-shift-esc")
        wait_for("OVERLAY_OPEN: diagnostic content composed")
        machine.succeed(f"loginctl lock-session {sid}")
        greeter(4)
        machine.succeed(ctl + "status | grep -x locked")
        machine.fail(switch)
        # The handoff clears the old overlay. One chord must open a new one.
        machine.send_key("ctrl-alt-shift-esc")
        wait_for("OVERLAY_OPEN: diagnostic content composed", 2)
        journal = machine.succeed("journalctl -b -u halmasuit -o cat | grep OVERLAY_OPEN")
        expected = "halmasuit diagnostic overlay\n(esc to close)\n\nphase:  scanout_active\nbroker: connected\n"
        lengths = [int(n) for n in re.findall(r'"content_len":(\d+)', journal)]
        assert lengths == [len(expected)] * 2, journal
        machine.send_key("esc")
        wait_for("OVERLAY_CLOSE: diagnostic overlay hidden")
        authenticate()
        keyboard("first", "enter", 3)
        machine.succeed(ctl + "status | grep -x unlocked", f"kill -0 {leader} {primary} {secondary}")
        assert machine.succeed("cat /home/test/login") == identity
        assert_seat_login(sid)
        check_playback()
        assert machine.succeed("systemctl show -P MainPID halmasuit") == compositor
        events = visual.introspect_events(machine)
        for key in ("session_opened", "session_client_first_frame"):
            assert sum(e["event"] == key for e in events) == 1, key
        assert [e["to"] for e in events if e["event"] == "foreground_changed"] == ["greeter", "session"] * 3
        visual.assert_no_flash_stream(machine)

    with subtest("System bus loss parks the login and a new watch handles later locks"):
        machine.succeed("systemctl restart dbus.service")
        wait_for("logind lock watcher lost connection")
        greeter(5)
        machine.succeed(ctl + "status | grep -x locked")
        machine.fail(switch)
        authenticate()
        keyboard("first", "enter", 4)
        machine.succeed(ctl + "status | grep -x unlocked")
        machine.succeed("systemctl restart systemd-logind.service")
        machine.wait_until_succeeds(f"loginctl show-session {sid} -p Name | grep -x Name=test")
        machine.succeed(f"loginctl lock-session {sid}")
        greeter(6)
        machine.succeed(ctl + "status | grep -x locked")
        machine.fail(switch)
        authenticate()
        keyboard("first", "enter", 5)
        machine.succeed(ctl + "status | grep -x unlocked")
        assert machine.succeed("systemctl show -P MainPID halmasuit") == compositor

    with subtest("Logout removes permission for new sound device opens"):
        machine.succeed(f"kill -TERM {primary}")
        machine.wait_until_succeeds("! " + open_sound("test"), timeout=30)
        machine.succeed("test -c /dev/snd/controlC0")
  '';
}
