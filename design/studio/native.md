# Native Halmasuit Studio

Studio is a Wayland client for editing trusted local backdrops. Boot, LUKS,
login and lock are storyboard events in this window. Nothing talks to PAM,
the seat or a running Halmasuit service. Export writes a new directory.

## Run

```sh
nix run .#halmasuit-studio
nix shell .#halmasuit-studio
halmasuit-studio open
halmasuit-studio open ./draft.json
halmasuit-studio open ./main.glsl
```

Each open creates a separate editor. Installing the Studio package exports
only `halmasuit-studio` and the Halmasuit Studio desktop launcher. The
separate creator package still exposes `halmasuit studio open` and
`halmasuit backdrop preview`. Leave the system's `halmasuit` command in
its own package. To opt in using an existing flake input, add this to a
Home Manager module receiving inputs and pkgs.

```nix
{ inputs, pkgs, ... }: {
  home.packages = [
    inputs.halmasuit.packages.${pkgs.stdenv.hostPlatform.system}.halmasuit-studio
  ];
}
```

Click a phase bar to jump to its start. Scrub the ruler or drag across
the bars to seek. The default boundaries are Boot at 0 s, LUKS at 3 s,
Greeter at 5 s, Desktop at 8 s, Lock at 13 s, Unlock at 16 s and
Shutdown at 19.5 s. Colored strips show scheduled transitions, including
Hexrain turns. Dark gaps are holds. The shader can still animate during
a hold. Drag a divider to move it in 100 ms steps, keeping at least
one second per phase. Double-click it to restore its default time
within those limits. The draft stores these simulated timings. Actual
boot and login advance on system events.

Choose **Add chrome** in Backdrop to preview the current phase with
a mock prompt, desktop windows or a progress indicator. **Simulate
failure** on LUKS, Greeter or Lock plays a retry at the red midpoint
marker. Click again to clear it. These overlays accept no input and
never receive real authentication results. They are saved with the draft
and excluded from backdrop captures, profiling and runtime exports.

Use arrow keys to step frames. Space toggles
playback, J/K/L reverse, pause and play. F toggles fullscreen and Escape
returns. Slash focuses the console. Seek accepts seconds or a cue name.
The 24 s storyboard is independent of the 12.5 s backdrop preview and
the offline CLI's isolated turn benchmarks. A hold keeps the previous
source. **Preview** auditions the current cue. Choose layout, profiles
and comparisons via the Performance link.

In Config import a local PNG, video or GLSL file. Use the inspector for
typed base settings and phase targets. Apply Source text to the shared
draft before measuring or saving. A failed build keeps the previous
rendered frame. The edited revision and the rendered revision can differ.
Save a draft as JSON to preserve unsaved shader edits and media references.
Direct edits and atomic replacements of the active local shader trigger
reload. Consecutive automatic reloads of one shader share an undo step.
Undo restores the source and controls from before the first reload. Redo
restores the last successful version. An explicit edit, manual reload,
asset switch, undo, redo or successful save starts a new group.
If the project itself changed
on disk, use a fresh path or explicitly discard and reopen. Studio’s GUI
and offline commands coordinate saves with an advisory directory lock.
External editors can ignore it. Reserve .glsl paths for shader source.
Save As keeps pending text in the editor. If its source changed, compare
the latest version before explicitly overwriting or discarding the edit.

See the [control manifest example](custom.md), [video timing](video.md),
[measurement notes](timing.md), [backend mapping](export.md) and
[portable layout reference](native-layout.md).

## Attach

List returns a JSON array. Use the window's displayed ID even when there
is only one. Attached commands never use a default file or window.
Use absolute paths for files on the editor's host. Example commands
below use a shell variable T set to the desired ID.

```sh
halmasuit-studio list
halmasuit-studio attach "$T" status
halmasuit-studio attach "$T" pause
halmasuit-studio attach "$T" layout --heads 2 --width 640 --height 360 --hz 120
halmasuit-studio attach "$T" retime greeter 6000
halmasuit-studio attach "$T" chrome greeter failure
halmasuit-studio attach "$T" chrome desktop on
halmasuit-studio attach "$T" seek 13.5
halmasuit-studio attach "$T" set frontSunCount 6 --phase lock --duration-ms 800
halmasuit-studio attach "$T" viewport "$PWD/before.png"
halmasuit-studio attach "$T" capture "$PWD/exact.png"
halmasuit-studio attach "$T" watch
```

