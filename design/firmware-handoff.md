# Can the last firmware screen turn into Hexrain?

**Gnomon now starts with live Hexrain on the first native frame.**
The [hardware results and decision](nvidia-boot-handoff.md#gnomon-decision)
supersede the proposed Gnomon experiments below.

An early reader can recover DEL/F12 only while those letters remain in the
firmware display buffer. Even a perfect copy cannot keep a monitor lit while
the GPU shuts down its DisplayPort link.

## What we know

[PLAN.md](../PLAN.md#gnomon-display-handoff-experiment) and the saved
`20261227T000823Z-halmasuit-production/handoff.txt` metadata describe the
filmed boot on `215e24a`. The framebuffer was 1024×768 with 4096 bytes per
row. Its boot logo table ([ACPI §5.2.23, BGRT](https://uefi.org/specs/ACPI/6.5/05_ACPI_Software_Programming_Model.html))
describes an 809×116 bitmap at (107,326). At `71ebe9a`,
[`wallpaper/dissolve.rs`](../crates/halmasuit/src/wallpaper/dissolve.rs)
places that bitmap on black using x86 boot dimensions. It cannot recover
anything drawn separately. I compared the actual saved bitmap with Shrike’s
`transition.jpg` from that boot. The bitmap contains only GIGABYTE and
the Ultra Durable badge. The film shows DEL, F12 and END along the bottom
of the left panel immediately before it goes dark. The right panel was
already dark. We need the full visible framebuffer on the boot head.

NVIDIA saw one firmware head. Its cached timing implies 2560×1440 at
59.95 Hz (241.5 MHz over 2720×1481 totals). **Actual wire timing and
scaling remain unknown.** Neither DP-3 nor DP-2 exposed a configured KMS
route. Both targeted 2560×1440 at 120 Hz. On the boot connector, the
hardware head changed from 0 to 3. NVIDIA reported `dplib` shutdown,
powerdown, reset and real retraining. Film showed both panels dark for
about 2.16 seconds, hiding most of the old dissolve.

The saved `hardware-summary.txt` places the powerdown request at kernel
+6.681 s, successful training at +6.902 s and the first DP-3 flip at
+6.919 s. The camera puts the left panel’s return around +9.45 s, after
roughly 2.61 s of darkness on that panel. A flip timestamp cannot tell
us when a monitor has lit up. This gap happened well into Linux boot.
The film cannot exclude other interruptions earlier in startup.

The [raster patch](../tests/lib/nvidia-raster.patch) reads a cache.
The [link patch](../tests/lib/nvidia-link.patch) distinguishes real training
from simulated calls. [NVIDIA 615.78.08](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/src/nvidia-modeset/src/nvkms-modeset.c#L2464-L2488)
treats DisplayPort as incompatible on this modeset path even before checking
head reassignment. Matching 60 Hz alone seems unlikely to help. Staying
there loses 120 Hz, and switching later moves the risk. A true
inherited flip would require the driver to preserve the live head and link
and expose that route to Linux at the intended timing.

## Driver changes we can ship

Gnomon's booted module was `nvidia-open-615.78.08-7.2.11`. Its Nix
derivation points to `/nix/store/cxd077nd2p5bj0sani78s07kd2dh5s3s-source`,
also cached on Vermissian. The five patch inputs match the repository
byte for byte. The [lab override](../tests/lib/gnomon-handoff.patch)
appends [the handoff patches](../flake.nix#L792-L799) to `driver.open`.
Keep any behavioral change separate from diagnostics, opt-in and scoped
to versions with verified takeover behavior.

The [modeset source](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/src/nvidia-modeset/src/nvkms-modeset.c#L1-L22)
uses MIT. Retain the copyright and permission notices with distributed
source or substantial excerpts. Check each changed file for exceptions to
[the package license](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/COPYING).
Publish a source patch and Nix override. Use [matching NVIDIA userspace
and GSP firmware](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/README.md)
from the driver package.

Trace [boot head assignment](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/src/nvidia-modeset/src/nvkms-rm.c#L1228-L1303)
through [DisplayPort resume](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/src/nvidia-modeset/src/dp/nvdp-connector.cpp#L1026-L1086)
to the first native commit. The driver tracks the firmware connector and
head. [A separate shutdown path](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/615.78.08/src/nvidia-modeset/src/nvkms-modeset.c#L4619-L4641)
can shut down all heads during initial setup because retained heads lack
complete timings. Check whether Gnomon actually enters that path. The
film and traces establish the DisplayPort shutdown only. Test whether
the driver can adopt the complete live state before considering any
change to the incompatibility checks.

## Where to look for the pixels

In nix-config `7ed6733a`, `hosts/gnomon/lab-halmasuit.nix` requests quiet
boot, blacklists simpledrm and efifb initialization and disables NVIDIA
fbdev. [The initrd unit](../nix/module.nix#L2062) waits for modules and
DRM. Reading `/dev/fb0` there is unreliable. The Linux
[x86 EFI stub](https://github.com/torvalds/linux/blob/v6.18/drivers/firmware/efi/libstub/x86-stub.c#L859-L870)
calls [GOP setup](https://github.com/torvalds/linux/blob/v6.18/drivers/firmware/efi/libstub/gop.c#L430-L473)
before [ExitBootServices](https://uefi.org/specs/UEFI/2.10/07_Services_Boot_Services.html),
when firmware graphics services expire.
Linux passes framebuffer geometry and location without saving pixels.

Prefer the unified kernel image (UKI) stub at entry, before
[splash drawing](https://github.com/systemd/systemd/blob/v259/src/boot/stub.c#L1137-L1139).
Use [UEFI graphics output (GOP), §12.9](https://uefi.org/specs/UEFI/2.10/12_Protocols_Console_Support.html)
with `EfiBltVideoToBltBuffer`. Avoid `SetMode`, which clears to black.
Firmware or the boot manager may already have erased the hints. A later
kernel hook cannot recover them.

## First agent brief — measure survival only

Use [the handoff lab variant](../tests/lib/gnomon-handoff.patch).
Verify the pinned host uses [`boot.uki.settings.UKI.Stub`](https://github.com/NixOS/nixpkgs/blob/nixos-unstable/nixos/modules/system/boot/uki.nix#L75-L81)
and override it only for this measurement.
Sample the console GOP at entry and again before initrd assembly. Use
checked dimensions and bounded row reads. Compare RGB against the displayed,
unrotated BGRT and look for nonblack pixels in the expected prompt band
outside it. Ignore reserved bytes and wipe scratch space.
Pass only dimensions, sample stage,
elapsed time, match/presence/skip flags and a bounded skip reason via the stub’s
[generated initrd](https://github.com/systemd/systemd/blob/v259/src/boot/stub.c#L1164-L1186).
Report those fields once from the initrd. No screenshots, hashes, EFI
variable writes or console output from the probe.

**Accept** when adding a footer to [the synthetic logo screen](../tests/lib/firmware-fixture.nix)
changes only the band flag. Exercise both inputs in one opt-in UKI boot
using [Phase B’s OVMF setup](../tests/lib/phase-b-golden.nix#L513).
Ambiguous outputs, invalid geometry or read failures must skip and boot
normally. Preserve signing, recovery, authentication and all existing frame
and `login-flash` assertions. Stop if the probe requires relaxing them.

For a later scheduled one-shot, keep CRC sampling off and the camera pulse
on. Align both panels with `just lab-camera` and
`just lab-timeline-check RUN --expect greeter-cadence --handoff --no-write`.
If the film locates DEL/F12 in that band but it is black at entry, stop
and move the probe earlier into the loader. A positive band alone cannot
identify letters. Any dark interval breaks visible continuity. Only a
completed inherited flip establishes takeover without modeset permission.
Use a DP analyzer to establish actual timing and uninterrupted sync.

### Running the survival probe

The [lab module](../nix/lab/gop/default.nix) targets the systemd 262
x64 stub used by nix-config `7ed6733a`. Its `system.build.uki` uses
the generated ukify configuration with `boot.uki.settings.UKI.Stub`.
Only `--gop` applies [the extra import](../tests/lib/gnomon-gop.patch)
after the camera handoff patch. It leaves the installed loader, signing,
return timer, default generation and regular `--handoff` image alone.

* `just lab-gop-test` runs the sampler against synthetic EFI services.
  It checks the 800×600 fixture, reserved bytes, overlapping logo and band,
  malformed data, ambiguous outputs, first and last row errors and erasure.
* `just lab-gop-ovmf` boots one test-only UKI using Phase B's OVMF and
  virtio GPU under TCG. A separate [painter](../tests/hw/gop/paint.h)
  supplies a private ACPI tree, draws the fixture at entry and adds only
  a footer before the second read. The tiny initrd runs the lab reporter
  and checks both records via serial. This exercises GOP and initrd delivery.
  It cannot establish what the board or boot manager leaves on screen.

For a **separately authorized physical run**, the coordinator can use
`just lab-run halmasuit-production --gop` from the integrated revision.
This signs and boots the one-shot, with camera sync on and CRC off.
The runner omits the BGRT bitmap for this measurement, so the ordinary
bitmap placement summary will say unknown. Read the two `halmasuit-gop`
lines in the handoff report alongside the film. The greeter cadence
verdict remains independent of these observations.

The [sampler](../nix/lab/gop/sample.h) reads the console GOP only, up to
4096×2160, with one 16 KiB row and a 64 KiB EFI map. It requires a
unique displayed, unrotated BGRT in the ACPI 2+ XSDT and an uncompressed
24- or 32-bit BMP with a 40-byte DIB header, at most 5 MiB and 1,048,576
pixels. Each stage reports its own read duration in microseconds. Zero
means unavailable or below resolution, including the virtualized clock.
The generated `/.extra/halmasuit-gop` holds two 24-byte records, mode
0400. The initrd service reports each once.

The text console may have no GOP. In addition to a single console GOP
and the EDK II splitter with one backing device, accept a unique GOP
marked [ConOut](https://github.com/torvalds/linux/blob/v6.18/drivers/firmware/efi/libstub/gop.c).
Check at most 16 handles. Never break a tie by enumeration order.
On skip the reporter names the failed step, from handle selection through
BGRT validation and row reads. Older recordings lack a reason.

Treat missing records or `skip=1` as unknown. Otherwise `match=1` means
exact RGB equality throughout the logo rectangle. Independently, `band=1`
means at least one nonblack RGB pixel outside that rectangle in the bottom
eighth (rows 672–767 at 1024×768). A cursor or menu can also cause this.
If the letters survive at entry only, any later capture must move to
entry. If already absent there despite a confirmed footer in the film,
investigate the loader. Neither observation establishes uninterrupted DP.

## Test the physical handoff separately

Trace the first point where NVIDIA can either import the firmware head
or detach it. On the lab build, log the complete old and requested timing,
physical head mask, link settings and each independent reason for teardown.
The current patch reports only the first matched reason. Compare a
primary-only request matching the cached timings with the existing dual
120 Hz baseline. Keep the normal desktop at 120 Hz. Do not suppress the
driver’s safety checks. If the primary stays lit, isolate the second head
enable and refresh change next. Count every gap, including deferred ones.
If DP still powers down, record the driver dependency and stop treating
compositor scaling as a path to uninterrupted scanout.

## Turning the actual pixels into Hexrain

For the visual prototype, transfer the actual boot frame in a bounded,
single-use buffer from the early reader to Halmasuit. Only use a known
firmware splash before any boot menu, recovery UI or credential prompt.
Skip uncertain content. Avoid disk, logs, user wallpaper feeds and exports.
Clear CPU copies after upload and release the texture on completion or
cancellation. Use the boot panel’s observed stretch or fit. The previous
4∶3 fit made the logo visibly narrower. In [Hexrain](hexrain/README.md),
bind the texture in the [color pass](../crates/halmasuit/src/wallpaper/hexrain/pipeline.rs#L218)
and update the [Hexrain shader](../hexrain/frag/chrome_hexrain.frag). Sample the
projected screen in each tile’s original coordinates on its outgoing boot
face only. Match the first image exactly, including seams. Preserve shared
motion, other outputs, client priority and black shutdown. Extend
[preview](../crates/halmasuit/src/preview.rs) to check each endpoint byte
for byte against its own reference, synthetic splash then blue Hexrain.
Preserve the optional BGRT dissolve as a separate effect.

Keep [takeover](../crates/halmasuit/src/drm/takeover.rs) timing and routing
checks. On an inherited route, hold stage zero until the [replacement flip completes](../crates/halmasuit/src/drm.rs#L2548)
without [ALLOW_MODESET](https://github.com/torvalds/linux/blob/v6.18/include/uapi/drm/drm_mode.h#L1065-L1078).
`TEST_ONLY` checks the old planes. If a modeset is required up front or
on retry, [discard the picture](../crates/halmasuit/src/drm.rs#L2719) and
repaint ordinary wallpaper on both scanout paths.


If importing the live head proves impossible, a separate experiment could
render the initial turn directly into the still-visible firmware buffer
before driver takeover, with a measured software rendering budget. This
could put the flip where the logo is visible without replaying it later.
It still leaves the link interruption to solve. Do not delay login or
describe a transition across a black interval as uninterrupted.
