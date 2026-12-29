# Separate opt-in checks, outside the VM sweep.
let
  pkgs = (builtins.getFlake (toString ../../..)).inputs.nixpkgs.legacyPackages.x86_64-linux;
  fixture = import ../../lib/firmware-fixture.nix { inherit pkgs; };
  probe = ../../../nix/lab/gop;
  stub = import (probe + "/stub.nix") { inherit (pkgs) systemd; };
  reporter = import (probe + "/reporter.nix") { inherit pkgs; };
  painted = stub.overrideAttrs (old: {
    pname = "synthetic-gop-stub";
    postPatch = old.postPatch + ''
      bash ${./paint.sh} ${./.} ${fixture}
    '';
  });
in
{
  native = pkgs.runCommandCC "gop-sampling-test" { } ''
    mkdir src
    cp -r ${pkgs.systemd.src}/src/boot src/
    chmod -R u+w src/boot
    ln -s ${pkgs.systemd.src}/src/fundamental src/fundamental
    patch -p1 --fuzz=0 < ${probe}/stub.patch
    $CC -std=gnu17 -O2 -Wall -Wextra -Werror -DRELATIVE_SOURCE_PATH='""' \
      -Isrc/boot -Isrc/fundamental -I${probe} \
      --embed-dir=${fixture}/acpi/bgrt ${./.}/test.c -o test-gop
    ./test-gop
    touch "$out"
  '';

  ovmf = pkgs.runCommand "gop-survival-ovmf" {
    nativeBuildInputs = [ pkgs.qemu_test pkgs.cpio ];
    kernel = "${pkgs.linux}/bzImage";
    ovmf = "${pkgs.OVMF.fd}/FV/OVMF.fd";
    ukify = "${pkgs.systemdUkify}/lib/systemd/ukify";
    stub = "${painted}/linuxx64.efi.stub";
    reporter = "${reporter}/bin/halmasuit-gop";
    busybox = "${pkgs.pkgsStatic.busybox}/bin/busybox";
  } ''
    bash ${./boot.sh}
    touch "$out"
  '';
}
