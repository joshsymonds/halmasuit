# Epic #71 R-honest.7 — cooperative VT-switch round-trip (home-VT model).
#
# Proves the REAL halmasuit compositor's cooperative VT loop end-to-end.
# halmasuit owns its HOME vt (tty8) as the kernel's VT_PROCESS
# controller — opened in its root startup window, brought to the
# foreground at startup. A switch is a plain VT_ACTIVATE(target) on that
# controlling-tty fd; the kernel sends the cooperative relsig (a
# REALTIME signal — SIGUSR1/2 get stolen by Mesa/EGL threads,
# freedesktop #87322) to halmasuit's dedicated signalfd, which drops DRM
# master + VT_RELDISP(release); switching back fires acqsig → reacquire
# + VT_RELDISP(ackacq).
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
# Asserts journal markers AND kernel VT state (/sys/class/tty/tty0/
# active) — both observable in headless (no pixels needed). State-based
# polling throughout (wait_until_succeeds).

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
}:

let
  pkgs = import nixpkgs { inherit system; };

  testGreeter = pkgs.writeShellScript "halmasuit-vtcoop-greeter" ''
    exec ${pkgs.coreutils}/bin/sleep infinity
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
        ];
      };
    };

  testScript = ''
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
    # A console reset can re-enable translation without a VT switch.
    # Freeze the controller so Ctrl+C races ahead of any periodic check.
    pid = machine.succeed("systemctl show -P MainPID halmasuit").strip()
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

    # ── 2. Switch BACK (chvt 8) → acqsig → reacquire ──
    # The kernel switches tty2→tty8; tty8 is VT_PROCESS so it sends
    # acqsig to halmasuit → reacquire DRM master + VT_RELDISP(ackacq).
    machine.succeed("timeout 15 chvt 8 || true")
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF 'VT_ACQSIG_HANDLED'",
        timeout=30,
    )
    machine.wait_until_succeeds(
        '[ "$(cat /sys/class/tty/tty0/active)" = tty8 ]', timeout=30
    )
    wait_keyboard(8, "Disabled")
    print("acqsig handled: DRM resumed + VT_RELDISP(ackacq) → back on tty8")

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
