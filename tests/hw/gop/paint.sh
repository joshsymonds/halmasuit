#!/usr/bin/env bash
# Only in the synthetic OVMF derivation, after the regular stub patch.
set -eu
cp "$1"/{fixture,paint}.h src/boot/gop/
cp "$2/acpi/bgrt/image" src/boot/gop/image
sed -i -e '/^#include "gop\/probe.h"/a #include "gop/paint.h"' \
       -e 's/gop_sample(\&samples/fixture_sample(\&samples/g' src/boot/stub.c
test "$(grep -c 'fixture_sample(&samples' src/boot/stub.c)" = 2
if [[ -n ${3:-} ]]; then
    cp "$1/early.h" src/boot/gop/
    cp "$3" src/boot/gop/early.bgr0
    sed -i -e '/^#include "gop\/paint.h"/a #include "gop/early.h"' \
           -e 's/fixture_sample(\&samples\[GOP_ENTRY\], GOP_ENTRY);/early_entry(\&samples[GOP_ENTRY]);/' \
           -e '/^        display_splash(loaded_image, sections);/i\        early_write(\&samples[GOP_ENTRY], PE_SECTION_VECTOR_IS_SET(sections + UNIFIED_SECTION_SPLASH));' \
           -e 's/fixture_sample(\&samples\[GOP_INITRD\], GOP_INITRD);/early_initrd(\&samples[GOP_INITRD]);/' src/boot/stub.c
    test "$(grep -c '^        early_.*(&samples' src/boot/stub.c)" = 3
fi
