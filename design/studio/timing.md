# Studio live measurements

Keep one `Metrics` per GLES context for its lifetime. When monitoring is
enabled, call `begin(renderer, frame)` immediately before the live scene
draw across all heads and `end(renderer)` immediately afterward, even on
failure. Use monotonically increasing draw attempt IDs, including attempts
while monitoring is off. Disable both calls together and hide the previous
snapshot when off. A paused scene can leave the last query outstanding until
another monitored draw. Context teardown releases the last query.

Join status with layout, target Hz, draw outcome and rendered revision using
the appropriate frame ID. A failed attempt can consume time. Never associate
its draft with retained pixels. Keep recorded values and synchronized
offscreen profiles separate from these live measurements.

| Field | Interpretation |
| --- | --- |
| `renderer` | GLES renderer string from the draw context |
| `frame`, `submit_ns` | Current draw attempt and monotonic CPU elapsed time bracketing submission, including any driver stalls |
| `cadence_ns` | Interval between consecutive monitored draw starts, null at startup and after skipped IDs. Actual presentation requires separate presentation feedback |
| `swap_ns` | Interval between Wayland EGL window buffer swaps, including editor redraws. This measures client presentation cadence, not physical scanout |
| `gpu_frame`, `gpu_ns` | Earlier attempt and its asynchronous elapsed query, both null when unavailable. Always display the originating ID |
| `load_pct`, `load_source` | Independent whole-device busy percentage and sysfs path for the EGL render node. Includes other processes |
| `gpu_reason`, `load_reason` | Why the corresponding reading is null |

Only one elapsed query may be outstanding. Poll availability once at the
next monitored draw. If pending, skip timing that draw on the GPU. Read
the 64-bit result only after readiness. Check disjoint state around each
interval and reject zero, implausibly long or possibly wrapped durations.
A narrow counter can therefore lose samples on slow frames or after pauses.
Reserve the elapsed target and disjoint flag for this monitor. GL failures
disable timing for the context. The monitor performs no finish, fence wait
or pixel download. Software and unidentified EGL devices get CPU timing only.

Load requires a readable `/sys/class/drm/<render node>/device/gpu_busy_percent`.
A worker handles reads requested at most twice per second through bounded
channels. The draw thread only tries to enqueue and collect samples. Values
expire two seconds after request. Unsupported drivers, permission errors
and invalid readings leave load unavailable. No first-card fallback,
privileged service or frame-budget estimate is used.

## Monitoring overhead

A temporary all-local harness used the backdrop debug build in the Nix
development shell, surfaceless EGL and llvmpipe (LLVM 21.1.8, 256 bits).
It ran tests serially with software rendering forced. After 50 warmup
draws, each block replayed 300 Aurora draws on one 320 × 180 offscreen
target from 2500 ms in 16 ms steps. The external monotonic timer included
both monitoring calls when enabled, target binding and damage-tracked
drawing. Every draw produced damage. No readback or status serialization
was included.

| Block | Monitoring | Median submission including instrumentation |
| --- | --- | --- |
| 1 | off | 503,568 ns |
| 2 | on | 497,106 ns |
| 3 | on | 416,615 ns |
| 4 | off | 433,185 ns |

Block variation obscures any small effect. In a separate empty loop with
a black-box renderer reference, one million iterations per block averaged
6, 141, 8 and 127 ns per iteration (off, on, off, on). Both GPU and load
were null with a software renderer reason. This measures the fallback
path only. Repeat with the integrated scene on hardware to quantify driver
query and load sampling costs. Check the delayed IDs and reported device
against that renderer before interpreting results.

## Retrospective installed playback comparison

The installed CLI harness ran Hexrain at 320 × 180, one head, target
60 Hz, seeking to 8.2 s before each block. Each block used a 300 ms
lead-in and one second of playback with a status read at each end.
The table gives the mean elapsed wall time per observed frame for
two blocks per setting in off, on, on, off order.

| Renderer and private display | Off | On |
| --- | ---: | ---: |
| AMD radeonsi, headless GLES Sway | 16.086 ms | 16.084 ms |
| llvmpipe, headless Weston | 16.684 ms | 16.682 ms |

The differences are below the resolution of this comparison. Window
pacing and CLI round trips can hide overhead. This does not establish
a GPU cost or a bound at higher refresh rates. On AMD, attempt 371
reported 93,466 ns of CPU submission and a delayed 683,480 ns GPU
interval for attempt 370. Device load came from gpu_busy_percent.
On llvmpipe both GPU elapsed and device load were unavailable.
Repeat with tests/studio/run on the device of interest.
