# Opt in from a NixOS module with the same flake input as the compositor:
# { inputs, pkgs, ... }: {
#   environment.systemPackages = [
#     inputs.halmasuit.packages.${pkgs.stdenv.hostPlatform.system}.halmasuit-studio
#   ];
# }
{ pkgs, creator, hexrain }:
let
  inherit (pkgs) lib;
  name = "halmasuit-studio";
  appId = "org.halmasuit.Studio";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "Halmasuit Studio";
    comment = "Design and preview Halmasuit backdrops";
    exec = "${name} open %f";
    icon = appId;
    categories = [ "Graphics" ];
    terminal = false;
  };
  launcher = pkgs.writeShellApplication {
    inherit name;
    runtimeInputs = [ pkgs.ffmpeg_8-headless ];
    runtimeEnv = {
      HALMASUIT_STUDIO_HEXRAIN = hexrain;
      HALMASUIT_STUDIO_BACKDROPS = ../backdrops;
    };
    text = ''
      export HALMASUIT_STUDIO_FONT="''${HALMASUIT_STUDIO_FONT:-${pkgs.inter}/share/fonts/truetype/InterVariable.ttf}"
      export HALMASUIT_STUDIO_MONO="''${HALMASUIT_STUDIO_MONO:-${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSansMono.ttf}"
      # Wayland EGL and libEGL are loaded dynamically.
      export LD_LIBRARY_PATH="${lib.makeLibraryPath [ pkgs.wayland pkgs.libGL pkgs.libxkbcommon ]}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
      if (( $# == 0 )); then
        set -- open
      fi
      exec ${lib.getExe creator} studio "$@"
    '';
  };
in
# Export only the launcher. The creator also installs bin/halmasuit, which
# would collide with the system compositor in a combined profile.
pkgs.symlinkJoin {
  inherit name;
  paths = [ launcher desktop ];
  passthru = { inherit creator; };
  meta = {
    description = "Halmasuit Studio backdrop editor and CLI";
    inherit (creator.meta) license;
    mainProgram = name;
  };
  postBuild = ''
    install -Dm644 ${../packaging/org.halmasuit.Studio.svg} \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
  '';
}
