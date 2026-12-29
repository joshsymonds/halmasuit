# Native login playback in the seat lab

**This adapter makes no privileged surface changes.** The existing
[lab broker experiment](seat-playback-lab.md) still needs independent
review. This package adds no service, group, device grant, PAM path,
renderer IPC or default login behavior.

## Integration

Build with `nix build .#halmasuit-audio`. In the dev shell run
`cargo test --locked -p halmasuit-audio --features seat-lab`. The
binary requires that feature. PipeWire headers, pkg-config and bindgen
are build dependencies for the optional client. It links libpipewire
and calls logind through zbus. No busctl, recorder or interpreter is
needed by this client. With the locked x86_64-linux dependencies the
runtime closure measured 638 MiB. It adds 2,307,848 bytes of NAR data
over the identical PipeWire package. Remapping Rust source paths avoids
retaining the toolchain through diagnostic strings.

Both [VM variants](../tests/lab-seat-playback.nix) run this binary inside
the login after the hold marker. Starting a separate user unit can lose
the required logind session membership. The Python bridge remains a
comparison fixture. The service sends `=` for seatless operation and
recovery. This greeting requires confirmation without logind activation.

## Lifetime and bounds

* [The lab binary](../crates/halmasuit-audio/src/main.rs) watches the
  service directory and desktop parent pidfd. A parked login waits for
  a filesystem event or exit. The service must create a new listener on
  each grant. A rejected client waits for a new event. Short retries
  cover bind/chmod/listen and user socket startup races.
* Only an exact `+` record starts the fixed
  `ActivateSessionOnSeat("self", "seat-lab")` call. Confirmation follows
  success while the peer and parent still appear live. A withdrawal can
  race the call. The output service still has to authorize every route,
  verify selection and cut off output independently.
* The binary connects to `pipewire-0` in the login's private runtime
  directory, checks the peer UID and hands the connected fd to
  [the monitor](../crates/halmasuit-audio/src/monitor.rs). It requests
  passive sink monitoring, an explicit target, no movement, no fallback
  and no reconnection. These are graph policy requests. Processes of one
  UID can still cooperate or alter their mix. Never rely on this client
  to enforce isolation or identify the user.
* The lab requests S16_LE, FL/FR, 48 kHz and a 480-frame latency hint.
  The negotiated graph quantum can differ. The non-RT process callback
  borrows only the reported chunk, splits it into whole-frame records
  of at most 1,920 bytes and releases the buffer. The socket send buffer
  request is 7,680 bytes. Kernel accounting includes overhead. On
  backpressure the callback drops the unsent remainder without waiting
  or accumulating a retry queue. This can cause audible gaps. Queued
  kernel records can still arrive after a stall on the same connection.
* Withdrawal, parent exit or graph failure tears down the stream and
  connection. Each later grant starts fresh. The service must discard
  the old receiving socket and downstream buffers before acknowledging
  cutoff. The passive monitor sends nothing at idle. The [native provider](seat-playback-lab.md#native-output-path)
  releases PCM after inactivity. Graph failure still needs a fresh grant.

## Isolated measurements

A disposable Bubblewrap namespace on Vermissian had a private /run,
home, PID namespace, bus and /dev without sound devices. A temporary
D-Bus responder checked the literal call arguments. A SOCK_SEQPACKET
receiver checked greeting order, confirmation, packet size, alignment
and channel values. This exercises the actual clients with a synthetic
peer. It does not exercise logind authorization, PAM, the Python hardware
service or physical output.

The comparison used PipeWire 1.6.9, WirePlumber 0.5.18 with the policy
profile, a null sink, no RTKit, 48 kHz and a fixed 1,024-frame quantum.
A raw pw-play source alternated +10000 and -10000 on the left with zero
on the right. After one second of warmup, I sampled eight seconds per
client in native, fixture, fixture, native order. I summed per-thread runtime
and timeslice counts from /proc/PID/task/TID/schedstat and resident
pages from /proc/PID/statm for the adapter and its recorder child if
present. RSS includes shared pages. Timeslices are a scheduling proxy,
not a count of hardware wakeups. Player, graph, receiver and setup costs
are outside these totals.

| Client | CPU ms per 8 s | Timeslices | Active RSS KiB | PCM records per 8 s |
| --- | --- | --- | --- | --- |
| Native | 7.16 / 21.72 | 382 / 377 | 10072 / 10228 | 1126 / 1125 |
| Python + pw-record | 20.78 / 31.08 | 576 / 568 | 41396 / 41584 | 935 / 935 |

After the Nix source path remap, a further eight-second run used
12.67 ms CPU for native and 21.90 ms for the fixture, with 393 and
574 timeslices respectively.

The native runs used one process. The receiver got two 1,920-byte
records and a 256-byte tail per full native quantum. The fixture coalesced some tails
in its pipe. More packets can mean more service work. During two
seconds connected without a player, the native adapter showed zero
timeslices and sent no data in all three runs. The fixture sent 235,
230 and 239 records. With the listener absent for one second, the native
adapter showed zero timeslices and Python showed five in each run.
These short samples vary with scheduling. They establish neither a
speedup guarantee nor device latency.

With the native adapter, pausing reads for 750 ms and resuming delivered
audio again. After another 500 ms stall the receiver closed the route
without draining, replaced the signal magnitude with 20000, and opened a
new route. In the next 400 ms the left channel contained only the new
magnitude and zero, with zero on the right. A separate run cycled 20
activations with a continuous player, recreating the service directory
every fifth cycle. Stopping the private graph closed the next connection.
The [paired VMs](seat-topology.md) separately exercise login, lock,
cutoff and recovery with the confined ALSA fixture.

## Hardware service decision

Keep the first boundary as a fresh, one-way PCM route. A passive
PipeWire monitor removes the recording child and pipe while preserving
each user's application graph. A confined hardware service could feed
a native playback stream into a separate device-owning PipeWire graph.
WirePlumber can then manage profiles, defaults and linking there. Keep
the manager socket and all hardware handles private to the provider.
Use the endpoint worker's current selection and the broker's live grant.
Neither graph discovery nor a new device constitutes authorization.

A second option is to let each authorized login connect directly to
a restricted native socket on the isolated hardware graph. This could
avoid copying PCM through a service socket but exposes native objects,
shared buffers and link policy across the trust boundary. I tested
[PipeWire socket access](https://docs.pipewire.org/page_module_access.html)
and [WirePlumber permission managers](https://pipewire.pages.freedesktop.org/wireplumber/daemon/configuration/access.html)
in a separate null graph with the same versions.

* Marking a second listener `restricted` in `access.socket` resulted in
  `pipewire.access.effective=restricted`. A pw-dump client still saw
  both playback and both monitor ports.
* Matching that access class to a manager with default permissions
  `-`, core `rx`, and `rx` only on playback_FL and playback_FR left just
  those ports visible and no nodes. This is an enumeration result only.
  Names here are synthetic fixtures. It proves neither working playback
  through that listener nor capture isolation.

Before considering direct connections, require server-enforced admission
for one live activation, a trusted link policy limited to playback,
denial of monitor, microphone, metadata and management access, and
forced teardown including lingering objects and shared buffers. Demonstrate
that a stalled client, manager restart or reused object ID cannot restore
a route. With either design, test independent graph clocks, resampling,
volume and mute, negotiated formats, idle suspension, underruns, device
churn and service loss. Measure physical tails and total cost against
stock playback. Require independent cutoff evidence before handoff.
