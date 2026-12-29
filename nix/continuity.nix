# The desktop profile starts at Linux scanout. Firmware takeover, GPU
# selection and bootloader policy remain independent host choices.
{ self, dms }:
{ config, lib, pkgs, ... }:
let
  cfg = config.services.halmasuit;
  system = pkgs.stdenv.hostPlatform.system;
  packages = self.packages.${system};
  shell = packages.dms-hosted;
  runtime = "/run/halmasuit-greeter";
  settings = pkgs.writeTextDir "settings.json" (builtins.toJSON {
    greeterEnableU2f = true;
    greeterTransparentBackground = true;
    greeterRememberLastUser = false;
  });
  greeter = pkgs.writeShellScript "halmasuit-dankgreeter" ''
    export HOME=${runtime} XDG_RUNTIME_DIR=${runtime}
    export XDG_CACHE_HOME=$HOME/.cache
    export XDG_DATA_DIRS=${cfg.niriSession.sessionPackage}/share:/run/current-system/sw/share:/usr/share
    export DMS_RUN_GREETER=1 DMS_GREET_CFG_DIR=${settings} DMS_GREET_REMEMBER_LAST_USER=0
    export QT_QPA_PLATFORM=wayland QT_WAYLAND_DISABLE_WINDOWDECORATION=1
    ${lib.optionalString (cfg.rendering.backend == "software") "export QT_QUICK_BACKEND=software LIBGL_ALWAYS_SOFTWARE=1"}
    mkdir -p "$XDG_CACHE_HOME/dms-greeter"
    exec ${pkgs.quickshell}/bin/quickshell -p ${shell}/share/quickshell/dms
  '';
in
{
  imports = [ ./module.nix ];

  assertions = [{
    assertion = !config.services.greetd.enable && !config.services.displayManager.enable;
    message = "Disable the existing display manager before enabling Halmasuit continuity.";
  }];

  services.halmasuit = {
    fromInitrd.enable = true;
    package = lib.mkDefault packages.halmasuit;
    session.package = lib.mkDefault packages.halmasuit-session;
    luks.package = lib.mkDefault packages.halmasuit-luks;
    decoder.package = lib.mkDefault packages.halmasuit-decoder;
    rendering.fullscreenVrr = lib.mkDefault true;
    rendering.backend = lib.mkDefault "mesa";
    greeterCommand = lib.mkDefault (toString greeter);
    niriSession.enable = true;
    niriSession.package = lib.mkDefault packages.niri-hosted;
    systemLock = true;
    wallpaper = lib.mkDefault {
      type = "hexrain";
      source = self.lib.mkHexrain { dmsSource = dms; };
    };
  };

  # The handle owner lives for the login. Keep the broker's ordinary
  # idle exit and per-worker deadlines, including at the greeter.
  systemd.services.halmasuit-session.serviceConfig.RuntimeMaxSec = lib.mkForce "infinity";
  # logind checks its standard sleep and shutdown delay policies.
  security.polkit.enable = lib.mkDefault true;
  systemd.tmpfiles.settings."10-halmasuit-greeter".${runtime}.d = {
    user = cfg.greeterUser;
    group = cfg.greeterGroup;
    mode = "0700";
  };

  environment.systemPackages = [ pkgs.quickshell (lib.lowPrio cfg.niriSession.package) (lib.lowPrio shell) ];
  fonts.packages = [ pkgs.inter pkgs.material-symbols ];
  systemd.user.services.dms = {
    description = lib.mkDefault "DankMaterialShell on hosted Niri";
    wantedBy = [ "halmasuit-niri.service" ];
    partOf = [ "halmasuit-niri.service" ];
    after = [ "halmasuit-niri.service" ];
    enableDefaultPath = false;
    serviceConfig.ExecStart = lib.mkDefault "${shell}/bin/dms run --session";
  };
}
