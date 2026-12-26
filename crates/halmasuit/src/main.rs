// halmasuit — Linux system compositor.
//
// Long-lived display-server process owning the GPU from
// `graphical.target` to shutdown. Hosts the greeter and the user
// session as nested wayland clients of itself, replacing greetd
// entirely. The convergence epic (#12) made halmasuit's protocol
// surface conformant for arbitrary Qt 6 + GTK 4 toolkits:
//
//   wayland.xml core (6):   wl_compositor, wl_subcompositor, wl_shm,
//                           wl_output, wl_seat (kbd/ptr/touch),
//                           wl_data_device_manager
//   stable (5):             xdg_wm_base, wp_viewporter, wp_presentation,
//                           zwp_linux_dmabuf_v1, zwp_tablet_manager_v2
//   unstable (4):           zxdg_output_manager_v1, zxdg_exporter_v2,
//                           zwp_pointer_gestures_v1,
//                           zwp_primary_selection_device_manager_v1
//   staging (5):            xdg_activation_v1, wp_fractional_scale_v1,
//                           wp_cursor_shape_manager_v1, xdg_wm_dialog_v1,
//                           xdg_toplevel_icon_manager_v1
//   Qt parity (2):          zxdg_decoration_manager_v1,
//                           zwp_text_input_manager_v3
//   GTK parity (3):         zwp_idle_inhibit_manager_v1,
//                           zwp_keyboard_shortcuts_inhibit_manager_v1,
//                           wp_single_pixel_buffer_manager_v1
//   wlr family (1):         zwlr_layer_shell_v1
//
// Render path: GLES + DrmCompositor via smithay. Output mode is the
// real DRM mode from the kernel; on the SKIP/no-DRM test bypass a
// synthesized 1280×800@60 Hz placeholder stands in. See
// ARCHITECTURE.md for the full design and roadmap.

mod broker_relay;
mod broker_session;
mod console_font;
mod context;
mod cursor;
#[cfg(feature = "frame_audit")]
mod dbus;
mod dbus_compositor1;
mod diagnostic;
mod drm;
#[cfg(feature = "frame_audit")]
mod frame_audit;
mod input_hotplug;
mod kernel_log;
mod layer_focus;
#[cfg(feature = "frame_audit")]
mod offscreen;
#[cfg(feature = "preview")]
mod preview;
#[cfg(feature = "frame_audit")]
mod recorder;
mod render_node;
mod session_env;
mod swap_gate;
mod task_caps;
mod vt_switch;
mod wallpaper;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
// calloop's `Mode` and smithay's `output::Mode` collide; rename calloop's
// to keep the smithay one as `Mode` (used more often).
use calloop::{
    EventLoop, Interest, LoopHandle, Mode as CalloopMode, PostAction, RegistrationToken,
};
use std::os::fd::{AsRawFd, OwnedFd};

use halmasuit_greetd::server::{SpawnRequest, bind_socket, peer_credentials};

use crate::broker_session::{BrokerEpisode, connect_broker};
use halmasuit_introspect::{Event, Phase, ShutdownReason, emit};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState,
    Event as InputEventTrait, InputEvent, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent,
};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::desktop::layer_map_for_output;
use smithay::desktop::{PopupKind, PopupManager};
use smithay::input::keyboard::FilterResult;
use smithay::input::pointer::{AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::shell::wlr_layer::{
    Layer, LayerSurface, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::socket::ListeningSocketSource;
use tracing_subscriber::EnvFilter;

/// Maximum concurrent greetd connections halmasuit will accept. The
/// SO_PEERCRED check authorises only the configured greeter uid, so
/// the cap protects against a buggy or compromised greeter looping
/// on connect(). A real greeter opens one connection at a time;
/// reaching this cap is a runaway signal.
const MAX_GREETD_CONNECTIONS: usize = 4;

/// Compositor state passed to calloop callbacks. Holds the smithay
/// per-protocol state structs and the greetd-connection map; each new
/// protocol adds its `*State` here as it lands.
#[allow(
    clippy::struct_excessive_bools,
    reason = "frame_pending / shutdown_armed / shutting_down / \
              should_exit are semantically distinct \
              lifecycle bits (per-tick render coalesce / shutdown-signal \
              arming / post-shutdown render gating / explicit stop \
              signaling). Folding them into a bitflag enum would obscure \
              call-site intent without removing the per-flag cost."
)]
struct HalmasuitState {
    display_handle: DisplayHandle,
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    seat_state: SeatState<Self>,
    /// The single `wl_seat` (keyboard + pointer). libinput events are
    /// routed here and forwarded to the keyboard-focused client.
    seat: Seat<Self>,
    // OutputManagerState exists to keep the xdg_output_manager global
    // alive; nothing reads the field directly (delegate_dispatch2! handles
    // dispatch via the type), hence the leading underscore.
    _output_manager_state: OutputManagerState,
    /// The smithay `Output`s representing halmasuit's displays — one
    /// per connected DRM connector (extended multi-output), each on its
    /// own CRTC. Constructed from the real DRM modes in the production
    /// path (a single synthesized 1920×1080 on the SKIP bypass). Always
    /// non-empty; `outputs[0]` is the primary (leftmost, at x=0; honors
    /// `services.halmasuit.rendering.primaryOutput`). Read by the
    /// `WlrLayerShellHandler` to route new layer surfaces to the
    /// correct per-output `LayerMap`, and by the commit handler to
    /// build render elements from those layers.
    outputs: Vec<Output>,
    shm_state: ShmState,
    /// wlr-layer-shell global state. New layer surfaces (BACKGROUND /
    /// BOTTOM / TOP / OVERLAY) land in `new_layer_surface` and get
    /// mapped into the per-output `LayerMap` (accessed via
    /// `layer_map_for_output`). Composited in z-order during
    /// `render_with_elements` from the commit-driven render path.
    layer_shell_state: WlrLayerShellState,
    /// `zwp_linux_dmabuf_v1` state. The global is created at startup
    /// from the renderer's supported dmabuf formats, with default
    /// feedback naming the opened DRM device's render node as main
    /// device (version 6); without a render node it stays at version 3.
    /// The `dmabuf_state` field stores the smithay-side bookkeeping and
    /// is referenced via `DmabufHandler`. On the SKIP (no-DRM)
    /// path there is no renderer, so no global is advertised —
    /// clients fall back to wl_shm cleanly. R10 (convergence).
    dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    /// The dmabuf global handle. `None` on the SKIP path (no
    /// renderer → no formats to advertise).
    _dmabuf_global: Option<smithay::wayland::dmabuf::DmabufGlobal>,
    /// `wp_presentation` global state. Created at startup with
    /// `CLOCK_MONOTONIC`. Clients use this to receive
    /// `wp_presentation_feedback.presented` for surfaces that asked
    /// for it; halmasuit emits the events from the VBlank handler.
    /// R9 (convergence).
    _presentation_state: smithay::wayland::presentation::PresentationState,
    /// Monotonic counter for the presentation `sequence` field —
    /// increments once per VBlank. R9.
    presentation_seq: u64,
    /// Cursor image state — the latest `wl_pointer.set_cursor` from
    /// the focused client. R8b tracks this; R8b-render will
    /// composite the `Surface` variant as an overlay above the
    /// foreground tree at `PointerHandle::current_location()` minus
    /// the surface's hotspot. Today the field is set but not
    /// rendered — clients' `set_cursor` succeeds (no protocol error)
    /// but no visible cursor appears.
    cursor_status: CursorImageStatus,
    /// P1 (review-round-3): coalesce per-commit repaints.
    /// `commit()` is called once per `wl_surface.commit` — a single
    /// logical frame from a Qt/GTK client commonly fires 10+ commits
    /// (root + N subsurfaces + cursor + popups). Pre-fix the commit
    /// handler synchronously called `repaint()` each time, burning
    /// the GPU on a tree that wouldn't update visibly until the next
    /// VBlank anyway. Now the commit handler just sets this flag;
    /// the main loop drains it once between dispatch and
    /// flush_clients, doing one repaint per dispatch cycle regardless
    /// of how many commits arrived. Swap / layer-destroy /
    /// toplevel-destroy still render synchronously because those are
    /// rare visible-state transitions that benefit from immediate
    /// feedback.
    frame_pending: bool,
    /// Cached output mode (width, height in logical pixels).
    /// `Output::current_mode()` is an Arc-locked lookup; pointer +
    /// touch input handlers call it at libinput event rate (up to
    /// 1000/s for gaming mice) for clamping / absolute-coord
    /// transform. v1's output mode is fixed at startup (no hot-plug),
    /// so caching here removes the lock from every input event. The
    /// `(1280, 800)` default mirrors the SKIP/no-DRM bypass mode.
    output_size: (i32, i32),
    /// Cached VBlank refresh period derived once from the output's
    /// `current_mode()`. Recomputing `1_000_000_000_000 / refresh_mhz`
    /// every VBlank closure runs is wasteful and pointless — the mode
    /// is stable across the compositor's lifetime in v1. Used by the
    /// presentation-feedback `Refresh::fixed(...)` payload.
    refresh_period: std::time::Duration,
    /// `wp_viewporter` state (Phase B). Smithay handles all the
    /// crop+scale logic via the protocol's own state; this field
    /// just owns the global. Both Qt 6 and GTK 4 bind viewporter
    /// for HiDPI fractional-scale composition / subsurface scaling.
    _viewporter_state: smithay::wayland::viewporter::ViewporterState,
    /// `wp_fractional_scale_manager_v1` state (Phase B). HiDPI
    /// fractional-scale negotiation; smithay manages the per-surface
    /// scale advertisement.
    _fractional_scale_state: smithay::wayland::fractional_scale::FractionalScaleManagerState,
    /// `wp_single_pixel_buffer_manager_v1` state (Phase B). GTK 4
    /// uses this for solid-color backgrounds without allocating a
    /// shm/dmabuf.
    _single_pixel_buffer_state: smithay::wayland::single_pixel_buffer::SinglePixelBufferState,
    /// `zwp_pointer_gestures_v1` state (Phase B). GTK 4 touchpad
    /// gesture protocol — swipe / pinch / hold passthrough.
    _pointer_gestures_state: smithay::wayland::pointer_gestures::PointerGesturesState,
    /// `zwp_tablet_manager_v2` state (Phase B). Tablet input
    /// (stylus, eraser, tablet pad). Both toolkits expose tablet
    /// API; protocol is the wire layer.
    _tablet_manager_state: smithay::wayland::tablet_manager::TabletManagerState,
    /// `zxdg_decoration_manager_v1` state (Phase B). Qt 6 binds
    /// this to ask whether to draw its own titlebar; halmasuit
    /// hosts one fullscreen toplevel and draws no decorations, so
    /// we always answer `ServerSide` (= "no decoration is the
    /// server's contribution"; client also draws none).
    _xdg_decoration_state: smithay::wayland::shell::xdg::decoration::XdgDecorationState,
    /// `xdg_activation_v1` state (Phase B). Qt 6 / GTK 4 use this
    /// to ask for window activation. halmasuit's foreground is
    /// driven by the greeter→session lifecycle, not by client
    /// activation requests — we accept tokens (default) and
    /// log+ignore the activation requests themselves. Field is
    /// `pub`(crate) because the handler returns a `&mut` to it.
    xdg_activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    /// `zwp_idle_inhibit_manager_v1` state (Phase B). GTK 4 binds.
    /// halmasuit has no idle behavior in v1; inhibit/uninhibit are
    /// no-ops protocol-side, smithay tracks the inhibitor set.
    _idle_inhibit_state: smithay::wayland::idle_inhibit::IdleInhibitManagerState,
    /// `zwp_keyboard_shortcuts_inhibit_manager_v1` state (Phase B).
    /// Physical console chords stay with the host. Inhibitors are
    /// tracked but never activated.
    keyboard_shortcuts_inhibit_state:
        smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
    /// `xdg_foreign_v2` state (Phase B). KDE / GNOME settings panels
    /// and dialog-spawning toolkit code use this to export/import
    /// toplevel handles across processes. halmasuit hosts a single
    /// fullscreen toplevel per phase so cross-client embedding is
    /// inert in v1; smithay tracks handles via the handler's
    /// `xdg_foreign_state()` accessor.
    xdg_foreign_state: smithay::wayland::xdg_foreign::XdgForeignState,
    /// `xdg_wm_dialog_v1` state (Phase B). GTK 4 / Qt 6 use this to
    /// mark a toplevel as a modal/non-modal dialog. halmasuit takes
    /// no action on the hint — smithay's default no-op
    /// `dialog_hint_changed` is fine.
    _xdg_dialog_state: smithay::wayland::shell::xdg::dialog::XdgDialogState,
    /// `xdg_toplevel_icon_manager_v1` state (Phase B). Modern Qt 6 /
    /// GTK 4 set toplevel icons via this protocol. halmasuit shows
    /// no titlebars or task list in v1 so the icon is unused; smithay
    /// caches the request, default no-op `set_icon` handler is fine.
    _xdg_toplevel_icon_manager: smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager,
    /// `wl_data_device_manager` state (Phase B — first focus-bearing
    /// semantic protocol). The `wayland.xml` core selection/DnD
    /// global. halmasuit hosts one fullscreen toplevel per phase so
    /// cross-client DnD is non-existent in v1; selection (clipboard)
    /// routing between clients is handled internally by smithay. The
    /// handler returns `&mut` from `data_device_state()`, so the
    /// field is `pub`(crate)-visible without the leading underscore.
    data_device_state: smithay::wayland::selection::data_device::DataDeviceState,
    /// `zwp_primary_selection_device_manager_v1` state (Phase B —
    /// second focus-bearing protocol). X11-style middle-click primary
    /// buffer. Shares the single `SelectionHandler` impl with
    /// `data_device_state` (smithay routes both via
    /// `SelectionTarget::{Primary,Clipboard}`). Field is `pub`(crate)
    /// because `PrimarySelectionHandler::primary_selection_state`
    /// returns `&mut`.
    primary_selection_state: smithay::wayland::selection::primary_selection::PrimarySelectionState,
    /// `zwp_text_input_manager_v3` state (Phase B — third and final
    /// focus-bearing protocol). Qt-mandatory IME protocol. halmasuit
    /// hosts no input-method server (input-method-v2 is out of the
    /// 25-protocol scope), so clients that bind text-input-v3 won't
    /// get IM service — but they bind successfully, can call
    /// `enable`/`disable`, and the compositor tracks focus through
    /// `TextInputSeat::text_input().set_focus(...)`. Stored as a
    /// field (anvil discards) so the global's lifetime is explicit.
    _text_input_manager_state: smithay::wayland::text_input::TextInputManagerState,
    /// `wp_cursor_shape_manager_v1` state (Phase B — staging tier).
    /// Clients call `set_shape(serial, shape)` to request a named
    /// cursor (Default, Pointer, Text, etc.). Smithay routes the
    /// request directly through `SeatHandler::cursor_image` as
    /// `CursorImageStatus::Named(CursorIcon)`, which halmasuit's
    /// R8b-state implementation already stores. Visible cursor
    /// compositing is the orthogonal R8b-render follow-up.
    _cursor_shape_state: smithay::wayland::cursor_shape::CursorShapeManagerState,
    /// Layer roles for which `Event::ClientFirstFrame` has already
    /// been emitted (emit-once-per-role). The visual-backdrop
    /// continuity assertion keys off the first
    /// `ClientFirstFrame { role: Background }`.
    seen_layer_roles: std::collections::HashSet<halmasuit_introspect::LayerRole>,
    /// The single fullscreen xdg_toplevel composited above the splash
    /// (greeter/session). v1 is one output, no window management — at
    /// most one toplevel is the foreground.
    foreground_toplevel: Option<ToplevelSurface>,
    /// Smithay popup tracker. `track_popup` on `new_popup`,
    /// `commit` per surface commit, `cleanup` once per VBlank.
    /// Popup grabs (`grab` handler) still log-and-ignore until R8
    /// wires `wl_seat` for pointer routing — at that point the grab
    /// will go through `PopupManager::grab_popup` and a `PopupGrab`
    /// installed on the seat's pointer.
    popups: PopupManager,
    /// Which client is the foreground, driven by the greetd lifecycle
    /// (req 17): `Greeter` until `start_session` succeeds, then
    /// `Session`. Gates keyboard focus (greeter layer vs session
    /// toplevel) so focus follows the lifecycle, not connection order.
    foreground: halmasuit_introspect::Foreground,
    /// The direct-open libinput context. halmasuit
    /// opens `/dev/input/event*` directly (no libseat brokerage; R2.3)
    /// while still root via `setup_libinput_direct`; libinput holds
    /// the OwnedFds across the subsequent privilege drop. Set in BOTH
    /// deployments: the rootfs path enumerates at startup, and the
    /// initramfs path enumerates too (the interactive LUKS prompt is a
    /// `wl_keyboard` client and needs seat input pre-pivot). `None` only
    /// on the SKIP (no-DRM/dev) path or if initramfs enumeration found no
    /// devices. `graceful_shutdown` removes its sources so the calloop
    /// loop stops dispatching against the input subsystem during shutdown.
    libinput: Option<DirectInput>,

    // ── greetd I/O ──────────────────────────────────────────────────────
    /// LoopHandle for inserting per-connection sources from inside
    /// callbacks (specifically the listener's accept handler).
    loop_handle: LoopHandle<'static, Self>,
    /// Per-connection state, keyed by an opaque monotonic id captured
    /// in each connection's calloop callback closure.
    connections: HashMap<usize, ConnState>,
    /// Monotonic counter for fresh connection ids.
    next_conn_id: usize,
    /// PAM service (`/etc/pam.d/<service>`) — the `pam_start` hint sent
    /// to the broker in `BeginAuth`. Authoritative identity is always
    /// the broker's PAM-resolved `Success` (Epic R8), never this.
    pam_service: String,
    /// Path of the privileged `halmasuit-session` broker socket
    /// (`SOCK_SEQPACKET`). Each greeter episode `connect`s a fresh
    /// channel here and owns it for the whole episode (Amendment A6).
    broker_socket: PathBuf,
    /// Absolute path of halmasuit's Wayland socket, handed to every
    /// session it relays as `WAYLAND_DISPLAY` (see `session_env`).
    wayland_socket: PathBuf,
    /// Authorised greeter UID; connections from any other uid are
    /// dropped by `handle_listener_ready`.
    greeter_uid: u32,
    /// Epic #47 R2.1 + Task #21: gates the SIGTERM handler. False until
    /// halmasuit is fully booted past the boot-pivot kill-spree window;
    /// true thereafter (when a SIGTERM is a genuine stop/shutdown, not
    /// the pivot spree).
    ///
    /// In the fromInitrd deployment, `systemd-shutdown --switch-root`
    /// SIGTERMs every initramfs process during the boot pivot. halmasuit
    /// MUST survive that (the whole point of the fromInitrd shape). The
    /// subtlety (Task #21): that spree SIGTERM is SENT while we are still
    /// in the initramfs, but our calloop can PROCESS it shortly after
    /// `Phase::RootfsReady` — so arming at RootfsReady is too early (the
    /// spree SIGTERM would be misread as a post-boot stop). The flag is
    /// therefore flipped true at `Phase::Deprivileged` in
    /// `run_post_pivot_setup`, which is reached only after the broker
    /// handshake + greeter spawn + privilege drop — comfortably past the
    /// spree window. A SIGTERM with this flag false is the boot spree
    /// (ignored; survival is carried by `SurviveFinalKillSignal` and the
    /// broker root-fd handoff).
    ///
    /// In rootfs-only mode (`services.halmasuit.enable=true`, no
    /// fromInitrd) there is no boot pivot, so the flag starts true at
    /// construction.
    shutdown_armed: bool,
    /// Pair intercepted presses with their releases even if focus or
    /// the modifier state changes while the key is down.
    intercepted_keys: std::collections::HashSet<smithay::backend::input::Keycode>,
    overlay: Option<Overlay>,
    kernel_log: Option<kernel_log::KernelLog>,
    /// Epic #71 R-honest.6: last journal tail fetched off-thread for
    /// the diagnostic overlay (the last 20 `halmasuit.service` lines).
    /// Populated by the overlay-journal calloop channel; read by
    /// `compose_overlay_text`. Empty until the first fetch lands.
    overlay_journal: String,
    /// Epic #71 R-honest.6: sender for the overlay-journal calloop
    /// channel. On overlay-open, a detached worker runs `journalctl`
    /// and sends the tail here; the channel handler recomposes +
    /// re-renders. `None` only if the channel failed to register
    /// (the overlay then shows an empty journal section).
    journal_tx: Option<calloop::channel::Sender<String>>,
    /// Epic #71 R-honest.7: the compositor's HOME vt fd — opened in the
    /// root startup window and made the `VT_PROCESS` controller. Retained
    /// for the process lifetime so the relsig / acqsig handlers can
    /// `VT_RELDISP` the cooperative-switch handshake against it. `None`
    /// when no home VT is configured (`HALMASUIT_HOME_VT` unset).
    vt_fd: Option<std::os::fd::OwnedFd>,
    /// Epic #71 R3.3: state shared with the Compositor1 DBus server
    /// thread. Holds the startup `Instant` (for `GetUptime`) and
    /// an `Arc<AtomicU64>` frame counter (R3.x will wire the
    /// render path to update it). Cloned into the DBus thread at
    /// startup; subsequent writes from the calloop thread are
    /// visible to DBus readers via atomic load.
    dbus_state: dbus_compositor1::CompositorObservability,
    /// Epic #47 R2.2: set by `graceful_shutdown` after the wallpaper-
    /// only recomposite. The render path observes this to keep the
    /// wallpaper plane composited (no greeter, no session toplevel)
    /// from now until the kernel halts the process. On a REAL system
    /// shutdown halmasuit keeps painting through the
    /// rootfs→shutdownRamfs pivot via SurviveFinalKillSignal + the
    /// shutdownRamfs storePaths wiring (probe-validated by
    /// halmasuit-shutdown-probe-phase{0,1,2}) — it never voluntarily
    /// blacks the screen mid-shutdown.
    ///
    /// This flag is ALSO the discriminator for the SIGTERM handler
    /// (Task #21): a SIGTERM that arrives with `shutting_down` already
    /// true was preceded by logind's `PrepareForShutdown` (a real
    /// shutdown → survive); a SIGTERM with it still false is a plain
    /// `systemctl stop halmasuit` → clean exit (see `should_exit`).
    shutting_down: bool,
    /// Task #21: set by the SIGTERM handler on a plain `systemctl stop`
    /// (a SIGTERM with no preceding `PrepareForShutdown`). The main loop
    /// breaks when this is true, dropping `HalmasuitState` — which drops
    /// `DrmBackend`, closing the DRM fd → releasing master → the kernel
    /// hands scanout back to fbcon, which repaints the tty1 getty. A
    /// visible blink in that handoff is fine: the no-flash invariant is
    /// about automatic transitions (boot / greeter→session / real
    /// shutdown), NOT about a human deliberately stopping the
    /// compositor. Stopping the display server is supposed to drop you
    /// to a console.
    should_exit: bool,
    /// Task #21: logind delay-inhibitor lock fd, acquired at startup so
    /// that `PrepareForShutdown(true)` is delivered+latched BEFORE
    /// systemd proceeds to stop the unit — closing the race where a
    /// shutdown's SIGTERM could otherwise beat `PrepareForShutdown` and
    /// be misclassified as a plain stop (→ clean exit → a black screen
    /// mid-shutdown, the one outcome we must never produce). Dropped
    /// inside `graceful_shutdown` AFTER `shutting_down` is latched, which
    /// releases systemd to continue. `None` if the Inhibit call failed
    /// (e.g. polkit denied / no logind) — the handler then relies on the
    /// in-practice PrepareForShutdown-before-SIGTERM ordering the
    /// re-entry-bail already depends on.
    shutdown_inhibitor: Option<std::os::fd::OwnedFd>,
    /// Whether halmasuit is running in the Phase-B initramfs. Drives the
    /// LUKS-prompt path: `new_toplevel` emits `LuksPromptShown` and
    /// configures the toplevel as a centered self-sized window (vs the
    /// rootfs greeter/session, which is fullscreened). Cached from
    /// `context::is_initramfs()` at construction so the per-map handler
    /// needn't stat `/etc/initrd-release`.
    in_initramfs: bool,
    /// Held so the registered listener token survives for the lifetime
    /// of the compositor; calloop drops the source on shutdown.
    greetd_listener_token: Option<RegistrationToken>,

    /// The GLES + GBM + DrmCompositor stack. Constructed in `main()`
    /// while still root via [`drm::setup_drm_direct`]; the underlying
    /// DRM fd's master designation survives the subsequent `setresuid`
    /// to the compositor user (drm-master-probe Phase 1).
    ///
    /// Mutated from the calloop callback for `DrmEvent::VBlank` —
    /// each vblank acks the previous frame and (currently) re-renders
    /// the same brand clear color. Subsequent epic subtasks (B.3+)
    /// will populate the element list with wl_clients.
    ///
    /// `None` only when `HALMASUIT_SKIP_DRM_MASTER` was set (dev/test
    /// bypass); production deployments never see this.
    drm_backend: Option<drm::DrmBackend>,

    /// calloop registration of the DRM event source. Holding this
    /// token keeps the page-flip event stream wired into the event
    /// loop; dropping it would silently unregister vblank handling.
    _drm_token: Option<RegistrationToken>,

    /// Greeter we spawned at startup, held as a pid + pidfd pair.
    /// The pidfd is the kernel-anchored signal target (race-free
    /// across pid recycling — `pidfd_send_signal(2)`); the pid is
    /// retained for the introspection event field. SIGKILLed by the
    /// Amendment-A5 swap gate (`apply_swap_action`) when BOTH keys are
    /// in (`SessionOpened` + the session client's first non-empty
    /// frame) — the greeter stays visible underneath until then, then
    /// releases halmasuit's foreground slot as the session takes it
    /// (no flash). The SIGCHLD reaper picks up the zombie. `None` when
    /// `HALMASUIT_GREETER_COMMAND` was unset OR the slot was already
    /// consumed by the swap kill.
    greeter: Option<GreeterHandle>,

    /// One swap gate per broker-launched session. Its keys and
    /// authorisation expire together, even on a pre-swap disconnect.
    session: Option<ActiveSession>,
    /// Epic #35 R1: two-key gate for the wallpaper→greeter visible
    /// swap, symmetric with the session gate (greeter→session). The renderer-
    /// visible foreground is `Wallpaper` until BOTH
    /// (`greeter_spawned`, `greeter_first_frame`) arrive. Reset to a
    /// fresh gate at each `broker_spawn_greeter` (a respawn starts a
    /// new episode). gen-400's first-greeter flash was caused by the
    /// absence of this gate — the audit event `ForegroundChanged{
    /// to: Greeter}` fired immediately on `broker_spawn_greeter`, and
    /// the project had no symmetric second-key gate for this boundary.
    greeter_swap: swap_gate::GreeterSwapGate,
    /// Compositor-monotonic baseline for `wl_callback.done(uint time)`.
    /// `start_time.elapsed()` is `CLOCK_MONOTONIC`-by-construction, so
    /// the timestamps we hand to `wl_surface.frame` callbacks satisfy
    /// the spec's monotonic-non-decreasing requirement (Wayland
    /// Appendix A). Truncated to u32 ms at the call site (~49.7-day
    /// wrap, per the protocol wire format).
    start_time: std::time::Instant,
}

/// Greeter identity post-spawn. The pidfd is the load-bearing
/// authoritative reference to the greeter process — sending
/// signals through it is immune to the pid-reuse race that
/// raw `kill(pid, …)` exhibits after SIGCHLD reaps the entry.
struct GreeterHandle {
    pid: u32,
    pidfd: std::os::fd::OwnedFd,
}

/// Per-client metadata. smithay's `CompositorHandler` requires us to
/// store a `CompositorClientState` per client; we tuck it inside our
/// `ClientData` impl so it's automatically cleaned up on disconnect.
struct ClientState {
    compositor_state: CompositorClientState,
    /// Broker episode that admitted this SO_PEERCRED uid at accept.
    /// A connection left over from a previous login by the same user
    /// cannot provide the next login's first frame or trigger its logout.
    session_connection: Option<usize>,
    /// SO_PEERCRED pid of the connecting peer, captured at accept
    /// (Epic #71 R-honest.4). Surfaced via the `Compositor1`
    /// `ListWindows` snapshot — kernel-attested, NEVER client-asserted
    /// (CLAUDE.md "always SO_PEERCRED on the socket").
    pid: u32,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

impl HalmasuitState {
    /// Route one libinput event to the seat. Keyboard keys go to the
    /// keyboard-focused client; pointer events (motion, button, axis)
    /// go to the keyboard-focused client as well — halmasuit hosts
    /// one fullscreen surface at a time, so the surface under the
    /// pointer trivially equals the keyboard focus. Per-protocol
    /// `frame()` batching is emitted after each event group.
    fn dispatch_libinput(&mut self, event: InputEvent<LibinputInputBackend>) {
        match event {
            InputEvent::Keyboard { event } => {
                let Some(keyboard) = self.seat.get_keyboard() else {
                    return;
                };
                let serial = SERIAL_COUNTER.next_serial();
                let time = event.time();
                let code = event.key_code();
                let key_state = event.state();
                // Epic #71 system chords: intercept BEFORE forwarding
                // to the focused client.
                //
                //   R2.1: Ctrl+Alt+F1..F12 → VT switch. xkb resolves
                //         the modifier+F-key combination to a unique
                //         XF86Switch_VT_<N> keysym so the modifier
                //         check is structurally embedded in the keysym.
                //   R3.1: Ctrl+Alt+Shift+Esc (Linux SAK) → toggle the
                //         diagnostic overlay. Plain Esc resolves to
                //         XK_Escape regardless of modifiers; we must
                //         inspect ModifiersState explicitly.
                //   Ctrl+Alt+K → toggle the optional live kernel log.
                //   R3.1: bare Esc while the overlay is open → close
                //         the overlay.
                //
                // System chords are HARDCODED per Epic #71's anti-
                // patterns — never user-configurable.
                let chord_press = matches!(key_state, smithay::backend::input::KeyState::Pressed);
                let action: Option<ChordAction> = keyboard.input::<ChordAction, _>(
                    self,
                    code,
                    key_state,
                    serial,
                    time,
                    |state, mods, handle| {
                        if !chord_press {
                            if state.intercepted_keys.remove(&code) {
                                return FilterResult::Intercept(ChordAction::Release);
                            }
                            return FilterResult::Forward;
                        }
                        let keysym = handle.modified_sym().raw();
                        if state.kernel_log.is_some()
                            && mods.ctrl
                            && mods.alt
                            && !mods.shift
                            && !mods.logo
                            && matches!(keysym, 0x6b | 0x4b)
                        {
                            return FilterResult::Intercept(ChordAction::OverlayToggle(
                                Overlay::Kernel,
                            ));
                        }
                        if state.overlay.is_some()
                            && diagnostic::is_dismiss_key(keysym)
                            && !mods.ctrl
                            && !mods.alt
                            && !mods.shift
                            && !mods.logo
                        {
                            return FilterResult::Intercept(ChordAction::OverlayDismiss);
                        }
                        if state.shutting_down {
                            return FilterResult::Forward; // no keyboard focus during teardown
                        }
                        if let Some(vt) = vt_switch::detect_vt_chord(keysym) {
                            return FilterResult::Intercept(ChordAction::VtSwitch(vt));
                        }
                        if diagnostic::detect_overlay_chord(keysym, mods.ctrl, mods.alt, mods.shift)
                        {
                            return FilterResult::Intercept(ChordAction::OverlayToggle(
                                Overlay::Diagnostics,
                            ));
                        }
                        FilterResult::Forward
                    },
                );
                if let Some(action) = action {
                    self.handle_chord_action(code, action);
                }
            }
            _ if self.shutting_down => {}
            InputEvent::PointerMotion { event } => self.on_pointer_relative_motion(&event),
            InputEvent::PointerMotionAbsolute { event } => {
                self.on_pointer_absolute_motion(&event);
            }
            InputEvent::PointerButton { event } => self.on_pointer_button(&event),
            InputEvent::PointerAxis { event } => self.on_pointer_axis(&event),
            InputEvent::TouchDown { event } => self.on_touch_down(&event),
            InputEvent::TouchUp { event } => self.on_touch_up(&event),
            InputEvent::TouchMotion { event } => self.on_touch_motion(&event),
            InputEvent::TouchFrame { event: _ } => self.on_touch_frame(),
            InputEvent::TouchCancel { event: _ } => self.on_touch_cancel(),
            _ => {
                // Tablet, switch — not in v1 scope. Future epics.
            }
        }
    }
}

/// Epic #71 system-chord action dispatched by `dispatch_libinput`'s
/// keyboard filter. The filter inspects keysym+modifiers and emits
/// the matching variant; the caller (`handle_chord_action`) acts on
/// it with `&mut self` access to the state.
#[derive(Debug, Clone, Copy)]
enum ChordAction {
    Release,
    /// R2.1 Ctrl+Alt+F<N> → switch to VT N.
    VtSwitch(u8),
    /// R3.1 Ctrl+Alt+Shift+Esc → toggle the diagnostic overlay.
    OverlayToggle(Overlay),
    /// R3.1 bare Esc while overlay is open → close the overlay.
    OverlayDismiss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overlay {
    Diagnostics,
    Kernel,
}

impl HalmasuitState {
    /// Dispatch a system-chord action detected by the keyboard
    /// filter in `dispatch_libinput`. One method so the filter
    /// closure stays small + each action's implementation can
    /// borrow `&mut self` cleanly.
    fn handle_chord_action(&mut self, code: smithay::backend::input::Keycode, action: ChordAction) {
        if !matches!(action, ChordAction::Release) {
            self.intercepted_keys.insert(code);
        }
        match action {
            ChordAction::Release => {}
            ChordAction::VtSwitch(vt) => self.trigger_vt_switch(vt),
            ChordAction::OverlayToggle(kind) => {
                self.overlay = (self.overlay != Some(kind)).then_some(kind);
                self.apply_overlay_state();
            }
            ChordAction::OverlayDismiss => {
                self.overlay = None;
                tracing::info!("diagnostic overlay dismissed via Esc");
                self.apply_overlay_state();
            }
        }
    }

