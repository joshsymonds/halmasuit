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

The next offline test should distinguish a verified current stream
from an assessed maximum. Scope the evidence to one ownership transfer,
expire it on a topology or status change, and keep normal assessment for
any later change of mode. A live attempt still needs fresh alignment,
the [synchronized console binding](nvidia-ownership.md) and a recovery
path for failed completion. Leave the ordinary guess guard intact.
