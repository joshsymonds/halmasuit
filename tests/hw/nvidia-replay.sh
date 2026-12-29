#!/usr/bin/env bash
# No host configuration, kernel headers or devices required.
set -euo pipefail
root=$PWD
grep -Fxq 'NVIDIA_VERSION = 615.78.08' "$1/version.mk" || {
    echo 'Expected the 615.78.08 open driver source' >&2
    exit 1
}
mkdir -p target
tmp=$(mktemp -d "$root/target/nvidia-replay.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
cp -R -- "$1/." "$tmp/driver"
chmod -R u+w "$tmp/driver"
cd "$tmp/driver"

# Keep NVIDIA's includes/defines, drop kernel code generation flags for userspace.
replay() {
    make -s -C src/nvidia-modeset -f Makefile -f - replay \
        TEST="$root/tests/hw/nvidia-replay.c" OUTPUT="$tmp/$1" LAB="$2" <<'MAKE'
replay:
	$(CC) $(filter-out -m% -f%,$(CFLAGS)) -I. -ffunction-sections -fdata-sections \
	    -Wl,--gc-sections $(LAB) "$(TEST)" -o "$(OUTPUT)"
MAKE
    "$tmp/$1" > "$tmp/$1.txt"
}

replay original ""
for name in crc-vblank-wait nvidia-{boot-heads,modeset,link,raster}; do
    patch --batch --forward -p1 --fuzz=0 < "$root/tests/lib/$name.patch"
done
replay lab -DLAB
diff -u "$tmp/original.txt" "$tmp/lab.txt"
cat "$tmp/lab.txt"