    /// Refresh only while visible. The normal dispatch loop also runs
    /// on static wallpapers and after the shutdown pivot.
    fn refresh_kernel_log(&mut self, opening: bool) {
        let Some(log) = self.kernel_log.as_mut() else {
            return;
        };
        match log.refresh(opening) {
            Ok(false) if !opening => return,
            Ok(_) => tracing::info!(sequence = ?log.sequence(), "KERNEL_LOG_UPDATE"),
            Err(e) => {
                tracing::warn!(error = %e, "kernel log read failed");
                self.kernel_log = None;
                self.overlay = None;
                if let Some(backend) = self.drm_backend.as_mut() {
                    backend.set_overlay(None);
                }
                self.frame_pending = true;
                return;
            }
        }
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_overlay_text(log.text());
        }
        self.frame_pending = true;
    }

    fn apply_overlay_state(&mut self) {
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_overlay(self.overlay);
        }
        if self.overlay == Some(Overlay::Kernel) {
            self.refresh_kernel_log(true);
        } else if self.overlay == Some(Overlay::Diagnostics) {
            let text = self.compose_overlay_text();
            // Marker for the VM test: headless renders black, so the
            // gate asserts THIS (overlay opened + real content built),
            // not pixels. `content_len` proves the composer ran with
            // real data, not an empty stub.
            tracing::info!(
                content_len = text.len(),
                "OVERLAY_OPEN: diagnostic content composed"
            );
            if let Some(backend) = self.drm_backend.as_mut() {
                backend.set_overlay_text(text);
            }
            // Off-thread journal fetch; its calloop-channel handler
            // recomposes + re-renders with the journal tail.
            if let Some(tx) = self.journal_tx.clone() {
                spawn_overlay_journal_fetch(tx);
            }
        } else {
            tracing::info!("OVERLAY_CLOSE: diagnostic overlay hidden");
        }
        self.frame_pending = true;
    }

    /// Epic #71 R-honest.6: compose the diagnostic-overlay text from
    /// the live observability store (phase / broker / windows — the
    /// SAME values `org.halmasuit.Compositor1` exposes, so the overlay
    /// and `halmasuit status` can never disagree) plus the last-known
    /// journal tail fetched off-thread. Pure read; no IO.
    fn compose_overlay_text(&self) -> String {
        use std::fmt::Write as _;
        let phase = dbus_compositor1::current_phase_name();
        let broker = dbus_compositor1::broker_state_name();
        let windows = self
            .dbus_state
            .windows
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut s = String::new();
        s.push_str("halmasuit diagnostic overlay\n");
        s.push_str("(esc to close)\n\n");
        let _ = writeln!(s, "phase:  {phase}");
        let _ = writeln!(s, "broker: {broker}");
        let _ = writeln!(s, "windows: {}", windows.len());
        for (pid, app_id, title) in &windows {
            let _ = writeln!(s, "  [{pid}] {app_id} {title}");
        }
        s.push_str("\n--- journal (last 20) ---\n");
        s.push_str(&self.overlay_journal);
        s
    }

    /// Epic #71 R2.1: drive the broker-mediated VT-switching IPC
    /// Epic #71 R-honest.7 (home-VT model): request a switch to
    /// `target_vt`. Called from `dispatch_libinput`'s keyboard filter
    /// on `Ctrl+Alt+F<target_vt>`.
    ///
    /// halmasuit owns its HOME vt as the `VT_PROCESS` controller (set up
    /// once at startup), so a switch is a plain `VT_ACTIVATE(target_vt)`
    /// on that controlling-tty fd — NOT a grab of the target VT. The
    /// kernel, seeing the home VT is `VT_PROCESS`, sends relsig to us;
    /// `handle_vt_relsig` drops DRM master + `VT_RELDISP(release)` and
    /// the kernel then completes the switch to `target_vt` (a getty /
    /// the recovery console). Switching back fires acqsig →
    /// `handle_vt_acqsig`. `VT_ACTIVATE` returns immediately; the
    /// release/acquire is async on the VT signalfd, so this never blocks
    /// the calloop thread. No-op (logged) if no home VT is configured.
    fn trigger_vt_switch(&self, target_vt: u8) {
        use std::os::fd::AsFd as _;
        let Some(vt_fd) = self.vt_fd.as_ref() else {
            tracing::warn!(target_vt, "VT switch chord ignored: no home VT configured");
            return;
        };
        match vt_switch::vt_activate(vt_fd.as_fd(), target_vt) {
            Ok(()) => tracing::info!(
                target_vt,
                "VT_ACTIVATE requested; switching to tty{target_vt}"
            ),
            Err(e) => tracing::warn!(target_vt, error = %e, "VT_ACTIVATE failed"),
        }
    }

    /// Epic #71 R-honest.7: handle the kernel's VT relsig —
    /// "release your VT, someone's switching away". Per the systemd
    /// #21388 ordering, drop DRM master FIRST, then `VT_RELDISP` with
    /// the RELEASE arg so the kernel completes the switch to the
    /// incoming VT. No-ops with a log if we hold no VT controller fd.
    fn handle_vt_relsig(&self) {
        use std::os::fd::AsFd as _;
        let Some(vt_fd) = self.vt_fd.as_ref() else {
            tracing::warn!("VT relsig with no home VT fd; ignoring");
            return;
        };
        let fd = vt_fd.as_fd();
        if let Some(backend) = self.drm_backend.as_ref()
            && let Err(e) = backend.pause()
        {
            tracing::warn!(error = %e, "DRM pause on VT relsig failed");
        }
        match vt_switch::vt_reldisp(fd, vt_switch::VT_RELDISP_RELEASE) {
            Ok(()) => tracing::info!("VT_RELSIG_HANDLED: DRM paused + VT_RELDISP(release)"),
            Err(e) => tracing::warn!(error = %e, "VT_RELDISP(release) failed"),
        }
    }

    /// Epic #71 R-honest.7: handle the kernel's VT acqsig —
    /// "your VT is active again". Reacquire DRM master, then
    /// `VT_RELDISP` with the ACKACQ arg to confirm the acquire.
    fn handle_vt_acqsig(&self) {
        use std::os::fd::AsFd as _;
        let Some(vt_fd) = self.vt_fd.as_ref() else {
            tracing::warn!("VT acqsig with no home VT fd; ignoring");
            return;
        };
        let fd = vt_fd.as_fd();
        if let Some(backend) = self.drm_backend.as_ref()
            && let Err(e) = backend.resume()
        {
            tracing::warn!(error = %e, "DRM resume on VT acqsig failed");
        }
        match vt_switch::vt_reldisp(fd, vt_switch::VT_RELDISP_ACKACQ) {
            Ok(()) => tracing::info!("VT_ACQSIG_HANDLED: DRM resumed + VT_RELDISP(ackacq)"),
            Err(e) => tracing::warn!(error = %e, "VT_RELDISP(ackacq) failed"),
        }
    }

    /// Output-local pointer focus + surface origin for a pointer at
    /// `location`. Returns `None` if no input-accepting surface exists.
    /// The keyboard-focused surface sits at the output origin (0, 0);
    /// a popup of it under the pointer (a greeter dropdown's list),
    /// topmost first, takes the pointer at its own origin.
    fn pointer_focus(
        &self,
        location: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) -> Option<(
        WlSurface,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        let popups: Vec<_> = PopupManager::popups_for_surface(&focus).collect();
        for (popup, offset) in popups.into_iter().rev() {
            // Hit-test the popup's surface tree (its buffers and input
            // regions), not its window geometry, which a client need
            // not set.
            let origin = offset - popup.geometry().loc;
            if let Some((surface, at)) = smithay::desktop::utils::under_from_surface_tree(
                popup.wl_surface(),
                location,
                origin,
                smithay::desktop::WindowSurfaceType::ALL,
            ) {
                return Some((surface, at.to_f64()));
            }
        }
        Some((focus, smithay::utils::Point::from((0.0_f64, 0.0_f64))))
    }

    /// Clamp absolute pointer coords to the output extents.
    fn clamp_pointer(
        &self,
        pos: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) -> smithay::utils::Point<f64, smithay::utils::Logical> {
        let (w_i, h_i) = self.output_size;
        let (w, h) = (f64::from(w_i), f64::from(h_i));
        smithay::utils::Point::from((pos.x.clamp(0.0, w), pos.y.clamp(0.0, h)))
    }

    fn on_pointer_relative_motion<E: PointerMotionEvent<LibinputInputBackend>>(&mut self, evt: &E) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let delta = evt.delta();
        let mut location = pointer.current_location() + delta;
        location = self.clamp_pointer(location);
        let focus = self.pointer_focus(location);
        pointer.motion(
            self,
            focus,
            &MotionEvent {
                location,
                serial,
                time: evt.time(),
            },
        );
        pointer.frame(self);
        // R8b-render: feed the cursor render position.
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_pointer_location(location);
        }
    }

    fn on_pointer_absolute_motion<E: AbsolutePositionEvent<LibinputInputBackend>>(
        &mut self,
        evt: &E,
    ) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let (w, h) = self.output_size;
        let location = evt.position_transformed((w, h).into());
        let focus = self.pointer_focus(location);
        pointer.motion(
            self,
            focus,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: evt.time(),
            },
        );
        pointer.frame(self);
        // R8b-render: feed the cursor render position.
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_pointer_location(location);
        }
    }

    fn on_pointer_button<E: PointerButtonEvent<LibinputInputBackend>>(&mut self, evt: &E) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let button = evt.button_code();
        let state: ButtonState = evt.state();
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time: evt.time(),
            },
        );
        pointer.frame(self);
    }

    fn on_pointer_axis<E: PointerAxisEvent<LibinputInputBackend>>(&mut self, evt: &E) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let h = evt
            .amount(Axis::Horizontal)
            .unwrap_or_else(|| evt.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0);
        let v = evt
            .amount(Axis::Vertical)
            .unwrap_or_else(|| evt.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0);
        let mut frame = AxisFrame::new(evt.time()).source(evt.source());
        if h != 0.0 {
            frame = frame
                .relative_direction(Axis::Horizontal, evt.relative_direction(Axis::Horizontal))
                .value(Axis::Horizontal, h);
            if let Some(d) = evt.amount_v120(Axis::Horizontal) {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "wl_pointer.axis_v120 is i32 per protocol; smithay's libinput \
                              backend returns f64 but the source is an integer scancode \
                              from the kernel evdev REL_WHEEL_HI_RES axis, always small \
                              and well within i32"
                )]
                let discrete = d as i32;
                frame = frame.v120(Axis::Horizontal, discrete);
            }
        }
        if v != 0.0 {
            frame = frame
                .relative_direction(Axis::Vertical, evt.relative_direction(Axis::Vertical))
                .value(Axis::Vertical, v);
            if let Some(d) = evt.amount_v120(Axis::Vertical) {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "wl_pointer.axis_v120 is i32 per protocol; smithay's libinput \
                              backend returns f64 but the source is an integer scancode \
                              from the kernel evdev REL_WHEEL_HI_RES axis, always small \
                              and well within i32"
                )]
                let discrete = d as i32;
                frame = frame.v120(Axis::Vertical, discrete);
            }
        }
        if evt.source() == AxisSource::Finger {
            if evt.amount(Axis::Horizontal) == Some(0.0) {
                frame = frame.stop(Axis::Horizontal);
            }
            if evt.amount(Axis::Vertical) == Some(0.0) {
                frame = frame.stop(Axis::Vertical);
            }
        }
        // Suppress unused-import warning when no axis source is Finger:
        let _ = AxisRelativeDirection::Identical;
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    // Touch handlers. halmasuit hosts one fullscreen toplevel/layer
    // surface per phase, so the touch target trivially equals the
    // keyboard focus (same as the pointer model). Touch absolute
    // coords come from the libinput event transformed against the
    // current output extents.

    fn on_touch_down<E: smithay::backend::input::TouchDownEvent<LibinputInputBackend>>(
        &mut self,
        evt: &E,
    ) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        let (w, h) = self.output_size;
        let location = evt.position_transformed((w, h).into());
        let focus = self.pointer_focus(location);
        touch.down(
            self,
            focus,
            &smithay::input::touch::DownEvent {
                slot: evt.slot(),
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: evt.time(),
            },
        );
    }

    fn on_touch_up<E: smithay::backend::input::TouchUpEvent<LibinputInputBackend>>(
        &mut self,
        evt: &E,
    ) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        touch.up(
            self,
            &smithay::input::touch::UpEvent {
                slot: evt.slot(),
                serial: SERIAL_COUNTER.next_serial(),
                time: evt.time(),
            },
        );
    }

    fn on_touch_motion<E: smithay::backend::input::TouchMotionEvent<LibinputInputBackend>>(
        &mut self,
        evt: &E,
    ) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        let (w, h) = self.output_size;
        let location = evt.position_transformed((w, h).into());
        let focus = self.pointer_focus(location);
        touch.motion(
            self,
            focus,
            &smithay::input::touch::MotionEvent {
                slot: evt.slot(),
                location,
                time: evt.time(),
            },
        );
    }

    fn on_touch_frame(&mut self) {
        if let Some(touch) = self.seat.get_touch() {
            touch.frame(self);
        }
    }

    fn on_touch_cancel(&mut self) {
        if let Some(touch) = self.seat.get_touch() {
            touch.cancel(self);
        }
    }

    fn clear_focus_if(&mut self, surface: &WlSurface) {
        if self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .as_ref()
            == Some(surface)
        {
            self.set_keyboard_focus(None);
        }
    }

    /// Point keyboard focus at `surface` (or clear it). No-op if it is
    /// already the focus, to avoid enter/leave churn.
    fn set_keyboard_focus(&mut self, surface: Option<WlSurface>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() == surface {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.on_touch_cancel();
        keyboard.set_focus(self, surface, serial);
        // A handoff can happen with a stationary mouse. Retarget the
        // pointer now so the next click or scroll reaches the new owner.
        if let Some(pointer) = self.seat.get_pointer() {
            let time = smithay::backend::input::InputTime::now();
            if pointer.is_grabbed() {
                pointer.unset_grab(self, serial, time);
            }
            let location = pointer.current_location();
            let focus = self.pointer_focus(location);
            pointer.motion(
                self,
                focus,
                &MotionEvent {
                    location,
                    serial,
                    time,
                },
            );
            pointer.frame(self);
        }
    }

    /// Apply the Amendment-A5 two-key swap-gate decision to the
    /// visible scene. `Swap` (both keys in): SIGKILL the greeter (its
    /// wl_client must release halmasuit's slot before the session
    /// takes it — req 17), flip `foreground` to `Session`, focus the
    /// session toplevel, re-composite. `Revert` (`SessionEnded` or
    /// session-client disconnect, post-swap): foreground back to
    /// `Greeter`, clear focus, re-composite — on logout the splash is
    /// already running underneath and just becomes visible again
    /// (ARCHITECTURE.md), so this is flash-free in the same way the
    /// forward swap is. `None`: nothing changed on screen.
    fn apply_swap_action(&mut self, action: swap_gate::SwapAction) {
        // The broker and pidfd can both report logout after poweroff
        // has begun. Neither is a request to start another greeter.
        if self.shutting_down || self.should_exit {
            return;
        }
        match action {
            swap_gate::SwapAction::None => return,
            swap_gate::SwapAction::Swap => {
                self.foreground_toplevel = self.session.as_mut().and_then(|s| s.pending.take());
                if let Some(g) = self.greeter.take() {
                    let pid = g.pid;
                    match pidfd_send_signal(&g.pidfd, libc::SIGKILL) {
                        Ok(()) => emit(&Event::GreeterTerminated { pid }),
                        Err(e) => {
                            let error = format!("{e}");
                            // A greetd client exits by itself once
                            // `start_session` succeeds, and the broker
                            // reaps it, so ESRCH is the normal case.
                            if e.raw_os_error() == Some(libc::ESRCH) {
                                tracing::debug!(greeter_pid = pid, "greeter already exited");
                            } else {
                                tracing::warn!(
                                    %error,
                                    greeter_pid = pid,
                                    "pidfd_send_signal greeter SIGKILL failed; session proceeds"
                                );
                            }
                            emit(&Event::GreeterKillFailed { pid, error });
                        }
                    }
                }
                self.foreground = halmasuit_introspect::Foreground::Session;
                emit(&Event::ForegroundChanged {
                    to: halmasuit_introspect::Foreground::Session,
                });
                if let Some(t) = self.foreground_toplevel.as_ref() {
                    let s = t.wl_surface().clone();
                    for output in &self.outputs {
                        output.enter(&s);
                    }
                    self.set_keyboard_focus(Some(s));
                }
            }
            swap_gate::SwapAction::Revert => {
                self.foreground = halmasuit_introspect::Foreground::Greeter;
                emit(&Event::ForegroundChanged {
                    to: halmasuit_introspect::Foreground::Greeter,
                });
                self.set_keyboard_focus(None);
                if let Some(t) = self.foreground_toplevel.take() {
                    for output in &self.outputs {
                        output.leave(t.wl_surface());
                    }
                }
                // Epic #35 R1: fresh wallpaper→greeter gate for the
                // respawned greeter's episode.
                self.greeter_swap = swap_gate::GreeterSwapGate::new();
                if let Err(e) = self.respawn_greeter() {
                    tracing::error!(error = %e, "could not request a greeter after logout");
                }
            }
        }
        // Re-composite now so the swap/revert is visible this frame and
        // never via a stale/black intermediate (the no-flash invariant
        // this project exists for). On revert we composite with no
        // foreground toplevel — the persistent splash/backdrop layers
        // are already running underneath.
        let fg_surface = match action {
            swap_gate::SwapAction::Swap => self
                .foreground_toplevel
                .as_ref()
                .map(|t| t.wl_surface().clone()),
            _ => None,
        };
        if let Some(backend) = self.drm_backend.as_mut()
            && let Err(e) =
                backend.render_layer_elements(fg_surface.as_ref(), HALMASUIT_BRAND_CLEAR)
        {
            tracing::warn!(error = %e, "render_layer_elements on swap/revert failed");
        }
    }

    /// Logout runs inside dispatch. Let the broker fork while we keep
    /// presenting the wallpaper and draining the departing client.
    fn respawn_greeter(&self) -> io::Result<()> {
        let channel = request_greeter()?;
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(channel, Interest::READ, CalloopMode::Level),
                |_, channel, state| {
                    match receive_greeter(channel) {
                        Ok(handle) if state.shutting_down || state.should_exit => {
                            let _ = pidfd_send_signal(&handle.pidfd, libc::SIGKILL);
                        }
                        Ok(handle) => {
                            emit(&Event::GreeterSpawned { pid: handle.pid });
                            let _ = state.greeter_swap.greeter_spawned();
                            state.greeter = Some(handle);
                        }
                        Err(e) => tracing::error!(error = %e, "greeter respawn failed"),
                    }
                    Ok(PostAction::Remove)
                },
            )
            .map_err(|e| io::Error::other(e.error))?;
        Ok(())
    }

    /// The primary output (leftmost, at x=0). `outputs` is always
    /// non-empty — both the DRM path and the SKIP path push at least
    /// one. Used as the default target for layer surfaces that name no
    /// output and as the anchor for single-output-era call sites.
    fn primary_output(&self) -> &Output {
        &self.outputs[0]
    }

    /// The env halmasuit sets on a session it relays: its Wayland
    /// socket, and seat0 on the VT it scans out over.
    fn session_env(&self) -> Vec<String> {
        session_env::entries(
            &self.wayland_socket,
            session_env::session_vt(home_vt_from_env()),
        )
    }

    /// Plain-stop graceful close: ask the session client's toplevel to
    /// close via `xdg_toplevel.close`. The session is a NESTED Wayland
    /// compositor (niri); its winit backend turns this into a
    /// `CloseRequested` and shuts itself down, so it disconnects cleanly
    /// instead of being stranded when we subsequently drop the Wayland
    /// socket. Dropping the socket from under a still-running nested
    /// compositor leaves it spinning on `EPIPE` writes — a journal/serial
    /// flood that can starve our own exit. Track the connection even
    /// after the client destroys its last toplevel.
    fn begin_graceful_session_close(&mut self) -> Option<ClientId> {
        if self.foreground != halmasuit_introspect::Foreground::Session {
            return None;
        }
        let toplevel = self.foreground_toplevel.as_ref()?;
        let client = toplevel.wl_surface().client()?;
        toplevel.send_close();
        let _ = self.display_handle.flush_clients();
        tracing::info!("graceful session close requested (xdg_toplevel.close)");
        Some(client.id())
    }

    // Release frame throttling without reporting a presentation for
    // any surface that has already left the scene.
    fn finish_shutdown_callbacks(&self, surface: &WlSurface) {
        if let Some(output) = self.outputs.first() {
            smithay::desktop::utils::send_frames_surface_tree(
                surface,
                output,
                self.start_time.elapsed(),
                None,
                |_, _| Some(output.clone()),
            );
        }
    }
}

impl CompositorHandler for HalmasuitState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("client missing ClientState — every client is inserted with one")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        // Advance smithay's per-surface buffer tracking state — must
        // be called on the ORIGINAL committed surface so smithay's
        // per-surface cache sees the right key. Without it,
        // `render_elements_from_surface_tree` sees no current buffer
        // and the surface paints nothing.
        smithay::backend::renderer::utils::on_commit_buffer_handler::<Self>(surface);

        // R3 (convergence epic): a synchronized subsurface's commit
        // is CACHED at the parent and applied only when the parent
        // commits (wl_subsurface contract). Skip downstream work —
        // smithay holds the state until the parent's commit
        // propagates it (smallvil pattern).
        if smithay::wayland::compositor::is_sync_subsurface(surface) {
            return;
        }
        // A commit on a desync subsurface implicitly commits the root
        // tree, so all remaining work acts on the root.
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        let surface = &root;

        if self.shutting_down {
            self.finish_shutdown_callbacks(surface);
            return;
        }
        self.send_deferred_xdg_initial_configure(surface);
        self.handle_layer_shell_commit(surface);
        self.maybe_emit_session_first_frame(surface);
        self.maybe_focus_foreground_toplevel(surface);
        // P1: coalesce per-commit repaints. The main loop drains
        // `frame_pending` once per dispatch cycle, doing one repaint
        // per N commits instead of N repaints. See the field doc.
        self.frame_pending = true;
    }
}

impl HalmasuitState {
    /// R4 (convergence epic) + R5 (PopupManager): send the deferred
    /// initial xdg-shell configure on the client's first commit, per
    /// xdg-shell.xml `xdg_surface`: "The client must call
    /// wl_surface.commit ... before it will receive the initial
    /// configure event." Smithay canonical pattern (smallvil
    /// `handlers/xdg_shell.rs:152-189`):
    ///   1. Advance the PopupManager state machine for popup
    ///      commits (positioner caching, unmapped→mapped move).
    ///   2. For toplevels: check `is_initial_configure_sent()` on
    ///      the `ToplevelSurface` inventory and send once.
    ///   3. For popups: `find_popup(surface)` returns the
    ///      `PopupKind`; check `is_initial_configure_sent()` and
    ///      send once. Initial popup configure is always allowed
    ///      (smithay returns `NotReactive` only on RE-configure of
    ///      a non-reactive popup).
    fn send_deferred_xdg_initial_configure(&mut self, surface: &WlSurface) {
        self.popups.commit(surface);

        // P3: O(1) toplevel-role + initial-configure-sent check via
        // the surface's data map, before the O(N)
        // toplevel_surfaces().iter().find — which is the only place
        // we can recover the `ToplevelSurface` to call
        // `send_configure()`. The common case (post-initial-configure
        // commits) short-circuits at the data-map check; the rare
        // case (first commit of a toplevel) does one linear scan
        // (over the in-scope toplevel count, currently 1 in v1).
        let needs_initial_configure =
            smithay::wayland::compositor::with_states(surface, |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .is_some_and(|d| !d.lock().unwrap().initial_configure_sent)
            });
        if needs_initial_configure
            && let Some(toplevel) = self
                .xdg_shell_state
                .toplevel_surfaces()
                .iter()
                .find(|t| t.wl_surface() == surface)
                .cloned()
        {
            toplevel.send_configure();
        }
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
        {
            let _ = popup.send_configure();
        }
    }

    /// wlr-layer-shell commit work: send the deferred initial
    /// configure (the spec requires it in response to the client's
    /// first commit, which carries anchor/exclusive-zone/size — so
    /// `arrange` sees the committed anchor state), arrange the layer
    /// map, emit `ClientFirstFrame` on the first buffered commit per
    /// role, and apply focus-follows-foreground on every buffered
    /// commit.
    fn handle_layer_shell_commit(&mut self, surface: &WlSurface) {
        // A layer surface is mapped on exactly one output; find it.
        let Some(output) = self
            .outputs
            .iter()
            .find(|o| {
                layer_map_for_output(o)
                    .layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                    .is_some()
            })
            .cloned()
        else {
            return;
        };
        let mut map = layer_map_for_output(&output);
        let Some(layer) = map
            .layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)
            .cloned()
        else {
            return;
        };
        let initial_configure_sent = smithay::wayland::compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
                .is_some_and(|d| d.lock().unwrap().initial_configure_sent)
        });
        map.arrange();
        // Release the LayerMap lock before `send_configure` and any
        // downstream render path — `render_layer_elements` calls
        // `layer_map_for_output` again on the same output and would
        // re-borrow this same map.
        drop(map);
        if !initial_configure_sent {
            layer.layer_surface().send_configure();
        }

        let (has_buffer, buffer_size) =
            smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| {
                (s.buffer().is_some(), s.buffer_size())
            })
            .unwrap_or((false, None));
        // Epic #42 R3 (gen-406): emit per-commit diagnostic so we can
        // see whether Quickshell ever attaches a buffer to its overlay
        // surfaces. gen-405 had two `new layer surface` events but
        // zero `client_first_frame{overlay}`. This event fires on
        // EVERY commit (including buffer-less initial commits that
        // only carry anchor/exclusive-zone state) so we see the path
        // from "surface registered" through "buffer attached" in
        // sequence. Layer roles are non-secret and bounded volume.
        let role_for_log = match layer.layer() {
            Layer::Background => "background",
            Layer::Bottom => "bottom",
            Layer::Top => "top",
            Layer::Overlay => "overlay",
        };
        tracing::info!(
            target: "halmasuit::wallpaper::diag",
            role = role_for_log,
            has_buffer,
            buffer_w = buffer_size.map(|s| s.w),
            buffer_h = buffer_size.map(|s| s.h),
            foreground = ?self.foreground,
            "layer-shell commit",
        );
        if !has_buffer
            || layer.cached_state().keyboard_interactivity
                == smithay::wayland::shell::wlr_layer::KeyboardInteractivity::None
        {
            self.clear_focus_if(surface);
        }
        if !has_buffer {
            return;
        }

        // Emit `ClientFirstFrame { role }` once per layer role, the
        // first time a surface of that role has a committed buffer
        // halmasuit will composite. Drives the visual-backdrop
        // continuity assertion (Epic #1 req 11). Cheap
        // state-transition marker (not frame_audit-gated).
        let role = match layer.layer() {
            Layer::Background => halmasuit_introspect::LayerRole::Background,
            Layer::Bottom => halmasuit_introspect::LayerRole::Bottom,
            Layer::Top => halmasuit_introspect::LayerRole::Top,
            Layer::Overlay => halmasuit_introspect::LayerRole::Overlay,
        };
        if self.seen_layer_roles.insert(role) {
            emit(&Event::ClientFirstFrame { role });
            // Epic #35 R1: when an Overlay layer surface commits its
            // first non-empty buffer DURING the greeter epoch, that's
            // key 2 of the wallpaper→greeter gate. DMS Quickshell's
            // greeter is a WlrLayer::Overlay surface (see DMS
            // GreeterSurface.qml). Other roles (Background, Bottom,
            // Top) are not the greeter; ignore for the gate. After
            // the session epoch the gate is in Swapped state and any
            // further greeter_first_frame() calls are inert.
            if role == halmasuit_introspect::LayerRole::Overlay
                && self.foreground == halmasuit_introspect::Foreground::Greeter
            {
                let _ = self.greeter_swap.greeter_first_frame();
            }
        }
        // Focus-follows-foreground (req 17): a keyboard-interactive
        // layer client (the greeter) gets keyboard focus only while
        // the foreground is `Greeter`. After `start_session` the
        // foreground is `Session`, so a lingering/teardown greeter
        // layer never steals focus from the session. Among the
        // greeter's layer surfaces, `layer_focus` keeps focus where it
        // is, so repaints never move it between outputs.
        if self.foreground == halmasuit_introspect::Foreground::Greeter
            && layer.cached_state().keyboard_interactivity
                != smithay::wayland::shell::wlr_layer::KeyboardInteractivity::None
        {
            let on_primary = self.outputs.first() == Some(&output);
            if layer_focus::takes_focus(on_primary, self.keyboard_focus_holder()) {
                self.set_keyboard_focus(Some(surface.clone()));
            }
        }
    }

    /// Classify the keyboard's current focus for `layer_focus`: a dead
    /// or absent focus is `Nothing`, and a live layer surface ranks by
    /// whether it sits on the primary (first) output.
    fn keyboard_focus_holder(&self) -> layer_focus::FocusHolder {
        let Some(focus) = self.seat.get_keyboard().and_then(|kb| kb.current_focus()) else {
            return layer_focus::FocusHolder::Nothing;
        };
        if !focus.is_alive() {
            return layer_focus::FocusHolder::Nothing;
        }
        let maps_focus = |output: &Output| {
            layer_map_for_output(output)
                .layer_for_surface(&focus, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                .is_some()
        };
        match self.outputs.iter().position(maps_focus) {
            Some(0) => layer_focus::FocusHolder::PrimaryLayer,
            Some(_) => layer_focus::FocusHolder::SecondaryLayer,
            None => layer_focus::FocusHolder::NonLayer,
        }
    }

    /// Stage only the session's mapped xdg toplevel. A cursor, popup,
    /// or other surface from the same process cannot supply the frame.
    /// Keep it out of rendering, focus and presentation callbacks until
    /// the broker's SessionOpened has arrived too.
    fn maybe_emit_session_first_frame(&mut self, surface: &WlSurface) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if self.foreground == halmasuit_introspect::Foreground::Session
            || surface_session(surface) != Some(session.connection)
        {
            return;
        }
        let mapped = smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| {
            s.buffer_size().is_some_and(|sz| sz.w > 0 && sz.h > 0)
        })
        .unwrap_or(false);
        if !mapped {
            session.withdraw(surface);
            return;
        }
        if !session.swap.awaiting_first_frame() {
            return;
        }
        let Some(toplevel) = self
            .xdg_shell_state
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface)
            .cloned()
        else {
            return;
        };
        session.pending = Some(toplevel);
        emit(&Event::SessionClientFirstFrame);
        let a = session.swap.session_first_frame();
        self.apply_swap_action(a);
    }

    /// Focus-follows-foreground (req 17 / R13b): the foreground
    /// xdg_toplevel gets keyboard focus on its first buffered commit.
    /// The function runs every commit but is bound to the
    /// foreground_toplevel identity check + has-buffer guard, so it
    /// becomes effective exactly once per toplevel mapping. Applies
    /// to BOTH the greeter (greeter-niri's toplevel) and the session
    /// (the broker-execed session leader's toplevel) — keystrokes
    /// flow into whatever client owns the foreground surface, which
    /// is the chain visual-dankgreeter exercises end-to-end.
    fn maybe_focus_foreground_toplevel(&mut self, surface: &WlSurface) {
        let fg = self
            .foreground_toplevel
            .as_ref()
            .map(|t| t.wl_surface().clone());
        if fg.as_ref() != Some(surface) {
            return;
        }
        let has_buffer =
            smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| {
                s.buffer().is_some()
            })
            .unwrap_or(false);
        if !has_buffer {
            self.clear_focus_if(surface);
            return;
        }
        // Emit a transition marker ONCE per focus change. The
        // current_focus check avoids spamming the log on every
        // VBlank-driven commit. VM tests poll this marker to
        // synchronize on "halmasuit has delivered wl_keyboard.
        // enter to the greeter" instead of sleeping a wall-clock
        // window.
        let already_focused = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .as_ref()
            == Some(surface);
        if !already_focused {
            tracing::info!("FOREGROUND_TOPLEVEL_KEYBOARD_FOCUSED");
        }
        self.set_keyboard_focus(Some(surface.clone()));
        // A toplevel with a buffer + foreground focus has set its
        // title/app_id by now (clients set those before their
        // first commit). Refresh the window snapshot so
        // Compositor1.ListWindows reflects the live metadata.
        self.refresh_window_snapshot();
    }

    /// Epic #71 R-honest.4: snapshot the current nested-compositor
    /// windows (xdg toplevels + layer-shell surfaces) into the shared
    /// `Compositor1` observability store. Runs on the calloop thread
    /// because the surface handles are `!Send` — the DBus thread only
    /// ever reads the resulting plain `Vec`. pid is the SO_PEERCRED
    /// pid captured at client-accept (`ClientState::pid`), never
    /// client-asserted. Called on every window-set change
    /// (toplevel mapped/focused/destroyed, layer mapped/destroyed).
    fn refresh_window_snapshot(&self) {
        use smithay::wayland::compositor::with_states;
        use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

        let surface_pid = |surface: &WlSurface| -> u32 {
            surface
                .client()
                .and_then(|c| c.get_data::<ClientState>().map(|cs| cs.pid))
                .unwrap_or(0)
        };

        let mut windows: Vec<(u32, String, String)> = Vec::new();

        for toplevel in self.xdg_shell_state.toplevel_surfaces() {
            let surface = toplevel.wl_surface();
            let (app_id, title) = with_states(surface, |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|d| {
                        let d = d.lock().unwrap();
                        (
                            d.app_id.clone().unwrap_or_default(),
                            d.title.clone().unwrap_or_default(),
                        )
                    })
                    .unwrap_or_default()
            });
            windows.push((surface_pid(surface), app_id, title));
        }

        // Layer-shell surfaces have no title/app_id — their namespace
        // is the closest identity. Reported as app_id with empty title.
        // Enumerate every output's layer map (extended multi-output);
        // each per-iteration guard drops at scope end.
        for output in &self.outputs {
            let map = layer_map_for_output(output);
            for layer in map.layers() {
                windows.push((
                    surface_pid(layer.wl_surface()),
                    layer.namespace().to_owned(),
                    String::new(),
                ));
            }
        }

        if let Ok(mut slot) = self.dbus_state.windows.lock() {
            *slot = windows;
        }
    }

    /// Re-render the scene with the now-current buffers (synchronous
    /// one-frame-per-commit; fine for these low-frequency scenes).
    /// The foreground toplevel is composited above the layer
    /// background by `render_layer_elements`.
    ///
    /// Keeps rendering when `shutting_down` is true so video and
    /// shader wallpapers continue animating through shutdown. After
    /// graceful_shutdown clears `foreground_toplevel`, the composite
    /// is wallpaper-only — exactly the frame stream the user sees
    /// from PrepareForShutdown to kernel halt.
    fn repaint(&mut self) {
        // Epic #35 R1 observability: the wallpaper→greeter gate's
        // current visible-foreground decision is consulted on every
        // repaint. For now this is a trace-level diagnostic — the
        // renderer's existing layer-compositing path already only
        // draws surfaces with committed buffers, so the gate state
        // and the actual composite are aligned by construction. The
        // follow-up task in Epic #35 may add a render-side filter
        // (e.g. skip a half-painted greeter layer if the gate still
        // says Wallpaper); when it does, this is the consumer site.
        tracing::trace!(
            greeter_visible = ?self.greeter_swap.visible_foreground(),
            "repaint"
        );
        let fg_surface = if self.shutting_down {
            None
        } else {
            self.foreground_toplevel
                .as_ref()
                .map(|t| t.wl_surface().clone())
        };
        if let Some(backend) = self.drm_backend.as_mut()
            && let Err(e) =
                backend.render_layer_elements(fg_surface.as_ref(), HALMASUIT_BRAND_CLEAR)
        {
            tracing::warn!(error = %e, "render_layer_elements on commit failed");
        }
    }
}

