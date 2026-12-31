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
  # Check the live fixture independently of wallpaper.json. An exporter
  # dropping switches could otherwise agree with both service configs.
  alternate = builtins.getEnv "STUDIO_ALTERNATE_CLIP";
  checkSwitches =
    let
      opening = { inherit (initrd) source; loop = true; delay_ms = 0; };
      other = { source = initrd.cues."halmasuit.visual.locked".source; loop = false; delay_ms = 0; };
      digest = builtins.hashFile "sha256";
    in
    assert initrd.type == "video" && initrd.loop && initrd ? fallback;
    assert digest other.source == digest alternate;
    assert digest other.source != digest opening.source;
    initrd.cues == {
      "halmasuit.visual.greeter" = other // { continue_if_current = true; };
      "halmasuit.visual.desktop" = opening;
      "halmasuit.visual.locked" = other;
    };
in
# The hand-written fixture has no portable export. For Studio modules,
# also require the complete JSON and store-path checks in the initrd.
assert builtins.baseNameOf module != "default.nix"
  || builtins.fromJSON (builtins.unsafeDiscardStringContext json) == initrd;
assert alternate == "" || checkSwitches;
json