Watch runs until interrupted or disconnected. A slow consumer can receive
a gap with the dropped count. Use status for a fresh snapshot. Commands
use a private Unix socket below XDG_RUNTIME_DIR. A queued edit can finish
after the caller disconnects. Recheck state before retrying. The protocol
accepts a JSON command object or console arguments. For optimistic edits
include the last revision as an integer in JSON or pass `--revision N`.
The console accepts the same JSON object, including spaces in strings.
For text commands, quote paths such as `import image "/tmp/Blue Sky.png"`.
Studio splits arguments locally and does not run shell commands.
Crossing a cue during playback advances the revision. The console checks
the same revision as an attached edit. Commands received after close has
been accepted are rejected.

Times in JSON are milliseconds. For example the command
`'{"op":"seek","ms":13500}'` pauses mid-turn.

The editor’s `active` and `values` describe the selected target.
`rendered_source` identifies the last completed frame’s contributors
(a single ID or an ordered list for a blend). `sampled` gives their
actual shader values by ID at `rendered_ms`. A frame event carries
both that time and the current clock in `ms`, even during decode retries.
A reply exceeding the 1 MiB message limit sets `compact` and omits the
draft and source text first. It retains the revision and frame identity.

Viewport reads the live scene once, excluding UI. Capture, profile, sweep
and compare run asynchronously. Wait for busy to clear and check job.error
before reading results. The scene clock suspends for capture and profiling.
Comparing saved images or exporting a draft leaves playback active.
Closing waits for an accepted viewport write to finish. Keep draining the
reader when writing to a pipe.
The editor remains editable. Use cancel between samples. A replay loads
the measured draft into undo history and seeks the selected frame.
Opening another document clears the replay and discards late results. Check
rendered_revision, rendered_ms and diagnostic before comparing pixels.
Use `--phase desktop` on a sweep to change the Desktop target while
preserving its timing. Omitting the phase sweeps the base value. Studio
prepares private copies of linked files in the background before preview
or offline use. Preview, capture, export and measurement share those bytes.
Use Reload to pick up external edits, including changes at the same path
with identical timestamps. The last measured run retains its own references
for replay. Budget temporary storage for these clips and images.

While files are being prepared, status reports `job.preparing` on a busy
job. Attached capture, profile and sweep commands wait through preparation
before returning their start reply. Export waits for the final result.
You can still inspect status or cancel from another client.

```sh
halmasuit-studio attach "$T" sweep frontSunCount 4..8 --step 2 --frames 30 --warmup 4
halmasuit-studio attach "$T" status | jq '.job.points'
halmasuit-studio attach "$T" replay --point 1 --index 0
halmasuit-studio attach "$T" undo
```

## Development and verification

Build the creator with `nix develop --command cargo build -p halmasuit --features backdrop --bin halmasuit`.
For an unpackaged run set HALMASUIT_STUDIO_HEXRAIN and
HALMASUIT_STUDIO_HEXRAIN_SCALED to the outputs of `nix build --no-link
--print-out-paths .#hexrain-native` and the analogous `.#hexrain`.
Set HALMASUIT_STUDIO_BACKDROPS to the checkout's backdrops directory.
Use HALMASUIT_PREVIEW_RENDER_NODE to select the offscreen device when
needed. The installed launcher selects Inter and DejaVu Sans Mono.
HALMASUIT_STUDIO_FONT and HALMASUIT_STUDIO_MONO override the font files.
Cargo builds use fc-match as a fallback. Offline commands need no fonts.

```sh
bin=$(nix build --print-out-paths --no-link .#halmasuit-studio)/bin/halmasuit-studio
tests/studio/run "$bin" --phase-b
tests/studio/run "$bin" --software
```

The harness creates private Wayland windows and temporary media.
Use --phase-b to reuse the VM suite’s H.264 clip and fallback PNG. Read
the actual renderer and timer validity before interpreting timings.
Headless VM screenshots do not establish GPU rendering or hardware time.

### Native window presentation

With `bin` set as above, use Python 3.10+ (standard library only), `grim`
on PATH and the unwrapped Sway executable. The test needs GLES access to
`/dev/dri/renderD128`.

```sh
python3 -B tests/studio/presentation.py "$bin" /path/to/sway-unwrapped/bin/sway
```

The test starts a private 1252 × 1432 headless Sway output and captures
only that output in memory. It waits for paused Boot at 1.5 s and Desktop
at 8.5 s. At each cue the inspector and preview must both show varied
colors, and consecutive preview samples must match. At least 25% of the
sampled preview pixels must change by 16 or more in an RGB channel between
cues. Changes in the inspector or timeline cannot satisfy that check.
