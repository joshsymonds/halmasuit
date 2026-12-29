# Device ownership beyond playback

**Implemented in the [seat lab](seat-playback-lab.md).** The login adapter
monitors its own private PipeWire sink to send playback to the output
service. The service has no microphone access. The
[`Resolver`](../crates/halmasuit-devices/src/lib.rs) tracks playback
selection continuity. Its token carries no authorization.

**Proposed for fast switching.** Extend [device routing](device-routing.md)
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
