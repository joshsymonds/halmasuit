# Two-login playback checks

Run `just test-vm-only lab-seat-playback lab-seat-topology` for the
peripheral control and seatless candidate. Both run the combined scenario
with the [same contract](../../design/seat-playback-lab.md). The ordinary
VM suite excludes these experiments. Use the native PipeWire login
adapter and confined Rust output service with in-process device discovery.
The old Python bridge, service and subprocess adapter are reference code
for the earlier experiment. Neither VM launches them for playback.

The seatless candidate adds the [camera check](../../design/device-classes.md#two-login-camera-check)
with the same login and switch sequence. It reuses the Python logind
membership checks in a separate camera service. A loopback producer
writes numbered synthetic frames. The driver checks direct device opens,
a stalled reader, withdrawal of consent, lock with the camera service
stopped and fresh consent after switching. No host camera is attached.

## Selecting a scenario

The base check exposes `playback.scenario` through NixOS test `extend`.

| Scenario | Extra expectation before either user logs out |
| --- | --- |
| `baseline` | Run the shared checks below, including a real PAM success cancelled while the service is stopped. Resume it and require silence. |
| `renumber` | While A plays, unplug the headset, occupy its old ALSA number with a root-only loopback card, then reattach the USB device. Require a different number, denied direct opens and A alone playing. |
| `recovery` | Stop the service and socket while A is visible. Check silence during the outage and A alone after recovery. Park A and stay silent through B's cancelled success and A's held PAM success. Fresh promotion of A must restore 440 Hz. |
| `combined` | Stop dispatch during A's withdrawal, require a new cover and no greeter, then kill the service. Require greeter input, rejected PAM and silence. Restart while unplugged, reattach under a different number and cancel a stale return. Require fresh B playback at 880 Hz, park B and recover A at 440 Hz. |

All variants use the two original sessions, window and leader PIDs,
Wayland endpoints and inodes, player PIDs and broker PID. The positive
recovery checks hold real PAM success before sending StartSession on
that same connection. They check for no listener, closed PCM, silence
and unchanged foreground history during the hold. Promotion must restore
keyboard delivery without another SessionOpened or first frame.

The service must run under the dedicated account with an empty capability
bounding set and no new privileges. Stopping the adapter must release PCM
without ending the route. Resuming it must restore the tone with the same
service and player processes.

All variants keep the initial delayed first paint, same-UID out-of-session
rejection, stopped-service barrier, lock playback, reconnects, unsolicited
selection or client loss, password failure, both logouts, compositor PID
and entire no-flash audit. The final stop/start while B is visible must
restore B alone through a new grant from the same broker.

## Substituting fixtures

The test's `playback.outputCommand` replaces the confined service's
ExecStart. `playback.bridgeCommand` replaces the login adapter after the
existing hold marker. Preserve the independent admission and withdrawal
checks. The seatless fault targets the native adapter process by name.
`playback.seatless` switches registration, discovery and topology probes
together. See `peripheral.nix`, `peripheral.py` and `seatless.py`.

Evaluate all drivers without booting a VM and check the sample oracle locally.

```sh
nix eval --json .#checks.x86_64-linux.lab-seat-playback --apply '
  lab: map (scenario: (lab.extend {
    modules = [ { playback.scenario = scenario; } ];
  }).driver.drvPath) [ "baseline" "renumber" "recovery" "combined" ]'
python3 -B -m unittest discover -s tests/seat
python3 -B -m unittest discover -s tests/seat/devices
```

## Reading a failure

`scenarios.py` drives the Linux contract. `usb.py` owns QEMU commands,
ALSA numbering, access probes and the segmented capture. The test host
loads `wav.c` only into its QEMU process to disable stdio buffering on
`/tmp/seat.wav`. Otherwise part of a write can become visible only on the
next activation. Each reopen gets a new numbered segment because QEMU
truncates the file on reattach. Read through each old segment before
moving on and keep the oracle's pending samples. There is no guest preload.

`audio.py` checks both channels, including waits before positive samples.
The 440 Hz writer sends matching channels. The 880 Hz writer sends the
same magnitude with opposite signs. Check the expected relationship on
every stereo frame with four units of integer rounding tolerance. This
detects short bursts even when a frequency estimate averages them away.
A missing stretch of a single tone can also excite the other frequency
bin. The failure prints whether the stereo relationship held, the zero
count and the largest adjacent step. Keep both checks independent.

The foreign tone must stay below 500 in 50 ms blocks and in the original
200 ms windows. Both channels must exceed 3000 for the intended tone in
two fresh 200 ms windows. During the 150 ms downstream drain only the
outgoing tone is permitted. After that, even one nonzero sample fails
the silence check for at least 400 ms and through the parked interval.
The WAV clock can stop. Check PCM closure and player continuity separately.
For normal logout require at least 48 trailing all-zero stereo frames
before the clock stops. The provider drops queued user audio first,
then writes silence and closes before acknowledging cutoff.
A spectral failure identifies a component and frame range. Establish
its source before attributing it to a user. The test cannot measure
physical scanout, acoustic tails, capture isolation or arbitrary audio.
