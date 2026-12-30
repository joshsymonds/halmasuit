# Can Gnomon keep the link it boots with?

The [console feasibility result](nvidia-ownership.md) covers fetching two
tiles through CA7D. Moving that raster over DisplayPort has a separate
budget. The stock timing search can stop at two lanes at 5.4 Gbit/s
before testing four at 2.7 Gbit/s. Both provide 10.8 Gbit/s raw.
Switching between them changes the physical link. In NVIDIA 615.78.08
the default DP2 `avoidHeadShutdownForLinkConfig` compares configurations
for equality on this direct connection.

## Why the two earlier reads didn't resolve the guess

During discovery, `nvdp-connector-event-sink.cpp` asks DPLib for the
current link to update display properties. `ConnectorImpl::getCurrentLinkConfig`
delegates to the main link. The DP2 adapter asks RM for the current
transmitter configuration. It doesn't assign `activeLinkConfig`.

The firmware import path in `dp_connectorimpl.cpp` also wants the
**maximum assessed** configuration supplied through NVIDIA's UEFI
interface. Linux NVKMS passes false for that interface on Gnomon,
even though the machine booted via EFI. Reading today's link rate
can't establish the highest rate the monitor and cable sustain.
`isLinkTrainingNeededForModeset` independently rejects `linkGuessed`.

Run `just lab-nvidia-replay` with the [pinned source](nvidia-boot-handoff.md).
The Linux fixture reads the current tuple twice and then assigns it
to the active cache in the disposable fixture alone. Training is still
required. The patched run also checks the probe against synthetic
RM and AUX responses, including failed and partial reads, changed
transmitter state, lost lock, a rejected mode and an error carrying
a stale positive answer. The ordinary replay output must match upstream.

## Scope of the hardware observation

Only `--matched` adds [the patch](../tests/lib/nvidia-link-evidence.patch).
It remembers an uncached DP IMP input for 2560×1440 RGB10, 2720×1481
totals at 241.5 MHz, without audio or DSC. At firmware detach on head 0,
connector mask 8192, it checks for one discovered sink on direct SST.
A firmware group can still have no native member.

Two successful RM reads must agree on four lanes at 2.7 Gbit/s, 8b/10b
and FEC off. Between them, three native AUX reads cover DPCD 0x100–102,
0x107–108 and 0x202–203. They check link setup, coding and all four
lanes' clock recovery, equalization and symbol lock. Spread is recorded.
The reads deliberately stop before 0x204 to avoid consuming latched
status. `cached_align` is DPLib's existing value. This leaves fresh
interlane alignment and continuous signal integrity unproven.

Only consistent observations with the matching input issue a separate
`CALCULATE_DP_IMP` on a copy for the inherited tuple. The original
driver never consumes the answer. Read `queried`, `status` and
`possible` together. A missing query or RM error is inconclusive.
The probe neither changes the link nor skips the normal modeset.

## Gnomon on 2026-12-30

Signed Halmasuit lab revision `5793dfb`, host `53df311`, NVIDIA
615.78.08. Run `20261230T210711Z-halmasuit-production`, boot
`0da0b76a-5a0b-4667-b450-992a30d1eff0`. Times use the journal export’s
monotonic clock.

| Seconds | Evidence |
| --- | --- |
| 17.091193 | CA7D accepted fetch 1046 on two tiles. The console surface remained unbound. |
| 17.092957 | Both RM replies reported four lanes at 2.7 Gbit/s, FEC off. DPCD setup was 0x0a 0x84 0x00, spread/coding 0x10 0x01, locks 0x77 0x77. Cached alignment was set. DPLib still marked the link guessed. |
| 17.092958 | DP IMP returned success and possible for this link on head 0, horizontal blank endpoints 2671 and 111, transfer unit 64, watermark 18. |
| 17.130176 | At the end of detach, the DPLib cache still held zero lanes and the guess flag was set. |

**Both budget checks accepted the inherited configuration.** This is
a positive answer for the 59.951 Hz raster at handoff. It does not
extend to the desktop's 120 Hz mode. It also does not establish that
the firmware will accept the first native update with the stream active.
The normal driver still detached the head and retrained.

The first power-down started at 17.130663 s. Assessment ran at four
lanes × 5.4 Gbit/s and the final training completed on **two** lanes
× 5.4 Gbit/s at 17.350472 s. The 219.809 ms interval measures driver
activity. There was no optical measurement. The greeter cadence check
passed on DP-3 at 59.95 flips/s and DP-2 at 120.00 over 32 seconds.

## One handoff using current link evidence

The [userspace replay](../tests/hw/nvidia-inherited.h) tests whether the
observed stream can be represented without claiming the maximum was
assessed. Run `just lab-nvidia-replay` as above. The status controls run
on both source trees. The combined handoff cases run on the instrumented
tree because they use the matched probe. No new code runs on Gnomon.

