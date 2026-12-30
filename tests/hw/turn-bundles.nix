# Same pinned shader source for the two offscreen and live comparisons.
{ hs }:
let
  pkgs = hs.inputs.nixpkgs.legacyPackages.x86_64-linux;
in
pkgs.linkFarm "halmasuit-turn-bundles" {
  "solid.glsl" = ./turn-control.glsl;
  native = hs.lib.mkHexrain { nativeTurns = true; };
  reduced = hs.lib.mkHexrain { };
}
