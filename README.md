# halmasuit

Halmasuit is a Linux **system compositor**. One Wayland server can start in
the initramfs and keep rendering through shutdown. The greeter and the
user's desktop compositor (niri) are both clients, so signing in does
not require handing the display from one server to another.

## Status

Start with the [recovery plan](PLAN.md). Halmasuit has reached a nested
niri session on Gnomon's NVIDIA GPU. The last attended experiment also
recorded home-directory errors. The physical firmware handoff, desktop
usability and shutdown still need verification together.

The system can start in the initramfs, host a graphical LUKS prompt and
survive `switch_root`. The session broker handles PAM and launches the
greeter and authenticated session. Halmasuit switches to the session once
the broker reports it open and the client commits a nonempty buffer.

## Architecture

### Crate map

| Crate | Role |
|---|---|
| `halmasuit` | The compositor binary. smithay-based Wayland server; drives the greetd protocol via calloop; asks the broker to spawn the greeter; relays the auth/session lifecycle to the `halmasuit-session` broker (per-greeter `BrokerEpisode`, non-blocking broker calloop source). Holds no PAM, no credentials, no escalation capability post-drop (keeps only `CAP_KILL`). Runs in both initramfs (via `services.halmasuit.fromInitrd.enable`) and rootfs. |
| `halmasuit-luks` | Initramfs password agent. It monitors systemd requests, displays a layer-shell prompt and replies through the requesting socket. |
| `halmasuit-session` | Socket-activated root broker. It selects the PAM service, owns the authentication worker and launches the greeter. One worker owns one PAM handle through session teardown. |
| `halmasuit-session-ipc` | Pure wire contract (types + codec) for the compositor↔broker relay, incl. the one-way `BrokerToCompositor` session-lifecycle frames. `#![forbid(unsafe_code)]`. |
| `halmasuit-introspect` | Schema-stable `Event` enum + `tracing-subscriber` JSON sink. Every state transition lands in journald as one JSON line. `#![forbid(unsafe_code)]`. |
| `halmasuit-greetd` | Clean-room greetd wire protocol + fully sans-IO state machine + `Listener` (SO_PEERCRED authz, 0660 mode) + per-fd `Connection`. Links no libpam; relays to the broker. `#![forbid(unsafe_code)]`. |
| `halmasuit-vm-client` | Test-only greetd-protocol CLI driver. Used by the VM tests to exercise auth flows deterministically. |
| `drm-master-probe` | Research crate, not v2 production. Validated the empirical foundations of Phase A + Phase B (`DRM_IOCTL_SET_MASTER` survival across `setresuid`, fork, and `switch_root` + exec). |

Other components include the wallpaper decoder, the `halmasuit-cli`
diagnostic tools and the protocol test clients. See [Cargo.toml](Cargo.toml)
for the workspace list.

### Runtime flow

1. Halmasuit clears its capability bounding set before starting threads,
   acquires the display and draws the wallpaper. In initramfs mode it
   hosts the disk unlock prompt and survives the move to the real root.
2. It prepares the Wayland and greetd sockets, drops privileges, audits
   all threads and asks the session broker to start a greeter asynchronously.
3. The greeter talks to halmasuit. The event loop relays the authentication
   conversation to the broker, which manages PAM and launches the session
   as the authenticated user.
4. Halmasuit waits for both the broker's `SessionOpened` and a nonempty
   session buffer. It switches foreground to nested niri. On logout the
   compositor can show the greeter again.
5. On system shutdown the compositor continues rendering the wallpaper.
   An explicit service stop releases the display to the console.

## Boot and session security

The [security model](ARCHITECTURE.md#security-analysis) describes the
privileged boot window and which process owns each decision. Use a shader
such as Hexrain for animation through disk unlock. Video decoding waits
for the compositor to drop privileges.

Leave the LUKS file options unset for keyboard entry. For unattended
unlock, provision a root-only file in the initramfs before the agent starts
and set `services.halmasuit.luks.passphraseRuntimePath` to its absolute
path as a string. The old `passphraseFile` option copied its input into the
world-readable Nix store. Only public test data belongs in its replacement
`insecureTestPassphraseFile`.

## Console shortcuts

**Ctrl+Alt+Shift+Esc** shows Halmasuit diagnostics. **Ctrl+Alt+K** toggles
a [live kernel log window](PLAN.md#live-kernel-output) when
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

The [local preview](PLAN.md#preview-a-dissolve-locally) renders a saved
firmware logo into an animated shader with `just preview` (PNGs) or
`just preview-video` (MP4). It needs no VM or display takeover.
With a wallpaper configured, set
`services.halmasuit.rendering.firmwareDissolve = "fit";` to enable
the [live dissolve](PLAN.md#live-firmware-dissolve) on the primary output.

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
