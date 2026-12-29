# Hosted Niri primary scanout

## What reaches KMS

Hosted Niri renders the applications into one transparent EGL window per
output (`nix/niri-outputs.rs`, `Target::paint`). Each window is a subsurface
above the shared input root. Niri sets a full opaque region only when its
elements prove coverage and it is unlocked. It clears that region on
transition. The fullscreen title is insufficient evidence of opacity.

Halmasuit imports Wayland DMA-BUFs into GLES and advertises the renderer's
formats. `DrmBackend::scene_elements` translates the tree into each output
at scale one. In Smithay `8a270232`, `backend/drm/exporter/gbm.rs` rejects
every DMA-BUF with the former `NodeFilter::None`, even an untagged one.
`backend/drm/compositor/mod.rs` also compares the exported framebuffer's
format **and modifier** to the swapchain by default. The primary exporter
can choose XRGB for an opaque ARGB surface, and the host prefers 10-bit
swapchain slots. Even the same bit depth can fail equality.

The single-card atomic path now permits import on the display device and
a different primary format for a scheduled desktop frame with no pending
flip, takeover, dissolve or system lock. The first visible non-cursor
element must be an opaque Wayland surface filling exactly that head,
with a matching uncropped, untransformed 8- or 10-bit RGB DMA-BUF, explicit
modifier and no flags. A hardware cursor can coexist. Smithay still checks
plane support and validates new configurations with KMS. It retains the
buffer through retirement. A software cursor, visible host UI, translucent
head or failed assignment takes the swapchain path. A rejected real direct
queue retries the same scene on that path before publishing feedback.
Immediate transitions stay composited. Separate render-node setups use
the existing CPU readback and dumb-buffer presenter.

`presentation::snapshot` still uses each element's presentation state.
Niri forwards timing flags and strips outer zero-copy for its clients.
A direct primary demonstrates that Halmasuit bypassed composition of
that primary. Niri still rendered the game. The counters identify neither
a particular app nor a driver-internal copy.

## Physical trial

Use an attended hosted session with `HALMASUIT_LAB_FLIP_TIMING=1` in the
compositor's startup environment (the desktop trial already sets it on
the initrd service). Keep info logging for `halmasuit::drm`. Use the
production renderer without frame capture. Record revision, driver, modes,
VRR state and the chosen connector. Keep the same workload and display
settings across runs. No per-flip journal trace is required.

From the session, with a fresh directory and journal access, run the
repository's serialized fullscreen probe. Select the connector explicitly.

```sh
head=DP-1
run=$(mktemp -d)
niri msg -j outputs > "$run/outputs.json"
nix run .#frame-report -- capture hosted "$head" "$run" --frames 2400
journalctl -b -u halmasuit.service -o cat --no-pager -g 'flip cadence' > "$run/cadence"
python3 tests/hw/scanout.py --capture "$run" < "$run/cadence"
```

Use the same boot for both files. The report validates probe feedback,
rejects inner zero-copy flags and includes only whole cadence windows
between the first and last presented steady samples. It includes other
active heads over the same time span. The probe uses ARGB SHM without
an opaque region. Whether Niri proves full coverage depends on the scene.
Use the following independent workload for the direct check.

Focus the test output and play a moving video fullscreen. Keep the
pointer on a sibling or let it hide. For example, use FFmpeg and mpv
with no other fullscreen layers on the chosen head.

```sh
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=60 -t 20 -c:v libx264 -preset ultrafast "$run/motion.mp4"
begin=$(date +%s)
mpv --no-config --vo=gpu --gpu-context=wayland --fs --no-audio "$run/motion.mp4"
end=$(date +%s)
journalctl -b -u halmasuit.service -o cat --no-pager -g 'flip cadence' \
    --since "@$((begin + 5))" --until "@$((end - 2))" > "$run/fullscreen"
python3 tests/hw/scanout.py --connector "$head" --expect direct --min-windows 5 < "$run/fullscreen"
```

Repeat windowed with the host wallpaper visible through the desktop,
a separate journal file and `--expect gpu`. Check transparency and the
return from fullscreen visually. Repeat on each head with a mixed-rate
sibling. Also verify lock, unlock, logout and login continuity separately.
On a split presenter use `--expect copy`. Virtual displays and offscreen
renders cannot establish physical scanout.

## Reading the check

Every valid interval ending in a matched completion counts once, including
the interval closing the window. The shared starting flip is excluded.
Missing or reversed kernel timestamps reset the cadence window. Idle heads
can produce no windows. No-damage renders, unsignalled fences, replaced
successors, failed queues and synchronous modesets cannot earn a completion.
An accepted deferred frame counts only on its own matching page flip.
An error returning no cookie cannot credit either slot.

| Field | Meaning |
| --- | --- |
| `direct_primary` | Smithay selected an element as the KMS primary |
| `gpu_composed` | Smithay swapchain primary, including reuse on cursor-only flips |
| `cpu_copy` | Split presenter copied into a dumb buffer |
| `unattributed` | Observed interval without a matched primary |
| `gpu_scene` | Host policy or scene coverage excluded the candidate |
| `gpu_buffer` | Missing or unsuitable surface DMA-BUF |
| `gpu_format` | Smithay reported unsupported plane format |
| `gpu_rejected` | Smithay reported scanout failure or the real direct queue failed |
| `gpu_other` | Candidate composited without a specific Smithay reason |

The five GPU reasons partition `gpu_composed`. The first four fields sum to
`intervals`. `--expect direct` requires at least one direct completion in
**every** selected window. Inspect the totals for the actual share.
`gpu` and `copy` require all completions on that path. Checks reject
unattributed flips, missing samples and discontinuous windows. Report
failed checks alongside the raw counts. The longest-gap `sync` field,
render attempts and refresh hints cannot establish a scanout path.
