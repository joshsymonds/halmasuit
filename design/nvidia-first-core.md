# Can the first CA7D core update leave the boot head alone?

**No on the recorded 615.78.08 path.** An empty KAPI request never issues
an update. A committed SET_MODE under the recorded ownership change must
blank the active DPLib head even if the request omits it. Granting a
hypothetical inherited head avoids that explicit detach, but first-core
setup still overwrites the live window's usage bounds. A later flip
cannot make the intervening update safe.

The [offline probe](../tests/hw/nvidia-core.c) exercises the private C
helpers and decodes their push buffers. The [boot traces](nvidia-boot-handoff.md)
supply CA7D, root 8192, head 0, the cached raster and the first request's
owner change. Four heads, eight paired windows, SOR 1, one tile, physical
window masks 1 and 2, ARMED owner words, idle channel, unscaled X8R8G8B8
on window 0 and its usage bounds are **synthetic**. The recorded request
actually changed timing and moved to head 3. Omitting head 0 is a new test.

## What can reach the first update?

References below use pristine `src/nvidia-modeset/src` unless specified.

* `../kapi/src/nvkms-kapi.c:3784–3839,3715–3722` dispatches an empty
  heads mask to KmsFlip. With zero flip heads it returns success without
  an ioctl in both validation and commit. A synthetic active change on
  head 1 alone generates SET_MODE with mask 2. The ioctl stub refuses it.
  The existing [import replay](../tests/hw/nvidia-import.c) also checks
  that a synthetic surface-only request reaches the real pending-core rejection
  in `nvkms-flip.c:558–573` in both modes.
* Calling the SET_MODE converter directly with zero heads produces display
  mask 1, head mask 0. `ValidateRequest` accepts that shape. As a control,
  requesting shutdown of head 0 without permission fails at commit.
  Structural validation alone neither validates a proposal nor issues an UPDATE.
* `nvSetDispModeEvo` (`nvkms-modeset.c:4235–4340`) validates the proposal
  before the commit gate, then requires idle satellites. Only the committed
  path consumes `coreInitMethodsPending` and calls the per-display apply
  path with `updateCoreFirst`. The owner-change flag clears later.
  Neither the pending bit nor a successful empty KAPI return certifies
  hardware completion.
* `InitProposedModeSetHwState` (166–171, 490–551) starts **all heads changed
  and disabled** for the internal client or an owner change. Omissions
  retain those defaults (1038), and explicitly requesting the same head
  marks it changed too (1056–1060). The first apply stages mapping before
  the incompatible and main passes (3642–3698). There is no independent
  mapping-only commit here.

### Where blanking is mandatory

For the omitted active head the real incompatibility predicate returns true
on the current DPLib connector (2464–2488, 3381–3466). The probe calls the
API shutdown helper (2575–2738) and `nvEvoDetachConnector`
(`nvkms-evo.c:250–329`). Both window channels receive zero
`SET_SURFACE_ADDRESS_LO_ISO` for every eye and plane (CA7E, starting at
0x670). The cursor is disabled. CA7D writes zero to SOR control (0x320
for SOR 1), display ID (0x2020), tile mask (0x2060) and both physical
window masks (0x1014, 0x1094). The active shadows clear and the connector
is queued for DP processing. The driver submits this shutdown before
the main update. The probe stops at staging. It observes the empty LUT
argument and uses the real shared `EvoFlipC3Common` disable branch,
omitting the outer window flip's scan direction, tone mapping and semaphores.
Audio and timer callbacks are stubs.

## Best case with a synthetic same-owner import

An unchanged API head skips both shutdown and flip programming. It still
enters `SetDpLibImpParamsOneConnectorEvo` with a zero clock if only the
boot route is inherited. Mode validation still checks viewport, pre/post
DP bandwidth, RM IsModePossible (IMP) and DP modeset-state creation
(`nvkms-modeset.c:1399–1483,1620–1674,1829–1867,2051–2125`).
The probe builds the CA IMP request in isolation. Zero timings fail
`nvComputeMinFrameIdle` (one leading line where two are required).
Even with timings, zero tile mask fails the unchanged-head check
(`nvkms-evo3.c:1442–1486,3147–3153`, `nvkms-evo4.c:1987–2033`).
The matching fixture builds one head and one window. No RM approval is
assumed from that result.

