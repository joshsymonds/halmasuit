#!/usr/bin/env bash
# No host configuration, kernel headers or devices required.
set -euo pipefail
root=$PWD
series=$root/tests/lib/nvidia-series.json
version=$(jq -er .version "$series")
pinned=$(jq -er .source "$series")
driver=${1:-$pinned}
if [[ -z ${1:-} && ! -d $pinned ]]; then
    driver=target/open-gpu-kernel-modules-$version
fi
if [[ ! -f $driver/version.mk ]] || ! grep -Fxq "NVIDIA_VERSION = $version" "$driver/version.mk"; then
    echo "Expected NVIDIA $version source. See design/nvidia-boot-handoff.md for archive setup." >&2
    exit 1
fi
mkdir -p target
tmp=$(mktemp -d "$root/target/nvidia-replay.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
cp -R -- "$driver/." "$tmp/driver"
# Verify the unpacked archive before running its Makefile on automatic
# discovery. An explicit path still supports replay outside Nix.
if [[ -z ${1:-} && $driver != "$pinned" ]]; then
    hash=$(nix-hash --type sha256 --base32 "$tmp/driver")
    if [[ $(nix-store --print-fixed-path --recursive sha256 "$hash" source) != "$pinned" ]]; then
        echo 'Unpacked NVIDIA source differs from the pinned Nix input' >&2
        exit 1
    fi
fi
chmod -R u+w "$tmp/driver"
cd "$tmp/driver"

# Keep NVIDIA's includes/defines, drop kernel code generation flags for userspace.
replay() {
    make -s -j2 -C src/nvidia-modeset -f Makefile -f - replay \
        TEST="$root/tests/hw" OUTPUT="$tmp/$1" LAB="$2" <<'MAKE'
replay: $(OUTPUT)-replay $(OUTPUT)-import $(OUTPUT)-transport $(OUTPUT)-validation $(OUTPUT)-edid
$(OUTPUT)-core.c: $(TEST)/nvidia-core.c
$(OUTPUT)-transport.cpp: $(TEST)/nvidia-transport.cpp
$(OUTPUT)-validation.cpp: $(TEST)/nvidia-validation.cpp
$(OUTPUT)-core.c $(OUTPUT)-transport.cpp $(OUTPUT)-validation.cpp:
	awk -F@ '$$1 != "//" || NF != 4 {print; next} { \
	    file = ($$2 ~ /^src\// ? "" : $$2 ~ /^nv/ ? "src/dp/" : "../common/displayport/" ($$2 ~ /[.]h$$/ ? "inc/" : "src/")) $$2; \
	    n = 0; active = 0; while ((getline line < file) > 0) { \
	        ++n; if (!active && line ~ $$3) {active=1; print "#line " n " \"" file "\""} \
	        if (active) {print line; if (line ~ $$4) break} \
	    } close(file); if (!active || line !~ $$4) {print $$0 > "/dev/stderr"; exit 1} \
	    print "#line " NR+1 " \"" FILENAME "\""; \
	}' "$<" > "$@"
$(OUTPUT)-core.o: $(OUTPUT)-core.c $(TEST)/nvidia-binding.h $(TEST)/nvidia-recovery.h $(TEST)/nvidia-ownership.h
	$(CC) $(filter-out -m% -f%,$(CFLAGS)) -I. -I$(TEST) -Werror -ffunction-sections -fdata-sections $(LAB) -c "$<" -o "$@"
# Full CA7D window flips use the driver's software floating-point LUT path.
color_src := $(filter ../common/softfloat/%.c src/nvkms-pow.c,$(SRCS))
color_obj := $(patsubst %.c,$(OUTPUT)-%.o,$(notdir $(color_src)))
vpath %.c $(sort $(dir $(color_src)))
$(color_obj): $(OUTPUT)-%.o: %.c
	$(CC) $(filter-out -m% -f%,$(CFLAGS)) -I. -fno-strict-aliasing -Werror -ffunction-sections -fdata-sections -c "$<" -o "$@"
$(OUTPUT)-transport: $(OUTPUT)-core.o $(color_obj) $(TEST)/nvidia-ownership.h $(TEST)/nvidia-inherited.h
$(OUTPUT)-transport $(OUTPUT)-validation: $(OUTPUT)-%: $(OUTPUT)-%.cpp
	$(CXX) $(filter-out -m% -f%,$(CFLAGS)) $(CXX_ONLY_CFLAGS) -I. -I$(TEST) -Werror \
	    -ffunction-sections -fdata-sections -Wl,--gc-sections $(LAB) "$@.cpp" $(filter %.o,$^) -o "$@"
# Compile the vendor timing library as supplied. Keep the test harness separate.
timing_src := $(filter ../common/modeset/timing/%.c,$(SRCS))
timing_obj := $(patsubst %.c,$(OUTPUT)-%.o,$(notdir $(timing_src)))
vpath %.c $(sort $(dir $(timing_src)))
$(timing_obj): $(OUTPUT)-%.o: %.c
	$(CC) $(filter-out -m% -f%,$(CFLAGS)) -fno-strict-aliasing -ffunction-sections -fdata-sections -c "$<" -o "$@"
$(OUTPUT)-edid: $(TEST)/nvidia-edid.c $(timing_obj)
	$(CC) $(filter-out -m% -f%,$(CFLAGS)) -I../common/modeset/timing -Werror -ffunction-sections -fdata-sections \
	    -Wl,--gc-sections $^ -o "$@"
$(OUTPUT)-%: $(TEST)/nvidia-%.c
	$(CC) $(filter-out -m% -f%,$(CFLAGS)) -I. -Werror \
	    -ffunction-sections -fdata-sections -Wl,--gc-sections $(LAB) \
	    "$<" -o "$@"
MAKE
    {
        "$tmp/$1-replay"
        "$tmp/$1-import"
        "$tmp/$1-transport"
        "$tmp/$1-validation"
        "$tmp/$1-edid"
    } > "$tmp/$1.txt"
}

replay original ""
jq -er '.crc, .handoff[]' "$series" > "$tmp/patches"
while IFS= read -r name; do
    patch --batch --forward -p1 --fuzz=0 < "$root/tests/lib/$name"
done < "$tmp/patches"
cp -R "$tmp/driver" "$tmp/continuity"
jq -er '.matched[]' "$series" > "$tmp/matched-patches"
while IFS= read -r name; do
    patch --batch --forward -p1 --fuzz=0 < "$root/tests/lib/$name"
done < "$tmp/matched-patches"
replay lab "-DLAB -DMATCHED"
diff -u "$tmp/original.txt" "$tmp/lab.txt"
cd "$tmp/continuity"
jq -er '.continuity[]' "$series" > "$tmp/live-patches"
while IFS= read -r name; do
    patch --batch --forward -p1 --fuzz=0 < "$root/tests/lib/$name"
done < "$tmp/live-patches"
replay continuity "-DLAB -DCONTINUITY"
diff -u "$tmp/original.txt" "$tmp/continuity.txt"
cat "$tmp/lab.txt"