impl WlrLayerShellHandler for HalmasuitState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        tracing::info!(
            namespace = %namespace,
            layer = ?layer,
            "new layer surface"
        );
        // smithay distinguishes the wire-type `wlr_layer::LayerSurface`
        // (raw protocol object) from `desktop::LayerSurface` (the
        // scene-graph helper that `LayerMap` operates on). The desktop
        // wrapper owns the namespace string. Multi-output routing: map
        // onto the LayerMap of the output the client named (its
        // `wl_output` arg — Quickshell/DankGreeter creates one layer
        // surface per screen); when the client names no output, fall
        // back to the primary.
        //
        // Do NOT send a configure here. The wlr-layer-shell spec
        // mandates the initial configure be sent in response to the
        // client's *initial commit* — that commit is what carries the
        // client's anchor/size requests. Configuring now (before the
        // client has committed `set_anchor`) makes `LayerMap::arrange`
        // see an unanchored, zero-size surface and fall back to
        // half-output dimensions. The initial configure is sent from
        // the `commit` handler instead (see `ensure_layer_configured`).
        let target = output
            .as_ref()
            .and_then(Output::from_resource)
            .filter(|o| self.outputs.contains(o))
            .unwrap_or_else(|| self.primary_output().clone());
        let desktop_surface = smithay::desktop::LayerSurface::new(surface, namespace);
        let mut map = layer_map_for_output(&target);
        if let Err(e) = map.map_layer(&desktop_surface) {
            tracing::warn!(error = ?e, "failed to map layer surface");
        }
        // R-honest.4: refresh AFTER dropping the LayerMap lock —
        // refresh_window_snapshot re-locks it.
        drop(map);
        self.refresh_window_snapshot();
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        self.clear_focus_if(surface.wl_surface());
        // The surface is mapped on exactly one output's LayerMap; find
        // and unmap it. LayerMap doesn't expose a lookup-by-wire-surface
        // helper, so we walk each output's layers and match by
        // `layer_surface()` equality.
        for output in &self.outputs {
            let mut map = layer_map_for_output(output);
            let to_remove: Option<smithay::desktop::LayerSurface> = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(layer) = to_remove {
                map.unmap_layer(&layer);
                drop(map);
                break;
            }
        }
        // A client going away changes the scene: the layer beneath
        // (e.g. the splash background) must be re-composited now, not
        // only on the next surviving-client commit — otherwise the
        // last frame (the departed client) stays on screen. This is
        // also the no-flash requirement for the real greeter→session
        // teardown (Epic #1 req 11/17). The LayerMap locks above are
        // dropped before render_layer_elements re-locks them per output.
        let fg = self
            .foreground_toplevel
            .as_ref()
            .map(|t| t.wl_surface().clone());
        if let Some(backend) = self.drm_backend.as_mut()
            && let Err(e) = backend.render_layer_elements(fg.as_ref(), HALMASUIT_BRAND_CLEAR)
        {
            tracing::warn!(error = %e, "render_layer_elements on layer_destroyed failed");
        }
        // R-honest.4: a layer surface left the map.
        self.refresh_window_snapshot();
    }
}

impl XdgShellHandler for HalmasuitState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        // halmasuit hosts exactly one fullscreen toplevel above the
        // splash (the greeter, then the session — F2 makes the swap
        // greetd-driven). Stage the pending state (output mode,
        // fullscreen + activated) — the initial `xdg_surface.configure`
        // is sent from the commit handler on the client's first
        // wl_surface.commit, per xdg-shell spec (smithay smallvil
        // pattern; see commit handler R4 block).
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
        if self.in_initramfs {
            // The LUKS prompt is a self-sized window the compositor
            // centers over the wallpaper (see `DrmBackend::scene_elements`)
            // — NOT fullscreen, so the reactive wallpaper shows and reacts
            // around it. Leave `size` unset so the agent declares its own
            // content size; keep Activated for keyboard focus.
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Activated);
            });
            // In the initramfs, halmasuit-luks is the only client, so a
            // mapped toplevel here IS the unlock prompt appearing.
            emit(&Event::LuksPromptShown);
            tracing::info!("luks prompt toplevel mapped (centered, self-sized)");
        } else {
            let (w, h): (i32, i32) = self
                .primary_output()
                .current_mode()
                .map_or((1280, 800), |m| (m.size.w, m.size.h));
            surface.with_pending_state(|state| {
                state.size = Some((w, h).into());
                state.states.set(xdg_toplevel::State::Activated);
                state.states.set(xdg_toplevel::State::Fullscreen);
            });
            tracing::info!(w, h, "xdg_toplevel mapped as fullscreen foreground");
        }
        // Creating an xdg role is not mapping it. A session toplevel
        // enters the visible scene in apply_swap_action.
        if self.shutting_down
            || surface_session(surface.wl_surface()).is_some()
            || self.foreground == halmasuit_introspect::Foreground::Session
        {
            self.refresh_window_snapshot();
            return;
        }
        // R6 (convergence epic): emit `wl_surface.enter` for the
        // toplevel so the client picks the correct buffer scale,
        // transform, and frame timing. The foreground toplevel is
        // composited at the origin of EVERY output (see
        // `scene_elements`), so it enters all of them. Sub-tree walks
        // (subsurfaces) are out of scope until a client needs them (the
        // root surface is sufficient for HiDPI / scale negotiation in
        // Qt 6 / GTK 4).
        for output in &self.outputs {
            output.enter(surface.wl_surface());
        }
        self.foreground_toplevel = Some(surface);
        // R-honest.4: a new toplevel exists (title/app_id may still be
        // unset until first commit; the focus path re-snapshots once
        // the buffer + metadata arrive).
        self.refresh_window_snapshot();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(session) = self.session.as_mut() {
            session.withdraw(surface.wl_surface());
        }
        // R6 (convergence epic): mirror of the `enter` in
        // `new_toplevel` — pair the wl_surface.enter sent at mapping
        // with a wl_surface.leave on destruction. Smithay's
        // `Output::leave` is idempotent (no-op if not in the set), so
        // this is safe even when the toplevel never reached mapping.
        for output in &self.outputs {
            output.leave(surface.wl_surface());
        }

        if self.foreground_toplevel.as_ref() == Some(&surface) {
            // The destroyed toplevel was the foreground. If it
            // belongs to the SESSION client (matched via SO_PEERCRED
            // uid == session_uid), it's the A5.5 revert trigger —
            // the session Wayland client disconnected, and the
            // authoritative signal (broker's `SessionEnded`) will
            // arrive too (whichever first reverts, the gate makes
            // the other inert). If the surface belongs to the
            // greeter (different uid), this is just the greeter
            // exiting at the swap point — already-paired with
            // session_first_frame elsewhere; do NOT call
            // session_client_gone (which would inappropriately
            // disarm the swap gate while session_opened or
            // session_first_frame is still pending).
            let connection = surface_session(surface.wl_surface());
            self.foreground_toplevel = None;
            // The foreground is gone — clear keyboard focus and
            // re-composite so the layers beneath (splash) reappear
            // immediately (no stale/black frame; req 11/17).
            self.set_keyboard_focus(None);
            if let Some(backend) = self.drm_backend.as_mut()
                && let Err(e) = backend.render_layer_elements(None, HALMASUIT_BRAND_CLEAR)
            {
                tracing::warn!(error = %e, "render on toplevel_destroyed failed");
            }
            if !self.should_exit
                && let Some(id) = connection
                && let Some(mut session) = ActiveSession::take_for(&mut self.session, id)
            {
                let a = session.swap.session_client_gone();
                self.apply_swap_action(a);
            }
            // On a plain stop (`should_exit`) the session client closing
            // is the EXPECTED end of the graceful-exit handshake — do NOT
            // respawn the greeter. The loop waits for the disconnect.
        }
        // R-honest.4: toplevel gone — refresh regardless of whether it
        // was the foreground (it left `toplevel_surfaces()`).
        self.refresh_window_snapshot();
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        // R5 (convergence epic): stage the positioner-derived geometry
        // and register the popup with `PopupManager`. The popup's
        // initial `xdg_popup.configure` is sent from the commit
        // handler on the client's first wl_surface.commit, gated on
        // `is_initial_configure_sent()` (xdg-shell deferred-configure
        // contract, R4). Unconstrain-against-the-output is intentionally
        // omitted: halmasuit hosts one fullscreen toplevel whose
        // geometry equals the output, so the positioner's own geometry
        // is already screen-relative-correct; full unconstrain logic
        // (smallvil `unconstrain_popup`) needs the
        // window-geometry-on-output knowledge a `Space` would provide,
        // which v1 doesn't have.
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        match self.popups.track_popup(PopupKind::Xdg(surface)) {
            Ok(()) => {
                // R5 observable: visual-popup.nix grep's for this exact
                // string to assert PopupManager has accepted the popup
                // into its tracking tree. Without `track_popup`, smithay's
                // `PopupSurface::send_configure` still answers from the
                // staged positioner state — so a "configure geometry was
                // non-zero" assertion would pass even with track_popup
                // ripped out. The marker here is the load-bearing R5
                // signal: it is emitted ONLY on successful track_popup,
                // and find_popup / popups.cleanup / popup-grab routing
                // all depend on the surface being in this tree.
                tracing::info!("POPUP_TRACKED: PopupManager::track_popup ok");
            }
            Err(e) => tracing::warn!(error = %e, "PopupManager::track_popup failed"),
        }
    }

    fn grab(
        &mut self,
        _surface: PopupSurface,
        _seat: smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        _serial: smithay::utils::Serial,
    ) {
        // Pointer grabs require a wl_seat (not yet exposed) — log and ignore.
        tracing::debug!("popup grab requested before wl_seat is advertised; ignoring");
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        // Apply the new positioner state (geometry + positioner) and
        // emit a `repositioned` event with the client's token, per
        // xdg-shell. Smallvil pattern: `with_pending_state` + the
        // matching `send_repositioned`.
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }
}

impl SeatHandler for HalmasuitState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Self::KeyboardFocus>) {
        // R7 (convergence epic) — COMPLETE. focus_changed updates
        // every focus subsystem atomically with keyboard focus:
        //   - data-device (selection/clipboard owner)
        //   - primary-selection (X11-style middle-click buffer)
        //   - text-input-v3 (IME focus; clients see enter/leave)
        // The data-device and primary-selection setters take a
        // kernel-validated Client (resolved from the focused
        // WlSurface). text-input takes the surface directly via the
        // seat's lazily-initialized TextInputHandle.
        use smithay::wayland::text_input::TextInputSeat;
        let client = focused.and_then(|surface| self.display_handle.get_client(surface.id()).ok());
        smithay::wayland::selection::data_device::set_data_device_focus(
            &self.display_handle,
            seat,
            client.clone(),
        );
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.display_handle,
            seat,
            client,
        );
        seat.text_input().set_focus(focused.cloned());
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        // R8b state-tracking (kept) + R8b-render forward (new): mirror
        // the latest CursorImageStatus into the DRM backend's cursor
        // state. The renderer rebakes the named pixmap from the
        // xcursor theme on the next scene_elements call when the icon
        // name changes; Hidden / Surface variants short-circuit
        // there.
        self.cursor_status = image.clone();
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_cursor_status(image);
        }
    }
}

impl OutputHandler for HalmasuitState {}

impl ShmHandler for HalmasuitState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl smithay::wayland::dmabuf::DmabufHandler for HalmasuitState {
    fn dmabuf_state(&mut self) -> &mut smithay::wayland::dmabuf::DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &smithay::wayland::dmabuf::DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        // Try importing the dmabuf into the GLES renderer. On
        // success the client may now attach this dmabuf as a buffer
        // to any wl_surface; on failure the client gets a buffer
        // error and may fall back to wl_shm.
        use smithay::backend::renderer::ImportDma;
        let imported = self
            .drm_backend
            .as_mut()
            .is_some_and(|b| b.renderer.import_dmabuf(&dmabuf, None).is_ok());
        if imported {
            let _ = notifier.successful::<Self>();
        } else {
            notifier.failed();
        }
    }
}

// Phase B handlers: smithay traits with sensible default impls.
// Nothing protocol-visible to customize for v1.
impl smithay::wayland::fractional_scale::FractionalScaleHandler for HalmasuitState {}
impl smithay::input::tablet::TabletSeatHandler for HalmasuitState {
    type ToolFocus = WlSurface;
}
impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for HalmasuitState {}
impl smithay::wayland::text_input::TextInputActivation for HalmasuitState {}

// Phase B: xdg-decoration handler. halmasuit always answers
// `ServerSide` — its single fullscreen toplevel needs no decoration,
// and `ServerSide` means "no client-side draws contribute either"
// (which is what fullscreen-greeter / fullscreen-session want).
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
impl smithay::wayland::shell::xdg::decoration::XdgDecorationHandler for HalmasuitState {
    fn new_decoration(&mut self, toplevel: smithay::wayland::shell::xdg::ToplevelSurface) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ServerSide));
        toplevel.send_pending_configure();
    }
    fn request_mode(
        &mut self,
        toplevel: smithay::wayland::shell::xdg::ToplevelSurface,
        _mode: DecorationMode,
    ) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ServerSide));
        toplevel.send_pending_configure();
    }
    fn unset_mode(&mut self, toplevel: smithay::wayland::shell::xdg::ToplevelSurface) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ServerSide));
        toplevel.send_pending_configure();
    }
}

impl smithay::wayland::xdg_activation::XdgActivationHandler for HalmasuitState {
    fn activation_state(&mut self) -> &mut smithay::wayland::xdg_activation::XdgActivationState {
        &mut self.xdg_activation_state
    }
    fn request_activation(
        &mut self,
        _token: smithay::wayland::xdg_activation::XdgActivationToken,
        _token_data: smithay::wayland::xdg_activation::XdgActivationTokenData,
        _surface: WlSurface,
    ) {
        // halmasuit's foreground is greeter→session lifecycle driven.
        // Client activation requests are accepted (token tracked) but
        // do not switch focus or surface visibility in v1.
        tracing::debug!("xdg_activation: request_activation (ignored in v1)");
    }
}

// Phase B: zwp_idle_inhibit — no idle behavior in v1; inhibit/
// uninhibit are no-ops.
impl smithay::wayland::idle_inhibit::IdleInhibitHandler for HalmasuitState {
    fn inhibit(&mut self, _surface: WlSurface) {}
    fn uninhibit(&mut self, _surface: WlSurface) {}
}

// Smithay tracks shortcut inhibitors. Leave them inactive.
impl smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitHandler
    for HalmasuitState
{
    fn keyboard_shortcuts_inhibit_state(
        &mut self,
    ) -> &mut smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }
}

// Phase B: xdg_foreign_v2 — cross-client toplevel handle export/import.
// halmasuit hosts one fullscreen toplevel per phase so cross-client
// embedding is inert in v1; smithay tracks handle bookkeeping.
impl smithay::wayland::xdg_foreign::XdgForeignHandler for HalmasuitState {
    fn xdg_foreign_state(&mut self) -> &mut smithay::wayland::xdg_foreign::XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

// Phase B: xdg_wm_dialog_v1 — GTK 4 / Qt 6 mark toplevels as
// modal/non-modal dialogs via this. halmasuit takes no action on the
// hint; smithay's default no-op `dialog_hint_changed` is fine.
impl smithay::wayland::shell::xdg::dialog::XdgDialogHandler for HalmasuitState {}

// Phase B: xdg_toplevel_icon_manager_v1 — toolkits set toplevel icons
// via this protocol. halmasuit shows no titlebars/task list in v1;
// smithay caches the request, default no-op `set_icon` is fine.
impl smithay::wayland::xdg_toplevel_icon::XdgToplevelIconHandler for HalmasuitState {}

// Phase B: wl_data_device_manager — wayland.xml core selection/DnD.
// Selection (clipboard) routing between clients is internal to
// smithay; the handler is the dispatch entry. halmasuit's
// SelectionUserData is `()` because there is no xwayland-to-Wayland
// selection forwarding (the anvil pattern that uses non-unit user
// data). DnD grab handlers use smithay defaults:
// `WaylandDndGrabHandler::dnd_requested` cancels the source (correct
// for the single-fullscreen-toplevel model), and the DndGrabHandler
// reap path is a no-op.
impl smithay::wayland::selection::data_device::DataDeviceHandler for HalmasuitState {
    fn data_device_state(
        &mut self,
    ) -> &mut smithay::wayland::selection::data_device::DataDeviceState {
        &mut self.data_device_state
    }
}
impl smithay::wayland::selection::data_device::WaylandDndGrabHandler for HalmasuitState {}
impl smithay::input::dnd::DndGrabHandler for HalmasuitState {}
impl smithay::wayland::selection::SelectionHandler for HalmasuitState {
    type SelectionUserData = ();
}

// Phase B: zwp_primary_selection_device_manager_v1 — X11-style
// middle-click primary buffer. Shares the SelectionHandler with
// data-device; smithay routes via SelectionTarget::{Primary,Clipboard}
// at the single entry point. Only the state accessor is required;
// `new_selection` / `send_selection` defaults from SelectionHandler
// are reused (halmasuit does no xwayland forwarding).
impl smithay::wayland::selection::primary_selection::PrimarySelectionHandler for HalmasuitState {
    fn primary_selection_state(
        &mut self,
    ) -> &mut smithay::wayland::selection::primary_selection::PrimarySelectionState {
        &mut self.primary_selection_state
    }
}

// Phase B: zwp_text_input_manager_v3 — Qt-mandatory IME protocol.
// No explicit handler trait; the delegate macro provides all dispatch.
// halmasuit hosts no input-method-v2 server, so text-input clients
// bind successfully and track focus via TextInputHandle in seat
// user_data, but never receive preedit/commit events.

// Phase B: wp_cursor_shape_manager_v1 — named-cursor protocol.
// Smithay's delegate routes set_shape requests through
// SeatHandler::cursor_image as CursorImageStatus::Named(...). The
// existing R8b-state cursor_image impl stores the latest status,
// so no additional handler is needed; visible cursor compositing
// from that state is the orthogonal R8b-render follow-up.

impl BufferHandler for HalmasuitState {
    fn buffer_destroyed(
        &mut self,
        _buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    ) {
        // No buffer-tracking state yet; the renderer task will hook
        // into this to evict any cached GPU resources for the buffer.
    }
}

// ── greetd I/O integration ──────────────────────────────────────────────

/// Per-greeter-connection EPISODE state held in
/// `HalmasuitState::connections` (Amendments A6/A7/A8).
///
/// The greeter `UnixStream` lives inside its own calloop `Generic`
/// source. The `BrokerEpisode` here is the SOLE owner of the broker
/// `SeqpacketChannel` (`OwnedFd`) for the whole episode (A6); the
/// broker fd is watched by a SECOND calloop `Generic` over a
/// non-owning borrowed-fd newtype (A8) whose `RegistrationToken` is
/// `broker_token`. Teardown order is load-bearing (A8.2): the greeter
/// source's callback removes `broker_token` BEFORE `connections`
/// removes this `ConnState` (which drops the episode and is the one
/// `close(2)` of the broker fd).
struct ConnState {
    episode: BrokerEpisode,
    /// Bytes pending to the greeter. Both the greeter source (from
    /// `feed_greeter`) and the broker source (from `on_broker_readable`)
    /// push here; the greeter source flushes it (A8.4: cross-source
    /// coupling goes through this shared state, never source→source).
    write_buf: Vec<u8>,
    /// calloop token of the broker fd's borrowed-fd `Generic` source.
    /// Removed before this `ConnState` drops (A8.2).
    broker_token: Option<RegistrationToken>,
    /// calloop token of the greeter `UnixStream` source. `None` once
    /// the greeter source has detached (greeter killed at hand-off, or
    /// disconnected) — the episode then runs to `SessionEnded` driven
    /// solely by the broker source.
    greeter_token: Option<RegistrationToken>,
    /// The whole EPISODE is over (auth abort, broker EOF/fail-closed,
    /// `SessionEnded`, fatal) ⇒ full teardown. Distinct from the
    /// greeter connection merely ending at hand-off: the broker
    /// channel must outlive the greeter (A5/A6 — transport lifetime ≥
    /// PAM-handle lifetime ≥ auth-state lifetime).
    terminate: bool,
    /// The broker forked-then-dropped the session leader (greetd
    /// reached `Spawning`); the greeter has been torn down. Past this
    /// the greeter source only detaches itself; the episode lives on
    /// the broker channel until `SessionEnded`.
    spawned: bool,
    /// Amendment A5.6: the SOLE owner of the poll-only leader pidfd the
    /// broker passed via SCM_RIGHTS on `SessionOpened`. Its `close(2)`
    /// is this `OwnedFd`'s drop (at `ConnState` teardown); a SECOND
    /// `Generic` over a non-owning [`BorrowedLeaderPidfd`] watches it
    /// readable (= leader exited). NEVER waitid/reap/`pidfd_send_signal`
    /// — the broker is the sole reaper (R9/A5); this is a latency /
    /// broker-crash-resilience accelerator, not the authoritative
    /// signal (that is `SessionEnded`).
    leader_pidfd: Option<OwnedFd>,
    /// calloop token of the leader-pidfd backstop source. Removed
    /// before this `ConnState`'s `leader_pidfd` `OwnedFd` drops (A8.2):
    /// the one-shot callback `PostAction::Remove`s it (deregister at
    /// end-of-dispatch) while the `OwnedFd` lives on in `ConnState`,
    /// and every full-teardown site removes it (if still armed) before
    /// dropping the `ConnState`.
    leader_pidfd_token: Option<RegistrationToken>,
}

/// Non-owning calloop fd wrapper for the broker `SeqpacketChannel`
/// (Amendment A8.1). calloop's `Generic<F: AsFd>` only ever calls
/// `as_fd()` (register/reregister/unregister) and NEVER `close(2)`s;
/// holding a bare `RawFd` here means the source owns nothing and
/// closes nothing. The sole `OwnedFd` lives in `ConnState::episode`;
/// the single `close(2)` is that `OwnedFd`'s drop. Soundness of the
/// borrow rests on the A8.2 invariant: the source is removed before
/// the owning `ConnState` is dropped.
struct BorrowedBrokerFd(std::os::fd::RawFd);

impl std::os::fd::AsFd for BorrowedBrokerFd {
    #[expect(
        unsafe_code,
        reason = "A8.1: calloop needs an AsFd to arm epoll; we must NOT \
                  give it an owning handle (no dup/Rc/Arc — A6/A8.3). \
                  The RawFd outlives this source because the owning \
                  OwnedFd in ConnState::episode is dropped only AFTER \
                  loop_handle.remove(broker_token) (A8.2)."
    )]
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        // SAFETY: `self.0` is a live OS fd for the duration of any
        // call to this method. Soundness:
        //  - The sole `OwnedFd` for this fd lives in
        //    `ConnState::episode`'s broker `SeqpacketChannel` (A6: one
        //    owner per episode).
        //  - calloop only ever invokes `as_fd()` on this borrow during
        //    epoll register/reregister/unregister; it never calls
        //    `close(2)` on a `BorrowedFd`.
        //  - The `RegistrationToken` for this source is removed via
        //    `loop_handle.remove(broker_token)` BEFORE the owning
        //    `OwnedFd` drops at end-of-episode (A8.2 teardown order).
        //  - No `dup`/`Rc`/`Arc` of this fd exists anywhere (A8.3),
        //    so no race where another path closes it early can occur.
        // Consequence: the fd referenced by `self.0` is valid every
        // time `as_fd()` runs, satisfying `BorrowedFd::borrow_raw`'s
        // contract that the caller guarantees fd validity for the
        // returned `BorrowedFd<'_>`'s lifetime.
        unsafe { std::os::fd::BorrowedFd::borrow_raw(self.0) }
    }
}

/// Non-owning calloop fd wrapper for the Amendment-A5.6 poll-only
/// leader pidfd backstop. Same A8.1 discipline as [`BorrowedBrokerFd`]:
/// calloop only `as_fd()`s (epoll arm/disarm), never `close(2)`s; the
/// sole `OwnedFd` is `ConnState::leader_pidfd`, dropped only AFTER this
/// source is deregistered (A8.2 — the one-shot callback
/// `PostAction::Remove`s it; full teardown removes the token first).
/// The compositor only ever WATCHES this fd (`EPOLLIN` = leader gone);
/// it never `waitid`/`pidfd_send_signal`s it (R9/A5 — broker is the
/// sole reaper).
struct BorrowedLeaderPidfd(std::os::fd::RawFd);

impl std::os::fd::AsFd for BorrowedLeaderPidfd {
    #[expect(
        unsafe_code,
        reason = "A8.1/A5.6: calloop needs an AsFd to arm epoll on the \
                  leader pidfd; it must NOT own/close it (no dup/Rc/Arc). \
                  The RawFd outlives this source — ConnState::leader_pidfd \
                  (the sole OwnedFd) drops only AFTER the token is removed \
                  (A8.2)."
    )]
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        // SAFETY: `self.0` is a live OS pidfd for the duration of any
        // call to this method. Soundness:
        //  - The sole `OwnedFd` for this pidfd lives in
        //    `ConnState::leader_pidfd`, received once from the broker
        //    via SCM_RIGHTS on `SessionOpened` (A5.6).
        //  - calloop only ever invokes `as_fd()` on this borrow during
        //    epoll register/reregister/unregister; it never calls
        //    `close(2)` on a `BorrowedFd`.
        //  - The one-shot calloop callback returns `PostAction::Remove`
        //    on EPOLLIN, deregistering the source BEFORE the owning
        //    `OwnedFd` is dropped (A8.2). Full-teardown paths also
        //    remove the token before dropping `ConnState`.
        //  - The compositor only ever EPOLL-WATCHES this pidfd; it
        //    never `waitid`/`pidfd_send_signal`s it (R9/A5 — broker is
        //    the sole reaper). The borrow's read-only nature combined
        //    with A8.2 teardown order keeps the underlying fd valid
        //    for every `as_fd()` call.
        unsafe { std::os::fd::BorrowedFd::borrow_raw(self.0) }
    }
}

/// calloop callback for the greetd listening socket. Accept loop drives
/// `accept` non-blocking until `WouldBlock`; each accepted stream
/// authorises against `state.greeter_uid` via SO_PEERCRED and then
/// registers as its own `Generic<UnixStream>` calloop source.
///
/// `listener` is `&mut NoIoDrop<UnixListener>`; `UnixListener::accept`
/// takes `&self` so we go through `Deref`. No unsafe needed.
#[allow(
    clippy::unnecessary_wraps,
    reason = "calloop callback signature requires Result<PostAction, io::Error>"
)]
#[allow(
    clippy::needless_pass_by_ref_mut,
    reason = "calloop callback signature requires &mut NoIoDrop<T>"
)]
fn handle_listener_ready(
    _: calloop::Readiness,
    listener: &mut calloop::generic::NoIoDrop<UnixListener>,
    state: &mut HalmasuitState,
) -> Result<PostAction, io::Error> {
    let listener: &UnixListener = listener;
    loop {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let creds = match peer_credentials(&stream) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(error = %e, "peer_credentials failed; dropping connection");
                        continue;
                    }
                };
                if creds.uid != state.greeter_uid {
                    tracing::warn!(
                        peer_uid = creds.uid,
                        expected = state.greeter_uid,
                        "rejected greeter connection from unauthorised uid",
                    );
                    drop(stream);
                    continue;
                }
                // Connection cap. SO_PEERCRED already restricts to the
                // configured greeter uid, but a buggy or compromised
                // greeter could still open connections in a loop and
                // exhaust calloop sources / map entries. The cap is
                // generous: a real greeter opens one connection at a
                // time. Reaching the cap signals a runaway.
                if state.connections.len() >= MAX_GREETD_CONNECTIONS {
                    tracing::warn!(
                        cap = MAX_GREETD_CONNECTIONS,
                        active = state.connections.len(),
                        "greetd connection cap reached; dropping new connection",
                    );
                    drop(stream);
                    continue;
                }
                if let Err(e) = stream.set_nonblocking(true) {
                    tracing::warn!(error = %e, "set_nonblocking on accepted stream failed");
                    continue;
                }
                let id = state.next_conn_id;
                state.next_conn_id += 1;

                // A6: connect a fresh broker channel; the episode owns
                // it for the whole episode. A connect failure is
                // recoverable — drop this greeter connection (the
                // greeter retries); never proceed without the broker.
                let episode = match connect_broker(&state.broker_socket) {
                    Ok(chan) => {
                        BrokerEpisode::new(chan, state.pam_service.clone(), state.session_env())
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, socket = ?state.broker_socket,
                            "connect to halmasuit-session broker failed; dropping greeter connection");
                        drop(stream);
                        continue;
                    }
                };
                // A8.1: register the broker fd as a NON-OWNING source.
                let broker_raw = episode.broker_fd().as_raw_fd();

                let greeter_tok = match state.loop_handle.insert_source(
                    Generic::new(stream, Interest::BOTH, CalloopMode::Level),
                    move |readiness, stream, state| {
                        handle_connection_ready(id, readiness, stream, state)
                    },
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to register greeter source; dropping");
                        // `episode` drops here → the one close(2) of the
                        // broker fd. No source registered yet (A8.2 n/a).
                        continue;
                    }
                };
                let broker_tok = match state.loop_handle.insert_source(
                    Generic::new(
                        BorrowedBrokerFd(broker_raw),
                        Interest::READ,
                        CalloopMode::Level,
                    ),
                    move |readiness, _fd, state| handle_broker_ready(id, readiness, state),
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to register broker source; dropping");
                        // Roll back the greeter source so no orphaned
                        // source survives without a ConnState.
                        state.loop_handle.remove(greeter_tok);
                        // `episode` drops here → the one close(2).
                        continue;
                    }
                };
                state.connections.insert(
                    id,
                    ConnState {
                        episode,
                        write_buf: Vec::new(),
                        broker_token: Some(broker_tok),
                        greeter_token: Some(greeter_tok),
                        terminate: false,
                        spawned: false,
                        leader_pidfd: None,
                        leader_pidfd_token: None,
                    },
                );
                tracing::debug!(id, peer_uid = creds.uid, "accepted greeter connection");
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => {
                tracing::warn!(error = %e, "accept failed");
                break;
            }
        }
    }
    Ok(PostAction::Continue)
}

