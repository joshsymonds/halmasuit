# Keep Cargo's complete workspace and lockfile, but only ship implementation
# files for the selected package and its local dependency closure.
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
  locked = builtins.listToAttrs (lib.concatMap (pkg:
    let
      versioned = "${pkg.name} ${pkg.version}";
      # Cargo qualifies a dependency only as far as needed for uniqueness.
      keys = [ pkg.name versioned ] ++ lib.optional (pkg ? source) "${versioned} (${pkg.source})";
    in
    map (key: lib.nameValuePair key pkg) keys
  ) (bySource.right ++ bySource.wrong));
  localClosure = name:
    let
      closure = builtins.genericClosure {
        startSet = [ { key = name; } ];
        operator = { key }: map (dep: { key = dep; }) (locked.${key}.dependencies or []);
      };
      resolved = map ({ key }: locked.${key}) closure;
    in
    map (pkg: pkg.name) (builtins.filter (pkg: !(pkg ? source)) resolved);

  # Cargo discovers targets even in members outside -p. Preserve their
  # paths, including implicit binaries and examples without a manifest path.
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
      inherit dir;
      targets = map (file: "${path}/${file}") (targetPaths dir toml);
    }
  ) paths);
in
name:
let
  selected =
    assert lib.assertMsg (packages ? ${name} && builtins.elem name localNames)
      "rustSrcFor: ${name} must be a local package in Cargo.toml and Cargo.lock";
    localClosure name;
  omitted = removeAttrs packages selected;
  # Keep whole package trees, including build scripts, headers, generated
  # FFmpeg bindings and in-tree GLSL. shader.rs also includes a test fixture
  # outside its package. The local preview feature is never built by Nix.
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.difference (lib.fileset.unions (
      [ ../Cargo.toml ../Cargo.lock ../.cargo ../rust-toolchain.toml ]
      ++ map (pkg: pkg.dir + "/Cargo.toml") (builtins.attrValues omitted)
      ++ map (key: packages.${key}.dir) selected
      ++ lib.optional (builtins.elem "halmasuit" selected) ../tests/fixtures/wallpaper-shader.glsl
    )) ../crates/halmasuit/src/preview.rs;
  };
  stubs = lib.concatMap (pkg: pkg.targets) (builtins.attrValues omitted);
in
pkgs.runCommandLocal "source" {
  # The optional dependency build must be evaluable without first
  # realizing a derivation, including when targeting another architecture.
  passthru = {
    filteredSource = src;
    workspaceTargets = lib.concatMap (pkg: pkg.targets) (builtins.attrValues packages);
  };
} ''
  cp -R ${src} "$out"
  chmod -R u+w "$out"
  for target in ${lib.escapeShellArgs stubs}; do
    mkdir -p "$out/''${target%/*}"
    echo 'compile_error!("missing package in Rust source closure");' > "$out/$target"
  done
''
