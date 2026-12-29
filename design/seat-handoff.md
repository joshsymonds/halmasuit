# Reconnecting peripherals when the active login changes

**Keep the display, keyboard and pointer with Halmasuit. Test a second
logind seat for peripherals that should follow the foreground login.**
The VM showed that this works for USB audio discovery and short playback
streams. The remaining problem is enforcing a safe handoff while a device
is in use. Leave Gnomon's [desktop trial](../tests/lib/desktop.patch)
on one seated login until then.

## What changed our recommendation

The original fast-switch profile sets [a non-VT PAM terminal](../nix/module.nix#L1799-L1802)
and [filters seat and VT variables](../crates/halmasuit-session/src/session.rs#L80-L95).
An [active seatless login](https://github.com/systemd/systemd/blob/v262/src/login/logind-session.c#L1027-L1034)
doesn't supply the [active UID for a device's seat](https://github.com/systemd/systemd/blob/v262/src/udev/udev-builtin-uaccess.c#L38-L57).
On Gnomon this left every sound card inaccessible despite running audio services.

We tried three configurations using real PAM and the existing VM drivers.
QEMU added and removed a USB audio device on a persistent virtual USB
controller. The tests checked actual device opens after udev settled.

| Profile | Observation |
| --- | --- |
| One seat0 login | PipeWire played before unplug, after reconnect and after a second reconnect during lock followed by unlock. The other account was denied. Logout blocked new opens. |
| Two seatless logins | Neither account could open the device, including after unplug and reconnect. The original windows survived. |
| Two logins on one non-VT peripheral seat | Only the selected user could open the control node at each checkpoint. Six short raw PCM streams completed through PipeWire with an ALSA default sink. Both sessions had VT number zero. |

The third run used a VM-only PAM environment rule to select `seat-lab`.
The lab tagged the emulated xHCI controller as the seat's master and
assigned the guest's sound devices to that seat. This kept the seat alive
when the last USB sound card disappeared. Do not apply those broad test
rules to a workstation.

New logins activated automatically. After A → B → A, Halmasuit showed A
but logind still selected B. **The VM driver** then activated A's existing
session and checked the seat's active session before probing again.
The sequence played as A, B, B after replug, A, A after replug and B
after A logged out. The failed authentication, focus, window identity,
session teardown, compositor PID and no-flash assertions passed.
The fixture used a silent backend. It proves stream completion and
selection, with no measurement of audible output or live stream migration.

Reproduce from local branch `lab/seat-reconnect-54AqQRXT` based on `71ebe9a`.
Use `just test-vm-only halmasuit-system-lock halmasuit-fast-switch-lock`
at `505d3be` for the two baselines. At `b0fd35f` run just the second gate
for the non-VT access experiment and at `ebfcbca` for playback. These are
lab variants. Keep the existing seatless and single-login gates intact.

## What logind can do

Standard seat0 [rejects concurrent ordinary logins on one VT](https://github.com/systemd/systemd/blob/v262/src/login/logind-dbus.c#L874-L884).
Separate VTs would involve [VT activation](https://github.com/systemd/systemd/blob/v262/src/login/logind-session.c#L682-L715)
and today's [console recovery path](../crates/halmasuit/src/vt_switch.rs#L24-L35)
drops DRM master. The peripheral seat avoids this. It lets udev apply normal
[device-specific access](https://github.com/systemd/systemd/blob/v262/rules.d/70-uaccess.rules.in)
on replug. Keep DRM, console recovery and [raw input](../crates/halmasuit/src/seat_input.rs)
on seat0. Desktop switching within one login needs no seat change.

Two constraints determine the design.

* A non-VT seat [automatically activates a newly attached session](https://github.com/systemd/systemd/blob/v262/src/login/logind-seat.c#L665-L700).
  This can happen before the first frame. Returning to the greeter does
  not itself park the logind session. ACLs apply to the UID, including
  its other processes. An active seat alone cannot authorize unlock.
* Changing an ACL controls new opens. It does not recall an existing
  ALSA or camera descriptor. [Logind device control](https://github.com/systemd/systemd/blob/v262/src/login/logind-session-device.c#L248-L270)
  covers DRM, evdev and hidraw. A user's voluntary release of a microphone
  is insufficient for isolation.

## First implementation brief

1. Turn the experiment into an opt-in VM variant. Move selection out of
   the driver. **Broker security review required.** Bind a logind session
   to the broker's live login generation and PAM-resolved identity. Require
   fresh authentication for [return to a parked login](../crates/halmasuit/src/broker_session.rs#L731-L749).
   Keep lifecycle messages one-way. The renderer cannot select a UID,
   logind session ID or device path. Keep authority out of the render loop.
2. Model lock, switch-user, resume and logout separately. Preserve ordinary
   lock playback. On switch-user, park input and cover all outputs.
   Cut off sensitive routes before accepting greeter input. New display
   promotion still requires session-opened and first nonempty frame.
   Confirm the selected session, reconcile devices already present and
   handle replug, stale events, service loss and failed return. No switch
   of the active VT or release of DRM master.
3. Keep A's stream running across park while B starts a distinct signal.
   Check actual sample ownership, recovery after replug and no capture by
   the parked user. Test the interval before first paint, with both users
   parked, and an unsolicited seat change. If direct access cannot enforce
   cutoff, keep those nodes out of user grants. Test a confined service
   owning the real device with a fresh private PipeWire route per activation.
   Start with playback. Keep microphones and cameras gated until their
   existing streams can be reliably cut off. Do not rely on group grants.
4. Extend by device class. Check USB headsets and controllers that return
   under different node numbers. Verify [WirePlumber's Bluetooth seat policy](https://pipewire.pages.freedesktop.org/wireplumber/daemon/configuration/bluetooth.html)
   separately. Neither Bluetooth reconnection nor physical latency was tested.
   Preserve existing authentication, lock, handover and login-flash gates.
