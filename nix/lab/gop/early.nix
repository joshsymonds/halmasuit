# Import only for the unattended Gnomon handoff UKI. All signing and
# boot-entry selection stay with the caller.
{ halmasuit }:
{ config, ... }:
let
  frame = import ./frame.nix {
    pkgs = halmasuit.inputs.nixpkgs.legacyPackages.x86_64-linux;
    inherit (halmasuit.packages.x86_64-linux) halmasuit hexrain;
  };
in
{
  imports = [ (import ./module.nix { inherit frame; }) ];
  assertions = [{
    assertion = config.networking.hostName == "gnomon"
      && config.halmasuit.lab.u2fOffServices == []
      && !config.halmasuit.lab.probe.enable
      && config.boot.initrd.systemd.enable
      && config.systemd.timers ? lab-auto-return;
    message = "Early Hexrain requires the unattended Gnomon lab image with authentication and return timer.";
  }];
}
