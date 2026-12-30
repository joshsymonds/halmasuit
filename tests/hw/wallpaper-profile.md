# Cost of a full wallpaper redraw

Use an idle host with GLES 3 and a populated Cargo cache. The default uses
surfaceless Mesa EGL. Set `HALMASUIT_PREVIEW_RENDER_NODE` to a render node
such as `/dev/dri/renderD128` to select a particular EGL device. Check the
renderer name in the result before interpreting the timings.
Run as your desktop user in `nix develop --offline`. Choose a fresh directory.

```sh
just profile-wallpaper target/wall-a 120 4
jq '.device, (.pairs as $n | .samples[] |
    [.round, .case, .submissions,
     (.gl_elapsed_ns | if . then . / $n / 1e6 else null end),
     .wall_ns / $n / 1e6, .submit_ns / $n / 1e6])' target/wall-a/samples.json
```

The arguments are output directory, pairs per sample, rounds and optionally
the old single-pass scene directory (default
`~/nix-config/modules/desktop/chrome-hexrain`). The recipe uses its Nix
generator and forces the same 5120×1440 desktop geometry as the old trial.
`just hexrain-bundle` uses [this checkout’s shaders](../../hexrain/) and the
same qsb extraction as the Android wallpaper. The profile directory contains
both versions and the control shader.

Each round rotates through clear, a moving band, single-pass Hexrain and
three-pass Hexrain. The release preview uses the real wallpaper backends
and two persistent 2560×1440 ABGR8888 targets with horizontal offsets
0 and 2560. Every sample warms up four pairs, drains, then replays the
same times starting at zero in 1/120 s steps, unpaced. Both heads sample
each time. Age zero forces full redraw even for an unchanged clear.
No PNGs, pixel downloads, clients, KMS or compositor wakeups.

The columns above are round, case, measured head submissions, GL elapsed,
wall and submit milliseconds per **pair**. Each submission is a successful
non-skipped Smithay output render. The 120-pair case submits 240 heads
and covers 884,736,000 target pixels. One pair per refresh would leave
8.33 ms for all work at 120 Hz. These samples measure offscreen throughput,
with no information about flips, presentation feedback or input latency.

- GL elapsed uses one `GL_EXT_disjoint_timer_query` across the whole sample.
  This measures time on the GL timeline, including any gaps between draws.
  Missing timer support, disjoint results or possible counter overflow give
  null. Check the recorded renderer. On llvmpipe this is software time.
- Wall runs through the final `glFinish`. Submit stops just before ending the
  query and draining. Both are elapsed host times and can include scheduling
  and driver stalls. They overlap GL execution.

## Verify and compare

For a quick check use `just profile-wallpaper target/smoke 2 4`. To test
the wall-only fallback on Mesa, prefix that command with
`MESA_EXTENSION_OVERRIDE=-GL_EXT_disjoint_timer_query` and use another
directory. Expect zero timer bits and null GL durations there.

```sh
jq -e '.head_size == [2560,1440] and .heads == 2 and .scene_hz == 120
  and .pairs == 2 and (.samples | length) == 16
  and all(.samples[]; .submissions == 4 and .wall_ns >= .submit_ns)
  and all(.samples | group_by(.round)[];
          (map(.case) | sort) == ["cheap","clear","hexrain","multipass"])' target/smoke/samples.json
```

Repeat on the same renderer, driver, power state and host load. Keep all
rounds and compare Hexrain against cheap within each round. Use clear to
estimate the cost of submitting even the simplest full frame. For a shader
change, verify the new scene inputs and check visuals separately, including
the seam. For a scheduling change, keep both inputs identical and separately
count actual renders, queue replacements and completed flips **per head**
with the same committing client. The trial's D-Bus counter counts batches
where any head queued. It cannot supply these counts. A reduction in
submissions should leave this fixed-work comparison largely unchanged.

## Gnomon, 2026-12-27

Offscreen GLES on RTX 5070 Ti, NVIDIA 615.78.08. The baseline used the
exact shader JSON from the cc1fe5c trial. The three-pass run used DMS
3d80ce22 with the desktop edge elevation and the same animation speed.
Four rounds of 120 pairs, both heads due at the same instant, yielded the
following GPU timings in milliseconds per pair.

