# halmasuit

Halmasuit is a Linux **system compositor**. One Wayland server can start in
the initramfs and keep rendering through shutdown. The greeter and the
user's desktop compositor (niri) are both clients, so signing in does
not require handing the display from one server to another.

## Continuity on NixOS

The desktop profile starts Halmasuit in the initramfs. One renderer owns
the display from its first Linux frame through graphical disk unlock,
sign-in, lock, logout and shutdown. The firmware handoff happens earlier.
A GPU driver can still retrain the link and blank a monitor before that
first frame. See the [NVIDIA measurements](design/nvidia-boot-handoff.md).

With Halmasuit as a flake input, add the profile to the host's modules
and disable any existing display manager.

```nix
{ inputs, ... }: {
  imports = [ inputs.halmasuit.nixosModules.continuity ];
}
```

This selects Mesa, Hexrain, the hosted DMS greeter, hosted Niri and the
system lock. Configure the host's early GPU drivers and encrypted volumes
as usual. For NVIDIA, set `services.halmasuit.rendering.backend = "nvidia"`
and configure the host driver and any required initrd EGL plugins.
The profile includes no experimental firmware or driver patches.
Use `nixosModules.halmasuit` for a custom desktop or rootfs-only setup.

Before the first boot, check that the login account's UID and primary GID
are both at least 1000. The broker rejects lower IDs. Keep the last working
generation in the boot menu and stage this change with `nixos-rebuild boot`.
A running desktop cannot switch to an initramfs renderer in place.

## Display layout

Halmasuit places the outputs side by side and draws one continuous
wallpaper. The hosted DMS greeter displays one login panel. Hosted niri
provides separate workspaces and fullscreen windows on each monitor.

The nested session uses one transparent parent window for input and
one Wayland subsurface per monitor for rendering. The first commit
shows all monitors together. Each monitor then uses its own frame
callbacks. The layout currently follows Halmasuit's boot-time connector
order at scale one. Hotplug and changes to physical display modes from
inside niri remain future work.

The system can start in the initramfs, host a graphical LUKS prompt and
survive `switch_root`. Systemd supervises the greeter. The session broker
handles PAM and launches the authenticated desktop. Halmasuit switches to the session once
the broker reports it open and the client commits a nonempty buffer.

## Fullscreen gaming

The continuity profile enables adaptive sync independently on each
eligible head while hosted Niri shows a fullscreen window. Use
`nix run .#frame-report -- capture hosted DP-3 ~/frame-pair` inside
Niri to chart frame delivery and submission-to-presentation timings.
See [fullscreen refresh and frame delivery](design/frame-delivery.md)
for the matched standalone run, hardware checks and measurement limits.

## Wallpaper inside a desktop

[Wallpaper events](design/wallpaper-events.md) let Hexrain, custom GLSL
and video respond to boot, login, lock and shutdown. Hosted Niri also
reports fullscreen changes, so a game on one monitor can dim the other.

The NixOS Niri session and extra Niri desktops start `halmasuit-wallpaper`.
For Sway, replace the default background command with
`exec halmasuit-wallpaper`. A custom session launcher must put the
client on PATH and `export HALMASUIT_DISPLAY="$WAYLAND_DISPLAY"` before
starting the nested compositor. The client uses a background layer with
an empty input region. Native blur can sample the pixels behind a window.
The boot layout at scale one is required.

Halmasuit exports only its own wallpaper. The current transport uses
a fenced GLES readback, a sealed file and a client-side copy to
`wl_shm`. Animated backgrounds reuse the system shader or video frame
and can lag a refresh or more. Each head can request at most about
30 frames per second. Static images are cached. There is no DMA-BUF
handoff yet.

Run `halmasuit-wallpaper --provide /path/to/image.png` in the login to
share a still image across its desktops. It stretches to each monitor.
Stopping that process restores the system feed. The provider runs as
the user and talks only to the background clients. It cannot change
the host wallpaper. Removing the client leaves the transparent Niri
desktop over Halmasuit's own background.

## Switching and locking desktops

These are independent opt-ins for an existing Halmasuit deployment.

```nix
services.halmasuit = {
  niriSession.enable = true;
  multipleDesktops = true;
  fastUserSwitching = true;
  systemLock = true;
};
```

**Another desktop under this login.** From the primary niri session, run
`halmasuit-desktop run niri` or `halmasuit-desktop run sway` with Sway
installed. Wait for the new compositor to map its first frame, then run
`halmasuit-desktop next`. Bind the command in each desktop so you can
switch back. For example, inside the niri `binds` block use
`Super+F11 { spawn "halmasuit-desktop" "next"; }` and in Sway use
`bindsym Mod4+F11 exec halmasuit-desktop next`. Use regular bindings
that are unavailable on the lock screen.

