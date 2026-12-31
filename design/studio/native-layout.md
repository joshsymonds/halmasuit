# Native Studio visual reference

Use this sketch at 1280 × 800 logical points. The example is paused at
8.500 s. Values are illustrative. The live canvas consists of the host's
GPU textures, one per head in output order, centered with equal scale and
the configured aspect ratio. Preserve the whole image, including the edges.

```text
 Halmasuit  Studio *     Undo  Redo  Inspector   Console /   Source   Open shader   Config
 ─────────────────────────────────────────────────────────────────────────────────────────
 ┌──────────────────────────────────────────────────────────────┐  Performance     ☑ Live
 │ [hexrain ▾]                                   [Fullscreen F] │  Renderer
 │                                                              │  2 heads · 1600 × 900 · 120 Hz
 │                                                              │  GPU async    CPU submit
 │                                                              │    — ms          — ms
 │  ┌────────────────────────────┬────────────────────────────┐  │  ▂▃▄▄▄▂▂▂▅▃▂  GPU elapsed
 │  │                            │                            │  │  Cadence — ms
 │  │           Head 1           │           Head 2           │  │  GPU load + source or reason
 │  │                            │                            │  │  Profiles, sweeps & comparisons →
 │  └────────────────────────────┴────────────────────────────┘  │
 │                                                              │  Backdrop     [Desktop ▾]
 │                                                              │  [shader ▾]   [hexrain ▾]  +
 │                                                              │  [auto ▾]     [800 ms]
 │                                                              │  ☑ Native turns
 │                                                              │  Preview      Apply to all
 └──────────────────────────────────────────────────────────────┘
 |< Reverse Play >| −1f +1f  00:08.500 / 00:24.000  Loop  1×       Shader parameters
 0s      3s      6s     │ 9s      12s     15s     18s     21s      [Search names, groups or keys]
 [ Boot ][LUKS][Greeter]│ Desktop  ][ Lock ][Unlock ][ Shutdown ]   Base  Boot  LUKS  Greeter …
 Boot    LUKS   Greeter   Desktop    Lock    Unlock    Shutdown     Front suns
 ─────────────────────────────────────────────────────────────────────────────────────────
 >_  seek 8.5                                                                        Run
 target   draft revision   •   frame   rendered revision   rendered source    feedback
```

Use near-black #090c13 around dark slate #121720 cards, ivory #fcf5e9
body text, gold #f4c686 for primary actions and the playhead and teal
#74d9cc for secondary telemetry. Use proportional labels and monospaced
time, commands and code. Keep the console across the entire bottom edge.
The inspector scrolls independently. In tall windows, the full-width preview
and timeline sit above two side-by-side cards. Below 850 points, Inspector
opens a floating window. The artwork directory contains the original vectors
and the commands for regenerating their runtime textures. The ruler bands are proportional to cue lengths.
The row beneath them jumps to cue starts, including Unlock at 16 s
and Shutdown at 19.5 s.

Space toggles playback. J, K and L request reverse, pause and forward.
Left and right step one frame. Slash focuses the console. Use F or F11
for fullscreen and Escape to return. Text fields take priority. The
host must apply viewport commands and report fullscreen state to egui.

Source edits stay local until **Apply source**. Compare the draft and
rendered revisions when diagnostics appear. Config accepts paths for
import, open, save and export. Review compatibility messages before
exporting. The performance link opens layout, offscreen benchmarks,
peak replay and PNG comparison. Missing readings use a dash. The chart
tracks recent live GPU samples, with gaps for unavailable measurements.

For a visual check, resize from 1280 × 800 to 1920 × 1080, then below
850 points. Check the console, phase picker and Source with keyboard focus,
two outputs, long diagnostics and monitoring disabled. Repeat at 2× scale.