| Path | Round 1 | Round 2 | Round 3 | Round 4 | Median |
| --- | ---: | ---: | ---: | ---: | ---: |
| Single pass | 3.329 | 3.351 | 3.349 | 3.575 | 3.350 |
| Three passes | 0.808 | 0.804 | 0.804 | 0.800 | 0.804 |

This includes the final texture composite. Different refresh phases can
require separate prepasses. The benchmark does not include KMS, desktop
clients, power management or input latency.

For fixed-time RGB comparisons, use the release binary built above. The
last three arguments specify per-head resolution, head count and elapsed
milliseconds. Both cases render through Smithay and read the results back.

```sh
bundle=$(just hexrain-bundle)
target/release/halmasuit --preview --wallpaper "$bundle" pair.png 2560x1440 2 12500
target/release/halmasuit --preview --wallpaper "$bundle" span.png 5120x1440 1 12500
```

At 12.5 s on NVIDIA, the split and full renders differed by at most 3/255
in any RGB channel and agreed across the eight columns around the seam.
A separate llvmpipe comparison with the Android Java renderer driven by
the desktop scene differed by at most 1/255 across 640×360 frames at 0,
12.5 and 137.25 s and a two-head 1280×360 frame at 12.5 s. The old shader
calculates lights per pixel. DMS interpolates a 32-pixel grid, so the old
and new paths can differ in lighting even with identical settings. On the
RTX 5070 Ti their mean absolute RGB differences at those three instants
were 1.31, 1.93 and 0.033 levels out of 255, with peak channel differences
of 36, 52 and 20. Reusing the scene uniform storage left the new path's
three PNGs byte-identical to the first multipass implementation.

## Vermissian, 2026-12-27

Base `cc1fe5c`, shared host, AMD Ryzen 9 9955HX (radeonsi,
raphael_mendocino, ACO), OpenGL ES 3.2 Mesa 26.3.0, 64-bit timer,
`mesa_software=false`. The local `body.glsl` SHA-256 was
`27c79d3ac68cc8a34cffd78f77aeb61cadefe891d83fe9c49924e6836216b0bb`.
All samples submitted 240 head renders. Times below are milliseconds per
pair. GL shows all three rounds in order. Wall and submit show medians.
These results do not predict NVIDIA timings or explain Gnomon's SM activity.

| Case | GL rounds | Wall | Submit |
| --- | ---: | ---: | ---: |
| Clear | 0.459 / 0.458 / 0.440 | 0.465 | 0.405 |
| Moving band | 0.712 / 0.725 / 0.673 | 0.721 | 0.625 |
| Hexrain | 118.697 / 119.298 / 120.021 | 119.532 | 103.317 |
| Hexrain without suns | 61.605 / 65.574 / 68.956 | 65.707 | 56.738 |
| Hexrain 2D only | 15.645 / 15.468 / 16.011 | 15.688 | 13.517 |

The last two are diagnostic runs that change the picture in the probe only.
To reproduce, copy `cheap.glsl` and `hexrain.json` into a new directory,
keeping the original GLSL at the absolute path in the JSON. In each copy
set the following `.uniforms.NAME.value.value` fields to zero, then run
the same release binary with `--preview --profile DIR 120 3` and the recipe's
`LD_LIBRARY_PATH`.

- **Without suns** sets `frontSunCount`, `backSunCount`, `frontNegSunCount`,
  `backNegSunCount` and `fastBackSunStrength`. Investigate `sunLight` first.
  The shader computes placement noise for 15 slots plus the fast sun.
  Placement depends on the frame and slot and could be shared across pixels.
  Changing the lights also changes shadow branches, so the delta includes
  downstream work.
- **2D only** sets `modeAmount`. This bypasses both lighting and
  `scaleField`. The remaining gap with suns disabled suggests checking
  per-cell reuse of heights and orientation, six-neighbour tests and
  shadowing. Even the 2D path evaluates three noise fields in `edgeStreams`.

Treat those as leads. Check any equivalent implementation at the original
uniform values, geometry and times before drawing a performance conclusion.

## Satin on Gnomon, 2026-12-28

The `multipass` case now measures the packaged Satin desktop. To compare
transitions we also ran the preview harness with stage overrides on the
same GPU and driver. Each entry is the median GPU time in milliseconds
per pair across four rounds of 120 pairs. The original three-pass desktop
took 0.786 ms in this run.

