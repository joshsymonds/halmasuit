# The first case also selects the boot greeter for test-vm-drive. Only the
# selected clients enter the guest closure, including on standalone builds.
args@{ system, nixpkgs, halmasuit, halmasuit-session, ssimulacra2-cli, ... }:
cases:

let
  driverInputs = import ../driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { inherit system; config.allowUnfree = true; };
  clients = {
    visual-sync-subsurface = args.halmasuit-subsurface-test-client;
    visual-deferred-configure = args.halmasuit-deferred-configure-test-client;
    visual-popup = args.halmasuit-popup-test-client;
  };
  first = builtins.head cases;
  greeter = "/run/halmasuit-protocol-client";
in
pkgs.testers.runNixOSTest {
  name = if builtins.length cases == 1 then first else "visual-protocols";
  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = [
      "-device virtio-vga-gl"
      "-display gtk,gl=on"
    ];
  };

  nodes.machine = { lib, ... }: {
    imports = [
      ../../nix/module.nix
      ./test-user.nix
    ];

    services.halmasuit = {
      enable          = true;
      package         = halmasuit; # halmasuit-debug via flake (frame_audit events)
      session.package = halmasuit-session;
      greeterUid      = 999;
      greeterGroup    = "halmasuit-greeter";
      compositorUid   = 998;
      wallpaper       = { type = "image"; source = ../fixtures/wallpaper.png; };
      greeterCommand  = greeter;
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

    # The real socket-activated supervisor execs the selected binary directly.
    # Keep the selector outside the renderer's writable runtime directory.
    systemd.tmpfiles.rules = [
      "L ${greeter} - - - - /run/${first}"
      "d /run/hsnap 0777 root root -"
    ] ++ map (name: "L /run/${name} - - - - ${lib.getExe clients.${name}}") cases;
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

    sys.path.insert(0, "${driverInputs.visual}")
    os.environ["PATH"] = "${ssimulacra2-cli}/bin:" + os.environ.get("PATH", "")

    ${builtins.readFile ./protocol-checks.py}

    run_protocols(machine, subtest, "${greeter}", ${builtins.toJSON cases})
  '';
}