/// calloop callback for one greetd connection. Reads pending bytes,
/// drives the state machine, writes pending replies. Returns
/// `PostAction::Remove` when the connection should be closed (the
/// `UnixStream` drops with the source, releasing the fd).
///
/// `stream` is `&mut NoIoDrop<UnixStream>`. `Read` and `Write` are
/// implemented for `&UnixStream` (not just `&mut`), so we can read and
/// write through a shared reference and never need unsafe to escape
/// the `NoIoDrop` wrapper.
#[allow(
    clippy::unnecessary_wraps,
    reason = "calloop callback signature requires Result<PostAction, io::Error>"
)]
#[allow(
    clippy::needless_pass_by_ref_mut,
    reason = "calloop callback signature requires &mut NoIoDrop<T>; we go through Deref"
)]
#[allow(
    clippy::too_many_lines,
    reason = "callback body is one state-machine step; splitting hurts readability more than it helps"
)]
fn handle_connection_ready(
    id: usize,
    readiness: calloop::Readiness,
    stream: &mut calloop::generic::NoIoDrop<UnixStream>,
    state: &mut HalmasuitState,
) -> Result<PostAction, io::Error> {
    let mut stream_ref: &UnixStream = stream;
    let Some(connstate) = state.connections.get_mut(&id) else {
        // ConnState was already removed (e.g. shutdown); ditch the source.
        return Ok(PostAction::Remove);
    };

    if readiness.readable {
        let mut buf = [0u8; 4096];
        loop {
            match stream_ref.read(&mut buf) {
                Ok(0) => {
                    // Greeter closed. Post-hand-off this is expected
                    // (the greeter was SIGKILLed) and ends ONLY the
                    // greeter side — the episode lives on the broker
                    // channel until SessionEnded (A5/A6: transport ≥
                    // PAM-handle ≥ auth-state). Pre-hand-off a greeter
                    // disconnect aborts the episode.
                    if !connstate.spawned {
                        connstate.terminate = true;
                    }
                    break;
                }
                Ok(n) => {
                    let out = connstate.episode.on_greeter_bytes(&buf[..n]);
                    connstate.write_buf.extend(out.greeter_reply);
                    if let Some(spawn) = out.spawned {
                        // The broker forked-then-dropped the leader
                        // (R7); the compositor never execs anything
                        // (R3/R15). Amendment A5: identity bookkeeping
                        // ONLY (authorises the session client to
                        // connect+paint) — the greeter is NOT killed
                        // and the foreground is NOT flipped here. The
                        // VISIBLE swap is two-key-gated (SessionOpened
                        // + the session client's first frame) and
                        // happens on the broker/commit paths.
                        connstate.spawned = true;
                        record_session_started(id, &spawn, &mut state.session);
                    }
                    if out.terminate {
                        connstate.terminate = true;
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    tracing::warn!(error = %e, id, "read failed on greeter connection");
                    if !connstate.spawned {
                        connstate.terminate = true;
                    }
                    connstate.write_buf.clear();
                    break;
                }
            }
        }
    }

    if readiness.writable && !connstate.write_buf.is_empty() {
        loop {
            if connstate.write_buf.is_empty() {
                break;
            }
            match stream_ref.write(&connstate.write_buf) {
                Ok(0) => {
                    if !connstate.spawned {
                        connstate.terminate = true;
                    }
                    connstate.write_buf.clear();
                    break;
                }
                Ok(n) => {
                    connstate.write_buf.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    tracing::warn!(error = %e, id, "write failed on greeter connection");
                    if !connstate.spawned {
                        connstate.terminate = true;
                    }
                    connstate.write_buf.clear();
                    break;
                }
            }
        }
    }

    // Read teardown decisions off `connstate` before its borrow ends.
    let episode_over = connstate.terminate && connstate.write_buf.is_empty();
    let detach_greeter_only = !connstate.terminate
        && connstate.spawned
        && connstate.greeter_token.is_some()
        && connstate.write_buf.is_empty();
    let broker_tok = connstate.broker_token;
    let leader_pidfd_tok = connstate.leader_pidfd_token;
    // `connstate`'s borrow of `state.connections` ends here.

    if episode_over {
        ActiveSession::discard_pending(&mut state.session, id);
        // Full teardown. A8.2: deregister BOTH borrowed-fd sources
        // (broker channel + the A5.6 leader-pidfd backstop) BEFORE the
        // `ConnState` (the sole `OwnedFd` of each) drops.
        if let Some(t) = broker_tok {
            state.loop_handle.remove(t);
        }
        if let Some(t) = leader_pidfd_tok {
            state.loop_handle.remove(t);
        }
        state.connections.remove(&id);
        return Ok(PostAction::Remove); // greeter source self-removes
    }
    if detach_greeter_only {
        // greetd's connection is terminal after StartSession and the
        // greeter process was SIGKILLed; drop ONLY this (greeter)
        // source. The `ConnState` + broker source live on until
        // `SessionEnded` (A5/A6).
        if let Some(cs) = state.connections.get_mut(&id) {
            cs.greeter_token = None;
        }
        return Ok(PostAction::Remove);
    }
    Ok(PostAction::Continue)
}

/// calloop callback for the per-episode broker `SOCK_SEQPACKET` source
/// (Amendment A7/A8). Readable → ONE non-blocking framed recv fed into
/// the episode → greeter reply buffered (A8.4: flushed by the greeter
/// source, never written here) + lifecycle consumed. Broker EOF /
/// transport error → the episode fails closed (A7.4) as an ordinary
/// source event — the render/calloop thread never blocks.
#[allow(
    clippy::unnecessary_wraps,
    reason = "calloop callback signature requires Result<PostAction, io::Error>"
)]
#[allow(
    clippy::needless_pass_by_ref_mut,
    reason = "calloop callback signature requires &mut NoIoDrop<T>; unused here"
)]
fn handle_broker_ready(
    id: usize,
    readiness: calloop::Readiness,
    state: &mut HalmasuitState,
) -> Result<PostAction, io::Error> {
    let Some(connstate) = state.connections.get_mut(&id) else {
        // ConnState already torn down. The broker source's borrowed-fd
        // `Generic` owns nothing (A8.1) — dropping it closes no fd.
        return Ok(PostAction::Remove);
    };

    let (key1_session_opened, session_ended) = if readiness.readable {
        let out = connstate.episode.on_broker_readable();
        connstate.write_buf.extend(out.greeter_reply);
        if let Some(spawn) = out.spawned {
            connstate.spawned = true;
            record_session_started(id, &spawn, &mut state.session);
        }
        if out.terminate {
            connstate.terminate = true;
        }
        (out.session_opened, out.session_ended)
    } else {
        (false, None)
    };

    let terminate = connstate.terminate;
    let greeter_attached = connstate.greeter_token.is_some();
    // `connstate`'s borrow ends here.

    // Amendment A5 two-key gate: key 1 (`SessionOpened`) and the
    // revert trigger (`SessionEnded`) arrive on the broker channel.
    // Apply BEFORE any teardown so a `SessionEnded` revert
    // re-composites the splash before the `ConnState` drops (no
    // black/stale intermediate — the no-flash invariant on the revert
    // side too).
    if key1_session_opened
        && let Some(session) = state.session.as_mut().filter(|s| s.connection == id)
    {
        emit(&Event::SessionOpened);
        let a = session.swap.session_opened();
        state.apply_swap_action(a);
        // A5.6: arm the poll-only leader-pidfd liveness backstop the
        // broker passed via SCM_RIGHTS on this same frame.
        arm_leader_pidfd_backstop(id, state);
    }
    if let Some(outcome) = session_ended {
        emit(&Event::SessionEnded {
            outcome: session_exit_of(outcome),
        });
        if let Some(mut session) = ActiveSession::take_for(&mut state.session, id) {
            state.apply_swap_action(session.swap.session_ended());
        }
    }

    if terminate {
        // Startup may fail after StartSession but before SessionOpened,
        // leaving neither a leader pidfd nor a SessionEnded to clean up.
        ActiveSession::discard_pending(&mut state.session, id);
        if greeter_attached {
            // The greeter source owns the write vehicle + the A8.2
            // teardown ordering; it will flush any fail-closed reply
            // then full-teardown. Nothing to do here.
            return Ok(PostAction::Continue);
        }
        // Post-hand-off: the broker source is the sole driver. We
        // cannot remove the current source synchronously and
        // `PostAction::Remove` defers deregistration to end-of-dispatch
        // — so DEFER the `ConnState` drop to an idle callback that runs
        // AFTER this source is deregistered, keeping the A8.2 ordering
        // (epoll-deregister before the one `close(2)`). The idle also
        // removes the A5.6 leader-pidfd backstop source (if still
        // armed) BEFORE dropping the `ConnState` — same A8.2 ordering
        // for that second borrowed fd.
        state.loop_handle.insert_idle(move |st| {
            if let Some(t) = st.connections.get(&id).and_then(|cs| cs.leader_pidfd_token) {
                st.loop_handle.remove(t);
            }
            st.connections.remove(&id);
        });
        return Ok(PostAction::Remove);
    }
    Ok(PostAction::Continue)
}

/// Amendment A5.6 — arm the poll-only leader-pidfd liveness backstop.
///
/// Takes the SCM_RIGHTS leader pidfd the broker attached to
/// `SessionOpened` (absent on the fd-less/older path — the backstop is
/// an accelerator, NOT the authoritative signal, which is
/// `SessionEnded`) and registers a SECOND borrowed-fd `Generic` source
/// over it. The sole `OwnedFd` is stored in `ConnState::leader_pidfd`
/// BEFORE the non-owning source is registered (A8.1/A8.2). The
/// compositor only ever WATCHES this fd; it never
/// `waitid`/`pidfd_send_signal`s it (R9/A5 — the broker is the sole
/// reaper).
fn arm_leader_pidfd_backstop(id: usize, state: &mut HalmasuitState) {
    let Some(fd) = state
        .connections
        .get_mut(&id)
        .and_then(|cs| cs.episode.take_leader_pidfd())
    else {
        return;
    };
    let raw = fd.as_raw_fd();
    // Store the SOLE OwnedFd in ConnState BEFORE registering the
    // non-owning source — the borrow is valid only while it lives.
    if let Some(cs) = state.connections.get_mut(&id) {
        cs.leader_pidfd = Some(fd);
    } else {
        return; // ConnState vanished; `fd` drops (closes) here.
    }
    match state.loop_handle.insert_source(
        Generic::new(BorrowedLeaderPidfd(raw), Interest::READ, CalloopMode::Level),
        move |_readiness, _fd, st| handle_leader_pidfd_ready(id, st),
    ) {
        Ok(tok) => {
            if let Some(cs) = state.connections.get_mut(&id) {
                cs.leader_pidfd_token = Some(tok);
                // The privilege-crossing fd made it worker→broker→
                // compositor and is armed poll-only (A5.6).
                emit(&Event::SessionLeaderPidfdArmed);
            } else {
                // ConnState vanished between the two borrows: the just-
                // registered source would fire against a dropped fd —
                // deregister it now (A8.2).
                state.loop_handle.remove(tok);
            }
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "leader-pidfd backstop registration failed; \
                 SessionEnded / client-disconnect still drive the revert"
            );
            // No source watches it — drop the OwnedFd we stored.
            if let Some(cs) = state.connections.get_mut(&id) {
                cs.leader_pidfd = None;
            }
        }
    }
}

/// calloop callback for the A5.6 leader-pidfd backstop. `EPOLLIN` on a
/// pidfd means the target task has EXITED. Poll-only (A5.6): we MUST
/// NOT `waitid`/reap/`pidfd_send_signal` it (not our child — `ECHILD`;
/// the broker is the sole reaper, R9/A5). It is one-shot — the leader
/// exits exactly once — and a latency/robustness ACCELERATOR for the
/// revert, not the authoritative signal. The [`swap_gate::SwapGate`]
/// makes whichever of {this, `SessionEnded`, session-client
/// disconnect} arrives later inert ⇒ exactly one revert.
#[expect(
    clippy::unnecessary_wraps,
    reason = "calloop callback signature requires Result<PostAction, io::Error>"
)]
fn handle_leader_pidfd_ready(
    id: usize,
    state: &mut HalmasuitState,
) -> Result<PostAction, io::Error> {
    if let Some(cs) = state.connections.get_mut(&id) {
        // The source is being removed (PostAction::Remove below); clear
        // the token so the full-teardown sites don't double-remove an
        // already-removed registration.
        cs.leader_pidfd_token = None;
    }
    emit(&Event::SessionLeaderExitedViaPidfd);
    if let Some(mut session) = ActiveSession::take_for(&mut state.session, id) {
        state.apply_swap_action(session.swap.session_client_gone());
    }
    // Deregister at end-of-dispatch; `ConnState` keeps the `OwnedFd`
    // (closed at its own teardown, AFTER this deregister — A8.2).
    Ok(PostAction::Remove)
}

fn surface_session(surface: &WlSurface) -> Option<usize> {
    let client = surface.client()?;
    client.get_data::<ClientState>()?.session_connection
}

/// Map the wire [`halmasuit_session_ipc::SessionOutcome`] to the
/// introspect [`halmasuit_introspect::SessionExit`]. The crash-vs-clean
/// distinction is preserved (Amendment A5.2; GDM
/// `SESSION_EXITED`/`SESSION_DIED` — NOT collapsed like greetd).
const fn session_exit_of(
    outcome: halmasuit_session_ipc::SessionOutcome,
) -> halmasuit_introspect::SessionExit {
    match outcome {
        halmasuit_session_ipc::SessionOutcome::Exited { code } => {
            halmasuit_introspect::SessionExit::Exited { code }
        }
        halmasuit_session_ipc::SessionOutcome::Signaled { signal } => {
            halmasuit_introspect::SessionExit::Signaled { signal }
        }
    }
}

/// The leader pidfd, Wayland disconnect and SessionEnded can arrive
/// in any order. A late broker event belongs only to its own connection.
struct ActiveSession {
    connection: usize,
    uid: u32,
    swap: swap_gate::SwapGate,
    pending: Option<ToplevelSurface>,
}

impl ActiveSession {
    fn withdraw(&mut self, surface: &WlSurface) {
        if self
            .pending
            .take_if(|t| t.wl_surface() == surface)
            .is_some()
        {
            self.swap.withdraw_first_frame();
        }
    }

    fn admit(&self, uid: u32) -> Option<usize> {
        (uid == self.uid).then_some(self.connection)
    }

    fn take_for(slot: &mut Option<Self>, id: usize) -> Option<Self> {
        slot.take_if(|s| s.connection == id)
    }

    fn discard_pending(slot: &mut Option<Self>, id: usize) {
        slot.take_if(|s| s.connection == id && s.swap.awaiting_open());
    }
}

/// Accept the session's Wayland connections now. Visibility still needs
/// both SessionOpened and this session's first nonempty surface.
fn record_session_started(id: usize, spawn: &SpawnRequest, session: &mut Option<ActiveSession>) {
    if session.is_some() {
        return;
    }
    emit(&Event::SessionRequested {
        uid: spawn.uid,
        gid: spawn.gid,
    });
    *session = Some(ActiveSession {
        connection: id,
        uid: spawn.uid,
        swap: swap_gate::SwapGate::new(),
        pending: None,
    });
}

/// Phase B post-pivot setup AFTER the process-root migration has
/// already chrooted halmasuit into rootfs's filesystem view. The
/// migration runs as its own calloop-driven phase (see
/// `PivotPhase::Connecting` / `AwaitingReply` in the pivot-poll timer
/// in `main` below); this function is invoked from the final
/// `PivotPhase::Setup` tick once the chroot is in place.
///
/// Sequence (mirrors the rootfs-only deployment's startup):
///   1. Bind the greetd listener while still root (binds the socket
///      with the configured ownership / permissions).
///   2. Spawn the greeter while still root (child uses `pre_exec` to
///      `setresuid` to the greeter user before `execve`).
///   3. Drop privileges to the compositor uid (in-process
///      `setresgid`/`setresuid`). After this, the rest of halmasuit's
///      lifetime is unprivileged.
///
/// Per-step failures log + continue; halmasuit stays alive in a
/// degraded state (no greeter / still root) so the pivot itself is
/// observably complete via `Phase::RootfsReady`, and the operator
/// can diagnose via journald. A panic here would be much worse —
/// halmasuit would die mid-boot leaving the rootfs without its
/// compositor.
fn run_post_pivot_setup(state: &mut HalmasuitState) -> io::Result<()> {
    // Accumulate per-step errors so the function reports them in
    // aggregate at the end (or as context on a hard failure).
    // Steps 1 + 2 are degraded-state recoverable: a greetd bind
    // failure or greeter spawn failure means "no auth surface
    // right now," but halmasuit can stay alive as the unprivileged
    // compositor and the operator can fix forward without
    // restarting the boot. Step 3 (drop_privileges) is NOT
    // recoverable in place: if drop fails and we're still root,
    // halmasuit must die so the unit's `Restart=on-failure` cycles
    // the boot. The "die rather than continue as root" floor
    // applies symmetrically to the "no HALMASUIT_COMPOSITOR_UID
    // env" path below.
    let mut step_errors: Vec<String> = Vec::new();

    // (1) Bind greetd listener while still root.
    match setup_greetd_listener(&state.loop_handle) {
        Ok((token, greeter_uid, pam_service)) => {
            state.greetd_listener_token = Some(token);
            state.greeter_uid = greeter_uid;
            state.pam_service = pam_service;
        }
        Err(e) => {
            tracing::error!(error = %e, "post-pivot: setup_greetd_listener failed");
            step_errors.push(format!("setup_greetd_listener: {e}"));
        }
    }

    // (2) Spawn greeter via broker. The broker reads
    // HALMASUIT_GREETER_COMMAND/UID/etc. from its own env and forks-
    // then-drops to the greeter uid; the compositor is already
    // uid 998 here (Phase B fromInitrd dropped before this runs in
    // some configurations) so a setuid-from-compositor would EPERM
    // anyway. Broker is the policy authority (Epic #47 R1).
    match broker_spawn_greeter() {
        Ok(handle) => {
            tracing::info!(
                greeter_pid = handle.pid,
                "post-pivot greeter spawned via broker"
            );
            emit(&Event::GreeterSpawned { pid: handle.pid });
            emit(&Event::ForegroundChanged {
                to: halmasuit_introspect::Foreground::Greeter,
            });
            // Epic #35 R1: arm wallpaper→greeter gate. ForegroundChanged
            // above is the audit/state-machine event; the visible swap
            // is gated on AND(greeter_spawned, greeter_first_frame) via
            // greeter_swap.
            state.greeter_swap = swap_gate::GreeterSwapGate::new();
            let _ = state.greeter_swap.greeter_spawned();
            state.greeter = Some(handle);
        }
        Err(e) => {
            tracing::error!(error = %e, "post-pivot broker_spawn_greeter failed");
            step_errors.push(format!("broker_spawn_greeter: {e}"));
        }
    }

    // libinput — post-pivot input wiring, only if the initramfs phase
    // didn't already enumerate. halmasuit enumerates `/dev/input/event*`
    // in BOTH phases (the initramfs interactive LUKS prompt is a
    // `wl_keyboard` client and needs seat input pre-pivot); this
    // post-pivot call is the rootfs-only deployment's first enumeration,
    // and a fromInitrd fallback if no input devices existed pre-pivot.
    // Direct opens (R2.3: no libseat / no seatd anywhere in the runtime
    // closure); halmasuit is still root at this point — `drop_privileges`
    // runs further down — so the opens succeed.
    //
    // Errors are degraded-state recoverable (same posture as
    // setup_greetd_listener / spawn_greeter above): if /dev/input is
    // missing or libinput rejects every device, log + continue without
    // input. The visible surface still composites; only interactive
    // greeters lose input. The `is_none()` guard skips this when the
    // initramfs phase already registered a context.
    if state.libinput.is_none() {
        step_errors.extend(setup_post_pivot_input(state));
    }
    // The hotplug watch starts here in fromInitrd, after the context exists
    // and before the privilege drop below: devices created after
    // switch-root (keyd's virtual keyboard, late USB devices) are the ones
    // stage 1 never saw. Guarded by `hotplug.is_none()` so it starts once.
    if let Some(direct) = state.libinput.as_mut().filter(|d| d.hotplug.is_none())
        && let Err(e) = start_input_hotplug(&state.loop_handle, direct)
    {
        tracing::error!(error = %e, "post-pivot: input hotplug watch failed to start");
        step_errors.push(format!("post-pivot start_input_hotplug: {e}"));
    }

    // (3) Drop privileges. Compositor uid is now resolvable against
    // the rootfs /etc/passwd (the pivot completed). If drop fails
    // OR the env is missing while still root, return Err — the
    // unit's Restart=on-failure cycles the boot, which is strictly
    // preferable to continuing as root with no greeter.
    match compositor_uid_from_env()? {
        Some(uid) => {
            if let Err(e) = drop_privileges(uid) {
                return Err(io::Error::other(format!(
                    "drop_privileges({uid}): {e}; \
                     prior step errors: {step_errors:?}"
                )));
            }
            emit_phase(Phase::Deprivileged);
            // Task #21: arm shutdown handling now — past the boot-pivot
            // kill-spree window (the spree SIGTERM is processed shortly
            // after RootfsReady, well before this point). From here a
            // SIGTERM is a genuine stop: clean-exit on a plain stop, or
            // (once PrepareForShutdown has latched `shutting_down`)
            // paint-until-halt for a real shutdown.
            state.shutdown_armed = true;
        }
        None if nix::unistd::geteuid().is_root() => {
            return Err(io::Error::other(format!(
                "post-pivot: refusing to stay as root without \
                 HALMASUIT_COMPOSITOR_UID; set \
                 services.halmasuit.compositorUid in the fromInitrd \
                 deployment. Prior step errors: {step_errors:?}"
            )));
        }
        None => {
            tracing::warn!("HALMASUIT_COMPOSITOR_UID unset post-pivot; staying as current user");
        }
    }

    // The initrd system bus disappears during switch-root. Subscribe
    // once, from the final filesystem and under the compositor UID.
    spawn_bus_servers(state);
    spawn_prepare_for_shutdown_watcher(&state.loop_handle);

    if !step_errors.is_empty() {
        // We dropped successfully but with prior step failures.
        // Surface the aggregate so the journal carries a single
        // grep-able "degraded" marker; halmasuit stays alive.
        tracing::error!(
            errors = ?step_errors,
            "post-pivot setup completed in DEGRADED state \
             (privilege drop succeeded; auth-surface setup failed)"
        );
    }

    Ok(())
}

/// Start after the UID change, once the rootfs bus is reachable. Its
/// socket can accept connections well before the daemon is ready to
/// authenticate them. Keep that wait off the render thread.
fn spawn_bus_servers(state: &HalmasuitState) {
    let observability = state.dbus_state.clone();
    #[cfg(feature = "frame_audit")]
    let snapshots = state
        .drm_backend
        .as_ref()
        .map(drm::DrmBackend::snapshot_handle);
    let result = std::thread::Builder::new()
        .name("halmasuit-dbus".to_owned())
        .spawn(move || {
            // Do not pass the main thread's CAP_KILL to zbus workers.
            if let Err(e) = caps::clear(None, caps::CapSet::Permitted) {
                tracing::error!(error = %e, "cannot clear D-Bus worker capabilities");
                return;
            }
            // zbus runs each executor. The holder keeps both connections
            // alive independently if just one name was available.
            let compositor = dbus_compositor1::serve(observability);
            #[cfg(feature = "frame_audit")]
            let debug = snapshots.and_then(dbus::serve);
            #[cfg(not(feature = "frame_audit"))]
            let debug: Option<zbus::Connection> = None;
            if compositor.is_some() || debug.is_some() {
                loop {
                    std::thread::park();
                }
            }
        });
    if let Err(e) = result {
        tracing::warn!(error = %e, "D-Bus observability thread unavailable");
    }
}

/// Phase B v2 process-root migration helpers — one non-blocking
/// step each, driven from the pivot-poll calloop timer
/// (`PivotPhase::Connecting` / `AwaitingReply` in `main` below).
///
/// The cross-pivot migration: halmasuit's surviving process-root
/// references the initramfs's filesystem, leaving /etc/passwd,
/// /nix/store, /run/systemd unreachable. The broker (rootfs systemd
/// unit, rootfs process-root) sends its `/proc/self/root` fd via
/// SCM_RIGHTS on receipt of `CompositorToBroker::RequestRootFd`;
/// halmasuit `fchdir + chroot`s into it.
///
/// Hard rule (CLAUDE.md): "The compositor never blocks the render/
/// calloop thread on broker IPC. ... No blocking recv/send-then-recv,
/// with or without a timeout." So this migration runs as a calloop
/// state machine across multiple timer ticks: each tick performs at
/// most one non-blocking syscall (connect attempt, recv attempt) and
/// either transitions phase or re-arms the timer.
///
/// `try_connect_and_request_root_fd` — one non-blocking attempt at
/// connecting to the broker socket and sending the `RequestRootFd`
/// frame. Returns the channel on success so the caller can park it
/// in the `AwaitingReply` phase state; returns the connect/send
/// error otherwise so the caller can decide to retry or fail.
fn try_connect_and_request_root_fd(
    broker_socket: &Path,
) -> Result<crate::broker_session::SeqpacketChannel, io::Error> {
    use halmasuit_session_ipc::CompositorToBroker;

    let chan = connect_broker(broker_socket)
        .map_err(|e| io::Error::other(format!("connect_broker: {e:?}")))?;
    chan.send(&CompositorToBroker::RequestRootFd)
        .map_err(|e| io::Error::other(format!("send RequestRootFd: {e:?}")))?;
    Ok(chan)
}

/// `try_recv_root_fd` — one non-blocking attempt at receiving the
/// broker's `RootFd` reply on an established channel. `Ok(Some(fd))`
/// = broker has replied; `Ok(None)` = no datagram pending yet
/// (caller re-arms the timer); `Err(e)` = transport error or the
/// broker refused (e.g., SO_PEERCRED gate rejected the peer).
fn try_recv_root_fd(
    chan: &crate::broker_session::SeqpacketChannel,
) -> io::Result<Option<std::os::fd::OwnedFd>> {
    let Some((_frame, root_fd)) = chan
        .recv_with_fd()
        .map_err(|e| io::Error::other(format!("recv RootFd: {e:?}")))?
    else {
        return Ok(None);
    };
    let root_fd = root_fd
        .ok_or_else(|| io::Error::other("broker sent RootFd without SCM_RIGHTS fd attachment"))?;
    Ok(Some(root_fd))
}

/// `apply_chroot_to_root_fd` — fchdir + chroot to the broker's
/// `/proc/self/root`. Both syscalls land via nix's safe wrappers
/// (no unsafe block). Requires `CAP_SYS_CHROOT`; halmasuit has it
/// as root pre-drop. After this returns Ok, halmasuit's
/// process-root IS rootfs's process-root.
fn apply_chroot_to_root_fd(root_fd: &std::os::fd::OwnedFd) -> io::Result<()> {
    nix::unistd::fchdir(root_fd)
        .map_err(|e| io::Error::other(format!("fchdir(broker root fd): {e}")))?;
    nix::unistd::chroot(".").map_err(|e| io::Error::other(format!("chroot(\".\"): {e}")))?;
    Ok(())
}

/// Post-pivot libinput attach fallback (Phase B fromInitrd path only).
///
/// The initramfs phase normally enumerates input itself (the interactive
/// LUKS prompt — `halmasuit-luks`, a `wl_keyboard` client — needs the
/// seat to receive keys pre-pivot; `/dev/input/event*` lives on devtmpfs,
/// which the kernel mounts before the rootfs is selected). This
/// post-pivot call is the fallback for when no input devices were present
/// pre-pivot: it re-enumerates via the same direct-open path the rootfs
/// deployment uses (see `setup_libinput_direct`), guarded by
/// `libinput.is_none()` so it never double-registers. No libseat,
/// no seatd, no brokerage: the compositor is still root at this point
/// (privilege drop happens later in `run_post_pivot_setup`'s sequence).
///
/// Each step is degraded-state recoverable (same posture as
/// `setup_greetd_listener` / `spawn_greeter` in `run_post_pivot_setup`):
/// errors are returned as strings for the caller's `step_errors`
/// aggregate; the function never panics or returns Err.
fn setup_post_pivot_input(state: &mut HalmasuitState) -> Vec<String> {
    let mut errs: Vec<String> = Vec::new();
    match setup_libinput_direct(&state.loop_handle) {
        Ok(direct) => {
            state.libinput = Some(direct);
            tracing::info!("post-pivot: libinput backend attached (direct, no libseat)");
        }
        Err(e) => {
            tracing::error!(error = %e, "post-pivot: setup_libinput_direct failed");
            errs.push(format!("post-pivot setup_libinput_direct: {e}"));
        }
    }
    errs
}

/// Direct-open `LibinputInterface` impl: no libseat / seatd brokerage.
///
/// `setup_libinput_direct` calls into this while halmasuit is still
/// root, so the O_RDWR opens against `/dev/input/event*` succeed against
/// the kernel's uaccess-tagged ACL the same way they would for any other
/// root opener. libinput stashes the resulting OwnedFds; after
/// `drop_privileges` the compositor runs as the compositor user, but the
/// fds remain valid — Linux checks file permissions at `open(2)`, not
/// at subsequent `read(2)` / `write(2)`.
///
/// `input_gid` is the `input` group from `HALMASUIT_INPUT_GID`. After
/// `drop_privileges` the compositor's gids are compositor/compositor/
/// input/compositor (real/effective/saved/fs), so `input` is not in the
/// filesystem gid and an `open(2)` of an `input`-group event node would
/// be refused. Each open therefore runs with the thread's fsgid set to
/// `input_gid` and restores the previous fsgid afterwards, on success
/// and failure alike. `setfsgid` is per-thread and is legal here because
/// `input_gid` is the saved set-gid. Unset means no bracket.
///
/// `held` counts the fds libinput holds per device number: an open
/// counts the device, a close releases it. The hotplug watch reads it to
/// skip devices that are already held.
struct DirectInputInterface {
    input_gid: Option<u32>,
    held: Rc<RefCell<input_hotplug::HeldDevices>>,
}
impl smithay::reexports::input::LibinputInterface for DirectInputInterface {
    fn open_restricted(
        &mut self,
        path: &std::path::Path,
        flags: i32,
    ) -> Result<std::os::fd::OwnedFd, i32> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let accmode = flags & libc::O_ACCMODE;
        let open = || {
            std::fs::OpenOptions::new()
                .custom_flags(flags)
                .read(accmode == libc::O_RDONLY || accmode == libc::O_RDWR)
                .write(accmode == libc::O_WRONLY || accmode == libc::O_RDWR)
                .open(path)
        };
        let file = self
            .input_gid
            .map_or_else(open, |gid| {
                with_fsgid(nix::unistd::Gid::from_raw(gid), nix::unistd::setfsgid, open)
            })
            .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
        let rdev = file
            .metadata()
            .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?
            .rdev();
        self.held.borrow_mut().open(rdev);
        Ok(std::os::fd::OwnedFd::from(file))
    }
    fn close_restricted(&mut self, fd: std::os::fd::OwnedFd) {
        let file = std::fs::File::from(fd);
        match file.metadata() {
            Ok(metadata) => self.held.borrow_mut().close(metadata.rdev()),
            Err(e) => tracing::error!(
                error = %e,
                "close_restricted: fstat failed; the device number stays counted as held"
            ),
        }
    }
}

/// Run `f` with the calling thread's fsgid set to `gid` through
/// `setfsgid`, then restore the fsgid `setfsgid` reported as previous,
/// whatever `f` returned.
fn with_fsgid<T>(
    gid: nix::unistd::Gid,
    setfsgid: impl Fn(nix::unistd::Gid) -> nix::unistd::Gid,
    f: impl FnOnce() -> T,
) -> T {
    let previous = setfsgid(gid);
    let result = f();
    setfsgid(previous);
    result
}

/// The direct-open libinput context and the handles `graceful_shutdown`
/// removes. Built by `setup_libinput_direct`.
struct DirectInput {
    /// Calloop source that dispatches the context's events.
    token: RegistrationToken,
    /// Clone of the context the dispatch source drives. The hotplug watch
    /// adds devices through it.
    context: smithay::reexports::input::Libinput,
    /// Open-fd counts per device number, maintained by `DirectInputInterface`.
    held: Rc<RefCell<input_hotplug::HeldDevices>>,
    /// Calloop source of the hotplug watch. `None` until
    /// `start_input_hotplug` runs.
    hotplug: Option<RegistrationToken>,
}

/// Build the direct-open libinput context and attach its calloop source,
/// which dispatches events to `HalmasuitState::dispatch_libinput`.
///
/// Each `/dev/input/eventN` open happens via `DirectInputInterface` while
/// halmasuit is still root. libinput retains the OwnedFds; subsequent
/// reads work after `drop_privileges` because the kernel checks file
/// permissions at `open()`, not on later I/O.
///
/// The nodes present at this call are added without the udev gate (the
/// units start after udev has settled). Nodes that appear later are
/// added by the watch that `start_input_hotplug` starts.
fn setup_libinput_direct(
    loop_handle: &LoopHandle<'static, HalmasuitState>,
) -> io::Result<DirectInput> {
    let held = Rc::new(RefCell::new(input_hotplug::HeldDevices::default()));
    let mut libinput = smithay::reexports::input::Libinput::new_from_path(DirectInputInterface {
        input_gid: input_gid_from(std::env::var_os("HALMASUIT_INPUT_GID").as_deref())?,
        held: Rc::clone(&held),
    });
    match std::fs::read_dir("/dev/input") {
        Ok(entries) => {
            let mut device_count = 0u32;
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.starts_with("event") {
                    continue;
                }
                let Some(path_str) = path.to_str() else {
                    continue;
                };
                // `path_add_device` calls back into `DirectInputInterface::
                // open_restricted`. `None` means libinput rejected the device
                // (e.g., kernel reported no input-class capability). Log +
                // skip; not fatal.
                if libinput.path_add_device(path_str).is_none() {
                    tracing::debug!(path = %path.display(), "libinput.path_add_device refused");
                    continue;
                }
                device_count += 1;
            }
            tracing::info!(
                device_count,
                "libinput direct: enumerated /dev/input/event* devices"
            );
        }
        Err(e) => {
            // Test / SKIP-DRM environments may have no /dev/input. Log
            // and proceed with a libinput context that has no devices;
            // the calloop source still drives correctly (it just never
            // produces events).
            tracing::warn!(
                error = %e,
                "/dev/input: read_dir failed; no input devices will be enumerated"
            );
        }
    }
    let token = loop_handle
        .insert_source(
            LibinputInputBackend::new(libinput.clone()),
            |event, (), state: &mut HalmasuitState| state.dispatch_libinput(event),
        )
        .map_err(|e| io::Error::other(format!("insert libinput backend: {e}")))?;
    Ok(DirectInput {
        token,
        context: libinput,
        held,
        hotplug: None,
    })
}

/// Start the hotplug watch for `direct`. Rootfs starts it at startup;
/// fromInitrd starts it after switch-root, in `run_post_pivot_setup`.
fn start_input_hotplug(
    loop_handle: &LoopHandle<'static, HalmasuitState>,
    direct: &mut DirectInput,
) -> io::Result<()> {
    let token = input_hotplug::start(loop_handle, direct.context.clone(), Rc::clone(&direct.held))?;
    direct.hotplug = Some(token);
    Ok(())
}

