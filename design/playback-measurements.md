# Local playback comparison

No hardware results yet. Use a provisioned playback-only test system
with a single USB DAC and a line load. Keep headphones and speakers
disconnected. The observer only reads process and PCM status. The
[seat lab](seat-playback-lab.md) uses emulated devices. Its hardware
matches cannot provision this host.

## Pair the runs

Use one foreground login. Start with a paired stock and native run
on the same hardware. For repeats, reverse the order to check for drift.
Save each arm in a fresh local run directory with boot ID, revisions, kernel,
power profile, PipeWire and WirePlumber versions, RT policy, USB port,
DAC ID, volume, graph rate and quantum, ALSA hw_params and background load.
Keep these fixed where possible. Record any negotiated differences.

* Stock uses the normal user PipeWire hardware sink and WirePlumber.
* Native uses that login's private sink, its in-session `halmasuit-audio`
  and `seat-playback.service` running `halmasuit-output` as sole PCM owner.
  Confirm with `wpctl status`, the service MainPID and PCM status. Exclude
  fallback sinks, extra streams and duplicate DAC IDs.

Use the [VM tone](../tests/lab-seat-playback.nix) with a finite source
so no generator runs during measurement. Prepare the same 180 s file
once in a fresh lab directory and use its checksum across both arms.

```sh
python3 - <<'PY'
import math, struct
block = b"".join(struct.pack("<hh", n, n) for n in
                 (int(12000 * math.sin(math.tau * 440 * i / 48000)) for i in range(4800)))
with open("tone.raw", "xb") as f:
    for _ in range(1800):
        f.write(block)
PY
sha256sum tone.raw
```

The [observer](../tests/hw/playback_metrics.py) only reads local procfs.
Run from the lab login with existing read access. Set `card` to the unique
stable ID in `/proc/asound/<ID>/pcm0p/sub0/status`, independent of card
number. Check the physical identity again on replug. These Bash examples
assume a fresh working directory with the tone and `repo` set to the checkout.

```bash
observe=(python3 -B "$repo/tests/hw/playback_metrics.py" --card "$card"
    --pipewire "$(systemctl --user show -p MainPID --value pipewire.service)"
    --wireplumber "$(systemctl --user show -p MainPID --value wireplumber.service)")
# Choose exactly one arm for this boot.
arm=(--arm stock)
# arm=(--arm native --adapter "$(pgrep -u "$UID" -x halmasuit-audio)"
#      --output "$(systemctl show -p MainPID --value seat-playback.service)")

sleep 30
"${observe[@]}" "${arm[@]}" idle > idle.json
pw-play --raw --format s16 --rate 48000 --channels 2 - < tone.raw &
player=$!
sleep 10
"${observe[@]}" "${arm[@]}" play --player "$player" > play.json
"${observe[@]}" "${arm[@]}" replug --player "$player" > replug.json
wait "$player"
```

Inspect each exit status and keep stderr and failed trials. Verify the
listed PIDs before each trial. Use `pw-top -b -n 2` before and after play
to save graph settings and per-node ERR deltas. Also check the boot's
service and user journals for underruns, drops, disconnects and restarts.
Keep node resets separate. Repeat play with `--seconds 600` and a longer
file for sustained load. Check line continuity independently. Silent
output, missing counters or changed routing invalidate a cost comparison.

## Reading the numbers

Each steady window defaults to 60 s. Normalize by measured monotonic
`elapsed_ns`. Check both `scan_ns` values for sampling skew. Sum
`runtime_ns` across roles and divide by seconds and 1e6 for CPU ms/s.
Report the player separately and show the total with and without it.
Compare paired differences and publish all runs, median and range.

* As in the [adapter trial](native-playback.md), runtime and timeslices
  sum task schedstat deltas once per thread. 100% means one busy core.
  Timeslices are a scheduling proxy. Actual wakeups need a separate
  scheduler trace. Run queue wait is null without enabled accounting.
* `process_cpu_ms` separately cross-checks user plus system ticks from
  process stat, including departed threads and excluding children. Never
  add it to runtime. Reject large discrepancies beyond tick and scan
  uncertainty. Endpoint checks reject visible thread churn but can miss
  short-lived tasks and stalls. Totals omit IRQs and unlisted processes.
* At the replug prompt disconnect for two seconds and reconnect to the
  same port. Keep the player running. The observer polls every 20 ms
  plus read and scheduling time. It brackets disappearance, status file
  return and RUNNING on the monotonic clock, then requires pointer movement.
  `present_to_running_ns` bounds the observed recovery excluding the unplug
  interval. Count timeouts, wrong owners, PID changes and missing audio as
  failures. A timeout returns JSON and exit 1. Repeat on fresh streams.
  This checks kernel progress only. For service replacement, use the
  [separate recovery scenario](../tests/seat/README.md) and preserve its
  identity, grant, silence and player checks.

## Physical latency and cutoff

Run separately on the same playback-only rig. Use a hardware trigger
that sends a USB HID event and a simultaneous reference edge. Record
that edge and the loaded DAC line output on two channels of one external
scope at ≥100 ksample/s per channel. Feed the same edge to both channels
first to measure skew. Check for clipping and record the noise floor,
sample rate, trigger settings and calibration traces.

Use the same local test client on both boots. On each event enqueue a
short known burst into an already streaming silent graph. Repeat separately
from suspended idle with the same idle interval. Vary trigger phase across
at least 100 trials per condition. Predefine onset, for example the first
crossing of 10% of calibrated peak followed by a matching burst within
5 ms. Verify the threshold clears background noise. Save raw traces,
misses, median, p95, maximum and timing uncertainty including trigger
skew. Report HID-to-line latency, including input and client scheduling.
This requires external equipment and a trigger-capable client.

For switching, use the [two login tones](../tests/seat/audio.py) and a
photodiode on the cover patch as the scope reference. Measure the last
outgoing signal and first incoming signal relative to visible cover.
Calibrate a detection floor per tone and report window resolution.
Preserve any overlap or residual tail. Keep these observations separate
from software cutoff acknowledgements, PCM closure and VM WAV checks.
