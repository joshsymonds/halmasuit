# Opt-in for a continuity system. Same module for a physical trial and
# the disposable VM. Only the selected wallpaper enters the initrd.
{ hs, dmsSource, variant }:
assert builtins.elem variant [ "solid" "native" "reduced" ];
{ lib, ... }:
{
  boot.initrd.systemd.services.halmasuit.environment = {
    HALMASUIT_LAB_FLIP_TIMING = "1";
    HALMASUIT_LAB_TURN_TRACE = "1";
  };
  # Win over a host that normally forces its own wallpaper.
  services.halmasuit.wallpaper = lib.mkOverride 40 (
    if variant == "solid" then {
      type = "shader";
      source = ./turn-control.glsl;
    } else {
      type = "hexrain";
      source = hs.lib.mkHexrain { inherit dmsSource; nativeTurns = variant == "native"; };
    }
  );
}
