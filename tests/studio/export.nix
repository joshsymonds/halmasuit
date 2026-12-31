# Force the actual service's generated wallpaper JSON, including store paths.
let
  flake = builtins.getFlake (toString ../..);
  system = flake.inputs.nixpkgs.lib.nixosSystem {
    system = builtins.currentSystem;
    modules = [
      ../../nix/module.nix
      (builtins.toPath (builtins.getEnv "STUDIO_EXPORT"))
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
in builtins.readFile env.HALMASUIT_WALLPAPER_CONFIG
