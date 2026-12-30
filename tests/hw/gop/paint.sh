#!/usr/bin/env bash
# Only in the synthetic OVMF derivation, after the regular stub patch.
set -eu
cp "$1"/{fixture,paint}.h src/boot/gop/
cp "$2/acpi/bgrt/image" src/boot/gop/image
sed -i -e '/^#include "gop\/probe.h"/a #include "gop/paint.h"' \
       -e 's/gop_sample(\&samples/fixture_sample(\&samples/g' src/boot/stub.c
test "$(grep -c 'fixture_sample(&samples' src/boot/stub.c)" = 2
if [[ ${3:-} == early ]]; then
    cp "$1/early.h" src/boot/gop/verify.h
    cp -f "$1/logo.h" src/boot/gop/logo.h
    sed -i -e '/^#include "gop\/early.h"/a #include "gop/verify.h"' \
           -e 's/early_present(\&target/fixture_present(\&target/' \
           -e '/fixture_sample(\&samples\[GOP_INITRD\]/a\        if (!early_verify(\&samples[GOP_ENTRY])) return EFI_DEVICE_ERROR;' src/boot/stub.c
    grep -q 'fixture_present(&target' src/boot/stub.c
    grep -q 'early_verify(&samples' src/boot/stub.c
fi