The fixture starts in the Linux state with a firmware head, no native
member, zero cached lanes, and `linkGuessed` set. It supplies the measured
CA7D budget and simulates the DP IMP answer for the exact RGB10 raster.
It uses the NVIDIA request field assignments and the lab probe on
independent samples before submission and after both completions.
The paired [core and window updates](nvidia-ownership.md) go into inert
buffers. The fixture assumes that the caller serializes removal, that
topology changes are reported, and that ownership can be transferred.

| Outcome | Cases | Checked behavior |
| --- | ---: | --- |
| Success | 1 | Publish the current four-lane configuration and native group together. No training or stream deletion during transfer. |
| Refused before submission | 24 | No core UPDATE. Ordinary detach remains available, including reassessment when a transition is pending. |
| Withheld after submission | 24 | Preserve firmware ownership in software. Keep both objects referenced even when both notification words later say FINISHED. |

The paired rejection cases cover nine changes to the mode, route or
connection, seven link or validation faults, four alignment/status flag
combinations and a failed status read. Split submission, a missing
console and insufficient fetch budget are refused up front. A core
timeout, unfinished window or changed registration blocks publication.
Every attempt consumes its opportunity, including a refusal.

On success the fixture preserves `highestAssessedLC`, `linkGuessed` and
the candidate selected by the ordinary search. NVIDIA's default DP2
comparison accepts the exact current tuple and rejects the equal-bandwidth
two-lane alternative. A later modeset still asks for training, even at
the same timing. For 120 Hz the fixture verifies a single native detach
and the next attach reaching the regular assessment path. It stops before
training. The 120 Hz transition can still interrupt the display.

### What remains unproven

* **Fresh alignment.** The [transport fixture](../tests/hw/nvidia-transport.cpp)
  runs NVIDIA's `isLinkStatusValid` and legacy DPCD parser from
  `dp_configcaps.cpp` with simulated replies. Four locked lanes with
  alignment clear fail. Alignment set alongside a status change or
  adjustment request can pass the driver's basic check, so this experiment
  also requires a quiet status byte. The parser ignores the return from
  `bus.read`. Supplying plausible bytes with an error demonstrates why the
  caller needs independent evidence of a complete read. This is fault
  injection, not an observation of Gnomon's AUX adapter. The physical
  probe still stops at 0x203. A hardware implementation needs to preserve
  the driver's handling of latched events at 0x204.
* **Hardware ownership and recovery.** The replay assumes the physical
  route can be retained through the owner change. It cannot establish
  that RM/GSP accepts the paired submission. The failed cases keep both
  objects held until explicit teardown of the inert fixture. A live
  implementation needs a way to establish that neither channel can still
  reference those objects before releasing them or starting fallback.
  A software timeout or a late FINISHED word cannot establish that.

### Which cleanup path matters on Gnomon?

Two paths in 615.78.08 release the imported console handle. They have
different triggers.

* In `kernel-open/nvidia-drm/nvidia-drm-drv.c:2118–2158`, the
  `framebufferConsoleDisabled` callback is inside the fbdev enablement
  check. It leads through `FramebufferConsoleDisabled` in `nvkms.c` to
  `nvRmUnmapFbConsoleMemory` in `nvkms-rm.c`. That function notifies RM
  that the mapping is no longer needed **before** unregistering the
  surface. Host revision `53df311` sets NVIDIA fbdev to zero in both
  `hosts/gnomon/continuity.nix` and `hosts/gnomon/lab-halmasuit.nix`.
  The restored desktop also reports `N` in
  `/sys/module/nvidia_drm/parameters/fbdev`. This callback is outside
  the tested configuration. Keep fbdev-enabled systems out of scope.
* `nvFreeDevEvo` in `nvkms-evo.c:8739–8774` restores the console and
  unregisters the handle on the last device reference. Both release
  sites pass `skipUpdate=TRUE` to `nvEvoUnregisterSurface`. The null
  decision in the fixture therefore cannot establish a visible null
  flip. In `nvkms-flip.c:524–531`, `nvFlipEvo` documents that this mode
  updates software tracking without issuing UPDATE and assumes satellite
  channels are disabled. An inherited active window needs to be replaced
  or retired before reaching this teardown path.

For recovery, `nvRMSyncEvoChannel` in `nvkms-rm.c:3560–3616` kicks the
channel and waits for methods to drain. The C3 queries used by EVO4
equate IDLE with NO_METHOD_PENDING (`nvkms-evo3.c:6514–6548`). The last
submitted framebuffer can still be displayed. Forcing idle through
`EvoForceIdleSatelliteChannelsWithAccel` only handles windows and can
submit a null flip. Neither operation by itself proves a safe transfer.
The [replacement replay](nvidia-recovery.md) now tests independent
signals for displacement, including when the original core wait
synthesized completion. The hardware timing of those signals is open.