Windows remain with the compositor that created them. Closing an extra
desktop closes its windows. Logging out of the primary ends that login
and its extra desktops. A nested lock covers its own compositor. Programs
running as the same user share authority over desktop selection.

**Lock this login.** With `systemLock`, run `halmasuitctl lock` inside the
hosted desktop. It succeeds after a protected frame flips on every head.
A timeout leaves the login parked. `halmasuitctl status` prints `unlocked`,
`pending` or `locked`. Use `watch` for changes. All desktops in the login
stay hidden until fresh PAM authentication at the system greeter. The
selected desktop resumes if it is still running. No unlock command exists.

Configure `greeterCommand` as for login. Use the `dms-hosted` package for
both DankGreeter and the hosted shell to get account preselection, lock
actions, idle and status integration. The niri session exports
`HALMASUIT_DISPLAY` and `HALMASUIT_SYSTEM_LOCK=1`. Standalone DMS keeps
its nested locker. Fast user switching is optional.

Halmasuit listens for logind lock and sleep requests. Sleep delay depends
on logind granting the inhibitor and allowing time for presentation.
Forced sleep can bypass that delay. The output layout is fixed at startup.
A missing flip or untracked active CRTC prevents acknowledgment.

**Another user.** Press Ctrl+Alt+F12 to return to the greeter with your
login still running. This takes the place of the VT12 shortcut when
enabled. Sign in as another account for a separate desktop or sign back
in as yourself to return to the same windows. If you locked the nested
desktop first, its lock remains in place. Parked applications keep running.
Save work before logging out or powering off.

