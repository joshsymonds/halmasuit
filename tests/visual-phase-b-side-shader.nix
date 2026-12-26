# tests/visual-phase-b-side-shader.nix — Phase B golden-boot,
# side-volume LUKS × shader wallpaper. Epic #35 cell (side, shader).
#
# Same end-to-end claim as visual-phase-b-side-image.nix; only the
# wallpaper variant differs. testScript body shared via
# tests/lib/phase_b_testscript.py.

{
  system,
  nixpkgs,
  niri-flake,
  dms,
  dank-greeter,
  halmasuit-debug,
  halmasuit-luks,
  halmasuit-session,
  halmasuit-vm-client,
  ssimulacra2-cli,
}:

let
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
  firmware = import ./lib/firmware-fixture.nix { inherit pkgs; };
in
pkgs.testers.runNixOSTest {
  name = "visual-phase-b-side-shader";

  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine = {
    # The direct-kernel VM has no real firmware bitmap. Feed the same
    # captured-file layout used by the vkms scanout test to the initrd.
    services.halmasuit.rendering.firmwareDissolve = "fit";
    boot.initrd.systemd.storePaths = [ firmware ];
    boot.initrd.systemd.services.halmasuit.environment.HALMASUIT_FIRMWARE_CAPTURE = "${firmware}";
    # Follow the same PID through both switch-root and shutdown.
    boot.initrd.systemd.services.halmasuit.environment.HALMASUIT_LIVENESS_INTERVAL_MS = "25";
    boot.kernelParams = [ "printk.devkmsg=on" ];
    imports = [
      ../nix/module.nix
      (import ./lib/phase-b-golden.nix {
        wallpaper = {
          type = "shader";
          source = ./fixtures/wallpaper-shader.glsl;
        };
        lukshape = "side-volume";
        inherit halmasuit-debug halmasuit-luks halmasuit-session
                halmasuit-vm-client niri-flake dms dank-greeter;
        wallpaperStorePaths = [ ./fixtures/wallpaper-shader.glsl ];
      })
    ];
  };

  testScript = ''
    import os
    import re
    import sys

    sys.path.insert(0, "${./lib}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")
    os.environ.setdefault("GOLDENS_DIR", "${./goldens}")

    import phase_b_testscript
    import shutdown_testscript
    import visual

    pid = phase_b_testscript.run(
        machine, visual,
        cell_name="phase-b-side-shader",
        lukshape="side-volume",
        no_flash_mode="strict",
    )
    boot = machine.succeed(f"journalctl -b _PID={pid} -o cat --no-pager | grep -F 'firmware dissolve'")
    assert boot.count("firmware dissolve started") == 1, boot
    assert boot.count("firmware dissolve finished") == 1, boot
    print(f"PASS: pid {pid} dissolved firmware into the shader once across boot")
    machine.wait_until_succeeds(
        "busctl --system call org.freedesktop.login1 /org/freedesktop/login1 "
        "org.freedesktop.login1.Manager ListInhibitors "
        f"| grep -E '\"shutdown\" \"halmasuit\" \"[^\"]*\" \"delay\" [0-9]+ {pid}( |$)'",
        timeout=30,
    )
    # A watcher spawned after the UID change must drop inherited CAP_KILL.
    status = machine.succeed(
        f"for t in /proc/{pid}/task/*; do "
        "if test \"$(cat $t/comm)\" = login1-watcher; then cat $t/status; fi; done"
    )
    for name in ("CapPrm", "CapEff", "CapBnd"):
        assert re.search(rf"^{name}:\s*0+$", status, re.MULTILINE), status
    console = shutdown_testscript.shutdown_and_check(machine, pid, assert_frame_advancement=True)
    start = re.search(rf"halmasuit-shutdown-liveness pid={pid} frames=\d+ init", console)
    assert start, (
        "the compositor never entered wallpaper-only shutdown after the boot pivot"
    )
    # The broker can report session exit and the leader pidfd can become
    # readable while logind is stopping niri. Neither means logout here.
    tail = console[start.end():]
    assert "greeter_spawned" not in tail and "foreground_changed" not in tail, (
        "a client reclaimed the foreground during shutdown"
    )
    print(f"PASS: pid {pid} handled shutdown after the boot pivot")
  '';
}
