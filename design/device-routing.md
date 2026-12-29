# Device routing across fast user switches

Proposed release design. The [initial seat experiment](seat-handoff.md)
and the follow-up playback VM inform this plan. The current single-login
path remains available during development.

## What the prototype established

The follow-up on `71ebe9a` used two real PAM logins, one emulated USB
sound card and two continuously running PipeWire players. It automated
selection, measured 22 windows of QEMU output, checked PCM closure and
preserved the original windows through switching and reconnects. All 37
audited frames passed. Ordinary lock kept playing. With both users parked,
the output went silent. Restarting the device service left it silent until
a new broker instance. No microphone was routed.

The fixture assigned a whole virtual USB controller to a second seat,
changed the system sound access rules and used fixed ALSA card numbers.
Its Python adapter ran a recording subprocess on the user's playback mix.
Keep these choices in the fixture. They do not establish physical latency,
support for a particular machine or a requirement for a second seat.

The [integrated VM comparison](seat-topology.md) now covers the combined
recovery case below in both configurations, using the same native login
adapter and device monitor. The [native output service](seat-playback-lab.md#native-output-path)
now owns the playback hardware in both lab configurations. It uses direct
ALSA for the lab's single eligible device. Desktop volume policy, multiple
outputs and profile selection still need a provider that implements them.

## What applications and users should observe

| Event | Required behavior |
| --- | --- |
| First login or return | Fresh broker authorization and the corresponding visible desktop must agree before routing. A PAM result, a hotplug event or a logind activation alone cannot select a recipient. |
| Change nested compositor within a login | Preserve the user's streams and device choices. |
| Ordinary lock | Keep the current playback by default. Decide capture separately. Proposed default is to suspend capture while locked. |
| Switch users | Cover the display, withdraw the old route, discard pending buffers and confirm cutoff before admitting another user. Preserve parked applications and their private graphs. |
| Cancel, failed authentication or delayed first frame | Keep the protected display. Never infer a return to the previous login from cancellation. |
| Reconnect or change profile | Resolve the current endpoint and reevaluate policy for the current login. Never revive an earlier grant. |
| Service failure | Keep the display, input and authentication responsive. Require evidence of cutoff before completing a switch. Recover audio without a logout or broker restart. |
| Logout | Retire that login's grants even if another process with the same UID stays alive. |

## Separate responsibilities

* **Identity and lifetime.** The existing session broker owns PAM and
  associates a fresh authorization with a live login. Keep media data,
  device enumeration and provider policy out of this privileged process.
  Independently review the lab's new broker channel and descriptor
  lifetimes before merging anything into the default build.
* **Presentation.** Halmasuit retains DRM, display continuity and normal
  keyboard and pointer routing. It reports presentation or withdrawal for
  the particular authorization asynchronously. The renderer cannot choose
  a UID or open audio hardware. Document the trust placed in its presentation
  signal. Maintain the existing display swap conditions.
* **Routing.** A confined service coordinates the authorized login and
  the media provider. Route state belongs to a physical seat, a live login
  and a particular activation. Device identity and connection lifetime are
  separate. A new connection cannot inherit an old open handle. Use
  event-driven changes with reconciliation after missed events or restarts.
  Prevent two providers from owning the same endpoint. Account for queued
  data in both directions.
* **Applications.** Preserve each user's PipeWire graph and standard
  application interfaces. Keep users out of one another's graphs and
  keep physical handles on the trusted side. Ordinary processes sharing
  a UID can share a user graph. Document that boundary. Multiple desktops
  within one login are not independent security domains.
* **Policy and packaging.** Use normal device discovery, profiles, user
  preferences and system policy. Keep hardware quirks, endpoint names,
  connector numbers, mixer defaults and distribution paths out of the
  protocol. Ship the first integration via NixOS, with documented service
  interfaces and dependencies that another distribution can package.

## Implementation order

1. **Specify and test the handoff independently of the provider.** Extract
   the existing VM's assertions into reusable helpers. Define how to reject
   stale acknowledgements and how to recover when a service dies mid-switch.
   A new service instance needs fresh authorization for the current visible
   login. If the participants disagree, stay silent and require a confirmed
   return. A timeout cannot establish cutoff. Test a stopped service as
   well as a crashed one. Preserve the greeter and recovery path.
2. **Decide the minimum system integration.** Compare the working non-VT
   peripheral seat against mediated audio on the existing seat topology
   using the same assertions. Check real logind session state, device
   access, desktop authorization and suspend/resume. Retain a separate seat
   only where it provides a demonstrated benefit. Avoid blanket udev rule
   replacements. If the host cannot enforce exclusive routing, report the
   limitation and offer single-login operation before enabling switching.
3. **Build a native playback path.** Evaluate a confined PipeWire and
   WirePlumber hardware instance with restricted per-login connections
   against the lab adapter. Preserve volume, mute, profile selection,
   default-device changes and idle suspension. Test backpressure, clocks,
   underruns and recovery. Compare end-to-end latency, CPU, wakeups and
   sustained playback with the same machine's stock PipeWire session.
   Keep the simplest implementation that passes the ownership and performance
   tests. Do not require a custom system mixer or a fixed stream format.
4. **Cover [device churn and capture](device-classes.md).** Exercise no devices, onboard audio,
   USB, HDMI/DP, competing outputs, reordered devices, indistinguishable
   replacements and Bluetooth profile changes. Add a distinct capture
   permission and prove a parked user receives no new samples, including
   buffered data from another login. Cover the microphone and monitor
   sources separately. Test cameras, screen sharing and controllers with
   their own mechanisms. Never infer that a playback test covers them.
5. **Package and qualify.** Document supported combinations and behavior
   on unsupported systems. Test install, upgrade, disabling and recovery.
   Use existing VM gates for iteration and one integrated sweep on the
   candidate. Keep `login-flash` unchanged. Use physical tests for latency,
   audible tails, suspend, radio reconnects and actual device routing.
   Record behavior on machines with different hardware and a clean
   installation without the developer's configuration. Keep host-specific
   checks in the lab inventory.

## First release decision

An opt-in playback preview can ship earlier if limitations are explicit.
For a general fast-switch release, verify every enabled device class has an
enforceable ownership and recovery policy. Do not silently disable everyday
microphones, grant parked sessions direct hardware access or advertise
unsupported combinations. The first decisive test is recovery with two
live users while the selected output is unplugged, renumbered and the
routing service is restarted. Require correct sound, no cross-user samples,
the original windows, a responsive display and no new login.
