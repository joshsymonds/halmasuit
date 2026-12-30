# Show Hexrain before NVIDIA takes the boot head

**One pre-rendered Hexrain frame worked in OVMF.** The writer lives only in
[the synthetic test](../tests/hw/gop/early.h). Gnomon ran the read-only
probe. For a future filmed experiment in a signed lab UKI, use
the console Graphics Output Protocol (GOP) once before Linux starts.
Test whether the image survives initialization until head shutdown.
Expect the [DP interruption](nvidia-boot-handoff.md) to remain. Keep dual 120 Hz.

## Why the console import is too late

Gnomon [disables simpledrm, efifb and NVIDIA fbdev](firmware-handoff.md#where-to-look-for-the-pixels).
There is no dependable initrd `/dev/fb0`. References use pristine NVIDIA 615.78.08.

* `kernel-open/nvidia/nv.c:6484–6647` can recover geometry from a registered
  fb or exported screen info on a matching BAR. The resource-only fallback
  returns address and size with zero dimensions. In `src/nvidia/arch/nvalloc/unix/src`,
  `osinit.c:1084–1170,2107` requests console reservation and BAR1 preservation
  at the BAR base. `unix_console.c:322–374` requires a reserved descriptor
  for VT geometry. RM's legacy save/restore skips UEFI (95,174).
* In `src/nvidia-modeset/src/nvkms-evo.c`, the first NVKMS console geometry
  checkpoint is **after `nvRmGetVTFBInfo` at 5137, before VT save at 5141**.
  Allocation sets `coreInitMethodsPending` at 5185. Tile import precedes
  DP resume (5223–5242). MST policy at 9033 can trigger shutdown before
  `nvRmImportFbConsoleMemory` at 9039.
* `nvkms-rm.c:4804–4877` skips zero width and unsupported depths. For
  depth 32 it requests X8R8G8B8, pitch × height, on the internal open
  with `NvHsMapPermissionsNone`. `NV01_MEMORY_FRAMEBUFFER_CONSOLE` references
  existing storage (`src/nvidia/src/kernel/mem_mgr/console_mem.c:37–90`).
  Restore modesets (`nvkms-console-restore.c:740–818`). Disable can unmap
  BAR1 (`nvkms-rm.c:4879–4909`, `console_mem.c:102–119`). Registration
  proves neither scanout nor a writable DRM buffer. Pending core
  rejects both flip validation and commit (`nvkms-flip.c:558–573`).
  A committed modeset consumes the flag (`nvkms-modeset.c:4304–4312`).
* `dp/nvdp-connector.cpp:1082` passes `isUefiSystem=false`.
  In `src/common/displayport`, the provider stub returns
  success with zero lanes and rate (`inc/dp_evoadapter.h:59`). The rate
  fails `src/dp_evoadapter.cpp:1769`. Forcing true still leaves the SST
  assessment guessed and skips active link import (`src/dp_connectorimpl.cpp:5488–5600`).

## One write, before the kernel

Keep the [entry sample](../nix/lab/gop/stub.patch) read-only. Embed the frame
in a separate opt-in [systemd 262 stub](../nix/lab/gop/stub.nix) before UKI
signing. Write in `src/boot/stub.c:1224–1227`, **after `measure_sections`
and before `display_splash`**. Skip if `.splash` exists. Stock
`splash.c:323–365` uses `LocateProtocol` and fills the screen before
blitting, risking a black frame.

Require the same unambiguous [console](../nix/lab/gop/probe.h) handle and
mode as at entry, exact asset size, BGRT match and a known unattended
logo screen. Skip recovery, prompts and uncertainty. Logo match alone
cannot exclude a prompt. Use one [GOP Blt](https://uefi.org/specs/UEFI/2.10/12_Protocols_Console_Support.html)
with `EfiBltBufferToVideo`, all origins zero, 1024×768 and source Delta
4096, top-down BGR0. GOP handles destination stride. No fill, SetMode,
BAR access, pixel export, animation loop or wait. A failed write may be
partial. Never retry it. Continue stock boot on every path, with no GOP
calls after [ExitBootServices begins](https://uefi.org/specs/UEFI/2.10/07_Services_Boot_Services.html).
Keep normal DRM validation, modeset fallback, retraining and logo discard.

## Evidence and rejection criteria

The first four [saved boots](nvidia-boot-handoff.md#recorded-evidence) report EFI
1024×768×32, stride 4096 in `firmware/boot_params/data`. The 1440p timing
cache gives no buffer dimensions. In the filmed run, kernel +5.163665 s
had head 0 active on 8192, +6.646738 s selected DPLib shutdown and
+6.680775 s requested zero lanes. The later December 29 probes confirmed console registration with
first core pending.

1. The same test stub passed the [800×600 control and 1024×768 experiment](../tests/hw/gop/boot.sh).
   The control skipped the frame and preserved both survival assertions.
   At 1024×768 the embedded frame replaced the synthetic logo in one write.
   All 786,432 RGB pixels matched on readback before initrd assembly.
   The VM does not measure physical light or driver takeover. Time to
   greeter including asset loading is still unmeasured.
2. In a separately authorized filmed run, align both panels with the camera
   pulse, CRC off. Require recognizable blue tiles before the first driver
   head query and through initialization. Earlier erasure or darkness fails
   retention even if readback succeeded. A gap at detach still fails
   continuity. Only a DP analyzer can confirm uninterrupted active video
   through both heads reaching 120 Hz.

## Reproduce from the workspace root

In the development shell, use the same Hexrain shader as the desktop.
The [preview](hexrain/README.md#offline-preview) runs in software.
Only use a generated frame here. The frame becomes a Nix store input
and the synthetic stub can go to the configured build cache.

```sh
set -eu
mkdir -p target
unset HALMASUIT_PREVIEW_RENDER_NODE
bundle=$(just hexrain-bundle)
just preview --wallpaper "$bundle" target/early.png 1024x768 1 0 1
ffmpeg -nostdin -v error -i target/early.png -vf 'format=bgra,lutrgb=a=0' \
  -frames:v 1 -pix_fmt bgra -f rawvideo target/early.bgr0
just lab-gop-frame target/early.bgr0
```

The VM paints a known synthetic screen and uses a private BGRT. It can
safely establish that there is no recovery or authentication prompt.
A real machine needs a separate decision about when it is safe to draw.
The ordinary probe and `just lab-run ... --gop` never include the writer.
