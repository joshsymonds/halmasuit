# tests/visual-niri-session.nix — epic G-layer R2/R4: the REAL niri
# as the broker-launched session, over the wallpaper.
#
# Forks visual-foreground.nix, swapping the xdg_toplevel STAND-IN
# session for unmodified upstream niri (pinned via halmasuit's
# niri-flake input — the same revision gnomon runs). The arc:
#
#   halmasuit (wallpaper from frame 0) + a layer-shell greeter stand-in
#   → halmasuit-vm-client drives a REAL greetd full-auth → compositor
#   relays to the privileged halmasuit-session broker (real pam_unix)
#   → the broker forks and drops privileges before launching the
#   session as the authenticated user → that session is `niri`,
#   nested as a Wayland client of halmasuit (WAYLAND_DISPLAY set ⇒
#   niri's winit backend, not TTY/DRM).
#
# The broker supplies HOME and the per-login WAYLAND_DISPLAY through
# PAM. The fixture gives niri a writable runtime directory for its clients.
#
# Asserts: real auth → niri running (`pgrep -x niri`) as the
# fullscreen foreground xdg_toplevel; halmasuit PID continuous across
# the real greeter→niri swap; `assert_no_flash_stream` (frame-0
# anchored) over the WHOLE transition; a human-inspected niri-session
# golden. Greeter stays the layer-shell stand-in (real DankGreeter is
# the next task).

{
  system,
  nixpkgs,
  niri-flake,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-vm-client,
  ssimulacra2-cli,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs {
    inherit system;
    # niri-flake's pinned niri-unstable may pull unfree deps
    # transitively.
    config.allowUnfree = true;
  };

  # Unmodified upstream niri, the exact revision gnomon runs (via
  # halmasuit's niri-flake input — never vendored or patched).
  niri = niri-flake.packages.${system}.niri-unstable;

  # Minimal valid niri config: empty workspace, no autostart, no
  # keybinds needed — the gate only needs niri to come up as
  # halmasuit's nested Wayland client and map its toplevel. Kept
  # deliberately tiny so the gate proves the broker→niri handover, not
  # a niri configuration.
  niriConfig = pkgs.writeText "niri-config.kdl" ''
    input {
        keyboard {
            xkb {
            }
        }
    }

    output "*" {
    }

    layout {
    }

    // No spawn-at-startup, no animations — minimal, deterministic.
    animations {
        off
    }
  '';

  sessionCmd = pkgs.writeShellScript "halmasuit-niri-session" ''
    # The inherited WAYLAND_DISPLAY is absolute, independent of where
    # niri binds its own wayland-N socket.
    export XDG_RUNTIME_DIR=/run/halmasuit-niri
    # Strategy A (headless real-niri render): force Mesa software
    # rasterization. The headless virtio-gpu-pci VM has no working
    # GL/EGL device (vdrm/radv/zink/dri2 all fail); llvmpipe makes
    # niri's smithay GLES renderer run on CPU, deterministically —
    # the same software-render thesis as halmasuit's offscreen path.
    export LIBGL_ALWAYS_SOFTWARE=1
    export GALLIUM_DRIVER=llvmpipe
    export MESA_LOADER_DRIVER_OVERRIDE=llvmpipe
    # Don't let Mesa probe the virtio-gpu DRI device at all (the
    # vdrm_device_connect failure that preceded niri's panic).
    export LIBGL_DRI3_DISABLE=1
    exec ${niri}/bin/niri --config ${niriConfig}
  '';
in
pkgs.testers.runNixOSTest {
  name = "visual-niri-session";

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
        enable          = true;
        package         = halmasuit; # halmasuit-debug via flake
        session.package = halmasuit-session;
        greeterUid      = 999;
        greeterGroup    = "halmasuit-greeter";
        compositorUid   = 998;
        wallpaper = { type = "image"; source = ./fixtures/wallpaper.png; };
        # Greeter: the layer-shell stand-in over the wallpaper (real
        # DankGreeter is the next task). halmasuit's tracked child —
        # killed on start_session.
        greeterCommand = "${pkgs.writeShellScript "halmasuit-niri-greeter" ''
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          export HALMASUIT_TESTCLIENT_LAYER=top
          export HALMASUIT_TESTCLIENT_COLOR=#2255FF
          exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
        ''}";
      };

      # Alice needs a primary GID above the broker's floor.
      # test-user.nix already takes UID 1000.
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

      systemd.tmpfiles.rules = [
        "d /run/hsnap 0777 root root -"
        # niri's own XDG_RUNTIME_DIR for its listening socket — owned
        # by the authed session user (alice, uid/gid 1001), 0700.
        "d /run/halmasuit-niri 0700 alice alice -"
      ];
      systemd.services.halmasuit.serviceConfig.ReadWritePaths = [ "/run/hsnap" ];

      virtualisation = {
        memorySize = 4096;
        cores      = 4;
        diskSize   = 4096;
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

    sys.path.insert(0, "${driverInputs.visual}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")
    os.environ.setdefault("GOLDENS_DIR", "${driverInputs.goldens [ "niri-session" ]}")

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
    # Wallpaper composited from frame 0.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | grep -qF client_first_frame", timeout=30
    )
    machine.wait_until_succeeds("busctl --system status org.halmasuit", timeout=30)

    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF foreground_changed", timeout=30
    )
    assert "greeter" in fg_events(), f"expected greeter foreground; got {fg_events()}"

    halmasuit_pid = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()

    # Drive a REAL greetd full-auth as the greeter uid; the broker
    # authenticates against real pam_unix and its session-leader child
    # execs niri as alice.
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

    # Real niri is the broker-launched session.
    machine.wait_until_succeeds("pgrep -x niri", timeout=60)
    machine.wait_until_succeeds(
        "journalctl -u halmasuit | grep -qF "
        "'xdg_toplevel mapped as fullscreen foreground'",
        timeout=60,
    )
    # The map log fires in `new_toplevel` at role-creation, BEFORE the
    # session client commits its first buffer. The foreground swap is
    # gated on that first buffer (`session_first_frame`), so it lands a
    # beat later — with real niri the map→first-buffer gap is wide
    # enough to lose a race if we assert immediately. Wait for the
    # foreground_changed→session transition itself (state-based
    # polling, not a sleep) before asserting ordering.
    machine.wait_until_succeeds(
        "journalctl -u halmasuit -o cat | "
        "grep foreground_changed | grep -q session",
        timeout=60,
    )
    assert fg_events()[:2] == ["greeter", "session"], (
        f"foreground ordering wrong: {fg_events()}"
    )

    # halmasuit did NOT restart across the real greeter→niri swap.
    pid_now = machine.succeed(
        "systemctl show -p MainPID --value halmasuit.service"
    ).strip()
    assert pid_now == halmasuit_pid, (
        f"halmasuit restarted across the swap: {halmasuit_pid} -> {pid_now}"
    )
    print(f"PASS: halmasuit pid {halmasuit_pid} continuous across greeter→niri")

    time.sleep(2)
    visual.assert_matches_golden(machine, "niri-session")

    # No black/uncovered/degenerate frame ANYWHERE across the REAL
    # greeter→niri swap — 100% of the frame_rendered stream, frame-0
    # anchored, zero tolerance (epic G1/R3).
    visual.assert_no_flash_stream(machine)

    print("visual-niri-session: ALL ASSERTIONS PASSED")
  '';
}
