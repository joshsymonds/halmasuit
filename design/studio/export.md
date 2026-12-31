# Export a Studio wallpaper for NixOS

Save the editable project separately. Choose Studio's export for the current
Halmasuit backend and give it a **new directory** under an existing parent.
No running compositor or local daemon installation is needed. Export never
changes a system configuration, activates a generation or starts a service.

Export runs on a snapshot. The attached export command waits for the result
while the editor keeps accepting changes. Check the report’s `revision` to
identify the exported source. Cancel interrupts media copies between chunks.
Before staging any file, Studio prepares private copies of all selected
media, including video fallbacks. It reuses the bytes held by the preview.
If the original path, inode or change time no longer matches, reload the
media before exporting. An in-place edit that leaves those fields unchanged
cannot alter a prepared copy. Studio publishes the directory only after
validating and staging all files.

Review the returned `module`, `configuration` and `initrdAssets` before
sharing the directory. `default.nix` sets only
`services.halmasuit.wallpaper`. It reads the portable `wallpaper.json` and
resolves its relative paths. A NixOS configuration already importing the
matching Halmasuit module can import the directory alongside it.

```nix
{
  imports = [ ./studio-wallpaper ];
}
```

Remove any competing wallpaper definition first. Keep all the exported files
together and track them if using a Git flake. The system module generates the
runtime JSON with absolute store paths. It includes that JSON, the selected
source and any video cue clips, decoder and fallback in an initrd deployment.
**Assume every selected asset is public**, including shader comments and media
metadata. Inspect the actual selected media before exporting a project.
Studio generates fixed filenames, writes GLSL as a file and reads settings as
JSON. Names containing quotes or `${...}` cannot become Nix expressions.
Unused assets, project paths and draft history stay outside the export.
Keep unrelated files out of the Hexrain directory since Nix imports the bundle
as a directory.

## What maps to this backend

| Studio cue | Backend event |
| --- | --- |
| Boot | `halmasuit.visual.boot` |
| LUKS | `halmasuit.luks.prompt` |
| Greeter | `halmasuit.visual.greeter` |
| Desktop and Unlock | `halmasuit.visual.desktop` |
| Lock | `halmasuit.visual.locked` |
| Shutdown | `halmasuit.visual.shutdown` |

Scenarios, retry markers, local audition clocks and chrome stay in Studio.
The Greeter binding is shared across boot, disk unlock and sign out.
Desktop entry and resume use separate visual rows in the editor. Native
resume inherits each unedited Desktop control. An explicit Unlock override
must agree with Desktop to export. Both incoming Shutdown arrows edit the
same destination. The native Hexrain close takes 1800 ms. Setting a stage
ramp replaces the close. Check the inspector diagnostics before export.

These are [live events](../wallpaper-events.md). The storyboard clock does
not schedule login, disk unlock, locking or shutdown. Desktop and Unlock must
agree on targets **and timing**, including whether to start a new clip or
use the native stage turn. Lock can have a different target, duration and
delay. Only linear ramps export. A delay lets the previous ramp continue.
A newer target replaces the pending one.

* Use one shader or one PNG throughout, or a video timeline. Use auto or cut
  without an extra compositing effect. The backend has no timed source
  crossfade, wipe or dip. Mixed kinds, different shader or image sources,
  solid and gradient rows stay in the project. A hold inherits its previous
  source. Boot has no previous source to inherit. A diagnostic leaves
  the draft intact. Make a separate exportable copy to preserve both choices.
* Hanami and Horizon include the edited shader and the preset event tracks.
  A plain custom shader needs no manifest. The exporter takes the current
  in-memory text. Preview trusted source before use. Export compiles the selected GLSL
  on the preview device and checks bindings and settings. A failed build
  leaves the destination absent. Studio decodes the staged wallpaper image
  or video fallback before publishing and preserves its original bytes.
  Video clips are copied without decoding.
* Hexrain includes the five compiled passes and the edited base scene.
  Only `stage` supports event targets. Other controls must be base edits.
  Omitted stage targets keep the native distance-dependent turns.
  In a new journey the optional disk prompt leaves Boot running unless
  explicitly targeted. In legacy drafts without a LUKS target, an edited
  Boot turn must reach stage 1 by the
  storyboard’s LUKS cue. A delayed turn to 1 can extend past that cue if
  the native turn has already reached 1 when the delay expires.
  `nativeTurns` defaults to true and selects the full-resolution bundle.
  False selects the scaled bundle. Edits to compiled passes must match that
  choice. Verify the report and compare an intermediate turn in Studio.
* Video assets use `loop` (default true) and can name one common PNG asset
  ID in `fallback`. A clip change sends a switch at the cue, starting from
  the beginning. Consecutive uses of the same asset continue playing.
  An explicit Greeter cue restores its clip after logout. Studio exports
  that cue with `continue_if_current = true` so the first Greeter keeps
  the Boot or LUKS clip running if its source and loop setting match.
  A hold leaves the current clip running.
  A non-looping clip holds its last frame. The fallback is for decoder
  failure. There is no guarantee that a new frame is ready at the cue.

## Example custom track

Declare `uniform float uGlow;` in a shader that reads it. A controls manifest
can bind `glow` to `uniform.uGlow`. GLSL uniforms of one type can share
a comma-separated declaration. Static integer and color controls bind to `int` and `vec3`
respectively. Only float controls can have phase targets. An empty
`phaseDefaults` map supplies no targets and leaves unedited controls static.

```json
{
  "id": "lamp",
  "version": 1,
  "transition": {
    "default": { "duration_ms": 800, "delay_ms": 0, "easing": "linear" },
    "max_ms": 60000,
    "easings": ["linear", "smoothstep"]
  },
  "controls": {
    "glow": {
      "type": "float", "binding": "uniform.uGlow", "label": "Glow",
      "group": "Light", "description": "Lamp brightness", "unit": "ratio",
      "default": 0.5, "min": 0, "max": 1, "step": 0.01, "animatable": true
    }
  }
}
```

Set Lock to 0 over 900 ms after 15 ms. Set **both** Desktop and Unlock
to 1 over 432 ms after 32 ms, all linear. Check
`uniforms.uGlow.targets` in the exported JSON for the two different ramps.
Unedited cues return immediately to the inherited value. Missing or
conflicting settings are diagnosed before creating the output directory.

## Verify from a source checkout

Packaged Studio supplies the bundled shaders. To select them explicitly
for a development build, run these commands from the checkout before
launching Studio. Alternatively build the bundles with output links
`result-native` and `result-scaled` in the checkout.

```sh
export HALMASUIT_STUDIO_BACKDROPS="$PWD/backdrops"
export HALMASUIT_STUDIO_HEXRAIN="$(nix build --no-link --print-out-paths .#hexrain-native)"
export HALMASUIT_STUDIO_HEXRAIN_SCALED="$(nix build --no-link --print-out-paths .#hexrain)"
```

On x86_64 Linux, evaluate a trusted export against this checkout's pinned
production module. The test realizes the generated wallpaper JSON, compares
all serialized fields including event targets and clip paths, and checks
that the config and assets appear in the initrd store paths. It does not
build or switch a system. Repeat with each export directory.

```sh
export STUDIO_EXPORT="$(realpath ./studio-wallpaper)"
nix eval --impure --json --expr '
  import ./tests/studio-export.nix {
    hs = builtins.getFlake (toString ./.);
    dir = builtins.getEnv "STUDIO_EXPORT";
  }'
```
