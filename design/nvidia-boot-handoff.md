# Where Gnomon loses the boot head

**Keep dual 120 Hz.** The [matched 59.951 Hz run](nvidia-validation.md#matched-timing-on-gnomon-2026-12-30)
still took 220.595 ms from powerdown to the end of link training.
In the six earlier saved boots
the first modeset already requested only the primary. The pinned driver
tears down a changed, active DPLib head even in the best case of identical
raster and identical hardware head. No supported live route import for this
path turned up in the open code. This is a driver dependency for the
[physical handoff](firmware-handoff.md#test-the-physical-handoff-separately).

**We have a place to start the transition.** The [firmware probe](firmware-handoff.md)
found the actual logo at UKI entry and before initrd assembly. A separate
[OVMF experiment](nvidia-early-frame.md) wrote and read back a real Hexrain still
in that interval. Neither experiment bridges the NVIDIA takeover.

## Recorded evidence

Times in kernel monotonic seconds from the saved journals. The columns
refer to the boot connector's first zero-lane request with `fake=0 skip_hw=0`,
the successful return from its final 4-lane 5.4 Gbit/s per lane train,
and the start of the **second** NVKMS modeset, respectively.

| Run under ~/.local/state/halmasuit-lab/runs | Powerdown | Trained | Second modeset |
| --- | ---: | ---: | ---: |
| 20261227T000823Z-halmasuit-production | 6.680775 | 6.902271 | 7.168733 |
| 20261227T062922Z-halmasuit-desktop | 6.628825 | 6.849808 | 6.871352 |
| 20261227T181610Z-halmasuit-production | 6.582704 | 6.803681 | 6.824769 |
| 20261228T012535Z-halmasuit-production | 6.599506 | 6.819831 | 6.841161 |
| 20261229T082751Z-halmasuit-production | 6.925042 | 7.146793 | 7.169255 |
| 20261229T083418Z-halmasuit-production | 6.908080 | 7.129058 | 7.152725 |

* Both DRM routes were unset. RM mapped head 0 to root 8192 (0x2000).
  The first commit had `first_core=1 internal=0 owner_changed=1 requested_mask=1`.
  API head 0 kept connector 8192 but moved from hardware mask 1 to 8.
  The old logger reported `dplib`. The masks independently satisfy
  `hw_remap`. No `shutdown_force_all` was recorded. An earlier committed
  internal shutdown would have consumed the first core update.
* The second commit requested mask 2 and enabled 2048 on hardware head 2.
  The second monitor was present throughout. Its earlier detection and
  assessment are real, so disconnecting the cable is a different experiment.
* The CA7D ARMED cache yields 241500 kHz, horizontal visible/sync start/sync
  end/total 2560/2608/2640/2720 (+), vertical 1440/1443/1448/1481 (−),
  59.951 Hz. Invert the one-based conversion in `nvkms-evo.c:6050–6078`.
  The first proposal was 488400 kHz over 2750×1480 at 120 Hz. Older traces
  lack the proposal's sync edges and the boot link rate. The zero-lane
  powerdown rate is a command parameter. Neither it nor the new training
  rate identifies the old signal.
* In the filmed first run the driver interval was 221.496 ms. DP-3's first
  completion was +6.919321 s. The saved optical analysis in
  `hardware-summary.txt` estimates **2.61 s dark on the left**, both dark
  about 2.16 s. No optical duration is inferred for the other runs.

### Unattended December 29 measurements

The signed `d45741a` and `b41515b` one-shots used camera sync, CRC off,
no camera and no login. Both passed greeter cadence and restored generation
935. The first firmware probe skipped twice before obtaining dimensions.
With the revised console selector the second measured **1024×768,
match=1 band=1** at entry (1,222 µs) and before initrd assembly (215 µs).
The older probe did not record the reason. A footer pixel is consistent
with a prompt but does not identify DEL or F12. No screen image was saved.

On both boots the console import registered with first core pending.
The firmware group had guessed link state with zero cached lanes. Two
pre-commit RM readings on 8192 agreed on four lanes at 2.7 Gbit/s each
without FEC. DPLib, head remapping and physical window reassignment all
requested shutdown. The base path detached the last stream with no pending
MST change and no keep-link request. The second boot recorded zero lanes
at +6.939236 s and four at 5.4 Gbit/s at +7.145266 s. The 220.978 ms
command interval measures driver activity. Only the earlier filmed run
provides an optical estimate.

At 8b/10b the old link carries at most 4 × 2700 × 0.8 = **8640 Mbit/s**.
Even counting only active pixels at nominal refresh, uncompressed RGB at
2560×1440 × 120 Hz needs **13271.040 Mbit/s** at the requested ten bits
per channel and **10616.832** at eight. Keeping this link unchanged
cannot deliver either. This bound leaves open an initial flip at the old
refresh and says nothing about panel behavior during a rate change.
The report leaves missing, inconsistent or unsupported inputs unknown.
A result of `not_excluded` still requires driver validation.

Two independent replay results constrain that first flip.

* [First core](nvidia-first-core.md) blanks the boot head under the
  observed owner change. In the synthetic inherited case, mapping still
  zeros the active window's fetch and format allowances.
* [SST transport](nvidia-transport.md) needs coordinated ownership.
  Keeping the same head mask emits no attach. Keeping power through a
  detach still removes video. Transferring only the DPLib group leaves
  NVKMS tracking the firmware owner.

## Trace through 615.78.08

Line numbers refer to pristine `/nix/store/cxd077nd2p5bj0sani78s07kd2dh5s3s-source`.
NVKMS files are in `src/nvidia-modeset/src`, DPLib in `src/common/displayport/src`.

1. `nvAllocCoreChannelEvo` saves VT state and allocates the core.
   `nvkms-rm.c:1228–1356,3496` records a display ID, connector and SOR owner.
   `nvkms-evo.c:5233–5247,4844–4909` resumes DP then assigns a compatible API
   head and active display mask. The boot timing shadow is unpopulated.
   `dp/nvdp-connector-event-sink.cpp:201–215` skips adding a firmware device
   to the normal group. There **is** a console memory import
   (`nvkms-evo.c:9039`, `nvkms-rm.c:4802–4876`) for console restore.
   Registering a surface supplies neither live timings nor a Linux CRTC route.
2. `dp/nvdp-connector.cpp:1026–1086` passes firmware-active, SST for this
   static ID, and `isUefiSystem=false`. The logged `handoff` flag means
   hands-off for an active DDC partner. `ConnectorImpl::resume` clears the
   software link cache and can hold a temporary firmware group. In
   `dp_connectorimpl.cpp:5488–5600` the UEFI branch could seed active lanes,
   rate and FEC after verifying the maximum. The Linux caller never selects
   it. The default provider in `inc/dp_evoadapter.h:59` also supplies a zero
   rate, rejected by `dp_evoadapter.cpp:1769`. On the ordinary firmware branch
   the assessment is guessed. Merely setting the UEFI flag cannot import it.
3. **Earlier possible shutdown.** Device allocation (`nvkms-evo.c:9033`)
   and external `GrabModesetOwnership` (`nvkms.c:976`) enable MST.
   `IsDpSinkMstTransitionNeeded` can select a head awaiting transition or
   requiring an MST policy change. In `nvkms-modeset.c:4579–4641` a nonempty
   selection while core initialization is pending expands to all API heads
   because a retained boot head lacks timings. This differs from the observed
   external first commit.
4. **Decision on the recorded path.** DRM starts with empty CRTC state
   (`kernel-open/nvidia-drm/nvidia-drm-crtc.c:2450–2485,2705–2736`).
   Active, display or mode changes take `KmsSetMode` in
   `src/nvidia-modeset/kapi/src/nvkms-kapi.c:3784–3839`. The separate
   `KmsFlip` branch needs an established route. Ownership change blocks
   `InheritPreviousModesetState` and the proposal starts empty with every
   head marked changed (`nvkms-modeset.c:166,503`). Explicit requests also
   mark the head changed. Validation alone stops before programming.
5. **First destructive head operation on this path.** The incompatible
   pass checks the *current* connector for DPLib independently of timing
   (`nvkms-modeset.c:2464–2488,3336–3466`). `nvEvoDetachConnector`
   (`nvkms-evo.c:287–329`) removes the owner bit and queues blanking, OR
   control and display ID zero. The caller clears the shadow. Even a changed
   head surviving the incompatible pass gets shutdown staging in the main
   pass at line 3500. Deleting the DP check would neither preserve an
   unchanged state nor satisfy resource constraints.
6. **Link teardown follows the head.** `KickoffModesetUpdateState` brackets
   the hardware update with DP pre/post calls. A null target selects the
   firmware group. `dpPostModeset` calls `notifyDetachEnd()` with both
   defaults false. By the last-group decision the stream is already removed.
   With no pending transition or discovery the base path calls
   `powerdownLink` (D3 and zero-lane training, order depends on FEC).
   `update_commit` logs **after** post-processing, explaining its apparent
   order in the journal (`dp_connectorimpl.cpp:4140,4622,4698–4848,5138`).

DPLib has narrower retention mechanisms. `notifyAttachBegin` can transfer a
still-attached firmware group under UEFI assumptions (4277–4326).
`isHeadShutDownNeeded` and `isLinkTrainingNeededForModeset` have no NVKMS
caller here. `bKeepLinkOn` can suppress base-path powerdown for stream
reconfiguration, but NVKMS supplies no such intent. The 128b/132b path
uses a separate MST workaround guard (`dp_connectorimpl2x.cpp:1587–1714`).
Post-assessment keep-alive flags (6306) govern a different powerdown.
Redundant training avoidance (6491) requires compatible active settings,
link health, power, FEC and head constraints. A guessed link can trigger
assessment again. None of these establishes continuous active video.

## Maintaining the lab driver

[The series](../tests/lib/nvidia-series.json) pins the NVIDIA open module
source and orders the patches. The host uses its normal driver package
and overrides only the open kernel module build in a temporary copy of
the lab configuration. No NVIDIA source tree or driver binary is vendored.
The handoff build checks the driver version and fixed-output source path
before applying the CRC and handoff patches. Only the matched image adds
the last group, including the [flip observation](nvidia-recovery.md#ordinary-flip-observation).
The default Halmasuit package has no dependency on these patches.

For a driver update, change the version and source pin together on a lab
branch. Review each changed hunk against the new driver. Run the default
replay below, inspect any offsets even with zero fuzz, build the matched
image and repeat the hardware measurements. Keep the previous pin usable
until the new measurements pass. The replay compares the outputs of
selected driver routines on the same inputs. A behavioral fix needs an
explicit test of the expected difference alongside those controls.

If a fix works, separate the minimal behavior change from the logging
and Gnomon-specific experiments before proposing it upstream. Keep any
downstream opt-in build tied to tested driver releases.

## Local reproduction and decision

The replay prefers the pinned store path above. If it has been collected,
unpack the [official NVIDIA tag](https://github.com/NVIDIA/open-gpu-kernel-modules/releases/tag/615.78.08)
once into a clean directory under `target`.

```sh
mkdir -p target
curl -fL https://codeload.github.com/NVIDIA/open-gpu-kernel-modules/tar.gz/refs/tags/615.78.08 -o target/nvidia.tar.gz
tar -xzf target/nvidia.tar.gz -C target
```

The unpacked tree has NAR hash
`sha256-HBINiOjL0ZJLIAJeNIBYHBnwgUXtNwPPtnFpAI1YwF4=`. The default
recipe verifies that this local copy reproduces the exact fixed-output
store path before running make. It downloads nothing. An explicit
`just lab-nvidia-replay /path/to/trusted/source` checks `version.mk` only.
Both paths build userspace programs one job at a time in a disposable copy.

```sh
just lab-nvidia-replay
just lab-selftest test_timeline.HandoffTest
runs=$HOME/.local/state/halmasuit-lab/runs
just lab-timeline-check "$runs/20261227T000823Z-halmasuit-production" --expect production --handoff --no-write
just lab-timeline-check "$runs/20261229T083418Z-halmasuit-production" --expect greeter-cadence --handoff --no-write
```

The [replay](../tests/hw/nvidia-replay.c) compiles the real private
predicates twice in a disposable local copy and compares results before
and after patching. For the generic single-head allocator, assume four
equally capable free heads. `GetFreeHeads` searches downward and prefers
the fewest sufficient layers (`nvkms-modeset.c:686–722`). It takes no
timing input. The last row varies availability in memory only.

| Offline proposal for API 0 | Hardware mask | Incompatible reasons |
| --- | --- | --- |
| Observed overlap modeled with one shared window bit | 1 → 8 | dplib, hw_remap, phywin_reassigned |
| First request without overlap | 1 → 8 | dplib, hw_remap |
| Primary only, exact cached raster | 1 → 8 | dplib, hw_remap |
| Same raster, only head 0 available | 1 → 1 | dplib |

These are predicate results. The replay assumes an accepted proposal and
does not validate EDID, predict the real allocation, execute RM/GSP or
measure wire sync. Even the favorable row requires a separate shutdown.
A 60 Hz comparison would retain that dependency and still require a later
120 Hz transition. No assignment, driver policy or desktop change is proposed.

## First-flip import experiment

**The recorded first core update blocks a direct flip.** Even supplying
a matching active route to KAPI cannot complete takeover with this driver.
The [offline prototype](../tests/hw/nvidia-boot-import.h) and
[decision tests](../tests/hw/nvidia-import.c) run with the same replay
command on pristine and lab-patched sources. Neither ships in the driver.

* `EvoInitHwHeadMultiTileConfigCA` already imports tile and physical window
  masks from ARMED at `nvkms-evo.c:5223`, before DP resume. The replay runs
  it on ordinary memory. The prototype checks that mapping, API and hardware
  head 0, one static root, SOR ownership and protocol against RM replies
  and CA7D words. It requires a single tile, two windows, unscaled progressive
  RGB8 and exact agreement between ARMED, independent wire timing and the
  requested mode. A 1024×768 input scaled to 1440p would fail this experiment.
* The transport check compares RM transmitter and sink settings, lane health,
  alignment, power, coding, firmware and policy maxima, and a necessary
  payload bound. Only enhanced 8b/10b SST without DSC or FEC is modeled.
  A common observation epoch, successful reads, stable topology, validated
  mode and resources, native DP group and usable window state are explicit
  **synthetic inputs**. No code here obtains or certifies them on a GPU.
  The replay derives no boot rate from subsequent training.
* `stageBootRoute` requires the same external owner, the driver's
  `InheritPreviousModesetState` and an initialized core. It builds detached
  timing, route, resource and transport state. A failed check leaves the
  destination untouched. In the initialized control the replay copies the
  timing into both private shadows and calls
  `InitNVProposedModeSetStateOneApiHead`. The DRM delta is modeled from
  an empty or inherited CRTC. NVIDIA's `ApplyModeSetConfig`, `KmsSetMode`
  and `KmsFlip` generate the actual requests. The ioctl stub inspects the
  command and payload and always returns failure.

| Replay input | Observed decision |
| --- | --- |
| Recorded 488400 kHz target, incomplete old state | Fall back to SET_MODE |
| Complete synthetic match with pending core or owner change | Reject import, retain SET_MODE |
| Separate surface-only request with core pending | KAPI selects FLIP, `nvFlipEvo` returns INVALID_PARAMS for both validation and commit |
| Initialized synthetic match at 241500 or 488400 kHz | FLIP request with replacement surface, no completion simulated |
| Unsupported synchronized HDR change or invalid syncpoint | SET_MODE for HDR change, invalid commit rejected before ioctl |

The 120 Hz control uses invented sync edges. Both controls assume native
ownership already exists. No test clears a pending flag to enable a flip.
The ordinary no-headSurface path goes from `nvkms.c:2688` through
`nvkms-headsurface-ioctl.c:512` to `nvkms-flip.c:558–573`. The replay
calls that last function directly with KAPI's request and aborts if it
reaches the work area allocation. The guard precedes permission and plane
validation. Core allocation sets the flag at `nvkms-evo.c:5185`. Only a
committed modeset consumes it at `nvkms-modeset.c:4304–4312`, initializing
window mapping and entering the normal shutdown passes. The owner-change
flag clears at line 4340. A successful KAPI dispatch alone proves no flip.

### Missing integration

`NV0073_CTRL_CMD_DP_GET_LINK_CONFIG` (0x731360) returns transmitter lanes,
rate and FEC for one root. See `src/common/sdk/nvidia/inc/ctrl/ctrl0073/ctrl0073dp.h:1290–1330`.
The export at `src/nvidia/generated/g_disp_objs_nvoc.c:5272–5285` has
flags 0x44, including `RMCTRL_FLAGS_ROUTE_TO_PHYSICAL` (0x40). In GSP
offload mode `src/nvidia/src/kernel/rmapi/resource.c:254–298` forwards it
through `NV_RM_RPC_CONTROL`. The tree lacks the physical implementation.
That reply supplies neither a coherent stream and window snapshot nor a
handoff of firmware group ownership. The open code also independently
requires the first core transition above.

**Next integration action** — establish with NVIDIA whether an RM-supported
first core update can preserve the live CA7D window, timing and SST stream
while transferring ownership. Start at `nvkms-evo.c:5223` and DP resume,
before MST policy can trigger shutdown. Require a coherent snapshot and a
validated native group, surface, window and bandwidth state before exposing
the same route to DRM. Keep the stock path on any uncertainty. A real
integration must preserve both validation and commit checks, and still
demonstrate the refresh transition and second head through dual 120 Hz.

## Hardware evidence still needed

See [the validation probe](nvidia-validation.md) for per-link candidate
checks and whole-request results from the lab driver.

The existing opt-in lab stack now distinguishes `boot_api_head`,
`firmware_link`, `boot_mst_check`, `console_import`, the first triggering
head in a committed KAPI request, all independent `shutdown_reason` hits,
`head_detach`, `dp_pre` and `detach_end`. The last two bracket the update.
`rm_link` observes existing GET_LINK_CONFIG calls. Zero cached lanes can
mean missing state. The [report](../tests/hw/nvidia_handoff.py) joins one
static firmware root, distinguishes logged and mask-derived reasons and
compares clock, totals, sync, blanking and polarity. Missing records stay
unknown. Inspect the raw reset, assessment, fallback and training results
too. No additional RM/AUX reads, polling, flip logging or training overrides.

**Next decisive hardware question.** Can a driver with verified live-state
import expose the boot route and complete a replacement flip without
ALLOW_MODESET while the panel stays lit and a DP analyzer sees continuous
active video? First establish the firmware transport and timing. Only if
that passes, isolate enabling the second head and changing refresh. Count
every gap through dual 120 Hz. A new powerdown or dark interval fails the
goal. Keep the one-shot rollback, camera pulse, CRC off and normal
validation, retraining and fallback. The offline probes do not modify the running driver.