The probe uses the CA HAL selections at `nvkms-hal.c:154` and
`nvkms-evo4.c:2910–2980`. These are decoded method byte offsets.

| Producer | Observed result with matching window owners |
| --- | --- |
| Core InitChannel, `nvkms-rm.c:3059`, `nvkms-evo4.c:105–188` | 192 post-composition coefficient writes at 0x2214 for head 0. Desktop color 0xff and 0 at 0x2220/24 sets opaque black behind the windows. This alone says nothing about visibility. |
| InitWindowMapping, `nvkms-evo3.c:1356–1440` | Writes owners at 0x1000 + 0x80 × window. Idle RM reply and matching ARMED owners give `windowMappingChanged=0`. Still writes **0x10110000** at 0x1010 and **0** at 0x1004 for window 0, repeated for every window. |
| CA cleanup, `nvkms-evo4.c:2518–2586` | Clears tile masks for slots 1–7 and physical assignments for windows 2–7. Leaves head 0's tile and both physical assignments alone. No head 0 raster-size, SOR or display-ID writes in this sample. |
| Notifier and Update, `nvkms-evo3.c:2687–2765,3024–3089` | Core only. Notification enabled, cursor and window interlocks zero, UPDATE at 0x200 equals 1 (release ELV). Kickoff intercepted. |

**The decisive difference is at 0x1010 and 0x1004.** The active reference
comes from `AssignUsageBounds` and `nvSetUsageBoundsEvo` in a separate
scratch buffer. At 1×, width 2560 yields a fetch bound of 2582
(`../include/nvkms-evo3.h:290–307`). The reference words are 0x10110a16
and 0x4 (packed four-byte RGB). IMP requests the same fetch limit and
format class. Mapping sets the fetch field to zero and permits no formats.
`ValidateUsageBounds` rejects the reference layer against an otherwise
identical guarantee with no formats (`nvkms-hw-flip.c:382–469`).

No viewport or flip pass restores those words for an unchanged head
(`nvkms-modeset.c:2762–2785,2899,3161–3167`, `nvkms-evo4.c:864–891`).
Even explicitly reapplying the same cached usage emits nothing because
`nvEvoSetUsageBoundsC5` compares against software state
(`nvkms-evo3.c:2598–2666`). Changing only window 0's ARMED owner instead
sets the mapping-change flag and excludes its channel from core interlock.
That triggers separate flip handling (3487–3546). Moving a live window
between heads is prohibited (3644–3675).

## Safety boundary

The probe never calls the full modeset, clears pending, acknowledges DMA
or simulates a successful flip. The [combined ownership replay](nvidia-ownership.md)
uses separate RAM to exercise real notifier helpers under an injected
completion or timeout. It models selected producers on ordinary
memory. The allocation-time hardware `init_no_update` methods described at
`../include/nvkms-types.h:1118–1122` are outside this capture. A synthetic
core-only UPDATE proves command generation. Its actual acceptance, any
fault or dark interval and DP continuity remain unknown.

A supported takeover would need coherent firmware surface lifetime,
window configuration and usage, timing, tile, SOR and DP group/link state,
plus an RM-supported first update that preserves or programs validated
bounds **before that UPDATE** and keeps the software shadows consistent.
Keep inactive-resource cleanup, interlocks, validation and real notifier
completion (`nvkms-evo.c:422–501`). Reject uncertain imports before
programming and use normal SET_MODE, including shutdown and retraining.
Keep the subsequent 120 Hz and second-head transitions in the test.

## Reproduce offline

Run `just lab-nvidia-replay` with the [pinned source](nvidia-boot-handoff.md#local-reproduction-and-decision).
The same temporary source tree is exercised before and after the trace
patches. Expect decoded first-core window bounds and identical stdout.
An explicit driver path checks the version only. Use a trusted source.