/// Apply the Phase B initramfs group-ownership convention to a freshly
/// bound socket inode.
///
/// The rootfs `enable` deployment lets systemd's
/// `Group = cfg.greeterGroup` directive set the process's egid before
/// each socket bind, so the bound file inherits the right gid. The
/// initramfs Phase B unit can't use `Group=` (no NSS pre-pivot;
/// `Group=halmasuit-greeter` fails 216/GROUP), so we read the
/// operator-supplied `HALMASUIT_WAYLAND_GROUP_GID` and `fchown` the
/// inode to that gid. Without this the bound file ends up `root:root`
/// and any greeter-group member (the spawned greeter, niri-as-session)
/// hits EACCES on `connect(2)`. No-op when the env is unset
/// (rootfs path).
fn apply_wayland_group_gid(path: &Path) -> io::Result<()> {
    let Ok(gid_str) = std::env::var("HALMASUIT_WAYLAND_GROUP_GID") else {
        return Ok(());
    };
    let Ok(gid) = gid_str.parse::<u32>() else {
        return Ok(());
    };
    nix::unistd::chown(path, None, Some(nix::unistd::Gid::from_raw(gid)))
        .map_err(|e| io::Error::other(format!("chgrp {} -> {gid}: {e}", path.display())))
}

/// Bind the greetd socket, register it as a calloop source, and emit
/// `Phase::GreetdReady`. Returns the registration token (held by
/// `HalmasuitState` so the source lives for the compositor's lifetime)
/// plus the resolved greeter UID and PAM service name (cached on the
/// state for use by the listener callback).
fn setup_greetd_listener(
    loop_handle: &LoopHandle<'static, HalmasuitState>,
) -> io::Result<(RegistrationToken, u32, String)> {
    let greetd_path = greetd_socket_path_from_env();
    if let Some(parent) = greetd_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            io::Error::other(format!(
                "create greetd socket parent {}: {e}",
                parent.display()
            ))
        })?;
    }
    if greetd_path.exists() {
        let _ = std::fs::remove_file(&greetd_path);
    }
    let greetd_listener = bind_socket(&greetd_path, 0o660)
        .map_err(|e| io::Error::other(format!("bind greetd socket: {e}")))?;
    greetd_listener.set_nonblocking(true)?;
    apply_wayland_group_gid(&greetd_path)?;
    tracing::info!(socket = ?greetd_path, "greetd socket bound");

    let greeter_uid = greeter_uid_from_env();
    let pam_service = pam_service_from_env();
    tracing::info!(uid = greeter_uid, service = %pam_service, "greeter auth configured");

    let token = loop_handle
        .insert_source(
            Generic::new(greetd_listener, Interest::READ, CalloopMode::Level),
            handle_listener_ready,
        )
        .map_err(io::Error::other)?;

    emit_phase(Phase::GreetdReady);

    Ok((token, greeter_uid, pam_service))
}

fn greeter_uid_from_env() -> u32 {
    std::env::var("HALMASUIT_GREETER_UID")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| nix::unistd::getuid().as_raw())
}

fn greetd_socket_path_from_env() -> PathBuf {
    if let Ok(p) = std::env::var("HALMASUIT_GREETD_SOCKET") {
        return PathBuf::from(p);
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/halmasuit".into());
    PathBuf::from(runtime).join("greetd.sock")
}

fn pam_service_from_env() -> String {
    std::env::var("HALMASUIT_PAM_SERVICE").unwrap_or_else(|_| "halmasuit".into())
}

/// Epic #71 R-honest.2: the single chokepoint for compositor phase
/// transitions. Records the phase into the global Compositor1 store
/// (so `GetPhase` + the diagnostic overlay report the live phase)
/// AND emits the introspection `PhaseEntered` event. Every phase
/// transition goes through here — there is no bare
/// `emit(&Event::PhaseEntered{…})` left, so the DBus store can never
/// drift from the introspection stream.
fn emit_phase(phase: Phase) {
    dbus_compositor1::record_phase(phase);
    emit(&Event::PhaseEntered { phase });
}

/// Path of the privileged `halmasuit-session` broker `SOCK_SEQPACKET`
/// socket. Defaults to `/run/halmasuit-session.sock` — the
/// `ListenSequentialPacket` the socket-activated unit binds
/// (`nix/module.nix`); overridable via `HALMASUIT_BROKER_SOCKET` for
/// dev/test.
fn broker_socket_path_from_env() -> PathBuf {
    std::env::var_os("HALMASUIT_BROKER_SOCKET").map_or_else(
        || PathBuf::from("/run/halmasuit-session.sock"),
        PathBuf::from,
    )
}

/// Send `WATCHDOG=1` to systemd's notify socket (`$NOTIFY_SOCKET`),
/// Epic #71 R-honest.8. Best-effort: a missing env var (watchdog not
/// configured) or a socket error (systemd-shutdown tore the socket down
/// mid-pivot) is swallowed — if we genuinely cannot reach systemd the
/// correct outcome IS the watchdog firing. Hand-rolled (no libsystemd):
/// a single datagram to the path-or-abstract `$NOTIFY_SOCKET`.
fn notify_systemd_watchdog() {
    let Some(sock) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let sock = sock.to_string_lossy();
    let Ok(dgram) = std::os::unix::net::UnixDatagram::unbound() else {
        return;
    };
    let connected = sock.strip_prefix('@').map_or_else(
        || dgram.connect(&*sock),
        |rest| {
            // Abstract namespace ('@' → leading NUL), per sd_notify(3).
            use std::os::linux::net::SocketAddrExt as _;
            std::os::unix::net::SocketAddr::from_abstract_name(rest.as_bytes())
                .and_then(|addr| dgram.connect_addr(&addr))
        },
    );
    if connected.is_ok() {
        let _ = dgram.send(b"WATCHDOG=1");
    }
}

/// The watchdog ping interval: half of `$WATCHDOG_USEC` (systemd sets it
/// when `WatchdogSec=` is configured), per systemd's recommendation.
/// `None` when the watchdog is disabled (env unset / zero).
fn watchdog_interval() -> Option<Duration> {
    let usec: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
    (usec > 0).then(|| Duration::from_micros(usec / 2))
}

/// The VT number halmasuit owns as its HOME vt (`HALMASUIT_HOME_VT`),
/// if configured. When set, halmasuit becomes that VT's `VT_PROCESS`
/// controller at startup and cooperative VT switching (Ctrl+Alt+F<n>)
/// is enabled; unset → VT switching is disabled (the chord no-ops with
/// a log). The deployment MUST disable any getty on the home VT — it is
/// halmasuit's, the way greetd owns its VT.
fn home_vt_from_env() -> Option<u8> {
    std::env::var("HALMASUIT_HOME_VT")
        .ok()
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|&n| n >= 1)
}

/// Open `/dev/tty<vt>` in halmasuit's root startup window (the same
/// window that opens the DRM master fd) and make it the compositor's
/// `VT_PROCESS`-mode controlling terminal via
/// [`vt_switch::setup_home_vt_controller`]. The returned fd is retained
/// for the compositor's lifetime: the kernel routes relsig/acqsig to
/// whoever holds the `VT_SETMODE` registration, and the
/// controlling-tty designation survives the later privilege drop, so
/// `VT_ACTIVATE` / `VT_RELDISP` keep working as the unprivileged
/// compositor (Phase 0 verdict).
///
/// # Errors
/// `io::Error` from the open or the `setsid`/`TIOCSCTTY`/`VT_SETMODE`
/// setup.
fn open_home_vt(vt: u8) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::AsFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = format!("/dev/tty{vt}");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(&path)?;
    vt_switch::setup_home_vt_controller(file.as_fd())?;
    // Bring the home VT to the foreground so halmasuit receives input
    // and the cooperative relsig fires on a later switch-away. No-op if
    // it is already the active VT; otherwise the kernel switches to it
    // and sends us acqsig (handled once the event loop starts).
    vt_switch::vt_activate(file.as_fd(), vt)?;
    Ok(std::os::fd::OwnedFd::from(file))
}

/// The transient GL clear color in XRGB8888 little-endian, derived
/// from [`drm::CLEAR_RGB`]. Under epic amendment G1/R6 it is never
/// visible: the wallpaper plane covers the entire output on every
/// frame including frame 0, so there is no observable pre-client
/// solid phase. It remains the uncovered sentinel the no-flash
/// audit keys on — a pixel byte-equal to it means the wallpaper is
/// NOT covering (a flash / broken renderer).
///
/// Built via [`drm::xrgb_le`] from [`drm::CLEAR_RGB`] — the single
/// source of truth — so the byte ordering is unit-tested at build
/// (see `drm::tests::xrgb_le_pins_byte_order`) and the renderer clear
/// can never drift from what `frame_audit` / `offscreen` expect. A
/// wrong byte order, a channel transpose, or `#000000` trips a fast
/// unit test before the visual VM gate.
const HALMASUIT_BRAND_CLEAR: [u8; 4] =
    drm::xrgb_le(drm::CLEAR_RGB[0], drm::CLEAR_RGB[1], drm::CLEAR_RGB[2]);

/// Resolve the DRM device path to use, honoring overrides and the
/// `HALMASUIT_SKIP_DRM_MASTER` dev/test bypass. Returns `Ok(None)` only
/// when the bypass is set under non-root euid (a tracked, warned-about
/// dev launch); returns the path otherwise.
///
/// Fail-closed under euid 0 if the bypass is requested — the SKIP path
/// disarms a core architectural invariant and must not be honored from
/// the production systemd unit.
///
/// `HALMASUIT_DRM_DEVICE` accepts three shapes (see [`drm::DrmDeviceSpec`]):
///   * empty / unset — auto-discover by iterating `/dev/dri/card*` and
///     picking the first card with a connected connector
///   * `/dev/dri/cardN` — use that path directly
///   * `pci:DDDD:BB:DD.F` — resolve the BDF via `/sys/class/drm`
///
/// The resolver retries on `NotFound`-class errors for up to
/// [`DRM_RESOLVE_DEADLINE`] (10 s) to absorb the initramfs-side race
/// where halmasuit's unit may fire before udev finishes creating the
/// device node for a freshly-loaded `nvidia_drm` module.
fn drm_device_path_from_env() -> io::Result<Option<PathBuf>> {
    if std::env::var_os("HALMASUIT_SKIP_DRM_MASTER").is_some() {
        if nix::unistd::geteuid().is_root() {
            return Err(io::Error::other(
                "HALMASUIT_SKIP_DRM_MASTER is the dev/test bypass; refusing \
                 to honor it under euid 0",
            ));
        }
        tracing::warn!(
            "HALMASUIT_SKIP_DRM_MASTER set — not acquiring DRM master. \
             This is the dev/test bypass; production deployments \
             MUST NOT set it."
        );
        return Ok(None);
    }

    let raw = std::env::var_os("HALMASUIT_DRM_DEVICE")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_default();
    // Do NOT include `raw` in the error message — see
    // `drm::DrmDeviceSpecParseError`'s rationale for redacting input
    // out of error displays (env value may someday come from a less-
    // trusted source).
    let spec = drm::DrmDeviceSpec::from_env_value(&raw)
        .map_err(|e| io::Error::other(format!("HALMASUIT_DRM_DEVICE rejected: {e}")))?;
    tracing::info!(?spec, "resolving DRM device");
    let path = drm::resolve_drm_device(&spec, DRM_RESOLVE_DEADLINE)?;
    tracing::info!(?path, "DRM device resolved");
    Ok(Some(path))
}

/// Read `HALMASUIT_RENDER_NODE` (see [`render_node::RenderNodeSpec`]).
/// Unset or empty yields `None`, leaving the single-device path unchanged.
/// A non-UTF-8 value fails startup, as does any value that does not parse.
/// The error text does not echo the value.
fn render_node_spec_from_env() -> io::Result<Option<render_node::RenderNodeSpec>> {
    let raw = match std::env::var_os("HALMASUIT_RENDER_NODE") {
        None => String::new(),
        Some(v) => v
            .into_string()
            .map_err(|_| io::Error::other("HALMASUIT_RENDER_NODE is not valid UTF-8"))?,
    };
    render_node::RenderNodeSpec::from_env_value(&raw)
        .map_err(|e| io::Error::other(format!("HALMASUIT_RENDER_NODE rejected: {e}")))
}

/// How long [`drm::resolve_drm_device`] retries on `NotFound`-class
/// errors before giving up. 10 s is comfortably above the observed
/// gnomon race (nvidia_drm module insertion → udev node creation
/// completes within a few hundred ms of `systemd-modules-load.service`
/// deactivating); short enough that a missing GPU fails the boot
/// reasonably fast.
const DRM_RESOLVE_DEADLINE: Duration = Duration::from_secs(10);

/// How long the post-pivot step keeps trying to reach the
/// socket-activated broker. Giving up skips the rootfs migration and
/// leaves halmasuit without a greeter, so the bound is systemd's own
/// default unit start timeout: a rootfs that slow to bind
/// `halmasuit-session.socket` has failed for every service. halmasuit is
/// still root here, as it was for the whole initramfs phase.
const BROKER_CONNECT_DEADLINE: Duration = Duration::from_secs(90);

/// Interval between "still waiting for the broker" warnings while the
/// post-pivot step retries.
const BROKER_CONNECT_WARN_EVERY: Duration = Duration::from_secs(10);

/// How long a plain-stop exit waits for the session client (the nested
/// session compositor) to disconnect after we ask its toplevel to close,
/// before dropping the Wayland socket anyway. Generous enough for a
/// healthy nested compositor to process `xdg_toplevel.close` and exit
/// (observed well under 1 s), bounded so a wedged client cannot hold our
/// exit past systemd's stop timeout.
const GRACEFUL_SESSION_CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Resolve compositor uid from env. `HALMASUIT_COMPOSITOR_UID` is
/// the operator's contract: when set to a valid `u32`, halmasuit
/// drops privileges to that uid after binding its sockets. `Ok(None)`
/// means the operator deliberately left it unset (dev mode);
/// `Err(_)` means the env var is present but malformed — which the
/// caller treats as fatal rather than silently falling through to
/// the "stay as current user" warning. The privilege drop is
/// load-bearing per the architecture's threat model; an unparsable
/// value must not be confused with "no value at all."
fn compositor_uid_from_env() -> io::Result<Option<u32>> {
    let Some(raw) = std::env::var_os("HALMASUIT_COMPOSITOR_UID") else {
        return Ok(None);
    };
    let s = raw
        .to_str()
        .ok_or_else(|| io::Error::other("HALMASUIT_COMPOSITOR_UID is not valid UTF-8"))?;
    s.parse::<u32>().map(Some).map_err(|e| {
        io::Error::other(format!(
            "HALMASUIT_COMPOSITOR_UID is not a valid u32 ({s:?}): {e}"
        ))
    })
}

/// Resolve the wallpaper config from environment. Returns `None`
/// when neither `HALMASUIT_WALLPAPER_CONFIG` nor `HALMASUIT_WALLPAPER_PATH`
/// is set — non-visual integration tests run without a wallpaper
/// (the legacy clear-only scene); production and visual deployments
/// always set one via `services.halmasuit.wallpaper`.
///
/// Resolution order: `HALMASUIT_WALLPAPER_CONFIG` (JSON file with
/// the full config — needed when a shader declares named uniforms)
/// then `HALMASUIT_WALLPAPER_PATH` (single path with extension
/// inference; shader sources get the default Shadertoy bindings).
///
/// # Errors
///
/// Returns an error when `HALMASUIT_WALLPAPER_CONFIG` is set but
/// the file can't be read or parsed as JSON.
fn wallpaper_config_from_env() -> io::Result<Option<wallpaper::WallpaperConfig>> {
    wallpaper::config::from_env()
}

/// The broker forks the greeter and returns its pidfd on a transient
/// connection, separate from the PAM conversation.
fn request_greeter() -> io::Result<broker_session::SeqpacketChannel> {
    use halmasuit_session_ipc::CompositorToBroker;
    let broker_path = broker_socket_path_from_env();
    let chan = connect_broker(&broker_path)
        .map_err(|e| io::Error::other(format!("connect_broker for SpawnGreeter: {e:?}")))?;
    chan.send(&CompositorToBroker::SpawnGreeter)
        .map_err(|e| io::Error::other(format!("send SpawnGreeter: {e:?}")))?;
    Ok(chan)
}

/// The initial greeter is part of startup. The live logout path uses
/// a calloop source instead (see `respawn_greeter`).
fn broker_spawn_greeter() -> io::Result<GreeterHandle> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;

    let chan = request_greeter()?;
    // `recv_with_fd` is MSG_DONTWAIT, so a fresh response isn't ready
    // until the broker has forked + sent. Poll with a generous
    // timeout — broker-side spawn is bounded by `fork() + exec()`
    // plus a few syscalls, well under 5s in practice. Failure to
    // get a reply within this window means the broker died or
    // refused the request (SO_PEERCRED gate, env not configured).
    let mut pollfds = [PollFd::new(chan.as_fd(), PollFlags::POLLIN)];
    let n = poll(
        &mut pollfds,
        PollTimeout::try_from(5_000_i32).unwrap_or(PollTimeout::MAX),
    )
    .map_err(|e| io::Error::other(format!("poll broker reply: {e}")))?;
    if n == 0 {
        return Err(io::Error::other(
            "broker did not reply to SpawnGreeter within 5s",
        ));
    }
    receive_greeter(&chan)
}

fn receive_greeter(chan: &broker_session::SeqpacketChannel) -> io::Result<GreeterHandle> {
    use halmasuit_session_ipc::BrokerToCompositor;
    let (frame, pidfd) = chan
        .recv_with_fd()
        .map_err(|e| io::Error::other(format!("recv GreeterSpawned: {e:?}")))?
        .ok_or_else(|| io::Error::other("broker closed without sending GreeterSpawned"))?;
    let pid = match frame {
        BrokerToCompositor::GreeterSpawned { pid } => pid,
        other => {
            return Err(io::Error::other(format!(
                "broker reply was not GreeterSpawned: {other:?}"
            )));
        }
    };
    let pidfd = pidfd
        .ok_or_else(|| io::Error::other("broker GreeterSpawned reply missing SCM_RIGHTS pidfd"))?;
    // i32 → u32: pid is unsigned in this crate's GreeterHandle to
    // match Command::id()'s legacy shape. A negative wire value
    // indicates broker-side narrowing failure (it sends -1 if it
    // couldn't fit the pid in i32). Treat -1 as "broker spawned but
    // could not report pid"; the pidfd is still the authority.
    let pid_u32 = u32::try_from(pid).unwrap_or(0);
    Ok(GreeterHandle {
        pid: pid_u32,
        pidfd,
    })
}

/// Send a signal to a pidfd. Race-free wrt pid reuse — if the
/// task has terminated, returns `ESRCH` regardless of whether
/// the pid has been reused.
///
/// # Errors
/// Any errno from `pidfd_send_signal(2)`.
fn pidfd_send_signal(pidfd: &std::os::fd::OwnedFd, sig: i32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: `pidfd_send_signal(2)` reads the fd numerically and
    // an optional `siginfo_t` pointer (we pass NULL — kernel
    // synthesizes the siginfo from the calling context). flags=0.
    #[expect(unsafe_code, reason = "raw pidfd_send_signal syscall via libc")]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Reap any zombie children with `waitpid(-1, WNOHANG)` in a loop.
/// Called from the SIGCHLD handler: signal delivery is coalesced
/// (multiple children dying between handler runs produce one signal),
/// so a single SIGCHLD may correspond to multiple terminations. Loop
/// until `waitpid` reports no more reapable children. The compositor's
/// only child is its greeter (the session leader is the privileged
/// broker's child — the broker is its sole reaper, Epic R9); without
/// this loop a dead greeter accumulates as a zombie.
/// What a reaped child's pid means relative to the greeter lifecycle.
#[derive(Debug, PartialEq, Eq)]
enum ReapOutcome {
    /// The greeter exited before authentication completed — the wedge
    /// condition (no greeter client, no session, nothing else notices).
    GreeterDiedPreAuth,
    /// The greeter exited after a session start was confirmed
    /// (`session_uid` is set on `spawned`): either the A5 swap gate
    /// SIGKILLed it (both keys in → `GreeterTerminated` emitted) or it
    /// exited on its own in the post-`spawned` window; either way the
    /// expected post-auth zombie, not the pre-auth wedge.
    GreeterDiedExpected,
    /// Not the tracked greeter pid (an already-cleared greeter slot).
    /// The compositor has no other children — the session leader is
    /// the broker's child, never reaped here (Epic R9).
    Other,
}

/// Classify a reaped pid against the tracked greeter pid and the
/// authentication state (`session_uid` is `Some` once
/// `record_session_started` recorded the broker-launched session).
/// Pure so the wedge logic is unit-testable
/// without driving real children through `waitpid`.
fn classify_reaped_child(
    reaped_pid: u32,
    greeter_pid: Option<u32>,
    session_uid: Option<u32>,
) -> ReapOutcome {
    if greeter_pid != Some(reaped_pid) {
        return ReapOutcome::Other;
    }
    if session_uid.is_none() {
        ReapOutcome::GreeterDiedPreAuth
    } else {
        ReapOutcome::GreeterDiedExpected
    }
}

/// Epic #47 R2 graceful shutdown.
///
/// SIGKILL the greeter (if alive), composite wallpaper-only (no
/// greeter, no session toplevel), emit `Event::Shutdown`. The main
/// loop KEEPS RUNNING — halmasuit stays alive painting the wallpaper
/// through systemd-shutdown's kill spree and through the rootfs→
/// shutdownRamfs pivot, until the kernel halts the process. This is
/// the production form of what halmasuit-shutdown-probe-phase{0,1,2}
/// empirically validated; the `SurviveFinalKillSignal=yes` unit
/// directive + the binary's presence in `systemd.shutdownRamfs.
/// storePaths` are what let the same PID + same DRM master survive
/// the pivot.
///
/// The render path observes `state.shutting_down` to suppress any
/// greeter/session input (R2.2); the wallpaper plane is composited
/// from frame 0 by the existing `render_layer_elements` path; setting
/// `state.greeter = None` and `state.foreground_toplevel = None`
/// means the next render has no non-wallpaper elements, so the
/// screen is wallpaper-only from this point until kernel halt.
fn graceful_shutdown(state: &mut HalmasuitState, reason: ShutdownReason) {
    // Idempotent on re-entry. PrepareForShutdown triggers graceful_shutdown
    // first (~0-1 s before the kill spree); the broadcast SIGTERM that
    // follows triggers a second invocation through the signal handler.
    // (`SurviveFinalKillSignal=yes` only exempts the final SIGKILL — the
    // SIGTERM that precedes it is always delivered.) The second call has
    // no work to do: the greeter is already gone, the wallpaper-only
    // recomposite already landed, libinput is already unsubscribed.
    // Bail early.
    if state.shutting_down {
        tracing::info!(
            ?reason,
            "graceful_shutdown re-entry while already shutting down; ignored"
        );
        return;
    }

    if let Some(g) = state.greeter.take() {
        let pid = g.pid;
        match pidfd_send_signal(&g.pidfd, libc::SIGKILL) {
            Ok(()) => emit(&Event::GreeterTerminated { pid }),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    greeter_pid = pid,
                    "graceful_shutdown: pidfd_send_signal greeter SIGKILL failed"
                );
            }
        }
    }
    // Allow the nested EGL client to finish its swap and process close.
    // Only the broker owns session lifecycle and reaping.
    state.begin_graceful_session_close();
    // Drop the foreground toplevel reference so the wallpaper plane
    // composites alone. The session leader's lifecycle is the broker's
    // problem (it's the sole reaper); we just stop showing the
    // surface.
    state.set_keyboard_focus(None);
    if let Some(toplevel) = state.foreground_toplevel.take() {
        state.finish_shutdown_callbacks(toplevel.wl_surface());
        for output in &state.outputs {
            output.leave(toplevel.wl_surface());
        }
    }

    // Recomposite immediately so the wallpaper-only state is visible
    // this frame, not via a stale intermediate. From this point on the
    // device is NOT paused — the existing per-VBlank render loop keeps
    // driving new frames into the wallpaper plane through the entire
    // shutdown sequence. That's load-bearing for video and shader
    // wallpapers: they need continuous CPU/GPU work to animate, and
    // pausing the DrmDevice (the previous R2.4 behavior) froze them on
    // the last-flipped framebuffer. With the device left active, image
    // wallpapers look identical (the same composited frame), shaders
    // keep animating, and videos keep decoding all the way until the
    // kernel halts the process.
    //
    // The trade-off: smithay's render path may surface transient
    // errors during the shutdown handoff (broker dbus disconnect,
    // page-flip ioctls colliding with the systemd-shutdown takeover).
    // Those are logged at WARN and ignored — render_one_frame's
    // existing error path drops the failing frame and continues.
    if let Some(backend) = state.drm_backend.as_mut() {
        backend.begin_shutdown();
        if let Err(e) = backend.render_layer_elements(None, HALMASUIT_BRAND_CLEAR) {
            tracing::warn!(error = %e, "graceful_shutdown: render_layer_elements failed");
        }
    }

    // R2.2 / R2.3: remove the libinput sources from the calloop loop.
    // halmasuit doesn't need libinput post-shutdown (no input routing
    // to a dying session). With R2.3's direct-open libinput
    // (`setup_libinput_direct`), the device fds are owned by the
    // libinput context — removing the calloop sources stops dispatch
    // and the hotplug watch; dropping the last context handle closes
    // the fds.
    // When enabled, the physical console shortcut remains available.
    if state.kernel_log.is_none()
        && let Some(direct) = state.libinput.take()
    {
        if let Some(tok) = direct.hotplug {
            state.loop_handle.remove(tok);
        }
        state.loop_handle.remove(direct.token);
    }

    emit(&Event::Shutdown { reason });
    state.shutting_down = true;

    // Task #21: `shutting_down` is now latched — release the logind delay
    // inhibitor so the shutdown transaction proceeds. Ordering is the
    // point: every SIGTERM from here on sees `shutting_down == true` and
    // is read as real shutdown (keep painting), never as a plain stop
    // (clean exit). On a plain `systemctl stop` this function never runs,
    // so the inhibitor simply drops with `state` at process exit.
    drop(state.shutdown_inhibitor.take());

    // R2.2 liveness signal: write one kmsg line on entry so that
    // tests which deliver SIGTERM directly (visual-shutdown-tear-down
    // sends `kill -TERM`, not the SurviveFinalKillSignal-blocked
    // shutdown spree) can observe the transition immediately. The
    // periodic liveness cadence is driven by the always-on
    // `HALMASUIT_LIVENESS_INTERVAL_MS` timer registered at startup —
    // that one fires regardless of whether the SIGTERM signal handler
    // ran, which is what's needed under SurviveFinalKillSignal=yes
    // where SIGTERM is never delivered.
    let pid = std::process::id();
    let frames = state
        .drm_backend
        .as_ref()
        .map_or(0, drm::DrmBackend::frame_counter);
    write_kmsg(&format!(
        "halmasuit-shutdown-liveness pid={pid} frames={frames} init"
    ));
}

/// Best-effort write of a liveness line. The shutdown-liveness timer
/// hits this every 250ms while halmasuit is in the post-SIGTERM
/// wallpaper-only mode. The NixOS module pins halmasuit's stdout to
/// `StandardOutput=journal+kmsg`, so systemd opens fd 1 against
/// /dev/kmsg pre-exec (bypassing the compositor's `ProtectKernelLogs`
/// seccomp filter, which only blocks the compositor from opening it
/// itself). The inherited fd is a character-device handle owned by
/// the kernel, so writes survive the rootfs→shutdownRamfs pivot —
/// post-pivot lines still land on the kernel ring buffer + serial
/// console, where the pivot-survival VM test reads them back.
/// A stderr wrapper that silently swallows write errors. tracing_subscriber's
/// fmt layer ultimately routes through `_eprint`, which **panics** when its
/// write returns `Err` ("failed printing to stderr"). During shutdown,
/// systemd-journald is killed mid-spree and halmasuit's `StandardOutput=kmsg`
/// pipe breaks; the next `tracing::info!`/`warn!` panics, the default panic
/// handler ALSO writes to stderr, that ALSO panics, and Rust's runtime
/// resolves "panic while panicking" by calling `std::process::abort()` —
/// which is exactly the SIGABRT this whole investigation was chasing. The
/// fix is to never let a write error propagate out of the tracing writer.
///
/// `make_shutdown_safe_stderr` is the MakeWriter the fmt layer calls per
/// event; `ShutdownSafeStderr` is the actual `io::Write` it returns. We
/// take a fresh lock per event (cheap, matches what `io::stderr` does).
struct ShutdownSafeStderr(std::io::StderrLock<'static>);

impl io::Write for ShutdownSafeStderr {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.0.write(buf);
        // Always claim full success so tracing's `_eprint` path never
        // sees an `Err` and never panics. Bytes that don't reach the
        // kernel ring buffer during shutdown are by definition not
        // recoverable anyway.
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}

fn make_shutdown_safe_stderr() -> ShutdownSafeStderr {
    ShutdownSafeStderr(io::stderr().lock())
}

/// Write a single line to the kernel ring buffer via halmasuit's
/// stdout. The unit's `StandardOutput=file:/dev/kmsg` arranges for
/// systemd (as PID 1, with the necessary privileges) to open
/// `/dev/kmsg` directly and pass that fd as stdout — bypassing
/// journald entirely. The fd survives `systemd-journald` being
/// killed mid-shutdown, so liveness lines keep landing in dmesg
/// through the rootfs→shutdownRamfs pivot until kernel halt.
///
/// Deliberately ignores write/flush errors. The same double-panic
/// hazard documented on `ShutdownSafeStderr` would fire if these
/// were routed through `tracing::warn!` during shutdown — stderr is
/// the same potentially-broken pipe as stdout in dev environments
/// without `file:/dev/kmsg`, and `_eprint`'s `failed printing to
/// stderr` panic would abort the process. Silently dropping bytes
/// is fine: by the time write_kmsg would fail, there's no surviving
/// log sink to report the failure to anyway.
fn write_kmsg(line: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Epic #71 R-honest.6: register the overlay-journal calloop channel.
/// A detached `journalctl` worker (spawned on overlay-open) sends the
/// last-20-lines tail here; the handler stores it and — if the
/// overlay is still open — recomposes the diagnostic text and
/// re-renders. Keeps the `journalctl` shell-out OFF the render/calloop
/// thread (the worker runs it; the handler only stores the result).
/// Returns the `Sender` to stash on `HalmasuitState`, or `None` if
/// registration failed.
fn setup_overlay_journal_channel(
    loop_handle: &LoopHandle<'static, HalmasuitState>,
) -> Option<calloop::channel::Sender<String>> {
    let (tx, channel) = calloop::channel::channel::<String>();
    if let Err(e) = loop_handle.insert_source(channel, |event, (), state: &mut HalmasuitState| {
        let calloop::channel::Event::Msg(journal) = event else {
            return;
        };
        state.overlay_journal = journal;
        if state.overlay != Some(Overlay::Diagnostics) {
            return; // overlay closed before the fetch landed; just cache.
        }
        let text = state.compose_overlay_text();
        let fg = state
            .foreground_toplevel
            .as_ref()
            .map(|t| t.wl_surface().clone());
        if let Some(backend) = state.drm_backend.as_mut() {
            backend.set_overlay_text(text);
            if let Err(e) = backend.render_layer_elements(fg.as_ref(), HALMASUIT_BRAND_CLEAR) {
                tracing::warn!(error = %e, "render on overlay-journal update failed");
            }
        }
    }) {
        tracing::error!(error = %e, "insert overlay-journal calloop channel failed");
        return None;
    }
    Some(tx)
}

/// Epic #71 R-honest.6: detached worker that fetches the last 20
/// `halmasuit.service` journal lines and posts them to the overlay-
/// journal channel. Runs `journalctl` on its OWN thread so the
/// render/calloop thread never blocks on the shell-out. One-shot:
/// spawned per overlay-open, exits after sending.
fn spawn_overlay_journal_fetch(tx: calloop::channel::Sender<String>) {
    let spawn = std::thread::Builder::new()
        .name("overlay-journal".to_owned())
        .spawn(move || {
            let text = match std::process::Command::new("journalctl")
                .args(["-u", "halmasuit", "-n", "20", "--output=cat"])
                .output()
            {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
                Ok(o) => format!(
                    "(journalctl exited {}): {}",
                    o.status,
                    String::from_utf8_lossy(&o.stderr)
                ),
                Err(e) => format!("(journalctl failed: {e})"),
            };
            // Receiver gone (compositor shutting down) → drop silently.
            let _ = tx.send(text);
        });
    if let Err(e) = spawn {
        tracing::warn!(error = %e, "spawn overlay-journal worker failed");
    }
}

enum ShutdownMessage {
    Inhibitor(std::os::fd::OwnedFd),
    Prepare(bool),
}

/// Subscribe and acquire the delay lock on one connection, off the
/// render thread. FIFO delivery puts the lock in state before the signal
/// that releases it. A closed connection must release a stale lock too.
fn spawn_prepare_for_shutdown_watcher(loop_handle: &LoopHandle<'static, HalmasuitState>) {
    use calloop::channel::Event::{Closed, Msg};

    let (tx, channel) = calloop::channel::channel();
    if let Err(e) = loop_handle.insert_source(channel, |event, (), state: &mut HalmasuitState| {
        let arming = match event {
            Msg(ShutdownMessage::Inhibitor(fd)) => {
                state.shutdown_inhibitor = Some(fd);
                return;
            }
            Closed => {
                state.shutdown_inhibitor = None;
                return;
            }
            Msg(ShutdownMessage::Prepare(arming)) => arming,
        };
        if !arming {
            // `PrepareForShutdown(false)` means a previously-scheduled
            // shutdown was cancelled. halmasuit doesn't currently
            // support resuming from the wallpaper-only state (the
            // DRM device is paused; smithay doesn't have a clean
            // "reverse the tear-down" path here). Cancelling
            // shutdown post-tear-down is a vanishingly rare operator
            // pattern; log it and rely on the operator to restart
            // halmasuit if they really meant to keep the session
            // alive.
            tracing::info!("PrepareForShutdown(false): not unwinding wallpaper-only state");
            return;
        }
        if state.shutting_down {
            // Idempotent: a repeated PrepareForShutdown(true) after we
            // already tore down. systemd-logind broadcasts the signal
            // to all subscribers and can theoretically emit it more
            // than once if a `Reboot()` follows a `PowerOff()`.
            return;
        }
        tracing::info!("PrepareForShutdown(true) received; entering graceful_shutdown");
        graceful_shutdown(state, ShutdownReason::PrepareForShutdown);
    }) {
        tracing::error!(error = %e, "insert PrepareForShutdown calloop channel failed");
        return;
    }

    if let Err(e) = std::thread::Builder::new()
        .name("login1-watcher".to_owned())
        .spawn(move || run_prepare_for_shutdown_loop(&tx))
    {
        tracing::error!(error = %e, "spawn login1-watcher thread failed");
    }
}

/// Task #21: acquire a logind **delay** inhibitor on `shutdown`.
///
/// Held open (the returned fd) the inhibitor makes logind broadcast
/// `PrepareForShutdown(true)` and then WAIT (up to `InhibitDelayMaxSec`,
/// default 5 s, or until we release the fd) before proceeding with the
/// shutdown transaction. That guarantees our `PrepareForShutdown`
/// handler latches `shutting_down` BEFORE the unit-stop / systemd-shutdown
/// SIGTERM arrives — so that SIGTERM is correctly read as "real shutdown,
/// keep painting" and never misread as a plain `systemctl stop` (which
/// would clean-exit → black the screen mid-shutdown, the one outcome the
/// no-flash invariant forbids). `graceful_shutdown` drops the fd right
/// after latching, releasing logind to continue.
///
/// Best-effort: `None` if the system bus or the `Inhibit` call is
/// unavailable (no logind, polkit denial). The SIGTERM handler then falls
/// back to the in-practice "PrepareForShutdown arrives ~seconds before
/// the systemd-shutdown SIGTERM" ordering that the `graceful_shutdown`
/// re-entry-bail already relies on.
async fn acquire_shutdown_delay_inhibitor(proxy: &zbus::Proxy<'_>) -> Option<std::os::fd::OwnedFd> {
    // Inhibit(what, who, why, mode) -> h (fd). mode="delay".
    let fd: zbus::OwnedFd = match proxy
        .call(
            "Inhibit",
            &(
                "shutdown",
                "halmasuit",
                "paint wallpaper until halt for flash-free shutdown",
                "delay",
            ),
        )
        .await
    {
        Ok(fd) => fd,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "shutdown inhibitor: Inhibit refused; relying on PrepareForShutdown ordering"
            );
            return None;
        }
    };
    tracing::info!("shutdown delay inhibitor acquired");
    Some(std::os::fd::OwnedFd::from(fd))
}

