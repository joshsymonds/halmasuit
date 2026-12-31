# Evaluate on Gnomon only, after verifying the lock. Use the effective
# options after all imports and overrides, independently of closure membership.
{ input, config, user }:
let
  packages = input.packages.x86_64-linux;
  compositor = packages.halmasuit.outPath;
  studio = packages.halmasuit-studio.outPath;
  service = config.services.halmasuit;
  home = config.home-manager.users.${user}.home;
  native = input.lib.mkHexrain { nativeTurns = true; };
in
assert service.fromInitrd.enable;
assert service.package.outPath == compositor;
assert builtins.any (package: package.outPath == studio) home.packages;
assert service.wallpaper.type == "hexrain";
assert toString service.wallpaper.source == toString native;
{ inherit compositor studio; }
