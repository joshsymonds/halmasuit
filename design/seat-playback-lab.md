# USB playback across two logins in a disposable VM

Run `just test-vm-only lab-seat-playback lab-seat-topology` for the
peripheral control and seatless candidate. Both use the `seat-lab` Cargo
feature, VM device rules, a confined output service and a native login
adapter. The [topology comparison](seat-topology.md) explains the choice.
The NixOS fast-switch option now uses the seatless protocol with its own
[production device policy](seat-topology.md#p9-device-access-across-user-switches).
The lab keeps its synthetic hardware, rules and fault injection.

## Privileged boundary for independent review

Review [the broker relay](../crates/halmasuit-session/src/broker.rs)
and [its new output channel](../crates/halmasuit-session/src/broker/playback.rs)
together. The following changes apply to both the lab and installed fast-switch broker.

* The broker maintains one nonblocking SOCK_SEQPACKET connection to the
  fixed PID 1 listener `/run/seat-playback.sock` (root, 0600). Both ends check
  root peer credentials. The broker only publishes. On hangup or send loss
  it reconnects from the existing broker loop, at most once per second.
  It never opens a device, runs an activation command or reads a service
  reply. The forked worker drops all inherited playback descriptors before
  PAM. Shutdown closes control before waiting for any worker.
* Accepted renderer sockets are nonblocking in this profile. The existing
  relay-peer check, PAM account checks, identity floors, group derivation,
  leader exec and reaping are unchanged. The new path uses safe Rust and
  existing SCM_RIGHTS handling. The broker sends one additional ancillary
  descriptor on **Success**. The session protocol and direction of lifecycle
  messages are unchanged. SessionOpened still carries the poll-only pidfd.
* The Success descriptor receives offers for one authentication. The
  broker retains the other end of this nonblocking SOCK_SEQPACKET pair
  and the worker-supplied leader pidfd on the **original attached login**.
  At most two delivery endpoints can coexist per login during an ordinary
  lock and a new authentication. Peer hangup prunes closed endpoints on
  publication or reconnect. Detach and teardown discard all of them.
  The broker enables kernel sender credentials on the receiving end
  before it publishes the delivery descriptor. Each renderer offer must
  match the dedicated account for its class and the peer credentials
  of its attached socket. Cutoff replies must come from that same peer.
  The broker never retains a service latch. The renderer remains trusted
  for presentation and withdrawal. It cannot name a login, UID, seat,
  service, generation or device on this channel.
* **Capture boundary.** On publication the fast-switch broker attempts
  independent connections to the root-only `/run/seat-camera.sock` and
  `/run/seat-mic.sock`. Each configured provider receives the PAM UID,
  presentation delivery endpoint and leader pidfd. The original attached
  login retains these write-only connections until replacement or teardown.
  Failure leaves that class unavailable. Playback recovery never replays
  capture offers. Review the [capture protocol](device-classes.md#installed-fast-switch-capture-providers)
  before enabling physical capture. The Python lab camera uses a separate
  test-only protocol.
* Only the peripheral control inserts pam_env immediately before
  pam_systemd to register `seat-lab` on the existing non-VT PAM path.
  Neither arm adds a PAM consumer, root helper, capability or polkit
  exception. Only fresh peripheral grants request
  [ActivateSessionOnSeat](https://github.com/systemd/systemd/blob/v262/src/login/logind-dbus.c#L1316-L1351)
  as the login user with literal arguments `self` and `seat-lab`.
  A dishonest or late peripheral
  adapter can disrupt selection. It cannot supply an identity to the
  service or authorize playback by claiming success.

### Broker to output service

One ordered connection carries ASCII records of at most 64 bytes. Each
offer gets a new increasing decimal serial within this broker instance.
The original relay ID names one login through teardown.

| Record | Attached descriptors | Effect |
| --- | --- | --- |
| `begin` | none | Supersede unpresented authentication offers. Preserve ordinary lock playback. |
| `offer serial original uid` | delivery socket, leader pidfd | Validated SessionOpened or fresh AuthOk for an attached Opened login. The adapter can request its own selection. |
| `recover serial original uid` | delivery socket, leader pidfd | Revalidate the attached login and **require existing selection** before even offering presentation. |
| `end original` | none | Retire that generation on relay loss or worker completion. Repetition is harmless. |

The service checks leader liveness, `sd_pidfd_get_session`, UID, seat,
service and session state. For recovery the peripheral control requires the
active logind session and UID before offering, on presentation and
through the bridge handshake. The seatless variant verifies a seatless
login and an empty active session on the physical seat. In both cases
the renderer must also present the fresh offer.
A disagreement shuts down delivery for that activation, including the
broker's retained reference. Restoring selection alone cannot revive it.

The service creates a new nonblocking stream pair per offer and sends
`?` with one endpoint to the renderer. A previous instance's reply cannot
arrive on this pair. The renderer arms delivery only at visible promotion,
after both swap keys or restoration of the original login following the
final greeter reply. It can answer a fresh offer while that login remains
visible or owns ordinary lock. It pins the service with SO_PEERPIDFD on
the new stream and sends `+` there. A queued fd from a dead process can
be discarded without losing the next offer. No PAM success, cancellation,
seat change or device reconnect alone can present a route.

## Output ownership and cutoff

The [VM rules](../tests/lab-seat-playback.nix) remove the sound uaccess
assignment at its source. A later TAG removal can leave the original
tag in the device database. In the control arm a persistent QEMU xHCI
controller anchors the non-VT seat. The USB card's control and playback nodes alone belong
to the dedicated output account. ALSA uses the control node to resolve
the card. A second, synthetic capture device stays root-only. Start
from cold boot with this policy. It cannot recall descriptors obtained
under a previous policy. Do not copy these VM hardware matches to a host.

[The native output service](../crates/halmasuit-output/src/main.rs) runs without capabilities,
with a closed device policy allowing ALSA subject to ordinary file
permissions. It is trusted with output and the ability to deny service.
It creates a new listener in its private writable directory on presentation.
Only a matching SO_PEERCRED UID and a connecting process whose peer pidfd
belongs to the exact logind session can claim the route. The listener
and accepted connection are destroyed on withdrawal. The service never
joins a user graph or sends an ALSA descriptor to a client.

[The session adapter](../crates/halmasuit-audio/src/main.rs) starts a
new monitor of the user's private PipeWire playback sink on each activation.
Players can keep running into that sink while parked. The service rechecks
the topology and session before accepting audio and on each dispatch.
Only bounded interleaved S16_LE stereo blocks at 48 kHz
cross the socket. Processes sharing a UID can still contribute to that
UID's mix, and can cooperate or pass descriptors. Session admission does
not provide mutual isolation among such processes.

* **Switch user.** Remove delivery, half-close the current latch, clear
  input and cover the scene. After dropping PCM and destroying the old
  client route the service sends `-` on that exact latch. Only this
  acknowledgement or a readable service pidfd releases cutoff. EOF and
  elapsed time alone prove nothing. The renderer checks asynchronously
  while waiting and still requires the existing output barrier.
* **Ordinary lock.** The current route survives lock and cancelled auth.
  Switching via the lock UI also waits for cutoff. A return stays bound
  to its greeter attempt while waiting. For a new login keep SessionOpened
  pending so a withdrawn first frame cannot trigger a late swap.
* **Failure.** A stopped process can own PCM indefinitely. Keep the cover
  until continuation and acknowledgement or verified exit. On control
  disconnect the service closes routes and forgets its state. Distinct
  recovery offers can reach surviving activations. A dead leader, lost
  selection, lost client or explicit withdrawal retires the activation.
  The provider must keep PCM in the process that creates the latch. A
  surviving helper holding the device would invalidate the pidfd proof.

### Control loss versus retirement

On broker EOF or connection reset the native output service closes the
current PCM, adapter and listener before acknowledging the old latch.
For an eligible pending attempt or a still-selected live login with no
withdrawal or observed client hangup, it drops its local delivery descriptor
without shutting down the shared socket. This lets the broker submit a
new recovery offer on its retained endpoint. The new offer still needs
logind validation and a fresh latch. Normal retirement invalidates delivery
with `SHUT_WR`. A malformed control packet is an error, never a request
for recovery.

The [native regression test](../crates/halmasuit-output/src/route.rs)
checks acknowledgement and subsequent offer delivery over real Unix
sockets. The VM exercises replacement of the service process. A transport
reset with both live processes intact has only component-level coverage.

## Native output path

Build `nix build .#halmasuit-output` for the service alone. PID 1 hands
the service one listening socket. Only a root broker may submit records.
The [receiver](../crates/halmasuit-output/src/control.rs) owns all incoming
descriptors, including on malformed records. A [login](../crates/halmasuit-output/src/login.rs)
requires a live leader, the broker's UID, the expected logind service and
the configured seat placement. The accepted adapter must belong to that
session. A [new stream](../crates/halmasuit-output/src/route.rs) carries
the renderer's confirmation and eventual cutoff for each attempt.

[Hardware output](../crates/halmasuit-output/src/output.rs) uses the Rust
device monitor in the same process. An open must match the pinned hardware
descriptor. A rescan after configuration and a final authorization check
precede the first write. The service requests 60 ms of ALSA buffering and
holds up to 20 ms of incomplete writes. Under sustained backpressure it
sheds the oldest whole frames. Withdrawal discards the client queue and
drops the PCM.

If the stream accepted frames, the service closes it, checks the original
device token and reopens the same verified device for silence only. A
missing device or changed token ends the attempt. The service writes
zeros until ALSA accepts twice the negotiated buffer capacity. At least
one full buffer must then have advanced. The provider handles short
writes, waits for space within a 250 ms budget and drops any remaining
zeros before closing. This can delay its acknowledgement. Only the
provider waits in ALSA.

An integrated seatless run before this change caught a matching-channel
sample (-7469, -7469) at frame 1095958, the first frame after the second
user resumed following the first user's logout. The returning user's
signal requires opposite signs. This differs from a spectral threshold
excursion. The recording proves a stereo mismatch at restart but cannot
locate the queue that retained the sample. The silent tail is intended
to advance downstream playback before the next user is admitted.

The VM now also requires at least one millisecond of actual zero stereo
frames at each normal logout before the WAV clock stops. It still checks
the first samples after reopen and every subsequent frame. One period
of progress was insufficient in the seatless VM, which recorded no
trailing zeros on logout. QEMU 11.1.2's `hw/usb/dev-audio.c` configures
a default 32-packet buffer for the emulated USB device. A single period
can therefore advance without an observable change at the recorder.
This does not establish where the original mismatch originated.

An unplugged device, a forced provider exit or a failed restart can
prevent the silent tail. Acknowledgement proves software cutoff and
closure only. Validate the physical output separately.

With all users parked the service sleeps on the broker socket. During a
route, device and logind changes wake it directly. A one-second fallback
rescan covers delayed udev metadata. Two seconds without PCM packets make
the device eligible for close on the next dispatch. The grant can remain
live. The physical DAC's sleep state and audible tail require measurement.

## Recovery validation

Run `cargo test -p halmasuit-output --features seat-lab` and
`cargo nextest run -p halmasuit-session -p halmasuit --features seat-lab -E 'test(playback)'`.
The Rust tests exercise ancillary transfer, admission predicates and
partial writes. The older Python process fixture remains available with
`python3 -B tests/seat/test_playback.py -v` for protocol comparisons.
Use the VMs for real PAM, logind, PipeWire and emulated hardware.

The Python baseline passed both [seat configurations](seat-topology.md).
The peripheral control passed 14 playback checkpoints and the seatless
variant passed 15, including one after a refused external activation.
Each checkpoint required two stereo windows. Both runs passed all 49
audited display frames and preserved the original logins through switching.

The first native service run passed the seatless comparison. In the
peripheral run the 50 ms window at frames 1278240–1280640 after replug
during lock measured 8439 at 440 Hz and 529 at 880 Hz, above the 500
limit. The original samples were ephemeral. A single synthetic 440 Hz
source with four 1 ms gaps 7 ms apart also failed that limit. This
reproduction establishes an ambiguity in spectral attribution. The
original cause remains undetermined.

The [oracle](../tests/seat/audio.py) now also checks a stereo sign
relationship on every frame, even before the first positive window.
The two players use different signs. Both spectral thresholds and the
zero-sample silence check still apply.

Both native runs passed with the additional identity check. The peripheral
control passed 15 playback checkpoints and the seatless variant passed 16.
Each passed all 49 audited display frames and recovered the original player
after idle and service loss. These are observations from QEMU's digital
output. They leave the earlier anomaly unresolved and do not characterize
physical latency or quality under sustained load.

* Pause the adapter with its player alive. Require the hardware PCM to
  close while the grant remains live. Resume the same adapter and verify
  the tone and unchanged service PID.
* Stop the service during withdrawal. Require the cover to remain until
  verified exit. Keep both players alive, reject a login, unplug the
  headset and occupy its old slot with a root-only loopback card.
* Restart the service, reattach on a different card and cancel a return.
  Require silence, closed PCM and no listener. Fresh authentication and
  promotion restore B alone and then A alone without replacing the broker.
* After A logs out, restore B. Stop the service and its activation socket.
  Check silence and closed PCM. Reopen the socket and require a new
  service PID, fresh offer and confirmation, B alone and normal logout.
  Recovery never requests a seat change.

The [capture harness](../tests/seat/README.md) follows every QEMU WAV
segment through replug. It retains the unread tail across each reopen.

## Evidence and remaining work

The VM reuses the signed fast-switch experiment at `ebfcbca`. It keeps
the window, focus, authentication, swap history, PID and frame assertions.
It measures both signal components in QEMU's WAV output, with live
PipeWire writers, and checks PCM closure separately. The only driver
activation is deliberate interference during a negative test.

### Historical run on 71ebe9a before reconnect support

The red run with direct sound access disabled and no driver selection
timed out waiting for logind to return from B to A. The completed lab
passed with 37 audited frames. The two original pw-play processes stayed
alive across switches. In 22 sampled 200 ms windows across 11 playback
checkpoints the expected frequency component measured 8487–11294 and
the other component 0–58 in signed 16-bit sample units. These are
observations from the test signals, not calibrated acoustic measurements.

| Probe | Observed result |
| --- | --- |
| Hold the first user's bridge back | Same UID outside the session could not claim the idle route. |
| Stop the service during switch | The cover reached scanout. The greeter waited for service continuation and cutoff. |
| Auto-activate B before first paint | Both writers ran while the route was absent and PCM closed. |
| Switch, replug, park both and reject a wrong password | B alone played after replug. Neither played while parked. |
| Restore A, replug, lock, cancel B's successful authentication and replug while locked | A alone played at each checkpoint. |
| Force logind to select B behind A | Output stopped. A's window survived. Fresh PAM restored A's output. |
| Log A out, resume B, stop and restart the service | B played until service loss. Restart did not resurrect audio. |
| Probe direct opens | Both accounts were denied control, playback and capture. The service account was denied capture. |

Silence checks require the listener to be gone and the kernel PCM status
to be closed. After 150 ms for downstream buffering the driver checks
400 ms for appended nonzero samples. A stopped WAV clock can append
nothing. The independent PCM and process checks matter here.

The unchanged `login-flash`, `halmasuit-fast-switch-lock` and
`halmasuit-system-lock` targeted gates passed. The ordinary Rust tests
exercise old latch isolation, detached generations and loss of the
control channel with `--all-features`.

### Remaining boundary work

Review before expanding scope. The lab uses a QEMU USB product match
and checks the opened device against [live discovery](../tests/seat/devices/README.md).
It lacks physical-device provenance, Bluetooth, camera and microphone
routing, and an audited production audio backend. The Rust service
links libsystemd and libasound directly and can drop audio under backpressure. Seat
checks are sampled, so a transient external change between checks may
go unseen. Neither logind selection nor the display latch proves physical
scanout. The cutoff proof covers future writes and the ALSA queue. It
cannot recall samples already downstream in the USB controller or DAC.
Use the [hardware comparison](playback-measurements.md) to measure
physical latency. Review denial of service, hotplug identity, service
recovery and the same-UID trust boundary before deployment.
