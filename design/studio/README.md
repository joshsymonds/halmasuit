[Open the native Wayland editor, attach a CLI or install with Nix](native.md).

# Hexrain controls in Studio

The [control manifest](../../hexrain/controls.json) ships beside Hexrain's shader passes.
Studio uses it for the web inspector and command console. The Rust creator
build embeds the same file, so a script can inspect and edit a draft without a
display server. Hexrain is the first supported shader. Opening a GLSL file in
the prototype does not infer controls or run the shader.

## Try it

In the web prototype choose Hexrain and open **Backdrop → Shader parameters**.
Pick **Base** for shared values or a phase for a local target. Click
**Inherited +** or **Preset +** to set timing without changing the value.
Reset removes the override. **Config** saves and opens Studio JSON drafts.
The browser preview and GPU measurements are prerecorded.

Use a current creator build for the commands below. Inside a checkout
run `nix shell .#halmasuit-backdrop`. The web console accepts these draft editing
commands without the `halmasuit studio` prefix and works on its open draft.

```sh
halmasuit studio describe hexrain --json
halmasuit studio set frontSunCount 6
halmasuit studio set tiltMax 8deg --phase desktop --duration-ms 1200 --delay-ms 100
halmasuit studio set stage 2 --phase lock --duration-ms 2000 --easing linear
halmasuit studio get tiltMax --phase desktop
halmasuit studio resolve --phase desktop
halmasuit studio reset tiltMax --phase desktop
```

Only set and reset write files. The CLI uses `halmasuit-studio.json` in the
working directory by default. Use `--draft PATH` to select another file.
Settings are stored under `controls.hexrain.base` and
`controls.hexrain.phases.<phase>`. A CLI draft without backdrop assignments
opens as seven Hexrain phases. The CLI edits the Hexrain settings in a mixed
draft independently of which backdrop is selected at a given cue.

## Reading the manifest

- Use the stable key for commands. Show the label, group and description to
  people. The binding identifies a shader field, a harness setting or a track.
- Numeric bounds are inclusive. Step is a slider increment. Preserve exact
  values such as strength 1.29 even when they fall between slider ticks.
  Integer targets require whole numbers. Colors use `#RRGGBB`.
- Values, defaults, bounds and increments use storage units. For example,
  `tiltMax` uses radians and displays in degrees. Pass `8deg` or a bare number
  in radians. An unsupported suffix or out-of-range target fails the edit.
- Only animatable controls accept phase targets. The phase names are
  `boot`, `luks`, `greeter`, `desktop`, `lock`, `unlock` and `shutdown`.
  A target overrides its base value. A missing base value inherits the preset.
  Stage has phase defaults and only accepts phase edits. It positions the
  lifecycle turn. The flat palette effect has separate timing controls.
- A new target uses the manifest's transition defaults. Later edits preserve
  unspecified timing. Delay and duration each accept 0 through 60000 whole
  milliseconds. The easing choices are linear and smoothstep. These are draft
  settings. The running compositor keeps its existing lifecycle timing.

## Measure Hexrain offscreen

Open [profiles.html](profiles.html) in a browser and choose a profile or
sweep JSON file. The viewer reads it locally. Select GPU, submission or wall
time and jump to the slowest sample to see its capture command. For a replay,
use the same `--draft PATH` and pass the report's `bundle` as `--bundle DIR`.
Keep both inputs unchanged. The report names the base directory and lists
overridden passes in `editedPasses`. Capture, profile and sweep apply
`assets.hexrain.files` over that directory even with an explicit bundle.
The resulting color pass must match the draft's `nativeTurns` (default
`true`). To use an export's passes unchanged, omit pass edits from the
replay draft and set its turn mode to match the export.

The creator package includes the native-turn shader bundle. To compare shader
revisions, pass `--bundle DIR` with the five compiled passes and scene. A local
Cargo build needs this flag unless you set `HALMASUIT_STUDIO_HEXRAIN` at build
time. Select the intended GPU with `HALMASUIT_PREVIEW_RENDER_NODE` and check
`device.renderer` in the result. Use a release build for performance work.

```sh
export HALMASUIT_PREVIEW_RENDER_NODE=/dev/dri/renderD128
halmasuit studio profile --phase login --frames 360 --samples \
    --heads 2 --size 2560x1440 --hz 120 > login.json
jq '.profile | {gpu, wall, submit}' login.json
i=$(jq '.profile.gpu.slowest_index // .profile.wall.slowest_index' login.json)
halmasuit studio capture peak.png --phase login --frames 360 --frame "$i" \
    --heads 2 --size 2560x1440 --hz 120
```

