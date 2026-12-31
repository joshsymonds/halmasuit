# Project the resolved workspace onto one -p build. The sandbox and
# importCargoLock must see exactly the same packages, pins and checksums.
{ pkgs }:
let
  inherit (pkgs) lib;
  root = ../.;
  readToml = path: builtins.fromTOML (builtins.readFile path);
  manifest = readToml ../Cargo.toml;
  lock = readToml ../Cargo.lock;

  # Cargo.lock has already resolved renamed, inherited, target-specific,
  # optional, build and dev dependencies. Follow its edges, including any
  # registry dependencies that lead back to a local [patch].
  # listToAttrs keeps the first match. Start -p from the local package
  # even when a registry crate has the same name.
  bySource = builtins.partition (pkg: !(pkg ? source)) lock.package;
  localNames = map (pkg: pkg.name) bySource.right;
  allLocked = builtins.listToAttrs (lib.concatMap (pkg:
    let
      versioned = "${pkg.name} ${pkg.version}";
      # Cargo qualifies a dependency only as far as needed for uniqueness.
      keys = [ pkg.name versioned ] ++ lib.optional (pkg ? source) "${versioned} (${pkg.source})";
    in
    map (key: lib.nameValuePair key pkg) keys
  ) (bySource.right ++ bySource.wrong));
  closureFor = locked: name: builtins.genericClosure {
    startSet = [ { key = name; } ];
    operator = { key }: map (dep: { key = dep; }) (locked.${key}.dependencies or []);
  };

  # Cargo.lock v4 package fields are strings and arrays of strings. Check
  # the round trip so an unsupported schema cannot silently lose a field.
  renderLock = packages:
    let
      fields = pkg: lib.concatStrings (lib.mapAttrsToList
        (key: value: "${key} = ${builtins.toJSON value}\n") pkg);
      contents = "version = ${toString lock.version}\n"
        + lib.concatMapStrings (pkg: "\n[[package]]\n${fields pkg}") packages;
    in
    assert builtins.attrNames lock == [ "package" "version" ] && lock.version == 4;
    assert builtins.fromTOML contents == { inherit (lock) version; package = packages; };
    contents;

  # The optional dependency-only build needs stubs at Cargo's target paths.
  targetPaths = dir: toml:
    let
      targets = [ (toml.lib or {}) ]
        ++ lib.concatMap (kind: toml.${kind} or []) [ "bin" "example" "test" "bench" ];
      explicit = map (target: target.path) (builtins.filter (t: t ? path) targets)
        ++ lib.optional (builtins.isString (toml.package.build or null)) toml.package.build;
      relative = file: lib.removePrefix (toString dir + "/") (toString file);
      isTarget = file:
        builtins.elem file explicit
        || builtins.elem file [ "build.rs" "src/lib.rs" "src/main.rs" ]
        || builtins.match "(src/bin|examples|tests|benches)/[^/]+([.]rs|/main[.]rs)" file != null;
    in
    builtins.filter isTarget (map relative (lib.filesystem.listFilesRecursive dir));

  patches = lib.concatMap builtins.attrValues (builtins.attrValues (manifest.patch or {}));
  paths = manifest.workspace.members ++ map (p: p.path) (builtins.filter (p: p ? path) patches);
  packages = builtins.listToAttrs (map (path:
    let
      dir = root + "/${path}";
      toml = readToml (dir + "/Cargo.toml");
    in
    lib.nameValuePair toml.package.name {
      inherit dir path toml;
      targets = map (file: "${path}/${file}") (targetPaths dir toml);
    }
  ) paths);
