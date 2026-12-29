# Opt-in recording only. No dependency from checks or the production profile.
{ flake, turn ? null }:
let
  pkgs = flake.inputs.nixpkgs.legacyPackages.x86_64-linux;
  scripts = import ../driver-inputs.nix pkgs.lib;
  volume = pkgs.runCommand "film-luks.qcow2" { } ''
    truncate -s 64M disk
    printf 'luks-test-unlock-secret' | ${pkgs.cryptsetup}/bin/cryptsetup \
      luksFormat -q --iter-time 1 --pbkdf pbkdf2 disk -
    ${pkgs.qemu_kvm}/bin/qemu-img convert -f raw -O qcow2 disk "$out"
  '';
  vm = pkgs.testers.runNixOSTest {
    name = "film";
    extraPythonPackages = ps: [ ps.pillow ];
    nodes.machine = { config, ... }: {
      imports = [ flake.nixosModules.continuity ../lib/test-user.nix ]
        ++ pkgs.lib.optional (turn != null) (import ../hw/turn-lab.nix {
          hs = flake;
          dmsSource = flake.inputs.dms;
          variant = turn;
        });
      users.users.test.group = "test";
      users.groups.test.gid = 1000;
      # A virgl guest can produce thousands of trace lines after a turn.
      # Keep them in the journal. Serial forwarding stalls the test driver.
      services.journald.settings.Journal.MaxLevelConsole =
        pkgs.lib.mkIf (turn != null) (pkgs.lib.mkForce "warning");
      assertions = [{
        assertion = with config.services.halmasuit;
          systemLock && !diagnostic.kernelLog && diagnostic.recordFrames == null;
        message = "Film requires system lock and no diagnostic capture.";
      }];

      virtualisation = {
        cores = 8;
        vlans = [ ];
        memorySize = 6144;
        diskSize = 8192;
        emptyDiskImages = [ 64 ];
        qemu.package = pkgs.lib.mkForce pkgs.qemu_kvm;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-gl-pci,max_outputs=1,xres=1280,yres=800"
          "-display dbus,gl=on,rendernode=/dev/dri/renderD128"
          "-machine dump-guest-core=off"
        ];
      };

      # Require the interactive side volume before initrd cleanup, while
      # udev can still acknowledge the device-mapper activation.
      boot.kernelParams = [ "rd.systemd.mask=systemd-ask-password-console.path" ];
      boot.initrd = {
        kernelModules = [ "dm_crypt" "aes" "xts" "sha256" ];
        luks.devices.test-luks-data.device = "/dev/vdb";
        systemd.storePaths = [ "${pkgs.systemd}/bin/systemd-cryptsetup" ];
        systemd.services = {
          halmasuit.environment.HALMASUIT_LAB_FLIP_TIMING = "1";
          film-unlock = {
            requiredBy = [ "initrd.target" ];
            before = [ "initrd.target" ];
            requires = [ "halmasuit-luks.service" "dev-vdb.device" ];
            after = [ "halmasuit-luks.service" "dev-vdb.device" ];
            unitConfig.DefaultDependencies = false;
            serviceConfig = {
              Type = "oneshot";
              ExecStart = "${pkgs.systemd}/bin/systemd-cryptsetup attach test-luks-data /dev/vdb";
            };
          };
        };
      };

      # Keep the session on virgl. Qt Quick's raster path avoids the
      # corrupted strip at the top left of the GL bar in this guest.
      systemd.user.services.dms.environment.QT_QUICK_BACKEND = "software";
      environment.etc."niri/config.kdl".text = ''
        hotkey-overlay {
            skip-at-startup
        }
      '';
      # Existing desktop, with the first-run tour already acknowledged.
      systemd.user.services.dms.serviceConfig.ExecStartPre = [
        "${pkgs.coreutils}/bin/mkdir -p %h/.config/dms"
        "${pkgs.coreutils}/bin/touch %h/.config/dms/.firstlaunch %h/.config/dms/.changelog-2.0"
      ];
    };
    testScript = ''
      import importlib
      import sys
      sys.path[:0] = ["${scripts.boot}", "${pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = ./drive.py;
      }}"]
      importlib.import_module("drive").run(machine, "${volume}", "${if turn == null then "" else turn}")
    '';
  };
in rec {
  inherit (vm) driver;
  listener = pkgs.runCommandCC "film-listener" {
    nativeBuildInputs = [ pkgs.pkg-config ];
    buildInputs = [ pkgs.glib pkgs.libgbm pkgs.libglvnd ];
  } ''
    $CC -Wall -Wextra -Werror -O2 ${./listener.c} $(pkg-config --cflags --libs gio-unix-2.0 gbm egl glesv2) -o "$out"
  '';
  python = pkgs.python3.withPackages (ps: [ ps.av ]);
  tools = pkgs.linkFarm "film-tools" {
    inherit driver listener python;
    dbus = pkgs.dbus;
  };
}
