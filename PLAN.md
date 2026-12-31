# Halmasuit recovery plan

The [desktop profile](README.md#continuity-on-nixos) starts continuity at
the first Halmasuit frame. On Gnomon we accept the initial blackout
between the Gigabyte logo and native scanout. The
[firmware handoff investigation is parked](design/nvidia-boot-handoff.md#gnomon-decision).

## What we want to see in the lab

Start live Hexrain on the first native frame at the desktop refresh rate.
Keep the same display through disk unlock, login, desktop, logout and
shutdown. One Halmasuit process owns it from early Linux userspace.
On hardware that already preserves the firmware mode, the logo can
optionally dissolve into the shader.

Gnomon is a daily development and gaming machine. Develop on Vermissian and
disposable machines. Reserve a scheduled Gnomon boot for a specific candidate
and a physical question that remains after the other checks.

## Boot and device routing after `71ebe9a`

* [Firmware capture](design/firmware-handoff.md) and [NVIDIA handoff](design/nvidia-boot-handoff.md).
  Keep both Gnomon displays at 2560×1440 and 120 Hz. The retained
  59.951 Hz experiment still flashed and degraded desktop motion.
* [USB playback](design/seat-playback-lab.md) passed the [two seat configurations](design/seat-topology.md)
  with two live players, service loss and a renumbered headset. Continue
  with seatless logins and the [native output owner](design/seat-playback-lab.md#native-output-path).
  Keep the peripheral seat as a control. The [release plan](design/device-routing.md)
  still needs broker review, desktop device policy and physical measurements.
  [Capture and controllers](design/device-classes.md) need separate grants.

## Desktop and login continuity

Gnomon trial `20261227T181610Z-halmasuit-production` reached the desktop
on `46b5e17`. DP-3 and DP-2 matched standalone positions at 120 Hz, but
hosted niri reported synthetic identities. Check the actual panel order
and preserve identity before relying on serial-specific rules. Investigate
a blue square on both panels during boot. Camera sync was disabled.
Hosted Niri built locally from the host's fork at `9655ace` and accepted
the generated KDL. The desktop trial also checks the live configuration
on Gnomon before reboot. Confirm cursor appearance on both panels and
shortcut launches from the installed user profile at the next trial.

The handover VM passed the Niri → Niri → Sway → Niri round trip. It
checks pixels, keyboard delivery, the original window ID and PID, focus
after the second Niri quits, and Sway teardown on primary logout.
The two-user VM checks fresh PAM authentication, a failed return, retained
windows and independent logouts. Both features are opt-in.

Gnomon's `--desktop` trial uses one login at a time. With fast user
switching enabled, seat0 was empty, the login had `TTY=halmasuit` and
no VT, and the user lacked access to the sound devices. Only virtual
sinks appeared. The trial keeps system lock and multiple desktops.
Log out before changing users. Retain the trial's existing unlimited
broker runtime so changing the seat policy does not end a working
desktop after 12 hours. Worker timeouts and idle exit still apply.

The system-lock VM played a short PipeWire stream to an emulated Intel
sound card before lock and after unlock. Only the active account could
open the card, including while locked. Logout prevented new opens.
The handover VM delivered one press and release for every code from
`BTN_LEFT` through `BTN_TASK` to a client inside hosted Niri.
On Gnomon, check the active login with `loginctl seat-status seat0`,
physical sinks with `wpctl status`, playback after unlock and the
mouse's Back and Forward buttons in a browser.

## Daily desktop and gaming performance

Use signed commit `62ae282` as the starting point and fallback for the
first two-monitor trial. Keep one Halmasuit process and one wallpaper
clock from the initramfs through shutdown. Compare hosted and standalone
Niri using the same revision, display modes, driver and workload.

1. **Track presentation end to end.** Associate feedback with the actual
   surface commit and the frame queued on its CRTC. Resolve it once on
   presentation or discard. Carry the output, clock, timestamp, refresh
   and sequence through Niri. Keep callbacks for pacing separate from
   evidence that the buffer reached scanout.
2. **Measure before optimizing.** Exercise both outputs in the handover
   VM. Compare frame intervals, submit-to-presentation time and discards
   with the same client on hosted and standalone Niri. Keep timing runs
   separate from other load. Check login and presentation on the T4
   using virtual KMS. These runs measure the software path. Physical
   input latency and monitor behavior still need a hardware comparison.
3. **Reduce avoidable work.** Trace missed refreshes, extra copies and
   idle redraws. Separate the cost of an animated wallpaper from the
   cost of an unchanged session. Test fullscreen direct scanout with a
   composited fallback for overlays, lock and session changes, keeping
   DRM ownership in Halmasuit. Evaluate VRR on supported outputs.

The hardware targets are less than one refresh interval of additional
input latency, sustained game throughput within 3% of standalone Niri,
comparable p99 frame intervals and independent mixed-refresh displays.
Record raw samples and run-to-run variation. Preserve the existing
login, lock, no-flash and shutdown checks throughout.

### Reproducing the timing measurements

Run `just pacing OUT` with a fresh output directory and an idle host.
The driver runs two guests in sequence. Both use four vCPUs, a single
virtio display and llvmpipe. The standalone Niri test fixture permits
software EGL on that one card. It still drives KMS. The hosted guest
uses Halmasuit's software path and a real broker login. Both display
the same fullscreen SHM client, changing a 64×64 region 120 times.
Each submission waits for the preceding feedback and a frame callback.
This measures a serialized workload. It includes scheduling delay and
startup effects and cannot predict uncapped game throughput.

Compare `native.jsonl` and `hosted.jsonl` with `pacing.json`. Discards
count toward the submission total. Intervals span any discarded frames.
Keep the two-monitor handover VM separate. Its Wayland trace checks
the timestamp, refresh period, sequence and timing flags against the
outer presentation event for each presented sample.

Two serial comparisons on Vermissian with the shared Winit connection
on 2026-12-27 gave these results. Both guests used 1280×800 at 74.994 Hz
on a shared build host. Each row covers 120 presentations and no discards.
The time columns show median / p99 in milliseconds.

| Run | Path | Hz | Frame interval | Submit to present | Present to receipt |
| --- | --- | ---: | ---: | ---: | ---: |
| A | Standalone | 72.80 | 13.69 / 14.55 | 13.15 / 13.99 | 0.48 / 1.31 |
| A | Hosted | 49.05 | 20.65 / 26.55 | 19.70 / 27.64 | 0.87 / 1.84 |
| B | Standalone | 72.94 | 13.72 / 14.71 | 13.16 / 14.02 | 0.47 / 1.40 |
| B | Hosted | 47.97 | 20.94 / 27.45 | 19.91 / 26.41 | 0.94 / 1.84 |

The original private connection left 82 of 120 hosted feedback events
waiting over half a second. With Winit's shared backend and a wakeup
on queue delivery, the longest wait across both runs was 2.15 ms.
The remaining gap is mostly before presentation. Trace render, queue
and flip times separately next. Virtio reported zero for the sequence
number throughout, so verify advancing counters on another KMS driver.

### Demand-driven desktop comparison, 2026-12-28

One paired `just pacing` comparison on Vermissian used the same workload
and mode as above. Each path reported all 120 submissions presented and
zero discards. Values below are median / p99 in milliseconds.

| Code | Path | Frame interval | Submit to present | Present to receipt |
| --- | --- | ---: | ---: | ---: |
| `dfbe5a9` | Standalone | 13.61 / 13.85 | 13.26 / 13.51 | 0.30 / 0.50 |
| Working tree | Standalone | 13.61 / 13.88 | 13.24 / 13.63 | 0.30 / 0.51 |
| `dfbe5a9` | Hosted | 7.32 / 9.24 | 6.98 / 8.89 | 0.30 / 0.51 |
| Working tree | Hosted | 2.17 / 2.59 | 1.88 / 2.35 | 0.26 / 0.35 |

Virtio completed flips faster than the reported 74.994 Hz with sequence
zero. Standalone Niri logged its vblank throttle in both runs. Compare
the hosted rows to each other for this serialized software workload.
The different pacing prevents a native versus hosted speed comparison.
This test does not exercise physical scanout, gaming or a GPU wallpaper
provider.

### Gnomon wallpaper handoff, 2026-12-28

On the `ce92b2c` trial with the `7266c6b` greeter timer, both 120 Hz
outputs flipped normally across the foreground change. DP-2 then went
100 ms between flips, with 63 ms in wallpaper export, and DP-3 went
151 ms. The helper read and wrote 884.736 MB/s each at 30 Hz per head.
The NVIDIA driver advertised linear XRGB8888 for external textures only.
The previous linear-only contract therefore forced a CPU copy.

The new offscreen test passed on Gnomon's RTX 5070 Ti with modifier
`0x0300000000e08014` and stride 10240. Both 2560×1440 views matched
the visible RGB reference at stage 2.5 and 3 of the installed Hexrain
scene. A separate Wayland import on the running hosted Niri returned a
buffer for the same layout, without creating a surface. Neither test
measures interactive performance. See [the hardware recipe](tests/hw/wallpaper-profile.md).

Next, run the matched host and wallpaper helper together. Check fresh
login and parked-session unlock separately, including the first two
seconds after promotion. Verify preallocation, persistent DMA transfers,
steady-state power and flips per head for a visible desktop, an opaque
full-screen client and return to desktop. Compare standalone Niri with
the same workload. The earlier standalone 15% was one device sample.

For the T4, apply `tests/hw/ec2-hosted.patch` in a temporary checkout
of nix-config (tested from `3905c3ee`). Pass that checkout to
`just lab-ec2-run --login --nix-config CHECKOUT`. The patch selects
hosted Niri and starts the same client as labuser. Check the
`halmasuit-timing` records in the second boot journal separately from
the runner's login verdict. Virtual KMS, frame recording and CPU copy
make this a functional check.

### Fullscreen direct scanout

First record Smithay's actual plane assignments and fallback reasons
per output. Its DRM compositor already attempts eligible assignments.
Start with Niri's final EGL buffer. Mark it opaque only while the
entire rendered output is opaque. Advertise scanout formats and
modifiers that the renderer can also import. Keep atomic validation
and a composited fallback for every transition.

Then evaluate forwarding a single untransformed, opaque, fullscreen
application DMA-BUF through Niri. Hold the buffer until scanout
retires it and preserve synchronization across both compositors.
Return to composition for effects, overlays, capture or a software
cursor. Invalidate damage history when switching paths. On lock,
retire pending desktop candidates and verify a protective frame has
reached every output before claiming physical coverage. Keep DRM
master and the animation clock in Halmasuit throughout.

## Step 0 — Make each run answer a question

Use the smallest existing test that observes the change. Extend a scenario
while its VM is already up. Keep real PAM, the login-flash gate and every
frame assertion intact. Run independent checks in parallel where they do
not compete for a timing measurement.

| Question | Existing entry point from the dev shell |
|---|---|
| Does a change to the login check distinguish a real swap from an incomplete trace? | `just lab-timeline-check RUN --expect ec2-login --no-write` or `--expect attended-login` |
| Does the simulated EC2 login wait for both the swap and its recorded frames? | `just lab-selftest test_lab_ec2.RunnerTest.test_login_through_both_boots` |
| Is the no-flash assertion itself behaving correctly? | `just vis-selftest` |
| Do the host tools and Rust workspace pass? | `just check` |
| Can we log in twice, lock, reject a password, unlock and log out under niri? | `just test-vm-only login-flash halmasuit-session-handover` |
| Can we switch between Niri and Sway, park a login, and resume it after another user signs in? | `just test-vm-only halmasuit-session-handover halmasuit-fast-switch` |
| Does a client get the initial xdg configure at the right time, and does niri disconnect on service stop? | `just test-vm-only visual-deferred-configure visual-shutdown-tear-down` |
| Can the shader inherit an active controller without boot artwork? Do the recorded vkms frames show the projected logo, partial dissolve and final wallpaper? | `just test-vm-only visual-wallpaper-event halmasuit-render-node` |
| Does the shader path survive boot, real greeter input and shutdown? | `just test-vm-only visual-phase-b-side-shader visual-shutdown-pivot-survival` |
| Does an integrated revision pass the complete VM suite? | `just test-vm` once at the task boundary. Reuse the Nix results for that revision. |
| Does the candidate work on NVIDIA with the virtual display? | `just lab-ec2-run --login` launches a paid T4 instance from Git HEAD and tears it down. Use a committed candidate and record its nix-config revision too. |

The two login gates answer different questions. `login-flash` compares PIDs
around a broker-launched sleep process in the production guest. Its second
guest checks PID and frame continuity across a painted greeter and a
broker-launched Wayland client. `halmasuit-session-handover` checks
the visible foreground, logind, niri, DMS layers and the frame stream. The
Phase B tests drive DankGreeter but use their own niri launch command.

Journal replay checks the old event stream. It cannot validate new code on
the GPU. A live EC2 login also checks for a writable home and matches frame
IDs in the recording to session renders on each output.
The EC2 runner currently tests rejection and success on **separate boots**.
A same-boot retry remains an open user interaction to exercise with the
existing greeter driver. Check the active input field after rejection before
typing another username.

## Privilege model

Keep the compositor PID, DRM master, presentation loop and shader clock
continuous. Give each other responsibility to the process with the shortest
useful lifetime. The migration started at `e30e398`. See [the architecture](ARCHITECTURE.md#security-analysis).

| Owner | Authority and lifetime |
|---|---|
| Bootstrap | Open the configured display, establish the controlling VT and prepare the initial descriptors. Drop privileges and exec the renderer in the same PID before loading graphics drivers, shaders or clients. |
| Renderer | Own scanout, input delivery and foreground selection through shutdown. Run with empty capability sets, a dedicated UID and GID, and no saved input group. |
| Device access | Supply selected seat devices at startup and on hotplug. Use a device-specific opener with only the access needed for that class of device. |
| Greeter | Run one isolated, unprivileged service per greeter lifetime. PID 1 owns cleanup of the service and its descendants. |
| Session broker | Remain socket-activated. Authorize the relay, own PAM policy, keep one handle through teardown and reap session children. |
| Login session | Run the authenticated desktop with its own display endpoint and login lifetime. The nested compositor and its locker retain desktop lock responsibility. |

The renderer remains trusted with visible content, keystrokes and control of
the display. Removing Linux capabilities does not change that trust. Keep
the password agent separate. Preserve the distinction between a failed
desktop launch, an authenticated session and a session actually on screen.

### Implementation and review boundaries

The rootfs and initrd units run `halmasuit-bootstrap`. It opens DRM, VT
and input devices, sets no-new-privileges, clears groups and capabilities
and execs the renderer in place. Descriptor ownership transfers once
through the exec manifest. The renderer checks all four UID and GID
fields and every capability set on all threads. A separate on-demand
service with the input group handles later keyboards by device number.

For an initrd launch the bootstrap prepares a private mount namespace
and process root. Its live `/run` is shared with the host. Rootfs systemd
publishes `/run/halmasuit-seat-ready` after binding the service sockets.
Review new lazy file loads against this model. The renderer sees the
startup store. Later additions to the host store are outside its view.

The privileged broker no longer accepts `RequestRootFd` or `SpawnGreeter`.
Systemd owns each greeter instance. Its supervisor watches a socket
held only by the renderer. The renderer closes the socket at the two-key
swap. The service manager can finish collecting an old instance while
starting a new one. The broker remains the only PAM consumer and reaper
of the authenticated session.

The renderer tracks `Greeter`, `Starting` and `Visible`. A fresh Wayland
listener follows the lifetime of each login. Broker registration accepts
only the expected path format. The server checks the peer UID and login
ID. A live socket remains accessible to other processes with the same UID.

### Evidence for each change

| Change | Existing gates |
|---|---|
| Greeter ownership | `halmasuit-vm` keeps a live greeter when a session never paints. Check every renderer thread for zero capabilities. `visual-logout-respawn` and `session-r5r6` check cleanup, a fresh greeter and broker idle exit. Exercise renderer failure and stale lifetime closure. |
| Login ownership | `login-flash`, `halmasuit-session-handover` and `session-onehandle` cover real PAM, the swap, repeated login, lock and unlock. The handover checks both retired endpoints. |
| Devices | `halmasuit-initrd-input` and `vt-cooperative-switch` check keyboard replacement and VT restoration. Check all real, effective, saved and filesystem GIDs before and after hotplug. |
| Bootstrap | `initrd-survival`, `visual-phase-b-luks-interactive`, `visual-phase-b-side-shader` and `visual-phase-b-side-video` check prompt input, one PID, shutdown flips and decoder behavior. Observe credentials at first render as well as after the pivot. |

Keep the existing no-flash assertions. Change tests that specify obsolete
authority in the same commit as its removal. Use one implementation per
deployment path. The first hardware question is whether the target GPU
can initialize and continue presenting with the reduced credentials.

## Desktop, preview and boot work

### Recording a full boot

Run `just capture-hexrain RUN OUT [SCENE]` in the dev shell on Vermissian.
`RUN` is a lab run with firmware data. The VM receives the saved logo,
its placement and screen dimensions. `OUT` is a new directory. The default
scene is `~/nix-config/modules/desktop/chrome-hexrain`. The VM uses the
host's render node at `/dev/dri/renderD128` through virgl.

The driver boots a real initrd with a prepared LUKS side volume and types
into the graphical prompt. It opens the live kernel log during boot and
checks that new kernel records arrive before Esc dismisses the window.
It reuses the Phase B login checks, locks and
unlocks DMS, then checks the original PID and DRM flips during shutdown.
`boot.mp4` contains the compositor's recorded frames at their original
timestamps. `python3 -B tests/hw/recording.py OUT` can encode the saved
PNGs again without booting a VM. The recording starts at the compositor's
first queued frame. It cannot show earlier firmware output or monitor sync.

For a nested desktop, select `packages.${system}.niri-hosted` as
`services.halmasuit.niriSession.package` and use
`packages.${system}.dms-hosted` for both the greeter and the user's shell.
Hosted niri maps one transparent parent for input and one synchronized
subsurface per monitor. Once all monitors have buffers, the parent maps
them together. Each subsurface then requests frames on its own output.
Halmasuit supplies the boot-time layout and modes at scale one. It owns
the shader and clock. During lock, niri excludes the workspace and saved
transition textures. While DMS prepares each lock surface, only Halmasuit's
wallpaper shows on that monitor. If the locker dies while locked, niri
retains its opaque failure colour.

### Live kernel output

Enable `services.halmasuit.diagnostic.kernelLog = true;` for a machine
where anyone at the keyboard may read kernel messages, including before
login and while locked. The recording VM enables it. The default is off.

**Ctrl+Alt+K** opens or closes the live tail. **Esc** dismisses it. The
window belongs to Halmasuit and leaves input focus with the underlying
client. **Ctrl+Alt+Shift+Esc** still opens compositor diagnostics.

PID 1 opens a separate read-only handle to `/dev/kmsg` for the compositor
at startup. The descriptor closes on exec. The window shows the most
recent 32 rows of timestamped kernel output, excluding userspace writes
to the ring buffer. It reads only while open, in bounded nonblocking
batches. It requires no shell, journal service, or session broker changes.

### Boot timing

At the root pivot the system bus socket can accept a connection before
the bus daemon is ready. A synchronous D-Bus handshake held the render
thread for most of a 928 ms frame interval in the recording VM. The D-Bus
worker now starts after the UID change and clears its inherited capability
before connecting. Both startup paths grant the compositor account ownership
of the two bus names. The recording driver checks the UID recorded by the
bus against the running compositor for each name.

The integrated recording on Vermissian captured 781 complete frames over
78.2 seconds. The longest interval was 122 ms. The same compositor PID
survived both pivots. The lock check matched keyboard focus, buffer
commit and unlock to the DMS lock surface. The final indexed frame landed
0.36 seconds before guest poweroff. The host QEMU process segfaulted
during teardown after the guest powered off. The MP4 decoded fully and
its timestamps matched the frame index. Physical monitor continuity on
Gnomon is still unverified.

### Desktop usability

The handover VM reproduced a late `/home` mount hiding the directory made
during activation. Setting `neededForBoot = true` on that mount puts it
in place before activation. The test uses a fresh tmpfs, real PAM, niri
and DMS. A key binding appends the current niri socket to a file as Alice.
Logout and a second login happen in the same boot.

This found another failure. On the second login the desktop accepted keys
but the compositor never announced session foreground. The previous first
frame was still latched, and a late session-end event could disarm the next
swap. Each session now owns its own gate, keyed by broker connection.

### Which Wayland server owns each transition?

Login, logout and poweroff are system policy. The protocol checks follow
the objects that change on each display.

| Transition | Evidence |
|---|---|
| Greeter → niri | On Halmasuit's display, match the [xdg-shell](https://wayland.app/protocols/xdg-shell) initial commit, configure serial, acknowledgement and first buffered commit to the same toplevel. Check keyboard and stationary pointer enter. Check both login conditions against the foreground events. |
| Desktop → lock → desktop | On niri's display, match DMS's [session lock](https://wayland.app/protocols/ext-session-lock-v1), lock surface, acknowledgement, first buffer, keyboard enter, `locked` and `unlock_and_destroy`. The outer foreground stays on the same niri. F8 writes a marker before and after the lock, and stays suppressed while locked. Avoid binding printable characters in this fixture. Niri intercepts them even when it suppresses the associated action. |
| Logout → greeter → new desktop | The first session exits cleanly. The next greeter gets keyboard focus. A second PAM login uses a fresh logind session and niri socket. |
| Service stop | The outer server asks the nested client to close. Wait for the connection to end, since the last toplevel can disappear first. |
| Poweroff | The shader VM checks the original PID through the shutdown pivot and completed DRM flips late in poweroff. No new greeter or foreground transition may follow wallpaper takeover. |

The handover VM traces surface, output and focus messages. It checks
the two subsurfaces against the host connector names and coordinates,
then follows keyboard focus across both lock surfaces. It also saves
compositor snapshots before lock, while locked and after unlock. An inner
`locked` event does not tell us whether the outer KMS page flip has
completed. To check that stronger guarantee, correlate the locked frame
with completed scanout on each output. An outer lock would also need
its own input isolation and locker-disconnect handling.

In the December 26 VM run, PID 603 stayed up through both logins and the
lock cycle. All 197 audited frames passed. The service-stop VM observed
the nested Wayland connection close before DRM release. In the separate
shader poweroff VM, PID 109 survived both pivots. All 798 frames audited
before poweroff passed, and completed shutdown flips advanced from 39 to
86 late in poweroff. The virtual display cannot measure monitor link
retraining. The [session captures](https://vermissian.tail82223.ts.net:10018/#session)
show the same DMS window before and after unlock.

For the Gnomon **lab image only**, restore the labuser definition from
`nix-config` revision `a3072d38` in `hosts/gnomon/lab-halmasuit.nix` and set
`fileSystems."/home".neededForBoot = true;` in its common module. The local
patch `target/gnomon-lab-home.patch` was checked against `d93ee93c`. The
normal Gnomon configuration and installed systems are unchanged. Confirm
the actual btrfs mount and the account's home in the eventual hardware run.

### Preview a dissolve locally

Run these from the repository root in the dev shell on Vermissian. The Nix
expression reads the local lab wallpaper setting. It does not build a host
system or contact Gnomon.

```bash
run=~/.local/state/halmasuit-lab/runs/20261107T072747Z-halmasuit
out=target/firmware-preview
mkdir -p "$out"
nix eval --raw "$HOME/nix-config#labSystems.gnomon.halmasuit.config.systemd.services.halmasuit.environment.HALMASUIT_WALLPAPER_CONFIG" \
  --override-input halmasuit "git+file://$PWD" --apply builtins.readFile > "$out/hexrain.json"
just preview "$run" "$out/hexrain.json" "$out"
just preview-video "$run" "$out/hexrain.json" "$out/preview.mp4"
just preview "$run" "$out/hexrain.json" "$out/fit" 2560x1440 fit
just preview-video "$run" "$out/hexrain.json" "$out/native.mp4" 2560x1440 fit
just lab-timeline-check "$run" --expect attended-login --handoff --no-write
```

The developer-only `preview` feature uses the live shader backend and the
frame audit's Smithay readback on surfaceless Mesa. It reconstructs the
firmware image on black from the x86 boot parameters and an unrotated
BGRT bitmap. The full Gnomon bitmap stays local. The VMs build a synthetic
800×600 firmware screen with an asymmetric logo at a known offset.

The default PNGs sample 0, 1000 and 2000 ms. The renderer compares the
first and last frames byte for byte against the reconstructed firmware
and unoccluded shader. Pass millisecond values after the output directory
to inspect a different instant, or pass a GLSL file instead of wallpaper
JSON. The MP4 adds one second of animation and can be scrubbed. Use a
fresh movie name for each take. Preview and live scanout use the same
projection, texture and GLSL code.

At 2560×1440, `fit` projects the whole 1024×768 firmware screen into
1920×1440 with 320 black pixels on either side. `stretch` fills the panel.
`center` keeps each firmware pixel at 1:1. All three preserve the bitmap's
offset within that screen and reveal a shader rendered at full resolution.
Compare the first frames to the physical logo before choosing a mapping.

### Live firmware dissolve

For a lab image with a wallpaper configured, enable the effect with

```nix
services.halmasuit.rendering.firmwareDissolve = "fit";
```

The option defaults to `null`. Both initrd and rootfs units pass it through.
If the primary needs a modeset, the compositor goes straight to wallpaper.
If it can try an inherited page flip, it reads the displayed, unrotated ACPI BGRT logo
and x86 firmware screen size from sysfs. If either is unavailable or the
overlay cannot be prepared, startup continues with the normal wallpaper.
Only a frame-audit build can substitute a saved fixture directory using
`HALMASUIT_FIRMWARE_CAPTURE`.

The first inherited flip carries the reconstructed picture. If the driver
rejects that buffer and requires a modeset, both scanout paths discard the
logo and repaint before committing. Otherwise the two-second dissolve starts
on the first completed flip. Other displays show wallpaper immediately.
Unlock and greeter surfaces always sit above the animation. Switching root
keeps the compositor alive, so the effect runs at most once per startup.
An inherited KMS mode cannot establish whether the monitor stayed lit
through earlier firmware and driver initialization.

In `--handoff`, `dissolve_skipped_modeset_us` marks the decision to go
straight to wallpaper. `dissolve_started_us` is logged on the first primary
flip completion. `dissolve_finished_us` marks removal of the overlay
when building the next frame. Use the scanout recording to confirm that
the unobscured frame reached the output.

### Display takeover

Halmasuit opens Smithay without disabling connectors. It reserves configured
controllers before routing new outputs. If pixel clock, sync timings and
flags match the preferred mode, it keeps the kernel's mode object. Smithay
also checks the active state, VRR and connector set. A different mode still
gets the desktop's preferred timings with the first frame. Legacy KMS and
incompatible routes such as cloned heads retain the previous reset path.

Use the same `--handoff` report for new journals. The prior KMS mode is what
the driver exposes when Halmasuit starts. A routing test keeps the current
planes and asks the driver to validate the proposed configuration without
allowing a modeset. Look for `inherited_flip_completed_us` on each output
to confirm the actual replacement buffer flipped without modeset permission.
The test alone cannot prove this. Neither observation tells us what the
monitor displayed while the NVIDIA driver initialized.

### Boot and shutdown

The Nov 7 journal shows the initramfs login1 watcher ending at 7.084 s,
before the root filesystem at 8.434 s. The watcher now starts after
rootfs seat readiness on the real system bus and requests a delay inhibitor
on that same connection. The shutdown renderer keeps acknowledging DRM
flips and skips client surfaces. The shader boot VM reuses the shutdown
test to follow its original PID through poweroff. The late shutdown check
compares completed page flips as well as queued frame counts.

Both native outputs were 2560×1440 at 120 Hz. The firmware framebuffer
was 1024×768. The signal timing at the monitors remains unknown.
Mode-setting attempts were logged at 6.858 and 7.149 s. The first
audited frame was 449 ms after acquiring DRM master. The first CRC
samples arrived after 8 s. Neither source measures the physical gap.
Next compare supported modes and display scaling before deciding whether
to use a software framebuffer, an EFI component or a Linux patch.

## Before asking for Gnomon time

Bring the exact revisions, results for the affected paths, a full sweep
for the integrated candidate, an EC2 login video and timeline, and a list
of remaining hardware questions. Check that EC2 cleanup succeeded. Explain
any configuration differences, especially the home mount, encrypted root,
U2F, monitor count and the T4 render node with virtual KMS. Bundle related
physical observations into one attended one-shot boot with the working
default entry preserved. Coordinate the window with the owner before a
reboot. The existing `lab-run` recipes **reboot Gnomon**.

Film both monitors from firmware through native takeover and shutdown.
Check actual input and responsiveness on the desktop. A clean frame log
cannot rule out a monitor losing signal during a display mode change.
Use the result to choose the next change, including whether to touch the
kernel at all.

## Evidence to resume from

### Privilege migration checks on 2026-12-26

`just check` passed with 660 Rust tests and 534 lab tests. During this
migration 18 distinct targeted VM gates passed. The original `login-flash` gate passed
unchanged. The handover VM verified two distinct niri upstream sockets,
both removed on logout, with DMS lock, failed unlock and successful
unlock in the first session. The greeter lifetime tests exercised a
non-painting session, compositor failure, logout, respawn and broker idle
exit. The initrd input test observed zero capabilities from first scanout
through a keyd restart. Cooperative VT switching passed.

The shader boot kept PID 105 through login and shutdown. The synthetic
firmware screen dissolved once, 602 frames passed the strict continuity
check and completed shutdown flips advanced from 13 to 41. The interactive
LUKS test used keyboard input and verified the same renderer after
switch-root. The split-render test caught an obsolete ownership change
in the recorder. Removing it restored frame zero and the measured scanout
matched the compositor snapshot with a score of 100. Both recorder tests
and the unchanged login gate passed with the fix.

In the video boot VM, PAM rejected the first simulated login. The rerun
used the recording harness's batched QEMU key taps and passed real PAM
login and niri startup. The existing video check covered 637 of 638
frames, excluding the pre-decode startup frame. The shared boot and
recording scripts now use the same input helper.

These observations cover virtual hardware. NVIDIA initialization and
physical monitor behavior remain open.

### Earlier local checks on 2026-12-26

The live dissolve kept all three 2560×1440 Gnomon preview samples
byte-identical. `halmasuit-render-node` recorded 47 frames from the split
render path, including the fitted logo at frame zero and both exposed
wallpaper and the intact cyan block at frame 19. The final framebuffer matched
the unobscured snapshot with a score of 100. The local comparison is
`target/firmware-preview/vkms/sequence.png`. The production
`visual-wallpaper-event` VM had no BGRT and went straight to its shader
with the inherited display. `login-flash` passed unchanged.

In `visual-phase-b-side-shader` the second boot kept PID 102 through the
initrd, encrypted side-volume unlock, real PAM login, niri and shutdown.
It inherited 1280×800 at 75 Hz and dissolved the synthetic firmware logo
into the shader once. All 709 audited frames passed the strict no-flash
check. Completed flips rose from 89 to 117 in the late shutdown window.
For the next candidate, compare NVIDIA's inherited state and the real
firmware geometry with these VM observations.

`just check` passed with 628 Rust tests and 533 lab tests. The takeover
change passed three targeted VMs. Before the change, `visual-wallpaper-event`
issued a fresh 1280×800 modeset. Afterward both that VM and `login-flash`
completed the first flip on the inherited 1280×800 at 75 Hz. In
`halmasuit-render-node`, vkms rejected the routing test for 800×600 to
1024×768, then presented the requested mode. The framebuffer scored 100
against the compositor snapshot. The explicit mode-change assertion was
replayed against the captured VM output. The VMs did not exercise an
unexpected first-buffer rejection after a successful routing probe.

Before the takeover change, both login VMs passed after the final session
changes. The handover VM wrote two
distinct niri socket names into the mounted home across two logins.

The two shutdown VMs ran before the final change that associates Wayland
clients with their login. In `visual-phase-b-side-shader`, PID 114 survived
both pivots and completed DRM flips rose from 51 to 99 during late shutdown.
In `visual-shutdown-pivot-survival`, PID 576 survived the shutdown pivot
and flips rose from 30 to 81. These counts measure the virtual display.
The full suite and a fresh EC2 login remain for the integrated candidate.

### Gnomon display handoff experiment

**Archived procedure.** See the [December 30 results and normal boot
policy](design/nvidia-boot-handoff.md#gnomon-decision) before using these
earlier lab notes.

The 20261226T230747Z-halmasuit-production capture had a 1024×768
firmware framebuffer. Both DP-3 and DP-2 had unset KMS routes when
Halmasuit bound them at 2560×1440 and 120 Hz. Neither head logged a
changed CRC during the 2.004 s dissolve. The old sampler started in
the initrd and restarted after the dissolve.

The filmed run `20261227T000823Z-halmasuit-production` on `215e24a`
showed why the modeset path now skips the logo. NVIDIA's cached primary
timing was 2560×1440 at 59.95 Hz. The first modeset requested 120 Hz,
shut down the old head and retrained the link. Both screens were dark for
about 2.16 seconds. The left screen returned after 2.61 seconds with a
faint, narrower logo over Hexrain. The compositor logged just one dissolve,
almost entirely during the gap. The camera also showed about six wallpaper
updates per second with CRC sampling active. Compare with sampling off
before judging normal performance.

**Prepare on Vermissian.** `just lab-build-handoff` builds the system
and UKI on Gnomon without installing or rebooting. It uses local
Halmasuit HEAD and Gnomon's `~/nix-config` HEAD in temporary directories.
The lab patch targets nix-config `7ed6733a` and NVIDIA 615.78.08.
Normal boots have no camera pulse or driver traces. This lab image
keeps normal authentication, disables the keyboard probe and the NVIDIA
CRC sampler in both boot stages, and has a nine-minute fallback reboot timer.
The timing data comes from DRM events that Halmasuit already receives.
No phone is needed for a greeter performance measurement.

**Film one lab boot.** Log out of Gnomon's graphical session. Frame both
whole panels including any input or resolution notices. Lock focus and
exposure and use a steady camera at 120 or 240 fps if available. Start
filming before the reboot. From Vermissian run
`just lab-run halmasuit-production --handoff`. Leave the greeter alone.
Capture the firmware logo, transition to Hexrain, and the brief white square near
the primary's upper left. Stop filming a few seconds after it vanishes.
The runner holds the greeter for 30 seconds and reboots into the previous
default. This uses the existing greeter-only path. The separate
`--attended` option is for interactive login experiments.

**Test the desktop.** The trial `20261227T062922Z-halmasuit-desktop`
on `d925208` recorded 119.72 and 119.08 completed flips/s over 56 seconds
on DP-3 and DP-2. A steady flip rate cannot rule out intermittent bad
pixels. Authentication stalled at the greeter and Gnomon returned to
generation 930. The white square was the camera sync pulse.

The `halmasuit-live-signin` VM now checks that PAM starts on username
selection, DMS survives one rejection and the retry reaches hosted
niri's first frame. Its empty U2F enrollment exercises password fallback.
The two-output VM checks both halves of a spanning client and pointer
motion on the second output. The session handover VM checks hosted niri
on those outputs, including separate workspaces, window movement,
fullscreen, lock focus and a second login. A separate single-output
Hexrain recording covers login, lock, unlock and shutdown with one
compositor PID. The remaining hardware checks include a registered
security key and whether the opaque wallpaper fix eliminates visible flicker.

For the next attended desktop trial, log out first and run
`just lab-run halmasuit-production --desktop` from Vermissian. This
one-shot retains flip timing and the boot watchdog, disables the camera
pulse and CRC sampling, and has no scheduled return. The runner checks
the booted system, removes the temporary entry, verifies the default
and saves a boot snapshot. A normal reboot returns to that default.
Runner success covers boot and cleanup only.

Check security-key login and password fallback, the single greeter
panel, Hexrain across the seam and any flicker on either head. Check
that the pointer crosses both ways, the home directory is available,
and DMS starts once. Compare `niri msg outputs` with the selected DP-3
and DP-2 timings in the journal. Move a game between monitors and
fullscreen it on each. Check the other monitor remains usable. Measure
actual frame pacing separately from the advertised refresh rates.
Check lock, unlock and shutdown with the same wallpaper still running.

**Analyze offline.** Set `run` to the saved run directory. With ffmpeg
and ffprobe available, use coordinates in the upright video in pixels,
in the order x, y, width, height. Crop the marker inside the white square.
Crop one panel inside its bezel. Repeat the camera command for the other
panel using the same primary marker. Use `--fps 240` only for footage
with 240 captured frames per second played back at a different rate.
Avoid clips that mix slow motion and normal speed.

```sh
just lab-timeline-check "$run" --expect greeter-cadence --handoff
just lab-camera "$run" phone.mov --marker-roi "$square" --monitor-roi "$panel"
```

The camera uses the measured pulse duration. For ambiguous footage,
`--sync-frame N` sets the first white frame, counted from zero.
Completion times use monotonic DRM timestamps where available. Journal
delivery can lag, including the submit log written after queueing.
Camera exposure, display processing and the difference between panels
limit alignment precision.

Compare each dark interval with the following evidence on the kernel clock.

- `boot_mapping`, `firmware_head` and, when available, `armed_raster`
  describe cached driver state. Framebuffer dimensions alone do not
  establish the signal timing.
- `shutdown_stage`, `update_commit`, `link_power`, `link_reset` and
  `link_train_start/end` show driver activity. Check the head, result,
  `fake` and `skip_hw` before attributing a gap to retraining.
- Read the `greeter` line per connector for completed flips per second,
  measured duration and longest gap. At 120 Hz a refresh takes 8.33 ms.
  Each `flip cadence` line covers roughly one second of DRM timestamps.
  The summary uses whole windows after both greeter foreground and the
  first overlay frame, ending before session foreground or shutdown.
  Check coverage against the hold time because a stall that never recovers
  leaves the final window incomplete. Flips alone cannot tell whether the
  pixels changed or how long a keystroke took to appear.

`greeter-cadence` checks takeover, greeter visibility events, absence of
lab-crc and timing evidence per bound output. For older sampled captures
use `--expect production`, which still requires changing CRCs.
Video measures apparent darkness.
Neither proves continuous DisplayPort sync. Inspect the film for the
monitor's own messages if the driver and optical evidence disagree.

### Saved hardware runs

On Vermissian, under `~/.local/state/halmasuit-lab/runs/`:

- `20261107T041443Z-ec2-login` contains both boot journals, recorder index
  and video. Recheck it offline before paying for a new run.
- `20261107T072747Z-halmasuit` contains the full logo in
  `firmware/acpi/bgrt/image`. The firmware used 1024×768 with an 809×116
  logo at (107, 326). The first audited frame arrived 7.29 seconds after
  kernel entry. The session took foreground about 781 ms after opening.
  The journal reports a nonempty `/home` being mounted over, followed by
  permission errors under `/home/labuser`. The VM reproduced the mount issue.
  The hardware runner did not log a complete return. This establishes the
  swap. Desktop usability on Gnomon remains open.

## Historical implementation notes

The sections below describe earlier milestones and design decisions. Use
the recovery plan above for current priorities and the source for behavior.

## Where we are

**The in-repo compositor is complete — Phase A AND Phase B.** Seven
epics have shipped:

1. **Phase A** — rootfs compositor, greetd I/O, DRM master, privilege
   drop, greeter spawn/kill.
2. **Privilege-separation** — the unified session/pamd epic. The
   OpenSSH/GDM shape: a single privileged `halmasuit-session` broker
   owns one `pam_handle_t` for the entire auth→session lifecycle,
   runs `pam_authenticate` in an ephemeral SIGKILL-able fork, and
   launches the session by forking once and dropping privileges in a
   non-setuid child. `halmasuit-pam` and the setuid `halmasuit-spawn`
   are **deleted** — one libpam surface, no setuid inode. The
   compositor is an unprivileged sans-IO relay to the broker. See
   the "Privilege-separation decision record" below and
   ARCHITECTURE.md "Authentication and session lifecycle".
3. **Epic #2 Visual G-layer** — wallpaper plane composited from frame
   0, `assert_no_flash_stream` live, real niri as broker-launched
   session, frame-audit instrument with ssimulacra2 goldens.
4. **Epic #5 Hand-rolled libpam FFI** — production halmasuit-session
   links `-lpam` directly; `pam-sys` reduced to dev-deps-only audit
   lever via `tests/pam_ffi_parity.rs`. Zero bindgen/clang-sys/
   libclang at production build time.
5. **Epic #12 VideoBackend** — sandboxed `halmasuit-decoder`
   subprocess (rsmpeg + seccomp-bpf), restart-or-fallback policy,
   frame-0 invariant preserved through video wallpaper.
6. **Wayland-server convergence epic** — `wl_surface.frame` callbacks
   post-vblank, commit aggregation, deferred xdg-shell configure,
   PopupManager, surface enter/leave, full focus integration
   (data-device, primary-selection, text-input), libinput pointer +
   Xcursor render, presentation-feedback, linux-dmabuf, and the
   protocol surface (viewporter, decoration, activation, inhibit
   pair, foreign-v2, wm-dialog, toplevel-icon, data-device,
   primary-selection-v1, text-input-v3, cursor-shape, touch). Real
   DMS DankGreeter (Quickshell+Qt6) is the greeter; the full Qt6
   keystroke auth arc reaches `SessionOpened` end-to-end.
7. **Epic #35 Phase B golden-boot** — initramfs survival and the
   visual matrix proving the boot looks right. `halmasuit-luks` (the
   systemd password-agent Wayland client) shipped; the
   `services.halmasuit.fromInitrd.enable` NixOS module shipped
   (initramfs unit + cross-pivot chroot into rootfs via the broker's
   SCM_RIGHTS root-fd handoff — commit `831fe50`); 6/6 visual cells
   green (2 LUKS shapes × {image, shader, video} wallpaper) via the
   `tests/visual-phase-b-*` matrix; `tests/luks-unlock.nix` and
   `tests/full-boot-flash.nix` hard gates green.
   `tests/initrd-survival.nix` carries one stale assertion (checks
   for an abstract `@halmasuit-greetd` socket in `/proc/net/unix`
   that predates the final v2 design — production uses a filesystem
   path at `/run/halmasuit/greetd.sock` because Quickshell/Qt
   greeters don't honor the `@` abstract-socket prefix); all the
   preceding assertions in that test (DRM-master post-pivot,
   `rootfs_ready`, Wayland socket visible cross-mount-ns,
   `greetd_ready` phase emitted) pass — the actual mechanics work.

`tests/login-flash.nix` is GREEN **through the broker-launched
session** (PID + frame continuity across the real greeter→session
transition). `tests/full-boot-flash.nix`, `tests/initrd-survival.nix`,
`tests/luks-unlock.nix`, and the 6-cell Phase B matrix are all GREEN.
`just check` is 547/547; `just test-vm` is a 50-gate sweep (parallel).

**What's left** is cross-repo deployment to gnomon: DankGreeter
launcher patch in DMS, switchover from `services.greetd.enable` to
`services.halmasuit.enable` + `services.halmasuit.fromInitrd.enable`
in gnomon's nix-config, Plymouth removal, and the real-hardware
shakedown on nvidia-drm + seatd + xkb.

## Goal

Make `tests/login-flash.nix` go green and ship a *broadly working* v2
that delivers halmasuit's architectural commitment end-to-end: one
process from initramfs through to shutdown, no visible flashes, every
phase transition internal to the running compositor. Components are
implemented at minimum-viable quality; polish ("atomic parts superbly")
happens iteratively under the protection of the green test.

Phase A landed the rootfs half; Phase B extended halmasuit backwards
into the initramfs. Both are shipped (see "Where we are" above and
"Phase B: initramfs survival — what shipped" below).

## Approach

**Thin vertical slice first.** Build the smallest end-to-end version
that crosses every architectural boundary the project depends on —
initramfs to rootfs, splash to greeter to session, root to compositor
user. Polish each component within the working integration, in any
order, as the working build keeps catching regressions.

This is the user's stated working preference: "broadly working, then
individual components until beautiful." The order is a preference, not
a contract. The scope below is the contract.

## Build order

One ordering constraint inside the otherwise-flexible "broadly working"
phase: **the structured-event sink lands first, before any compositor
logic.** From `main()` line 1, halmasuit emits NDJSON state events to
stderr through `tracing` + `tracing-subscriber`. journald captures them
across both initramfs and rootfs; humans and agents tail with
`journalctl -u halmasuit -f -o json`.

This is how you see what the spine is doing while you build it. Headless
VM tests assert structure (PID continuity, DRM-master holding) but
`virtio-gpu-pci` paints nothing, and the project is designed to be
developed on any KVM-capable Linux host without a local display (per
[`ARCHITECTURE.md`](ARCHITECTURE.md): "v2 must build and pass tests on
any KVM-capable Linux system, not just gnomon"). Structured event logs
are the agent- and SSH-friendly substitute for a monitor. Instrumenting
after the spine is built wastes the observability exactly when it's
most useful.

The live snapshot surface — `/run/halmasuit/introspect.sock` and
`org.halmasuit.Debug.Introspect.Snapshot()` over D-Bus — lands later,
once the rootfs phase has somewhere stable for `/run/halmasuit/`.
Initramfs gets the event stream only; nobody is querying initramfs
interactively anyway.

Both surfaces are query-only by construction. No `set_*` or `inject_*`
methods, ever. Kept on a separate D-Bus interface from
`org.halmasuit.Compositor1` so control-plane scope can't leak into
observability scope. PAM message text is redacted before emission so
the feed can't become a passphrase side-channel; socket mode 0600,
owned by `compositor`.

## In scope

Status legend: **Done** (landed + tested) · **Cross-repo** (in-repo work
complete; remaining work lives in nix-config / DMS / gnomon) ·
**Deferred to Phase B** (deliberately out of the rootfs compositor —
initramfs + adapter crates).

| Component | Status | Current state |
|---|---|---|
| `halmasuit` binary — smithay scaffolding | Done | smithay 0.7 (pinned to niri's rev); `wl_compositor`, `xdg_wm_base`, `wl_seat`, `wl_output`, `wl_shm` advertised. |
| `halmasuit` binary — greetd I/O integration | Done | calloop-wired `Listener` (SO_PEERCRED authz) + per-fd `Connection`; the greetd state machine is sans-IO and relays to the `halmasuit-session` broker (per-greeter `BrokerEpisode`, non-blocking broker calloop source — A6/A7/A8). No in-process PAM; no `SpawnRequest` (the broker fork-then-drops the session leader). |
| `halmasuit` binary — DRM master | Done | DRM open via `LibSeatSession`/seatd (`backend_session_libseat` smithay feature) — seatd is the registered master; halmasuit holds the DRM fd via libseat. Fail-closed if compositor uid unset and euid is root. |
| `halmasuit` binary — privilege drop | Done | In-process `setresgid` + `setresuid` to configured compositor uid. Final capability posture: `CapPrm=CapEff={CAP_KILL}` (signal authority over the greeter for the session-start kill); **bounding set empty** (`CapBnd=0` — the compositor execs no setuid helper, so any retained cap would be a least-authority regression, R15); `CapInh=CapAmb=∅`. |
| `halmasuit` binary — greeter spawning | Done | Fork+exec the configured greeter via `Command::pre_exec`: sigprocmask reset + setresgid + setresuid into greeter system user, minimal env passthrough (XDG_RUNTIME_DIR, WAYLAND_DISPLAY, GREETD_SOCK, PATH). SIGCHLD reaper claims the zombie when the greeter exits. |
| `halmasuit` binary — greeter kill on session start | Done | `pidfd_send_signal(greeter, SIGKILL)` on the A5 two-key swap. `CAP_KILL` retention crosses the uid boundary (compositor uid → greeter uid). `Event::GreeterTerminated { pid }` records the action. |
| `halmasuit-session` (privileged broker) | Done | One `pam_handle_t` whole lifecycle; `pam_authenticate` in an ephemeral SIGKILL-able `setrlimit`-bounded fork; fork-then-drop **non-setuid** session leader; identity independently PAM-re-derived (`pam_get_user`→pwent); UID floor in the leader child; `getgrouplist(resolved user)`-only supplementary groups (A9); `pam_getenvlist()`-merged env (A1); single calloop broker, socket-activated, idle-exit, evict-old slot (A2); relay-peer `SO_PEERCRED` gate (R8). Hand-rolled libpam FFI in `crates/halmasuit-session/src/pam_sys.rs` following sudo-rs's pattern; production links `-lpam` directly with zero bindgen / clang-sys / libclang at build time (Epic #5). `unsafe` confined to `pam_ffi`/`worker`. `pam-sys` retained as dev-deps-only audit lever via `tests/pam_ffi_parity.rs` (asserts struct layouts + constants + symbol resolution match bindgen against build-host libpam headers). |
| `halmasuit-session-ipc` (pure wire contract) | Done | Types + codec for the compositor↔broker relay; A5 one-way `BrokerToCompositor` lifecycle frames (`SessionOpened`/`SessionEnded`); `#![forbid(unsafe_code)]`. |
| `halmasuit-greetd` | Done | Clean-room wire types from the [protocol spec](https://man.sr.ht/~kennylevinsen/greetd/protocol.md), **fully sans-IO** state machine (emit/suspend/resume, A7), length-prefixed JSON codec, `Listener` (SO_PEERCRED, world-mode rejection). No libpam; relays to the broker. `MAX_SESSION_BUILDS_PER_CONNECTION` removed (R14). |
| Wallpaper plane — WallpaperEngine + 3 backends | Done | The `WallpaperEngine` owns a pluggable `WallpaperBackend` trait surface; three backends share it. `ImageBackend` decodes the configured PNG and composites it as the bottom-most internal plane from frame 0 (no separate client). `ShaderBackend` wires a live GLSL pipeline with declared-uniforms config. `VideoBackend` (Epic #12) drives a sandboxed `halmasuit-decoder` subprocess (rsmpeg + seccomp-bpf) over a SEQPACKET relay, with restart-or-fallback policy on decoder death — frame-0 invariant preserved through video. Config is the `services.halmasuit.wallpaper = { type = "image" | "shader" | "video"; ... }` discriminated union. |
| `halmasuit-decoder` / `halmasuit-decoder-ipc` | Done (Epic #12) | Sandboxed subprocess + pure wire contract crate. Decoder is forked + dup2'd to fd 3 by halmasuit, decodes via rsmpeg behind a seccomp-bpf syscall allowlist (33 syscalls, KillProcess default, openat read-only via SeccompCondition + MaskedEq), runs as the compositor uid 998 (no extra capabilities). mmap-backed custom AVIO; PTS-based pacing via `ppoll`; loop-on-EOF works through fresh AVIO context against the same memory region. Production builds bindgen-free via `FFMPEG_BINDING_PATH` (checked-in `ffmpeg_binding.rs`); only `just regenerate-decoder-bindings` invokes bindgen. |
| Wayland protocol surface | Done (convergence epic) | `wl_surface.frame` callbacks emitted post-vblank (R2); `is_sync_subsurface` aggregation in commit (R3); initial xdg_surface.configure deferred to commit handler (R4); smithay PopupManager + positioner-driven popup geometry (R5); `wl_surface.enter/leave` for xdg-toplevels (R6); focus integration with data-device / primary-selection / text-input (R7); libinput pointer events routed to `wl_pointer` (R8a); visible cursor render via Xcursor theme (R8b); `wp_presentation_feedback` with per-VBlank emission (R9); `zwp_linux_dmabuf_v1` with renderer-derived tranche (R10); Phase-B-1..15 advertise-and-delegate globals (`wp_viewporter`, `xdg_decoration_manager_v1`, `xdg_activation_v1`, idle-inhibit, keyboard-shortcuts-inhibit, `xdg-foreign-v2`, `xdg-wm-dialog`, `xdg-toplevel-icon`, `wl_data_device_manager`, `primary-selection-v1`, `text-input-v3`, `wp_cursor_shape_manager_v1`, `wl_touch`). Real toolkits (GTK4, Qt6/Quickshell) render and accept input end-to-end. |
| `halmasuit-luks` | Done (Epic #35) | systemd password-agent Wayland client. Runs as root inside the initramfs systemd (no userdb yet) — registers via `/run/systemd/ask-password/` inotify + response sockets, prompts the user, returns the passphrase. The encrypted-root and side-volume LUKS shapes both unlock via this wire in the Phase B matrix tests. |
| `halmasuit-fsck` / `-emergency` | Out of scope for v2 | Edge-case adapter UX (fsck repair Y/N, emergency recovery menu). Happy-path-only mandate. |
| `halmasuit-kms` / `-protocols` / `-ipc` / `-cli` | Stub | Workspace crates exist as placeholders. Concrete code lands as the consuming task arrives — `halmasuit-kms` likely populates during the Phase B DRM-backend work. |
| Introspection surface — NDJSON to journald | Done | `halmasuit-introspect` emits `Event` variants through `tracing` + `tracing-subscriber`'s JSON formatter to stderr; systemd captures into journald. Variants in stable use: `Started`, `PhaseEntered` (Init/DrmMasterAcquired/WaylandReady/GreetdReady/Deprivileged), `GreeterSpawned`, `GreeterTerminated`, `SessionRequested`, `Shutdown`, `Fatal`, `FrameRendered` (frame_audit-gated). |
| Introspection surface — frame snapshot (`halmasuit-debug` only) | Done | `org.halmasuit.Debug.Introspect.Snapshot(path)` lives in `halmasuit-debug` (gated on `--features frame_audit`); visual VM tests consume it for byte-exact frame assertions. Deliberately NOT in the production binary (arbitrary-file-write surface). No production snapshot socket is planned: visual defects in halmasuit's domain are transients (sub-frame transitions), which a polled snapshot cannot catch. Field observability for transients, if/when needed, lands as an extension of the NDJSON event stream — `Snapshot()` is not the right shape for it. |
| `sd_notify` / SIGTERM handling | Done | Graceful SIGTERM emits `Shutdown { reason: signal_term }`; SIGCHLD reaper handles zombie children. Phase B adds `SurviveFinalKillSignal=yes` + `execve` re-pivot to rootfs (drm-master-probe Phases 2+3 validated this works). |
| NixOS module | Done | `services.halmasuit.enable = true`; socket-activated host-ns `halmasuit-session` broker unit (no standing root when idle) + the hardened deprivileged `halmasuit.service`. **No `security.wrappers` setuid entry** (the setuid `halmasuit-spawn` is deleted — R15); no setuid inode in the closure. PAM service auto-installed; the broker carries `SupplementaryGroups = [ "shadow" ]` so pam_unix's `getspnam` fast-path avoids the `unix_chkpwd` fork (irrelevant to the session — A9 derives leader groups from the resolved user only). `HALMASUIT_BROKER_PEER_UID`/`relay_peer_uid` set to the compositor uid when the compositor is enabled, else the greeter uid. |
| `tests/login-flash.nix` | Done — GREEN | Measures halmasuit's PID + frame continuity across the real greeter→session transition **through the broker-launched session**. Normal pass/fail hard gate. |
| `tests/halmasuit-vm.nix` | Done | Consolidated VM gate: lifecycle events, socket permissions, post-drop process identity, greeter child identity, Wayland globals, full real-PAM auth through the broker + greeter termination, clean shutdown. |
| `tests/visual-niri-session.nix` | Done | Real upstream niri (`nix-config.inputs.niri-flake.packages.niri-unstable`) nested as the broker-launched session. Software-rendered headless (llvmpipe). Real greetd auth → broker → niri `xdg_toplevel` fullscreen foreground; PID-continuity + `assert_no_flash_stream` across the swap. |
| `tests/visual-dankgreeter.nix` / `-dankgreeter-auth.nix` | Done | Real DMS DankGreeter (Quickshell+Qt6) as halmasuit's `greeterCommand` over the wallpaper, no-flash invariant intact. The `-auth` variant drives the full Qt6 keystroke auth arc end-to-end: real DMS UI → broker → real `pam_unix` → `SessionOpened` → broker-launched real niri. |
| `tests/visual-{frame-callbacks,sync-subsurface,deferred-configure,popup,gtk4-smoke}.nix` | Done | Per-contract protocol gates from the wayland-server convergence epic. Real GTK4 client smoke test (`visual-gtk4-smoke`) for cross-toolkit validation. |
| `tests/visual-wallpaper-video.nix` | Done | Epic #12 gate: real `halmasuit-decoder` sandbox + crash-recovery + budget-exhaustion + login-flash continuity under video wallpaper. |
| `tests/full-boot-flash.nix` | Done (Epic #35) | Frame-capture continuity from kernel handoff through `SESSION`. Phase B hard gate that replaces Plymouth's role in proving "the boot looks right." Green on the fromInitrd deployment shape. |
| `tests/visual-phase-b-{side,enc}-{image,shader,video}.nix` | Done (Epic #35) | 6-cell Phase B golden-boot matrix: 2 LUKS shapes (side-volume LUKS data volume; encrypted-root via NixOS specialisation) × 3 wallpaper variants (PNG image / GLSL shader / video). Each cell asserts session-scene + wallpaper-only (shader/image cells; video skips wallpaper-only — decoder startup race) goldens against `tests/goldens/phase-b-*.png` with SSIMULACRA2 ≥ 90.0. |
| `tests/initrd-survival.nix` | Done | Validates halmasuit's initramfs unit + cross-pivot survival via the broker's SCM_RIGHTS root-fd handoff. PID continuity, DRM-master persistence, Wayland + greetd sockets visible cross-mount-ns at their production filesystem paths, post-pivot privilege drop, and greeter spawn all GREEN. |
| `tests/luks-unlock.nix` | Done (Epic #35) | Validates `halmasuit-luks` answers the systemd password-agent prompt and the LUKS volume unlocks via the production wire. |
| `tests/initrd-size-gate.nix` | Done (gnomon deployment H3) | Closure-size regression gate on the Phase B initramfs. Builds a minimal Phase B halmasuit config and asserts `config.system.build.initialRamdisk`'s size stays under threshold (baseline 146 MB + 20% headroom = 176 MiB). Catches dep additions before they hit deployment-time ESP overflow. Threshold lives in-source; bumps are deliberate and require a commit-message justification. Run via `just check-initrd-size` or `.#checks.x86_64-linux.initrd-size-gate`. |
| `services.halmasuit.fromInitrd.enable` NixOS module | Done (Epic #35) | The initramfs-deployed compositor wiring. `boot.initrd.systemd.services.halmasuit` ships the halmasuit binary into the initramfs closure (Mesa + ICDs + Quickshell + DMS shell + niri all baked, ~250 MiB initramfs); cross-pivot survival uses the broker's SCM_RIGHTS handoff of an rootfs `chroot` fd, letting the surviving initramfs process reach paths in the rootfs view post-`switch_root`. |
| DankGreeter launcher patch | **Cross-repo** | ~20 lines in DMS (nix-config) to skip its nested-niri spawn when `WAYLAND_DISPLAY` is set by halmasuit. The VM `visual-dankgreeter-auth` gate exercises the module via `${nix-config}/modules/desktop/dms-niri.nix`, so the patch should be additive and small. |
| dms-niri integration on gnomon | **Cross-repo** | Replace `services.greetd.enable` with `services.halmasuit.enable` in gnomon's host config; declare halmasuit-greeter / halmasuit-compositor users. |
| Real-hardware shakedown on gnomon | **Cross-repo** | Boot halmasuit on actual KMS hardware (RTX 5070 Ti / nvidia-drm); will likely surface integration issues VM tests can't see. |

## Phase B: initramfs survival — what shipped

Epic #35 closed the in-repo half of Phase B. The compositor runs
from the initramfs systemd, survives `switch_root` into the rootfs,
unlocks LUKS volumes via `halmasuit-luks`, and launches the
greeter post-pivot — all with `login-flash` and `full-boot-flash`
green.

### How the cross-pivot survival works

`drm-master-probe` Phases 0–3 validated that `DRM_IOCTL_SET_MASTER`
survives `setresuid` + fork (Phases 0–1) and survives `switch_root`
+ `execve` with the FD remaining master (Phase 3). Phase B's
production shape uses the `SurviveFinalKillSignal=yes` path: the
halmasuit unit declared on
`boot.initrd.systemd.services.halmasuit` keeps the same process
across the pivot, preserving every fd including the DRM master and
the Wayland listener.

Cross-mount-namespace visibility — the v1 problem that ate weeks
of investigation (see commits `5f77aa8`, `0a024f3`, `bffb02b`) —
is solved in v2 by the **broker root-fd handoff** (commit
`831fe50`): the privileged broker `open(O_PATH)`s the rootfs
process root, sends the fd to the compositor via SCM_RIGHTS, and
the compositor `fchdir` + `chroot`s into that fd post-pivot. The
compositor's mount-ns view is now identical to the rootfs view, so
filesystem-bound sockets (`/run/halmasuit/wayland-0`,
`/run/halmasuit/greetd.sock`) work end-to-end. The earlier
abstract-socket workaround (commit `51219e7`) is still in
`halmasuit-greetd` as a code path but production uses the
filesystem path because Quickshell/Qt greeters don't honor the `@`
prefix.

### What the Phase B test matrix proves

The 6 cells of `tests/visual-phase-b-{side,enc}-{image,shader,video}.nix`
exercise the production fromInitrd shape end-to-end:

- **Boot** through systemd-boot → kernel → initramfs systemd →
  halmasuit-in-initramfs (acquires DRM master, brings up Wayland +
  greetd sockets, paints the wallpaper plane).
- **LUKS unlock** via `halmasuit-luks` answering the
  systemd-cryptsetup ask-password prompt (side-volume on
  `/dev/vdb`; encrypted-root via the `cryptroot` NixOS
  specialisation — the test driver runs the dual-boot dance that
  formats on first boot and switches the bootloader default).
- **Cross-pivot** survival via `SurviveFinalKillSignal=yes` +
  broker root-fd handoff.
- **Post-pivot** privilege drop to the compositor uid; greeter
  spawn (DankGreeter via Quickshell); broker auth via `pam_unix`;
  niri launched as the broker-launched session with PID +
  `assert_no_flash_stream` continuity across the swap.
- **Visual** assertion: the session-scene golden + the
  wallpaper-only golden (shader/image cells — variant-distinct;
  video skips wallpaper-only because the decoder may not have
  produced a frame at the read moment) compared via SSIMULACRA2 ≥
  90.0.

All six cells pass. `full-boot-flash` proves whole-boot frame
continuity. `login-flash` proves the no-restart-during-greeter→
session invariant. The remaining `tests/initrd-survival.nix`
assertion drift (above) is the only known in-repo loose end.

### Out of scope for Phase B (deferred or rejected)

- **Animated/shader-driven splash.** Logo + static wallpaper is
  sufficient for "didn't brick" signal. wgpu sizzle is a polish
  pass.
- **`halmasuit-fsck` / `halmasuit-emergency`.** Edge-case
  adapter UX; happy-path-only mandate.
- **OCR in `full-boot-flash`.** Text-leak detection deferred —
  tesseract bindings are fiddly and the value/cost ratio for v2
  doesn't justify it.

## Out of scope (Phase B or later)

| Item | Reason |
|---|---|
| Animated / shader-driven splash | Logo is sufficient for "didn't brick" signal. The Vulkan/wgpu sizzle version is a polish pass once the static path works. |
| Direct-scanout optimization (v3) | A nested-compositing performance optimization that doesn't change correctness. Adds `ext-halmasuit-host-v1` protocol + niri-side patch. After v2 ships. |
| Crash recovery overlay | Graceful crash recovery (per ARCHITECTURE.md v4+) — paint a recovery scene when niri dies. Adds after v2 ships. |
| Fast user switching UI | Account picker and logind activation integration. The opt-in greeter flow is described in README.md. |
| HDR / VRR pass-through | Color management + presentation-timing plumbing through nesting. Post-v2 + depends on v3. |
| Multi-seat | One halmasuit per seat or one serving multiple. Post-v2. |
| Screen casting / remote display infrastructure | Post-v2. |
| Real-hardware verification beyond gnomon | gnomon (daily-driver) is the v2 deployment target; broader hardware coverage comes later. |
| Edge-case adapter UX (advanced LUKS options, fsck repair Y/N, emergency recovery menu) | Happy paths only for v2. Edge cases are polish passes. |

## Open decisions for the v2 brainstorm

Carried forward from ARCHITECTURE.md "Open decisions" + things this plan
deliberately defers to the epic. **Resolved** entries kept as a record
of the decision; **Open** entries still need answering as the
consuming code lands.

### Resolved during Phase A

- ~~**PAM bindings strategy.**~~ **RESOLVED:** hand-rolled libpam FFI in `crates/halmasuit-session/src/pam_sys.rs` (Epic #5), following sudo-rs's pattern. Production halmasuit-session links `-lpam` directly with zero bindgen / clang-sys / libclang at build time. Originally in `halmasuit-pam` with `pam-sys` as the binding crate; **superseded twice** — first by the privilege-separation epic (which moved the FFI surface to the privileged `halmasuit-session` broker; `halmasuit-pam` deleted; `r14-gate` enforces the single libpam surface), then by Epic #5 (which replaced the `pam-sys` dependency with the hand-rolled extern block; pam-sys retained as `[dev-dependencies]`-only audit lever via `tests/pam_ffi_parity.rs`).
- ~~**smithay revision pin.**~~ **RESOLVED:** pinned to niri's current git revision (`ff5fa7df...`) in workspace `Cargo.toml`.
- ~~**Build order within "broadly working."**~~ **RESOLVED** (Phase A): introspection sink first, then the smithay spine, then `halmasuit-greetd`, then calloop wiring + DRM master + privilege drop + greeter spawn + login-flash flip.
- ~~**Privilege-drop mechanism + setuid wrapper.**~~ **SUPERSEDED by the privilege-separation epic.** The setuid-`halmasuit-spawn` model is deleted. The compositor drops in-process via `setresgid`/`setresuid` after binding sockets and acquiring DRM master to a post-drop posture of `CapPrm=CapEff={CAP_KILL}` with an empty bounding set (it execs no setuid helper). Privilege-drop+exec exists only in the `halmasuit-session` broker's non-setuid fork-then-drop session-leader child (already root). No `security.wrappers` setuid entry; no `NoNewPrivileges` constraint from a setuid handoff (there is none). See the "Privilege-separation decision record" below and ARCHITECTURE.md "Authentication and session lifecycle".
- ~~**login-flash measurement target.**~~ **RESOLVED:** measures halmasuit's `MainPID` (the long-lived compositor) across greeter→session, replacing the v1 baseline's niri-PID assertion (greetd-architecture-specific). Same assertion intent — no compositor restart — different process under measurement.

### Resolved during Phase B (Epic #35)

- ~~**`halmasuit-luks` prompt rendering form.**~~ **RESOLVED:** standalone Quickshell-rendered foreground over the wallpaper plane. `halmasuit-luks` registers as a systemd password agent in the initramfs and prompts via a layer-shell surface; no subsurface composition into the splash (the wallpaper plane stays underneath as a separate scene element). Reasoning: subsurface composition would couple the password-agent to halmasuit's internal scene graph and break the "agents are independent wl_clients" architectural shape.
- ~~**Initramfs handoff mechanism.**~~ **RESOLVED:** `SurviveFinalKillSignal=yes` only — no `execve` re-pivot. Cross-mount-namespace visibility solved separately by the **broker root-fd handoff** (commit `831fe50`): the privileged broker `open(O_PATH)`s the rootfs process root, sends the fd to the compositor via SCM_RIGHTS, the compositor `fchdir` + `chroot`s into it post-pivot. Same PID + same fds across the pivot, plus filesystem paths in `/run/halmasuit/` are now reachable from the rootfs view. Simpler than Phase 3's exec dance and proven by the Phase B matrix.
- ~~**OCR in `full-boot-flash` test.**~~ **RESOLVED — deferred out of v2.** SSIMULACRA2 against frame-stream goldens is sufficient signal for "no flash, no garbage frame"; text-leak detection via tesseract is post-v2 polish.

### Open

- **`org.halmasuit.Compositor1` D-Bus surface.** Method list depends on what desktop-environment integration actually needs. *Decision deferred to the D-Bus implementation task.*
- **`org.halmasuit.Debug.Introspect` surface shape.** Currently `Snapshot()` + `SnapshotScene()` methods on `halmasuit-debug` only. Signal-based event stream over D-Bus, exact NDJSON schema (surface roles, geometry units, phase enum), and redaction policy for `pam_message` content all still open. *Decision deferred to the snapshot-socket task; the stderr/tracing half is shipping and is schema-flexible.*

## Privilege-separation decision record

The locked-in shape of halmasuit's PAM/session boundary. CLAUDE.md
codifies the hard rules; this section records *why* they are the way
they are and the rejected alternatives that must not be revisited.
The amendments (A1–A9) name specific decisions that were made during
the broker epic and stabilized via primary-source research.

### Core invariant

**One `pam_handle_t`, owned by the broker, never split across processes
and never `execve`'d between auth and session.** Credential-passing PAM
modules (`pam_mount` unlocking encrypted `$HOME`, `pam_gnome_keyring`,
`pam_krb5`) require the same handle to span `pam_authenticate` →
`pam_open_session`. greetd's `worker.rs` is the canonical statement of
this; the research is unanimous (OpenSSH, GDM, SDDM). A two-handle
design silently breaks: `$HOME` stays locked, the keyring is empty, no
error surfaces. The "killable, SIGKILL-anytime" property is satisfied
by running `pam_authenticate` in an ephemeral SIGKILL-able
`setrlimit`-bounded fork that reports back to the handle-owning parent
— not by making the handle-owner killable.

### Vulnerability cured

C1: the pre-broker compositor ran each PAM attempt in a detached worker
thread, and libpam has no cancellation point. A malicious greeter
looping CreateSession/CancelSession (including disconnect/reconnect to
reset any per-connection cap) accumulated unbounded uncancellable
workers. `MAX_SESSION_BUILDS_PER_CONNECTION` was per-`Connection` —
reconnect-churn defeats it. The killable-subprocess + global single-slot
model bounds the flood to O(1) regardless of churn, also fixes a hung
network-PAM module wedging a thread forever, and makes CancelSession
actually cancel.

### Locked decisions

1. **Separate worker binary** (`halmasuit-pam-worker`), not re-exec-self
   — keeps smithay/compositor code out of the auth process address space.
2. **Supervisor-owned teardown:** the broker holds a
   `WorkerHandle{pid,pidfd}`; the greetd state machine stays a pure
   `step()` machine that never learns a pid exists. Kill via
   `pidfd_send_signal`, reap via the existing R4 reaper. Process control
   never lives in the pure protocol crate. Teardown is NOT `Drop`-based
   (`Drop` cannot `waitpid` — std and tokio both document this; reaping
   in `Drop` produces zombies).
3. **`SOCK_SEQPACKET` socketpair** for the broker IPC — kernel message
   boundaries; serde-framed typed messages; challenge/response buffers
   `Zeroizing` on both sides; `wire_format_*` roundtrip drift tests pin
   the JSON shape.
4. **No `MAX_SESSION_BUILDS_PER_CONNECTION`.** The single-slot model
   makes it redundant, and its presence implies a defense it doesn't
   provide.
5. **SIGKILL directly, no SIGTERM grace, for the auth worker.** The
   worker is blocked in `pam_authenticate`; it has no session/children
   to wind down (auth-only, no `pam_open_session`). Destroying the
   address space is stronger credential hygiene than zeroize-then-
   continue. greetd's SIGTERM→grace→SIGKILL is for post-auth *sessions*,
   which the auth worker is not.
6. **Single-slot scope: GLOBAL.** One seat, one greeter, one auth at a
   time. Mirrors greetd's single `current` slot. Bounds live workers to
   O(1) across any churn including disconnect/reconnect (the C1 attack)
   with no per-connection counter. "New CreateSession evicts in-flight"
   is the correct single-slot semantic.

### Rejected — DO NOT REVISIT unless the cited condition changes

- **Re-exec-self PAM worker.** Larger auth-process address space; the
  project idiom is a separate microscopic binary.
- **RAII `Drop`-kills-worker teardown.** `Drop` cannot `waitpid` →
  zombies; puts a kill primitive in the pure crate.
- **`cancel()` threaded through the protocol state machine.** Spreads
  process control into the pure protocol crate.
- **SIGTERM→grace→SIGKILL for the auth worker.** That is the session
  teardown pattern; an auth worker has nothing to wind down.
- **Per-connection single-slot.** Reconnect-churn defeats it (the C1
  attack); only GLOBAL is the bound.
- **Pure rate-limiter instead of the structural cure.** A limiter only
  paces it; process-isolation + single-slot eliminates the class.
- **Two-handle / cross-process-handle PAM design.** Silently breaks
  credential-passing modules (locked `$HOME`, no error).
- **Mechanism A: `setns(/proc/1/ns/mnt)` from a sandboxed compositor
  spawning the session.** Needs `CAP_SYS_ADMIN`+`CAP_SYS_CHROOT` in the
  spawner; breaks the forbid-unsafe and minimal-caps posture; inverts
  the UID-floor threat model. The shipped resolution is Mechanism D
  (the deliberately-unsandboxed privileged broker unit in the host
  mount namespace — `run0`/`machinectl`/logind precedent), so this is
  not an open avenue.

### Amendments (the rules CLAUDE.md cites)

- **A1 — env merge.** Session leader's `execve` env is
  `pam_getenvlist()` MERGED with the fixed allowlist, never a blind
  env-replace. Blind replace clobbers pam_env, pam_systemd, pam_mount.
- **A2 — single calloop broker, idle-exit, evict-old slot.** One
  event loop in the broker; socket-activated so there's no standing
  root daemon when idle; a new CreateSession evicts the in-flight one.
- **A4 — atomic deletion of the old path.** The R3 compositor→broker
  relay landing is what deletes `halmasuit-pam` + the setuid
  `halmasuit-spawn` + `MAX_SESSION_BUILDS_PER_CONNECTION`. They are
  not deleted before the replacement lands (breaks the compositor),
  and not left behind after it lands (forbidden two-libpam-surface
  anti-pattern). The deferral pattern ("ship the broker, delete the
  old path later") is RESCINDED.
- **A5 — session lifecycle is one-way broker→compositor.** Lifecycle
  frames exist only in `BrokerToCompositor`, never in
  `CompositorToBroker`. The compositor emits no lifecycle frame; it
  is a pure sink. Structurally kills (a) a compromised greeter
  forging a force-logout, and (b) forging "session ready" to phish
  the post-login surface. The visible greeter→session swap is gated
  on AND(`SessionOpened`, the compositor's own first-non-empty session
  frame) — never `SessionOpened` alone (that reintroduces the flash;
  Mir/USC `is_session_ready_for_display = session && ready`,
  `WindowWlSurfaceRole` first-non-empty-buffer gate). The broker is
  the sole reaper; any SCM_RIGHTS leader pidfd the compositor holds is
  poll-only.
- **A6 — single owner of the broker socket.** The compositor's
  per-greeter-connection `BrokerEpisode` owns the broker
  `SeqpacketChannel` (`OwnedFd`) for the whole episode. Auth state is
  a sans-IO payload-only enum that owns nothing transport. No `dup`,
  `Rc<RefCell>`, or `Arc<Mutex>` of the privilege-crossing fd:
  `dup` reintroduces premature-/no-EOF + a second writer +
  reused-fd double-close (OpenSSH CVE-2015-6563 / CVE-2015-6564 class);
  Rc/Arc reintroduce the premature-close hazard.
- **A7 — fully sans-IO greetd boundary; no blocking IPC on the
  compositor calloop thread.** The compositor never does a blocking
  `recv` on the broker socket — not brief, not with a timeout. A
  timeout only trades unbounded stall for bounded multi-vblank stall
  and adds an `SO_RCVTIMEO`/`EINTR` hazard (Mir hit this exactly;
  upstream fix branch was named `no-ipc-on-compositor-threads`). The
  broker SEQPACKET fd is a per-connection non-blocking calloop source.
  greetd's PAM boundary emits/suspends/resumes (h11 `NEED_DATA` /
  rustls `read_tls`+`process_new_packets` pattern). A synchronous
  `PamSession::step` that does send + blocking recv internally is the
  forbidden sans-IO anti-pattern.
- **A8 — calloop source over a non-owning borrowed-fd newtype.**
  calloop's `Generic<F: AsFd>` takes `F` by value and closes via its
  destructor; the episode is the sole `OwnedFd`, so the calloop source
  is a `Generic` over `struct …Fd(RawFd); impl AsFd { unsafe
  BorrowedFd::borrow_raw }` with no `Drop`. `insert_source`'s bound is
  `S: EventSource + 'l` (not `'static`); a `RawFd`-holding newtype
  satisfies it. Close-exactly-once: the `RegistrationToken` is
  `loop_handle.remove`d BEFORE the episode is dropped — asserted by
  test, not assumed. SEQPACKET + `MSG_DONTWAIT` both directions makes
  the no-block invariant structural; no outbox/Ping/idle machinery is
  needed.
- **A9 — supplementary groups from PAM-resolved user, never the
  handle-owner's `getgroups()`.** The session leader's supplementary
  groups are `getgrouplist(PAM-resolved username, PAM-resolved primary
  gid)` ONLY, computed in the fork-drop child from the PAM-derived
  identity. The handle-owner's own `getgroups()` is NEVER a source.
  Primary sources: `pam_setcred(3)` man page (verbatim: "credentials
  should be established, by the application, prior to a call to this
  function… `initgroups(2)` (or equivalent) should have been
  performed"); OpenSSH `do_setusercontext()`; util-linux `login(1)`
  `init_groups()`; GDM `gdm-session-worker.c`. The opposite ("capture
  the daemon's `getgroups()` and graft it onto the user") is
  CVE-2021-41617 (OpenSSH ≤8.7) / sddm #1159 — a named CVE class. The
  R7/R11 "getgrouplist-MERGE the established supplementary set" clause
  is RESCINDED by A9; `initgroups`-equivalent from the resolved
  identity is the correct, mandated behavior. `pam_group`/`group.conf`
  conditional grants are out of scope under the one-handle-in-parent
  architecture.

### Why a privileged broker (not a sandboxed spawner)

niri (or any real session), as a child of the hardened
`halmasuit.service`, would inherit its `ProtectHome=true` /
`ProtectSystem=strict` / `PrivateTmp=true` mount namespace. `setresuid`
does not change the mount namespace; fork/exec does not escape it.
`/home/$USER` and `/run/user/$UID` — created correctly on the host by
`pam_systemd`/logind — would be invisible to the session. Four
research agents (sshd, systemd-logind/pam_systemd, greetd/GDM/SDDM,
namespace mechanics) converged: `pam_systemd`/logind is NOT a
namespace-escape mechanism (it creates `/run/user/$UID` in the PAM
caller's existing mount namespace; "register with logind" alone does
NOT fix this). Every existing DM/sshd avoids the problem by not
sandboxing the spawner; greetd's own source comments that
`pam_open_session`/`pam_close_session` must run as root in the host
ns. The shipped resolution is Mechanism D: a deliberately-unsandboxed
privileged unit (`halmasuit-session`) that PID 1 socket-activates →
host namespace. Hardened halmasuit asks it, over SO_PEERCRED-
authenticated IPC, only after the greetd state machine reaches
PAM-verified `start_session`; that unit runs the `pam_systemd` tail
and `execve`s the session in the host ns. halmasuit stays fully
hardened; the privileged surface stays tiny and separately auditable;
no `CAP_SYS_ADMIN` anywhere.

## See also

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — the design halmasuit implements
- [`RESEARCH.md`](RESEARCH.md) — empirically validated architectural foundations (drm-master-probe Phase 0 + Phase 1)
