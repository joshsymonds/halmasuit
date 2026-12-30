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

**Still open** — No 59.951 Hz candidate at 4 × 2.7 appeared in this
trace. The offline calculation supports it. Keeping that stream visible
would also require preserving [head and window ownership](nvidia-first-core.md)
and [the SST attachment](nvidia-transport.md) during the first update.
A successful validation alone cannot establish either.

For future one-shots, Gnomon resets the root subvolume at boot. Temporary
boot file backups must survive both reboots. Use persistent storage such
as a root-only directory under `/persist`, verify the copies, and preserve
the normal default and the runner's free-space reserve.
