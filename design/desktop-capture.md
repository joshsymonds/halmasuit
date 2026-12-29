# Application-driven camera and microphone capture

**Proposed scope.** Keep the current login-wide permission boundary for fast switching. Opening a source requests consent without a terminal command. The trusted outer banner should explicitly ask “Share camera with all apps in this login?” Use equivalent wording for the microphone. Other clients with access to the same UID’s PipeWire graph can join while sharing continues. Exclusive per-app sharing would require sandbox enforcement, authenticated application identity and removal of alternate media paths.

## Permission and identity

* **Camera.** Publish an idle `Video/Source` with `media.role=Camera` so discovery precedes consent. Sandboxed clients use the existing [Camera portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Camera.html) through `AccessCamera` and `OpenPipeWireRemote`. The [WirePlumber policy](https://flatpak.github.io/xdg-desktop-portal/docs/pipewire.html) exposes matching cameras to permitted clients. A remembered permission or open remote never authorizes hardware capture.
* **Microphone.** Publish `Audio/Source` for PipeWire and pipewire-pulse clients. [PipeWire portal roles](https://docs.pipewire.org/page_portal.html) currently cover Camera only. [Flatpak PulseAudio access](https://docs.flatpak.org/en/latest/sandbox-permissions.html) can include microphone input. Preserve existing sandbox restrictions.
* **Identity.** The [portal frontend](https://flatpak.github.io/xdg-desktop-portal/docs/security-model.html) identifies sandbox callers for its own permission policy. Native clients can connect directly and [register their own application IDs](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.host.portal.Registry.html). Never authorize or identify a recipient from graph metadata, window titles or claimed PIDs. The provider authenticates the adapter’s original PAM login. It cannot identify downstream readers.

## Integration

1. Start an unprivileged capture adapter alongside playback through `nix/seat-audio.nix`, tied to the login leader pidfd. Publish only configured classes. Replace manual publishers in this mode. Preserve existing hardware ownership, broker protocol and capabilities.
2. On the first active consumer link to a [streaming source](https://docs.pipewire.org/page_streams.html), connect once to the existing class provider and verify its peer UID. Enumeration and passive links alone do nothing. Treat `request` as pending. Supply only black or silence pending approval. Close on timeout or last unlink.
3. Retain the outer compositor’s independent Ctrl+Alt+Shift+C and M approvals, fresh nonces, indicators and stop actions. Forward complete frames or PCM packets through bounded queues outside the compositor. Never select fallback hardware.
4. On stop, last reader, graph failure or provider loss, close the connection, discard pending data and retire buffers. Wait for zero active links before rearming to prevent persistent readers from repeatedly prompting. Require fresh demand and consent after withdrawal. System lock, switch, VT loss, suspend and logout retain the existing provider cutoff barrier. Only authenticated withdrawal or verified provider exit releases handoff. Previously delivered bytes cannot be recalled.

## Acceptance evidence

Extend `tests/halmasuit-fast-switch.nix` with a sandboxed Camera portal client and native PipeWire and Pulse readers. Verify discovery and cached permissions without device opens, sandbox denial, independent approvals, a second native reader joining, cancellation, last unlink and stop with a reader held open. Stall a reader across lock and switch. Verify hardware closure, separation of synthetic media across logins and fresh consent on return.
