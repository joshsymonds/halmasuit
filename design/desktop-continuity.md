# Gnomon desktop continuity experiment

Keep DP-3 scanning the boot timing through login. Bring up DP-2 on a
separate CRTC with a rendered scene. Measure whether DRM would accept
the later DP-3 refresh change without enabling it. **Physical continuity
remains unproven.** The [matched run](nvidia-validation.md) still saw
the driver detach and retrain DP-3 even at 59.951 Hz.

## Repeat the Gnomon trial

The lab builds from the signed Git HEAD and an archive of the host
configuration on Gnomon. The default boot entry stays in place. The
unattended image returns automatically. The hosted image stays running
until the next reboot. Do one or the other from a controller with the
usual lab access, after logging out of the graphical session.

```sh
just lab-build-continuity  # build only
just lab-run halmasuit-production --continuity
# For a real login instead of automatic return
just lab-run halmasuit-production --continuity-desktop
```

Both builds keep the firmware picture until the first real GPU frame.
They omit the optional GOP writer and camera pulses. The initial
filesystem uses zstd and includes the EGL/GBM runtime at its original
store paths. The ordinary stage-two driver package stays intact.
See [core](live-core.md) and [transport](live-link.md) for the limits.

## Wire the lab package

Use [gnomon-continuity.patch](../tests/lib/gnomon-continuity.patch)
**in place of both** compositor patches in the matched overlay. Keep
the Hexrain bundle, select the continuity driver series and omit the camera pulse. For the
initrd service, the relevant settings are

```nix
services.halmasuit.package =
  inputs.halmasuit.packages.x86_64-linux.halmasuit.overrideAttrs (old: {
    patches = (old.patches or []) ++ [
      (inputs.halmasuit.outPath + "/tests/lib/gnomon-continuity.patch")
    ];
  });
services.halmasuit.rendering.primaryOutput = "DP-3";
services.halmasuit.rendering.firmwareDissolve = "stretch";
boot.initrd.systemd.services.halmasuit.environment = {
  HALMASUIT_LAB_CONTINUITY = "1";
  HALMASUIT_LAB_FLIP_TIMING = "1";
};
```

Replace the old `fit` assignment. Stretch assumes the panel stretches
the complete firmware screen. Check against film. The experiment requires
atomic DRM, Hexrain and DP-3 first. Outside that opt-in, ordinary mode
selection, first-frame rules and desktop behavior remain in effect.
There are no artificial wallpaper holds or forced fence polls.

* **Original splash** — Leave `HALMASUIT_LAB_FIRST_FRAME` unset. The
  compositor reconstructs the displayed BGRT bitmap at its boot offsets.
  This omits separately drawn footer text.
* **Confirmed early write** — Include the same [generated asset](nvidia-early-frame.md)
  in the initrd, for example with
  `boot.initrd.systemd.storePaths = [ earlyFrame ];` and set
  `HALMASUIT_LAB_FIRST_FRAME = "${earlyFrame}";` in the environment above.
  Supply an absolute path to a readable regular file, no final symlink.
  Use top-down 1024×768 BGR0, stride 4096, exactly 3,145,728 bytes,
  zero padding in every pixel. Never supply captured screen contents.
  If the writer can skip, gate the asset on its success record before
  compositor startup. Packaging the asset alone cannot establish success.

An invalid, blank or unavailable selected image goes straight to moving
blue Hexrain. There is no fallback from a rejected asset to a stale logo.
The overlay stays below clients and out of the wallpaper feed. The live
motion starts at stage 1 so the shader cannot expose the black backs of
stage 0 tiles under the dissolve. Later event targets and shutdown remain
unchanged. The shared desktop canvas can differ from the single-head
asset. The two-second dissolve covers that difference.

## Ordering and limits

1. Preserve live routes and timings. Cold DP-3 requires the advertised
   241500 kHz mode with 2720×1481 totals, matching sync edges and flags.
   Missing cold timing or incompatible routing fails lab setup instead
   of resetting all heads or trying the preferred 120 Hz timing.
2. Keep the opaque projected picture in the first submitted scene,
   including either presenter's normal first-flip modeset retry. A cold
   route still requires the driver's initial modeset. Nothing requests a
   black intermediate buffer. No claim of inherited scanout follows
   from the selected mode.
3. Allocate the complete layout up front. Suppress DP-2 rendering and
   timer wakeups until a matched DP-3 presentation cookie. Wake DP-2
   with pending damage and the usual synchronous first-submit policy.
   Its cold mode is the ordinary advertised choice (120 Hz on this rig).
   Hold dissolve progress at zero for the release flip. The next valid
   primary completion starts the clock independently of DP-2 success.
   With no DP-2 the first valid primary completion starts it. Lock and
   shutdown cancel staging. The secondary modeset can still stall
   dispatch or disturb the physical link.
