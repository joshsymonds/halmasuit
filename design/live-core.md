# Gnomon first core integration

Interface in `nvkms-modeset-types.h` from `tests/lib/nvidia-live-core.patch`

```c
NvBool nvHsLiveCorePrepare(NVDispEvoPtr disp, NVProposedModeSetHwState *proposed);
```

Call after normal assignment and validation, on commit after satellite idle,
**before** clearing coreInitMethodsPending or touching DP ownership. Only
call for the opted-in Gnomon external first commit, requested masks 1/1,
no headSurface intervention. Prefer head 0 in the single-head generic pass
when HeadIsFree allows it, before validation. GetFreeHeads breaks ties
descending. Keep apiHead[0].changed true. On FALSE use normal shutdown and
attach. On TRUE only the proposal's head 0 multiTileConfig is updated
after a pinned RM query for the replacement. No hardware state is changed.
Check transport readiness independently. Save the stock multiTileConfig
if transport can still decline after this call.

After the memset in ApplyProposedModeSetHwStateOneDisp, before
InitWindowMapping, set the following only for joint success.

```c
pWorkArea->modesetUpdateState.updateState.hsLiveCore = TRUE;
```

* Exempt head 0 from the DPLib incompatibility **and main shutdown**,
  skip AssignSor and nvEvoSetTimings on this retained route. Keep the
  hardware and API shadow assignments, SetMultiTileConfig, viewport,
  color, LUT, vblank and other normal state setup. Call nvEvoAttachConnector
  normally. The core patch handles its already-owned case, keeping the
  DP pre/post bookkeeping without reprogramming the SOR. The firmware left the hardware
  display ID zero on Gnomon. For zero only, check the active head again
  with RM, reject stale or conflicting routes and associate the verified
  display ID during the paired update. An existing matching ID stays
  untouched.
* Use `windowMappingChanged && !pModesetUpdateState->updateState.hsLiveCore`
  for decoupleFlipUpdates. Keep ApplyProposedModeSetStateOneDispFlip and
  KickoffModesetUpdateState intact. The patch keeps window 0 interlocked,
  excludes remapped channels and omits the unused layer 1 null flip.
  Kickoff clears the structure. Keep an independent local flag across it.
* Retain normal notifier waits, flip references and later modesets. The
  first commit needs a real visible replacement on the main layer.

## Scope and evidence

The integration patch and opt-in belong only in the Gnomon lab build.
This patch alone has no caller, machine selector or global enable switch.
Run the ordinary validation for head 0, including both DP passes. If a
preferred assignment fails validation, retry stock assignment with a
clean proposal. If the later preflight declines, a validated head 0
proposal can still take the stock shutdown path. Keep all independent
incompatibility checks before joint acceptance. No intervening UPDATE,
unlock or change of ownership is safe between preparation and mapping.

In run `20261230T223113Z-halmasuit-production`, the firmware head used
SOR 1, root 8192, tile mask 3 and window 0 physical mask 3. The matched
request still moved to hardware head 3. Seven windows had no owner.
The 1024×768 console had no matching software layer. The recorded IMP
success covered a modeled 1046-pixel fetch. It says nothing about the
replacement allocation.

The helper checks the single CA7D route, idle ARMED raster, RGB10,
window owners and physical masks, software allocation, console
registration and validated 2560×1440 flip. An acquire requires a readable,
already signaled semaphore pair. The ordinary flip still programs it.
No console flip or assumed firmware surface reference is introduced.
The imported console registration must remain live through the transition.

The stock allocator stops when no more tiles are needed. With both tiles
already owned this can leave layer 1 without physical windows. Reuse its
physical allocator with mask 3 reserved, then require disjoint mask 12
and multi-tile capability. The additional IMP request uses the retained
tile mask and the union of guaranteed and proposed usage. Look for
`live_imp` and `live_core`. A positive result only authorizes staging.
The caller must still approve transport.

`just lab-nvidia-replay` exercises the patched HAL in RAM with simulated
RM responses. Negative cases
covered route, idle, image, acquire and IMP failures. The paired case
produced reciprocal interlocks, a 2582-pixel fetch despite a matching
usage shadow, physical mask 12 on window 1, and no other window flips.
The captured methods left the live owner, physical mask, SOR, display ID
and tile mask untouched. The test did not execute the combined modeset.

The trace does not establish every ARMED field, the replacement's
synchronization state or the extra IMP result. Missing evidence at
runtime selects fallback. RM/GSP acceptance, physical visibility and
transport completion remain hardware questions. A timeout after submission
is **not** a preflight refusal. Do not immediately free memory or replay
shutdown based on a synthesized completion. See [recovery](nvidia-recovery.md).
