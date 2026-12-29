# VM only. No physical sources or raw device grants to desktop users.
{ config, pkgs, ... }:
let
  producer = pkgs.runCommandCC "camera-source" { } ''
    mkdir -p $out/bin
    $CC -O2 -Wall -Wextra -Werror ${./camera-source.c} -o $out/bin/camera-source
  '';
  confinement = {
    NoNewPrivileges = true;
    CapabilityBoundingSet = "";
    RestrictAddressFamilies = "AF_UNIX";
    ProtectSystem = "strict";
    ProtectHome = true;
    DevicePolicy = "closed";
    PrivateTmp = true;
    ProtectKernelTunables = true;
    ProtectControlGroups = true;
    RestrictNamespaces = true;
    LockPersonality = true;
  };
in
{
  # The package ships its own depmod indexes. Only merge the module
  # into the VM kernel tree, whose indexes NixOS regenerates.
  boot.extraModulePackages = [
    (pkgs.runCommand "camera-module" { } ''
      cd ${config.boot.kernelPackages.v4l2loopback}
      for driver in lib/modules/*/updates/v4l2loopback.ko*; do
        install -Dm644 "$driver" "$out/$driver"
      done
    '')
  ];
  boot.kernelModules = [ "v4l2loopback" ];
  boot.extraModprobeConfig = "options v4l2loopback devices=1 video_nr=0 card_label=Halmasuit-Lab";
  services.udev.packages = [
    (pkgs.writeTextDir "lib/udev/rules.d/72-lab-camera.rules" ''
      SUBSYSTEM=="video4linux", KERNEL=="video0", ATTR{name}=="Halmasuit-Lab", TAG-="uaccess", MODE:="0640", OWNER:="camera-source", GROUP:="seat-camera"
    '')
  ];
  users.groups.seat-camera = { };
  users.groups.camera-source = { };
  users.users.seat-camera = { isSystemUser = true; group = "seat-camera"; };
  users.users.camera-source = { isSystemUser = true; group = "camera-source"; };
  systemd.services.camera-source = {
    wantedBy = [ "multi-user.target" ];
    after = [ "systemd-modules-load.service" ];
    serviceConfig = confinement // {
      User = "camera-source";
      ExecStart = "${producer}/bin/camera-source";
      DeviceAllow = [ "char-video4linux w" ];
      Restart = "on-failure";
      RestartSec = 1;
    };
  };
  systemd.sockets.seat-camera = {
    wantedBy = [ "sockets.target" ];
    socketConfig = {
      ListenSequentialPacket = "/run/seat-camera.sock";
      SocketMode = "0600";
    };
  };
  systemd.services.seat-camera = {
    requires = [ "seat-camera.socket" ];
    bindsTo = [ "systemd-logind.service" ];
    after = [ "systemd-logind.service" ];
    serviceConfig = confinement // {
      User = "seat-camera";
      DeviceAllow = [ "char-video4linux r" ];
      RuntimeDirectory = "seat-camera";
      ExecStart = "${pkgs.python3}/bin/python3 -I -u ${./.}/camera.py ${pkgs.systemd}/lib/libsystemd.so.0";
    };
  };
}