4. After DP-2 presents (or solo), the dissolve retires and DP-3 completes
   with no outstanding work, recheck its actual raster. Probe the
   advertised 488400 kHz, 2750×1480 mode once via only the CRTC
   `MODE_ID` and `TEST_ONLY`, retaining every plane and connector.
   No `ALLOW_MODESET`, pending Smithay change, live commit or retry.
   Both success and rejection leave the real refresh and client
   presentation timing unchanged. The [link evidence](nvidia-link-evidence.md)
   cannot establish seamless 120 Hz. A future promotion needs a driver
   path preserving transport, verified scanout and synchronized compositor
   timing updates. A timer, login or successful test alone cannot do that.

Look for `lab continuity armed`, DP-3 `handoff complete`, the DP-2
release and submit, `firmware dissolve started` and `finished`, and
`lab 120 Hz TEST_ONLY, refresh deferred`. Absence of the probe is
inconclusive. Check DP-2's requested mask, any DP-3 remap, powerdown,
training and both panels on film through login. Count every interruption,
including a late one. Flip timestamps alone cannot prove visible light.

## Focused reproduction

In a disposable source copy in the development shell, with the same
generated asset as the early writer, run

```sh
patch --fuzz=0 -p1 < tests/lib/gnomon-continuity.patch
patch --fuzz=0 -p1 < tests/lib/gnomon-continuity-preview.patch
cargo nextest run -p halmasuit --bin halmasuit
bundle=$(just hexrain-bundle)
just preview target/early.bgr0 "$bundle" target/frames 2560x1440 stretch 0 1000 2000
just preview --wallpaper "$bundle" target/blue.png 2560x1440 1 2000 1
cmp target/frames/002000.png target/blue.png
```

The patched preview accepts a `.bgr0` file and uses stage 1 for Hexrain
on this path. Its first readback must equal the projected RGBA bytes.
Its last must equal the bare wallpaper at the same instant. A synthetic
BGRT run directory exercises the original preview path. These software
checks cover pixels and ordering logic, leaving driver behavior and
physical panel response for separate measurement.

## Gnomon results, December 30

Times are seconds since Linux started. The first frame is the compositor's
DP-3 flip timestamp. The dissolve starts after the second display is ready.
Both are software observations. The operator's report is the visibility
test. There was no GOP still, camera pulse or firmware modification in
the continuity images.

| Boot revision | First frame | Dissolve start | Result |
| --- | ---: | ---: | --- |
| 7484d6f | 17.36 | — | XZ control, primary detached and retrained |
| 60122bf | 6.75 | 6.87 | Smaller zstd initrd, matching head, preflight refused the active state |
| da6dbd1 | 6.48 | 6.82 | Active ID confirmed by RM, paired transfer complete, later physical link assessment and training |
| cf6c036 | 6.52 | 6.64 | No primary training or reset in the trace, operator saw black before Hexrain |
| 3da4e57 | 10.27 | 10.39 | Fixed DP-3 timing, no recorded primary training, reset or Adaptive Sync request. Operator saw black into Hexrain and the right monitor lit first. |

The XZ control spent 11.04 s between starting the unpack and freeing
the initrd. On cf6c036 this took 0.325 s. NVIDIA registered at 5.302 s
and Halmasuit started at 5.303 s. This is a large reduction relative
to the space-constrained XZ lab image. Older production runs were
already near seven seconds to the first frame.

On da6dbd1 the primary transfer completed at 6.483310 s. At 6.517337 s
the driver assessed four 5.4 Gbit/s lanes, then trained two at 6.627825 s.
Both calls were outside the first UPDATE. Inspect the entire trace,
including delayed requests on 8192 while bringing up 2048. An unknown
timeline field alone does not prove an uninterrupted signal. In particular,
greeter cadence passed on this boot despite the two physical requests.

The hosted trial leaves DP-3 at 59.951 Hz. The 120 Hz TEST_ONLY failed
with EINVAL. The inherited four 2.7 Gbit/s lanes provide at most 8.64
Gbit/s of encoded payload with 8b/10b. Even active RGB8 at 2560×1440
and 120 Hz requires 10.62 Gbit/s. No live refresh change is requested.

### Two displays and the remaining flash

