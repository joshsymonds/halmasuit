# Opt-in CPU comparison. Run the two guests serially on an idle host.
# Both use the same virtio mode, llvmpipe, empty desktop and SHM client.
# The guest's wp_presentation clock measures compositor feedback, including
# VM scheduling noise. It cannot measure photons or predict hardware rates.
# Include all 120 submissions, with no warmup. Keep the raw traces for
# investigating tails. Use the .driver for a fresh run on each invocation.
{
  system,
  nixpkgs,
  niri-flake,
  niri-hosted,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-toplevel-test-client,
  halmasuit-vm-client,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };

  # The pinned TTY backend refuses software EGL (cross-device dmabuf
  # imports are unsafe). This private build has one card and one SHM
  # client. Leave KMS, vblank handling and presentation feedback intact.
  standalone = niri-flake.packages.${system}.niri-unstable.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [ ./lib/niri-kms-llvmpipe.patch ];
  });

  config = pkgs.writeText "pacing.kdl" ''
    output "Virtual-1" {
        scale 1
    }
    animations {
        off
    }
  '';

  # Capture the sockets from a child, after Niri replaces its upstream
  # WAYLAND_DISPLAY. Use the direct session pattern of visual-niri-session.
  ready = pkgs.writeShellScript "pacing-ready" ''
    printf '%s\n' "$WAYLAND_DISPLAY" "$NIRI_SOCKET" > "$XDG_RUNTIME_DIR/sockets"
  '';
  session = hosted: pkgs.writeShellScript "pacing-niri" ''
    export XDG_RUNTIME_DIR=/run/pacing
    export LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe
    ${if hosted then ''
      export HALMASUIT_HOSTED=1 MESA_LOADER_DRIVER_OVERRIDE=llvmpipe LIBGL_DRI3_DISABLE=1
    '' else ''
      unset WAYLAND_DISPLAY WAYLAND_SOCKET DISPLAY
      export LIBSEAT_BACKEND=seatd
    ''}
    exec ${if hosted then niri-hosted else standalone}/bin/niri --config ${config} -- ${ready}
  '';

  common = {
    imports = [ ./lib/test-user.nix ];
    # The broker also checks the primary GID against UID_MIN.
    users.users.test.group = "test";
    users.groups.test.gid = 1000;
    hardware.graphics.enable = true;
    systemd.tmpfiles.rules = [ "d /run/pacing 0700 test test -" ];
    virtualisation = {
      memorySize = 4096;
      cores = 4;
      diskSize = 4096;
      qemu.options = [
        "-vga none"
        "-device virtio-gpu-pci,max_outputs=1,xres=1280,yres=800"
      ];
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "halmasuit-pacing";
  skipTypeCheck = true;

  nodes.native = {
    imports = [ common ];
    # Same libseat backend as drm-master-probe-phase4.
    services.seatd.enable = true;
    users.users.test.extraGroups = [ "seat" ];
    systemd.services.pacing = {
      requires = [ "seatd.service" ];
      wants = [ "systemd-udev-settle.service" ];
      after = [ "seatd.service" "systemd-udev-settle.service" ];
      serviceConfig = {
        User = "test";
        ExecStart = "${session false}";
      };
    };
  };

  nodes.hosted = {
    imports = [ common ../nix/module.nix ];
    services.halmasuit = {
      enable = true;
      package = halmasuit;
      session.package = halmasuit-session;
      rendering.backend = "software";
      greeterCommand = "${pkgs.writeShellScript "pacing-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1 HALMASUIT_TESTCLIENT_LAYER=top
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
      ''}";
    };
  };

  testScript = ''
    import json
    import shlex
    import sys

    sys.path.insert(0, "${driverInputs.pacing}")
    import pacing

    def run(vm, label, niri):
        vm.wait_until_succeeds("test -s /run/pacing/sockets", timeout=90)
        display, socket = vm.succeed("cat /run/pacing/sockets").splitlines()
        assert display.startswith("wayland-"), display
        launch = shlex.join([
            "runuser", "-u", "test", "--", "env", "XDG_RUNTIME_DIR=/run/pacing",
            f"WAYLAND_DISPLAY={display}", f"NIRI_SOCKET={socket}",
        ])
        outputs = json.loads(vm.succeed(f"{launch} {niri}/bin/niri msg -j outputs"))
        assert outputs.keys() == {"Virtual-1"}, outputs
        head = outputs["Virtual-1"]
        assert head["current_mode"] is not None and head["logical"]["scale"] == 1, head
        mode = head["modes"][head["current_mode"]]
        result = pacing.measure(
            vm, launch, "${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client",
            f"/run/pacing/{label}.jsonl", "Virtual-1", mode["refresh_rate"], frames=120,
        )
        result["size"] = [mode["width"], mode["height"]]
        return result

    native.start()
    native.wait_for_unit("multi-user.target")
    native.succeed("systemctl start pacing.service")
    baseline = run(native, "native", "${standalone}")
    native.shutdown()

    hosted.start()
    hosted.wait_for_unit("multi-user.target")
    hosted.wait_until_succeeds(
        "journalctl -b -o cat | grep -F 'layer-shell-test-client: keyboard enter'", timeout=60
    )
    hosted.succeed(
        "runuser -u halmasuit-greeter -- ${halmasuit-vm-client}/bin/halmasuit-vm-client "
        "full-auth /run/halmasuit/greetd.sock test --password-file ${pkgs.writeText "test.pw" "test"} "
        "--cmd ${session true} --timeout 20"
    )
    hosted.wait_until_succeeds(
        "journalctl -b -u halmasuit -o cat | grep -F foreground_changed | grep -F session",
        timeout=90,
    )
    nested = run(hosted, "hosted", "${niri-hosted}")
    for key in ("size", "mode_millihz"):
        assert baseline[key] == nested[key], (baseline, nested)
    report = json.dumps({"native": baseline, "hosted": nested}, indent=2)
    (hosted.out_dir / "pacing.json").write_text(report + "\n")
  '';
}
