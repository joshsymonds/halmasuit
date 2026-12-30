# Build just the EFI target with the caller's systemd source and flags.
{ systemd, frame ? null }:
assert systemd.version == "262";
systemd.overrideAttrs (old: {
  pname = "halmasuit-gop-stub";
  patches = old.patches ++ [ ./stub.patch ] ++ (if frame == null then [] else [ ./early.patch ]);
  postPatch = old.postPatch + ''
    mkdir src/boot/gop
    cp ${./probe.h} src/boot/gop/probe.h
    cp ${./sample.h} src/boot/gop/sample.h
    cp ${./report.h} src/boot/gop/report.h
  '' + (if frame == null then "" else ''
    cp ${./early.h} src/boot/gop/early.h
    cp ${./logo.h} src/boot/gop/logo.h
    cp ${frame} src/boot/gop/early.bgr0
  '');
  outputs = [ "out" ];
  buildPhase = ''
    ninja -j "$NIX_BUILD_CORES" src/boot/linuxx64.efi.stub
  '';
  installPhase = ''
    install -Dm444 src/boot/linuxx64.efi.stub "$out/linuxx64.efi.stub"
  '';
  # There are no userspace binaries or udev rules in this output.
  postFixup = "";
  installCheckPhase = ''
    test -s "$out/linuxx64.efi.stub"
    grep -aq '.sbat' "$out/linuxx64.efi.stub"
  '';
  dontStrip = true;
})
