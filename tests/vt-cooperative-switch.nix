# Epic #71 R-honest.7 — cooperative VT-switch round-trip (home-VT model).
#
# Proves the REAL halmasuit compositor's cooperative VT loop end-to-end.
# halmasuit owns its HOME vt (tty8) as the kernel's VT_PROCESS
# controller — opened in its root startup window, brought to the
# foreground at startup. A switch is a plain VT_ACTIVATE(target) on that
# controlling-tty fd; the kernel sends the cooperative relsig (a
# REALTIME signal — SIGUSR1/2 get stolen by Mesa/EGL threads,
# freedesktop #87322) to halmasuit's dedicated signalfd. The compositor
# detaches input and drops DRM master before VT_RELDISP(release).
# Switching back fires acqsig → reacquire + VT_RELDISP(ackacq).
#
#   1. startup → halmasuit becomes tty8's VT_PROCESS controller and
#      VT_ACTIVATEs it → active=tty8.
#   2. send_key Ctrl+Alt+F2 → halmasuit (foreground) VT_ACTIVATE(2) →
#      kernel relsig(tty8) → "VT_RELSIG_HANDLED" (DRM paused +
#      VT_RELDISP release) → switch completes → active=tty2 (a getty,
#      the recovery console — untouched by halmasuit).
#   3. chvt 8 → kernel acqsig(tty8) → "VT_ACQSIG_HANDLED" (DRM resumed +
#      VT_RELDISP ackacq) → active=tty8.
#
# home VT = tty8 is outside logind's autovt range (NAutoVTs=6), so no
# getty ever competes for it — the deployment invariant the home-VT
# model requires. Switching TO tty2 lets tty2's getty come up normally;
# that getty's vhangup() no longer revokes halmasuit's fd because
# halmasuit never grabbed tty2 (the bug the home-VT model fixes).
#
# Assert kernel VT state, journal markers and client-side seat events.
# Only synthetic input goes to this test greeter. No login is attempted.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
}:

let
  pkgs = import nixpkgs { inherit system; };

  testGreeter = pkgs.writeShellScript "halmasuit-vtcoop-greeter" ''
    umask 077
    export WAYLAND_DEBUG=client
    exec ${pkgs.wev}/bin/wev 2>/tmp/vt.wire
  '';
