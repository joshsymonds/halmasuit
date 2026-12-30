# Replacing the console after a missed completion

**Offline result.** The CA7E window path can encode a replacement
without submitting a second core update. In the replay, a proposed
retirement rule preserves both images until it sees independent evidence
for release of the outgoing image and presentation of its replacement.
The GPU has not demonstrated this ordering. Displacement also leaves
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

The next measurement should observe an ordinary flip on an already
running display, leaving firmware handoff and timeout behavior untouched.
Compare the outgoing release with the next window notification across
a deliberately held frame. Check for a release before displacement,
a missing signal and slot reuse. Use a dedicated test allocation if
the normal flip has no release slot. Never overwrite a client's
synchronization storage. Live recovery also needs to account for
unresolved core work and a failed replacement that never completes.
