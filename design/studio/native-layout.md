# Native Studio visual reference

Use the [three view reference](lifecycle/README.md) for the native workspace.
The running app opens on the simulated Greeter at 8.500 s with Simulator
and Lifecycle tabs above the canvas. In Simulator, action and event panels
share a column or sit below the preview in a tall tile. In a small window
choose Actions. The Timeline and command console span the window below
both workspaces.

Lifecycle adds a live state or looping edge preview to the selected
inspector. The Scenario panel sits to its right on wide screens. Use
Scenario on smaller screens and Close to return from the inspector.
A teal dot identifies the current simulation state. Gold marks the
selection. Play in Simulator switches to the main canvas at the same time.
See the [native walkthrough](native.md) for controls and recording.

Use near-black #090c13 around dark slate #121720 cards, ivory #fcf5e9
body text, gold #f4c686 for primary actions and the playhead and teal
#74d9cc for secondary telemetry. Use proportional labels and monospaced
time, commands and code. Keep the console across the entire bottom edge.
The inspector and Scenario panel scroll independently. The ruler bands
follow the selected recording. The timeline clock accepts seconds or
mm:ss.mmm. Check that a short window retains access to both tabs, the
transport, the global chrome toggle and the action panel.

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