On 3da4e57 the initrd still unpacked in 0.330 s. This boot had an
additional gap before userspace. The kernel freed the initrd at 2.829 s,
ran init at 6.572 s and registered NVIDIA at 9.069 s. The cause of the
extra delay is unknown. Both panels passed greeter cadence over 64 s.
Only DP-2 received the driver's Adaptive Sync enable. The latest test
still failed visually. Neither suppression of the delayed link assessment
nor fixed refresh by itself demonstrates uninterrupted light from DP-3.

The left GPU flip completed at 10.2735 s, the right at 10.3900 s.
The compositor started the left dissolve at 10.3929 s and finished at
12.4030 s. DP-2 had Hexrain from its first frame. These timestamps
describe three different events, GPU completion, animation start and
animation end. None is a measurement of when either panel lit up.

A two-head atomic request is a separate driver path. The retained
preflight requires requested head mask 1. A joint request with mask 3
would take the ordinary modeset path today. It would also pair a boot
window that must stay interlocked with a newly owned window that cannot
yet participate in the same interlock. Test that allocation, lifetime
and completion behavior in replay before a joint hardware commit.
An atomic commit alone does not synchronize the two monitors' response
to a new signal. A recording of both panels is needed to distinguish
a missing logo frame from a monitor reacquiring video. Do not use
greeter cadence or the lack of link training as a visual pass.

## Filming separated events on Gnomon

Run `just lab-run halmasuit-production --staged-desktop` from the controller
for the diagnostic one-shot. The build alone is
`bash tests/hw/build-handoff.sh . "$(git rev-parse HEAD)" --staged-desktop`.
It layers `gnomon-stages.patch` on the existing continuity compositor.
There are no extra NVIDIA changes. Leave the credentials UI alone during
the recording. Include the entire left screen and both monitors until
the small white square near the upper left disappears.

1. The initrd service holds for four seconds after device setup, before
   starting Halmasuit. Check the kernel's NVIDIA registration and early
   connector probes separately in the monotonic journal.
2. Halmasuit reconstructs the stretched BGRT logo (the BIOS key legend
   may be absent). Before queuing DP-3 it reads back the primary swapchain
   buffer once. The count of pixels with any RGB channel at least 96 can
   rule out an all-black buffer. It cannot establish a visible scanout.
   Readback errors make this evidence unavailable. The first valid DP-3
   completion starts a four-second hold with DP-2 gated.
3. The first valid DP-2 flip starts another four seconds with the logo
   fully opaque. A missing secondary acknowledgement times out after four
   seconds and invalidates the timing trial. Clients stay above the logo.
4. The next valid primary flip starts the usual two-second dissolve.
   Four seconds after release, a 600 ms white marker appears on DP-3.
   Compare both camera edges with the corresponding `camera sync`
   `flip_us` values. Check the journal again after the marker if SSH came
   up before it. Use video presentation timestamps, not frame numbers
   divided by the nominal rate. Allow for display latency and exposure.

A blackout near a boundary identifies a candidate trigger. Move that
boundary independently for confirmation. Secondary probing can occur
before either first flip. A clean flip alone cannot establish wire or
panel continuity. The diagnostic keeps the existing desktop and default
boot policy and does not enable the intrusive CRC sampler.

## First-commit control and return to normal timing

The two filmed runs on December 30 used 6d7f1ee and 9a5a1cd. The second
held the rendered logo for three seconds just before submitting DP-3.
Frame readback finished at 10.656 and 10.688 seconds from kernel start.
The flips completed at 10.717 and 13.774 seconds. Optical darkness began
around 10.90 and 13.78 seconds and lasted 2.248 and 2.244 seconds.
The delay followed the first commit to within about 0.18 seconds.
DP-2 was still gated. Neither a missing logo in the submitted buffer nor
the later dissolve explains the gap. Physical stream continuity during
the update remains unknown.

Use `--continuity-desktop` for the normal-speed trial. It has no startup
sleep, readback, white pulse or timed holds. The greeter supervisor
connection waits only while a boot dissolve is pending, bounded by the
two-second dissolve plus 250 ms. A stalled animation retires permanently
at that deadline. Disk unlock remains independent. The long, overlapping
diagnostic sequence above can be reproduced from the original revisions.

The new lab-only CA7D check covers one remaining source of stream change.
NVIDIA normally enables a Video Stream Configuration (VSC) packet on
DP even for ordinary RGB. For the retained head, preserve a disabled
generator only with a readable reset word or Gnomon’s exact disabled
word, the observed boot output resource, fixed timing, full-range SDR
RGB10 and no HDR override or metadata. The first trial (2911a2a) logged
`keep=0` because the word was `0x02000040`. VSYNC location and SU
override were set while enable and self-refresh were clear. Any other
word takes the regular NVIDIA packet setup.
Check `HS-DP event=boot_vsc` for the actual decision. Only `keep=1`
exercises this hypothesis. A successful flip still requires optical
verification.

