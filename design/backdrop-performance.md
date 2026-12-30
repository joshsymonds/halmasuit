# Gallery rendering and GPU cost

Run from the repository root as a desktop user with a populated Cargo cache.
Use a render node you can access directly. Neither tool takes the seat or
connects to a running compositor. Only render trusted local shaders.

```sh
nix develop --offline
export HALMASUIT_PREVIEW_RENDER_NODE=/dev/dri/renderD128
export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
cargo build --release --locked --offline -p halmasuit --bin halmasuit --features preview,backdrop
python3 -B -m unittest discover -s tools/backdrops
```

## Measure a full desktop redraw

Use an idle GPU. Run each backdrop separately from media capture.

```sh
python3 tools/backdrops/measure.py backdrops/aurora > target/aurora.json
python3 tools/backdrops/measure.py backdrops/hanami > target/hanami.json
python3 tools/backdrops/measure.py backdrops/horizon > target/horizon.json
jq '{backdrop, device, sha256, gpu_ms_per_pair, median_gpu_ms_per_pair}' target/{aurora,hanami,horizon}.json
```

[measure.py](../tools/backdrops/measure.py) uses the existing
[wallpaper profiler](../tests/hw/wallpaper-profile.md). Its desktop mode
advances the scene clock without sending events. The tool copies the
original GLSL and seeds each track in a temporary manifest with its
settled `halmasuit.visual.desktop` target. Horizon's shutdown-only track
stays at its initial value. The shader and its automatic uniforms remain
live. The script rejects bindings that would require more cue history.

A pair draws both 2560 × 1440 heads at one scene time, with origins 0 and
2560 on a 5120 × 1440 canvas. Each round warms four pairs, drains the GPU
and draws 120 pairs with full damage into two persistent ABGR8888 targets.
The scene advances by 1/120 s per pair starting at zero. Submission is
unpaced. Divide each round's `gl_elapsed_ns` by 120 million for milliseconds
per pair. The script rejects software or unidentified devices, invalid
timer queries and skipped draws. It preserves the raw samples in the JSON.

One `GL_EXT_disjoint_timer_query` covers the round, including any gaps
between submissions. This measures offscreen throughput including Smithay
composition. It excludes PNG readback, video encoding, foreground clients,
the wallpaper feed and scanout. Transition cost, flip cadence and power
require separate measurements.

### Vermissian, 2026-12-29

The AMD Ryzen 9 9955HX integrated GPU used radeonsi (raphael_mendocino,
ACO), OpenGL ES 3.2 Mesa 26.3.0 on `/dev/dri/renderD128`. The host was
shared. The driver reported a 64-bit timer and `mesa_software=false`.
All nine rounds submitted 240 head draws with no disjoint results.

| Backdrop | Round 1 (ns) | Round 2 (ns) | Round 3 (ns) | Median GPU ms per pair |
| --- | ---: | ---: | ---: | ---: |
| Aurora | 1,468,708,000 | 1,463,147,600 | 1,463,149,120 | 12.19 |
| Hanami | 1,862,215,600 | 1,859,089,240 | 1,858,019,720 | 15.49 |
| Horizon | 1,906,136,560 | 1,901,417,200 | 1,902,101,120 | 15.85 |

At 60 Hz a refresh takes 16.67 ms. All three scenes fit inside that interval
in these rounds, with little time left for other work. All three exceeded
the 8.33 ms interval at 120 Hz. These offscreen numbers include the drifting
curtains, blossom, butterflies and water glints. The one-second profile ends before the trout
jumps. It does not measure sign-in or predict live frame rates.

Input SHA-256 sums for these runs and the gallery renders follow.

```text
3af0bb672c269ba00250cb45f42ed83f24d632817f749e2a9ba179220313fe08  backdrops/aurora/wallpaper.json
c297b25ca31598a528234383344f7714c6252a579850fcc9c636acb7a63e1531  backdrops/aurora/main.glsl
8a62886c02336f093ca86b37f4389bb077e224ae4da590aca119a2450b6533ba  backdrops/hanami/wallpaper.json
f92855aeb37748e686230908a645d60732f5f34b4ea27f81735b9abbee86aeeb  backdrops/hanami/main.glsl
3e24b74eca445f060bfa194b95fd93018579ff6973bde8d7cd31463be6254658  backdrops/horizon/wallpaper.json
0b6c79a6231ca5882f4f09b644bbc19fb0e688bddc99d1a5d8c1268f53a5d213  backdrops/horizon/main.glsl
```

## Rebuild the gallery

Choose a fresh output directory. The dev shell includes FFmpeg and
ffprobe. The gallery needs the `backdrop` feature only. For an installed
authoring CLI on PATH, omit `--binary`.

```sh
python3 tools/backdrops/gallery.py backdrops/aurora target/gallery --binary target/release/halmasuit
python3 tools/backdrops/gallery.py backdrops/hanami target/gallery --binary target/release/halmasuit
python3 tools/backdrops/gallery.py backdrops/horizon target/gallery --binary target/release/halmasuit
```

[gallery.py](../tools/backdrops/gallery.py) snapshots each shader and
manifest, logs their SHA-256 hashes, then uses `halmasuit backdrop render`
for every frame. It samples 0 through 12,483 ms at 60 fps, rounding each
timestamp to the nearest millisecond. The CLI replays the seven cues,
including both desktop events, at their original times. All shots end
at black. A 350 ms fade up from black closes the loop without moving a
cue. Each movie lasts 12.5 seconds.

| Movie | Poster from original PNG | Time |
| --- | --- | ---: |
| `aurora.mp4` | `aurora.webp` | 3400 ms |
| `hanami.mp4` | `hanami.webp` | 6400 ms |
| `horizon-lifecycle.mp4` | `horizon-lifecycle.webp` | 5200 ms |

All six assets are 1152 × 648. The MP4s use silent H.264, 4:2:0 BT.709
and fast start. The tool checks stream metadata before installing the
files and refuses to overwrite existing assets. Temporary PNGs live under
the output directory until encoding finishes. Rendering and compression
can vary with the driver and FFmpeg build.
