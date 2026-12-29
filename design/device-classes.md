# Device ownership beyond playback

**Playback in the module and [seat lab](seat-playback-lab.md).** The login adapter
monitors its own private PipeWire sink to send playback to the output
service. The service has no microphone access. The
[`Resolver`](../crates/halmasuit-devices/src/lib.rs) tracks playback
selection continuity. Its token carries no authorization.

**Other device classes.** Extend [device routing](device-routing.md)
with separate grants per class, direction and source. Bind each to the
physical seat, live broker login, visible unlocked activation and current
connection. Require consent for each capture source. Keep physical handles
and management interfaces with the provider. Processes sharing a UID can
still cooperate within their private graph.

| Class | Provider policy |
| --- | --- |
| Microphone | Open only the approved input. Stop capture and discard queued samples on withdrawal. If a headset disappears, leave the laptop mic closed. |
| Monitor capture | Share only the consenting login's selected sink before hardware mixing. Never expose the seat mix or another login's monitor. |
| Bluetooth duplex | One confined owner controls BlueZ endpoint registration and transports. On A2DP ↔ HFP/HSP changes, retire both directions, flush and resolve again. Require a separate mic grant even in duplex. A pinned profile stays silent while missing. |
| Camera | Mediate the selected camera through the login's portal. Stop streaming, retire mapped buffers and close the device before reuse. Deny direct video and raw USB access. |
| Controllers | Proxy gamepad events to the foreground login. Release held buttons, neutralize axes, cancel rumble and reject late feedback on withdrawal. Keep evdev, joystick and hidraw handles private. Leave keyboard and pointer routing intact. |
| Screen sharing | Use the nested desktop's ScreenCast portal for a selected window or output. End the stream on withdrawal or source loss. Never export outer scanout, the greeter, lock UI or another desktop. |

## Cutoff and recovery

Ordinary lock may preserve playback alone. Withdraw the other routes on
lock, and all routes on switch, logout, suspend, VT loss or loss of
authority. Stop producers, sever links and discard pending data in both
directions. Never reuse buffers still mapped by a former recipient.
Already delivered data cannot be recalled.

Keep the cover until each owner acknowledges that withdrawal or the sole
holder's exit is verified. A timeout proves nothing. After service loss,
replug or profile change, reject stale opens and recheck grants against
fresh inventory. Reconnection alone cannot resume capture.

**Required evidence.** Stall A's reader across a switch to B. Inject
distinct samples, frame IDs and controller events before and after cutoff.
Verify neither login receives the other's data, including after restart
or node reuse. Check direct opens fail and A's late rumble requests have
no effect. Keep unsupported classes outside the preview.

## Installed fast-switch capture providers

The [native providers](../crates/halmasuit-output/src/camera.rs) run
as separate accounts. The renderer checks sender credentials against
each provider's account, binds the offered socket to the same peer and
retains its pidfd until withdrawal. Each provider checks client membership
in the broker's original login. A presentation may support multiple
successive requests. Each gets a fresh random challenge. Approval, stop
and completion carry that challenge on the class-specific packet socket.
Completion clears the indicator for that request. Handoff requires the
final withdrawal acknowledgement or observed exit of that provider.

The [microphone](../crates/halmasuit-output/src/camera/mic.rs) checks
the selected link, node identity and ALSA device number, opens capture
only after approval and sends 10 ms mono packets. Closing drops the PCM.
The compositor handles consent without receiving samples or frames.

