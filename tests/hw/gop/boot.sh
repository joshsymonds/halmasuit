#!/usr/bin/env bash
# Standalone, single boot. Phase B's OVMF and virtio GPU with a tiny initrd.
set -euo pipefail
: "${reporter:?}" "${busybox:?}" "${ukify:?}" "${stub:?}" "${kernel:?}" "${ovmf:?}"
geometry=xres=800,yres=600
if [[ ${1:-} == early ]]; then geometry=xres=1024,yres=768; fi
mkdir -p root/bin esp/EFI/BOOT
cp "$reporter" root/bin/report
cp "$busybox" root/bin/busybox
cat >root/init <<'INIT'
#!/bin/busybox sh
/bin/report && echo gop-report-complete
/bin/busybox poweroff -f
INIT
chmod +x root/init
(cd root && find . -print0 | cpio --null -o -H newc) > initrd
echo 'ID=gop-test' > os-release
"$ukify" build --stub="$stub" --linux="$kernel" --initrd=initrd --os-release=@os-release \
    --cmdline='console=ttyS0,115200 quiet panic=-1' --output=esp/EFI/BOOT/BOOTX64.EFI
timeout 120 qemu-system-x86_64 -accel tcg -cpu max -machine q35 -m 1024 -smp 2 \
    -nodefaults -no-reboot -display none -nic none -serial file:serial \
    -bios "$ovmf" -vga none -device virtio-gpu-pci,"$geometry" \
    -drive format=raw,file=fat:ro:esp,if=virtio,readonly=on || { tail -40 serial; exit 1; }
tr -d '\r' < serial > log
grep '^halmasuit-gop ' log || { tail -40 log; exit 1; }
test "$(grep -c '^halmasuit-gop ' log)" = 2
grep -qx 'gop-report-complete' log
if [[ ${1:-} == early ]]; then
    grep -Exq 'halmasuit-gop stage=entry width=1024 height=768 elapsed_us=[0-9]+ match=1 band=0 skip=0' log
    grep -Exq 'halmasuit-gop stage=initrd width=1024 height=768 elapsed_us=[0-9]+ match=0 band=1 skip=0' log
    grep -qx 'halmasuit-early blt=ok rows=768' log
    echo 'Hexrain single write and full RGB readback passed'
    exit 0
fi
grep -Exq 'halmasuit-gop stage=entry width=800 height=600 elapsed_us=[0-9]+ match=1 band=0 skip=0' log
grep -Exq 'halmasuit-gop stage=initrd width=800 height=600 elapsed_us=[0-9]+ match=1 band=1 skip=0' log
