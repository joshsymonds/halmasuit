# Replacing the console after a missed completion

**Offline result.** The CA7E window path can encode a replacement
without submitting a second core update. In the replay, a proposed
retirement rule preserves both images until it sees independent evidence
for release of the outgoing image and presentation of its replacement.
[Dedicated release signals on Gnomon](#dedicated-release-signals-on-gnomon)
support this rule during ordinary flips. Console recovery after a missed
completion remains untested on hardware. Displacement also leaves
[DisplayPort ownership](nvidia-link-evidence.md) unresolved.

Run `just lab-nvidia-replay` with the [pinned NVIDIA source](nvidia-boot-handoff.md).
The [fixture](../tests/hw/nvidia-recovery.h) runs against both pristine
and patched 615.78.08. It captures methods in ordinary memory. All
hardware replies, memory writes and times are simulated.

## Evidence for one replacement

1. The original [paired submission](nvidia-ownership.md) uses a
   per-attempt 32-bit release value. The release surface has its own
   storage and the acquire is disabled. The test decodes the CA7E
   methods and checks the GPU addresses against synthetic descriptors.
   Separate negative controls reject a device requiring a shared
   acquire/release surface, an undersized release buffer and a notifier
   lacking display access. These exercise the actual assignment helpers
   in `nvkms-utils-flip.c`.
2. Before the second submission, check the registration, route, original
   binding and unset release slot. Ask the actual `nvEvoIsChannelIdleC3`
   about both channels using simulated RM replies. A query error or a
   busy channel prevents submission. Never force idle or retry the core
   update. A timeout can already have left its completion word set.
3. Keep the original image, notifier and release surface referenced.
   Take references on a different image and its own reset notifier before
   submitting one non-tearing flip to window 0. Keep the same dimensions,
   format and pitch. The second command stream disables the original
   release slot. The software layer already names the new image before
   either signal arrives.
4. Require the outgoing release value, a fresh timestamped BEGUN in the
   new notifier, unchanged identity and route, and successful idle
   responses from both channels. Accept either signal order. Reject
   duplicate submission and retirement. On success drop the outgoing
   flip references or temporary holds exactly once. The replacement
   stays referenced. The replay only discards unresolved references
   when tearing down a quiescent userspace fixture.

## Results

The [transport controls](../tests/hw/nvidia-transport.cpp) repeat
16 cases after a core timeout and after an unfinished window notification.

| Result | Cases | Injected conditions |
| --- | ---: | --- |
| No second submission | 10 | Either channel busy, failed state query, premature release, invalidated route |
| Both images held | 18 | Changed route or registration, late busy or failed query, missing presentation, torn timestamp, unexpected status, missing or stale release |
| Outgoing holds retired | 4 | Both signals in either order after each type of missed completion |

The original core and window words can both say FINISHED without
retiring anything. No recovery case publishes a native DP group.

## Where the assumptions matter

* **Presentation.** `IsPreviousFlipDone` in `nvkms-headsurface.c`
  recognizes BEGUN in the previous window slot. `nvKmsParseNotifier`
  in `lib/nvkms-sync.c` also checks the timestamp halves. The fixture
  uses this convention for the new window and retains the original
  binding experiment's stricter synthetic FINISHED control. Neither
  status by itself proves the old image is safe to free.
* **Release.** `NvKmsChannelSyncObjects` in `interface/nvkms-api.h`
  explicitly describes displacement for a post-syncpoint. In
  `nvkms-evo3.c`, `EvoProgramSemaphore6` programs the release methods
  for both post-syncpoints and ordinary release semaphores. The shared
  method path motivates the test. It does not guarantee the same timing
  for a discrete GPU's memory-backed semaphore.
* **Lifetime.** `nvUpdateSurfacesFlipRefCount` in `nvkms-hw-flip.c`
  counts acquire and release separately. In `nvkms-flip.c`,
  `nvCollectSurfaceUsageMaskOneApiHead` only sets the semaphore bit
  when the surface matches both. The replay verifies a zero usage mask
  while the release-only surface is still referenced. The owner must
  keep that allocation and registration alive independently.

## Ordinary flip observation

The matched lab image observes eight committed primary flips on API
head 0 after skipping the first 60. The observation hook preserves
existing KAPI synchronization. On supported hardware, when neither
an acquire nor a release was requested, it adds a
release to a separate 16-byte slot in the unused tail of the driver's
mapped notification page. Each of those test slots is used once. This
changes the submitted work in that case. It never delays a flip to
create a longer measurement window.

Read the kernel journal in order. Require a tracked `flip_arm`, a
successful `flip_submit` and fresh notification timestamps. For each
adjacent pair check that the second arm reports a changed surface.
Compare `flip_observe` for the first sample immediately after submission
(age 0), before the next submission (age 1) and before the one after that
(age 2). A release already present at age 1 would contradict the proposed
rule. A release absent at age 1 and present at age 2, alongside fresh
presentation evidence for the successor, is consistent with displacement.
It cannot establish which event happened first between reads. A stale
notification, reused semaphore, missing release or untracked successor
leaves the pair inconclusive. There are at most seven complete pairs.

On Gnomon, six seconds of live DRM tracing on 615.78.08 counted 1,192
atomic commits, 1,180 flip events and 1,148 plane fence callbacks across
the desktop. The callback signals READY for acquisition. The counts
cannot establish when the GPU wrote DONE. Recovery still needs to
account for unresolved core work and a failed replacement that never
completes. No firmware takeover code is enabled
by this experiment.

### Gnomon, 2026-12-30

Matched run `20261230T220449Z-halmasuit-production` at `6fe975c` captured
40 kernel records at 18.495–18.645 s, before the greeter. All eight
submissions succeeded using existing driver semaphores (`dedicated=0`).
The seven adjacent pairs changed surface handles and alternated slots 0
and 1. All eight samples showed DONE absent at ages 0 and 1 and present
at age 2. Each age-2 timestamp was fresh. Consecutive fresh timestamps
were 16.6804 ms apart.

Only **one of seven** pairs supplied both signals in the same check.
The journal received the two records 15 µs apart. Using kernel
`_SOURCE_MONOTONIC_TIMESTAMP`, the driver logged a fresh BEGUN for
sample 1 at 18.530275 s and release of sample 0 just 4 µs later.
Neither interval measures GPU write order. In the other six pairs the
successor still showed FINISHED with the old timestamp
when checked immediately before reading the outgoing release. All six
later produced fresh timestamps. Treat a stale FINISHED as inconclusive
and check again before dropping references. These observations do not
establish the GPU write order or test the release-only path.

The handoff timeline passed `greeter-cadence` with DP-3 at 59.95 and
DP-2 at 119.97 flips/s. The boot connector's real powerdown request
at 17.136231 s preceded successful link training at 17.355999 s by
219.768 ms. That interval measures driver activity, not visible darkness.
This experiment left the link teardown in place.

### Held frames on Gnomon

Matched run `20261230T221419Z-halmasuit-production` at `baaa8ec` used
the same driver modules. The [lab patch](../tests/lib/gnomon-held-frame.patch)
defers the DP-3 wallpaper deadline on eligible completions 62–66.
No kernel wait is involved. Client damage and immediate repaints can
still interrupt the delay. Four holds were recorded on flips 63–66.
Flip 62 supplied no hold evidence.

| Driver sample | Requested delay | Submission to pre-replacement check | GPU timestamp to successor timestamp |
| --- | ---: | ---: | ---: |
| 1 | 96 ms | 112.668 ms | 100.082 ms |
| 2 | 144 ms | 148.035 ms | 150.123 ms |
| 3 | 96 ms | 102.189 ms | 100.082 ms |
| 4 | 64 ms | 67.908 ms | 66.722 ms |

Use the kernel source times of `flip_submit` and `flip_observe age=1`
for the third column. The last column subtracts the two fresh age-2
notifier timestamps in nanoseconds. Submission can precede presentation,
and the requested delay starts at the compositor's flip callback.

All four held frames had a fresh BEGUN with DONE absent at age 1.
Each had DONE set at age 2 after a different surface was submitted.
For 1→2, 2→3 and 3→4 the successor itself was held. Each check showed
a fresh BEGUN on the successor and release of the outgoing frame.
For 4→5 the successor still showed a stale FINISHED when checked just
before observing the outgoing release. Keep both checks and retry later
if either is missing. The observations bracket the change without
establishing the exact GPU write order.

All eight flips used existing acquire/release pairs. These results
concern ordinary flips only. A release-only semaphore, an uncompleted
replacement and a takeover of the boot link are separate experiments.

DP-2 completed 120 intervals in 1.00008 s across the holds. The later
greeter cadence check passed at 59.95 flips/s on DP-3 and 120.00 on
DP-2. The boot connector still took 219.822 ms from the powerdown
request to the end of training. This run did not measure visible light.

### Dedicated release signals on Gnomon

Two matched runs of `7484d6f` on 2026-12-30 used the same system and
boot image. The [compositor patch](../tests/lib/gnomon-held-frame.patch)
polls render completion on the normal deferred path on DP-3 around
the sampling window. It still passes the fence to DRM.

The [driver patch](../tests/lib/nvidia-dedicated-release.patch) checks
head 0 primary commits 57–74 outside modesets. It consumes an input
fence before allocating a semaphore pair only when
`dma_fence_get_status` reports success. Pending and failed fences
still take the normal path. The two counters need not align exactly.
The KAPI hook only adds a release to a request with neither acquire
nor release and a device advertising independent acquire and release.
Each sample uses a distinct word in the reserved tail of the notification
page and its own 32-bit value. No test slot is recycled.

| Run under `~/.local/state/halmasuit-lab/runs` | Dedicated samples | Sustained samples | Intervals between GPU timestamps (ms) |
| --- | --- | --- | --- |
| `20261230T222843Z-halmasuit-production` | 0–4, 6–7 | 0–3 | 66.722, 100.082, 150.124, 100.082 |
| `20261230T223113Z-halmasuit-production` | 0–7 | 1–4 | 100.082, 150.123, 100.082, 66.722 |

The first run failed the all-eight-dedicated check. Sample 5 used a
normal pair. The log does not identify the reason. A requested 64 ms
hold on the preceding sample produced a 33.361 ms timestamp interval.
The repeat passed the same check. Count a sustained hold only when
both the submission-to-age-1 gap and the GPU timestamp interval exceed
50 ms. The earlier paired run at `baaa8ec` supplied zero dedicated
samples as a control.

All 15 dedicated samples read `released=0,0,1` at ages 0, 1 and 2.
Every sustained hold showed fresh BEGUN with the release still clear
at age 1. Across six adjacent pairs of sustained holds the successor
had a fresh BEGUN and no release when the outgoing frame was observed
released in the same check. Every adjacent pair changed surface handles.
A short successor can still show a stale timestamp, so keep both tests
before retiring a frame.

These are sampled states during normal scanout. They cannot establish
the exact order of GPU writes, prove recovery after a missed completion,
or establish that the inherited DisplayPort link can be kept alive.
