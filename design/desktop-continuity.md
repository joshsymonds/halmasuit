# Gnomon desktop continuity experiment

Keep DP-3 scanning the boot timing through login. Bring up DP-2 on a
separate CRTC with a rendered scene. Measure whether DRM would accept
the later DP-3 refresh change without enabling it. **Physical continuity
remains unproven.** The [matched run](nvidia-validation.md) still saw
the driver detach and retrain DP-3 even at 59.951 Hz.

## Wire the lab package

Use [gnomon-continuity.patch](../tests/lib/gnomon-continuity.patch)
**in place of both** compositor patches in the matched overlay. Keep
the Hexrain bundle, NVIDIA series and camera instrumentation. For the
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
  HALMASUIT_LAB_CAMERA_SYNC = "1";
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
