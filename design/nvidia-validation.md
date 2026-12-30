# What will Gnomon’s DisplayPort link accept?

The [lab patch](../tests/lib/nvidia-validation.patch) observes existing checks
in NVIDIA 615.78.08. It adds no mode queries, training requests, firmware
commands or writes to hardware. It changes no success or failure decisions.
It runs only in the opt-in handoff driver, never the normal desktop package.
Even an extra validation request could trigger link assessment when DPLib
considers the cached state a guess. This patch makes no such requests.

## Offline result

Run `just lab-nvidia-replay` with the [pinned source](nvidia-boot-handoff.md#local-reproduction-and-decision).
The replay compiles NVIDIA’s single-stream watermark functions and the
original and instrumented `ConnectorImpl::willLinkSupportModeSST`. It
compares results and checks the 64-record limit. The separate KAPI
replay refuses every ioctl and verifies that a failed call cannot look
like an accepted mode.

| Recorded 2560×1440 raster | 4 lanes at 2.7 Gbit/s each | 4 lanes at 5.4 Gbit/s each |
| --- | --- | --- |
| Boot, 241.5 MHz, 59.951 Hz | RGB8 and RGB10 pass | RGB8 and RGB10 pass |
| Desktop, 488.4 MHz, 120 Hz | Both fail | RGB8 and RGB10 pass |

All four combinations of FEC capability and increased watermark limits
agree for each cell and depth. The [fixture](../tests/hw/nvidia-validation.cpp)
uses the recorded pixel clocks, totals and horizontal blanking edges with
synthetic uncompressed RGB, enhanced framing, 8b/10b, FEC off and no
audio. It exercises the base implementation. The separate DP 2.x resource
manager path, panel, link training and physical display are outside this
test. A passing calculation says nothing about whether the first driver
update can [retain the live window](nvidia-first-core.md).

## Reading hardware evidence

`just lab-build-handoff` builds a lab system and UKI on Gnomon. It does
not install them. For an existing recorded run use
`just lab-timeline-check RUN --expect greeter-cadence --handoff --no-write`.
The report retains the raw kernel markers and adds two independent views.

- **SST candidate** records NVIDIA’s answer for a single-stream candidate,
  including its proposed lane count, rate, coding, FEC, color format,
  depth, DSC and audio. `rate_10mbps` counts 10 Mbit/s per lane. `check`
  identifies the base watermark calculation, DP 2.x decision (which can
  be cached), or an early rejection. Candidates can differ from the
  active link. Compare with the existing precommit `rm_link` readings.
  At most 64 samples per connector instance are logged for 2560×1440.
  A missing candidate is untested or unobserved.
- **KMS validate / commit** records the result of a KAPI SET_MODE ioctl
  for each requested active head with one display at 2560×1440. The
  status applies to the whole head mask. Head and display status codes
  are also retained. An ioctl failure yields no valid reply. Flips and
  requests rejected before the ioctl are outside this observation.
  A validation can succeed without a commit. An accepted commit may
  still shut down the link.

Do not pair records by proximity or assume a display ID always equals
the connector root. Use the [boot route and shutdown evidence](nvidia-boot-handoff.md)
to identify the connector. Only a physical measurement can demonstrate
an uninterrupted image through both 120 Hz outputs coming online.

## Gnomon, 2026-12-30

Run `20261230T191033Z-halmasuit-production` used the driver from
`aecf711` and a lab-only XZ initrd (`e3699df`) to fit the ESP. It returned
to generation 946. Use relative times within the driver trace. The change
in initrd compression makes absolute boot times unsuitable for comparison.
There was no camera or login.

The boot connector (8192) had four lanes at 2.7 Gbit/s each, FEC off,
on both RM reads before the first commit. Its cached raster was 59.951 Hz.
The first request was 2560×1440 at 120 Hz on the primary alone.

| Kernel time (s) | Observation on 8192 |
| --- | --- |
| 17.348991 | Last successful KAPI validation before the first commit |
| 17.350410–17.350413 | DPLib, head remapping and window reassignment requested shutdown. Head 0 detached. |
| 17.380636 | Real zero-lane powerdown began |
| 17.537632 | DPLib rejected the 120 Hz, 30-bit candidate at 4 × 2.7 Gbit/s |
| 17.539567–17.601694 | Final 4 × 5.4 Gbit/s train succeeded |
| 17.616130 | RM confirmed the new rate |
| 17.618241 | KAPI reported the first commit succeeded |

The rejection came **after detach**. It explains why the old rate cannot
carry the requested stream. It cannot explain why the driver first tore
down the head. The 221.058 ms from powerdown to successful training is a
driver interval. Visible darkness was unmeasured.

Both connectors rejected 4 × 2.7 and accepted 4 × 5.4 for the 120 Hz
link selection calculation (`depth=30`, DSC off, `format=15` is unknown).
Separate RGB10 checks accepted 59.951 and 120 Hz at 4 × 5.4. All ten KAPI
validations and both commits succeeded at 120 Hz. The greeter cadence
gate passed at 120.00 and 119.45 flips/s.

**At the end of this run** — No 59.951 Hz candidate at 4 × 2.7 appeared in this
trace. The offline calculation supports it. Keeping that stream visible
would also require preserving [head and window ownership](nvidia-first-core.md)
and [the SST attachment](nvidia-transport.md) during the first update.
A successful validation alone cannot establish either.

For future one-shots, Gnomon resets the root subvolume at boot. Temporary
boot file backups must survive both reboots. Use persistent storage such
as a root-only directory under `/persist`, verify the copies, and preserve
the normal default and the runner's free-space reserve.

## Matched timing on Gnomon, 2026-12-30

**Matching the firmware raster still powered down the link.** Keep the normal
desktop at dual 120 Hz. The lab-only `--matched` experiment at signed
`74208af` used host `53df311d` and returned to generation 948. All four
entries, both initrds and the kernel matched their pre-run checksums.
No camera, login or firmware changes. The slower XZ image was confined
to this experiment.

Reproduce with `just lab-build-matched` and, on an idle test machine with
sufficient ESP space, `just lab-run halmasuit-production --matched --display-manager halmasuit.service`.
The [selector](../tests/lib/gnomon-raster.patch) uses a DRM-advertised
mode on DP-3 only and falls back to the preferred mode if absent. Check
the recorded raster independently of the greeter cadence verdict.
Run `just lab-timeline-check RUN --expect greeter-cadence --handoff --no-write`
on `20261230T193612Z-halmasuit-production`.

The primary's first KAPI commit succeeded at 2560×1440, 241.5 MHz,
59.951 Hz. The old and proposed clocks, horizontal and vertical totals,
sync and blanking edges and polarities matched. The old CA7D depth code 5
means 30 bpp 4:4:4. The request was uncompressed RGB10. The secondary
committed at 120 Hz. Greeter cadence passed at 59.95 and 120.00 flips/s.

| Kernel time (s) | Boot connector 8192 |
| --- | --- |
| 17.018131 | First update began with ownership changed, inheritance off, requested mask 1 |
| 17.018332 | Hardware head mask changed from 1 to 8 |
| 17.018337–17.018340 | DPLib, head remap and physical window reassignment required shutdown. Head 0 detached. |
| 17.057131 | Real zero-lane powerdown began. RM subsequently reported zero lanes. |
| 17.121017–17.183026 | Assessment trained four lanes at 5.4 Gbit/s each |
| 17.216525–17.277726 | Final train succeeded with two lanes at 5.4 Gbit/s each |
| 17.300881 | RM confirmed the new configuration |

Powerdown to successful training took **220.595 ms**, compared with
221.058 ms at 120 Hz in the earlier run. These are driver intervals from
one run each. Neither measures panel darkness.

### Why the link changed

Both precommit RM reads returned four lanes at 2.7 Gbit/s each. Two at
5.4 provide the same 8.64 Gbit/s payload with 8b/10b. For equal throughput
`LinkConfiguration::operator<` prefers fewer lanes (`dp_linkconfig.h:633`).
`populateAllDpConfigs` sorts the choices. `getValidLowestLinkConfig`
stops on the first passing candidate (`dp_connectorimpl.cpp:1068,6716`).
The observed search passed at two lanes. **No 4 × 2.7 candidate for
59.951 Hz appeared on hardware.** The recorded rejection at that rate
was for 120 Hz on the previous boot.

The [offline replay](../tests/hw/nvidia-validation.cpp) runs NVIDIA's
sort and selection loop with its base watermark implementation. It
reproduces both selections. Capping the candidates at the firmware
configuration gives 4 × 2.7 at 59.951 Hz and no match at 120 Hz. This
tests a hypothetical ceiling in memory. Changing the sort alone cannot
prevent an earlier detach.

### What can survive the first update

The read-only core cache showed head 0 on tiles 0 and 1. Window 0 had
owner 0, physical mask 3, usage 0x110400, format mask 0x197 and a
1,024-pixel fetch limit. Windows 1–7 had owner 15 (none), physical mask
zero, usage 0x100000, the same format mask and zero fetch. The firmware
reported 1024×768. These limits alone do not identify the visible buffer,
its format or the scaler configuration.

The [core replay](../tests/hw/nvidia-core.c) now exercises those observed
words. Even granting a retained head, initial mapping changes seven idle
window owners while leaving window 0 on head 0. It still stages zero fetch
and zero formats for window 0. Granting a fresh usage request before
UPDATE produces the following results using the driver's real methods
and local IsModePossible (IMP) request builder.

| Synthetic X8R8G8B8 input | Fetch limit from both producers | Format mask |
| --- | ---: | ---: |
| 1024×768 | 1046 | 0x4 |
| 2560×1440 | 2582 | 0x4 |

Even the smaller input exceeds the cached 1024 allowance under NVIDIA's
conservative calculation. The requests agree locally, but the experiment
does not issue an UPDATE or obtain approval from RM. The earlier
[populated-shadow control](nvidia-first-core.md) emits no repair.

The next milestone is one validated proposal that retains head 0, window
0 and the attached SST stream together. It must demonstrate the imported
surface lifetime and a valid allocation before the first UPDATE. The
[transport replay](nvidia-transport.md) still shows separate ownership
in DPLib and NVKMS. Keep normal shutdown on any mismatch. Do not disable
the shutdown predicates or force a link-training skip on hardware.

The [coordinated ownership replay](nvidia-ownership.md) combines those
controls and records the next Gnomon trace, including viewport dimensions
and completion results.