in
{ name, frameAudit ? false, backdrop ? false }:
let
  # Cargo resolves optional dependencies even with their feature disabled.
  # Project out backdrop's direct edges before walking the graph. Keep the
  # empty feature for check-cfg, and retain edges also used by dev targets.
  project = name == "halmasuit" && !backdrop;
  compositor = packages.halmasuit.toml;
  creatorDeps = map (edge:
    assert lib.hasPrefix "dep:" edge;
    let dep = lib.removePrefix "dep:" edge;
    in assert compositor.dependencies.${dep}.optional; dep
  ) compositor.features.backdrop;
  projected = compositor // {
    dependencies = removeAttrs compositor.dependencies creatorDeps;
    features = compositor.features // { backdrop = []; };
  };
  removed = builtins.filter (dep:
    !(projected.dev-dependencies or {} ? ${dep})
    && !(projected.build-dependencies or {} ? ${dep})
  ) creatorDeps;
  # Cargo.lock merges features across workspace members. Compare cargo tree
  # --workspace --all-features with and without the backdrop dependencies
  # when updating these crates. Only cut the extra edges from these parents,
  # never the child packages (e.g. libc is also required independently).
  creatorEdges = {
    "wayland-backend 0.3.17" = [ "scoped-tls" ];
    "wayland-sys 0.31.11" = [ "dlib" "log" "once_cell" ];
    "cc 1.9.0" = [ "jobserver" "libc" ];
    "getrandom 0.4.3" = [ "wasm-bindgen" "js-sys" ];
  };
  projectPackage = _: pkg:
    let
      extra =
        if project && pkg.name == name && !(pkg ? source) then removed
        else if (pkg.source or "") == "registry+https://github.com/rust-lang/crates.io-index"
        then creatorEdges."${pkg.name} ${pkg.version}" or []
        else [];
    in
    if extra == [] then pkg else pkg // {
      dependencies = builtins.filter (edge:
        !(builtins.elem allLocked.${edge}.name extra)
      ) pkg.dependencies;
    };
  locked = if backdrop then allLocked else builtins.mapAttrs projectPackage allLocked;
  closure =
    assert lib.assertMsg (packages ? ${name} && builtins.elem name localNames)
      "rustSrcFor: ${name} must be a local package in Cargo.toml and Cargo.lock";
    map ({ key }: locked.${key}) (closureFor locked name);
  local = map (pkg: packages.${pkg.name} // lib.optionalAttrs (project && pkg.name == name) {
    toml = projected;
  }) (builtins.filter (pkg: !(pkg ? source)) closure);
  selected = map (pkg: pkg.path) local;
  members = builtins.filter (path: builtins.elem path selected) manifest.workspace.members;

  # Match inherited keys, including aliases and platform-specific tables.
  inheritedFrom = scope: lib.concatMap (kind:
    builtins.attrNames (lib.filterAttrs (_: dep: dep.workspace or false) (scope.${kind} or {}))
  ) [ "dependencies" "dev-dependencies" "build-dependencies" ];
  inherited = lib.concatMap (pkg:
    lib.concatMap inheritedFrom ([ pkg.toml ] ++ builtins.attrValues (pkg.toml.target or {}))
  ) local;

  # Preserve workspace settings, profiles and inherited dependencies. Cargo
  # opens even unused path patches, so omit those outside this resolution.
  renderManifest = (pkgs.formats.toml {}).generate "Cargo.toml";
  rootManifest = renderManifest (manifest // {
    workspace = manifest.workspace // {
      inherit members;
      dependencies = lib.getAttrs inherited manifest.workspace.dependencies;
    };
    patch = builtins.mapAttrs (_: lib.filterAttrs (_: patch:
      !(patch ? path) || builtins.elem patch.path selected
    )) (manifest.patch or {});
  });
  # Resolve edges against the full lock first. Cargo's spelling depends on
  # which other versions and sources survive in this particular workspace.
  byName = builtins.groupBy (pkg: pkg.name) closure;
  versionKey = pkg: "${pkg.name} ${pkg.version}";
  byVersion = builtins.groupBy versionKey closure;
  qualify = edge:
    let pkg = locked.${edge};
    in if builtins.length byName.${pkg.name} == 1 then pkg.name
       else if builtins.length byVersion.${versionKey pkg} == 1 then versionKey pkg
       else edge; # Preserve Cargo's source discriminator.
  lockFileContents = renderLock (map (pkg: pkg // lib.optionalAttrs (pkg ? dependencies) {
    dependencies = map qualify pkg.dependencies;
  }) closure);

  # Keep the entire selected trees, including build scripts, prompt.png,
  # FFmpeg bindings and GLSL. The compositor and broker disable Cargo
  # tests in Nix. Neither compositor enables preview. Only cfg(test)
  # includes the external shader fixture. VMs import it directly.
  excluded = [
    ../crates/halmasuit/tests
    ../crates/halmasuit-session/tests
    ../crates/halmasuit/src/preview.rs
  ] ++ lib.optional project ../crates/halmasuit/Cargo.toml ++ lib.optionals (!backdrop) [
    ../crates/halmasuit/src/backdrop
    ../crates/halmasuit/src/studio_gl.rs
  ] ++ lib.optionals (!frameAudit) [
    ../crates/halmasuit/src/dbus.rs
    ../crates/halmasuit/src/frame_audit.rs
    ../crates/halmasuit/src/offscreen.rs
    ../crates/halmasuit/src/recorder.rs
  ];
  files = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.difference
      (lib.fileset.unions (
        [ ../.cargo ../rust-toolchain.toml ]
        ++ lib.optionals backdrop [ ../hexrain/controls.json ../hexrain/scenes/wallpaper.json ]
        ++ map (pkg: pkg.dir) local
      ))
      (lib.fileset.unions (map lib.fileset.maybeMissing excluded));
  };
in
pkgs.runCommandLocal "source" {
  inherit files;
  # rust-deps compares generated manifests together and hashes each
  # remaining member manifest directly from the filtered files tree.
  workspaceManifest = if project then pkgs.linkFarm "manifests" {
    "Cargo.toml" = rootManifest;
    "crates/halmasuit/Cargo.toml" = renderManifest projected;
  } else rootManifest;
  workspaceLock = pkgs.writeText "Cargo.lock" lockFileContents;
  passthru = {
    inherit lockFileContents;
    members = lib.subtractLists (lib.optional project packages.halmasuit.path) members;
    workspaceTargets = lib.concatMap (pkg: pkg.targets) local;
  };
} ''
  cp -R "$files" "$out"
  chmod -R u+w "$out"
  ${if project then ''cp -RL "$workspaceManifest/." "$out/"'' else ''cp "$workspaceManifest" "$out/Cargo.toml"''}
  cp "$workspaceLock" "$out/Cargo.lock"
''
