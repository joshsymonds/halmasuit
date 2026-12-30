# The keyboard contracts share a production VM and get separate renderer
# and greeter lifetimes. Popup needs halmasuit-debug for Snapshot, so it
# keeps its own boot and absolute pointer fixture.
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-layer-shell-test-client,
  only ? null,
}:

let
  pkgs = import nixpkgs { inherit system; };
  client = "${halmasuit-layer-shell-test-client}/bin/halmasuit-layer-shell-test-client";
  contracts = if only == null then [ "halmasuit-input" "halmasuit-greeter-focus" ] else [ only ];
in
pkgs.testers.runNixOSTest {
  name = if only == null then "halmasuit-greeter-contracts" else only;

  skipTypeCheck = true;

  interactive.nodes.machine = { ... }: {
    virtualisation.qemu.options = pkgs.lib.optionals (only != "halmasuit-greeter-focus") [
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
        package         = halmasuit;
        session.package = halmasuit-session;
        greeterUid      = 999;
        greeterGroup    = "halmasuit-greeter";
        compositorUid   = 998;
        # Boot directly into the selected fixture, including in driverInteractive.
        # Only the grouped driver changes the selector, with the renderer stopped.
        greeterCommand = "${pkgs.writeShellScript "halmasuit-keyboard-greeter" ''
          contract=${builtins.head contracts}
          if [[ -e /run/greeter-contract ]]; then
            read -r contract < /run/greeter-contract || exit 1
          fi
          export HALMASUIT_TESTCLIENT_KEYBOARD=1
          case "$contract" in
            halmasuit-input)
              exec ${client}
              ;;
            halmasuit-greeter-focus)
              export HALMASUIT_TESTCLIENT_LAYER=overlay
              export HALMASUIT_TESTCLIENT_CONTINUOUS=1
              HALMASUIT_TESTCLIENT_TAG=A ${client} &
              HALMASUIT_TESTCLIENT_TAG=B ${client} &
              wait
              ;;
            *) exit 1 ;;
          esac
        ''}";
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

      virtualisation = {
        memorySize = 1024;
        cores      = 1;
        diskSize   = 1024;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
          # An evdev keyboard libinput enumerates; machine.send_key
          # drives it.
          "-device virtio-keyboard-pci"
        ];
      };
    };

  testScript = builtins.readFile ./lib/greeter-keyboard.py + ''
    run_contracts(machine, subtest, ${builtins.toJSON contracts})
    machine.succeed("systemctl cat 'halmasuit-greeter@.service' | grep -qx LimitCORE=0")
  '';
}
