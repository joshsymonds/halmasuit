# Can DPLib take over an active firmware SST stream?

**No normal Linux NVKMS path in 615.78.08 retains the boot stream and
acquires native ownership on this first modeset.** Even with a perfect
synthetic link match, keeping the head mask unchanged sends no attach.
The ordinary shutdown supplies the missing mask edge by detaching the
head. A direct DPLib call can transfer group state and avoid training in
isolation. It leaves NVKMS tracking a firmware head.

This is a separate obstacle to [first-core import](nvidia-boot-handoff.md#first-flip-import-experiment).
Keep dual 120 Hz and normal validation, retraining and modeset fallback.

For the measured four-lane link and the separate DP IMP result, see
[the Gnomon link probe](nvidia-link-evidence.md).

## What the offline replay found

The [test](../tests/hw/nvidia-transport.cpp) uses one external static root,
one head, ordinary 8b/10b SST, completed discovery and no pending MST
transition. The favorable control assumes a supported 241.5 MHz RGB24
mode and four enhanced lanes. The same-head and keep-link cases run at
both observed rates, 2.7 and 5.4 Gbit/s per lane. Each uses the same
current and selected rate, with a synthetic 5.4 Gbit/s maximum. This
deliberately makes both advisory predicates return false on the matched
head. Neither rate fixes the ownership problem. The pristine and
lab-patched runs produced identical output.

| Input | Result at the tested boundary |
| --- | --- |
| Linux resume, head mask 1 → 0 → 1 | Guessed link, no active lanes cached. The firmware group loses attachment, D3 and unforced zero lanes are requested. Native attach reaches reassessment. |
| Matched UEFI control, 1 → 1 with modeset parameters | Neither attach nor detach. The firmware group remains active, native membership and the per-head DPLib pointer remain empty. |
| Matched control, 1 → 0 with SST and optimized keep-alive | Last-group detach still requests D3 and zero lanes. The separate no-stream check adds no second powerdown. |
| Direct detach with `bKeepLinkOn=true` | No D3 or zero lanes. The active list is empty and the old stream has been removed from DPLib. A later attach requests a training skip without inheriting an attached head. |
| UEFI enabled with the default provider or a mismatched maximum | Still guessed. No current link query in that branch. With a matching maximum but zero current lanes the guess clears, yet the predicates request both shutdown and training. |
| Direct non-UEFI attach while firmware is active | Both firmware and guessed-link diagnostics fire. DPLib changes group state before calling for reassessment. These diagnostics are assertions. |
| Direct matched UEFI attach, base and 2x transfer blocks | The native group inherits attachment and the sink points to it. DPLib can return early for a sink permitting redundant training avoidance, or request a skip from RM. NVKMS still records firmware ownership. |

Injecting D3, missing symbol lock, a lower selected rate or a FEC mismatch
caused a flush request and ordinary training. For D3 and FEC mismatches the training
advisory still returned false. A rejected RM skip retried through flush with
skip cleared. Refusing flush failed the optimization before training, even
though the group had already changed. A group pointer cannot certify
successful takeover.

## Why the paths diverge

References are to pristine 615.78.08. NVKMS paths below are relative to
`src/nvidia-modeset/src/dp`. DPLib paths are in `src/common/displayport`.

1. `nvdp-connector.cpp:1037–1091` sets the firmware bit and old head mask,
   passes `isUefiSystem=false` and creates separate per-head groups.
   `nvdp-connector-event-sink.cpp:201–215` leaves a firmware device out of
   them. DPLib clears cached lanes and installs a temporary group
   (`src/dp_connectorimpl.cpp:1122–1181`). Firmware assessment at 5488–5600
   requires a matching UEFI maximum before querying current settings.
   `inc/dp_evoadapter.h:59` returns a zero rate rejected by
   `src/dp_evoadapter.cpp:1769`. The Linux provider does not override it.
2. The [incompatible pass](nvidia-boot-handoff.md#trace-through-6157808)
   already stages blanking and removes the SOR owner. Even if that were
   avoided, `nvdp-connector.cpp:773–911` only schedules attach on a rising
   mask bit with parameters. Only detach-end clears its firmware flag.
   Attach-end sets a mask bit. The unchanged-mask replay calls both
   wrappers explicitly to test the most favorable dispatch.
3. In `src/dp_connectorimpl.cpp:4058–4154,4622–4848,5138–5191`, a null
   per-head pointer resolves to the firmware group. Post calls detach-end
   with both defaults false. Stream deletion and group removal precede
   the keep-link decision. The keep-alive policy at 6302–6340 controls
   a different call. `src/dp_connectorimpl2x.cpp:1595–1596` delegates
   8b/10b detach-end to the base path.
4. Direct attach can migrate DPLib state at 4277–4334 (2x at 879–921).
   `src/dp_groupimpl.cpp:864` sets each member's active group. The
   ordinary SST group uses single-head multi-stream mode `NONE`. The
   special multiple-SST exception at 4323 does not apply. The advisory
   methods at 3588 and 3740 have no NVKMS callers here. Actual optimized
   training at 6342–6714 checks more conditions. The RM skip request
   passes through 7359–7382 and `src/dp_evoadapter.cpp:1395` or
   `src/dp_evoadapter2x.cpp:678`. Real flush entry at 7267–7345 clears
   cached link state and removes streams.

## Test boundary

The template expands marked source ranges only in the disposable replay
directory. It compiles the actual NVKMS mask decisions and per-head helpers,
DPLib pre/post dispatch, group attachment, link predicates, no-stream
policy, optimized training and selected resume, assessment, detach,
powerdown and attach blocks. It uses NVIDIA's list and link configuration
implementations. The 2x controls vary the transfer block only.

Fixture objects supply device enumeration, list membership inputs,
old and proposed masks, accepted mode and link selection, status, power,
current settings, flush and training responses. The test counts calls at
the stream-deletion, reassessment and training boundaries. It records
attach diagnostics and stops before training if reassessment was requested.
The [combined ownership experiment](nvidia-ownership.md) also exercises
the attachment bookkeeping of the base completion path, a captured core
UPDATE and simulated notification outcomes. It does not issue a real
hardware update or perform RM/GSP, AUX, EDID or bandwidth validation.
No result measures video or panel light.

A real solution needs a validated, coherent route and stream transfer
across the first core update, including the NVKMS group, display list,
window and ownership state. Require validation and commit to agree before
mutating live state. Retain stock shutdown and fallback on uncertainty.
Only wire and optical evidence through the subsequent refresh change and
second head can establish continuous active video.

## Reproduce offline

Run `just lab-nvidia-replay` with the [pinned source](nvidia-boot-handoff.md#local-reproduction-and-decision).
The same temporary source tree is exercised before and after the trace
patches. Expect both matched rates and identical stdout.
An explicit driver path checks the version only. Use a trusted source.
