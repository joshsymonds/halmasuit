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

## Try a journey

**Simulator** opens on Main at 8.500 s. Choose **Simulate failure** and
then **Sign in**. The retry stays on the same prompt. The first action
creates Fork 1 and keeps Main's original future. **Lock** replaces the
desktop windows with a lock prompt. **Unlock** resumes the same session.
Sign out to reach Greeter.

Only LUKS, Greeter, Desktop and Lock show simulated chrome. Boot, Unlock
and Shutdown show the backdrop alone. **Hide chrome** hides the prompts
and windows throughout the journey. Prompts cannot accept text. These
overlays never enter backdrop captures, timing or export.

**Timeline** expands or collapses in either view. Drag the ruler, select
a retry marker, or enter seconds or mm:ss.mmm in the clock. Hatching
marks transitions. **Events** lets you select a visit or change its
time in milliseconds, including fractions such as `14000.75`. Committing
the displayed time leaves the visit unchanged. Events can coincide and
keep their recorded order.
Undo and redo include recordings and timing edits. Save in **Config** to
keep all paths and their shared visual settings. Reopen a draft to resume
at its stored editing position. A legacy draft keeps its original seven
cues, start times, shader defaults and overrides. Its first journey edit
stores the imported prefix separately from newly recorded visits.
The imported cues retain their per-phase chrome settings and simulated
failures. For the original draggable cue bars and side panel, choose
**Seven-cue layout** in the preview inspector before recording a journey.

**Lifecycle** edits the visuals. Select a card for its backdrop or
an arrow for its incoming transition. The inspector renders the selected
state live or loops the edge with the current duration and easing. Choose
**+ Import image or video** on a card and enter the local asset path to
assign it directly. The map thumbnails are illustrative. The live preview
uses the actual sources. Auditioning a selection leaves the scenario clock,
undo history and CLI readbacks alone. Scrub to see the journey again.
Fullscreen shows the Simulator. Hiding the inspector stops its audition.
If a media file fails to load, correct the source or reload it to retry.

Sign in and Resume share one runtime Desktop binding. In a new recording,
Resume inherits each Desktop control unless Unlock overrides it. Imported
Unlock cues keep their own defaults. An explicit Unlock override applies
to both. Changing just the duration preserves the target, delay and easing.
An authored LUKS stage ramp can be edited or reset at the Prompt arrow.
Studio flags unsupported bindings in the export diagnostics.

Use **Scenario** on the right, or its button in a small window, to build
a path from Boot, skip the disk prompt or simulate retries, and edit
event times. **Play in Simulator** watches the path from the playhead,
starting over at the end. Switching tabs keeps the current time. The
simulation indicator shows the active visit independently of the selected
card. Use **New** for another recording. A simulator action records at
the playhead and advances by the incoming turn and a one-second hold.

Use arrow keys to step frames. Space toggles playback. J/K/L reverse,
pause and play. F toggles fullscreen and Escape returns. Slash focuses
the console. A hold keeps the previous source. Open the preview inspector
for controls, performance, profiles and comparisons. The offline CLI's
isolated turn benchmarks and 12.5 s backdrop preview remain independent.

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
halmasuit-studio attach "$T" scenario Main
halmasuit-studio attach "$T" seek 8.5
halmasuit-studio attach "$T" record retry
halmasuit-studio attach "$T" record login
halmasuit-studio attach "$T" toggle-chrome false
halmasuit-studio attach "$T" seek 13.5
halmasuit-studio attach "$T" set frontSunCount 6 --phase lock --duration-ms 800
halmasuit-studio attach "$T" viewport "$PWD/before.png"
halmasuit-studio attach "$T" capture "$PWD/exact.png"
halmasuit-studio attach "$T" watch
```

Status includes `scenario`, `scenarios`, `events`, `event_index`,
`state`, `prompt`, `actions`, `session`, `failures` and `end_ms`.
Use only an advertised action. To script exact recordings supply
`--ms` in milliseconds, including fractional values. This leaves the
playhead at the event. Recording before a later event forks the path.
The last event at a given time determines the available actions.
For example, try the following with a fresh scenario name.

```sh
halmasuit-studio attach "$T" new-scenario Short
halmasuit-studio attach "$T" record show_greeter --ms 3000
halmasuit-studio attach "$T" record retry --ms 6000
halmasuit-studio attach "$T" record login --ms 7000
halmasuit-studio attach "$T" record lock --ms 81000
halmasuit-studio attach "$T" record unlock --ms 81600
halmasuit-studio attach "$T" retime-event 5 81750
halmasuit-studio attach "$T" turn lock 900
halmasuit-studio attach "$T" restart
```

Use `turn lock native` to clear the stage override. The event index
is zero-based with Boot fixed at zero. `seek` takes seconds or a cue
name and jumps to the first visit for a named cue. JSON uses milliseconds
and operation names `new_scenario`, `retime_event` and `toggle_chrome`.
The previous `retime PHASE MS` and per-phase `chrome` commands remain
available for seven-cue drafts.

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
only that output in memory. A virtual pointer on this private display
selects the Sign in arrow. Each sampled inspector frame must also show
the selected arrow. The preview must leave a held endpoint, return to it
and leave again. Main stays paused at 8.5 s with identical viewport bytes,
draft, revision and sample time. Play in Simulator must then start playback.

The test opens a legacy draft and waits for paused Boot at 1.5 s and Desktop
at 8.5 s. At each cue the inspector and preview must both show varied
colors, and consecutive preview samples must match. At least 25% of the
sampled preview pixels must change by 16 or more in an RGB channel between
cues. Changes in the inspector or timeline cannot satisfy that check.
