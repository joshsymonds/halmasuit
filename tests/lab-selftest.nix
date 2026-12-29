{ lib, runCommand, python3, git, ffmpeg_8-headless, just, util-linux }:

runCommand "lab-selftest" {
  # Include whole discovery, fixture and import trees. timeline.py imports
  # tests/lib and test_lab_probe.py imports nix/lab. Keep the same roots
  # in the Justfile's untracked-file check.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [ ./hw ./lib ../nix/lab ../Justfile ];
  };
  # test_lab_ec2 creates temporary repositories and encodes and probes
  # real video. Its ec2 and ssh executables are local to each test.
  # test_vm_runner.py invokes the real Justfile with a stubbed nix.
  nativeBuildInputs = [ python3 git ffmpeg_8-headless just util-linux ];
} ''
  # The sandbox has no /usr/bin/env. Resolve the Justfile recipes
  # and the fake nix/nproc scripts to the pinned shell.
  cp -R "$src" lab
  cd lab
  chmod u+w . tests/hw Justfile tests/hw/test_vm_runner.py
  substituteInPlace Justfile tests/hw/test_vm_runner.py \
    --replace-fail '#!/usr/bin/env bash' "#!$SHELL" \
    --replace-quiet '#!/usr/bin/env sh' "#!$SHELL"
  bash tests/hw/selftest.sh
  touch "$out"
''