The service binds the path to a device before requesting approval and
checks the opened node again. Only complete packed YUYV frames with
monotonic V4L2 timestamps after approval and no later than dequeue can
pass. The service checks withdrawal between chunks, abandons slow writes
and tears down streaming, mappings and the descriptor before acknowledging
cutoff. The renderer cannot treat EOF or timeout as success. An interrupted
frame is discarded by the login client. Nothing reconnects a former reader
or renews its consent. See [installation](seat-topology.md#p9-device-access-across-user-switches).

## Two-login camera check

`just test-vm-only lab-seat-topology` exercises camera withdrawal in the
same two real PAM logins as the seatless playback check. This path exists
only in the VM. The [source](../tests/seat/camera-source.c) writes synthetic
frames containing monotonic timestamps to a V4L2 loopback device. The
[provider](../tests/seat/camera.py) runs as a separate user with read-only
access to that device. Only timestamps reach a session. Neither desktop
nor the playback provider should be able to open the device directly.

**Privileged boundary.** The [lab broker](../crates/halmasuit-session/src/broker/playback.rs)
sends a four-byte native-endian UID and two descriptors on a fresh root-only
seqpacket connection. The camera and audio providers share the ability to
send offers to that presentation. The renderer verifies provider
credentials independently for each class. Both services must keep
their physical handles private. The
broker never receives camera requests, opens hardware or parses frames.

The camera provider verifies the login and leader with logind, offers
a distinct stream socket tagged `C` and waits for presentation. The
renderer ignores late camera offers under cover. After presentation,
the provider checks the requester's kernel UID and logind session.
The VM driver stands in for a consent UI. Its separate root connection
must confirm the selected UID and echo a fresh challenge. Ending either
connection withdraws consent. This does not implement a desktop portal
or identify a particular application within the login.

Only then does the provider open the source. It discards frames older
than the grant, copies no pixels into the session and drops notifications
under backpressure. On lock or switch the renderer shuts down its write
half of the camera latch. The provider stops forwarding, closes the
camera and retires its listener before acknowledging on that latch.
The display may be covered immediately. Lock completion and greeter
admission wait for acknowledgement or verified provider exit. Playback
can continue on ordinary lock. A fresh unlock requires new consent.

### Scope of the evidence

The [driver checks](../tests/seat/camera_checks.py) compare timestamps
against consent and across the A → B handoff with A's reader paused.
They also withdraw B's consent while B remains visible. Back on A, a
stopped provider holds its descriptor across the display cover. The
driver requires a pending lock and no new greeter until the provider
continues, then checks descriptor closure and continued playback.
The normal display and keyboard assertions still run.

One integrated run delivered 27, 26 and 26 timestamps across A → B → A.
A's last frame was stamped 23.210 s on the guest monotonic clock. B
approved at 34.816 s and first received a frame stamped 34.845 s.
Resuming A's reader during B's capture yielded no B frames. These are
observations from scripted waits, not camera switching latencies.

This test establishes a withdrawal sequence for a single synthetic
source. It does not exercise physical hotplug identity, hardware frame
buffers shared with applications, portal permissions, a live camera
indicator, real suspend or VT loss. A missing service leaves capture
off. New capture after consent withdrawal currently needs a new
presentation. The physical probe below covers driver handoff separately.

## Physical V4L2 handoff check

[The hardware probe](../tests/hw/camera_handoff.py) exercises the Linux
streaming driver independently of desktop routing. Select a free camera
using its stable by-id capture link. The camera can light up briefly.
The client allocates kernel buffers without mapping them, checks completed
frame sizes and flags, and never reads, saves or transmits pixels.
It does not open the microphone. Run locally with systemd and permission
to launch transient units. The C helper runs under two separate dynamic
UIDs. Each unit's device policy allows only the selected video node beyond
the standard pseudo-devices.

```sh
work=$(mktemp -d)
cc -O2 -Wall -Wextra -Werror tests/hw/camera-owner.c -o "$work/camera-owner"
python3 -B tests/hw/camera_handoff.py "$work/camera-owner" "$camera"
rm "$work/camera-owner"
rmdir "$work"
```

On Gnomon's Logitech HD Pro Webcam C920, both A → B → A trials passed.
The contender saw EBUSY while the other account owned the buffers.
Measured from the release request through receipt of the next valid frame,
including command dispatch and driver startup, the two normal releases
took 805 and 828 ms. Owner exit without STREAMOFF took 892 and 804 ms.
The driver sometimes flagged the first buffer as invalid. The probe
reports that count and requires a nonempty, unflagged frame.

The trial used temporary processes. No desktop was parked. In particular,
Gnomon's desktop account can open video nodes through group membership.
A parked client could reopen a free device under that policy. Keep this
test separate from consent, revocation and cross-login isolation. A
provider that keeps the device open during a switch could avoid the cost of
restarting the camera, but would need to discard frames across the boundary
and respect camera indicators and withdrawal of consent.