| Work | Full-resolution Satin preview | Packaged Satin shaders |
| --- | ---: | ---: |
| Desktop | 1.166 | 0.902 |
| Boot to lock | 4.226 | 2.438 |
| Middle 24% of boot to lock | 5.351 | 2.776 |
| Unlock and first 0.6 s of desktop | 3.773 | 2.158 |

The transition samples spread 120 pairs over each interval. Boot to lock
starts at scene time 5.25 s and spans three seconds. Unlock starts at
11.25 s. The regular `just profile-wallpaper` command measures the steady
desktop only. These offscreen timings exclude scanout and session content.

## Profiling a turn

Use the development shell and the same render node for each run. These
commands run offscreen without taking the seat, reading back frames or
starting a VM. They target the two 2560 × 1440 heads used above.

```sh
export HALMASUIT_PREVIEW_RENDER_NODE=/dev/dri/renderD128
bundle=$(just hexrain-bundle)
just profile-hexrain boot 30 3 "$bundle"
just profile-hexrain login 30 3 "$bundle"
just profile-hexrain desktop 30 3 "$bundle"
```

The arguments select a phase, pairs per round, rounds and an optional
bundle path. Boot samples the three-second blue-to-graphite wave from
5.25 s. Login samples the three-second graphite-to-desktop flip from
11.25 s. Each pair samples the midpoint of one equal interval. The
desktop control uses the ordinary 120 Hz scene clock. Both outputs use
the same stage per pair. The timer includes composition into the offscreen
targets. For each round, divide `gl_elapsed_ns` by `pairs * 1000000` for
GPU milliseconds per pair. A null GPU result means the timer was unavailable
or invalid. Wall time includes CPU scheduling delays.

### Shared lighting on Vermissian

The AMD integrated GPU on Vermissian ran both bundles under Mesa 26.3.0
with the same cell, light and material settings. Each row reports the
median of three GPU measurements per pair of 2560 × 1440 outputs. Each
measurement covered 15 pairs spread across one three-second turn. The
order of the bundles reversed in the second round.

| Turn | 2 px blocks and 48 samples | 4 px blocks and 24 samples | GPU time saved |
| --- | ---: | ---: | ---: |
| Blue to graphite | 76.89 ms | 56.51 ms | 26.5% |
| Graphite to desktop | 93.23 ms | 61.86 ms | 33.7% |

Both turns still exceed a 16.67 ms frame budget on this GPU at that
combined resolution. These timings exclude VM capture and display
scanout. Gnomon and Shrike use different GPUs.

### Reduced color pass on Vermissian

On 2026-12-29, the Ryzen 9 9955HX integrated GPU ran the preview
with Mesa 26.3.0 on `/dev/dri/renderD128`. The same binary profiled
the bundle from `bbba2a3` and the reduced turn bundle. Both use the
same DMS source and 4 px scatter pitch. The earlier bundle shades every
pixel and uses 24 samples per lighting effect. The new bundle shades
one quarter of the pixels during turns, simplifies the secondary face
at shared edges and uses eight samples per effect.

GPU milliseconds per pair of 2560 × 1440 outputs, including composition.
Each full interval is the median of three runs of 30 pairs, reversing
bundle order in the second run. For the midpoint, use
`just profile-hexrain login 1 9` and take the median of all nine rounds.

| Work | Earlier bundle | Reduced turns |
| --- | ---: | ---: |
| Boot to graphite | 46.52 | 14.44 |
| Login to desktop | 49.60 | 15.81 |
| Login midpoint | 52.34 | 17.04 |
| Settled desktop | 33.68 | 34.00 |

The midpoint still exceeds 16.67 ms here. These are warmed, unpaced
measurements. They exclude Niri startup, the wallpaper feed and scanout.
Check the actual desktop flip gap separately on the deployment GPU.

## Comparing login turns on Gnomon

Measured 2026-12-29 on Gnomon's RTX 5070 Ti with NVIDIA 615.78.08. The
active desktop stayed up. Six rounds rotated the order of all three
workloads. Each round measured 120 pairs of 2560 × 1440 outputs after
four warm-up pairs. The solid control draws a constant fragment on every
frame. Both Hexrain paths use the same clock, scene and scatter settings.