in
pkgs.testers.runNixOSTest {
  name = "vt-cooperative-switch";

  nodes.machine =
    { config, lib, pkgs, ... }:
    {
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
      ];

      services.halmasuit = {
        enable          = true;
        package         = halmasuit;
        session.package = halmasuit-session;
        greeterUid      = 999;
        greeterGroup    = "halmasuit-greeter";
        compositorUid   = 998;
        greeterCommand  = "${testGreeter}";
        # The home VT halmasuit owns as VT_PROCESS controller. tty8 is
        # outside the autovt range so no getty competes for it.
        homeVt          = 8;
        wallpaper = {
          type   = "shader";
          source = ./fixtures/wallpaper-shader.glsl;
        };
      };

      users.users.halmasuit-greeter = {
        isSystemUser = true;
        uid          = 999;
        group        = "halmasuit-greeter";
      };
      users.groups.halmasuit-greeter.gid = 999;
      users.users.halmasuit-compositor = {
        isSystemUser = true;
        uid          = 998;
        group        = "halmasuit-greeter";
      };
      users.users.test.group = "test";
      users.groups.test.gid  = 1000;

      environment.systemPackages = [ pkgs.kbd ]; # chvt, kbd_mode
      # Pin a non-default mode so a hardcoded Unicode reset fails.
      systemd.services.halmasuit.preStart = ''
        ${pkgs.kbd}/bin/kbd_mode -C /dev/tty8 -a
        ${pkgs.coreutils}/bin/stty -F /dev/tty8 isig echo
      '';

      virtualisation = {
        memorySize = 2048;
        cores      = 2;
        diskSize   = 4096;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
          "-device virtio-keyboard-pci"
          "-device virtio-mouse-pci"
        ];
      };
    };

  testScript = ''
    import re

    def wait_wire(pattern, count=1):
        machine.wait_until_succeeds(
            f"test $(grep -Ec '{pattern}' /tmp/vt.wire) -ge {count}", timeout=30,
        )

    def button(down):
        machine.send_monitor_command(f"mouse_button {int(down)}")

    def wait_keyboard(vt, mode):
        machine.wait_until_succeeds(
            f"LC_ALL=C kbd_mode -C /dev/tty{vt} 2>&1 | grep -F '{mode}'",
            timeout=30,
        )

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF scanout_active", timeout=30
    )
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF 'greeter_spawned'", timeout=30
    )

    # ── 0. halmasuit owns tty8 and brought it to the foreground ──
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF "
        "'home VT opened; halmasuit is its VT_PROCESS controller'",
        timeout=30,
    )
    machine.wait_until_succeeds(
        '[ "$(cat /sys/class/tty/tty0/active)" = tty8 ]', timeout=30
    )
    wait_keyboard(8, "Disabled")
    print("halmasuit owns tty8 (VT_PROCESS) and it is the foreground VT")

    def check_terminal(muted):
        flags = machine.succeed("stty -F /dev/tty8 -a").replace(";", " ").split()
        for flag in ("isig", "echo"):
            assert ("-" + flag if muted else flag) in flags, flags

    check_terminal(True)
    wait_wire("wl_keyboard.*[.]enter")
    wait_wire("wl_pointer.*[.]enter")
    pid = machine.succeed("systemctl show -P MainPID halmasuit").strip()
    # Compare device numbers. The opener can have a different mount
    # namespace, so /proc symlink text need not match bootstrap's.
    devices = f"stat -Lc '%t:%T' /proc/{pid}/fd/* | grep '^d:' | sort | paste -sd,"
    inputs = machine.succeed(devices).strip()
    assert inputs

    def wait_devices():
        # The socket-activated opener restores evdev asynchronously.
        machine.wait_until_succeeds(f'test "$({devices})" = "{inputs}"', timeout=30)

    # A console reset can re-enable translation without a VT switch.
    # Freeze the controller so Ctrl+C races ahead of any periodic check.
    machine.succeed(f"kill -STOP {pid}")
    try:
        machine.succeed("kbd_mode -C /dev/tty8 -f -u", "stty -F /dev/tty8 isig")
        wait_keyboard(8, "Unicode")
        machine.send_key("ctrl-c")
        machine.wait_until_succeeds(
            f"grep -Eq '^ShdPnd:[[:space:]]*[0-9a-f]*[2367abef]$' /proc/{pid}/status",
            timeout=5,
        )
    finally:
        machine.succeed(f"kill -CONT {pid}")
    machine.wait_until_succeeds(
        "journalctl -b -u halmasuit -o cat | grep -F 'stop signal received' | grep SIGINT",
        timeout=5,
    )
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit) = {pid}")
    wait_keyboard(8, "Disabled")
    machine.succeed("journalctl -b -u halmasuit -o cat | grep -F 'VT keyboard mode changed'")
    check_terminal(True)
    # Drift with no key or signal must also be repaired while we own the VT.
    machine.succeed("kbd_mode -C /dev/tty8 -f -u")
    wait_keyboard(8, "Disabled")
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit) = {pid}")

    # ── 1. Chord-driven switch AWAY to tty2 → relsig → RELEASE ──
    # halmasuit is foreground (tty8) so the chord reaches its libinput.
    # VT_ACTIVATE(2) → kernel relsig(tty8) → halmasuit drops DRM master
    # + VT_RELDISP(release) → the switch to tty2 completes (tty2's getty
    # comes up, untouched). THE load-bearing assertion: the cooperative
    # release handshake ran (it does NOT grab tty2, so no vhangup/EIO).
    # Confirm delivery first. Hold a button through release so a stale
    # grab or a forwarded tail will also show up on the wire.
    machine.send_key("a")
    wait_wire("wl_keyboard.*[.]key[(].*, 30, 0[)]")
    button(True)
    wait_wire("wl_pointer.*[.]button[(].*, 272, 1[)]")
    machine.send_key("ctrl-alt-f2")
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF 'VT_RELSIG_HANDLED'",
        timeout=30,
    )
    machine.wait_until_succeeds(
        '[ "$(cat /sys/class/tty/tty0/active)" = tty2 ]', timeout=30
    )
    wait_keyboard(8, "ASCII")
    check_terminal(False)
    wait_keyboard(2, "Unicode")
    print("relsig handled: DRM paused + VT_RELDISP(release) → switched to tty2 (getty)")

    button(False)
    button(True)
    button(False)
    machine.send_key("b")
    machine.send_key("ctrl-alt-shift-esc")
    wait_wire("wl_keyboard.*[.]leave")
    wait_wire("wl_pointer.*[.]leave")
    machine.succeed(f'test -d /proc/{pid}/fd && test -z "$({devices})"')
    for interface in ("keyboard", "pointer"):
        machine.succeed(f"test $(grep -Ec 'wl_{interface}.*[.]enter' /tmp/vt.wire) = 1")

    # ── 2. Switch BACK (chvt 8) → acqsig → reacquire ──
    # The kernel switches tty2→tty8; tty8 is VT_PROCESS so it sends
    # acqsig to halmasuit → reacquire DRM master + VT_RELDISP(ackacq).
    # Also queue a probe and the acquire together, independent of the
    # order in which calloop services input and the VT signalfd.
    machine.succeed(f"kill -STOP {pid}")
    try:
        machine.send_key("d")
        machine.succeed("timeout 15 chvt 8 || true")
    finally:
        machine.succeed(f"kill -CONT {pid}")
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF 'VT_ACQSIG_HANDLED'",
        timeout=30,
    )
    machine.wait_until_succeeds(
        '[ "$(cat /sys/class/tty/tty0/active)" = tty8 ]', timeout=30
    )
    wait_keyboard(8, "Disabled")
    print("acqsig handled: DRM resumed + VT_RELDISP(ackacq) → back on tty8")
    wait_wire("wl_keyboard.*[.]enter", 2)
    wait_wire("wl_pointer.*[.]enter", 2)
    wait_devices()
    machine.send_key("e")
    wait_wire("wl_keyboard.*[.]key[(].*, 18, 0[)]")
    button(True)
    button(False)
    wait_wire("wl_pointer.*[.]button[(].*, 272, 0[)]")
    trace = machine.succeed("grep -E 'wl_(keyboard|pointer).*[.](enter|leave|key|button|modifiers)[(]' /tmp/vt.wire")
    for interface in ("keyboard", "pointer"):
        focus = re.findall(rf"wl_{interface}[@#]\d+\.(enter|leave)\(", trace)
        assert focus == ["enter", "leave", "enter"], trace
    restored = trace.split(".leave(")[-1]
    assert re.search(r"wl_keyboard[@#]\d+\.enter\(.*array\[0\]", restored), trace
    assert re.search(r"\.modifiers\(\d+, 0, 0, 0, 0\)", restored), trace
    # Every key after leave must belong to the fresh E tap. Check the
    # whole trace for B, D and the diagnostic chord as well.
    key_pattern = r"wl_keyboard[@#]\d+\.key\(\d+, \d+, (\d+), (\d+)\)"
    keys = re.findall(key_pattern, trace)
    assert ("30", "1") in keys and all(code not in ("48", "32", "1", "42") for code, _ in keys), trace
    after_leave = re.split(r"wl_keyboard[@#]\d+\.leave\(", trace)[1]
    assert re.findall(key_pattern, after_leave) == [("18", "1"), ("18", "0")], trace
    buttons = re.findall(r"wl_pointer[@#]\d+\.button\(\d+, \d+, 272, (\d+)\)", trace)
    assert buttons == ["1", "1", "0"], trace
    machine.fail("journalctl -b -u halmasuit -o cat | grep -F OVERLAY_OPEN")

    # ── 3. Second chord switch (multi-switch: both take effect) ──
    # halmasuit is foreground on tty8 again; a SECOND chord to a
    # different VT must also work. The home-VT model has no per-switch
    # TIOCSCTTY (it owns tty8 for its whole life), so the old R2.2
    # "second switch EPERMs on TIOCSCTTY" failure mode is gone by
    # construction — this pins that.
    machine.send_key("ctrl-alt-f3")
    machine.wait_until_succeeds(
        '[ "$(cat /sys/class/tty/tty0/active)" = tty3 ]', timeout=30
    )
    wait_keyboard(8, "ASCII")
    check_terminal(False)
    # The next acquire must save the current mode afresh.
    machine.succeed("kbd_mode -C /dev/tty8 -u")
    machine.succeed("timeout 15 chvt 8 || true")
    machine.wait_until_succeeds(
        '[ "$(cat /sys/class/tty/tty0/active)" = tty8 ]', timeout=30
    )
    wait_keyboard(8, "Disabled")
    wait_wire("wl_keyboard.*[.]enter", 3)
    wait_devices()
    machine.succeed(f"test $(systemctl show -P MainPID halmasuit) = {pid}")
    print("second chord switch (tty8→tty3→tty8) also took effect")

    machine.succeed("systemctl stop halmasuit.service")
    wait_keyboard(8, "Unicode")
    check_terminal(False)

    print("=" * 70)
    print("PASS: home-VT cooperative loop — halmasuit owns tty8, a chord")
    print("      VT_ACTIVATE(2) drove relsig→release→tty2, and chvt 8 drove")
    print("      acqsig→reacquire→tty8 (markers + kernel VT state asserted).")
    print("=" * 70)
  '';
}
