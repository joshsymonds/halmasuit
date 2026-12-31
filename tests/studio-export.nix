# Evaluate an actual Studio export with the pinned production module.
# Deliberately force only the wallpaper configuration, never a system build.
{ hs, dir }:
let
  system = "x86_64-linux";
  inherit (hs.inputs) nixpkgs;
  root = if builtins.isPath dir then dir else /. + dir;
  machine = nixpkgs.lib.nixosSystem {
    inherit system;
    modules = [
      hs.nixosModules.halmasuit
      (dir + "/default.nix")
      {
        nixpkgs.overlays = [ hs.overlays.default ];
        services.halmasuit.fromInitrd.enable = true;
        boot.initrd.systemd.enable = true;
        system.stateVersion = "25.11";
      }
    ];
  };
  initrd = machine.config.boot.initrd.systemd;
  env = initrd.services.halmasuit.environment;
  config = env.HALMASUIT_WALLPAPER_CONFIG;
  paths = map (p: toString (p.source or p)) initrd.storePaths;
  exported = builtins.fromJSON (builtins.readFile (dir + "/wallpaper.json"));
  store = name: "${root + ("/" + name)}";
  resolve = item: item // { source = store item.source; };
  expected = resolve exported
    // nixpkgs.lib.optionalAttrs (exported ? cues) {
      cues = builtins.mapAttrs (_: resolve) exported.cues;
    }
    // nixpkgs.lib.optionalAttrs (exported ? fallback) {
      fallback = store exported.fallback;
    };
  assets = [ expected.source ]
    ++ map (cue: cue.source) (builtins.attrValues (expected.cues or {}))
    ++ nixpkgs.lib.optional (expected ? fallback) expected.fallback;
  actual = builtins.fromJSON (builtins.unsafeDiscardStringContext (builtins.readFile config));
in
assert env.HALMASUIT_WALLPAPER_PATH == expected.source;
assert builtins.all (path: builtins.elem path paths) ([ config ] ++ assets);
assert actual == expected;
actual