| Color pass | Median GPU ms per pair | Range of round means |
| --- | ---: | ---: |
| Solid control | 0.041 | 0.040–0.041 |
| Native, both faces fully shaded | 1.540 | 1.522–1.547 |
| Reduced, approximate secondary face | 0.545 | 0.539–0.549 |

At 120 Hz one refresh takes 8.33 ms. These are offscreen averages with
the final composite. They cannot identify isolated stalls, Niri startup
cost, GPU clock transitions or missed physical refreshes. At 12.75 s the
native and reduced previews differed at stage 2.5 and produced identical
PNGs at the settled desktop stage 3.

From the repository root in the development shell, select the GPU and
use a fresh output directory. The script uses the DMS pin in ~/nix-config.

```sh
HALMASUIT_PREVIEW_RENDER_NODE=/dev/dri/renderD128 tests/hw/profile-turn target/turn-gpu
```

### Physical flip timing

On the target machine, use matching, clean Halmasuit and host flake
revisions. The host flake must expose a continuity NixOS system under its
short hostname and pin this checkout as its `halmasuit` input. Build the
three variants from that checkout with the following command.

```sh
tests/hw/build-turn-systems target/turn-systems ~/nix-config
```

This creates three local system links and leaves the running system and
boot selection alone. The lab module in `turn-lab.nix` sets both timing
flags on the **initrd** renderer. For each attended trial boot one
variant with the host's ordinary test-boot mechanism, sign in from a
fresh greeter, and wait at least five seconds after the desktop appears.
Keep connector modes, session, wall power and startup applications the
same. Keep lock/resume trials separate from cold sign-in.

```sh
journalctl -b -u halmasuit -o cat --no-pager | grep -E 'turn flip|turn render|turn trace end' > native.jsonl
systemctl --user show -p Id -p ExecMainStartTimestampMonotonic -p ActiveEnterTimestampMonotonic \
    halmasuit-niri.service dms.service > services.txt
python3 -B tests/hw/turn_trace.py --services services.txt < native.jsonl
```

Save each variant under its own name. Compare the same connectors. The
measurement covers the second before promotion and the next four seconds
using kernel flip timestamps. The interval spanning promotion counts in
the post window. Inspect missing records, connector count, overflow,
p95 and maximum gaps, the worst interval's offset and its overlapping
stage times. A head that goes idle can have few or no flips. Separate
the active turn from the settled 30 Hz desktop using the raw timestamps.

The optional service timestamps must come from the same boot and login.
Save them before restarting a service. Zero is the compositor's desktop
promotion. The `startup` summary isolates the first 600 ms, before the
steady desktop rate can dominate the maximum. For its longest gap,
`dispatch_overlaps` intersects each head's render calls with the delay
between the preceding physical flip and its callback. Older logs use
`draw_us` from completed frames as an estimate.

With turn tracing enabled, the DRM compositor records each Smithay
`render_frame` call lasting at least 2 ms, even on a retry or an empty
frame. `render_calls` gives elapsed and calling-thread CPU microseconds
alongside voluntary and involuntary context switches. A large wall-to-CPU
difference suggests time off CPU. Voluntary switches can indicate a wait,
involuntary switches can indicate preemption. Neither identifies the
specific driver or wait. Counters are omitted if thread usage is unavailable.
These samples exclude later fence handling and KMS submission. Keep the
`turn render` lines with the flips so the trailer counts can be checked.

For a virtual rehearsal use `tests/hw/trace-turn-vm /tmp/new-turn-run`.
This boots a disposable virgl guest per variant using the recording
fixture, with display readback disabled. It exercises PAM and hosted Niri
and saves per-flip records and a summary. It measures virtual flips only.

## Diagnosing a hitch on the hosted desktop

The desktop trial enables `HALMASUIT_LAB_FLIP_TIMING`. Read the
`halmasuit::drm` events in the compositor journal for each connector.
The `flip cadence` event covers a one-second window. The extra fields
describe its longest interval. The `desktop flip gap` event describes
the interval crossing foreground promotion, even when a different gap
was longer. The timestamps use the monotonic flip clock.

Compare `gap_start_us`, `desktop_us`, `scene_start_us`, `queued_us`,
`submitted_us` and `gap_end_us` in that order, accounting for a deferred
frame that was already queued. `prev_dispatch_us` measures how late the
previous flip reached the loop. `scene_us` includes wallpaper sampling.
`render_sync_us` includes drawing and synchronization before queueing.
Feed costs can overlap these intervals and include work on superseded
frames. Do not sum them. Missing fields indicate unavailable measurements.

