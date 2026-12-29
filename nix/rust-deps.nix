# Opt-in compiled dependencies for buildRustPackage workspace binaries.
# The original derivations own lockfile vendoring, toolchain, native inputs,
# Cargo profiles, features, install and fixup hooks. Never union features
# across packages, even when two clients have nearly identical dependencies.
#
# Before enabling this by default, for each package below on an idle builder:
#   nix eval .#lib.rustDeps.x86_64-linux.check
#   nix build --no-link --print-out-paths -L ".#$pkg" ".#lib.rustDeps.x86_64-linux.$pkg"
# Compare both trees (diff -r), ELF NEEDED/RUNPATH and nix-store -q --references.
# Repeat after a local .rs edit. The cargoArtifacts.drvPath should stay fixed
# and only workspace crates should compile in the second build. Validate the
# selected packages in the coordinator's normal gates before switching over.
{ lib, packages }:
let
  # Derive the skeleton from the caller's filtered source. Keep configuration,
  # path patches and build inputs verbatim. Ordinary Rust edits don't enter
  # this store path, including through the source's original store name.
  dependencySource = src: src.overrideAttrs (old: {
    files = builtins.path {
      name = "source";
      path = old.files;
      filter = path: type:
        let rel = lib.removePrefix "${old.files}/" path;
        in lib.hasPrefix "vendor/" rel || lib.hasPrefix ".cargo/" rel
          || (type == "directory" && (lib.elem rel [ ".cargo" "vendor" ]
            || lib.elem rel src.members || lib.any (lib.hasPrefix "${rel}/") src.members))
          || lib.elem (baseNameOf path) [
            "Cargo.toml" "Cargo.lock" "rust-toolchain.toml" "build.rs" "ffmpeg_binding.rs"
          ];
    };
  });

  # Preserve Cargo target discovery for members of the projected workspace.
  stubTargets = src:
    let files = src.workspaceTargets;
    in ''
      for file in ${lib.escapeShellArgs files}; do
        # Preserve real build scripts and any vendored path patches.
        if test -e "$file"; then continue; fi
        mkdir -p "$(dirname "$file")"
        case "$file" in
          */lib.rs) touch "$file" ;;
          *) echo 'fn main() {}' > "$file" ;;
        esac
      done
    '';

  withDeps = package: package.overrideAttrs (final: prev:
    let
      # Derive from finalPackage so later overrideAttrs (e.g. seat-lab)
      # also change the compiled dependency key. Replace both ends of the
      # cache handoff here to avoid a dependency on the artifacts themselves.
      artifacts = final.finalPackage.overrideAttrs (old: {
        pname = "${old.pname}-deps";
        src = dependencySource old.src;
        preBuild = stubTargets old.src;
        installPhase = ''
          runHook preInstall
          cargo clean --offline --workspace --profile "$cargoBuildType" \
            --target ${package.stdenv.targetPlatform.rust.rustcTargetSpec}
          # cargo-auditable leaves linker objects outside Cargo's tracking.
          find target -path '*/deps/*_audit_data.o' -delete
          mv target "$out"
          runHook postInstall
        '';
        # These are compiler intermediates. No stripping or binary RPATH fixups.
        dontFixup = true;
        postFixup = "";
        disallowedReferences = prev.disallowedReferences or [ ];
        passthru = { };
      });
    in {
      passthru = (prev.passthru or { }) // { cargoArtifacts = artifacts; };
      disallowedReferences = (prev.disallowedReferences or [ ]) ++ [ artifacts ];
      preBuild = (prev.preBuild or "") + ''
        cp -r --reflink=auto ${artifacts} target
        chmod -R u+w target
        # Store timestamps are normalized. Use a single time after vendoring
        # so Cargo doesn't see copied inputs or dependencies as newer.
        touch target
        find target -exec touch -r target {} +
      '';
    });

  cached = lib.mapAttrs (_: withDeps) {
    inherit (packages)
      halmasuit halmasuit-debug halmasuit-vm-client
      halmasuit-layer-shell-test-client halmasuit-toplevel-test-client
      halmasuit-subsurface-test-client halmasuit-deferred-configure-test-client
      halmasuit-popup-test-client;
  };

  # Evaluation only. Removing inputs from a copy requires no fixture build.
  check =
    let
      inherit (cached) halmasuit halmasuit-debug;
      key = p: p.cargoArtifacts.drvPath;
      without = file: halmasuit.overrideAttrs (old: {
        src = old.src.overrideAttrs (inputs: {
          files = builtins.path {
            name = "source";
            path = inputs.files;
            filter = path: _: path != "${inputs.files}/${file}";
          };
        });
      });
      changedLock = halmasuit.overrideAttrs (old: {
        src = old.src.overrideAttrs { workspaceLock = builtins.toFile "Cargo.lock" ""; };
      });
      edited = without "crates/halmasuit/src/bin";
      seatLab = halmasuit-debug.overrideAttrs (old: {
        cargoBuildFlags = old.cargoBuildFlags ++ [ "--features" "seat-lab" ];
      });
      sameInputs = name:
        let
          original = packages.${name};
          result = cached.${name};
          deps = result.cargoArtifacts;
          inputs = p: {
            inherit (p) cargoBuildFlags cargoBuildType cargoBuildFeatures cargoBuildNoDefaultFeatures;
            vendor = p.cargoDeps.drvPath;
            native = map toString p.nativeBuildInputs;
            libraries = map toString p.buildInputs;
          };
        in inputs original == inputs deps && inputs original == inputs result
          && toString original.src == toString result.src
          && (original.postFixup or "") == (result.postFixup or "")
          && lib.elem deps.drvPath (builtins.attrNames (builtins.getContext result.preBuild));
      sameManifest = member:
        let hash = src: builtins.hashFile "sha256" "${src}/${member}/Cargo.toml";
        in hash halmasuit.src.files == hash halmasuit.cargoArtifacts.src.files;
    in
    assert lib.all sameInputs (builtins.attrNames cached);
    assert halmasuit.src.workspaceManifest == halmasuit.cargoArtifacts.src.workspaceManifest;
    assert halmasuit.src.workspaceLock == halmasuit.cargoArtifacts.src.workspaceLock;
    assert lib.all sameManifest halmasuit.src.members;
    assert edited.drvPath != halmasuit.drvPath;
    assert key edited == key halmasuit;
    assert key changedLock != key halmasuit;
    assert key (without ".cargo/config.toml") != key halmasuit;
    assert key (halmasuit.overrideAttrs { buildInputs = [ ]; }) != key halmasuit;
    assert key halmasuit-debug != key halmasuit;
    assert key seatLab != key halmasuit-debug;
    true;
in
cached // { inherit check; }
