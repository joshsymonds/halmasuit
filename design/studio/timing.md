# Studio live measurements

Keep one `Metrics` per GLES context for its lifetime. When monitoring is
enabled, call `begin(renderer, frame)` immediately before the live scene
draw across all heads and `end(renderer, revision, success)` immediately afterward, even on
failure. Use monotonically increasing draw attempt IDs, including attempts
while monitoring is off. Disable both calls together and hide the previous
snapshot when off. A paused scene can leave the last query outstanding until
another monitored draw. Context teardown releases the last query.

The live CPU result includes `frame`, `revision` and `success`. The delayed
GPU result carries its own `gpu_frame`, `gpu_revision` and `gpu_success`.
A red graph bar identifies a failed attempt. Hover for its identity. A failed attempt can consume time. Never associate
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

## Profile isolation

Studio windows sharing the same private runtime directory suspend live
scene submission and playback while a profile or sweep holds the profile
lock. Status exposes this as `profiling`. User input and attached commands
continue. The window skips continuous swaps and coordinates UI paints
between measured samples. Other applications and independent runtime
directories can still use the GPU. Check `render_node` and `software` on
the live metrics and job device before comparing hardware results.

Studio requires `GL_OES_EGL_sync` and working EGL fences so Smithay can
finish its frames asynchronously. With monitoring on or off, the window
flushes a fence after each scene attempt and UI paint. One worker per
window holds the shared locks through GPU completion, independently of
Wayland swaps and future redraws. It waits on one fence and keeps at
most one newer fence covering both kinds of work in the same context.
A fence error pauses playback and triggers a synchronous drain while
holding the affected locks. The draw result still determines frame identity.

Starting a profile closes admission to new live draws and captures while
outstanding work drains. File and attached captures both report an error
when a profile holds the lock. A deferred UI paint can request up to 32 ms
between samples to retry. After that the worker closes admission to new
paints and waits for any submitted paints to complete. Cancellation stays
available during both waits.

## Repeated draws on AMD

The Nix creator wrapper defaults `radeonsi_inline_uniforms=false` for both
the window and offline tools. Set the same value for unpackaged runs on
radeonsi. An explicit environment override takes precedence. The system
compositor keeps its own driver defaults.

In a retrospective comparison on Mesa 26.3.0, a repeated seek to 13.5 s
at stage 2.25 on two 320 × 180 heads changed 95 RGB channels by one level.
The fresh capture stayed unchanged. Disabling uniform inlining restored
exact agreement on those draws. The installed test compares a second live
draw with the first and with a fresh capture. Driver optimizations can
affect timing too, so compare runs with matching settings.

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

## Attached capture and profile replay

Capture, profile and sweep take a snapshot when Studio accepts the job.
The report identifies the selected `scenario`, its playback boundary
`end_ms`, the starting `ms`, revision and layout. Selecting another
scenario or editing an event afterward leaves that recording unchanged.
Studio builds the selected history once per snapshot before timing. Input
planning, video preparation and measured draws share it. Planning checks
for cancellation between samples and skips the scan for drafts with no
external inputs.

Overlapping video visits share a decoder by visual row. Each sample still
uses its own visit start time. Two rows keep decoded batches hot. When
pending samples exceed 64 MiB of staging space, Studio spills the excess
to an anonymous temporary file until the frame finishes or the time changes.
Deep blends can incur synchronous file I/O during staging and upload.
The signed shader `iFrame` counter saturates at 2,147,483,647. The scene
clock and event sampling continue beyond that frame.

For zero-based sample `i`, the scene clock is
`ms + 1000 * i / layout.hz`. Each sweep point starts at the same time.
Warmup repeats the requested sample sequence and consumes no sample indices.
A native recording can dwell past its last event and past `end_ms`.
For example, at 100 Hz, three samples starting at 25,495 ms land at
25,495, 25,505 and 25,515 ms even when playback ends at 25,500 ms.
A capture can also start during that dwell. Legacy seven-row drafts
still stop at 24,000 ms.

Use `replay --point 0 --index 2` on the attached Studio to restore the
third sample of the first point from the last successful profile or sweep.
Replay restores the recorded draft, selected scenario, layout, clock and
point value. Studio checks the media used by that sample and can reject
replay if it changed. A capture does not replace the saved profile.