The initrd announces the end of boot at switch-root. This lets the
wallpaper turn while the rootfs starts. At login, `session_opened` can
start the turn before `session_client_first_frame`. Only the wallpaper
moves early. Foreground promotion still requires both events. On resume
the parked desktop may already be ready, so a turn can continue after
the desktop becomes interactive.

Compare a settled desktop, an opaque full-screen window and a return to
the desktop at the same modes. For each connector, divide the sum of each
counter by the sum of `flip_us - start_us` in seconds over complete windows.
`wallpaper_changes` counts distinct wallpaper element IDs or commits before
export, so a cached Hexrain frame used for several client updates counts
once. `wallpaper_pulls` counts requests serviced during scene construction.
`feed_ready_total_us` measures time spent collecting exports across the
window, including readiness checks. These are CPU wall times. Use GPU
counters separately. An idle head that stops flipping will not emit another
complete window until it resumes. A long interval across deliberate idle
is not a measure of interactive latency.

## Check DMA-BUF pixels without a modeset

Run the existing preview on a GPU render node as a normal user. For
example, from the development shell run

```sh
HALMASUIT_PREVIEW_RENDER_NODE=/dev/dri/renderD128 \
  just preview --wallpaper-dma tests/fixtures/wallpaper-shader-motion.glsl \
    /tmp/roundtrip.png 2560x1440 2 1111
```

A Hexrain scene directory works in place of the shader. Append the
optional stage after the time (2.5 for mid-unlock, 3 for the desktop).
The preview renders both views, exports each through the wallpaper feed,
sends the descriptor over a local socket, recreates the image from its
plane metadata and compares every RGB byte with the original. It also
checks that XRGB imports are opaque. The reference uses the same clear
color and opaque regions as scanout. This check fails on SHM fallback. It uses one renderer to test both directions.
The visible Niri session still needs a separate test of its advertised
modifiers, import and release behavior, login timing and power use.

In the live journal, look for `wallpaper DMA target` with the selected
modifier and `preallocated` flag. Confirm steady-state transfers by
sampling the wallpaper helper's `/proc/PID/io` character counters over
the same interval as the cadence counters. A SHM feed at 30 Hz on two
2560×1440 heads reads and writes 884,736,000 bytes per second each.
These counters describe logical I/O, independent of disk activity.

## Desktop texture residency

The desktop can retain a private image from its wallpaper producer while
the GPU finishes the next one. Hexrain keeps the displayed color target
and one replacement per visible head. Video can share the same upload
across heads with separate source rectangles. A procedural shader still
needs private storage. A desktop subscriber always gets a separate export.

On two 2560×1440 outputs, removing one RGBA8 allocation per head saves
28.125 MiB of pixel storage before driver overhead. At 30 samples per
second it also eliminates 60 full-size copies per second. Physical memory
traffic depends on caches, tiling and compression.

A local offscreen comparison on AMD Radeon integrated graphics with
Mesa radeonsi gave the following results. Each path ran in five fresh
processes. The control passed no retained image to `Background::stage`
to exercise the private copy path. The other passed the image returned
by Hexrain. Both ran the same settled scene with two adjacent viewports.

| Measurement | Copy | Retain |
| --- | ---: | ---: |
| Resident VRAM per process | 146.30 MiB | 116.18 MiB |
| Resident GTT per process | 22.07 MiB | 22.07 MiB |
| Median graphics engine time per pair | 38.99 ms | 37.69 ms |

The probe used 16 samples starting at 1000 ms in 34 ms steps. It staged
both outputs before polling for completion. RGBA readbacks on both heads
at sample indices 0, 1, 9 and 15 matched byte for byte. The timing includes
two pairs of readbacks. It uses the change in `drm-engine-gfx` between the
ends of samples 5 and 15 divided by ten. Read `drm-resident-vram` and
`drm-resident-gtt` from the same render node's `/proc/self/fdinfo`
at both points, counting each `drm-client-id` once. On an integrated GPU
the driver can account for system memory as VRAM.

These figures cover the offscreen process. To assess client performance,
compare matched fullscreen presentation traces on the same hardware with
identical VRR settings, client workload and refresh rates.
