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
run `nix shell .#halmasuit-backdrop`. The web console accepts the same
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

## Render a static target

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
