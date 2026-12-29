# Keep the physical seat. Mediate playback for seatless logins.

**Decision after the paired VM run.** Keep Halmasuit on the home VT with
DRM and input on seat0. For the fast-switch experiment, keep the two
nested PAM logins seatless with VT number zero. A confined unprivileged
service owns output and accepts a private route from the presented login.
Keep ordinary single-login seat0 as the shipping default and fallback.

A peripheral seat buys real desktop integration. It can give a session local
status in polkit and select a user for WirePlumber. Those signals can lead
presentation, outlive parking or change independently. Neither is needed
to identify the broker's login or to open a device as the output owner.
Do **not** put seat creation, activation, a particular media graph or an
ALSA identifier in the generic handoff contract.

**Privileged surface.** Both test arms use
the supplied `seat-lab` build, including its [review-required broker channel
and descriptor transfers](seat-playback-lab.md#privileged-boundary-for-independent-review).
Only the control arm inserts the VM's `pam_env` seat assignment. Neither adds
a polkit rule, group grant to a user, capability or PAM consumer.

## P9 Device access across user switches

At `dff6b38`, parking a desktop withdrew input but could leave the old
login using a previously opened audio or camera descriptor. The finding
concerned device lifetime. No cross-UID Wayland access was demonstrated.

**Installation.** With `services.halmasuit.fastUserSwitching` enabled,
the NixOS module installs the provider accounts, boot-time restrictions
and per-login playback adapter. Use `nixos-rebuild boot` and reboot to
enter or leave this configuration. A live permission change cannot close
existing descriptors. The module checks for stage-one rules and requires a reboot
when the installed udev rule set changes. Older generations may lack the guard, so reboot when
rolling back too. Keep the supplied udev policy in both boot stages.
An independent privileged device proxy or local rules that restore
private access to hardware would need equivalent enforcement.

* Playback uses a private PipeWire sink in each login. With one eligible
  output no configuration is needed. To pin an output, set
  `services.halmasuit.seatDevices.playback` to `serial:` followed by
  the sound card's udev `ID_ID` when it has a serial number, otherwise
  `port:` followed by `ID_PATH`. An ambiguous or absent selection stays
  silent. The provider accepts stereo 48 kHz S16_LE. Ordinary system lock
  preserves playback. Switching users or logging out retires it.
* Camera and microphone delivery default off. Use
  `services.halmasuit.seatDevices.cameraDevice` for a V4L2 path, preferably
  under `/dev/v4l/by-id/`. Supported cameras provide single-plane
  640×480 YUYV with monotonic timestamps. The provider strips row padding.
* Set `services.halmasuit.seatDevices.microphoneDevice` to a control
  link under `/dev/snd/by-id/` or `/dev/snd/by-path/` followed by
  `:N` for PCM device N. For example, append `:0` for device zero.
  A literal capture path such as `/dev/snd/pcmC0D0c` follows card
  numbering, which can change after replug or reboot. Capture requires
  48 kHz S16_LE mono or stereo with a supported period size. Stereo
  is mixed to mono. The provider never selects a fallback microphone.
* Run `halmasuit-camera` or `halmasuit-microphone` in the original
  PAM session. A process started outside that session cannot request
  capture. Wait for the Halmasuit banner, then press **Ctrl+Alt+Shift+C**
  for camera or **Ctrl+Alt+Shift+M** for microphone. The same chord stops
  that stream. Check the banner disappears. A new request needs fresh
  consent. There is no administrator terminal or automatic reconnect.
* Consent makes a source available to **all apps in that login's PipeWire
  graph**. This is login-wide sharing without per-app portal mediation.
  System lock, user switch, VT departure, suspend and logout withdraw both
  sources. A lock drawn inside a nested desktop alone gives Halmasuit no
  system lock signal. Use the outer system lock for capture cutoff.
* The policy restricts raw sound, V4L2 and media USB access system-wide,
  even with audio/video group membership. Direct ALSA applications have
  no mediated route. It does not isolate unrelated
  device classes or independent privileged services. Bytes already
  delivered to the former user cannot be recalled. Withdrawing playback
  drops the old PCM queue and attempts to advance silence on the same
  hardware. A physical device can still have an audible tail.

**Verification scope.** The installed-module
[fast-switch VM](../tests/halmasuit-fast-switch.nix) exercises two real
PAM logins, denial of direct opens, numbered synthetic camera frames
and dummy ALSA input. It approves each class independently and stops
and reauthorizes the camera while keeping the microphone running.
It stops the outgoing login's adapter and camera reader with their sockets
open until the incoming desktop is live. The lock variant uses a custom
PAM service, switches away from the home VT and back, and separately
stops the camera owner during withdrawal. The greeter must wait for
that process to exit. The other variant uses logind S3 suspend with a
QEMU monitor wake. It checks device closure before kernel sleep and after
wake, kernel suspend counters, monitor events and logind completion.
The Q35 guest uses the KVM clock. With the harness default `acpi_pm`,
resume timings read zero and the guest stalled at the USB root hub.
Changing only the clock in the original S3 configuration let the guest
complete the cycle. This setting applies only to the VM.
The [paired lab runs](seat-playback-lab.md#recovery-validation)
use different device rules for hotplug and failure injection. Lab evidence
alone cannot establish production cutoff or physical device behavior.
Review the [broker channel](seat-playback-lab.md#privileged-boundary-for-independent-review)
and [cutoff criteria](device-classes.md#cutoff-and-recovery) for each class.

### Attended hardware check

Start with `python3 -B tests/hw/seat_preflight.py` on the machine.
It reads device metadata and visible udev aliases without opening a
camera or microphone. Use `--help` for checking configured paths and
comparing port identities after a replug. An unknown state gives no
evidence of closure. See also the [application-driven capture proposal](desktop-capture.md).

Keep a known-good boot entry. Use a spare second account and a quiet
playback stream. Get permission from anyone in view or earshot. No
recording or screenshots are needed. Check the device names with
`ls -l /dev/v4l/by-id /dev/snd/by-id /dev/snd/by-path` and the capture
index in `/proc/asound/pcm` before selecting the devices. Use the
normal desktop polkit configuration. Confirm `systemd-inhibit --list`
shows Halmasuit's sleep delay. Without it logind can suspend before the
protected scene and device cutoff complete. Even with it the delay is
bounded. No policy exception is installed.

1. In A's visible login request both sources. Confirm neither device is
   open before pressing its chord. Approve separately. Verify the source
   names with `wpctl status` and the camera activity light where available.
   Stop camera, leave microphone running, then request camera again.
2. System-lock A. Verify both inputs close while playback continues. Switch
   to B. Check that A's audio stops and B receives neither old source.
   A previously open application must need a new request after return.
3. With consent, suspend while both sources are active. Wake locally and
   check the first visible frame, input focus, sound and camera light.
   Check `journalctl -b -u halmasuit -u seat-mic -u seat-camera -u seat-playback`
   for cutoff. Verify the capture PCMs say `closed` under
   `/proc/asound/card*/pcm*c/sub*/status` and the camera provider has no
   video descriptor. Authenticate again and verify fresh consent is needed.
4. Repeat with a USB disconnect and reconnect. Check that losing one
   input never starts a different microphone or camera. Record the selected
   paths, kernel and device versions, order of events and any audible tail.

## Evidence and support boundary

The [earlier VM series](seat-handoff.md) used the normal sound ACLs.
At `505d3be` one seated user could play after reconnect and neither seatless
user could open the USB control node. At `b0fd35f` and `ebfcbca` a non-VT
seat enabled selected-user opens and six short streams. Returning to A
left B selected until the driver intervened. The silent backend measured
completion. [Gnomon's observation](../PLAN.md#desktop-and-login-continuity)
agrees with the access failure on one machine.

The [integrated replay and recovery checks](seat-playback-lab.md#recovery-validation)
passed with each topology. The seatless run required no logind activation.
Both logins reported active even when neither was visible. The renderer's
presentation and withdrawal signals are essential to route selection.

| Configuration on one physical Linux seat | Raw access and desktop behavior | Disposition |
| --- | --- | --- |
| Ordinary single login on home VT, including multiple desktops in one login | Host seat0 policy and UID ACLs. Ordinary lock may retain playback and capture. | Preserve unchanged. Existing login and lock gates apply. |
| Concurrent seatless logins, stock user PipeWire only | No seat-derived sound grant in the tested setup. Virtual sinks can still work. | Existing switching experiment only. No physical audio guarantee. |
| Concurrent logins on the same occupied VT or one VT per login | Occupied VT rejected for ordinary users. Activating another VT involves console handoff. | Excluded for seamless nested switching. Keep console recovery separate. |
| Non-VT peripheral seat with direct user grants | New opens follow selection. Existing handles can survive. | Reject for isolation, including cooperative release by a user daemon. |
| Non-VT peripheral seat with mediated output | Local sessions, one selected. No raw sound grant. | VM control only. Retain for comparison. |
| Seatless with mediated output, no active seat0 session | Both logins active, neither local to polkit. No raw sound grant. | The installed fast-switch configuration also supports explicitly approved camera and microphone capture. No desktop parity claim. |
| Another active seat0 login, additional physical seats, unverified permissions or missing session/peer APIs | Exclusivity or binding unproven. | Outside preview. Offer single login before enabling. During use retire routes and stay silent on conflict. |

Both mediated arms target x86_64 NixOS, two distinct UIDs, one login each,
`systemLock` and `fastUserSwitching`, a persistent QEMU xHCI controller,
one playback-only USB card and dummy capture. The native login adapter
monitors a private PipeWire sink. The confined output service uses ALSA.
The comparison covers replug, renumbering, service recovery and denial
of direct capture opens. Physical latency, real sleep, microphone and
camera routing, Bluetooth, HDMI and multiple outputs remain unmeasured.
Do not silently remove everyday device functions to enable switching.

## What actually selects a user

Source baseline from [flake.lock](../flake.lock), [nixpkgs
5adc5083](https://github.com/NixOS/nixpkgs/tree/5adc50831c259f87faeb09ddf930d43597197473).
The links below refer to the package source tags checked against the pinned
`systemd.src`, `polkit.src`, `pipewire.src` and `wireplumber.src`. Recheck
the distribution's built rules, policy and enabled plugins on other builds.

* **Registration.** The [module](../nix/module.nix) supplies
  `PAM_TTY=halmasuit` and the [broker](../crates/halmasuit-session/src/session.rs)
  filters seat and VT variables for fast switching. systemd 262
  [rejects an occupied VT](https://github.com/systemd/systemd/blob/v262/src/login/logind-dbus.c#L946-L956).
  [Activation](https://github.com/systemd/systemd/blob/v262/src/login/logind-session.c#L741-L777)
  uses `chvt` on a VT seat and fails with `EOPNOTSUPP` for a seatless login.
  [Both seatless sessions report active](https://github.com/systemd/systemd/blob/v262/src/login/logind-session.c#L1114-L1121),
  even while parked. A login remains identifiable by session ID and leader
  pidfd. Require Linux peer pidfds and [sd_pidfd_get_session](https://github.com/systemd/systemd/blob/v262/man/sd_pid_get_owner_uid.xml#L381-L389)
  (libsystemd 253+ for that API). Never fall back to a bare PID or UID.
* **Peripheral seat.** [Attachment selects immediately](https://github.com/systemd/systemd/blob/v262/src/login/logind-seat.c#L716-L732).
  The lab bridge requests `ActivateSessionOnSeat(self, seat-lab)` on
  presentation. A parked session can request activation too. Parking both
  leaves a selected user. Losing the last master makes this seat
  [eligible for collection](https://github.com/systemd/systemd/blob/v262/src/login/logind-seat.c#L812-L822).
  [Collection](https://github.com/systemd/systemd/blob/v262/src/login/logind.c#L1080-L1088)
  [stops its sessions](https://github.com/systemd/systemd/blob/v262/src/login/logind-seat.c#L628-L661).
  Never anchor login lifetime to a removable headset or dock.
* **Device access.** [udev](https://github.com/systemd/systemd/blob/v262/src/udev/udev-builtin-uaccess.c#L45-L128)
  looks up the active UID of the device's seat for `uaccess`. Also audit
  `xaccess-*`, groups, modes, old ACLs and open descriptors. Seatlessness
  alone enforces no denial. [TakeDevice](https://github.com/systemd/systemd/blob/v262/src/login/logind-session-device.c#L313-L354)
  covers DRM, evdev and hidraw, with seat checks. It cannot recall ordinary
  ALSA or V4L2 opens. Seat ACL updates govern future opens only.

### Desktop authorization and sleep

polkit 127's [systemd monitor](https://github.com/polkit-org/polkit/blob/127/src/polkitbackend/polkitbackendsessionmonitor-systemd.c#L378-L489)
uses seat membership for locality and normally checks activity across the
UID. Sessionless clients can fall back to the UID's display session.
[Implicit authorization](https://github.com/polkit-org/polkit/blob/127/src/polkitbackend/polkitbackendinteractiveauthority.c#L1242-L1277)
uses `allow_any` without locality, even for an active seatless desktop.
`Remote=no` does not confer locality. Extra sessions, retained authorizations,
agents and site rules matter.

Observed noninteractive `pkcheck` results for the desktop processes
from the installed login1 policy for [sleep delay](https://github.com/systemd/systemd/blob/v262/src/login/org.freedesktop.login1.policy#L54-L62),
[session change](https://github.com/systemd/systemd/blob/v262/src/login/org.freedesktop.login1.policy#L405-L413)
and [suspend](https://github.com/systemd/systemd/blob/v262/src/login/org.freedesktop.login1.policy#L267-L297).
0 means allowed and 2 means authentication required.

| Desktop subject | Active / local | inhibit-delay-sleep | chvt | suspend-multiple-sessions |
| --- | --- | --- | --- | --- |
| Either seatless login | yes / no | 0 | 2 | 2 |
| Selected peripheral login, even behind greeter | yes / yes | 0 | 0 | 0 |
| Other peripheral login, no other active session for UID | no / yes | 0 | 0 | 2 |

This is a concrete cost for unmodified desktops. A seatless power menu may
prompt for an administrator or fail without an agent. A peripheral seat
can leave a parked user authorized for power actions. Check actual desktop
agents, storage mounting, network controls, power menus and user services
before claiming compatibility. Never make all Halmasuit users local or
grant broad exceptions. If an essential workflow needs locality, reassess
a stable non-VT seat with **no user devices** as a separate integration.
Require a safe policy for pre-paint, parked and externally selected users
and prove the seat survives hardware churn. Otherwise retain single login.

[Other users' login sessions count](https://github.com/systemd/systemd/blob/v262/src/login/logind-shutdown.c#L27-L43)
for suspend authorization regardless of seat. Inhibitors and hardware
support also affect `CanSuspend`. With system lock enabled the existing
[watcher](../crates/halmasuit/src/system_lock.rs) verifies login1 signals,
parks on sleep, cancels stale conversations and uses a delay inhibitor for
display protection. [Delay is bounded](https://github.com/systemd/systemd/blob/v262/src/login/logind-dbus.c#L2050-L2076).
Fast switching also watches for sleep when system lock is off.
Sleep and VT loss invalidate all three routes even from ordinary lock. The
renderer defers VT release asynchronously during cutoff. Resume requires
fresh authentication and presentation. Hardware validation still needs
real suspend from visible, locked and parked states, including device
change while asleep and lost inhibitor. Check
protected first scanout, key delivery, silence and no stale grant on resume.

### Input and media backends

Keep the [verified DRM lifetime](../RESEARCH.md#probes), [home VT recovery](../ARCHITECTURE.md#vt-switching--the-home-vt-model)
and [seat0-only input opener](../crates/halmasuit/src/seat_input.rs).
[Seat inheritance](https://github.com/systemd/systemd/blob/v262/rules.d/73-seat-late.rules.in#L10-L16)
can move a keyboard or composite HID with a controller. Do not reassign a
USB tree, GPU for HDMI audio or dock for a headset. [Stock rules](https://github.com/systemd/systemd/blob/v262/rules.d/70-uaccess.rules.in)
also cover cameras, joysticks and other nodes. Check raw USB paths and all
interfaces. Every enabled device class needs its own enforceable cutoff,
including portal sessions, already open streams and queued capture data.

* Preserve private user PipeWire graphs. Confine hardware ownership to a
  dedicated account with no capabilities, explicit device allowlist and
  restrictive file permissions. Both arms retain the same **VM-only**
  suppression of sound `uaccess` at its source, root-only defaults and
  owner exceptions for playback and control. ALSA control permits mixer
  operations. Do not export it. For packaging require scoped rules before
  grants, cold-start validation, no stale handles, negative opens across
  hotplug and console changes, and exclusive provider access. A late tag
  removal, group membership or the service's cgroup alone is insufficient.
  Do not ship the VM's replacement of `70-uaccess.rules`.
* PipeWire 1.6.9 [ALSA discovery](https://gitlab.freedesktop.org/pipewire/pipewire/-/blob/1.6.9/spa/plugins/alsa/alsa-udev.c#L690-755)
  checks read/write access to control and **all visible matching PCM and
  compressed nodes**. A denied capture sibling can hide a duplex card
  from the playback provider. Test that case with a restricted device view
  or explicit playback backend. Never expand capture access to make
  discovery work. Keep [unrestricted manager access](https://gitlab.freedesktop.org/pipewire/pipewire/-/blob/1.6.9/src/modules/module-access.c#L51-87)
  private. Expose only the authorized stream, never the hardware graph.
* WirePlumber 0.5.18 [logind monitoring](https://gitlab.freedesktop.org/pipewire/wireplumber/-/blob/0.5.18/modules/module-logind.c#L52-83)
  maps an active UID with zero active seats to `online`. The
  [BlueZ monitor](https://gitlab.freedesktop.org/pipewire/wireplumber/-/blob/0.5.18/src/scripts/monitors/bluez/enumerate-device.lua#L67-92)
  and [MIDI monitor](https://gitlab.freedesktop.org/pipewire/wireplumber/-/blob/0.5.18/src/scripts/monitors/bluez-midi.lua#L144-166)
  follow `active` with the plugin, and can start unconditionally without it.
  Thus neither purely seatless UID normally runs that monitor. Any active
  seat for the UID can change this. The peripheral winner can run it before
  paint or while parked. This is cooperative policy. ALSA denial cannot
  contain [BlueZ transport FDs](https://gitlab.freedesktop.org/pipewire/pipewire/-/blob/1.6.9/spa/plugins/bluez5/bluez5-dbus.c#L4140-4185).
  Keep Bluetooth outside the preview until a single confined owner can
  exclude competing endpoint registrations and transport acquisition.
  Test reconnect, A2DP to headset profile changes, call audio and microphone
  denial independently. Never disable seat monitoring globally.

## Reproduce the comparison

Run `just test-vm-only lab-seat-playback lab-seat-topology`. The
[seatless variant](../tests/lab-seat-topology.nix) extends the peripheral
control using the same [scenario](../tests/seat/scenarios.py). The control
forces logind selection away from the visible desktop and verifies cutoff.
In the seatless run logind refused activation and the correct tone
continued. Killing the adapter then forced cutoff. Its replacement
stayed silent until fresh authentication and presentation.

The broker must bind a fresh attempt to the live PAM generation and pidfd.
The renderer reports presentation and withdrawal asynchronously on that
attempt's latch, with both swap keys on first entry and fresh authentication
on return. It remains trusted for presentation and supplies no identity.
The provider verifies peer UID and exact session, discards queues and
confirms retirement before the next admission. Same-UID processes share
a graph. Bind reconnects to a new device instance and service recovery
to a fresh grant for the still-visible login. A timeout, device arrival,
seat change or service restart cannot grant access.
