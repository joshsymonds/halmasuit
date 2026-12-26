# tests/visual-foreground.nix — epic layer F2 gate.
#
# Proves the greetd-lifecycle-driven foreground swap on the REAL
# mechanism: halmasuit's internal wallpaper plane (composited from
# frame 0, persistent) + a socket-activated layer-shell greeter.
# halmasuit-vm-client drives real PAM authentication. The broker
# launches an xdg_toplevel client on the login's own Wayland socket.
# Once both swap conditions hold, the renderer closes the greeter
# lease and promotes the session.
#
# Asserts: ForegroundChanged ordering (greeter→session), halmasuit
# PID continuous across the swap (login-flash invariant on the real
# path), and — the point — no-flash continuity across the WHOLE
# transition, via TWO orthogonal live gates:
#
#   * Per-scene sampled exact-IMAGE goldens (ssimulacra2) — the
#     greeter scene and the post-swap session scene each compared
#     pixel-for-pixel against their checked-in goldens (content
#     correctness at the settled phases).
#
#   * The 100%-of-`frame_rendered`-stream no-flash gate
#     (`visual.assert_no_flash_stream`) — EVERY composited frame
#     across the real greeter→session swap checked as EXACT facts,
#     zero tolerance. A sampled settled-scene golden cannot see a
#     transient one-frame flash at the swap instant; the stream gate
#     can. Both are live; neither replaces the other.
#

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-toplevel-test-client,
  halmasuit-vm-client,
  ssimulacra2-cli,
}:

let
  pkgs = import nixpkgs { inherit system; };
  fixture = ./fixtures/splash-test.png;
  # The session the broker's session-leader child execs as the
  # authenticated user: a wrapper that gives it the wayland env then
  # runs the xdg_toplevel client (a stand-in for niri — G wires the
  # real one).
  sessionCmd = pkgs.writeShellScript "halmasuit-test-session" ''
    export HALMASUIT_TESTCLIENT_COLOR=#FF22AA
    exec ${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client
  '';
in
pkgs.testers.runNixOSTest {
  name = "visual-foreground";

  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine =
    { pkgs, ... }:
    {
      imports = [
        ../nix/module.nix
        ./lib/test-user.nix
      ];

      services.halmasuit = {
        enable         = true;
        package        = halmasuit; # halmasuit-debug via flake
        # Compositor relays auth to the privileged halmasuit-session
        # broker (Epic R3/A4); enabling it auto-provisions the broker.
        session.package = halmasuit-session;
        greeterUid     = 999;
        greeterGroup   = "halmasuit-greeter";
        compositorUid  = 998;
        wallpaper = { type = "image"; source = fixture; };
        # The greeter: a fullscreen keyboard-interactive layer client
        # over halmasuit's internal wallpaper plane. halmasuit's tracked
        # child — killed on start_session.
        greeterCommand = "${pkgs.writeShellScript "halmasuit-fg-greeter" ''
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          export HALMASUIT_TESTCLIENT_LAYER=top
          export HALMASUIT_TESTCLIENT_COLOR=#2255FF
          exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
        ''}";
      };

      # Alice needs her own UID and GID above the broker's floor.
      # test-user.nix already uses 1000.
      users.users.alice = {
        isNormalUser = true;
        uid          = 1001;
        group        = "alice";
        password     = "testpassword";
      };
      users.groups.alice.gid = 1001;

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

      environment.systemPackages = [ halmasuit-vm-client ];

      systemd.tmpfiles.rules = [ "d /run/hsnap 0777 root root -" ];
      systemd.services.halmasuit.serviceConfig.ReadWritePaths = [ "/run/hsnap" ];

      virtualisation = {
        memorySize = 2048;
        cores      = 2;
        diskSize   = 2048;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
        ];
      };
    };

  testScript = ''
    import os
    import sys
    import time

    sys.path.insert(0, "${./lib}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")
    os.environ.setdefault("GOLDENS_DIR", "${./goldens}")

    import visual

    def fg_events():
        return [
            e["to"] for e in visual.introspect_events(machine)
            if e["event"] == "foreground_changed"
        ]

    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("halmasuit.service")

    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF scanout_active", timeout=30
    )
    # The wallpaper plane is composited internally from frame 0.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -qF client_first_frame", timeout=30
    )
    machine.wait_until_succeeds("busctl --system status org.halmasuit", timeout=30)

    # Greeter (greeterCommand child) up + foreground=Greeter.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF foreground_changed", timeout=30
    )
    assert "greeter" in fg_events(), f"expected greeter foreground; got {fg_events()}"
    time.sleep(1)
    visual.assert_matches_golden(machine, "foreground-greeter")

    halmasuit_pid = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()

    # Drive a REAL greetd full-auth as the greeter uid; the broker
    # authenticates against real pam_unix and its session-leader child
    # execs the xdg_toplevel client.
    machine.succeed("printf 'testpassword' > /tmp/alice.pw")
    machine.succeed("chown halmasuit-greeter:halmasuit-greeter /tmp/alice.pw")
    machine.succeed("chmod 600 /tmp/alice.pw")
    machine.succeed(
        "runuser -u halmasuit-greeter -- "
        "halmasuit-vm-client full-auth /run/halmasuit/greetd.sock alice "
        "--password-file /tmp/alice.pw "
        "--cmd ${sessionCmd} "
        "--timeout 20"
    )

    # greetd lifecycle → foreground=Session, session toplevel maps.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF "
        "'xdg_toplevel mapped as fullscreen foreground'",
        timeout=60,
    )
    # The map log fires in `new_toplevel` at role-creation, BEFORE the
    # session client commits its first buffer. The foreground swap is
    # gated on that first buffer (`session_first_frame`), so it lands a
    # beat later. Wait for the foreground_changed→session transition
    # itself (state-based polling, not a sleep) before asserting
    # ordering, so the assert never races the buffer commit.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | "
        "grep foreground_changed | grep -q session",
        timeout=60,
    )
    assert fg_events()[:2] == ["greeter", "session"], (
        f"foreground ordering wrong: {fg_events()}"
    )

    # halmasuit did NOT restart across the real greeter→session swap.
    pid_now = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()
    assert pid_now == halmasuit_pid, (
        f"halmasuit restarted across the swap: {halmasuit_pid} -> {pid_now}"
    )
    print(f"PASS: halmasuit pid {halmasuit_pid} continuous across greeter→session")

    time.sleep(1)
    visual.assert_matches_golden(machine, "foreground-session")

    # The point: no black/uncovered/degenerate frame ANYWHERE across
    # the REAL greeter→session swap. Asserted over 100% of the
    # frame_rendered stream as exact facts (clear_pixel_count==0 once
    # the background mapped, never degenerate, backdrop mapped once and
    # never resized), zero tolerance — catches a transient one-frame
    # flash at the swap instant that the two sampled settled-scene
    # goldens above cannot observe.
    visual.assert_no_flash_stream(machine)

    print("visual-foreground: ALL ASSERTIONS PASSED")
  '';
}
