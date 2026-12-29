# Shared fixtures only. The niri logout test needs its own first greeter,
# service cgroup and inactive broker, and owns both logins on that boot.
{
  halmasuit,
  halmasuit-session,
  halmasuit-vm-client,
  snapshots,
}:

{ lib, ... }:
{
  imports = [
    ../../nix/module.nix
    ./test-user.nix
  ];

  services.halmasuit = {
    enable = true;
    package = halmasuit;
    session.package = halmasuit-session;
    greeterUid = 999;
    greeterGroup = "halmasuit-greeter";
    compositorUid = 998;
  };

  # test-user.nix reserves 1000. Alice needs both IDs above the broker floor.
  users.users.alice = {
    isNormalUser = true;
    uid = 1001;
    group = "alice";
    password = "testpassword";
  };
  users.groups.alice.gid = 1001;

  users.users.halmasuit-greeter = {
    isSystemUser = true;
    uid = 999;
    group = "halmasuit-greeter";
  };
  users.groups.halmasuit-greeter.gid = 999;
  users.users.halmasuit-compositor = {
    isSystemUser = true;
    uid = 998;
    group = "halmasuit-greeter";
  };

  environment.systemPackages = [ halmasuit-vm-client ];
  systemd.tmpfiles.rules = lib.mkIf snapshots [ "d /run/hsnap 0777 root root -" ];
  systemd.services.halmasuit.serviceConfig.ReadWritePaths = lib.mkIf snapshots [ "/run/hsnap" ];

  virtualisation.qemu.options = [
    "-vga none"
    "-device virtio-gpu-pci"
  ];
}
