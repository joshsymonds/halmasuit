# Halmasuit

Halmasuit is a Linux system compositor. Sign in and the desktop appears
over the same wallpaper you saw at disk unlock. One Wayland server owns
the display while the greeter and desktop take turns in the foreground.
There is no display server restart at login.

[Preview Hexrain transitions](https://halmasuit.dev/#boot) · [Explore the backdrops](https://halmasuit.dev/backdrops/) · [Make your own](design/backdrops.md) · [Native Studio editor and CLI](design/studio/native.md)

## Continuity on NixOS

**Technical preview for NixOS flake users.** Start with a spare machine
or a VM. The [installation and rollback guide](design/getting-started.md)
covers early GPU drivers, the hosted desktop and recovery. Before you
install, check the [compatibility matrix](design/getting-started.md#compatibility)
and verify that your login's UID and primary GID are both at least 1000.

The [continuity profile](nix/continuity.nix) replaces the display manager.
It starts Halmasuit in the initramfs with [Hexrain](design/hexrain/),
hosts the graphical LUKS prompt if needed, and runs DankGreeter,
[Niri](nix/niri-hosted.nix) and [DankMaterialShell](nix/dms-hosted.nix)
(DMS). The same renderer stays up through lock, logout and shutdown.
Continuity starts at its **first Linux frame**. A driver can blank the
monitor earlier during [firmware handoff](design/nvidia-boot-handoff.md).

The renderer runs without capabilities. A separate privileged
[session broker](crates/halmasuit-session/src/broker.rs) handles PAM.
Halmasuit keeps the greeter in front until the broker opens the session
and the desktop submits a nonempty frame. The [profile test](tests/continuity.nix)
drives sign-in and logout. The [handover test](tests/halmasuit-session-handover.nix)
checks frame continuity, input and two independent Niri outputs.

## Inside the desktop

Run `halmasuitctl lock` to park the entire login. The system greeter
requires fresh authentication to resume it. `halmasuitctl status` reports
`unlocked`, `pending` or `locked`. See the [first boot checks](design/getting-started.md#first-boot).

<details>
<summary>Wallpaper, extra desktops and user switching</summary>

With system lock enabled, hosted Niri lets the live system wallpaper show
through its desktop. It keeps a copy for screenshots, screencasts and blur.
This avoids showing a pre-lock wallpaper when the desktop resumes.
[Record the transition](tests/film/) in a disposable VM.

For frosted windows, set `blur true` in the Niri window rule's
`background-effect` block. With `xray false`, Niri blurs the wallpaper
and the windows underneath together. With `xray true`, only the wallpaper
shows through the blur. The window must have transparent or translucent
pixels for either effect to show.

Hosted Niri starts `halmasuit-wallpaper` on the background layer. Run
`halmasuit-wallpaper --provide /path/to/image.png` to share a still
across this login's desktops. Stop the provider to restore the system
feed. The host wallpaper stays unchanged. In Sway use
`exec halmasuit-wallpaper` in place of the default background. Custom
launchers must put the client on PATH and export
`HALMASUIT_DISPLAY="$WAYLAND_DISPLAY"` before starting the nested compositor.

With `services.halmasuit.multipleDesktops = true;`, run
`halmasuit-desktop run niri` or `halmasuit-desktop run sway` (with Sway
installed). Bind `halmasuit-desktop next` in both desktops so you can
switch back. Use bindings unavailable on the lock screen. Each desktop
keeps its own windows. A nested locker protects just that desktop.
Logging out of the primary closes all desktops in that login.

With `services.halmasuit.fastUserSwitching = true;`, **Ctrl+Alt+F12**
parks the login and opens the greeter in place of switching to VT12.
Sign in again to resume or use another account. Parked apps keep running.
This option changes device access system-wide. Read the
[playback and capture rules](design/seat-topology.md#p9-device-access-across-user-switches)
before enabling it. Reboot to enter or leave this configuration.

</details>

The [desktop reference](design/desktop-reference.md) covers display layout,
wallpaper transport, additional sessions, lock behavior and console shortcuts.

## Fullscreen gaming

The continuity profile permits adaptive sync independently on each
eligible display when a fullscreen window matches Niri’s VRR policy.
Use on-demand refresh and window rules to keep terminals at fixed refresh.
Use
`nix run .#frame-report -- capture hosted DP-3 ~/frame-pair` inside
Niri to chart frame delivery and submission-to-presentation timings.
See [fullscreen refresh and frame delivery](design/frame-delivery.md)
for the matched standalone run, hardware checks and measurement limits.

## Explore

- [Try a backdrop](design/backdrops.md) or study [Hanami](backdrops/hanami/), [Aurora](backdrops/aurora/),
  and [Horizon](backdrops/horizon/). [Wallpaper events](design/wallpaper-events.md)
  let a shader respond to login, lock or a fullscreen window.
- Read the [architecture and threat model](ARCHITECTURE.md), the
  [DRM experiments](RESEARCH.md) or the [test plan](PLAN.md).
- [Contribute code or artwork](CONTRIBUTING.md). The [Arch packaging
  work](packaging/arch/) is experimental. The installation guide targets NixOS.

## Get involved

Use GitHub Discussions for [Q&A](https://github.com/joshsymonds/halmasuit/discussions/categories/q-a),
[Show and tell](https://github.com/joshsymonds/halmasuit/discussions/categories/show-and-tell),
[Ideas](https://github.com/joshsymonds/halmasuit/discussions/categories/ideas)
and [Hardware Reports](https://github.com/joshsymonds/halmasuit/discussions/categories/general).
[Report a reproducible bug](https://github.com/joshsymonds/halmasuit/issues/new/choose)
or [report a vulnerability privately](SECURITY.md).

## License

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The
[greetd protocol implementation](crates/halmasuit-greetd/src/lib.rs)
is derived from the public wire specification.
