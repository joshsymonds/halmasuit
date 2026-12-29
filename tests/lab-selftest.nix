{ lib, runCommand, python3, git, ffmpeg_8-headless }:

runCommand "lab-selftest" {
  # Include whole discovery, fixture and import trees. timeline.py imports
  # tests/lib and test_lab_probe.py imports nix/lab. Keep the same roots
  # in the Justfile's untracked-file check.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [ ./hw ./lib ../nix/lab ];
  };
  # test_lab_ec2 creates temporary repositories and encodes and probes
  # real video. Its ec2 and ssh executables are local to each test.
  nativeBuildInputs = [ python3 git ffmpeg_8-headless ];
} ''
  cd "$src"
  bash tests/hw/selftest.sh
  touch "$out"
''
