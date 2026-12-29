# VM only. Anchor the non-VT seat even when the USB card disappears.
{ config, pkgs, ... }:
{
  services.udev.packages = [
    (pkgs.writeTextDir "lib/udev/rules.d/71-lab-seat.rules" ''
      SUBSYSTEM=="pci", ATTR{class}=="0x0c0330", ENV{ID_SEAT}="seat-lab", TAG+="seat", TAG+="master-of-seat"
      SUBSYSTEM=="sound", ENV{ID_SEAT}="seat-lab", TAG+="seat"
    '')
  ];
  security.pam.services.halmasuit.rules.session.labSeat = {
    order = config.security.pam.services.halmasuit.rules.session.systemd.order - 1;
    control = "required";
    modulePath = "${pkgs.pam}/lib/security/pam_env.so";
    args = [ "conffile=${pkgs.writeText "lab-seat" "XDG_SEAT DEFAULT=seat-lab OVERRIDE=seat-lab\n"}" ];
  };
}