**Media when switching users.** Enable or disable fast switching with a
boot generation and reboot. The policy changes physical device permissions
system-wide. Concurrent logins use private PipeWire graphs. Only the selected
login can feed the seat0 playback provider. Ordinary lock keeps playback
and stops both capture devices. Switching users withdraws all three routes.
Camera and microphone sharing are opt-in. Run `halmasuit-camera` or
`halmasuit-microphone` in the active login, then use Ctrl+Alt+Shift+C
or Ctrl+Alt+Shift+M respectively to approve or stop sharing. The banner
appears on each display. Approval shares with that login's PipeWire graph,
so other apps in that login can use it too. See the
[device settings and limitations](design/seat-topology.md#p9-device-access-across-user-switches).
For normal logind device access, leave `fastUserSwitching` off.
`multipleDesktops` and `systemLock` work independently.

## Architecture

### Crate map

| Crate | Role |
|---|---|
| `halmasuit` | The unprivileged Wayland compositor. It owns scanout and relays bounded authentication messages through calloop. |
| `halmasuit-bootstrap` | Opens seat devices, drops all privilege and execs the renderer in the same PID. |
| `halmasuit-input` | Opens one hotplugged input device for the renderer under a separate account. |
| `halmasuit-greeter-supervisor` | Runs the greeter as its own system user until the greeter exits or the renderer closes the connection. |
| `halmasuit-luks` | Initramfs password agent. It monitors systemd requests, displays a layer-shell prompt and replies through the requesting socket. |
| `halmasuit-session` | Socket-activated root broker. It selects the PAM service, owns the authentication worker and launches the authenticated desktop. One worker owns one PAM handle through session teardown. |
| `halmasuit-session-ipc` | Pure wire contract (types + codec) for the compositor↔broker relay, incl. the one-way `BrokerToCompositor` session-lifecycle frames. `#![forbid(unsafe_code)]`. |
| `halmasuit-introspect` | Schema-stable `Event` enum + `tracing-subscriber` JSON sink. Every state transition lands in journald as one JSON line. `#![forbid(unsafe_code)]`. |
| `halmasuit-greetd` | Clean-room greetd wire protocol + fully sans-IO state machine + `Listener` (SO_PEERCRED authz, 0660 mode) + per-fd `Connection`. Links no libpam; relays to the broker. `#![forbid(unsafe_code)]`. |
| `halmasuit-vm-client` | Test-only greetd-protocol CLI driver. Used by the VM tests to exercise auth flows deterministically. |
| `drm-master-probe` | Research crate, not v2 production. Validated the empirical foundations of Phase A + Phase B (`DRM_IOCTL_SET_MASTER` survival across `setresuid`, fork, and `switch_root` + exec). |

Other components include the wallpaper decoder, the `halmasuit-cli`
diagnostic tools and the protocol test clients. See [Cargo.toml](Cargo.toml)
for the workspace list.

### Runtime flow

1. The bootstrap acquires the display, controlling VT and input devices.
   The renderer starts with a dedicated UID and GID, empty groups and zero
   capabilities. In the initrd it draws the wallpaper and hosts disk unlock.
2. Rootfs systemd publishes socket readiness in the shared `/run`.
   Halmasuit opens a connection that starts a greeter service. Its lifetime
   follows that connection, including if the renderer dies.
3. The greeter talks to halmasuit. The event loop relays the authentication
   conversation to the broker, which manages PAM and launches the session
   as the authenticated user on a fresh Wayland socket.
4. Halmasuit waits for both the broker's `SessionOpened` and a nonempty
   session buffer. It switches foreground to nested niri. On logout the
   compositor can show the greeter again.
5. On system shutdown the compositor continues rendering the wallpaper.
   An explicit service stop releases the display to the console.

## Boot and session security

The [security model](ARCHITECTURE.md#security-analysis) describes the
device handoff, login boundaries and trust placed in the renderer.
The renderer can see all input and displayed content, including during
disk unlock. The privileged session broker alone links libpam.

Leave the LUKS file options unset for keyboard entry. During early boot,
`halmasuit-luks` shows a centered panel over the running wallpaper when
systemd requests a passphrase. Type the passphrase and press **Enter**.
**Backspace** removes a character and **Esc** cancels the request.
Four dots mean the field contains input of any length. Silent requests
show no typing feedback. If cryptsetup asks again for the same volume,
the panel returns with an empty field and a retry message.

For unattended unlock, provision a root-only file in the initramfs before the agent starts
and set `services.halmasuit.luks.passphraseRuntimePath` to its absolute
path as a string. The old `passphraseFile` option copied its input into the
world-readable Nix store. Only public test data belongs in its replacement
`insecureTestPassphraseFile`.

## Console shortcuts

**Ctrl+Alt+Shift+Esc** shows the compositor phase and broker status.
This shortcut works even while locked. For more detail, switch to a
recovery VT with `Ctrl+Alt+F<n>` and sign in. `halmasuit logs` uses
your journal permissions. `halmasuit windows` shows foreground PIDs
only to root and returns an empty list to other users.

**Ctrl+Alt+K** toggles a [live kernel log window](PLAN.md#live-kernel-output) when
`services.halmasuit.diagnostic.kernelLog = true;`. **Esc** closes either
view. Kernel output is off by default because anyone at the keyboard
can see it before login and while locked.

## Build and develop

Requires Nix with flakes enabled.

```bash
nix develop          # rust + cargo tooling + qemu + lints
just check           # local CI checks and unit tests
just test-vm-only login-flash halmasuit-session-handover
just test-vm         # complete headless sweep
```

Use `just check` during development and `just test-vm-only <name>` to
exercise one VM contract on a fresh boot when its inputs change. Run the
full sweep once at the task boundary. Nix can reuse successful checks.
Compatible cases share a boot in the sweep and retain their individual
names for debugging.

The sweep evaluates eight gates per Nix process by default. To reduce
peak evaluator memory, try `HALMASUIT_VM_BATCH_SIZE=4 just test-vm`.
The separate jobs argument limits concurrent builds within each batch.
Timing-sensitive checks still run alone. A failure in any batch fails
the sweep after the remaining batches finish.

The [snapshot probe](tests/snapshot-lab/README.md) is an opt-in experiment.
Restoring guest state leaves files in writable host shares unchanged.

The [local preview](PLAN.md#preview-a-dissolve-locally) renders a saved
firmware logo into an animated shader with `just preview` (PNGs) or
`just preview-video` (MP4). It needs no VM or display takeover.
With a wallpaper configured, set
`services.halmasuit.rendering.firmwareDissolve = "fit";` to enable
the [live dissolve](PLAN.md#live-firmware-dissolve) when the primary output
keeps its existing mode. A modeset starts directly on the wallpaper.

For interactive debugging of a VM test with an attached QEMU
window: `just test-vm-drive <name>`. See `Justfile` for the rest.

## Deeper documentation

- **[ARCHITECTURE.md](ARCHITECTURE.md)** — design, threat model,
  capability posture, roadmap. Read this to understand *why*
  halmasuit looks the way it does.
- **[PLAN.md](PLAN.md)** — implementation plan, current in-scope
  status table, resolved + open decisions.
- **[RESEARCH.md](RESEARCH.md)** — empirically-validated foundations
  (DRM master persistence across `setresuid` and `switch_root` +
  `execve`), via the `drm-master-probe` Phase 0–3 experiments.
- **[CLAUDE.md](CLAUDE.md)** — repo-specific instructions for AI
  agents working in this codebase: hard rules, working conventions,
  ecosystem caveats.

## License

Dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. This matches the Rust-Wayland infrastructure tier
(smithay, wlroots, Weston). The choice to re-derive the greetd
wire protocol locally — rather than depend on upstream `greetd_ipc`,
which is GPL-3.0-only — preserves this posture; see
[`crates/halmasuit-greetd/src/lib.rs`](crates/halmasuit-greetd/src/lib.rs)
for the protocol-spec citation and clean-room rationale.
