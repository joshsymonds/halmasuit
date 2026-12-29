# Keep the caller's source, patches, features and install hooks. Only the
# nested session sets HALMASUIT_HOSTED.
{ pkgs, niri }:
niri.overrideAttrs (old:
  let
    # Smithay already pins both crates. Add Niri's direct edges to the
    # same lockfile for Cargo and Nix vendoring, retaining any local crates.
    edges = names: builtins.concatStringsSep "\n " (map (name: "${builtins.toJSON name},") names);
    before = [ "tracy-client" "wayland-backend" "wayland-client" ];
    lock = builtins.readFile "${old.src}/Cargo.lock";
    lockFileContents = builtins.replaceStrings
      [ (edges before) ] [ (edges (before ++ [ "wayland-egl" "wayland-protocols" ])) ]
      lock;
  in
  assert pkgs.lib.assertMsg (lockFileContents != lock) "Unrecognized Niri lockfile for hosted Wayland dependencies";
  {
    patches = (old.patches or [ ]) ++ [ ./niri-hosted.patch ];
    cargoDeps = pkgs.rustPlatform.importCargoLock {
      inherit lockFileContents;
      allowBuiltinFetchGit = true;
    };
    postPatch = (old.postPatch or "") + ''
      cp ${pkgs.writeText "Cargo.lock" lockFileContents} Cargo.lock
      cp ${../crates/halmasuit/refresh.xml} refresh.xml
      cp ${../crates/halmasuit/src/drm/coverage.rs} src/backend/coverage.rs
      cp ${./niri-outputs.rs} src/backend/hosted.rs
      # Only this package's writable vendor copy. Recheck the button
      # numbering in wayland_button_to_winit when updating Winit.
      test -d "$cargoDepsCopy/winit-wayland-0.31.0-beta.3"
      patch -d "$cargoDepsCopy/smithay-0.7.0" -p1 --fuzz=0 < ${./smithay-hosted-buttons.patch}
    '';
  })
