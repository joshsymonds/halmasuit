# Tiny module inputs for pin-test. No nixpkgs or real host configuration.
let
  input = {
    packages.x86_64-linux = {
      halmasuit.outPath = "/expected/compositor";
      halmasuit-studio.outPath = "/expected/studio";
    };
    lib.mkHexrain = { nativeTurns ? false, ... }:
      if nativeTurns then "/expected/native" else "/scaled";
    nixosModules.continuity = {
      fromInitrd.enable = true;
      package = input.packages.x86_64-linux.halmasuit;
    };
  };
  args = {
    inputs.halmasuit = input;
    pkgs.stdenv.hostPlatform.system = "x86_64-linux";
    pkgs.halmasuit.outPath = "/other/compositor";
    pkgs.halmasuit-studio.outPath = "/other/studio";
  };
  module = import ./continuity.nix args;
  defaults = builtins.foldl' (a: b: a // b) {} (module.imports or []);
in
(builtins.tryEval (import ./pin-consumers.nix {
  inherit input;
  user = "test";
  config = {
    home-manager.users.test = import ./home.nix args;
    services.halmasuit = defaults // module.services.halmasuit // (import ./override.nix args);
  };
})).value
