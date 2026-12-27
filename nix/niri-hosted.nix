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
      cp ${./niri-outputs.rs} src/backend/hosted.rs
    '';
  })
