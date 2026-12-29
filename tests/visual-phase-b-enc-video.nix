# tests/visual-phase-b-enc-video.nix — Phase B golden-boot,
# encrypted-root LUKS × video wallpaper. Epic #35 cell (enc, video).
# Final matrix cell.
#
# Combines enc-image's specialisation pattern (lukshape =
# "encrypted-root") with side-video's wallpaper config + relaxed
# suffix-anchored no-flash. testScript body shared via
# tests/lib/phase_b_testscript.py.

{
  system,
  nixpkgs,
  niri-flake,
  dms,
  dank-greeter,
  halmasuit-debug,
  halmasuit-decoder,
  halmasuit-luks,
  halmasuit-session,
  halmasuit-vm-client,
  ssimulacra2-cli,
}:

let
  inputs = import ./phase-b-inputs.nix { inherit pkgs; };
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
  inherit (inputs) videoFixture fallbackFixture;
in
pkgs.testers.runNixOSTest {
  name = "visual-phase-b-enc-video";

  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine = {
    imports = [
      ../nix/module.nix
      (import ./lib/phase-b-golden.nix {
        wallpaper = {
          type = "video";
          source = videoFixture;
          loop = true;
          fallback = fallbackFixture;
        };
        lukshape = "encrypted-root";
        inherit halmasuit-debug halmasuit-decoder halmasuit-luks
                halmasuit-session halmasuit-vm-client niri-flake dms dank-greeter;
        wallpaperStorePaths = [ videoFixture fallbackFixture ];
      })
    ];
  };

  testScript = ''
    import os
    import sys

    sys.path.insert(0, "${inputs.scripts}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")

    import visual
    import phase_b_testscript

    phase_b_testscript.run(
        machine, visual,
        cell_name="phase-b-enc-video",
        lukshape="encrypted-root",
        no_flash_mode="suffix",
    )
  '';
}
