# Separate opt-in checks, outside the VM sweep.
{ frame ? null }:
let
  pkgs = (builtins.getFlake (toString ../../..)).inputs.nixpkgs.legacyPackages.x86_64-linux;
  fixture = import ../../lib/firmware-fixture.nix { inherit pkgs; };
  probe = ../../../nix/lab/gop;
  stub = import (probe + "/stub.nix") {
    inherit (pkgs) systemd;
    frame = if frame == null then null else builtins.path { path = /. + frame; name = "early.bgr0"; };
  };
  reporter = import (probe + "/reporter.nix") { inherit pkgs; };
  painted = stub.overrideAttrs (old: {
    pname = "synthetic-gop-stub";
    postPatch = old.postPatch + ''
      bash ${./paint.sh} ${./.} ${fixture} ${pkgs.lib.optionalString (frame != null) "early"}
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
    cp ${probe}/early.h early.h
    cp ${./logo.h} logo.h
    truncate -s 3145728 early.bgr0
    $CC -std=gnu17 -O2 -DNDEBUG -DRELATIVE_SOURCE_PATH='""' -Isrc/fundamental -c src/fundamental/sha256.c
    $CC -std=gnu17 -O2 -Wall -Wextra -Werror -DRELATIVE_SOURCE_PATH='""' \
      -I. -Isrc/boot -Isrc/fundamental -I${probe} \
      sha256.o --embed-dir=. --embed-dir=${fixture}/acpi/bgrt ${./test.c} -I${./.} -o test-gop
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
    ${pkgs.lib.optionalString (frame != null) ''
      mkdir early
      (cd early && bash ${./boot.sh} early)
    ''}
    touch "$out"
  '';
}
