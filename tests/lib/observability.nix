# One idle greeter and a continuously rendered wallpaper for both gates.
# The standalone drivers keep their original devices and dependencies.
{ name, cases ? [ name ] }:
{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-toplevel-test-client ? null,
}:

let
  pkgs = import nixpkgs { inherit system; };
  withDBus = builtins.elem "compositor1-dbus" cases;
  testGreeter = pkgs.writeShellScript "halmasuit-observability-greeter" ''
    exec ${pkgs.coreutils}/bin/sleep infinity
  '';
in
assert withDBus -> halmasuit-toplevel-test-client != null;
pkgs.testers.runNixOSTest {
  inherit name;

  nodes.machine =
    { lib, pkgs, ... }:
    {
      imports = [
        ../../nix/module.nix
        ./test-user.nix
      ];

      services.halmasuit = {
        enable          = true;
        package         = halmasuit;
        session.package = halmasuit-session;
        greeterUid      = 999;
        greeterGroup    = "halmasuit-greeter";
        compositorUid   = 998;
        greeterCommand  = "${testGreeter}";
        wallpaper = {
          type   = "shader";
          source = ../fixtures/wallpaper-shader.glsl;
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

      # Only the D-Bus case starts this client. It sets a real title and
      # app_id and stays mapped for the root and unprivileged calls.
      systemd.services.test-toplevel = lib.mkIf withDBus {
        description = "Compositor1 ListWindows fixture: xdg_toplevel client";
        after = [ "halmasuit.service" ];
        serviceConfig = {
          User  = "halmasuit-greeter";
          Group = "halmasuit-greeter";
          ExecStart = "${halmasuit-toplevel-test-client}/bin/halmasuit-toplevel-test-client";
          Environment = [
            "XDG_RUNTIME_DIR=/run/halmasuit"
            "WAYLAND_DISPLAY=wayland-0"
          ];
          Restart = "no";
        };
      };
      environment.systemPackages = lib.optional withDBus pkgs.glib;

      virtualisation = {
        memorySize = 2048;
        cores      = 2;
        diskSize   = 4096;
        qemu.options = [
          "-vga none"
          "-device virtio-gpu-pci"
        ] ++ lib.optional (builtins.elem "diagnostic-overlay" cases) "-device virtio-keyboard-pci";
      };
    };

  testScript = builtins.readFile ./observability.py + ''
    run(${builtins.toJSON cases})
  '';
}
