# Coordinating the first NVIDIA display update

**Ownership transfer remains offline.** The [combined replay](../tests/hw/nvidia-transport.cpp)
can hand a running stream to a native group under synthetic approvals.
The observed Linux path fails its prerequisites. The lab adds
[passive instrumentation](../tests/lib/nvidia-ownership.patch) and a
[matched-mode feasibility query](#asking-rm-about-the-inherited-head).
Normal Gnomon generations do not load the lab driver.

## One proposal across both drivers

Run `just lab-nvidia-replay` with the [pinned 615.78.08 source](nvidia-boot-handoff.md#local-reproduction-and-decision).
This links the C core fixture with the C++ transport fixture. The
[shared proposal](../tests/hw/nvidia-ownership.h) carries the display ID,
SOR, hardware mask, tile and physical window masks, fetch allowance
and timing from the staged CA7D state into the DP request. The two
builds must produce identical output before and after instrumentation.

The [matched run](nvidia-validation.md#matched-timing-on-gnomon-2026-12-30)
supplies the physical assignments and output raster. To isolate ownership
we grant an inherited head, one pinned X8R8G8B8 surface, an empty usage
shadow, independent knowledge of the active link and a synthetic RM
approval. Gnomon's stock first commit has an owner change, a guessed
DPLib link and a different proposed hardware head. The existing
owner-change control still shuts down the head.

## Failure at the ordinary attach boundary

The negative control supplies a same-mask attach through
`DPAttachBeginOneHead`. Ordinary NVKMS would emit no edge here.
The replay injects a rejected training skip and refused flush.
The DP2 transfer block has already removed the firmware group when
the training decision fails. NVIDIA's `dpPreModeset` discards the
boolean from `notifyAttachBegin` and records the native group.
The post path calls `notifyAttachEnd(false)` and marks it attached.
NVKMS still holds its firmware flag, even though its native display list
now has a member. This occurred without a captured core UPDATE.

The replay compiles the 8b/10b attachment bookkeeping through
`setHeadAttached(true)`, using a single transition slot. It omits
stream programming, DSC, DFP cache and content-protection callbacks.
This is a failure of the attempted shortcut in the fixture. No such
failure was injected on hardware.

## Deferred adoption

1. Reject a guessed or changed link, loss of lock, D3, missing panel,
   stale route, missing or substituted surface, missing allocation or
   insufficient fetch budget before submission. All ten cases retain firmware
   bookkeeping and exercise the regular detach path.
2. Capture one core-only UPDATE on ordinary memory using the driver's
   notifier and update producers. Reject any SOR, display ID, tile,
   window 0 physical assignment or raster size rewrite. The kickoff
   stub counts the call and never contacts a device.
3. Withhold publication if completion is missing, the surface disappears
   or is replaced, or the link, plug state or route changes after submission.
   These six cases require recovery.
   Keeping software ownership unchanged cannot undo a submitted update.
4. With simulated confirmation, migrate group membership, display list,
   active group, per-head pointer and firmware flags together. The stable
   mask generates no repeat attach. A subsequent deliberate shutdown
   detaches the native stream once and empties the display list.

The transfer itself is new fixture logic. It models a serialized, single
SST stream with a preallocated group. It neither programs hardware nor
proves the stream can survive a supervisor interrupt. The later transition
to dual 120 Hz remains a separate unproven step.

## Completion evidence

In NVIDIA's `src/nvidia-modeset/src/nvkms-dma.c`, `EvoCheckNotifier`
returns true for a matching status. On the blocking path, if the timeout
expires and the command queue is empty, it logs a lost notification,
writes the expected status itself and also returns true. Reading the
word after the wait cannot distinguish the two. The replay uses real
CA7D init, poll and wait functions with RAM, a fake clock and an empty
queue. It primes stale success, checks that initialization clears it,
and injects BEGUN or FINISHED in RAM. The fixture samples `beforeWait`
once before the stock blocking wait. Both cases finish with the same
status word, but the timeout case withholds adoption. This deterministic
test separates the two paths. On hardware, completion can arrive during
the wait. A live implementation must propagate the actual wait outcome
and handle uncertain submission explicitly.


## Gnomon hardware observation, 2026-12-30

Run `20261230T195338Z-halmasuit-production` used signed lab revision
`f8cb670` with NVIDIA 615.78.08 and the existing matched DP-3 timing.
The new probes observed normal driver decisions. No live ownership
transfer was attempted. Gnomon returned to generation 948 after the run.

* Head 0 had a 1024×768 input and a 2560×1440 output. The driver reported
  a console handle, a 32-bit depth and a 4096-byte pitch. This confirms
  the smaller viewport in the [fetch comparison](nvidia-validation.md#what-can-survive-the-first-update).
  It does not prove the buffer identity, pixel format or lifetime across
  the update. For the modeled X8R8G8B8 input the driver budgets **1046
  pixels** against an inherited allowance of **1024**. This is a local
  calculation. RM never evaluated the replay's proposed allocation.
* Both rasters on DP-3 were 59.951 Hz. The hardware head mask still
  changed from 1 to 8. The driver cited DPLib, hardware remapping and
  physical window reassignment. Neither SST skip flag was set on either
  connector. RM reported four lanes at 2.7 Gbit/s before the commit.
  The driver trained two lanes at 5.4 Gbit/s.
* The first real powerdown request at 17.019051 s and successful train
  completion at 17.238762 s were **219.711 ms** apart. The earlier
  matched and 120 Hz intervals were 220.595 ms and 221.058 ms. These
  timestamps measure driver activity. Measuring panel darkness would
  require an external observation.
* All three synchronous waits logged `timeout=0`. The synthetic timeout
  in the replay is a recovery test. The hardware trace gives no evidence
  that a lost notification caused this interruption. The greeter passed
  its cadence check at 59.95 flips/s on DP-3 and 120.00 on DP-2.

A live trial needs a supported way to pin the imported buffer, validate
the complete retained route and running link, and obtain RM/GSP approval
for the allocation before submission. The driver also needs a reliable
completion result and recovery path for changes during submission.
Until then keep normal shutdown on mismatches. Even a successful first
transfer would still need a separate test of the move to dual 120 Hz.

## Asking RM about the inherited head

Only the Gnomon [matched overlay](../tests/lib/gnomon-matched.patch)
adds the [feasibility query](../tests/lib/nvidia-retained-imp.patch).
The shared handoff trace stays passive. The matched lab now makes at most
one extra `NVC372_CTRL_CMD_IS_MODE_POSSIBLE` call per device, before
window mapping. It never changes the modeset decision. There is no new
UPDATE, link request, bandwidth reservation or firmware modification.

The pinned NVIDIA interface in `ctrlc372chnc.h` supports specifying
`head.tileMask` explicitly for testing. The lab uses the driver's
`EvoSetCtrlIsModePossibleParamsCA` builder with a private scratch buffer
and a single unchanged head. It checks the idle CA7D cache against the
recorded raster and viewport, reads the output scaler taps and resolves
the console handle in the driver's own surface table. The input models
an unscaled X8R8G8B8 window, with scaling at the head. Head 0 must retain
tiles 0 and 1. Window 0 must request 1046 pixels per line.

Read the `retained_imp` event alongside `boot_viewport` and `armed_window`.

* `skip` means the prerequisites failed and there was no query.
* `status` is the control return code. Interpret the outputs only on
  success. `possible` is RM's answer. `fits` additionally requires a
  two-tile first assignment for head 0 without DSC.
* `bound` compares the imported surface pointer with the current left
  layer in NVKMS software. It does not inspect a scanout address. A
  registration alone cannot establish the firmware's current buffer.

The query describes the head and fetch budget. It does not carry the
physical window mask, the SOR routing, the running link state or a surface
reference. A positive answer cannot guarantee a seamless transition.
The [offline controls](../tests/hw/nvidia-core.c) check rejected inputs,
an RM error with plausible output, a negative answer, missing or incorrect
tiling, DSC, and a positive one-shot result with no channel submission.

### Gnomon result, 2026-12-30

Run `20261230T200802Z-halmasuit-production` used signed lab revision
`4e7de06` with host revision `53df311d` and NVIDIA 615.78.08. The only
query at 17.085139 s, before the first synchronous wait, returned

```text
retained_imp head=0 tiles=3 window=0 fetch=1046 h=1 v=1 bound=0 status=0x0 possible=1 assignments=1 required=2 fits=1
```

**RM found the modeled configuration feasible on the two existing tiles.**
The 22 extra pixels in the driver's budget fit. The registered console
was a 1024×768 pitched X8R8G8B8 surface backed by at least 4096 × 768
bytes. The output scaler used two taps in both directions. NVKMS did
not reference that surface through head 0's left layer 0 at this point.
The comparison cannot distinguish a missing binding from another object,
including another reference to the same memory. The replay now covers
both a missing pointer and substitution of a different object with
identical metadata.

Normal shutdown and training still ran. The hardware head mask changed
from 1 to 8, with DPLib, hardware remapping and physical window reassignment
all cited. Powerdown at 17.122468 s to completed training at 17.342466 s
took **219.998 ms**. All three waits reported zero timeouts. Both greeter
cadence checks passed at 59.95 and 120.00 flips/s. The lab returned to
generation 948 with matching boot file checksums.

The next experiment is to model acquiring and releasing a real NVKMS
reference to this registered object in the offline first-update path.
Verify which window methods that requires and whether they can interlock
with the retained head without moving any active physical window. Keep
the stream transfer offline until link validation and recovery are also
demonstrated. The feasibility query never submitted that transfer.
