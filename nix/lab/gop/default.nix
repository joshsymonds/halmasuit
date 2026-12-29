# Import only in the one-shot handoff measurement. Keep the system, boot
# loader, UKI generation and signing packages untouched.
{ config, pkgs, ... }:
let
  stub = import ./stub.nix { systemd = config.systemd.package; };
  reporter = import ./reporter.nix { inherit pkgs; };
in
{
  assertions = [{
    assertion = config.halmasuit.lab.enable && !config.halmasuit.lab.crcSampler.enable
      && pkgs.stdenv.hostPlatform.isx86_64;
    message = "The GOP survival measurement requires the x64 systemd initrd lab image with CRC off.";
  }];
  boot.uki.settings.UKI.Stub = "${stub}/linuxx64.efi.stub";
  boot.initrd.systemd.storePaths = [ reporter ];
  boot.initrd.systemd.services.halmasuit-gop = {
    wantedBy = [ "initrd.target" ];
    before = [ "initrd.target" ];
    unitConfig = {
      DefaultDependencies = false;
      ConditionPathExists = "/.extra/halmasuit-gop";
    };
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${reporter}/bin/halmasuit-gop";
      StandardOutput = "journal";
    };
  };
}