/// Wire the reactive-wallpaper event consumer: a calloop channel fed by
/// a single `halmasuit-introspect` listener, drained on the main loop
/// with `&mut HalmasuitState`.
///
/// `emit()` logs first, then hands each `Event` to the registered
/// listener, which does a non-blocking send onto the channel (the
/// `&mut state` reentrancy trap is sidestepped: delivery is deferred to
/// the next loop turn). The handler resolves the event's wallpaper-facing
/// canonical name; for a bound `EventTime`/`EventValue` uniform it writes
/// the fire time / value and emits a `WallpaperUniformApplied` marker per
/// uniform. Events with no canonical name (per-frame churn, diagnostics,
/// and `WallpaperUniformApplied` itself) are cheap no-ops — the latter is
/// why the marker cannot re-trigger a write.
///
/// Live-only by design: events emitted before this registration are not
/// replayed (matching the bus's documented semantics).
fn spawn_wallpaper_event_consumer(loop_handle: &LoopHandle<'static, HalmasuitState>) {
    let (tx, channel) = calloop::channel::channel::<Event>();
    if let Err(e) = loop_handle.insert_source(channel, |event, (), state: &mut HalmasuitState| {
        let calloop::channel::Event::Msg(event) = event else {
            return;
        };
        let Some(event_name) = halmasuit_events::canonical_name(&event) else {
            return;
        };
        let Some(backend) = state.drm_backend.as_mut() else {
            return;
        };
        let value = halmasuit_events::event_value(&event);
        for uniform in backend.notify_wallpaper_event(event_name, value) {
            emit(&Event::WallpaperUniformApplied {
                event_name: event_name.to_owned(),
                uniform,
            });
        }
    }) {
        tracing::error!(error = %e, "insert wallpaper-event calloop channel failed");
        return;
    }

    // The Sender lives for the process lifetime inside the global
    // listener registry. Send is non-blocking; a closed channel (only at
    // teardown, once the loop source is gone) drops the event silently —
    // the observability path must never block or panic the emitter.
    halmasuit_introspect::register_listener(move |event| {
        let _ = tx.send(event.clone());
    });
}

/// Inner loop for the login1 watcher thread: drives zbus with
/// `zbus::block_on` for the thread's whole life. Connects to the
/// system bus, builds a signal stream on
/// `org.freedesktop.login1.Manager.PrepareForShutdown`, and forwards
/// each `(arming: bool,)` payload through `tx`. Exits if the connection
/// dies, the bus name vanishes, or `tx` is dropped — all of which are
/// terminal for the watcher's purpose.
fn run_prepare_for_shutdown_loop(tx: &calloop::channel::Sender<ShutdownMessage>) {
    // This worker starts after the UID change, so it inherits the main
    // thread's CAP_KILL. Clear both effective and permitted sets before
    // connecting to login1 or creating any zbus executor threads.
    if let Err(e) = caps::clear(None, caps::CapSet::Permitted) {
        tracing::error!(error = %e, "login1-watcher: cannot drop thread capabilities");
        return;
    }
    zbus::block_on(prepare_for_shutdown_loop(tx));
}

async fn prepare_for_shutdown_loop(tx: &calloop::channel::Sender<ShutdownMessage>) {
    use zbus::export::futures_core::Stream as _;

    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "login1-watcher: zbus system() failed; no shutdown cue");
            return;
        }
    };

    let proxy = match zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "login1-watcher: Proxy::new failed");
            return;
        }
    };

    let mut stream = match proxy.receive_signal("PrepareForShutdown").await {
        Ok(it) => it,
        Err(e) => {
            tracing::warn!(error = %e, "login1-watcher: receive_signal failed");
            return;
        }
    };

    tracing::info!("login1-watcher: subscribed to PrepareForShutdown");
    // Subscribe first, then cover a shutdown already in progress when
    // this thread connected. A queued duplicate is harmless.
    if proxy.get_property::<bool>("PreparingForShutdown").await == Ok(true) {
        let _ = tx.send(ShutdownMessage::Prepare(true));
        return;
    }
    if let Some(fd) = acquire_shutdown_delay_inhibitor(&proxy).await
        && tx.send(ShutdownMessage::Inhibitor(fd)).is_err()
    {
        return;
    }

    while let Some(msg) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await
    {
        let arming: bool = match msg.body().deserialize() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "login1-watcher: PrepareForShutdown body decode failed");
                continue;
            }
        };
        if tx.send(ShutdownMessage::Prepare(arming)).is_err() {
            // Receiver gone → compositor is shutting down on its own
            // (or never made it past startup). Nothing left to do.
            tracing::info!("login1-watcher: channel closed; exiting");
            return;
        }
    }
    tracing::info!("login1-watcher: signal stream ended");
}

/// Reap zombie children (coalesced SIGCHLD: one signal may cover
/// several deaths — loop until `waitpid` drains). Beyond reaping,
/// attribute each death: a greeter exit *before* authentication (R4)
/// is surfaced as `GreeterDiedPreAuth` and the now-stale greeter
/// handle cleared, instead of vanishing into a discarded status.
fn reap_zombie_children(state: &mut HalmasuitState) {
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    loop {
        let status = match waitpid(None, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) | Err(_) => return,
            Ok(status) => status,
        };
        let reaped_pid = match status {
            WaitStatus::Exited(pid, _) | WaitStatus::Signaled(pid, _, _) => {
                Some(pid.as_raw().cast_unsigned())
            }
            _ => None,
        };
        match reaped_pid.map(|pid| {
            (
                pid,
                classify_reaped_child(
                    pid,
                    state.greeter.as_ref().map(|g| g.pid),
                    state.session.as_ref().map(|s| s.uid),
                ),
            )
        }) {
            Some((pid, ReapOutcome::GreeterDiedPreAuth)) => {
                state.greeter = None;
                emit(&Event::GreeterDiedPreAuth { pid });
                tracing::warn!(greeter_pid = pid, "greeter exited before authentication");
            }
            Some((pid, ReapOutcome::GreeterDiedExpected)) => {
                state.greeter = None;
                tracing::debug!(?status, greeter_pid = pid, "reaped greeter post-auth");
            }
            _ => tracing::debug!(?status, "reaped child"),
        }
    }
}

/// Empty the calling thread's capability bounding set. Requires
/// `CAP_SETPCAP` in the effective set, so it runs while still root.
/// `main` calls it before the first thread exists, so every thread
/// inherits the empty set (the set is per-thread; see `task_caps`).
fn clear_bounding_set() -> io::Result<()> {
    use caps::CapSet;
    for cap in caps::all() {
        caps::drop(None, CapSet::Bounding, cap)
            .map_err(|e| io::Error::other(format!("bounding drop {cap}: {e}")))?;
    }
    Ok(())
}

/// Parse `HALMASUIT_INPUT_GID`, the `input` group. The compositor keeps
/// it as its saved set-gid after the drop (see `drop_privileges`) and
/// uses it as the fsgid for each input node open (see
/// `DirectInputInterface`). Unset means no input gid. `0` (root group)
/// and non-numeric values are refused.
///
/// # Errors
/// The value is not UTF-8, not a `u32`, or is `0`.
fn input_gid_from(raw: Option<&OsStr>) -> io::Result<Option<u32>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let s = raw
        .to_str()
        .ok_or_else(|| io::Error::other("HALMASUIT_INPUT_GID is not valid UTF-8"))?;
    match s.parse::<u32>() {
        Ok(0) => Err(io::Error::other(
            "HALMASUIT_INPUT_GID=0 refused: \
             the compositor must not keep the root group",
        )),
        Ok(g) => Ok(Some(g)),
        Err(e) => Err(io::Error::other(format!(
            "HALMASUIT_INPUT_GID={s:?} is not a u32: {e}"
        ))),
    }
}

/// Drop privileges to the configured compositor uid. The compositor
/// execs NO setuid helper and holds NO PAM handle — it relays auth to
/// the privileged `halmasuit-session` broker (Epic R2/R3/R15). So it
/// retains the absolute minimum: only `CAP_KILL`, to signal its
/// greeter child (which runs under a different uid) on session start.
/// The bounding set is already empty on every thread (`main` cleared
/// it before the first thread existed), so neither the compositor nor
/// anything it execs can ever gain a capability. The supplementary
/// group list is cleared, replacing whatever the unit inherited. The
/// `input` gid (`HALMASUIT_INPUT_GID`, when set) is the saved set-gid,
/// not a supplementary group: `execve` sets the saved gid to the
/// effective gid, so exec'd children (the sandboxed video decoder among
/// them) hold no `input` gid, while the compositor's own threads reach
/// it through `setfsgid` (see `DirectInputInterface`).
///
/// Capabilities and securebits are per-thread; only `setgroups`,
/// `setresgid` and `setresuid` reach every thread (glibc's setxid
/// broadcast). Every other step below acts on the calling (main)
/// thread alone, which is the only thread that keeps `CAP_KILL`: the
/// others lose all capabilities at the uid change because they never
/// set KeepCaps.
///
/// Order is load-bearing:
///   1. `prctl(PR_SET_KEEPCAPS, 1)` — without this, `setresuid`
///      below would clear the permitted capability set entirely.
///      KeepCaps preserves permitted; effective is still cleared
///      and must be rebuilt via `capset` (step 5).
///   2. `setgroups([])` — clear the supplementary groups while still
///      root, so the call has the `CAP_SETGID` it needs: before
///      `setresuid`, which clears the effective set.
///   3. `setresgid(egid, egid, saved)` — real and effective are the
///      compositor gid; saved is `input_gid`, or the compositor gid
///      when `HALMASUIT_INPUT_GID` is unset.
///   4. `setresuid(uid, uid, uid)` — drop uid. All three components
///      set to the same value so the process cannot resurrect root.
///      Permitted caps survive due to KeepCaps; effective caps are
///      kernel-cleared.
///   5. Single `capset(2)` writing both permitted and effective to
///      `{CAP_KILL}` in one syscall. The `caps` crate's high-level
///      `set()` does `capget+capset` per CapSet, so calling it
///      twice would be 4 syscalls; the kernel's `cap_user_data_t`
///      carries effective + permitted + inheritable in one payload
///      that `capset(2)` updates atomically. We bypass `caps::set`
///      for that.
///   6. Audit every thread (`task_caps::audit_all_tasks`): all uid
///      components are `uid`, the gid line is exactly
///      `[egid, egid, saved, egid]`, the supplementary group list is
///      empty, bounding/inheritable/ambient are empty, and
///      permitted/effective hold nothing beyond `CAP_KILL`. Any
///      violation fails the drop.
///
/// `SECBIT_NOROOT` / `SECBIT_NO_SETUID_FIXUP` are not set here. With
/// the setuid helper deleted there is no setuid-root execve to reason
/// about, but auditing those secbits against the libseat/DRM path is
/// a dedicated hardening pass, out of the privilege-separation epic's
/// scope (tracked as a follow-up, same as the systemd NNP posture —
/// see nix/module.nix).
fn drop_privileges(uid: u32) -> io::Result<()> {
    use nix::unistd::{Gid, Uid, getegid, setgroups, setresgid, setresuid};

    caps::securebits::set_keepcaps(true)
        .map_err(|e| io::Error::other(format!("set_keepcaps(true): {e}")))?;

    // Pin the gid explicitly when HALMASUIT_COMPOSITOR_GID is set;
    // fall back to getegid() otherwise. The env-pin is load-bearing
    // for the fromInitrd deployment: initramfs systemd has no NSS
    // (the user/group database auto-creation runs in stage 2
    // activation, long after this unit starts), so `Group=` on the
    // unit fails 216/GROUP for both name and numeric forms. Without
    // this env-driven path the compositor inherits PID1's gid 0
    // and would post-drop run as `compositorUid:0` (root group) —
    // the gid half of the privilege drop would silently regress.
    let target_gid = match std::env::var("HALMASUIT_COMPOSITOR_GID") {
        Ok(s) => match s.parse::<u32>() {
            Ok(0) => {
                // Defense-in-depth gid floor mirroring the existing
                // Nix-side `cfg.compositorUid != 0` assertion. The
                // module sources HALMASUIT_COMPOSITOR_GID from the
                // greeter group's gid (non-zero by default), but an
                // env-override misconfig — or a hostile reuse of the
                // unit's environment — could otherwise land the
                // compositor at gid 0 (root group) after the drop.
                // The CLAUDE.md hard rule about UID_MIN ≥1000 is
                // scoped to the broker's session-leader child; this
                // is the symmetric in-binary floor for the
                // compositor process itself.
                return Err(io::Error::other(
                    "HALMASUIT_COMPOSITOR_GID=0 refused: \
                     the compositor must not run with the root group",
                ));
            }
            Ok(g) => Gid::from_raw(g),
            Err(e) => {
                return Err(io::Error::other(format!(
                    "HALMASUIT_COMPOSITOR_GID={s:?} is not a u32: {e}"
                )));
            }
        },
        Err(_) => getegid(),
    };
    let saved_gid = input_gid_from(std::env::var_os("HALMASUIT_INPUT_GID").as_deref())?
        .map_or(target_gid, Gid::from_raw);

    setgroups(&[]).map_err(|e| io::Error::other(format!("setgroups([]): {e}")))?;

    setresgid(target_gid, target_gid, saved_gid).map_err(|e| {
        io::Error::other(format!(
            "setresgid({target_gid}, {target_gid}, {saved_gid}): {e}"
        ))
    })?;

    let u = Uid::from_raw(uid);
    setresuid(u, u, u).map_err(|e| io::Error::other(format!("setresuid({u}): {e}")))?;

    capset_permitted_effective_cap_kill()
        .map_err(|e| io::Error::other(format!("capset permitted=effective={{CAP_KILL}}: {e}")))?;

    let expected_gids = [
        target_gid.as_raw(),
        target_gid.as_raw(),
        saved_gid.as_raw(),
        target_gid.as_raw(),
    ];
    task_caps::audit_all_tasks(uid, expected_gids)
        .map_err(|e| io::Error::other(format!("post-drop thread audit: {e}")))?;

    Ok(())
}

/// Single `capset(2)` writing the calling thread's permitted +
/// effective sets to `{CAP_KILL}` and clearing inheritable.
/// Encapsulates the raw FFI so the caller stays unsafe-free.
///
/// # Errors
/// Any errno from `capset(2)`.
fn capset_permitted_effective_cap_kill() -> io::Result<()> {
    // _LINUX_CAPABILITY_VERSION_3 — the only version still supported
    // by recent kernels. CAP_KILL = 5 per uapi/linux/capability.h.
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    const CAP_KILL_BIT: u32 = 1 << 5;

    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: libc::c_int,
    }
    #[repr(C)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    let mut header = CapHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0, // 0 ⇒ calling thread
    };
    // _V3 takes a [CapData; 2] (low 32 + high 32 bits of the cap
    // bitmask). CAP_KILL fits in the low half; high half stays zero.
    let data = [
        CapData {
            effective: CAP_KILL_BIT,
            permitted: CAP_KILL_BIT,
            inheritable: 0,
        },
        CapData {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];

    // SAFETY: `capset(2)` reads `header` (one CapHeader) and `data`
    // (two CapData entries) by pointer. Both are valid stack
    // allocations of the correct repr(C) layout for kernel
    // `__user_cap_header_struct` / `__user_cap_data_struct`.
    // Returns 0 on success, -1 with errno on failure.
    #[expect(unsafe_code, reason = "raw capset syscall via libc")]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_capset,
            std::ptr::addr_of_mut!(header),
            data.as_ptr(),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether a peer that just connected to the Wayland socket is
/// authorised, given its SO_PEERCRED `peer_uid`.
///
/// Epic #1 R1. The socket is chmod 0660 to the `halmasuit-greeter`
/// group so the greeter/session can `connect(2)` — but group
/// membership is not identity. A peer is authorised iff its uid is
/// the greeter uid (pre-auth, the only client) or the authenticated
/// session uid (post-auth, recorded by [`start_session`]). The
/// greeter uid stays valid post-auth because greeter teardown can
/// race the session connect. Mirrors the greetd listener's uid check.
fn wayland_peer_authorized(peer_uid: u32, greeter_uid: u32, session_uid: Option<u32>) -> bool {
    peer_uid == greeter_uid || session_uid == Some(peer_uid)
}

// ── Wayland event-loop integration ──────────────────────────────────────

/// calloop callback for the wayland Display source. The Display is
/// owned by calloop's `Generic` wrapper (`NoIoDrop`); accessing the
/// inner value requires an unsafe call to `get_mut`.
#[expect(
    unsafe_code,
    reason = "calloop's NoIoDrop<Display>::get_mut is unsafe to prevent accidentally dropping the wrapped fd; the callback never drops display"
)]
fn dispatch_display(
    _: calloop::Readiness,
    display: &mut calloop::generic::NoIoDrop<Display<HalmasuitState>>,
    state: &mut HalmasuitState,
) -> Result<PostAction, io::Error> {
    // SAFETY: we never drop the display from this callback; calloop
    // owns the fd for the lifetime of the source.
    unsafe {
        display
            .get_mut()
            .dispatch_clients(state)
            .map_err(io::Error::other)?;
    }
    Ok(PostAction::Continue)
}

// Every smithay protocol handler above dispatches through smithay's
// `Dispatch2`/`GlobalDispatch2` user data; one macro wires them all.
smithay::delegate_dispatch2!(HalmasuitState);

/// Run one main-loop iteration behind a fault boundary (Epic #1 R5).
///
/// `body` is the dispatch+flush step. A `?`-propagated `Err` or a
/// panic in any calloop callback would otherwise unwind out of
/// `main()` → non-zero exit → systemd `Restart=on-failure` → DRM
/// master re-acquired → the visible flash this project exists to
/// delete. So neither escapes: an `Err` is logged and the loop
/// continues; a panic is caught and the loop continues.
///
/// `AssertUnwindSafe` is deliberate. The body borrows `&mut state`,
/// which is not `UnwindSafe`, so a caught panic may leave compositor
/// state inconsistent. Per R5 the no-flash invariant outranks a
/// possibly-degraded session: staying alive degraded beats a
/// guaranteed flash, and clean re-exec recovery is Phase B's job, not
/// a crash-loop's. There is intentionally no retry cap that
/// eventually exits — that would reintroduce the flash. An unbroken
/// error loop is still not a flash.
///
/// The degraded-iteration log is rate-limited. calloop's dispatch
/// timeout is an upper bound, not a floor: a persistently-ready
/// faulted fd (e.g. a Wayland client fd stuck at HUP) returns from
/// `dispatch` immediately every iteration, so the loop spins at CPU
/// speed. Logging once per iteration would reproduce the prior
/// broken-pipe pathology (~237k lines in ~535s). `consecutive_errors`
/// (owned by the caller, reset on the first clean iteration) gates
/// the log to the first few failures plus power-of-two boundaries —
/// O(log n) lines for n failures — and emits a one-line recovery
/// summary when the fault clears.
fn run_loop_iteration(consecutive_errors: &mut u32, body: impl FnOnce() -> io::Result<()>) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(Ok(())) => {
            if *consecutive_errors != 0 {
                tracing::error!(
                    suppressed = *consecutive_errors,
                    "event-loop recovered after degraded iterations"
                );
                *consecutive_errors = 0;
            }
        }
        Ok(Err(e)) => {
            *consecutive_errors += 1;
            if should_log_degraded(*consecutive_errors) {
                tracing::error!(
                    error = %e,
                    consecutive = *consecutive_errors,
                    "event-loop dispatch error; degrading in place — \
                     process exit would re-acquire DRM master and flash"
                );
            }
        }
        Err(_panic) => {
            *consecutive_errors += 1;
            if should_log_degraded(*consecutive_errors) {
                tracing::error!(
                    consecutive = *consecutive_errors,
                    "event-loop iteration panicked; degrading in place — \
                     process exit would re-acquire DRM master and flash"
                );
            }
        }
    }
}

/// Whether the `n`-th consecutive degraded iteration should be logged.
/// First five, then power-of-two boundaries: O(log n) lines for a
/// persistent fault instead of one-per-iteration, while still
/// surfacing the fault promptly and marking escalation.
const fn should_log_degraded(n: u32) -> bool {
    n <= 5 || n.is_power_of_two()
}

fn notify_presented_clients(state: &mut HalmasuitState, output: &Output) {
    // R2 (convergence epic): post-present frame-callback
    // emission. Wayland spec Appendix A `wl_surface::frame`
    // requires the server to notify clients when it's a good
    // time to draw the next frame; Mesa's
    // `dri2_wl_surface_throttle` (in `libEGL_mesa`) blocks
    // `eglSwapBuffers` until that callback arrives, so a
    // server that never fires wedges every EGL client on its
    // second swap. Walk the surfaces visible on the just-
    // presented output and send via smithay's canonical
    // helpers; explicit clones drop the `LayerMap` guard
    // before send_frame iterates.
    let time = state.start_time.elapsed();
    // P2 (review-round-3): the per-VBlank allocations below
    // are bounded by design:
    //  - `Vec<LayerSurface>::collect()` size ≤ 4 (Layer enum
    //    cardinality: Background / Bottom / Top / Overlay).
    //    One heap alloc / 16 ms.
    //  - `output.clone()` is an Arc bump (~50 ns). Per-surface
    //    invocations inside the closures below are bounded by
    //    the foreground tree size; smithay's `Output` is
    //    internally Arc-counted.
    // Explicit collect-then-iter drops the LayerMap guard
    // before `send_frame` runs (re-entering the LayerMap
    // inside send_frame would deadlock).
    let layers: Vec<smithay::desktop::LayerSurface> =
        smithay::desktop::layer_map_for_output(output)
            .layers()
            .cloned()
            .collect();
    for layer in &layers {
        layer.send_frame(output, time, None, |_, _| Some(output.clone()));
    }
    if let Some(toplevel) = state.foreground_toplevel.as_ref() {
        smithay::desktop::utils::send_frames_surface_tree(
            toplevel.wl_surface(),
            output,
            time,
            None,
            |_, _| Some(output.clone()),
        );
    }

    // R9 (convergence): emit wp_presentation_feedback.presented
    // for any surface that requested it on its last commit.
    // smithay's `take_presentation_feedback_surface_tree` walks
    // the cached feedback per surface; we drive it for the
    // foreground tree + each layer. The primary-scanout-output
    // closure returns the output that just flipped — the layers
    // walked here are that output's, and the foreground toplevel
    // is composited on every output.
    let kind = smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::Vsync;
    let mut feedback = smithay::desktop::utils::OutputPresentationFeedback::new(output);
    if let Some(toplevel) = state.foreground_toplevel.as_ref() {
        smithay::desktop::utils::take_presentation_feedback_surface_tree(
            toplevel.wl_surface(),
            &mut feedback,
            |_, _| Some(output.clone()),
            |_, _| kind,
        );
    }
    for layer in &layers {
        smithay::desktop::utils::take_presentation_feedback_surface_tree(
            layer.wl_surface(),
            &mut feedback,
            |_, _| Some(output.clone()),
            |_, _| kind,
        );
    }
    let refresh = smithay::wayland::presentation::Refresh::fixed(state.refresh_period);
    state.presentation_seq = state.presentation_seq.wrapping_add(1);
    feedback.presented::<_, smithay::utils::Monotonic>(
                time,
                refresh,
                state.presentation_seq,
                smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::Vsync,
            );
}

