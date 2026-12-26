{ stdenv, libdrm, pkg-config, systemd }:

stdenv.mkDerivation {
  pname = "lab-crc";
  version = "0";

  src = ./lab-crc.c;

  dontUnpack = true;
  dontConfigure = true;

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ libdrm systemd ];

  buildPhase = ''
    runHook preBuild
    $CC -Wall -Wextra -Werror -O2 $src $(pkg-config --cflags --libs libdrm libsystemd) -o lab-crc
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -Dm755 lab-crc $out/bin/lab-crc
    runHook postInstall
  '';

  meta = {
    description = "Per-head NVIDIA scanout CRC sampler for the gnomon lab";
    mainProgram = "lab-crc";
  };
}
