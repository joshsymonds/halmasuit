# All three contracts observe the same first login. Take the two scene
# snapshots and check the frame stream before the single destructive step.
# Each standalone entry selects its own checks from the same driver.
{
  name ? "visual-lifecycle",
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  halmasuit-toplevel-test-client,
  halmasuit-vm-client,
  ssimulacra2-cli ? null,
}:

let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; };
  cases = if name == "visual-lifecycle" then [
    "visual-foreground"
    "visual-revert"
    "visual-pidfd-revert"
  ] else [ name ];
  snapshots = builtins.elem "visual-foreground" cases;
  sessionCmd = pkgs.writeShellScript "halmasuit-test-session" ''
    export HALMASUIT_TESTCLIENT_COLOR=#FF22AA
    exec ${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client
  '';
in
pkgs.testers.runNixOSTest {
  inherit name;
  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = pkgs.lib.optionals snapshots [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine = { pkgs, ... }: {
    imports = [
      (import ./lib/lifecycle-machine.nix {
        inherit halmasuit halmasuit-session halmasuit-vm-client snapshots;
      })
    ];

    services.halmasuit = {
      wallpaper = { type = "image"; source = ./fixtures/splash-test.png; };
      greeterCommand = "${pkgs.writeShellScript "halmasuit-fg-greeter" ''
        export HALMASUIT_TESTCLIENT_KEYBOARD=1
        export HALMASUIT_TESTCLIENT_LAYER=top
        export HALMASUIT_TESTCLIENT_COLOR=#2255FF
        exec ${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client
      ''}";
    };

    virtualisation = {
      memorySize = 2048;
      cores = 2;
      diskSize = 2048;
    };
  };

  testScript = ''
    import sys

    sys.path.insert(0, "${driverInputs.lifecycle}")
    ${pkgs.lib.optionalString snapshots ''
      import os
      os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")
      os.environ.setdefault("GOLDENS_DIR", "${driverInputs.goldens [ "foreground-greeter" "foreground-session" ]}")
    ''}
    import lifecycle

    lifecycle.run(machine, subtest, "${sessionCmd}", ${builtins.toJSON cases})
  '';
}
