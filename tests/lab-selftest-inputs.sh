#!/usr/bin/env bash
# Run from the repo root. Compare derivations without building or running tests.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -r -- "$tmp"' EXIT
src=$(nix eval --raw .#checks.x86_64-linux.lab-selftest.src)
cp -R "$src" "$tmp/base"
chmod -R u+w "$tmp/base"
cp tests/lab-selftest.nix "$tmp/base/tests/"

for file in README.md Justfile tests/hw/{selftest.sh,test_new.py,lab_ec2.py} \
    tests/hw/fixtures/synthetic-baseline/firmware/boot_params/data \
    tests/lib/{visual,phash_progression}.py nix/lab/lab_probe.py; do
    variant="$tmp/${file##*/}"
    cp -R "$tmp/base" "$variant"
    echo change >> "$variant/$file"
done

LAB_VARIANTS="$tmp" nix eval --impure --json --expr '
  let
    flake = builtins.getFlake (toString ./.);
    pkgs = flake.inputs.nixpkgs.legacyPackages.x86_64-linux;
    root = builtins.getEnv "LAB_VARIANTS";
    check = name: pkgs.callPackage (root + "/" + name + "/tests/lab-selftest.nix") {};
    original = flake.checks.x86_64-linux.lab-selftest.drvPath;
    variants = builtins.mapAttrs (name: _: check name) (builtins.readDir root);
    tools = pkgs.lib.genAttrs [ "python3" "git" "ffmpeg_8-headless" "just" ] (tool:
      variants.base.override (pkgs.lib.setAttrByPath [ tool ] pkgs.emptyDirectory));
  in builtins.mapAttrs (name: drv:
    let reuse = name == "base" || name == "README.md";
    in if (drv.drvPath == original) == reuse
       then drv.drvPath else throw ("Unexpected lab-selftest invalidation for " + name)
  ) (variants // tools)
'