`seek` reports values and clock without opening EGL. Commands are stateless.
Use the same draft, phase, progress, layout, clock and frame count to replay
a sample. Capture writes one PNG with the heads arranged horizontally.
Compare reports the number of changed pixels, the largest channel difference
and the sum of absolute RGBA differences. Images must have equal dimensions.

```sh
halmasuit studio seek desktop --progress 0.42
halmasuit studio capture before.png --phase desktop --progress 0.42
halmasuit studio set frontSunCount 8 --draft alternate.json
halmasuit studio capture after.png --draft alternate.json --phase desktop --progress 0.42
halmasuit studio compare before.png after.png
halmasuit studio sweep frontSunCount 0..10 --phase login --frames 120 > suns.json
jq '.sweep[] | [.value, .gpu.p50_ns, .gpu.p99_ns]' suns.json
```

Sweep replaces one numeric setting at every sampled instant in memory. Values
increase from the lower bound by the control increment or `--step` until the
upper bound, with up to 101 points. Each value gets the same clock sequence
and its own warmup. Use repeated runs and watch for power or thermal drift.

### Time and phase

- Default is a settled Desktop scene at 1280×720, one head, 120 Hz, eight
  warmup draws and 120 measured frames. Size is per head. The default clock
  advances by one refresh interval per frame. Use `--ms 9500` to hold it.
- `--progress 0.42` pins the incoming transition at 42%. `--progress auto`
  covers the whole turn at interval midpoints. `--phase login` selects
  Desktop with automatic progress for profiling, or its midpoint for a
  single capture or seek. `--frame` is zero-based.
- Each clip starts from the previous cue's settled targets. Stage takes
  three seconds per turn, or 1.5 seconds at shutdown. Explicit targets use
  their delay, duration and easing. The clip ends when the last ramp ends.
  Incoming values with no ramp take effect immediately. Colors interpolate
  channel by channel. Fractional counts fade the last light. The shader clock
  starts at the web storyboard cue and uses the sampled scene's current rates.
  This isolated replay does not simulate a running login or interrupted events.

### What is timed

Each sample covers a forced redraw across all heads, including Hexrain's shared
passes and final composition. Shader compilation, draft resolution, PNG readback
and the UI are outside the timer. Samples serialize GPU completion. These are
offscreen costs, without a display deadline, Niri, or compositor scheduling.

- `submit` measures host time issuing draw work, including any driver stalls.
- `wall` includes waiting for the GPU to finish. The two measurements overlap.
- `gpu` uses the GL elapsed query when hardware and the timer are available.
  Disjoint or invalid results are excluded. Missing readings are null.
- Each series gives the valid count, nearest-rank p50/p95/p99, maximum,
  original index of the slowest sample and count above one refresh interval.
  Times are nanoseconds. Over-budget counts do not measure dropped frames.
  `--samples` includes individual timings, progress, clock and stage.

The development-only batch benchmark remains useful for sustained throughput.
It synchronizes once per batch and has different measurement overhead.

## Export a static target

The Rust-only `scene` command exports the selected Hexrain values for the
native renderer. It leaves out transition timing and the separate stage
track. For example, from the repository root in a Nix development shell,
with a saved draft and a working EGL setup, run

```sh
cargo build --locked -p halmasuit --bin halmasuit --features backdrop,preview
bundle=$(mktemp -d)
cp "$(nix build --no-link --print-out-paths .#hexrain-native)"/*.frag "$bundle/"
tool=target/debug/halmasuit
"$tool" studio scene --phase desktop > "$bundle/scene.json"
stage=$("$tool" studio resolve --phase desktop | jq -r .stage)
export LD_LIBRARY_PATH="$(pkg-config --variable=libdir egl)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
"$tool" --preview --wallpaper "$bundle" desktop.png 1920x1080 1 11000 "$stage"
```

See the [offline preview notes](../hexrain/README.md#offline-preview) for
hardware selection. Studio drafts do not configure the system compositor.

The files here are the web prototype's inspector component. The host supplies
the Studio theme, backdrop button, current cue and pause callback. Run
`node --test design/studio/controls.test.mjs` to test the console and draft model.
