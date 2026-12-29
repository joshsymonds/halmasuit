#!/usr/bin/env bash
# Only in the synthetic OVMF derivation, after the regular stub patch.
set -eu
cp "$1"/{fixture,paint}.h src/boot/gop/
cp "$2/acpi/bgrt/image" src/boot/gop/image
sed -i -e '/^#include "gop\/probe.h"/a #include "gop/paint.h"' \
       -e 's/gop_sample(\&samples/fixture_sample(\&samples/g' src/boot/stub.c
test "$(grep -c 'fixture_sample(&samples' src/boot/stub.c)" = 2
