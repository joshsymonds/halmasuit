# Force the actual service's generated wallpaper JSON, including store paths.
let
  flake = builtins.getFlake (toString ../..);
  module = builtins.toPath (builtins.getEnv "STUDIO_EXPORT");
  system = flake.inputs.nixpkgs.lib.nixosSystem {
    system = builtins.currentSystem;
    modules = [
      ../../nix/module.nix
      module
      ({ pkgs, ... }: {
        services.halmasuit = {
          enable = true;
          package = pkgs.hello;
          decoder.package = pkgs.hello;
        };
        system.stateVersion = "26.05";
      })
    ];
  };
  env = system.config.systemd.services.halmasuit.environment;
  json = builtins.readFile env.HALMASUIT_WALLPAPER_CONFIG;
  initrd = import ../studio-export.nix {
    hs = flake;
    dir = builtins.dirOf module;
  };
in
# The hand-written fixture has no portable export. For Studio modules,
# also require the complete JSON and store-path checks in the initrd.
assert builtins.baseNameOf module != "default.nix"
  || builtins.fromJSON (builtins.unsafeDiscardStringContext json) == initrd;
json