### Checking the boot picture against login

Run `just lab-timeline-check RUN --expect greeter-cadence --handoff --no-write`
for these normal-speed images. They omit the intrusive CRC sampler, so
the separate `production` profile cannot verify its active-head requirement.
The cadence check requires the same compositor to prepare, start and
finish any observed firmware dissolve before launching the first greeter.
`overlay_minus_dissolve_end_us` is the signed gap to the first overlay
commit. A negative value means the overlay arrived while the picture
was still present, including during diagnostic holds.

| Gnomon run (UTC) | Overlay minus end | Order | VSC preserved |
| --- | ---: | --- | --- |
| 20261230T232909Z | −5.840 s | fail | uninstrumented |
| 20261230T233616Z | −7.937 s | fail | uninstrumented |
| 20261230T235355Z | +3.159 s | pass | no |
| 20261231T000022Z | +3.226 s | pass | yes |

On 4fe7508 the retained DP-3 flip completed at 6.491 s and DP-2 at
6.608 s. The logo dissolved from 6.611 to 8.621 s, the greeter launched
at 10.535 s and its first overlay arrived at 11.846 s. The driver
recorded no primary retrain on any of the four boots, including both
filmed blackouts. Neither the flip timestamps nor the VSC decision
can establish uninterrupted panel light on the unfilmed runs.

### Gnomon repeat, 20261231T014825Z, 4fe7508

**Physical continuity failed.** The observer saw a black flash on the
left and the right panel came on first. The same normal-speed image
as 20261231T000022Z logged `boot_vsc keep=1` and `retain_end head=0
core=1 frame=1 transferred=1`. Preserving the disabled VSC generator
was insufficient. No recording was required to establish the failure.

The kernel acknowledged the left flip at 10.307 s and the right at
10.424 s, in the opposite order from the observed first light. No
DP-3 link reset or training request appeared in the trace. The overlay
arrived 3.340 s after the dissolve finished. The greeter ordering and
flip cadence checks both passed despite the blackout.

The lab image holds the left display at 59.951 Hz through login. The
user noticed degraded motion in Electron on that output. Returning to
generation 948 restored 2560×1440 at 120 Hz on both connectors. Check
both physical modes after testing. A retained 60 Hz desktop does not
meet the 120 Hz requirement.

### Offline EDID replay on Gnomon

The two U2724D displays report identical DisplayPort timings. Each EDID
has a 241.500 MHz 2560×1440 timing first in the base block (59.951 Hz).
The EDID 1.4 native/preferred flag at byte 24 is clear. The CTA extension
lists 488.400 MHz 2560×1440 first (120 Hz) and reports one native detailed
timing. A direct swap would leave 60 Hz in that native CTA slot.

Run `just lab-nvidia-replay` with the [pinned NVIDIA source](nvidia-boot-handoff.md).
The [fixture](../tests/hw/nvidia-edid.c) replaces both serial fields.
It checks the following cases against NVIDIA 615.78.08 in userspace.

| EDID copy | First detailed timing | NV preferred query | Explicit 60 Hz query |
| --- | ---: | ---: | ---: |
| As read | 59.951 | 59.951 | 59.951 |
| Set the base preference flag alone | 59.951 | 59.951 | 59.951 |
| Move 120 Hz to the base, flag it, clear CTA native DTD count | 120 | 120 | 59.951 |

The last copy swaps two existing 18-byte descriptors and recomputes
both block checksums. It retains all 32 parsed timings. Explicit 120 Hz
lookup succeeds in every case. Both panels’ original and reordered copies
also passed di-edid-decode (libdisplay-info 0.4.0). The replay requests
a nonmatching rate for the NVIDIA preferred query to avoid an exact match.

This demonstrates a preference change in the public timing library.
It does not establish which algorithm the GPU's UEFI driver uses. A Linux
EDID override arrives after the firmware has programmed the link.

The next discriminating test requires changing the EDID visible at power-on
without writing the GPU or monitor firmware. With an external DisplayPort
emulator, first verify the original profile reproduces the boot timing.
Then compare the reordered profile with the same cabling. Measure the
**inherited** raster, lane count and link rate before any Linux modeset.
The target is 488.400 MHz with totals 2750×1480 and four lanes at 5.4
Gbit/s or better. A later Linux selection of 120 Hz proves nothing about
firmware selection. Even a matching boot timing needs a visible continuity
test and a takeover path supporting that timing. The existing retained
path is specific to 59.951 Hz.
