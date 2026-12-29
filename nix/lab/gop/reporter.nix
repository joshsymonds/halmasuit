{ pkgs }:
pkgs.runCommandCC "halmasuit-gop-report" { buildInputs = [ pkgs.glibc.static ]; } ''
  mkdir -p "$out/bin"
  cp ${./report.h} report.h
  $CC -Wall -Wextra -Werror -I. -Os -static -o "$out/bin/halmasuit-gop" ${./report.c}
''