/// DRM vblank / error handler invoked by the calloop source registered
/// inside `drm::setup_drm_backend` and `drm::setup_drm_direct`. Lifted
/// to a free function so both DRM-bootstrap paths share the exact same
/// per-frame logic (R5 popup cleanup, R2 frame callbacks, R9
/// `wp_presentation_feedback`) — the libseat and direct-open paths
/// differ only in fd acquisition.
fn handle_drm_event(
    event: smithay::backend::drm::DrmEvent,
    _meta: &mut Option<smithay::backend::drm::DrmEventMetadata>,
    state: &mut HalmasuitState,
) {
    // Keep completing flips until halt. Smithay advances a pending
    // buffer on frame_submitted, including the first wallpaper-only one.
    match event {
        smithay::backend::drm::DrmEvent::VBlank(crtc) => {
            // Acknowledge the page-flip on the output owning this CRTC
            // and recover WHICH output flipped, so the per-output
            // frame-callback / presentation-feedback work below targets
            // that output's surfaces (extended multi-output: each CRTC
            // flips independently). A frame_submitted error or an
            // unmatched CRTC skips this cycle's callbacks; the next
            // vblank recovers.
            let flipped = state.drm_backend.as_mut().and_then(|backend| {
                backend.frame_submitted(crtc).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "DRM frame_submitted failed");
                    None
                })
            });
            let Some(output) = flipped else {
                return;
            };
            if !state.shutting_down {
                state.popups.cleanup();
                notify_presented_clients(state, &output);
            }

            // Epic #53: VBLANK-DRIVEN continuous render. Re-render the
            // just-flipped output so an animated wallpaper (shader/video)
            // advances at the DISPLAY REFRESH — one render per vblank,
            // vsync-locked — instead of the fixed-interval keepalive
            // timer that previously capped it at 10 fps. render_output is
            // damage-gated, so a constant frame queues nothing and the
            // loop idles (no busy-loop); the keepalive timer re-primes
            // any stall. Compute the foreground + want-flag under
            // immutable borrows first, then the single mutable backend
            // borrow (disjoint fields).
            let fg = if state.shutting_down {
                None
            } else {
                state
                    .foreground_toplevel
                    .as_ref()
                    .map(|t| t.wl_surface().clone())
            };
            let wants_continuous = state
                .drm_backend
                .as_ref()
                .is_some_and(|backend| backend.wallpaper_wants_continuous(&output));
            if let Some(backend) = state.drm_backend.as_mut() {
                backend.note_vblank();
                if wants_continuous
                    && let Err(e) = backend.render_output(crtc, fg.as_ref(), HALMASUIT_BRAND_CLEAR)
                {
                    tracing::warn!(error = %e, "vblank render_output failed");
                }
            }
        }
        smithay::backend::drm::DrmEvent::Error(e) => {
            tracing::warn!(error = %e, "DRM device error");
        }
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "main() is the wiring point — splitting smithay+greetd+calloop \
              setup into helpers obscures the sequential boot story without \
              meaningfully helping reviewers"
)]
fn main() -> io::Result<()> {
    #[cfg(feature = "preview")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--preview")) {
        return preview::run();
    }

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_writer(make_shutdown_safe_stderr)
        .with_env_filter(env_filter)
        .init();

    emit(&Event::Started {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    });

    // Block the calloop-consumed signals process-wide BEFORE anything
    // spawns a thread (Mesa/EGL driver threads start during DRM init;
    // the DBus + journal + watcher threads later). New threads inherit
    // this mask, so the kernel can only deliver these process-directed
    // signals to the main thread's signalfd — never to a worker thread
    // that would default-terminate the compositor. calloop's `Signals`
    // source re-blocks + owns the signalfd; this just guarantees the
    // block predates every thread.
    {
        use nix::sys::signal::{SigSet, Signal};
        let mut mask = SigSet::empty();
        for sig in [
            Signal::SIGTERM,
            Signal::SIGINT,
            Signal::SIGCHLD,
            Signal::SIGHUP,
        ] {
            mask.add(sig);
        }
        if let Err(e) = mask.thread_block() {
            tracing::warn!(error = %e, "pre-block of calloop signals failed");
        }
    }

    // Epic #71 R-honest.7: the cooperative VT-switch signals
    // (relsig/acqsig) are REALTIME signals (SIGRTMIN+n), not SIGUSR1/2.
    // They are process-directed (kernel kill_pid → group_send_sig_info),
    // so the kernel delivers them to ANY thread that hasn't blocked
    // them; SIGUSR1/2 are in the namespace libraries grab (Mesa/EGL
    // workers, glibc helpers; SIGUSR1 is an X server's parent-readiness
    // signal — freedesktop #87322), so a worker thread silently
    // swallowed them. A realtime signal is a private number no library
    // touches; blocking it here (before any thread spawns) keeps it
    // pending for the dedicated VT signalfd registered below. nix's
    // SigSet can't represent RT signals, so this goes through raw libc.
    if let Err(e) = vt_switch::block_vt_signals() {
        tracing::warn!(error = %e, "pre-block of VT realtime signals failed");
    }

    // Epic #71 R-honest.8: reset the systemd watchdog clock as early as
    // possible (the watchdog starts counting at exec, but DRM/EGL/GBM
    // bring-up before the event loop's first ping can take >10s). The
    // loop-driven timer below takes over once we're running.
    notify_systemd_watchdog();

    // Empty the capability bounding set while the process is still
    // single-threaded. The bounding set is per-thread and every thread
    // created later inherits its creator's (Mesa/NVIDIA EGL driver
    // threads during DRM init, zbus's runtime thread, the login1
    // watcher), while `drop_privileges` can only empty the calling
    // thread's. Clearing it here, before any of those exist, is what
    // makes "nothing the compositor execs can ever gain a capability"
    // hold for every thread; `drop_privileges` audits the result. Only
    // when a drop will follow: a dev launch without
    // HALMASUIT_COMPOSITOR_UID never drops and is refused if root.
    if compositor_uid_from_env()?.is_some() {
        clear_bounding_set()?;
    }

    let kernel_log = kernel_log::KernelLog::inherited().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "kernel log shortcut unavailable");
        None
    });

    // Phase B (boot-from-initrd) runtime detection. `/etc/initrd-release`
    // is the systemd-canonical signal that we're in the initramfs
    // (INITRD_INTERFACE spec); the rootfs filesystem doesn't ship the
    // file. `initrd-switch-root.service` removes it during the pivot.
    //
    // When this is true, halmasuit:
    //   - sets `argv[0][0] = '@'` (defense-in-depth alongside the
    //     unit's `SurviveFinalKillSignal=yes`, per RESEARCH.md
    //     Phase 2);
    //   - opens DRM directly and issues SET_MASTER (no libseat — there
    //     is no seatd in the initramfs);
    //   - skips libinput, greetd, and the greeter (no users yet);
    //   - stays root for its initramfs lifetime; the privilege drop
    //     lands in a follow-up Phase B task that wires the post-pivot
    //     transition. `HALMASUIT_COMPOSITOR_UID` is intentionally not
    //     consulted on this path.
    //   - inserts a calloop poll for `/etc/initrd-release` disappearance
    //     and emits `Phase::RootfsReady` once observed.
    //
    // When this is false, the existing rootfs-only deployment path
    // is unchanged: libseat-brokered DRM, greetd listener, greeter,
    // privilege drop.
    let in_initramfs = context::is_initramfs();
    if in_initramfs {
        context::set_argv0_marker();
        emit_phase(Phase::InitramfsInit);
    }

    // Resolve the DRM device path before anything else (the path may
    // be `None` for the dev/test SKIP path). The actual DRM/GBM/EGL/GLES
    // setup happens further down, after the calloop event loop is
    // built — `setup_drm_backend` needs `loop_handle` to wire the
    // page-flip event source.
    let drm_device_path = drm_device_path_from_env()?;
    // Parsed here so a malformed value fails startup even when the DRM
    // device is the dev/test SKIP path; resolved only with a DRM device.
    let render_node_spec = render_node_spec_from_env()?;
    // The wallpaper plane (epic G1/R3/R6). Constructed once inside
    // `setup_drm_backend`; `is_some()` here also gates the frame-0
    // wallpaper anchor emitted below.
    let wallpaper_config = wallpaper_config_from_env()?;
    let wallpaper_configured = wallpaper_config.is_some();
    // Whether the configured wallpaper needs the periodic wallpaper-engine
    // tick — true for any animated backend (shader, video). Image is
    // static so the tick would be pure waste. This mirrors the runtime
    // `WallpaperBackend::wants_continuous_render` decision, but at the
    // config layer because the timer is registered BEFORE the backend
    // is instantiated. The agreement test in
    // `wallpaper::config::tests::needs_tick_agrees_with_backend_runtime`
    // pins these two views to stay in sync across future variant adds.
    let wallpaper_needs_tick = wallpaper_config
        .as_ref()
        .is_some_and(crate::wallpaper::WallpaperConfig::needs_tick);

    // Epic #42 R3 diagnostic: pin which wallpaper backend the compositor
    // selected + whether the tick timer will register. A gen-404 user
    // report ("shader visible but static") is ambiguous between (a)
    // animated backend with frozen iTime and (b) static backend being
    // mistaken for a shader. This event resolves the ambiguity on the
    // next boot's journal without RUST_LOG=debug.
    tracing::info!(
        target: "halmasuit::wallpaper::diag",
        wallpaper_configured = wallpaper_configured,
        wallpaper_kind = match wallpaper_config.as_ref() {
            None => "none",
            Some(crate::wallpaper::WallpaperConfig::Image { .. }) => "image",
            Some(crate::wallpaper::WallpaperConfig::Shader { .. }) => "shader",
            Some(crate::wallpaper::WallpaperConfig::Video { .. }) => "video",
        },
        needs_tick = wallpaper_needs_tick,
        "wallpaper config resolved",
    );

    // Initialize the Wayland display + protocol state.
    let display: Display<HalmasuitState> = Display::new().map_err(io::Error::other)?;
    let display_handle = display.handle();
    let compositor_state = CompositorState::new::<HalmasuitState>(&display_handle);
    let xdg_shell_state = XdgShellState::new::<HalmasuitState>(&display_handle);

    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(&display_handle, "seat0".to_owned());
    // Keyboard + pointer capabilities. Real events arrive via the
    // libinput backend (inserted on the DRM path below) and are
    // routed to the focused client. XkbConfig::default() is the
    // system default layout; 200ms delay / 25Hz repeat is the
    // conventional wlroots default.
    seat.add_keyboard(smithay::input::keyboard::XkbConfig::default(), 200, 25)
        .map_err(|e| io::Error::other(format!("seat.add_keyboard: {e}")))?;
    seat.add_pointer();
    // wl_touch capability — locked in the 25-protocol scope. libinput
    // touch events route through this handle in `dispatch_libinput`;
    // even on systems without a touch device the capability is
    // advertised, matching wl_seat's contract.
    seat.add_touch();

    let output_manager_state =
        OutputManagerState::new_with_xdg_output::<HalmasuitState>(&display_handle);

    // wl_shm. Empty formats iter requests just ARGB8888 + XRGB8888,
    // which the spec mandates always be advertised. Additional formats
    // come with the renderer task.
    let shm_state = ShmState::new::<HalmasuitState>(&display_handle, std::iter::empty());
    let layer_shell_state = WlrLayerShellState::new::<HalmasuitState>(&display_handle);

    let mut event_loop: EventLoop<HalmasuitState> =
        EventLoop::try_new().map_err(io::Error::other)?;
    let loop_handle = event_loop.handle();

    // Build the DRM backend if a device path was resolved. Two paths
    // (R2.3 collapsed the prior three into two by removing the libseat-
    // brokered branch):
    //
    // 1. `Some(path)`: open the path resolved from `drm_device_path_from_env`
    //    (see `drm::DrmDeviceSpec` for the env contract — Auto-discover
    //    / Path / Pci) directly and issue `SET_MASTER` ourselves (no
    //    libseat, no seatd). Same for both rootfs and initramfs
    //    deployments — halmasuit is a system compositor and holds
    //    master for its entire lifetime. Probes
    //    drm-master-probe-phase{1,2,4} validated that the master
    //    designation survives both `setresuid` and `switch_root`. In
    //    rootfs mode, libinput is enumerated here too via the direct-
    //    open path; in initramfs mode, libinput attaches post-pivot
    //    once `/dev/input/event*` is available on the rootfs.
    // 2. `None`: the dev/test SKIP path — synthesized 1920x1080
    //    placeholder so wl_clients can still discover an output global.
    let (drm_backend, drm_token, outputs, libinput) = if let Some(path) = &drm_device_path {
        let render_node_path = render_node_spec
            .as_ref()
            .map(|spec| render_node::resolve(spec, DRM_RESOLVE_DEADLINE))
            .transpose()?;
        if let Some(render_node_path) = &render_node_path {
            tracing::info!(?render_node_path, "render node resolved");
        }
        let (backend, token, real_outputs) = drm::setup_drm_direct(
            path,
            &loop_handle,
            handle_drm_event,
            wallpaper_config,
            render_node_path.as_deref(),
        )?;
        // One wl_output global per connector (extended multi-output).
        for output in &real_outputs {
            output.create_global::<HalmasuitState>(&display_handle);
        }
        emit_phase(Phase::DrmMasterAcquired);
        // Enumerate input in BOTH deployments. halmasuit is root here in
        // either case, so each `/dev/input/event*` is opened directly (no
        // libseat). Initramfs: the interactive LUKS prompt
        // (`halmasuit-luks`, a `wl_keyboard` client) needs the seat to
        // receive keys pre-pivot — without this the prompt renders but
        // cannot be typed into. `setup_post_pivot_input`'s
        // `libinput.is_none()` guard then skips the duplicate
        // post-pivot call. The enumerated device count is logged by
        // `setup_libinput_direct`, so a keyboard-less initramfs is visible
        // in the journal rather than a silent no-op. In the initramfs the
        // hotplug watch is not started here; it starts after switch-root,
        // in `run_post_pivot_setup`.
        let libinput = if in_initramfs {
            // Graceful: a libinput-context failure must not fail the boot
            // (the non-interactive `--passphrase-from` auto-unlock path
            // needs no input). Zero devices is already logged + non-fatal.
            match setup_libinput_direct(&loop_handle) {
                Ok(direct) => Some(direct),
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        "initramfs: setup_libinput_direct failed; the interactive LUKS prompt will not receive keyboard input"
                    );
                    None
                }
            }
        } else {
            let mut direct = setup_libinput_direct(&loop_handle)?;
            // Degraded-state recoverable: the nodes present at startup are
            // already attached, so a failed watch costs only hotplug.
            if let Err(e) = start_input_hotplug(&loop_handle, &mut direct) {
                tracing::error!(
                    error = %e,
                    "rootfs: input hotplug watch failed to start; devices plugged after startup will not be added"
                );
            }
            Some(direct)
        };
        (Some(backend), Some(token), real_outputs, libinput)
    } else {
        // SKIP path: synthesized placeholder. Geometry is invented;
        // the advertisement exists so clients can discover an output
        // and proceed past their wl_registry phase.
        let output_mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000, // 60 Hz, in mHz per the wl_output spec
        };
        let synth = Output::new(
            "output-0".to_owned(),
            PhysicalProperties {
                size: (480, 270).into(), // mm; ~96 DPI assumption
                subpixel: Subpixel::Unknown,
                make: "halmasuit".to_owned(),
                model: "synthesized-1080p".to_owned(),
                serial_number: String::new(),
            },
        );
        synth.create_global::<HalmasuitState>(&display_handle);
        synth.change_current_state(Some(output_mode), None, None, Some((0, 0).into()));
        synth.set_preferred(output_mode);
        (None, None, vec![synth], None)
    };

    // R10 (convergence): zwp_linux_dmabuf_v1 global. Mesa-EGL
    // clients prefer dmabuf over wl_shm — without this global they
    // operate at significantly degraded performance and extra wedge
    // surface area. Format list comes from the renderer's
    // `dmabuf_formats()` when the DRM backend is present. The default
    // feedback names the opened DRM device's render node as main
    // device, so a client's EGL selects the GPU halmasuit renders on;
    // without a render node the global stays at version 3 with no
    // feedback. On the SKIP path (no renderer) we don't advertise the
    // global at all (advertising a global we can't serve is the
    // `linux-dmabuf-v1`-lie anti-pattern the epic codifies).
    // Phase B: wp_viewporter — crop+scale-to-output (subsurface
    // scaling, HiDPI fractional-scale composition). Both Qt 6 and
    // GTK 4 bind this; smithay handles all the per-surface logic.
    let viewporter_state =
        smithay::wayland::viewporter::ViewporterState::new::<HalmasuitState>(&display_handle);
    // Phase B: wp_fractional_scale_manager_v1 — HiDPI fractional
    // scale negotiation. Smithay manages per-surface state.
    let fractional_scale_state =
        smithay::wayland::fractional_scale::FractionalScaleManagerState::new::<HalmasuitState>(
            &display_handle,
        );
    // Phase B: wp_single_pixel_buffer_manager_v1 — solid-color
    // buffers without an allocator. GTK 4 uses for backgrounds.
    let single_pixel_buffer_state =
        smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<HalmasuitState>(
            &display_handle,
        );
    // Phase B: zwp_pointer_gestures_v1 — GTK 4 touchpad gestures
    // (swipe / pinch / hold). Smithay manages the per-gesture
    // dispatch from libinput passthrough.
    let pointer_gestures_state = smithay::wayland::pointer_gestures::PointerGesturesState::new::<
        HalmasuitState,
    >(&display_handle);
    // Phase B: zwp_tablet_manager_v2 — stylus / eraser / tablet pad.
    // Smithay manages the per-tool state on the seat.
    let tablet_manager_state = smithay::wayland::tablet_manager::TabletManagerState::new::<
        HalmasuitState,
    >(&display_handle);
    // Phase B: zxdg_decoration_manager_v1 — always answer ServerSide
    // (= "no decoration is server's contribution") for halmasuit's
    // fullscreen toplevel model. Qt avoids double titlebars.
    let xdg_decoration_state = smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<
        HalmasuitState,
    >(&display_handle);
    // Phase B: xdg_activation_v1 — Qt 6 / GTK 4 use this for
    // window activation requests. halmasuit's foreground is
    // greeter→session lifecycle driven; we accept tokens (smithay
    // default) and log+ignore activations.
    let xdg_activation_state = smithay::wayland::xdg_activation::XdgActivationState::new::<
        HalmasuitState,
    >(&display_handle);
    // Phase B: zwp_idle_inhibit_manager_v1 — GTK 4 binds. No idle
    // behavior in v1; inhibit/uninhibit handlers are no-ops.
    let idle_inhibit_state = smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<
        HalmasuitState,
    >(&display_handle);
    // Accept shortcut inhibitor requests without activating them.
    let keyboard_shortcuts_inhibit_state =
        smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState::new::<
            HalmasuitState,
        >(&display_handle);
    // Phase B: xdg_foreign_v2 — cross-client toplevel handle
    // export/import. v1 hosts one fullscreen toplevel per phase so
    // embedding is inert; smithay tracks handle bookkeeping.
    let xdg_foreign_state =
        smithay::wayland::xdg_foreign::XdgForeignState::new::<HalmasuitState>(&display_handle);
    // Phase B: xdg_wm_dialog_v1 — GTK 4 / Qt 6 mark dialog toplevels
    // via this. halmasuit takes no action on the hint.
    let xdg_dialog_state = smithay::wayland::shell::xdg::dialog::XdgDialogState::new::<
        HalmasuitState,
    >(&display_handle);
    // Phase B: xdg_toplevel_icon_manager_v1 — toolkits attach icons
    // to toplevels via this protocol. halmasuit shows no titlebar/
    // task list in v1; icon is cached but unused.
    let xdg_toplevel_icon_manager =
        smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager::new::<HalmasuitState>(
            &display_handle,
        );
    // Phase B: wl_data_device_manager — wayland.xml core selection/
    // DnD global. Selection (clipboard) routing between clients is
    // handled internally by smithay. Cross-client DnD is non-
    // existent in halmasuit's single-fullscreen-toplevel-per-phase
    // model; smithay's default `dnd_requested` gracefully cancels
    // the source.
    let data_device_state = smithay::wayland::selection::data_device::DataDeviceState::new::<
        HalmasuitState,
    >(&display_handle);
    // Phase B: zwp_primary_selection_device_manager_v1 — X11-style
    // middle-click primary buffer. Shares the SelectionHandler with
    // data-device (smithay routes via SelectionTarget::Primary).
    let primary_selection_state =
        smithay::wayland::selection::primary_selection::PrimarySelectionState::new::<HalmasuitState>(
            &display_handle,
        );
    // Phase B: zwp_text_input_manager_v3 — Qt-mandatory IME protocol.
    // No input-method-v2 paired (out of scope), so clients bind and
    // track focus but receive no preedit/commit_string events. Per-
    // seat TextInputHandle is lazily inserted into Seat user_data on
    // first GetTextInput request.
    let text_input_manager_state =
        smithay::wayland::text_input::TextInputManagerState::new::<HalmasuitState>(&display_handle);
    // Phase B: wp_cursor_shape_manager_v1 — clients request named
    // cursors instead of attaching their own buffers. Smithay routes
    // set_shape through SeatHandler::cursor_image as
    // CursorImageStatus::Named(CursorIcon); R8b-state already stores
    // it, so this is a pure advertise-and-delegate.
    let cursor_shape_state = smithay::wayland::cursor_shape::CursorShapeManagerState::new::<
        HalmasuitState,
    >(&display_handle);

    // R9 (convergence): wp_presentation global. CLOCK_MONOTONIC is
    // what halmasuit's start_time / VBlank timestamps use, so the
    // client's `presented` event timestamps are directly comparable
    // to its other monotonic samples.
    let presentation_state = smithay::wayland::presentation::PresentationState::new::<HalmasuitState>(
        &display_handle,
        u32::try_from(libc::CLOCK_MONOTONIC)
            .expect("CLOCK_MONOTONIC is c_int=1 on Linux; fits u32"),
    );

    let mut dmabuf_state = smithay::wayland::dmabuf::DmabufState::new();
    let dmabuf_global = drm_backend.as_ref().map(|b| {
        use smithay::backend::renderer::ImportDma;
        let formats: Vec<_> = b.renderer.dmabuf_formats().into_iter().collect();
        let feedback = b.dmabuf_main_device.and_then(|main_device| {
            match smithay::wayland::dmabuf::DmabufFeedbackBuilder::new(main_device, formats.clone())
                .build()
            {
                Ok(feedback) => Some(feedback),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "building dmabuf default feedback failed; zwp_linux_dmabuf_v1 stays at version 3"
                    );
                    None
                }
            }
        });
        if let Some(feedback) = feedback {
            tracing::info!(
                count = formats.len(),
                "advertising zwp_linux_dmabuf_v1 with default feedback from the render node"
            );
            dmabuf_state.create_global_with_default_feedback::<HalmasuitState>(
                &display_handle,
                &feedback,
            )
        } else {
            tracing::info!(
                count = formats.len(),
                "advertising zwp_linux_dmabuf_v1 version 3 with renderer-derived format tranche"
            );
            dmabuf_state.create_global::<HalmasuitState>(&display_handle, formats)
        }
    });

    // Bind the Wayland listening socket. smithay's ListeningSocketSource
    // places the socket at $XDG_RUNTIME_DIR/<name>; production halmasuit's
    // systemd unit sets XDG_RUNTIME_DIR=/run/halmasuit via the NixOS
    // module's RuntimeDirectory + Environment directives.
    let socket = ListeningSocketSource::with_name("wayland-0")
        .map_err(|e| io::Error::other(format!("bind wayland socket: {e}")))?;
    let socket_path = socket.socket_name().to_owned();
    tracing::info!(socket = ?socket_path, "wayland socket bound");

    // Widen the socket perms from smithay's default 0700 to 0660 so
    // the greeter (running as the configured greeter system user, in
    // group `halmasuit-greeter` per the NixOS module) can `connect(2)`.
    // The systemd unit's `Group=halmasuit-greeter` directive gives the
    // socket file group ownership; this chmod opens it to the group.
    // Same shape as the greetd socket bind in `halmasuit-greetd`'s
    // `bind_socket` helper.
    //
    // `socket.socket_name()` returns just the basename (e.g.
    // "wayland-0"); the actual file lives at $XDG_RUNTIME_DIR/<name>.
    //
    // Group ownership: the rootfs `enable` deployment lets systemd's
    // `Group = cfg.greeterGroup` directive set the process's egid
    // before this bind, so the file inherits the right gid. The
    // initramfs Phase B unit can't use `Group=` (no NSS in initramfs;
    // `Group=halmasuit-greeter` fails 216/GROUP). Honour an explicit
    // `HALMASUIT_WAYLAND_GROUP_GID` so the same 0660 protections work
    // cross-deployment: the gid is baked into the module from the
    // greeter group's resolved gid in rootfs config.
    let xdg_runtime_dir =
        std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/run/halmasuit".into());
    let abs_socket_path = PathBuf::from(xdg_runtime_dir).join(&socket_path);
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o660);
        std::fs::set_permissions(&abs_socket_path, perms).map_err(|e| {
            io::Error::other(format!("chmod 0660 {}: {e}", abs_socket_path.display()))
        })?;
        apply_wayland_group_gid(&abs_socket_path)?;
    }

    // New-client handler: SO_PEERCRED-gate every accepted stream
    // before handing it to the Display. The 0660 chmod above only
    // restricts to the halmasuit-greeter group; this is the peer
    // *identity* gate (greeter pre-auth / session post-auth) that
    // stops a hostile in-group uid from connecting to wayland-0 to
    // screenshot / inject. Mirrors the greetd listener's uid gate.
    loop_handle
        .insert_source(socket, |stream, (), state: &mut HalmasuitState| {
            let creds = match peer_credentials(&stream) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "peer_credentials failed; dropping wayland connection");
                    drop(stream);
                    return;
                }
            };
            let session_uid = state.session.as_ref().map(|s| s.uid);
            if !wayland_peer_authorized(creds.uid, state.greeter_uid, session_uid) {
                tracing::warn!(
                    peer_uid = creds.uid,
                    greeter_uid = state.greeter_uid,
                    ?session_uid,
                    "rejected wayland connection from unauthorised uid",
                );
                drop(stream);
                return;
            }
            let client_data = Arc::new(ClientState {
                compositor_state: CompositorClientState::default(),
                session_connection: state.session.as_ref().and_then(|s| s.admit(creds.uid)),
                pid: creds.pid,
            });
            match state.display_handle.insert_client(stream, client_data) {
                Ok(_client) => tracing::debug!("new wl_client accepted"),
                Err(e) => tracing::error!(error = %e, "insert_client failed"),
            }
        })
        .map_err(io::Error::other)?;

    // Signal source. Register BEFORE the first dispatch so a SIGTERM
    // racing startup is still caught.
    //
    // A stop signal has THREE distinct meanings, disambiguated by two
    // flags (`shutdown_armed`, then `shutting_down`):
    //   1. Boot pivot (fromInitrd, `shutdown_armed=false`): the
    //      `initrd-cleanup.service` kill spree SIGTERMs every initramfs
    //      unit as systemd-shutdown switches root. halmasuit MUST survive
    //      it (the whole point of the fromInitrd shape) — ignored here;
    //      `SurviveFinalKillSignal=yes` blocks the following SIGKILL.
    //   2. Real system shutdown (`shutdown_armed=true`, and
    //      `shutting_down=true` because logind's PrepareForShutdown — held
    //      by our delay inhibitor — already ran `graceful_shutdown`):
    //      keep painting the wallpaper plane through the
    //      rootfs→shutdownRamfs pivot until the kernel halts. NO clean
    //      exit — that would black the screen mid-shutdown (the flash this
    //      project deletes).
    //   3. Plain `systemctl stop halmasuit` / Ctrl-C (`shutdown_armed=
    //      true`, `shutting_down=false` — no PrepareForShutdown preceded
    //      it): the system is staying up. Exit cleanly (Task #21) →
    //      release DRM master → the kernel hands scanout to fbcon → the
    //      tty1 getty. A blink there is fine; stopping the display server
    //      is supposed to drop you to a console.
    //
    // `state.shutdown_armed` distinguishes them: false during the boot
    // pivot window (flipped true at `Phase::Deprivileged`, past the
    // boot-spree kill window — see the field doc), true thereafter. In
    // rootfs-only (`services.halmasuit.enable=true`) mode the flag
    // starts true at construction — no boot pivot to survive.
    //
    // The cooperative VT-switch signals (relsig/acqsig) are NOT here —
    // they are realtime signals on a dedicated signalfd registered
    // below (calloop's `Signals` is standard-signal-only).
    let signals = Signals::new(&[
        Signal::SIGTERM,
        Signal::SIGINT,
        Signal::SIGCHLD,
        Signal::SIGHUP,
    ])?;
    loop_handle
        .insert_source(signals, move |event, (), state: &mut HalmasuitState| {
            let sig = event.signal();
            match sig {
                Signal::SIGCHLD => reap_zombie_children(state),
                // R-honest.7 probe + fix: halmasuit TIOCSCTTYs the VT it
                // switches to, so it becomes subject to controlling-tty
                // job-control signals. A getty grabbing that VT (vhangup)
                // or the switch itself can deliver SIGHUP; the default
                // disposition terminates the long-lived display server.
                // Ignore it — halmasuit's lifetime is graphical.target →
                // shutdown, not tied to any one VT's hangup.
                Signal::SIGHUP => {
                    tracing::warn!("VT_SIGHUP_received (ignored)");
                }
                // Boot pivot (fromInitrd): ignore stop signals — the
                // initramfs kill spree must NOT take us down. Survival
                // is the whole point; `SurviveFinalKillSignal=yes`
                // blocks the following SIGKILL.
                Signal::SIGTERM | Signal::SIGINT if !state.shutdown_armed => {
                    tracing::info!(
                        "stop signal ignored (shutdown_armed=false, boot pivot in flight)"
                    );
                }
                // Task #21: a stop signal with NO preceding
                // PrepareForShutdown (`shutting_down` still false) is a
                // plain `systemctl stop halmasuit` / Ctrl-C — the
                // system is staying up. Exit cleanly: the main loop
                // breaks on `should_exit`, drops DrmBackend → releases
                // DRM master → the kernel hands scanout back to fbcon,
                // which repaints the tty1 getty. A blink in that
                // handoff is fine (this is a deliberate stop, not an
                // automatic transition). We must NOT do this during a
                // real shutdown — but there PrepareForShutdown has
                // already latched `shutting_down` (the delay inhibitor
                // guarantees that ordering), so such a SIGTERM falls
                // through to graceful_shutdown below instead.
                Signal::SIGTERM | Signal::SIGINT if !state.shutting_down => {
                    let reason = if sig == Signal::SIGTERM {
                        ShutdownReason::SignalTerm
                    } else {
                        ShutdownReason::SignalInt
                    };
                    tracing::info!(
                        ?reason,
                        "plain stop (no PrepareForShutdown): exiting cleanly; \
                             DRM master released to the console on loop exit"
                    );
                    emit(&Event::Shutdown { reason });
                    state.should_exit = true;
                }
                // A stop signal that arrives while `shutting_down` is
                // already set: this is the real-shutdown SIGTERM that
                // follows PrepareForShutdown. graceful_shutdown bails
                // early (already shutting down) — we keep painting
                // until the kernel halts (no flash).
                _ => {
                    let reason = match sig {
                        Signal::SIGTERM => ShutdownReason::SignalTerm,
                        Signal::SIGINT => ShutdownReason::SignalInt,
                        _ => ShutdownReason::Internal,
                    };
                    graceful_shutdown(state, reason);
                }
            }
        })
        .map_err(io::Error::other)?;

    // Epic #71 R-honest.7: dedicated signalfd for the cooperative
    // VT-switch realtime signals (relsig/acqsig — SIGRTMIN+n, blocked
    // process-wide above). On relsig the compositor drops DRM master +
    // VT_RELDISP(release); on acqsig it reacquires master +
    // VT_RELDISP(ackacq). Both act on the retained `vt_fd`; no-op
    // (logged) if we hold no VT.
    let vt_signalfd = vt_switch::create_vt_signalfd()?;
    loop_handle
        .insert_source(
            Generic::new(vt_signalfd, Interest::READ, CalloopMode::Level),
            move |_readiness, fd, state: &mut HalmasuitState| {
                use std::os::fd::AsFd as _;
                for sig in vt_switch::read_vt_signals(fd.as_fd())? {
                    match sig {
                        vt_switch::VtSignal::Release => state.handle_vt_relsig(),
                        vt_switch::VtSignal::Acquire => state.handle_vt_acqsig(),
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(io::Error::other)?;

    emit_phase(Phase::Init);
    emit_phase(Phase::WaylandReady);

    // Wrap the Display as a calloop Generic source so client fd
    // activity (new requests on connected clients) wakes the event
    // loop. Without this, dispatch_clients only runs when something
    // else fires the loop, and connected clients hang. (smithay's
    // anvil example uses the same pattern.)
    loop_handle
        .insert_source(
            Generic::new(display, Interest::READ, CalloopMode::Level),
            dispatch_display,
        )
        .map_err(io::Error::other)?;

    // R5 fallback: PopupManager cleanup runs from the DRM VBlank
    // handler at ~60Hz on the production path. The SKIP/no-DRM test
    // bypass has no VBlank source, so without this timer popups
    // would accumulate across the compositor's lifetime if a client
    // creates+disconnects without destroying them. The timer is
    // always-armed (production AND SKIP); on production the VBlank
    // path still does the dominant per-frame cleanup, this timer is
    // a coarse safety net. 1 s cadence is well below any visible-
    // popup lifetime; cleanup() over an empty tree is O(1).
    loop_handle
        .insert_source(
            Timer::from_duration(Duration::from_secs(1)),
            |_deadline, (), state: &mut HalmasuitState| {
                state.popups.cleanup();
                TimeoutAction::ToDuration(Duration::from_secs(1))
            },
        )
        .map_err(|e| io::Error::other(format!("insert popup-cleanup timer: {e}")))?;

    // Epic #47 R2.2 liveness timer.
    //
    // systemd-shutdown's `SurviveFinalKillSignal=yes` semantics
    // SUPPRESS the SIGTERM that would otherwise trigger
    // `graceful_shutdown` — protected units never see it. Without
    // that signal halmasuit can't infer "shutdown is happening" and
    // can't switch into a faster liveness cadence, so we keep one
    // always-running calloop timer that writes
    // `halmasuit-shutdown-liveness pid=N` to stdout (routed to
    // /dev/kmsg by `StandardOutput=kmsg`). The kmsg writes survive
    // the rootfs→shutdownRamfs pivot because /dev/kmsg is a kernel-
    // owned character device that doesn't go away with the rootfs
    // unmount.
    //
    // The cadence is gated on the `HALMASUIT_LIVENESS_INTERVAL_MS`
    // environment variable: unset (the production default), the
    // timer is not registered at all and there is no kmsg noise.
    // The VM pivot-survival test sets it to a small value (25 ms,
    // well below the ~50 ms window between post-pivot pivot-marker
    // and kernel power-off) so it can reliably observe at least one
    // liveness line post-pivot.
    if let Ok(interval_ms_str) = std::env::var("HALMASUIT_LIVENESS_INTERVAL_MS")
        && let Ok(interval_ms) = interval_ms_str.parse::<u64>()
        && interval_ms > 0
    {
        let interval = Duration::from_millis(interval_ms);
        let pid = std::process::id();
        loop_handle
            .insert_source(
                Timer::from_duration(interval),
                move |_deadline, (), state: &mut HalmasuitState| {
                    // `frames=N` is the always-on render counter from
                    // DrmBackend. Asserting this is INCREASING across
                    // post-pivot liveness lines proves the render loop
                    // is actually advancing — not just that the calloop
                    // liveness timer is firing. (See visual-shutdown-
                    // pivot-survival.nix's frame-progression assertion.)
                    let frames = state
                        .drm_backend
                        .as_ref()
                        .map_or(0, drm::DrmBackend::frame_counter);
                    let flips = state.drm_backend.as_ref().map_or(0, drm::DrmBackend::shutdown_flips);
                    write_kmsg(&format!(
                        "halmasuit-shutdown-liveness pid={pid} frames={frames} shutdown_flips={flips}"
                    ));
                    TimeoutAction::ToDuration(interval)
                },
            )
            .map_err(|e| io::Error::other(format!("insert liveness timer: {e}")))?;
    }

    // Reactive wallpaper: forward lifecycle events to the wallpaper's
    // EventTime/EventValue uniforms. Registered here so it is live as
    // early as possible (earlier lifecycle events are not replayed).
    spawn_wallpaper_event_consumer(&loop_handle);

    // Epic #71 R-honest.6: overlay-journal channel (registered before
    // state construction; the Sender is stashed on HalmasuitState).
    let journal_tx = setup_overlay_journal_channel(&loop_handle);

    // greetd socket setup. Production: NixOS module sets
    // HALMASUIT_GREETD_SOCKET to `/run/halmasuit/greetd.sock` and
    // HALMASUIT_GREETER_UID to the greeter system user's uid.
    // Defaults are test-friendly: socket lives in XDG_RUNTIME_DIR,
    // greeter is the running user.
    //
    // Skipped in the initramfs path — greetd has no role pre-rootfs
    // (no `/etc/passwd`, no PAM stack, no broker yet). The values
    // returned by `setup_greetd_listener` (the listener token,
    // greeter uid, PAM service name) feed `HalmasuitState` fields
    // that are reachable only from greetd-connection callbacks, so
    // populating sentinel placeholders is sound when the listener
    // isn't registered.
    let (greetd_listener_token, greeter_uid, pam_service) = if in_initramfs {
        (None, 0_u32, String::new())
    } else {
        let (token, uid, svc) = setup_greetd_listener(&loop_handle)?;
        (Some(token), uid, svc)
    };

    // Ask the broker to spawn the configured greeter (Epic #47 R1).
    // The broker is the policy authority — it reads
    // HALMASUIT_GREETER_COMMAND/UID/etc. from its own env, forks-
    // then-drops a child to the greeter uid, returns the pidfd via
    // SCM_RIGHTS. Greeter failure logs but doesn't abort halmasuit:
    // operators may run halmasuit without a greeter during dev.
    //
    // Skipped in the initramfs path: the greeter is the rootfs
    // login UI; an analogous "halmasuit-luks" prompt for the
    // initramfs path lands as its own task. (The post-pivot
    // `run_post_pivot_setup` does the broker-spawn for fromInitrd.)
    let greeter = if in_initramfs {
        None
    } else {
        match broker_spawn_greeter() {
            Ok(handle) => {
                tracing::info!(greeter_pid = handle.pid, "greeter spawned via broker");
                emit(&Event::GreeterSpawned { pid: handle.pid });
                emit(&Event::ForegroundChanged {
                    to: halmasuit_introspect::Foreground::Greeter,
                });
                Some(handle)
                // Epic #35 R1: the gate is initialized in State::new
                // and is armed for the initial-spawn epoch right here
                // via greeter_swap.greeter_spawned() on the assembled
                // state (see line ~5210 — post-state-construction).
            }
            Err(e) => {
                tracing::error!(error = %e, "broker_spawn_greeter failed");
                None
            }
        }
    };

    // Cache output-mode-derived constants once from the PRIMARY output
    // (outputs[0]); the modes are stable across the compositor's
    // lifetime in v1 (no hot-plug), so input and VBlank hot paths read
    // these cached values rather than re-locking `current_mode()` per
    // event/frame.
    let primary_output = &outputs[0];
    let output_size = primary_output
        .current_mode()
        .map_or((1280_i32, 800_i32), |m| (m.size.w, m.size.h));
    let refresh_period = std::time::Duration::from_nanos(
        1_000_000_000_000_u64
            / u64::try_from(
                primary_output
                    .current_mode()
                    .map_or(60_000, |m| m.refresh)
                    .max(1),
            )
            .expect("refresh clamped to >=1"),
    );

    // Epic #71 R-honest.7 (home-VT model): open our home VT and become
    // its VT_PROCESS controller while still root (mirrors the DRM
    // master open). No home VT configured → cooperative VT switching is
    // disabled. Failure is non-fatal: the compositor still comes up; the
    // chord just no-ops.
    let home_vt_fd = home_vt_from_env().and_then(|vt| match open_home_vt(vt) {
        Ok(fd) => {
            tracing::info!(
                home_vt = vt,
                "home VT opened; halmasuit is its VT_PROCESS controller"
            );
            Some(fd)
        }
        Err(e) => {
            tracing::warn!(
                home_vt = vt,
                error = %e,
                "home VT setup failed; cooperative VT switching disabled"
            );
            None
        }
    });

    let mut state = HalmasuitState {
        display_handle,
        compositor_state,
        xdg_shell_state,
        seat_state,
        seat,
        _output_manager_state: output_manager_state,
        outputs,
        shm_state,
        layer_shell_state,
        dmabuf_state,
        _dmabuf_global: dmabuf_global,
        _presentation_state: presentation_state,
        presentation_seq: 0,
        cursor_status: CursorImageStatus::default_named(),
        frame_pending: false,
        output_size,
        refresh_period,
        _viewporter_state: viewporter_state,
        _fractional_scale_state: fractional_scale_state,
        _single_pixel_buffer_state: single_pixel_buffer_state,
        _pointer_gestures_state: pointer_gestures_state,
        _tablet_manager_state: tablet_manager_state,
        _xdg_decoration_state: xdg_decoration_state,
        xdg_activation_state,
        _idle_inhibit_state: idle_inhibit_state,
        keyboard_shortcuts_inhibit_state,
        xdg_foreign_state,
        _xdg_dialog_state: xdg_dialog_state,
        _xdg_toplevel_icon_manager: xdg_toplevel_icon_manager,
        data_device_state,
        primary_selection_state,
        _text_input_manager_state: text_input_manager_state,
        _cursor_shape_state: cursor_shape_state,
        seen_layer_roles: std::collections::HashSet::new(),
        foreground_toplevel: None,
        popups: PopupManager::default(),
        foreground: halmasuit_introspect::Foreground::Greeter,
        libinput,
        loop_handle: loop_handle.clone(),
        connections: HashMap::new(),
        next_conn_id: 0,
        pam_service,
        broker_socket: broker_socket_path_from_env(),
        wayland_socket: abs_socket_path,
        greeter_uid,
        // Epic #47 R2.1: in rootfs-only mode no boot-pivot kill spree
        // exists, so SIGTERM should drive graceful shutdown from the
        // start. In fromInitrd mode the pivot-poll calloop source flips
        // this true on `Phase::RootfsReady` — before that, SIGTERM is
        // the boot kill spree and stays ignored.
        shutdown_armed: !in_initramfs,
        // Drives the LUKS-prompt windowing/emit path in `new_toplevel`.
        in_initramfs,
        // Epic #71 R3.1: overlay starts closed. Toggled by chord.
        intercepted_keys: std::collections::HashSet::new(),
        overlay: None,
        kernel_log,
        // Epic #71 R-honest.6: overlay journal cache + channel sender.
        overlay_journal: String::new(),
        journal_tx,
        // Epic #71 R-honest.7: our home VT fd (VT_PROCESS controller),
        // opened in the root window above; None if not configured.
        vt_fd: home_vt_fd,
        // Epic #71 R3.3: DBus state anchored at startup; the
        // background thread reads from this via Arc clone.
        dbus_state: dbus_compositor1::CompositorObservability::new(),
        shutting_down: false,
        should_exit: false,
        // The watcher acquires this on the rootfs bus after subscribing.
        shutdown_inhibitor: None,
        greetd_listener_token,
        drm_backend,
        _drm_token: drm_token,
        greeter,
        session: None,
        greeter_swap: swap_gate::GreeterSwapGate::new(),
        start_time: std::time::Instant::now(),
    };

    // Epic #35 R1: arm wallpaper→greeter gate key 1 if the initial
    // greeter was spawned successfully. The audit event
    // `ForegroundChanged{to: Greeter}` was emitted at the spawn site
    // above; this arms the parallel two-key gate that the renderer
    // will eventually use to decide visible foreground.
    if state.greeter.is_some() {
        let _ = state.greeter_swap.greeter_spawned();
    }

    // Epic #71 R-honest.1: share the Compositor1 observability frame
    // counter into the render backend so `GetFrameCounter` (DBus) and
    // the diagnostic overlay observe the LIVE render count — one Arc,
    // no second copy. Done here (after state construction, before the
    // initial render below) so the backend's own bootstrap counter is
    // never incremented.
    if let Some(backend) = state.drm_backend.as_mut() {
        backend.set_frame_counter(state.dbus_state.frame_counter.clone());
        // Center the foreground toplevel (LUKS prompt) over the
        // wallpaper in the initramfs; fullscreen it in the rootfs.
        backend.set_in_initramfs(state.in_initramfs);
        // frame_audit only: start the lossless frame recorder before the
        // initial render, so frame 0 is recorded.
        #[cfg(feature = "frame_audit")]
        backend.set_recorder(recorder::Recorder::from_env());
    }

    // The wallpaper plane is composited from frame 0 (epic G1/R3/R6):
    // emit the `Wallpaper` first-frame anchor BEFORE the initial
    // render so `assert_no_flash_stream` counts frame 0's audit as
    // post-wallpaper (it must already be wallpaper-covered — there is
    // no pre-client solid phase). The `seen_layer_roles` guard makes
    // this the single `ClientFirstFrame{Wallpaper}` for the episode;
    // a later real wallpaper-layer client cannot emit a second one
    // (the no-flash invariant requires exactly one). Skipped when no
    // wallpaper is configured (non-visual integration tests).
    if wallpaper_configured
        && state
            .seen_layer_roles
            .insert(halmasuit_introspect::LayerRole::Wallpaper)
    {
        emit(&Event::ClientFirstFrame {
            role: halmasuit_introspect::LayerRole::Wallpaper,
        });
    }

    // Kick off the render loop with one initial frame. The page-flip
    // for this frame triggers the next vblank, which our DRM event
    // handler observes (`frame_submitted`) — that's the keepalive for
    // the render loop. Subsequent damage events (wl_client commits)
    // queue additional frames over the wallpaper plane.
    //
    // `Phase::ScanoutActive` fires here, on the first successful
    // `queue_frame` — "first pixel via GLES" per the epic's IMMUTABLE
    // Requirement #5 semantics. The SKIP-path state (no `drm_backend`)
    // emits neither event.
    if let Some(backend) = state.drm_backend.as_mut() {
        let queued = backend.render_one_frame(HALMASUIT_BRAND_CLEAR)?;
        if queued {
            emit_phase(Phase::ScanoutActive);
        } else {
            tracing::warn!(
                "initial render_frame produced no damage; ScanoutActive deferred until next vblank"
            );
        }
    }

    // Wallpaper-engine KEEPALIVE tick: a calloop timer at 100 ms.
    //
    // Animation rendering is NOT driven from here — Epic #53 moved that
    // to the per-vblank render loop (the VBlank handler re-renders the
    // just-flipped output via `render_output` when the wallpaper wants
    // continuous render), so animated shader/video wallpapers advance at
    // the DISPLAY REFRESH (vsync), not a fixed 10 fps cap. This timer
    // keeps only the duties that genuinely CANNOT ride vblanks, plus a
    // render backstop:
    // (1) call the active backend's
    //     [`WallpaperBackend::poll_pending`] — `VideoBackend` drains
    //     the decoder's IPC socket independently of the render path;
    //     other backends no-op. MUST be timer-driven: a dead decoder
    //     produces no frames → no flip → no vblank, so vblank-gating
    //     this would never observe the death.
    // (2) check whether the active backend has requested a fallback
    //     swap (relay-dead after the restart budget exhausted) and
    //     execute it — load-bearing for VM-test Gate 6 / Epic #12 Req
    //     10. Same reason: no vblanks in the relay-dead state.
    // (3) RENDER BACKSTOP: render only when a fallback just swapped
    //     (new content must reach the screen) OR the per-vblank loop
    //     has STALLED (continuous backend, no vblank within 2 ticks —
    //     relay-dead, or a no-damage gap). When the vblank loop is
    //     healthy this renders nothing → no double-render. This is also
    //     what keeps shader/video frames advancing through shutdown if
    //     the vblank chain ever hits a no-damage gap (Epic #61 R3.1).
    //
    // For image/no-wallpaper configurations the timer is not registered
    // at all (gated on `wallpaper_needs_tick`, mirroring
    // `wants_continuous_render` at config-time), so a static-wallpaper
    // compositor still reaches deep idle.
    //
    // 100 ms is the keepalive cadence: fast enough to bound
    // crash-recovery / fallback latency and to detect a vblank-loop
    // stall promptly, slow enough to stay near-idle. It does NOT set the
    // animation rate any more. Wraps forever via `ToDuration(period)`.
    if wallpaper_needs_tick {
        let wallpaper_tick = calloop::timer::Timer::immediate();
        // Epic #42 R3 diagnostic: tick counter + timer-start instant for
        // the 100-tick heartbeat. Wraps in u64; production won't reach the
        // wrap point this side of decades of continuous uptime.
        let mut tick_count: u64 = 0;
        let timer_start = std::time::Instant::now();
        loop_handle
            .insert_source(
                wallpaper_tick,
                move |_deadline, &mut (), state: &mut HalmasuitState| {
                    tick_count = tick_count.wrapping_add(1);
                    // `DrmBackend::tick_wallpaper` returns a
                    // [`WallpaperTickAction`] encoding both the fallback-
                    // swap state-machine step AND whether the backend
                    // wants a per-tick render. Match on it and render if
                    // the action is non-Idle (Render{Continuous,AndSwapped}).
                    // Static backends (image) return `Idle` — the kernel
                    // keeps scanning out the last-flipped framebuffer
                    // and we don't waste GLES draw calls. Animated
                    // backends (shader, video) return `RenderContinuous`
                    // every tick — shader's `iTime` advances + video's
                    // decoder frames reach the screen until kernel halt.
                    let action = state.drm_backend.as_mut().map(|backend| {
                        let action = backend.tick_wallpaper();
                        // Epic #53: the per-vblank render loop (VBlank
                        // handler → render_output) is now the normal
                        // driver for continuous wallpapers. This keepalive
                        // timer renders ONLY as a backstop: when a
                        // fallback just swapped (RenderAndSwapped — the new
                        // content must reach the screen) OR when the vblank
                        // loop has STALLED (RenderContinuous but no vblank
                        // within 2 keepalive ticks — relay-dead, or a
                        // no-damage gap incl. through shutdown). When the
                        // vblank loop is healthy this renders NOTHING → no
                        // double-render. (tick_wallpaper itself still runs
                        // every tick for poll_pending + the fallback-swap
                        // state machine — those can't ride vblanks.)
                        let should_render = match action {
                            drm::WallpaperTickAction::RenderAndSwapped => true,
                            drm::WallpaperTickAction::RenderContinuous => {
                                backend.vblank_stale(Duration::from_millis(200))
                            }
                            drm::WallpaperTickAction::Idle => false,
                        };
                        if should_render
                            && let Err(e) = backend.render_one_frame(HALMASUIT_BRAND_CLEAR)
                        {
                            tracing::warn!(
                                error = %e,
                                ?action,
                                "wallpaper-tick backstop render failed",
                            );
                        }
                        action
                    });
                    // Epic #42 R3 (gen-406 tightening): every ~1s emit a
                    // heartbeat showing elapsed wall time and the tick's
                    // render action. Previously every 100 ticks (~10s)
                    // which missed the diagnostic window when the user
                    // rebooted at +12s. 10 ticks → one heartbeat per
                    // wall-clock second, bounded volume.
                    if tick_count.is_multiple_of(10) {
                        tracing::info!(
                            target: "halmasuit::wallpaper::tick",
                            tick_count = tick_count,
                            elapsed_secs = timer_start.elapsed().as_secs_f32(),
                            ?action,
                            "wallpaper-tick heartbeat",
                        );
                    }
                    calloop::timer::TimeoutAction::ToDuration(Duration::from_millis(100))
                },
            )
            .map_err(|e| io::Error::other(format!("insert wallpaper tick timer: {e}")))?;
    }

    // Epic #71 R-honest.8: systemd watchdog ping, driven by the calloop
    // loop at WatchdogSec/2. Loop-driven on purpose — if the event loop
    // hangs, the pings stop, systemd SIGKILLs us, the kernel's reset_vc
    // reverts our home VT to VT_AUTO (VT switching recovers), and
    // Restart=on-failure brings us back. Disabled (no timer) when the
    // unit sets no WatchdogSec. The ping keeps firing through the
    // post-SIGTERM wallpaper-paint loop, so SurviveFinalKillSignal's
    // survival window is unaffected (we're alive + painting → we ping).
    if let Some(interval) = watchdog_interval() {
        let watchdog_tick = calloop::timer::Timer::immediate();
        loop_handle
            .insert_source(
                watchdog_tick,
                move |_deadline, &mut (), _state: &mut HalmasuitState| {
                    notify_systemd_watchdog();
                    calloop::timer::TimeoutAction::ToDuration(interval)
                },
            )
            .map_err(|e| io::Error::other(format!("insert watchdog tick timer: {e}")))?;
    }

    // Privilege drop. The DRM master FD and both Unix sockets are
    // acquired above while we still have euid==0; everything from
    // here onwards runs as the configured compositor system user with
    // no capability the bounding set could grant. The compositor execs
    // no setuid helper after this drop — it relays auth to the
    // privileged halmasuit-session broker (Epic R3/R15).
    //
    // Fail-closed when running as root with no compositor uid
    // configured: a deploy that forgot to set HALMASUIT_COMPOSITOR_UID
    // would otherwise run the entire compositor as root for its
    // lifetime, silently inverting the architecture's whole point.
    // Ad-hoc dev launches (non-root euid) keep the warn-and-continue
    // shape so they can run without the env at all.
    //
    // In the initramfs path the drop is deferred: halmasuit-luks (a
    // follow-up Phase B task) writes to `/run/systemd/ask-password/`,
    // which is root-only; the compositor user doesn't yet exist in
    // `/etc/passwd` (we're pre-pivot — there is no rootfs `/etc`).
    // The post-pivot drop wiring is the task that lands alongside
    // halmasuit-luks.
    if in_initramfs {
        tracing::info!(
            "in_initramfs: skipping privilege drop. Post-pivot drop is wired by a follow-up Phase B task."
        );
    } else {
        match compositor_uid_from_env()? {
            Some(uid) => {
                drop_privileges(uid)?;
                emit_phase(Phase::Deprivileged);
            }
            None if nix::unistd::geteuid().is_root() => {
                return Err(io::Error::other(
                    "refusing to run as root without HALMASUIT_COMPOSITOR_UID; \
                     set services.halmasuit.compositorUid in production",
                ));
            }
            None => {
                tracing::warn!(
                    "HALMASUIT_COMPOSITOR_UID unset; staying as current user. \
                     This is expected in dev launches; production deployments \
                     set it via services.halmasuit.compositorUid."
                );
            }
        }
        spawn_bus_servers(&state);
        spawn_prepare_for_shutdown_watcher(&loop_handle);
    }

    // Phase B (boot-from-initrd) pivot-poll. Calloop timer that
    // checks `/etc/initrd-release` every second; when it disappears,
    // `initrd-switch-root.service` has completed the pivot.
    // halmasuit emits `Phase::RootfsReady`, then a follow-up tick
    // (PivotPhase::AwaitingPostPivot) performs the post-pivot
    // sequence: bind the greetd listener, spawn the greeter, drop
    // privileges to the compositor uid. The ordering is identical to
    // the rootfs-only deployment: bind+spawn while root, then drop.
    //
    // `PostPivotInProgress` is the "next tick will run the post-pivot
    // setup" marker; carries an extra 1s delay after `RootfsReady`
    // for halmasuit-luks to wrap up any in-flight prompt and exit.
    //
    // Identical underlying mechanism to drm-master-probe Phase 1,
    // which validated that the same process can span the
    // initramfs→rootfs boundary unmodified. Same PID, same DRM
    // master fd, same Wayland socket — only the filesystem view
    // flipped underneath us.
    //
    // Inserted only when we started in initramfs; the rootfs-only
    // deployment never registers it.
    if in_initramfs {
        // Phase B state machine. Each tick advances at most ONE
        // non-blocking step, then re-arms the timer at an
        // appropriate cadence. Honors the CLAUDE.md hard rule "the
        // compositor never blocks the render/calloop thread on
        // broker IPC" — every prior synchronous send/recv is now
        // driven from the timer callback. The cumulative window
        // (BROKER_CONNECT_DEADLINE connect + 5s recv) runs while DRM
        // page-flip events, wallpaper-tick callbacks, and
        // any other calloop source service NORMALLY during the
        // migration. The longest single tick is one connect attempt
        // + one send (both non-blocking on Unix-domain abstract
        // sockets) — fits comfortably under the 16ms dispatch tick.
        enum PivotPhase {
            /// Polling `/etc/initrd-release` for the pivot itself.
            /// Cadence: 1s. Transitions to `Connecting` on disappear.
            Awaiting,
            /// Pivot happened; attempting to reach the broker.
            /// Cadence: exponential backoff 20ms → 200ms cap, up to
            /// `BROKER_CONNECT_DEADLINE`, warning every
            /// `BROKER_CONNECT_WARN_EVERY` while it waits.
            Connecting {
                deadline: Instant,
                next_delay: Duration,
                next_warn: Instant,
            },
            /// Broker reached; `RequestRootFd` sent; waiting for the
            /// SCM_RIGHTS reply. Cadence: 50ms, 5s deadline.
            AwaitingReply {
                chan: crate::broker_session::SeqpacketChannel,
                deadline: Instant,
            },
            /// Chroot complete; ready to bind greetd, spawn greeter,
            /// drop. One-shot then Drop.
            Setup,
        }
        let mut phase = PivotPhase::Awaiting;
        loop_handle
            .insert_source(
                Timer::from_duration(Duration::from_secs(1)),
                move |_deadline, (), state: &mut HalmasuitState| match phase {
                    PivotPhase::Awaiting => {
                        if context::is_initramfs() {
                            TimeoutAction::ToDuration(Duration::from_secs(1))
                        } else {
                            emit_phase(Phase::RootfsReady);
                            // Task #21: do NOT arm shutdown handling here.
                            // The boot-pivot kill-spree SIGTERM is SENT
                            // during switch_root (while we are still in
                            // the initramfs, shutdown_armed=false) but our
                            // calloop can PROCESS it right after this
                            // point — arming at RootfsReady would misread
                            // that spree SIGTERM as a post-boot stop and
                            // (with the Task #21 clean-exit path) kill the
                            // survival. Arming is deferred to
                            // `Phase::Deprivileged` in
                            // `run_post_pivot_setup`, reached only after
                            // the spree window has closed.
                            //
                            // The pivot is done — we're in the rootfs.
                            // Clear the initramfs flag so the session
                            // toplevel (niri) is fullscreened, not
                            // centered like the initramfs LUKS prompt.
                            state.in_initramfs = false;
                            if let Some(backend) = state.drm_backend.as_mut() {
                                backend.set_in_initramfs(false);
                            }
                            let now = Instant::now();
                            phase = PivotPhase::Connecting {
                                deadline: now + BROKER_CONNECT_DEADLINE,
                                next_delay: Duration::from_millis(20),
                                next_warn: now + BROKER_CONNECT_WARN_EVERY,
                            };
                            // Re-arm immediately for the first
                            // connect attempt.
                            TimeoutAction::ToDuration(Duration::from_millis(20))
                        }
                    }
                    PivotPhase::Connecting {
                        deadline,
                        next_delay,
                        next_warn,
                    } => match try_connect_and_request_root_fd(&state.broker_socket) {
                        Ok(chan) => {
                            phase = PivotPhase::AwaitingReply {
                                chan,
                                deadline: Instant::now() + Duration::from_secs(5),
                            };
                            // Poll for the reply at a constant 50ms.
                            TimeoutAction::ToDuration(Duration::from_millis(50))
                        }
                        Err(e) => {
                            let now = Instant::now();
                            if now >= deadline {
                                tracing::error!(
                                    error = %e,
                                    socket = ?state.broker_socket,
                                    deadline = ?BROKER_CONNECT_DEADLINE,
                                    "post-pivot: broker connect timed out; skipping migration"
                                );
                                phase = PivotPhase::Setup;
                                // ToDuration(0): calloop schedules the
                                // timer for the NEXT dispatch tick — not
                                // a busy spin. Used at phase-transition
                                // boundaries so the next phase runs
                                // promptly without sleeping. There is no
                                // `TimeoutAction::Immediate` variant in
                                // calloop 0.14; this is the canonical
                                // "fire-next-tick" idiom for this loop.
                                TimeoutAction::ToDuration(Duration::from_millis(0))
                            } else {
                                // A slow rootfs boot (the broker's socket
                                // not bound yet) is worth seeing in the
                                // journal before it becomes the deadline.
                                let next_warn = if now >= next_warn {
                                    tracing::warn!(
                                        error = %e,
                                        socket = ?state.broker_socket,
                                        "post-pivot: broker not reachable yet; still waiting"
                                    );
                                    now + BROKER_CONNECT_WARN_EVERY
                                } else {
                                    next_warn
                                };
                                // Exponential backoff capped at 200ms.
                                let new_delay =
                                    std::cmp::min(next_delay * 2, Duration::from_millis(200));
                                phase = PivotPhase::Connecting {
                                    deadline,
                                    next_delay: new_delay,
                                    next_warn,
                                };
                                TimeoutAction::ToDuration(next_delay)
                            }
                        }
                    },
                    PivotPhase::AwaitingReply { ref chan, deadline } => {
                        match try_recv_root_fd(chan) {
                            Ok(Some(root_fd)) => {
                                if let Err(e) = apply_chroot_to_root_fd(&root_fd) {
                                    tracing::error!(
                                        error = %e,
                                        "post-pivot: chroot failed; skipping migration"
                                    );
                                } else {
                                    tracing::info!(
                                        "post-pivot: chrooted into broker's root (rootfs view)"
                                    );
                                }
                                phase = PivotPhase::Setup;
                                TimeoutAction::ToDuration(Duration::from_millis(0))
                            }
                            Ok(None) => {
                                if Instant::now() >= deadline {
                                    tracing::error!(
                                        "post-pivot: broker root-fd reply timed out (5s); \
                                         skipping migration"
                                    );
                                    phase = PivotPhase::Setup;
                                    TimeoutAction::ToDuration(Duration::from_millis(0))
                                } else {
                                    TimeoutAction::ToDuration(Duration::from_millis(50))
                                }
                            }
                            Err(e) => {
                                tracing::error!(
                                    error = %e,
                                    "post-pivot: broker root-fd migration failed"
                                );
                                phase = PivotPhase::Setup;
                                TimeoutAction::ToDuration(Duration::from_millis(0))
                            }
                        }
                    }
                    PivotPhase::Setup => {
                        if let Err(e) = run_post_pivot_setup(state) {
                            tracing::error!(
                                error = %e,
                                "post-pivot setup failed; halmasuit will stay in pre-greeter state"
                            );
                        }
                        TimeoutAction::Drop
                    }
                },
            )
            .map_err(|e| io::Error::other(format!("insert pivot-poll timer: {e}")))?;
    }

    // Main loop: wait briefly for any source to fire, then flush any
    // pending outgoing events to clients. flush_clients lives on the
    // DisplayHandle (cloned earlier) since Display itself is now owned
    // by the calloop source above.
    // Consecutive failed-iteration counter for the R5 degrade-in-place
    // log rate-limiter; reset on the first clean iteration.
    //
    // Epic #47 R2.2: there is no clean-exit termination. halmasuit
    // paints from initramfs handoff through kernel halt; the SIGTERM/
    // SIGINT path runs `graceful_shutdown` (greeter killed, wallpaper-
    // only recomposite, Event::Shutdown emitted) but the loop keeps
    // dispatching so the wallpaper plane survives systemd-shutdown's
    // rootfs→shutdownRamfs pivot. External SIGKILL or kernel halt is
    // what stops the process.
    let mut consecutive_errors = 0u32;
    // Plain-stop graceful-exit window. `None` until a stop signal
    // latches `should_exit`; then we ask the session client to close and
    // pump the loop until it disconnects or `GRACEFUL_SESSION_CLOSE_GRACE`
    // elapses.
    let mut closing: Option<(ClientId, Instant)> = None;
    loop {
        run_loop_iteration(&mut consecutive_errors, || {
            event_loop
                .dispatch(Some(Duration::from_millis(16)), &mut state)
                .map_err(io::Error::other)?;
            if state.overlay == Some(Overlay::Kernel) {
                state.refresh_kernel_log(false);
            }
            // P1: drain coalesced commit-driven repaints. Many
            // wl_surface.commits in one dispatch cycle (root +
            // subsurfaces + popups) become a single repaint here.
            if state.frame_pending {
                state.frame_pending = false;
                state.repaint();
            }
            state
                .display_handle
                .flush_clients()
                .map_err(io::Error::other)?;
            Ok(())
        });
        // Task #21: a plain `systemctl stop` / Ctrl-C (a stop signal with
        // no preceding PrepareForShutdown) asked us to exit cleanly. A
        // real shutdown NEVER sets this — it stays in the paint-until-halt
        // path so the wallpaper survives the rootfs→shutdownRamfs pivot.
        //
        // Before dropping the Wayland socket, ask the session client (the
        // nested session compositor) to close via `xdg_toplevel.close`
        // and keep dispatching so it can disconnect gracefully. Yanking
        // the socket from under a nested compositor instead strands it in
        // an EPIPE write-loop that floods the journal/serial console and
        // can starve our own clean exit past systemd's stop timeout.
        if state.should_exit {
            if let Some((client, deadline)) = &closing {
                if state
                    .display_handle
                    .backend_handle()
                    .get_client_data(client.clone())
                    .is_err()
                {
                    tracing::info!("session Wayland client disconnected after close");
                    break;
                }
                if Instant::now() >= *deadline {
                    tracing::warn!("session Wayland client still connected at close deadline");
                    break;
                }
            } else if let Some(client) = state.begin_graceful_session_close() {
                closing = Some((client, Instant::now() + GRACEFUL_SESSION_CLOSE_GRACE));
            } else {
                break;
            }
        }
    }

    // Clean exit (plain stop). Drop the event loop FIRST — its DRM vblank
    // notifier holds a clone of the device fd — then the state, whose
    // DrmBackend holds the rest (compositors, GBM, renderer). Once every
    // clone of the DRM fd is closed, the kernel drops our master and hands
    // scanout back to fbcon, which repaints the tty1 getty. A blink in
    // that handoff is expected and fine: stopping the display server is
    // supposed to drop you to a console.
    tracing::info!("releasing DRM master to the console and exiting");
    drop(event_loop);
    drop(state);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::input::LibinputInterface as _;

    #[test]
    fn retries_ignore_the_previous_login_even_for_the_same_uid() {
        let login = |connection| ActiveSession {
            connection,
            uid: 1001,
            swap: swap_gate::SwapGate::new(),
            pending: None,
        };
        let mut slot = Some(login(1));
        let old_client = slot.as_ref().unwrap().admit(1001);
        ActiveSession::discard_pending(&mut slot, 1);
        assert!(slot.is_none());

        slot = Some(login(2));
        assert!(ActiveSession::take_for(&mut slot, 1).is_none());
        ActiveSession::discard_pending(&mut slot, 1);
        let current = slot.as_mut().unwrap();
        assert_eq!(current.admit(999), None);
        assert_ne!(old_client, current.admit(1001));
        assert_eq!(current.swap.session_opened(), swap_gate::SwapAction::None);
        ActiveSession::discard_pending(&mut slot, 2);
        assert_eq!(
            slot.unwrap().swap.session_first_frame(),
            swap_gate::SwapAction::Swap
        );
    }

    // R4 port: the SIGCHLD reaper must distinguish which child died.
    // Greeter exit pre-auth (session_uid still None) is the wedge
    // condition that previously vanished into a discarded waitpid
    // status.
    #[test]
    fn classify_greeter_death_pre_auth() {
        assert_eq!(
            classify_reaped_child(4242, Some(4242), None),
            ReapOutcome::GreeterDiedPreAuth
        );
    }

    #[test]
    fn classify_greeter_death_expected_post_auth() {
        assert_eq!(
            classify_reaped_child(4242, Some(4242), Some(1000)),
            ReapOutcome::GreeterDiedExpected
        );
    }

    #[test]
    fn classify_non_greeter_child_is_other() {
        assert_eq!(
            classify_reaped_child(99, Some(4242), None),
            ReapOutcome::Other
        );
        assert_eq!(
            classify_reaped_child(99, Some(4242), Some(1000)),
            ReapOutcome::Other
        );
    }

    #[test]
    fn classify_with_no_greeter_tracked_is_other() {
        assert_eq!(classify_reaped_child(4242, None, None), ReapOutcome::Other);
    }

    // R5 port: neither a dispatch Err nor a callback panic may escape
    // the loop iteration — escaping = process exit = systemd restart =
    // DRM re-acquire = the flash this project exists to delete.
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn run_loop_iteration_ok_runs_body_and_returns() {
        let ran = AtomicUsize::new(0);
        let mut streak = 0u32;
        run_loop_iteration(&mut streak, || {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(streak, 0, "a clean iteration keeps the error streak at 0");
    }

    #[test]
    fn run_loop_iteration_err_does_not_escape() {
        let ran = AtomicUsize::new(0);
        let mut streak = 0u32;
        run_loop_iteration(&mut streak, || {
            ran.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("dispatch blew up"))
        });
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(streak, 1, "an Err iteration increments the error streak");
    }

    #[test]
    fn run_loop_iteration_panic_does_not_escape() {
        let ran = AtomicUsize::new(0);
        let mut streak = 0u32;
        run_loop_iteration(&mut streak, || {
            ran.fetch_add(1, Ordering::SeqCst);
            panic!("calloop callback panicked");
        });
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(
            streak, 1,
            "a panicking iteration increments the error streak"
        );
    }

    #[test]
    fn run_loop_iteration_ok_resets_streak() {
        // A recovered iteration zeroes the streak so the next fault
        // burst logs from the start again (and emits a recovery line).
        let mut streak = 7u32;
        run_loop_iteration(&mut streak, || Ok(()));
        assert_eq!(streak, 0, "recovery resets the consecutive-error streak");
    }

    #[test]
    fn degraded_log_is_rate_limited_under_persistent_fault() {
        // The R5 degrade-in-place path must NOT log once per iteration
        // (a persistently-ready faulted fd spins with no per-iteration
        // delay — that produced the prior ~237k-lines/535s pattern).
        // Log the first few, then only on power-of-two boundaries, so
        // N failures cost O(log N) lines, not O(N).
        assert!(should_log_degraded(1));
        assert!(should_log_degraded(5));
        assert!(
            !should_log_degraded(6),
            "6 is suppressed (not <=5, not pow2)"
        );
        assert!(!should_log_degraded(7));
        assert!(should_log_degraded(8), "powers of two still log (boundary)");
        assert!(!should_log_degraded(1000));
        assert!(should_log_degraded(1024));
        // O(log N) bound: across 1..=1_000_000 failures, far fewer than
        // the prior incident's hundreds-of-lines-per-second.
        let logged = (1u32..=1_000_000)
            .filter(|&n| should_log_degraded(n))
            .count();
        assert!(
            logged < 30,
            "expected O(log N) logged lines over 1e6 failures, got {logged}"
        );
    }

    // R1 port: the Wayland accept path authorises a peer iff its
    // SO_PEERCRED uid is the greeter uid (pre-auth) or the recorded
    // session uid (post-auth). FVC only chmods the socket 0660 — group
    // restriction, not peer identity; this closes that gap.
    #[test]
    fn wayland_peer_greeter_accepted_pre_auth() {
        assert!(wayland_peer_authorized(1000, 1000, None));
    }

    #[test]
    fn wayland_peer_session_accepted_post_auth() {
        assert!(wayland_peer_authorized(1001, 1000, Some(1001)));
    }

    #[test]
    fn wayland_peer_greeter_still_accepted_post_auth() {
        assert!(wayland_peer_authorized(1000, 1000, Some(1001)));
    }

    #[test]
    fn wayland_peer_unrelated_uid_rejected_pre_and_post_auth() {
        assert!(!wayland_peer_authorized(1234, 1000, None));
        assert!(!wayland_peer_authorized(1234, 1000, Some(1001)));
    }

    #[test]
    fn wayland_peer_root_rejected() {
        assert!(!wayland_peer_authorized(0, 1000, Some(1001)));
        assert!(!wayland_peer_authorized(0, 1000, None));
    }

    #[test]
    fn input_gid_unset_yields_no_input_gid() {
        assert!(matches!(input_gid_from(None), Ok(None)));
    }

    #[test]
    fn input_gid_valid_value_yields_that_gid() {
        assert!(matches!(
            input_gid_from(Some(OsStr::new("990"))),
            Ok(Some(990))
        ));
    }

    #[test]
    fn input_gid_zero_is_refused() {
        assert!(input_gid_from(Some(OsStr::new("0"))).is_err());
    }

    #[test]
    fn input_gid_non_numeric_is_refused() {
        assert!(input_gid_from(Some(OsStr::new("input"))).is_err());
        assert!(input_gid_from(Some(OsStr::new(""))).is_err());
    }

    #[test]
    fn input_gid_non_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        assert!(input_gid_from(Some(OsStr::from_bytes(b"\xff990"))).is_err());
    }

    /// A fake `setfsgid` over one recorded fsgid: sets it, returns the
    /// previous value, and logs every call.
    fn fake_setfsgid(
        fsgid: &std::cell::RefCell<u32>,
        calls: &std::cell::RefCell<Vec<u32>>,
    ) -> impl Fn(nix::unistd::Gid) -> nix::unistd::Gid {
        move |gid| {
            calls.borrow_mut().push(gid.as_raw());
            nix::unistd::Gid::from_raw(fsgid.replace(gid.as_raw()))
        }
    }

    #[test]
    fn with_fsgid_holds_gid_during_call_and_restores_after_success() {
        let fsgid = std::cell::RefCell::new(999);
        let calls = std::cell::RefCell::new(Vec::new());
        let out = with_fsgid(
            nix::unistd::Gid::from_raw(174),
            fake_setfsgid(&fsgid, &calls),
            || *fsgid.borrow(),
        );
        assert_eq!(out, 174);
        assert_eq!(*fsgid.borrow(), 999);
        assert_eq!(*calls.borrow(), vec![174, 999]);
    }

    #[test]
    fn with_fsgid_restores_after_failure() {
        let fsgid = std::cell::RefCell::new(999);
        let calls = std::cell::RefCell::new(Vec::new());
        let out: Result<(), i32> = with_fsgid(
            nix::unistd::Gid::from_raw(174),
            fake_setfsgid(&fsgid, &calls),
            || Err(libc::EACCES),
        );
        assert_eq!(out, Err(libc::EACCES));
        assert_eq!(*fsgid.borrow(), 999);
        assert_eq!(*calls.borrow(), vec![174, 999]);
    }

    #[test]
    fn open_restricted_with_input_gid_opens_and_passes_errno() {
        let fsgid = nix::unistd::getegid().as_raw();
        let mut iface = DirectInputInterface {
            input_gid: Some(fsgid),
            held: Rc::new(RefCell::new(input_hotplug::HeldDevices::default())),
        };
        assert!(
            iface
                .open_restricted(Path::new("/dev/null"), libc::O_RDONLY)
                .is_ok()
        );
        let err = iface
            .open_restricted(
                Path::new("/nonexistent/halmasuit-input-node"),
                libc::O_RDONLY,
            )
            .unwrap_err();
        assert_eq!(err, libc::ENOENT);
    }

    #[test]
    fn open_restricted_without_input_gid_opens() {
        let mut iface = DirectInputInterface {
            input_gid: None,
            held: Rc::new(RefCell::new(input_hotplug::HeldDevices::default())),
        };
        assert!(
            iface
                .open_restricted(Path::new("/dev/null"), libc::O_RDONLY)
                .is_ok()
        );
    }
}
