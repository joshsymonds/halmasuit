# Fullscreen refresh and frame delivery

The continuity profile enables `services.halmasuit.rendering.fullscreenVrr`.
On an eligible output the foreground Niri desktop requests adaptive sync
by reporting a **visible** fullscreen window. A pending request during the
animation is insufficient. Moving the window changes only the affected
heads. Ordinary desktop, lock, greeter and shutdown use fixed refresh.
This is a host policy for all fullscreen windows, independent of wallpaper,
Niri monitor identity and application rules. Set the option to `false` for
a fixed-refresh comparison.

The renderer checks Smithay's connector support and tests the change before
drawing. Software copy outputs, unsupported connectors and transitions
requiring a modeset stay fixed. On a matching flip the renderer reads
`VRR_ENABLED` from that CRTC. The read-only `halmasuit_refresh_v1` observer
is attached to a desktop root. Only the selected root gets live updates.
Hosted Niri uses them for its frame clock, IPC and presentation feedback.
The connector's advertised capability alone cannot confirm VRR is running.

## Verify a real transition

From another terminal or via SSH during a fullscreen game, check the
renderer journal. Each changed head should report a request followed by
a flip with the corresponding enabled state. Check again on return to
the desktop. An unsupported VM can show a request without a VRR flip.

```sh
journalctl -b -u halmasuit -o cat | grep 'fullscreen VRR'
niri msg --json outputs | jq '.[] | {name, vrr_supported, vrr_enabled}'
```

Run the Niri command in the graphical session, or supply its NIRI_SOCKET
from that login. The kernel reports the property accepted by the driver.
Panel behavior still requires a physical check.

## Capture a comparison

From a terminal **inside the session you are measuring**, run the packaged
probe on the same monitor in each boot. Use the same Halmasuit checkout
for both captures, including on the standalone Niri boot. The first
capture already produces a self-contained HTML report. The second adds a
comparison. Either order works. Pick a fresh directory for each pair.

```sh
nix run .#frame-report -- capture hosted DP-3 ~/frame-pair
# In standalone Niri
nix run .#frame-report -- capture native DP-3 ~/frame-pair
xdg-open ~/frame-pair/index.html
```

The probe opens a fullscreen window and changes a 64 × 64 patch on each
submission. The first second’s worth of frames at the nominal rate (120
at 120 Hz) is a fixed startup window for the fullscreen animation and
VRR transition. Expand the startup chart to inspect these frames. All
remain in the raw trace. The next 600 submissions count toward the
comparison. The probe waits for both the frame callback and presentation
result before submitting again. Use `--frames 1200` for a longer run.
Keep overlays, other monitor activity, drivers, power state and display
settings comparable. Repeat the pair to estimate normal run-to-run variation.

Raw records and metadata remain in the directory. The report checks the
connector, dimensions, refresh, frame count, probe and running Niri versions.
Version 1 presentation feedback reports zero refresh for variable or
unknown intervals. A mixed transition can make two captures incomparable.
The report withholds deltas if refresh policies differ or change during
measurement. To regenerate it, run
`nix run .#frame-report -- report ~/frame-pair`.

## What can we claim?

* **Delivery.** Each submitted frame gets its own feedback. Count discarded
  submissions even when the display kept refreshing. For the hosted path,
  the two-head handover VM matches the client timestamps, refresh values,
  sequence numbers and timing flags against the outer Wayland events.
* **Cadence.** One presentation per consecutive refresh requires zero
  discards, hardware timestamps and completion, synchronized presentation
  and a display counter that advances by exactly one each time. Extra
  refreshes between frames can reflect the client or scheduler as well
  as composition. Missing counters leave this result unverified.
* **Latency.** A frame can be late even if every frame arrives in order.
  Compare the elapsed time from the client's commit to the presentation
  timestamp, including the median, 99th percentile and the proportion
  within one nominal period. At 120 Hz that period is 8.33 ms. A fixed
  extra refresh would be visible in this measurement. With VRR, a nominal
  period is a reference, not a deadline. Report the measured differences
  and workload rather than claiming zero latency.

This probe does not measure input sampling, game rendering, the monitor's
pixel response or uncapped game throughput. Use a repeatable game replay
for throughput and a physical input-to-light measurement for total latency.

For a software exercise, run `just pacing /tmp/pacing` on an idle host
then `nix run .#frame-report -- report /tmp/pacing`. The HTML identifies
these paired guests explicitly. Virtio's counter can be zero and its
events can run faster than the configured refresh. These numbers are
useful for regression testing the feedback path only.
