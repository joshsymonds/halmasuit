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

#[cfg(feature = "backdrop")]
mod backdrop;
mod broker_relay;
mod broker_session;
mod console_font;
mod context;
mod cursor;
#[cfg(feature = "frame_audit")]
mod dbus;
mod dbus_compositor1;
mod desktop;
mod desktops;
mod diagnostic;
mod drm;
#[cfg(feature = "frame_audit")]
mod frame_audit;
mod greeter;
mod input_hotplug;
mod kernel_log;
mod layer_focus;
#[cfg(feature = "frame_audit")]
mod offscreen;
#[cfg(feature = "seat-lab")]
mod playback;
#[cfg(feature = "preview")]
mod preview;
#[cfg(feature = "frame_audit")]
mod recorder;
mod refresh;
mod session_endpoint;
mod session_env;
#[cfg(any(feature = "preview", feature = "backdrop"))]
mod studio_gl;
mod swap_gate;
mod switch_focus;
mod switching;
mod system_lock;
use halmasuit::task_caps;
mod wallpaper;
mod wallpaper_feed;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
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

use halmasuit::vt_switch::{self, home_vt_from_env};
use halmasuit_greetd::server::{Connection, Demand, SpawnRequest, bind_socket, peer_credentials};

use crate::broker_session::{BrokerEpisode, EpisodeOutcome, connect_broker};
use crate::session_endpoint::{SessionEndpoint, WaylandListener};
use halmasuit_introspect::{Event, Foreground, Phase, ShutdownReason, emit};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, InputEvent,
    KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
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
    /// Cursor image state — the latest `wl_pointer.set_cursor` from
    /// the focused client. R8b tracks this; R8b-render will
    /// composite the `Surface` variant as an overlay above the
    /// foreground tree at `PointerHandle::current_location()` minus
    /// the surface's hotspot. Today the field is set but not
    /// rendered — clients' `set_cursor` succeeds (no protocol error)
    /// but no visible cursor appears.
    cursor_status: CursorImageStatus,
    /// Fold scene changes within a dispatch into one invalidation.
    /// Each head then consumes it independently when ready for work.
    /// Swap, teardown and shutdown still render synchronously.
    frame_pending: bool,
    render_health: RenderHealth,
    /// Cached logical output rectangles for pointer and touch events.
    desktop: desktop::Desktop,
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
    /// The path-based libinput context survives switch-root so the LUKS
    /// prompt and greeter can use the same keyboard. None on the SKIP path
    /// or if the initramfs could not attach the backend.
    libinput: Option<DirectInput>,
    /// Before rootfs the bootstrap grants are the only way to recover
    /// input. Never register these with a fresh context without draining.
    suspended_input: Vec<OwnedFd>,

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
    /// Authorised greeter UID; connections from any other uid are
    /// dropped by `handle_listener_ready`.
    greeter_uid: u32,
    /// Ignore boot-pivot stop signals until rootfs seat setup completes
    /// and calloop has dispatched the other events in that batch.
    /// Rootfs-only launches accept stop signals from the start.
    shutdown_armed: bool,
    /// Pair intercepted presses with their releases even if focus or
    /// the modifier state changes while the key is down.
    intercepted_keys: std::collections::HashSet<smithay::backend::input::Keycode>,
    overlay: Option<Overlay>,
    kernel_log: Option<kernel_log::KernelLog>,
    /// The controlling VT and its saved kernel keyboard mode.
    vt: Option<vt_switch::VtController>,
    vt_released: bool,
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
    /// rootfs greeter/session, which is fullscreened). Set at launch
    /// and cleared once rootfs systemd publishes seat readiness.
    in_initramfs: bool,
    /// Held so the registered listener token survives for the lifetime
    /// of the compositor; calloop drops the source on shutdown.
    greetd_listener_token: Option<RegistrationToken>,

    /// The GLES + GBM + DrmCompositor stack. [`drm::setup_drm_direct`]
    /// builds it on the card fd that survived bootstrap's credential
    /// drop and exec, or a locally opened fd for a dev launch.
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

    /// The calloop source owns the greeter lease, including while the
    /// supervisor's PID announcement is pending. Retire it on the
    /// two-key swap or shutdown. Peer EOF clears it on natural exit.
    greeter: Option<greeter::GreeterHandle>,

    /// Owns the current login and determines which clients can take focus.
    session: SessionState,
    switching: switching::Switching,
    /// Epic #35 R1: two-key gate for the wallpaper→greeter visible
    /// swap, symmetric with the session gate (greeter→session). The renderer-
    /// visible foreground is `Wallpaper` until BOTH
    /// (`greeter_spawned`, `greeter_first_frame`) arrive. Reset to a
    /// fresh gate before each request so a first frame arriving
    /// before the supervisor reply still counts.
    greeter_swap: swap_gate::GreeterSwapGate,
    /// Compositor-monotonic baseline for `wl_callback.done(uint time)`.
    /// `start_time.elapsed()` is `CLOCK_MONOTONIC`-by-construction, so
    /// the timestamps we hand to `wl_surface.frame` callbacks satisfy
    /// the spec's monotonic-non-decreasing requirement (Wayland
    /// Appendix A). Truncated to u32 ms at the call site (~49.7-day
    /// wrap, per the protocol wire format).
    start_time: std::time::Instant,
}

/// Per-client metadata. smithay's `CompositorHandler` requires us to
/// store a `CompositorClientState` per client; we tuck it inside our
/// `ClientData` impl so it's automatically cleaned up on disconnect.
struct ClientState {
    compositor_state: CompositorClientState,
    /// SO_PEERCRED identity and boot context at accept. An initramfs
    /// connection expires at pivot even if the configured uid is unchanged.
    uid: u32,
    in_initramfs: bool,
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

impl ClientState {
    fn accepted(uid: u32, pid: u32, in_initramfs: bool, session: Option<&ActiveSession>) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            uid,
            pid,
            in_initramfs,
            session_connection: session.and_then(|s| s.admit(uid)),
        }
    }

    fn owns_foreground(
        &self,
        session: &SessionState,
        in_initramfs: bool,
        greeter_uid: u32,
    ) -> bool {
        match (session, self.session_connection) {
            (SessionState::Greeter | SessionState::Starting(_), None) => {
                self.in_initramfs == in_initramfs && self.uid == greeter_uid
            }
            (SessionState::Visible(active), Some(id)) => {
                !active.orphaned
                    && !self.in_initramfs
                    && !in_initramfs
                    && active.admit(self.uid) == Some(id)
            }
            _ => false,
        }
    }
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// A pending session may negotiate layers before its toplevel is ready.
/// Keep their destinations off the live output maps until the swap.
struct PendingLayer {
    output: smithay::output::WeakOutput,
    namespace: String,
}

impl HalmasuitState {
    // Only the wallpaper moves early. The greeter may still commit while
    // an authenticated session is starting. Do not reverse that turn.
    fn show_greeter_wallpaper(&mut self) {
        if !self.in_initramfs
            && matches!(self.session, SessionState::Greeter)
            && let Some(backend) = &mut self.drm_backend
        {
            backend.set_wallpaper_phase(wallpaper::Phase::Greeter);
        }
    }

    fn active_client(&self, client: &ClientState) -> bool {
        !self.shutting_down
            && client.owns_foreground(&self.session, self.in_initramfs, self.greeter_uid)
    }

    fn active_surface(&self, surface: &WlSurface) -> bool {
        surface.is_alive()
            && surface.client().is_some_and(|client| {
                client
                    .get_data::<ClientState>()
                    .is_some_and(|c| self.active_client(c))
            })
    }

    /// A pivot or session teardown can invalidate focus without a
    /// new surface commit. Button and axis events use cached focus.
    fn validate_input_focus(&mut self) {
        if self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .is_some_and(|s| !self.active_surface(&s))
        {
            self.set_keyboard_focus(None);
        } else if self
            .seat
            .get_pointer()
            .and_then(|pointer| pointer.current_focus())
            .is_some_and(|s| !self.active_surface(&s))
        {
            self.retarget_pointer(SERIAL_COUNTER.next_serial());
        }
    }

    /// Route one libinput event to the seat. Keyboard keys go to the
    /// keyboard-focused client; pointer events (motion, button, axis)
    /// go to the keyboard-focused client as well — halmasuit hosts
    /// one fullscreen surface at a time, so the surface under the
    /// pointer trivially equals the keyboard focus. Per-protocol
    /// `frame()` batching is emitted after each event group.
    fn dispatch_libinput(&mut self, event: InputEvent<LibinputInputBackend>) {
        // Before focus validation, held-state tracking, greeter activity
        // and every local chord, including shutdown shortcuts.
        if self.vt_released {
            return;
        }
        self.validate_input_focus();
        if !self.accept_scene_input(&event) {
            return;
        }
        if matches!(self.session, SessionState::Greeter)
            && let Some(backend) = &mut self.drm_backend
        {
            backend.greeter_activity();
        }
        match event {
            InputEvent::Keyboard { event } => self.on_keyboard_key(&event),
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
            InputEvent::TouchCancel { event: _ } => self.cancel_scene_touches(),
            _ => {
                // Tablet, switch — not in v1 scope. Future epics.
            }
        }
    }

    fn on_keyboard_key<E: KeyboardKeyEvent<LibinputInputBackend>>(&mut self, event: &E) {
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
                #[cfg(feature = "seat-lab")]
                if mods.ctrl
                    && mods.alt
                    && mods.shift
                    && !mods.logo
                    && let Some(action) = state.capture_shortcut(keysym)
                {
                    return FilterResult::Intercept(action);
                }
                if state.kernel_log.is_some()
                    && mods.ctrl
                    && mods.alt
                    && !mods.shift
                    && !mods.logo
                    && matches!(keysym, 0x6b | 0x4b)
                {
                    return FilterResult::Intercept(ChordAction::OverlayToggle(Overlay::Kernel));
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
                    if vt == 12 && state.switching.fast_users && !state.in_initramfs {
                        return FilterResult::Intercept(ChordAction::SwitchUser);
                    }
                    return FilterResult::Intercept(ChordAction::VtSwitch(vt));
                }
                if diagnostic::detect_overlay_chord(keysym, mods.ctrl, mods.alt, mods.shift) {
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
    SwitchUser,
    #[cfg(feature = "seat-lab")]
    Capture {
        microphone: bool,
    },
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
    #[cfg(feature = "seat-lab")]
    fn capture_shortcut(&self, keysym: u32) -> Option<ChordAction> {
        if self.shutting_down
            || self.should_exit
            || self.media_seat_away()
            || self.switching.lock.sleeping
            || !matches!(self.session, SessionState::Visible(_))
        {
            return None;
        }
        let microphone = match keysym {
            0x43 | 0x63 => false,
            0x4d | 0x6d => true,
            _ => return None,
        };
        let status = self.switching.playback.indicators()[usize::from(microphone)];
        (!status.is_empty()).then_some(ChordAction::Capture { microphone })
    }

    #[cfg(feature = "seat-lab")]
    fn update_capture_indicator(&mut self) {
        let status = self.capture_status();
        if let Some(backend) = &mut self.drm_backend {
            backend.set_capture_indicator(&status);
            self.frame_pending = true;
        }
        tracing::info!(%status, "capture indicator updated");
    }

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
            #[cfg(feature = "seat-lab")]
            ChordAction::Capture { microphone } => self.capture_chord(microphone),
            ChordAction::SwitchUser => {
                #[cfg(feature = "seat-lab")]
                self.retire_playback(true);
                self.park_login();
            }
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
            let text = diagnostic::overlay_text();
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
        } else {
            tracing::info!("OVERLAY_CLOSE: diagnostic overlay hidden");
        }
        self.frame_pending = true;
    }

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
    /// the calloop thread. No-op (logged) if we own no VT.
    fn trigger_vt_switch(&self, target_vt: u8) {
        use std::os::fd::AsFd as _;
        let Some(vt) = self.vt.as_ref() else {
            tracing::warn!(target_vt, "VT switch chord ignored: no VT controller");
            return;
        };
        match vt_switch::vt_activate(vt.as_fd(), target_vt) {
            Ok(()) => tracing::info!(
                target_vt,
                "VT_ACTIVATE requested; switching to tty{target_vt}"
            ),
            Err(e) => tracing::warn!(target_vt, error = %e, "VT_ACTIVATE failed"),
        }
    }

    fn check_vt_keyboard(&mut self, checkpoint: &str) {
        if !self.vt_released
            && let Some(vt) = &mut self.vt
            && let Err(error) = vt.mute(checkpoint)
        {
            tracing::warn!(%error, checkpoint, "could not secure home VT keyboard");
        }
    }

    /// Stop input and drop DRM master before letting the kernel switch.
    fn handle_vt_relsig(&mut self) {
        #[cfg(feature = "seat-lab")]
        if self.switching.fast_users && self.vt.is_some() && !self.in_initramfs {
            self.switching.playback.release_vt = true;
            self.leave_seat();
            // Finish asynchronously after the media providers close.
            return;
        }
        self.release_home_vt();
    }

    fn release_home_vt(&mut self) {
        use std::os::fd::AsFd as _;
        if self.vt.is_none() {
            tracing::warn!("VT relsig with no home VT fd; ignoring");
            return;
        }
        self.suspend_vt_input();
        if let Some(backend) = self.drm_backend.as_mut()
            && let Err(e) = backend.pause()
        {
            tracing::warn!(error = %e, "DRM pause on VT relsig failed");
        }
        let vt = self.vt.as_mut().expect("checked above");
        match vt_switch::vt_reldisp(vt.as_fd(), vt_switch::VT_RELDISP_RELEASE) {
            Ok(()) => {
                // Keep the foreground keyboard muted if release failed.
                vt.restore();
                tracing::info!("VT_RELSIG_HANDLED: DRM paused + VT_RELDISP(release)");
            }
            Err(e) => tracing::warn!(error = %e, "VT_RELDISP(release) failed"),
        }
    }

    /// Confirm ownership and finish the acquire before restoring input.
    fn handle_vt_acqsig(&mut self) {
        use std::os::fd::AsFd as _;
        let Some(vt) = self.vt.as_mut() else {
            tracing::warn!("VT acqsig with no home VT fd; ignoring");
            return;
        };
        if !vt.is_foreground() {
            tracing::warn!("cannot confirm home VT on acquire");
            self.suspend_vt_input();
            return;
        }
        let muted = vt.mute("acquire");
        let resumed = self.drm_backend.as_ref().map_or_else(
            || Err(io::Error::other("missing DRM backend")),
            drm::DrmBackend::resume,
        );
        let ack = vt_switch::vt_reldisp(vt.as_fd(), vt_switch::VT_RELDISP_ACKACQ);
        if let Err(error) = muted.and(resumed).and(ack) {
            tracing::error!(%error, "VT acquire failed, keeping input disabled");
            self.suspend_vt_input();
            return;
        }
        if self.vt_released {
            if let Err(error) = self.resume_vt_input() {
                tracing::error!(%error, "could not restore VT input");
                return;
            }
            self.vt_released = false;
            self.set_keyboard_focus(self.foreground_input_surface());
            self.frame_pending = true;
        }
        tracing::info!("VT_ACQSIG_HANDLED: DRM resumed + VT_RELDISP(ackacq)");
    }

    /// The greeter, desktop or even login may have changed while away.
    /// Re-evaluate mapped surfaces in primary-output order, including
    /// static clients that won't commit again just because we returned.
    fn foreground_input_surface(&self) -> Option<WlSurface> {
        if self.session.foreground() == Foreground::Greeter {
            for output in &self.outputs {
                let map = layer_map_for_output(output);
                if let Some(layer) = map.layers().find(|layer| {
                    let surface = layer.wl_surface();
                    layer.can_receive_keyboard_focus()
                        && self.active_surface(surface)
                        && smithay::backend::renderer::utils::with_renderer_surface_state(
                            surface,
                            |state| state.buffer().is_some(),
                        )
                        .unwrap_or(false)
                }) {
                    return Some(layer.wl_surface().clone());
                }
            }
        }
        self.foreground_toplevel
            .as_ref()
            .filter(|root| switching::mapped(root))
            .map(|root| root.wl_surface().clone())
    }

    /// Resolve pointer input in desktop coordinates. The nested session
    /// spans the desktop, while a greeter layer belongs to one output.
    fn pointer_focus(
        &self,
        location: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) -> Option<(
        WlSurface,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )> {
        let focus = self
            .seat
            .get_keyboard()?
            .current_focus()
            .filter(|s| self.active_surface(s))?;
        let layer = if self.session.foreground() == Foreground::Greeter {
            self.outputs.iter().find_map(|output| {
                let map = layer_map_for_output(output);
                let layer =
                    map.layer_for_surface(&focus, smithay::desktop::WindowSurfaceType::TOPLEVEL)?;
                let mut bounds = map.layer_geometry(layer)?;
                drop(map);
                bounds.loc += output.current_location();
                Some(bounds)
            })
        } else {
            None
        };
        let base = layer.map(|rect| rect.loc).unwrap_or_default();
        let popups: Vec<_> = PopupManager::popups_for_surface(&focus).collect();
        for (popup, offset) in popups.into_iter().rev() {
            // Hit-test the popup's surface tree (its buffers and input
            // regions), not its window geometry, which a client need
            // not set.
            let origin = base + offset - popup.geometry().loc;
            if let Some((surface, at)) = smithay::desktop::utils::under_from_surface_tree(
                popup.wl_surface(),
                location,
                origin,
                smithay::desktop::WindowSurfaceType::ALL,
            ) && self.active_surface(&surface)
            {
                return Some((surface, at.to_f64()));
            }
        }
        if layer.is_some_and(|rect| !rect.to_f64().contains(location)) {
            return None;
        }
        Some((focus, base.to_f64()))
    }

    fn on_pointer_relative_motion<E: PointerMotionEvent<LibinputInputBackend>>(&mut self, evt: &E) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let location = self.desktop.clamp(pointer.current_location() + evt.delta());
        self.move_pointer(&pointer, location, evt.time());
    }

    fn on_pointer_absolute_motion<E: AbsolutePositionEvent<LibinputInputBackend>>(
        &mut self,
        evt: &E,
    ) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let location = self
            .desktop
            .clamp(evt.position_transformed(self.desktop.size));
        self.move_pointer(&pointer, location, evt.time());
    }

    // Physical movement and accepted client warps update the same seat
    // location. The next relative delta must start from that position.
    fn move_pointer(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
        location: smithay::utils::Point<f64, smithay::utils::Logical>,
        time: smithay::backend::input::InputTime,
    ) {
        let focus = self.pointer_focus(location);
        pointer.motion(
            self,
            focus,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_pointer_location(location);
            self.frame_pending |= !matches!(self.cursor_status, CursorImageStatus::Hidden);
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
        let location = self
            .desktop
            .clamp(evt.position_transformed(self.desktop.size));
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
        let location = self
            .desktop
            .clamp(evt.position_transformed(self.desktop.size));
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
        let surface = surface.filter(|s| !self.vt_released && self.active_surface(s));
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() == surface {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.cancel_scene_touches();
        keyboard.set_focus(self, surface, serial);
        self.retarget_pointer(serial);
    }

    /// Retarget even a stationary mouse on handoff.
    fn retarget_pointer(&mut self, serial: smithay::utils::Serial) {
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

    /// Hosted Niri sets these titles on its shared root (nix/niri-outputs.rs).
    /// All fields are client-controlled appearance hints, never lock authority.
    fn hosted_appearance(&self) -> Option<wallpaper::Appearance> {
        use smithay::backend::renderer::utils::with_renderer_surface_state;
        use smithay::wayland::compositor::with_states;
        use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

        let root = self.foreground_toplevel.as_ref()?.wl_surface();
        if self.session.foreground() != Foreground::Session
            || !self.active_surface(root)
            || !with_renderer_surface_state(root, |s| s.view().is_some()).unwrap_or(false)
        {
            return None;
        }
        with_states(root, |states| {
            let data = states
                .data_map
                .get::<XdgToplevelSurfaceData>()?
                .lock()
                .ok()?;
            wallpaper::Appearance::hosted(
                data.app_id.as_deref()?,
                data.title.as_deref()?,
                &self.outputs,
            )
        })
    }

    /// Retire the outgoing scene before rendering the new foreground.
    /// Wayland destruction callbacks may run later, so remove layers
    /// synchronously and only promote this login's pending layers.
    fn switch_layers(&mut self) {
        self.select_refresh_observer();
        if self.session.foreground() != Foreground::Session
            && let Some(drm) = &mut self.drm_backend
        {
            drm.clear_vrr();
        }
        for output in &self.outputs {
            let mut map = layer_map_for_output(output);
            let layers: Vec<_> = map.layers().cloned().collect();
            for layer in &layers {
                map.unmap_layer(layer);
            }
        }
        if self.session.foreground() == Foreground::Session {
            // A parked or background desktop may have changed its title
            // while hidden. Re-read the selected root on every handoff.
            let appearance = self
                .hosted_appearance()
                .unwrap_or_else(|| wallpaper::Phase::Desktop.into());
            self.apply_refresh_policy(Some(&appearance));
            if let Some(backend) = &mut self.drm_backend {
                backend.set_wallpaper_appearance(appearance);
            }
            for layer in self.layer_shell_state.layer_surfaces() {
                if !layer.alive() || !self.active_surface(layer.wl_surface()) {
                    continue;
                }
                let target = smithay::wayland::compositor::with_states(layer.wl_surface(), |s| {
                    let pending = s.data_map.get::<PendingLayer>()?;
                    Some((pending.output.upgrade()?, pending.namespace.clone()))
                });
                if let Some((output, namespace)) = target {
                    Self::map_layer(&output, layer, namespace);
                }
            }
        }
        self.refresh_window_snapshot();
    }

    fn map_layer(output: &Output, surface: LayerSurface, namespace: String) {
        let desktop = smithay::desktop::LayerSurface::new(surface, namespace);
        let result = layer_map_for_output(output).map_layer(&desktop);
        if let Err(e) = result {
            tracing::warn!(error = ?e, "failed to map layer surface");
        }
    }

    fn revoke_stale_clients(&self, action: swap_gate::SwapAction) {
        // with_all_clients holds the backend lock. Resolve ids outside
        // the callback. On logout even a greeter connection accepted
        // during the session predates the greeter about to be spawned.
        let backend = self.display_handle.backend_handle();
        let mut clients = Vec::new();
        backend.with_all_clients(|id| clients.push(id));
        for id in clients {
            if let Ok(data) = backend.get_client_data(id.clone())
                && let Some(c) = data.downcast_ref::<ClientState>()
                && (c
                    .session_connection
                    .is_some_and(|id| self.switching.parked.contains_key(&id))
                    || (action != swap_gate::SwapAction::Revert && self.active_client(c)))
            {
                continue;
            }
            backend.kill_client(id, DisconnectReason::ConnectionClosed);
        }
    }

    /// Apply the Amendment-A5 two-key swap-gate decision to the
    /// visible scene. On swap release the greeter lease, promote the
    /// starting session and focus the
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
            swap_gate::SwapAction::None => {
                // Keep both peers while arming. Once disarmed, the
                // greeter may already have exited on greetd success.
                if self.session.is_none() && !self.orphaned_parked() {
                    self.show_greeter_wallpaper();
                    self.revoke_stale_clients(action);
                    self.recover_greeter();
                }
                return;
            }
            swap_gate::SwapAction::Swap => {
                self.clear_scene_input();
                let Some(session) = self.session.promote() else {
                    return;
                };
                self.switching.lock.end();
                if let Some(backend) = &mut self.drm_backend {
                    backend.end_lock();
                    backend.mark_desktop_swap();
                }
                self.foreground_toplevel = session.pending.take();
                if let Some(root) = &self.foreground_toplevel {
                    session.desktops.register(root.clone());
                    switching::activate(root, true);
                }
                self.retire_greeter();
                if self.promotion_interrupted() {
                    self.park_for_absence();
                    return;
                }
                emit(&Event::ForegroundChanged {
                    to: self.session.foreground(),
                });
                #[cfg(feature = "seat-lab")]
                self.present_playback();
                let focus = self
                    .foreground_toplevel
                    .as_ref()
                    .map(|t| t.wl_surface().clone());
                if let Some(s) = &focus {
                    for output in &self.outputs {
                        output.enter(s);
                    }
                    self.desktop.update_session_heads(s, &self.outputs);
                }
                self.set_keyboard_focus(focus);
            }
            swap_gate::SwapAction::Revert => {
                #[cfg(feature = "seat-lab")]
                self.retire_playback(false);
                if let Some(backend) = &mut self.drm_backend {
                    backend.retire_wallpaper_feed();
                }
                self.clear_scene_input();
                emit(&Event::ForegroundChanged {
                    to: self.session.foreground(),
                });
                self.set_keyboard_focus(None);
                if let Some(t) = self.foreground_toplevel.take() {
                    for output in &self.outputs {
                        smithay::desktop::utils::output_update(output, None, t.wl_surface());
                    }
                }
                // Epic #35 R1: fresh wallpaper→greeter gate for the
                // respawned greeter's episode.
                self.greeter_swap = swap_gate::GreeterSwapGate::new();
                // Revert already announced the foreground change.
                if !self.switching.lock.pending()
                    && !self.orphaned_parked()
                    && let Err(e) = self.spawn_greeter(false)
                {
                    tracing::error!(error = %e, "could not request a greeter after logout");
                }
            }
        }
        self.show_greeter_wallpaper();
        self.switch_layers();
        self.revoke_stale_clients(action);
        if self.switching.lock.pending()
            && let Some(backend) = &mut self.drm_backend
        {
            backend.begin_lock();
        }
        // Re-composite now so the swap/revert is visible this frame and
        // never via a stale/black intermediate (the no-flash invariant
        // this project exists for). On revert we composite with no
        // foreground toplevel over the compositor's own wallpaper.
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
            self.render_health
                .failed(Instant::now(), backend.frame_counter());
            tracing::warn!(error = %e, "render_layer_elements on swap/revert failed");
        }
    }

    /// The primary output (leftmost, at x=0). `outputs` is always
    /// non-empty — both the DRM path and the SKIP path push at least
    /// one. Used as the default target for layer surfaces that name no
    /// output and as the anchor for single-output-era call sites.
    fn primary_output(&self) -> &Output {
        &self.outputs[0]
    }

    /// Plain-stop graceful close: ask the session client's toplevel to
    /// close via `xdg_toplevel.close`. The session is a NESTED Wayland
    /// compositor (niri); its winit backend turns this into a
    /// `CloseRequested` and shuts itself down, so it disconnects cleanly
    /// instead of being stranded when we subsequently drop the Wayland
    /// socket. Dropping the socket from under a still-running nested
    /// compositor leaves it spinning on `EPIPE` writes — a journal/serial
    /// flood that can starve our own exit. Track every connection even
    /// after its client destroys the last toplevel.
    fn begin_graceful_session_close(&mut self) -> Option<Vec<ClientId>> {
        let mut clients = Vec::new();
        for login in self
            .session
            .as_ref()
            .into_iter()
            .chain(self.switching.parked.values())
        {
            for root in login.desktops.roots() {
                self.finish_shutdown_callbacks(root.wl_surface());
                root.send_close();
                if let Some(client) = root.wl_surface().client() {
                    clients.push(client.id());
                }
            }
        }
        if clients.is_empty() {
            return None;
        }
        let _ = self.display_handle.flush_clients();
        tracing::info!("graceful session close requested (xdg_toplevel.close)");
        Some(clients)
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

        let synced = smithay::wayland::compositor::is_sync_subsurface(surface);
        let local =
            if !synced && !self.shutting_down && self.session.foreground() == Foreground::Session {
                self.foreground_toplevel
                    .as_ref()
                    .and_then(|top| self.desktop.local_commit(top.wl_surface(), surface))
            } else {
                None
            };
        if let Some(backend) = &mut self.drm_backend {
            backend.surface_committed(surface, local);
        }
        // The desktop root, focus and layout are unchanged on a local
        // buffer update. The backend has already dirtied the owning CRTC.
        if local.is_some() {
            return;
        }

        // R3 (convergence epic): a synchronized subsurface's commit
        // is CACHED at the parent and applied only when the parent
        // commits (wl_subsurface contract). Skip downstream work —
        // smithay holds the state until the parent's commit
        // propagates it (smallvil pattern).
        if synced {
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
        // Promotion handles the first mapped tree, even if SessionOpened
        // arrives after the commit. Refresh it here on subsequent commits.
        if self.session.foreground() == Foreground::Session
            && self
                .foreground_toplevel
                .as_ref()
                .is_some_and(|t| t.wl_surface() == surface)
        {
            self.desktop.update_session_heads(surface, &self.outputs);
        }
        self.register_desktop(surface);
        self.maybe_emit_session_first_frame(surface);
        self.maybe_focus_foreground_toplevel(surface);
        // Aggregate the tree before scheduling each head independently.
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
        let Some(initial_configure_sent) =
            smithay::wayland::compositor::with_states(surface, |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
                    .map(|d| d.lock().unwrap().initial_configure_sent)
            })
        else {
            return;
        };
        if !self.active_surface(surface) {
            // A staged layer still gets its initial configure on commit.
            // The output map will arrange it once the session is visible.
            if !initial_configure_sent
                && let Some(layer) = self
                    .layer_shell_state
                    .layer_surfaces()
                    .find(|l| l.wl_surface() == surface)
            {
                layer.send_configure();
            }
            self.clear_focus_if(surface);
            return;
        }
        // Drop the map lock before configuring or changing focus.
        let Some((output, layer)) = self.outputs.iter().find_map(|output| {
            let mut map = layer_map_for_output(output);
            let layer = map
                .layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)?
                .clone();
            map.arrange();
            drop(map);
            Some((output.clone(), layer))
        }) else {
            return;
        };
        if !initial_configure_sent {
            layer.layer_surface().send_configure();
        }

        let (has_buffer, buffer_size) =
            smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| {
                (s.buffer().is_some(), s.buffer_size())
            })
            .unwrap_or((false, None));
        let interactive = layer.can_receive_keyboard_focus();
        if !has_buffer || !interactive {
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
        }
        // The audit marker is once per role, but every respawn has a
        // fresh gate. Only the active greeter's overlay supplies key 2.
        if role == halmasuit_introspect::LayerRole::Overlay
            && self.session.foreground() == Foreground::Greeter
        {
            if !self.greeter_swap.first_frame_received() {
                // One marker per greeter episode, including respawns.
                // A client cannot amplify INFO journal output by
                // repeatedly committing its layer surface.
                tracing::info!(
                    target: "halmasuit::wallpaper::diag",
                    role = "overlay",
                    has_buffer,
                    buffer_w = buffer_size.map(|s| s.w),
                    buffer_h = buffer_size.map(|s| s.h),
                    foreground = ?self.session.foreground(),
                    "layer-shell commit",
                );
            }
            let _ = self.greeter_swap.greeter_first_frame();
            self.show_greeter_wallpaper();
        }
        // Only greeter layers compete for focus. During the session
        // input stays with the nested compositor's toplevel.
        if self.session.foreground() == Foreground::Greeter && interactive {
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
        if !self.active_surface(&focus) {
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
        let SessionState::Starting(session) = &mut self.session else {
            return;
        };
        if surface_session(surface) != Some(session.connection) {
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
        // The backend can remove a disconnected client before running
        // its resource destructors. Preserve the admitted login on the
        // exact toplevel that can become foreground.
        smithay::wayland::compositor::with_states(surface, |states| {
            states
                .data_map
                .insert_if_missing(|| SurfaceLogin(session.connection));
        });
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
        if !has_buffer || !self.active_surface(surface) {
            self.clear_focus_if(surface);
            return;
        }
        self.show_greeter_wallpaper();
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
        if !self.vt_released && !already_focused {
            tracing::info!("FOREGROUND_TOPLEVEL_KEYBOARD_FOCUSED");
        }
        self.set_keyboard_focus(Some(surface.clone()));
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
        let surface_pid = |surface: &WlSurface| -> u32 {
            surface
                .client()
                .and_then(|c| c.get_data::<ClientState>().map(|cs| cs.pid))
                .unwrap_or(0)
        };

        let mut pids = Vec::new();
        for toplevel in self.xdg_shell_state.toplevel_surfaces() {
            let surface = toplevel.wl_surface();
            if self.active_surface(surface) {
                pids.push(surface_pid(surface));
            }
        }
        for output in &self.outputs {
            let map = layer_map_for_output(output);
            for layer in map.layers() {
                pids.push(surface_pid(layer.wl_surface()));
            }
        }

        if let Ok(mut slot) = self.dbus_state.window_pids.lock() {
            *slot = pids;
        }
    }

    /// Drain all scene changes and flip notifications from this dispatch
    /// together, including wallpaper-only animation through shutdown.
    fn repaint(&mut self) {
        let changed = std::mem::take(&mut self.frame_pending);
        let Some(backend) = &mut self.drm_backend else {
            return;
        };
        if changed {
            tracing::trace!(
                greeter_visible = ?self.greeter_swap.visible_foreground(),
                "repaint"
            );
            backend.request_repaint();
        }
        let foreground = self
            .foreground_toplevel
            .as_ref()
            .filter(|_| !self.shutting_down)
            .map(ToplevelSurface::wl_surface);
        if let Err(e) =
            backend.render_all(foreground, HALMASUIT_BRAND_CLEAR, drm::Repaint::Scheduled)
        {
            self.render_health
                .failed(Instant::now(), backend.frame_counter());
            tracing::warn!(error = %e, "scheduled repaint failed");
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
        // the `commit` handler instead (see `handle_layer_shell_commit`).
        let target = output
            .as_ref()
            .and_then(Output::from_resource)
            .filter(|o| self.outputs.contains(o))
            .unwrap_or_else(|| self.primary_output().clone());
        smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
            states.data_map.insert_if_missing(|| PendingLayer {
                output: target.downgrade(),
                namespace: namespace.clone(),
            });
        });
        if !self.active_surface(surface.wl_surface()) {
            return;
        }
        Self::map_layer(&target, surface, namespace);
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
            self.render_health
                .failed(Instant::now(), backend.frame_counter());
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

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if self.foreground_toplevel.as_ref() == Some(&surface) {
            let hint = self.hosted_appearance();
            self.apply_refresh_policy(hint.as_ref());
            let Some(backend) = &mut self.drm_backend else {
                return;
            };
            let Some(hint) = hint else { return };
            if backend.wallpaper_phase() != hint.phase {
                let locked = matches!(hint.phase, wallpaper::Phase::Locked);
                tracing::info!(locked, "hosted wallpaper hint");
            }
            backend.set_wallpaper_appearance(hint);
            self.frame_pending = true;
        }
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
            let size = self.desktop.size;
            surface.with_pending_state(|state| {
                state.size = Some(size);
                if !self.switching.multiple_desktops
                    || !matches!(self.session, SessionState::Visible(_))
                {
                    state.states.set(xdg_toplevel::State::Activated);
                }
                state.states.set(xdg_toplevel::State::Fullscreen);
            });
            tracing::info!(
                w = size.w,
                h = size.h,
                "xdg_toplevel mapped as fullscreen foreground"
            );
        }
        // Creating an xdg role is not mapping it. A session toplevel
        // enters the visible scene in apply_swap_action.
        if self.session.foreground() != Foreground::Greeter
            || !self.active_surface(surface.wl_surface())
        {
            self.refresh_window_snapshot();
            return;
        }
        // R6 (convergence epic): emit `wl_surface.enter` for the
        // toplevel so the client picks the correct buffer scale,
        // transform, and frame timing. The foreground toplevel spans
        // the desktop across all outputs, so it enters all of them.
        for output in &self.outputs {
            output.enter(surface.wl_surface());
        }
        self.foreground_toplevel = Some(surface);
        self.refresh_window_snapshot();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let SessionState::Starting(session) = &mut self.session {
            session.withdraw(surface.wl_surface());
        }
        // R6 (convergence epic): mirror of the `enter` in
        // `new_toplevel` — pair the wl_surface.enter sent at mapping
        // with a wl_surface.leave on destruction. Smithay's
        // `Output::leave` is idempotent (no-op if not in the set), so
        // this is safe even when the toplevel never reached mapping.
        for output in &self.outputs {
            smithay::desktop::utils::output_update(output, None, surface.wl_surface());
        }

        if !self.shutting_down
            && !self.should_exit
            && let Some(id) =
                smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
                    states.data_map.get::<SurfaceLogin>().map(|login| login.0)
                })
        {
            self.desktop_destroyed(&surface, id);
        }
        if self.foreground_toplevel.as_ref() == Some(&surface) {
            self.foreground_toplevel = None;
            self.select_refresh_observer();
            if let Some(drm) = &mut self.drm_backend {
                drm.clear_vrr();
            }
            // The foreground is gone — clear keyboard focus and
            // re-composite so the layers beneath (splash) reappear
            // immediately (no stale/black frame; req 11/17).
            self.clear_focus_if(surface.wl_surface());
            if let Some(backend) = self.drm_backend.as_mut()
                && let Err(e) = backend.render_layer_elements(None, HALMASUIT_BRAND_CLEAR)
            {
                self.render_health
                    .failed(Instant::now(), backend.frame_counter());
                tracing::warn!(error = %e, "render on toplevel_destroyed failed");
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
        let focused = focused.filter(|s| !self.vt_released && self.active_surface(s));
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
        if let CursorImageStatus::Surface(surface) = &image
            && !self.active_surface(surface)
        {
            return;
        }
        self.cursor_status = image.clone();
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_cursor_status(image);
            self.frame_pending = true;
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
impl smithay::wayland::pointer_warp::PointerWarpHandler for HalmasuitState {
    fn warp_pointer(
        &mut self,
        surface: WlSurface,
        resource: smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer,
        pos: smithay::utils::Point<f64, smithay::utils::Logical>,
        serial: smithay::utils::Serial,
    ) {
        use smithay::backend::renderer::utils::with_renderer_surface_state;
        use smithay::input::pointer::PointerHandle;
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // Only the current desktop root spans the seat at (0, 0). The
        // enter serial becomes stale even when switching back to that
        // same desktop after a leave. Never grant a parked root a warp.
        if self.vt_released
            || self.shutting_down
            || self.should_exit
            || self.session.foreground() != Foreground::Session
            || !self.active_surface(&surface)
            || self
                .foreground_toplevel
                .as_ref()
                .map(ToplevelSurface::wl_surface)
                != Some(&surface)
            || PointerHandle::from_resource(&resource).as_ref() != Some(&pointer)
            || pointer.current_focus().as_ref() != Some(&surface)
            || pointer.last_enter() != Some(serial)
        {
            return;
        }
        let Some(size) =
            with_renderer_surface_state(&surface, |state| state.surface_size()).flatten()
        else {
            return;
        };
        if self.desktop.accepts_warp(pos, size) {
            self.move_pointer(&pointer, pos, smithay::backend::input::InputTime::now());
        }
    }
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

const GREETD_IO_CHUNK: usize = 4096;

type GreeterSource = calloop::Dispatcher<'static, Generic<UnixStream>, HalmasuitState>;

/// Per-connection state. A silent greeter owns only its stream. From
/// CreateSession through broker teardown, the episode is the sole
/// owner of the broker fd. Both borrowed sources must be removed
/// before dropping their owners (A6/A8.2).
#[derive(Default)]
struct ConnState {
    episode: Option<BrokerEpisode>,
    /// The same greetd stream can start another attempt after rejection.
    idle: Option<Connection>,
    /// Reserved before BrokerEpisode can send StartSession. Transferred
    /// to the login on launch, released on cancellation or broker EOF.
    endpoint: Option<SessionEndpoint>,
    /// Both sources queue replies. Only the greeter source writes them.
    write_buf: VecDeque<u8>,
    broker_token: Option<RegistrationToken>,
    /// Detached once the final reply drains. The broker continues to
    /// drive the session even after the greeter stream is gone.
    greeter: Option<(RegistrationToken, GreeterSource)>,
    /// The whole EPISODE is over (auth abort, broker EOF/fail-closed,
    /// `SessionEnded`, fatal) ⇒ full teardown. Distinct from the
    /// greeter connection merely ending at hand-off: the broker
    /// channel must outlive the greeter (A5/A6 — transport lifetime ≥
    /// PAM-handle lifetime ≥ auth-state lifetime).
    terminate: bool,
    /// StartSession was forwarded. Only the broker can end the
    /// episode now, even if the greeter never reads its final reply.
    spawned: bool,
    resume_after_reply: Option<usize>,
    #[cfg(feature = "seat-lab")]
    presentation: Option<UnixStream>,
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

impl ConnState {
    fn disconnect_greeter(&mut self) {
        self.resume_after_reply = None;
        self.write_buf.clear();
        self.terminate |= !self.spawned;
    }

    fn stop_watching_broker(&mut self, handle: &LoopHandle<'static, HalmasuitState>) {
        if let Some(t) = self.broker_token.take() {
            handle.remove(t);
        }
        self.endpoint = None;
    }

    fn unregister_broker(&mut self, handle: &LoopHandle<'static, HalmasuitState>) {
        self.stop_watching_broker(handle);
        if let Some(t) = self.leader_pidfd_token.take() {
            handle.remove(t);
        }
        self.episode = None;
        self.leader_pidfd = None;
    }

    fn finish_attempt(&mut self, handle: &LoopHandle<'static, HalmasuitState>) {
        let Some(episode) = &self.episode else {
            return;
        };
        let idle = episode.ready_for_retry();
        if idle || episode.auth_failed() {
            // Failure is final on the broker socket. Its EOF must not
            // append a second error while the greeter drains its reply.
            self.stop_watching_broker(handle);
            if idle {
                self.idle = self.episode.take().map(BrokerEpisode::into_connection);
            }
        }
    }

    fn write_once(&mut self, mut stream: &UnixStream) {
        let bytes = self.write_buf.as_slices().0;
        match stream.write(&bytes[..bytes.len().min(GREETD_IO_CHUNK)]) {
            Ok(0) => self.disconnect_greeter(),
            Ok(n) => {
                self.write_buf.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => {
                tracing::warn!(error = %e, "write failed on greeter connection");
                self.disconnect_greeter();
            }
        }
    }
}

/// Called only for a different connection, outside its source callbacks.
fn remove_greeter(id: usize, state: &mut HalmasuitState) {
    if let Some(cs) = state.connections.get_mut(&id) {
        if let Some((token, _source)) = cs.greeter.take() {
            state.loop_handle.remove(token);
        }
        cs.unregister_broker(&state.loop_handle);
    }
    state.connections.remove(&id);
}

/// A greeter may connect long before the user types anything. At
/// capacity recycle the oldest silent or finished connection. A new
/// accept cannot displace a conversation in progress.
fn reserve_greeter_slot(state: &mut HalmasuitState) -> bool {
    if state.connections.values().filter(|c| !c.spawned).count() < MAX_GREETD_CONNECTIONS {
        return true;
    }
    let Some(id) = state
        .connections
        .iter()
        .filter_map(|(&id, cs)| {
            (!cs.spawned
                && cs.resume_after_reply.is_none()
                && (cs.episode.is_none() || cs.terminate))
                .then_some(id)
        })
        .min()
    else {
        return false;
    };
    remove_greeter(id, state);
    true
}

/// StartSession can be forwarded by either source (including on PAM
/// resume). Drop pre-existing competitors before any more callbacks
/// run. A spawned episode always keeps its own cleanup path.
fn apply_episode_outcome(id: usize, out: EpisodeOutcome, state: &mut HalmasuitState) {
    // One maximum framed reply. Pause input while output is pending.
    const LIMIT: usize = halmasuit_greetd::MAX_MESSAGE_SIZE as usize + size_of::<u32>();

    if let Some(spawn) = &out.spawned {
        // A new user can also authenticate from the ordinary lock UI.
        #[cfg(feature = "seat-lab")]
        state.retire_playback(true);
        // Identity only. Visibility still needs both swap keys.
        let Some(cs) = state.connections.get_mut(&id) else {
            return;
        };
        cs.spawned = true;
        record_session_started(id, spawn, cs.endpoint.take(), &mut state.session);
    }
    if out.spawned.is_some() || out.resumed.is_some() {
        // Start private allocation before either the new session's swap
        // keys or the parked login's final greeter reply are complete.
        let login = out.resumed.map_or_else(
            || state.session.as_ref(),
            |parked| state.switching.parked.get(&parked),
        );
        if login
            .and_then(|s| s.endpoint.as_ref())
            .is_some_and(|e| e.wallpaper.is_some())
            && !state.switching.lock.sleeping
            && let Some(backend) = &mut state.drm_backend
        {
            backend.prepare_wallpaper_targets();
        }
        let others: Vec<_> = state
            .connections
            .iter()
            .filter_map(|(&other, cs)| (other != id && !cs.spawned).then_some(other))
            .collect();
        for other in others {
            remove_greeter(other, state);
        }
    }
    if let Some(cs) = state.connections.get_mut(&id) {
        #[cfg(feature = "seat-lab")]
        if out.spawned.is_some() || out.resumed.is_some() {
            cs.presentation = cs
                .episode
                .as_mut()
                .and_then(|episode| episode.presentation.take());
        }
        if out.resumed.is_some() {
            cs.resume_after_reply = out.resumed;
        }
        cs.terminate |= out.terminate;
        if out.greeter_reply.len() > LIMIT - cs.write_buf.len() {
            tracing::warn!(id, "greetd reply queue full");
            cs.disconnect_greeter();
        } else {
            cs.write_buf.extend(out.greeter_reply);
        }
    }
}

/// The listener is level-triggered. Bound even rejected accepts per dispatch.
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
    for _ in 0..MAX_GREETD_CONNECTIONS {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => {
                tracing::warn!(error = %e, "accept failed");
                break;
            }
        };
        if state.session.is_some() || state.orphaned_parked() {
            continue;
        }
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
            continue;
        }
        if let Err(e) = stream.set_nonblocking(true) {
            tracing::warn!(error = %e, "set_nonblocking on accepted stream failed");
            continue;
        }
        if !reserve_greeter_slot(state) {
            continue;
        }
        let id = state.next_conn_id;
        state.next_conn_id += 1;
        let source = GreeterSource::new(
            Generic::new(stream, Interest::READ, CalloopMode::Level),
            move |readiness, stream, state| {
                handle_connection_ready(id, readiness, stream, state);
                Ok(PostAction::Continue)
            },
        );
        let token = match state.loop_handle.register_dispatcher(source.clone()) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "failed to register greeter source; dropping");
                continue;
            }
        };
        state.connections.insert(
            id,
            ConnState {
                greeter: Some((token, source)),
                ..ConnState::default()
            },
        );
        tracing::debug!(id, peer_uid = creds.uid, "accepted greeter connection");
    }
    Ok(PostAction::Continue)
}

/// Connect lazily and check again before forwarding any bytes. A
/// Wayland revert can precede actual broker cleanup.
fn begin_episode(id: usize, state: &mut HalmasuitState) -> io::Result<&mut BrokerEpisode> {
    #[cfg(feature = "seat-lab")]
    if state.switching.playback.closing() || state.media_seat_away() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    if state.shutting_down
        || state.should_exit
        || state.session.is_some()
        || state.switching.lock.pending()
        || state.switching.lock.sleeping
        || state.connections.iter().any(|(id, cs)| {
            cs.resume_after_reply.is_some()
                || (cs.spawned && !cs.terminate && !state.switching.parked.contains_key(id))
        })
    {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let chan = connect_broker(&state.broker_socket).map_err(io::Error::other)?;
    let mut endpoint = SessionEndpoint::bind(&state.loop_handle, id)?;
    if state.switching.multiple_desktops {
        endpoint.enable_switch(id)?;
    }
    if state.switching.lock.enabled {
        endpoint.enable_lock(id)?;
    }
    let Some(cs) = state.connections.get_mut(&id) else {
        return Err(io::ErrorKind::NotConnected.into());
    };
    let mut episode = BrokerEpisode::new(
        chan,
        state.pam_service.clone(),
        endpoint.session_env(),
        cs.idle.take().ok_or(io::ErrorKind::NotConnected)?,
    );
    if !state.switching.fast_users
        && let Some(owner) = state.switching.lock.owner
    {
        let login = state
            .switching
            .parked
            .get(&owner)
            .ok_or(io::ErrorKind::NotConnected)?;
        episode.set_unlock_uid(login.uid);
    }
    episode.set_parked(
        state
            .switching
            .parked
            .values()
            .map(|s| (s.uid, s.connection))
            .collect(),
    );
    let broker_fd = BorrowedBrokerFd(episode.broker_fd().as_raw_fd());
    cs.broker_token = Some(
        state
            .loop_handle
            .insert_source(
                Generic::new(broker_fd, Interest::READ, CalloopMode::Level),
                move |readiness, _fd, state| {
                    handle_broker_ready(id, readiness, state);
                    Ok(PostAction::Continue)
                },
            )
            .map_err(io::Error::other)?,
    );
    cs.endpoint = Some(endpoint);
    Ok(cs.episode.insert(episode))
}

/// Fragmented requests and cleanup after AuthError need no new broker
/// connection. Only CreateSession can suspend an idle greetd stream.
fn feed_greeter(id: usize, state: &mut HalmasuitState, bytes: &[u8]) -> io::Result<EpisodeOutcome> {
    let cs = state
        .connections
        .get_mut(&id)
        .ok_or(io::ErrorKind::NotConnected)?;
    if let Some(ep) = &mut cs.episode {
        return Ok(ep.on_greeter_bytes(bytes));
    }
    let out = cs
        .idle
        .get_or_insert_default()
        .feed_greeter(bytes)
        .map_err(|_| io::ErrorKind::InvalidData)?;
    match out.demand {
        Demand::Continue => Ok(EpisodeOutcome {
            greeter_reply: out.reply,
            ..EpisodeOutcome::default()
        }),
        Demand::Pam { response: None } => Ok(begin_episode(id, state)?.begin_auth(out.reply)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// At most one nonblocking read or write per turn. Level readiness
/// brings us back for any remaining bytes.
fn handle_connection_ready(
    id: usize,
    readiness: calloop::Readiness,
    mut stream: &UnixStream,
    state: &mut HalmasuitState,
) {
    let Some(cs) = state.connections.get_mut(&id) else {
        return;
    };
    if readiness.error {
        cs.disconnect_greeter();
    } else if !cs.write_buf.is_empty() {
        if readiness.writable {
            cs.write_once(stream);
        }
    } else if readiness.readable && !cs.terminate && !cs.spawned {
        let mut buf = zeroize::Zeroizing::new([0u8; GREETD_IO_CHUNK]);
        match stream.read(&mut buf[..]) {
            Ok(0) => cs.disconnect_greeter(),
            Ok(n) => match feed_greeter(id, state, &buf[..n]) {
                Ok(out) => apply_episode_outcome(id, out, state),
                Err(e) => {
                    tracing::warn!(id, error = %e, "cannot process greetd request");
                    if let Some(cs) = state.connections.get_mut(&id) {
                        cs.disconnect_greeter();
                    }
                }
            },
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
            Err(e) => {
                tracing::warn!(error = %e, id, "read failed on greeter connection");
                cs.disconnect_greeter();
            }
        }
    }
    state
        .loop_handle
        .insert_idle(move |st| sync_connection(id, st));
}

/// Update the dispatcher only after calloop releases its callback borrow.
/// Either source can queue the final reply or end the episode.
fn sync_connection(id: usize, state: &mut HalmasuitState) {
    let Some(cs) = state.connections.get_mut(&id) else {
        return;
    };
    if let Some((token, source)) = &cs.greeter {
        let writing = !cs.write_buf.is_empty();
        let was_writing = source.as_source_ref().interest.writable;
        if (cs.spawned || cs.terminate) && !writing {
            state.loop_handle.remove(*token);
            cs.greeter = None;
        } else if was_writing != writing {
            source.as_source_mut().interest = if writing {
                Interest::WRITE
            } else {
                Interest::READ
            };
            if let Err(e) = state.loop_handle.update(token) {
                tracing::warn!(id, error = %e, "failed to update greetd interest");
                state.loop_handle.remove(*token);
                cs.greeter = None;
                cs.disconnect_greeter();
            }
        }
    }
    if cs.terminate {
        let discarded = state.session.discard_pending(id);
        // Stop broker EOF readiness even while a last reply is draining.
        // Both borrowed sources go away before their owned fds (A8.2).
        cs.unregister_broker(&state.loop_handle);
        if cs.write_buf.is_empty() {
            let resume = cs.resume_after_reply;
            #[cfg(feature = "seat-lab")]
            if resume.is_some() {
                state.retire_playback(true);
                if state.switching.playback.closing() {
                    // Keep the reply and its latch scoped to this attempt.
                    // Suspend can still cancel it via remove_greeter.
                    state.switching.playback.resume = Some(id);
                    return;
                }
            }
            #[cfg(feature = "seat-lab")]
            let presentation = state.connections.remove(&id).and_then(|cs| cs.presentation);
            #[cfg(not(feature = "seat-lab"))]
            state.connections.remove(&id);
            if let Some(original) = resume {
                #[cfg(feature = "seat-lab")]
                if let Some(login) = state.connections.get_mut(&original) {
                    login.presentation = presentation;
                }
                state.resume_login(original);
            }
        }
        if discarded {
            // A failed launch can already have a client and a staged
            // frame. Use the same cleanup as an early leader exit.
            state.apply_swap_action(swap_gate::SwapAction::None);
        }
    } else if !cs.spawned {
        cs.finish_attempt(&state.loop_handle);
    }
}

/// Read one broker datagram. Only the greeter source writes replies.
fn handle_broker_ready(id: usize, readiness: calloop::Readiness, state: &mut HalmasuitState) {
    let Some(cs) = state.connections.get_mut(&id) else {
        return;
    };
    if cs.terminate || !(readiness.readable || readiness.error) {
        return;
    }
    let Some(episode) = cs.episode.as_mut() else {
        return;
    };
    let out = episode.on_broker_readable();
    let key1_session_opened = out.session_opened;
    let session_ended = out.session_ended;
    let lost_login = out.terminate
        && session_ended.is_none()
        && cs.spawned
        && (state.switching.fast_users || state.switching.lock.enabled)
        && !state
            .switching
            .parked
            .get(&id)
            .is_some_and(|login| login.orphaned)
        && !matches!(&state.session, SessionState::Visible(login) if login.connection == id && login.orphaned);
    apply_episode_outcome(id, out, state);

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
        // Start the system animation while the desktop starts. No desktop
        // pixels, input, or login-local wallpaper pass the two-key gate early.
        if !state.switching.lock.sleeping
            && let Some(backend) = &mut state.drm_backend
        {
            backend.set_wallpaper_phase(wallpaper::Phase::Desktop);
        }
        #[cfg(feature = "seat-lab")]
        let a = state.switching.playback.opened(id, &mut session.swap);
        #[cfg(not(feature = "seat-lab"))]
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
        state.forget_parked(id);
        if let Some(mut gate) = state.session.take_gate_for(id) {
            state.apply_swap_action(gate.session_ended());
        }
    } else if lost_login {
        // A parked desktop must not be restorable once its broker
        // episode is gone, even if the Wayland client lingers.
        state.forget_parked(id);
        if let Some(mut gate) = state.session.take_gate_for(id) {
            state.apply_swap_action(gate.session_client_gone());
        }
    }

    state
        .loop_handle
        .insert_idle(move |st| sync_connection(id, st));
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
        .and_then(|cs| cs.episode.as_mut()?.take_leader_pidfd())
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
    if !state
        .switching
        .parked
        .get(&id)
        .is_some_and(|login| login.orphaned)
    {
        state.forget_parked(id);
    }
    // A primary-loss quarantine stays closed until the broker has
    // finished PAM teardown and sent SessionEnded. A readable pidfd
    // proves leader exit, but not release of the exclusive broker slot.
    if !matches!(&state.session, SessionState::Visible(login) if login.connection == id && login.orphaned)
        && let Some(mut gate) = state.session.take_gate_for(id)
    {
        state.apply_swap_action(gate.session_client_gone());
    }
    // Deregister at end-of-dispatch; `ConnState` keeps the `OwnedFd`
    // (closed at its own teardown, AFTER this deregister — A8.2).
    Ok(PostAction::Remove)
}

struct SurfaceLogin(usize);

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

/// A starting login can connect and paint, but the greeter keeps input
/// and the screen until both keys of that login's swap gate arrive.
#[derive(Default)]
enum SessionState {
    #[default]
    Greeter,
    Starting(ActiveSession),
    Visible(ActiveSession),
}

impl SessionState {
    const fn foreground(&self) -> Foreground {
        match self {
            Self::Greeter | Self::Starting(_) => Foreground::Greeter,
            Self::Visible(s) if s.orphaned => Foreground::Greeter,
            Self::Visible(_) => Foreground::Session,
        }
    }

    const fn as_ref(&self) -> Option<&ActiveSession> {
        match self {
            Self::Greeter => None,
            Self::Starting(s) | Self::Visible(s) => Some(s),
        }
    }

    const fn as_mut(&mut self) -> Option<&mut ActiveSession> {
        match self {
            Self::Greeter => None,
            Self::Starting(s) | Self::Visible(s) => Some(s),
        }
    }

    const fn is_none(&self) -> bool {
        matches!(self, Self::Greeter)
    }

    const fn is_some(&self) -> bool {
        !self.is_none()
    }

    fn promote(&mut self) -> Option<&mut ActiveSession> {
        match std::mem::take(self) {
            Self::Starting(s) if s.swap.swapped() => {
                *self = Self::Visible(s);
                self.as_mut()
            }
            other => {
                *self = other;
                None
            }
        }
    }

    /// The leader pidfd, Wayland disconnect and SessionEnded can arrive
    /// in any order. A late event belongs only to its own connection.
    /// Drop the login before applying the gate's final scene action.
    fn take_gate_for(&mut self, id: usize) -> Option<swap_gate::SwapGate> {
        let gate = self.as_ref().filter(|s| s.connection == id)?.swap;
        *self = Self::Greeter;
        Some(gate)
    }

    /// A failed start can close the episode without SessionEnded.
    /// Once opened, the login has its own end and disconnect signals.
    fn discard_pending(&mut self, id: usize) -> bool {
        if let Self::Starting(s) = self
            && s.connection == id
            && s.swap.awaiting_open()
        {
            *self = Self::Greeter;
            return true;
        }
        false
    }
}

struct ActiveSession {
    connection: usize,
    uid: u32,
    username: String,
    /// Dropping this login deregisters its listener and unlinks the socket.
    endpoint: Option<SessionEndpoint>,
    swap: swap_gate::SwapGate,
    pending: Option<ToplevelSurface>,
    desktops: desktops::Desktops<ToplevelSurface>,
    /// A lost primary keeps the broker session and seat reserved until
    /// SessionEnded, while its Wayland endpoint and clients are revoked.
    orphaned: bool,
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
}

/// Accept the session's Wayland connections now. Visibility still needs
/// both SessionOpened and this session's first nonempty surface.
fn record_session_started(
    id: usize,
    spawn: &SpawnRequest,
    endpoint: Option<SessionEndpoint>,
    session: &mut SessionState,
) {
    if session.is_some() {
        return;
    }
    emit(&Event::SessionRequested {
        uid: spawn.uid,
        gid: spawn.gid,
    });
    *session = SessionState::Starting(ActiveSession {
        connection: id,
        uid: spawn.uid,
        username: spawn.username.clone(),
        endpoint,
        swap: swap_gate::SwapGate::new(),
        desktops: desktops::Desktops::new(),
        pending: None,
        orphaned: false,
    });
}

impl HalmasuitState {
    /// Retire every initrd-owned scene and input reference before rootfs admission.
    fn retire_initrd_scene(&mut self, rootfs_greeter_uid: u32) -> io::Result<()> {
        // The initrd prompt can still be connected when seat readiness arrives.
        // Revoke its seat and scene before accepting rootfs clients or painting
        // another frame. Client destruction callbacks are asynchronous.
        let retired_toplevel = self.foreground_toplevel.is_some();
        let retired_layers: usize = self
            .outputs
            .iter()
            .map(|output| layer_map_for_output(output).layers().count())
            .sum();
        self.clear_scene_input();
        if let Some(toplevel) = self.foreground_toplevel.take() {
            for output in &self.outputs {
                smithay::desktop::utils::output_update(output, None, toplevel.wl_surface());
            }
        }
        self.in_initramfs = false;
        self.greeter_uid = rootfs_greeter_uid;
        self.cursor_status = CursorImageStatus::Hidden;
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.set_cursor_status(CursorImageStatus::Hidden);
        }
        self.switch_layers();
        self.revoke_stale_clients(swap_gate::SwapAction::None);
        let mapped_layers: usize = self
            .outputs
            .iter()
            .map(|output| layer_map_for_output(output).layers().count())
            .sum();
        let keyboard_focused = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .is_some();
        let pointer_focused = self
            .seat
            .get_pointer()
            .and_then(|pointer| pointer.current_focus())
            .is_some();
        let backend = self.display_handle.backend_handle();
        let mut client_ids = Vec::new();
        backend.with_all_clients(|id| client_ids.push(id));
        let active_clients = client_ids
            .into_iter()
            .filter(|id| {
                backend.get_client_data(id.clone()).is_ok_and(|data| {
                    data.downcast_ref::<ClientState>()
                        .is_some_and(|client| self.active_client(client))
                })
            })
            .count();
        if self.foreground_toplevel.is_some()
            || mapped_layers != 0
            || keyboard_focused
            || pointer_focused
            || active_clients != 0
            || !matches!(self.cursor_status, CursorImageStatus::Hidden)
        {
            return Err(io::Error::other(
                "post-pivot scene or focus authority remains",
            ));
        }
        tracing::info!(
            mapped_layers,
            keyboard_focused,
            pointer_focused,
            active_clients,
            retired_toplevel,
            retired_layers,
            "PIVOT_SCENE_CLEARED"
        );
        if let Some(backend) = self.drm_backend.as_mut() {
            backend.render_layer_elements(None, HALMASUIT_BRAND_CLEAR)?;
        }
        Ok(())
    }
}

/// Switch the live renderer to the rootfs seat. Credential and identity
/// failures are fatal. Listener, input and greeter failures degrade in place.
fn run_post_pivot_setup(state: &mut HalmasuitState, compositor_uid: Option<u32>) -> io::Result<()> {
    audit_renderer()?;
    // The capability-free root prompt needed other-write in the initrd.
    // Restrict the socket before authorizing the greeter instead of uid 0.
    std::fs::set_permissions(
        "/run/halmasuit/wayland-0",
        std::os::unix::fs::PermissionsExt::from_mode(0o660),
    )?;
    let rootfs_greeter_uid = greeter_uid_from_env(compositor_uid)?;
    state.retire_initrd_scene(rootfs_greeter_uid)?;
    emit_phase(Phase::RootfsReady);
    #[cfg(feature = "seat-lab")]
    state.switching.playback.load_providers();
    state.check_vt_keyboard("rootfs");
    state.show_greeter_wallpaper();
    if let Some(backend) = state.drm_backend.as_mut() {
        backend.set_in_initramfs(false);
    }

    let mut step_errors: Vec<String> = Vec::new();

    // The rootfs identity was installed before the outgoing scene retired.
    match setup_greetd_listener(&state.loop_handle, state.greeter_uid) {
        Ok((token, pam_service)) => {
            state.greetd_listener_token = Some(token);
            state.pam_service = pam_service;
        }
        Err(e) => {
            tracing::error!(error = %e, "post-pivot: setup_greetd_listener failed");
            step_errors.push(format!("setup_greetd_listener: {e}"));
        }
    }

    // Keep the prompt's input context and its keyboard descriptors.
    // Only attach a context here if the initramfs had none.
    if state.vt_released {
        // The rootfs opener can now provide fresh descriptors on acquire.
        state.suspended_input.clear();
    } else if state.libinput.is_none() {
        step_errors.extend(setup_post_pivot_input(state));
    }
    // Start watching for late devices, including keyd's virtual keyboard.
    if let Some(direct) = state.libinput.as_mut().filter(|d| d.hotplug.is_none())
        && let Err(e) = start_input_hotplug(&state.loop_handle, direct)
    {
        tracing::error!(error = %e, "post-pivot: input hotplug watch failed to start");
        step_errors.push(format!("post-pivot start_input_hotplug: {e}"));
    }

    state.greeter_swap = swap_gate::GreeterSwapGate::new();
    if let Err(e) = state.spawn_greeter(true) {
        tracing::error!(error = %e, "post-pivot: could not request greeter");
        step_errors.push(format!("spawn_greeter: {e}"));
    }

    // Subscribe once the rootfs bus replaces the initrd bus.
    spawn_bus_servers(state);
    spawn_prepare_for_shutdown_watcher(&state.loop_handle);
    state.watch_system_lock();

    if !step_errors.is_empty() {
        tracing::error!(
            errors = ?step_errors,
            "post-pivot setup completed in DEGRADED state"
        );
    }

    // A boot SIGTERM can be ready in the same dispatch as the timer.
    // Let the signal source consume it before accepting genuine stops.
    state
        .loop_handle
        .insert_idle(|state| state.shutdown_armed = true);
    Ok(())
}

/// The rootfs bus socket can accept connections well before the daemon
/// is ready to authenticate them. Keep that wait off the render thread.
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

/// Post-pivot libinput fallback when the initramfs had no input context.
/// Return any errors for the caller's degraded-state report.
fn setup_post_pivot_input(state: &mut HalmasuitState) -> Vec<String> {
    let mut errs: Vec<String> = Vec::new();
    match setup_libinput_direct(&state.loop_handle, Vec::new()) {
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

/// The synchronous libinput callback consumes only the descriptor staged
/// for this path. It never opens a node or waits on the device service.
struct DirectInputInterface {
    held: Rc<RefCell<input_hotplug::HeldDevices>>,
}

impl smithay::reexports::input::LibinputInterface for DirectInputInterface {
    fn open_restricted(&mut self, path: &Path, _flags: i32) -> Result<OwnedFd, i32> {
        self.held.borrow_mut().take(path)
    }

    fn close_restricted(&mut self, fd: std::os::fd::OwnedFd) {
        if let Some(parked) = &mut self.held.borrow_mut().suspending {
            parked.push(fd);
            return;
        }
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

impl HalmasuitState {
    fn suspend_vt_input(&mut self) {
        self.vt_released = true;
        self.release_seat();
        if let Some(direct) = self.libinput.take() {
            // Retire in-flight opener replies, timers and the entire
            // libinput context, including any deferred gesture events.
            direct.unregister(&self.loop_handle);
            if self.in_initramfs {
                direct.held.borrow_mut().suspending = Some(Vec::new());
                direct.context.suspend();
                self.suspended_input = direct
                    .held
                    .borrow_mut()
                    .suspending
                    .take()
                    .unwrap_or_default();
            }
        }
    }

    fn resume_vt_input(&mut self) -> io::Result<()> {
        if self.shutting_down && self.kernel_log.is_none() {
            return Ok(());
        }
        let mut initial = std::mem::take(&mut self.suspended_input);
        initial.retain(input_hotplug::discard_pending);
        let mut direct = setup_libinput_direct(&self.loop_handle, initial)?;
        // The usual asynchronous rescan requests fresh seat-checked
        // descriptors. No synchronous opens or stale hotplug replies.
        if !self.in_initramfs
            && let Err(error) = start_input_hotplug(&self.loop_handle, &mut direct)
        {
            self.loop_handle.remove(direct.token);
            return Err(error);
        }
        self.libinput = Some(direct);
        Ok(())
    }
}

/// The libinput context and the handles removed by graceful_shutdown.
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

impl DirectInput {
    fn unregister(&self, handle: &LoopHandle<'static, HalmasuitState>) {
        if let Some(token) = self.hotplug {
            handle.remove(token);
        }
        handle.remove(self.token);
    }
}

/// Attach the startup devices before dispatch so the initramfs password
/// prompt has keyboard input even when the opener service is unavailable.
fn setup_libinput_direct(
    loop_handle: &LoopHandle<'static, HalmasuitState>,
    initial: Vec<OwnedFd>,
) -> io::Result<DirectInput> {
    let held = Rc::new(RefCell::new(input_hotplug::HeldDevices::default()));
    let mut libinput = smithay::reexports::input::Libinput::new_from_path(DirectInputInterface {
        held: Rc::clone(&held),
    });
    input_hotplug::enumerate(&mut libinput, &held, initial);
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

/// Both deployments inherit the greeter group from the setgid runtime
/// directory. If the unit supplies its numeric gid, verify the inheritance
/// without requiring the renderer to change socket ownership.
fn check_wayland_group_gid(path: &Path) -> io::Result<()> {
    if let Ok(value) = std::env::var("HALMASUIT_WAYLAND_GROUP_GID") {
        let gid = value.parse::<u32>().map_err(io::Error::other)?;
        if std::fs::metadata(path)?.gid() != gid {
            return Err(io::Error::other(format!(
                "{} did not inherit greeter gid {gid}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Bind the greetd socket, register it as a calloop source, and emit
/// `Phase::GreetdReady`. Returns the registration token (held by
/// `HalmasuitState` so the source lives for the compositor's lifetime)
/// and PAM service name.
fn setup_greetd_listener(
    loop_handle: &LoopHandle<'static, HalmasuitState>,
    greeter_uid: u32,
) -> io::Result<(RegistrationToken, String)> {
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
    check_wayland_group_gid(&greetd_path)?;
    tracing::info!(socket = ?greetd_path, "greetd socket bound");

    let pam_service = pam_service_from_env();
    tracing::info!(uid = greeter_uid, service = %pam_service, "greeter auth configured");

    let token = loop_handle
        .insert_source(
            Generic::new(greetd_listener, Interest::READ, CalloopMode::Level),
            handle_listener_ready,
        )
        .map_err(io::Error::other)?;

    emit_phase(Phase::GreetdReady);

    Ok((token, pam_service))
}

/// Only an unprivileged dev launch with no configured compositor UID
/// may default to its own uid. A malformed setting is always fatal.
fn greeter_uid_from_env(compositor_uid: Option<u32>) -> io::Result<u32> {
    let uid = match std::env::var("HALMASUIT_GREETER_UID") {
        Ok(raw) => raw.parse::<u32>().map_err(|e| {
            io::Error::other(format!("HALMASUIT_GREETER_UID is not a valid u32: {e}"))
        })?,
        Err(std::env::VarError::NotPresent)
            if compositor_uid.is_none() && !nix::unistd::geteuid().is_root() =>
        {
            nix::unistd::getuid().as_raw()
        }
        Err(e) => return Err(io::Error::other(format!("HALMASUIT_GREETER_UID: {e}"))),
    };
    if matches!(uid, 0 | u32::MAX) {
        return Err(io::Error::other(format!(
            "invalid HALMASUIT_GREETER_UID={uid}"
        )));
    }
    Ok(uid)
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

/// A successful queue is the recovery signal. Static scenes may legitimately
/// stop queuing; an observed render error still needs a successful successor.
/// A continuous scene must keep queuing while its output is active.
#[derive(Default)]
struct RenderHealth {
    last_frames: Option<u64>,
    stalled_since: Option<Instant>,
    failed_frames: Option<u64>,
}

impl RenderHealth {
    fn failed(&mut self, now: Instant, frames: u64) {
        self.failed_frames = Some(frames);
        self.stalled_since.get_or_insert(now);
    }

    fn should_ping(
        &mut self,
        now: Instant,
        frames: u64,
        continuous: bool,
        vt_released: bool,
        grace: Duration,
    ) -> bool {
        // DRM page flips can fail while another VT owns the device. The
        // renderer has no scanout obligation until we reacquire it; the
        // calloop timer still detects a frozen process during that time.
        if vt_released {
            *self = Self::default();
            return true;
        }
        let advanced = self.last_frames.is_some_and(|last| last != frames);
        self.last_frames = Some(frames);
        let recovered = self.failed_frames.is_some_and(|failed| failed != frames);
        if recovered || (advanced && self.failed_frames.is_none()) {
            self.stalled_since = None;
            self.failed_frames = None;
        } else if continuous || self.stalled_since.is_some() {
            self.stalled_since.get_or_insert(now);
        }
        self.stalled_since
            .is_none_or(|since| now.saturating_duration_since(since) < grace)
    }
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

/// How long a plain-stop exit waits for the session client (the nested
/// session compositor) to disconnect after we ask its toplevel to close,
/// before dropping the Wayland socket anyway. Generous enough for a
/// healthy nested compositor to process `xdg_toplevel.close` and exit
/// (observed well under 1 s), bounded so a wedged client cannot hold our
/// exit past systemd's stop timeout.
const GRACEFUL_SESSION_CLOSE_GRACE: Duration = Duration::from_secs(2);

fn compositor_uid_from_env() -> io::Result<Option<u32>> {
    compositor_id_from_env("HALMASUIT_COMPOSITOR_UID")
}

fn compositor_id_from_env(key: &str) -> io::Result<Option<u32>> {
    match std::env::var(key) {
        Ok(raw) => raw
            .parse()
            .map(Some)
            .map_err(|e| io::Error::other(format!("invalid {key}={raw:?}: {e}"))),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(io::Error::other(format!("{key}: {e}"))),
    }
}

/// A partial bootstrap environment must never select the developer path.
fn audit_renderer() -> io::Result<()> {
    let renderer = match (
        std::env::var_os("HALMASUIT_BOOTSTRAPPED").as_deref(),
        compositor_uid_from_env()?,
        compositor_id_from_env("HALMASUIT_COMPOSITOR_GID")?,
    ) {
        (Some(marker), Some(uid), Some(gid)) if marker == "1" => {
            task_caps::Renderer::Bootstrapped { uid, gid }
        }
        (None, None, None) => task_caps::Renderer::Development,
        _ => {
            return Err(io::Error::other(
                "expected HALMASUIT_BOOTSTRAPPED=1 with HALMASUIT_COMPOSITOR_UID \
                 and HALMASUIT_COMPOSITOR_GID",
            ));
        }
    };
    task_caps::audit_all_tasks(renderer)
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

/// Epic #47 R2 graceful shutdown.
///
/// Release the greeter lease, composite wallpaper-only (no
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

    state.retire_greeter();
    // Allow the nested EGL client to finish its swap and process close.
    // Only the broker owns session lifecycle and reaping.
    state.begin_graceful_session_close();
    if let Some(session) = state.session.as_mut() {
        session.endpoint = None;
    }
    for login in state.switching.parked.values_mut() {
        login.endpoint = None;
    }
    for cs in state.connections.values_mut() {
        cs.endpoint = None;
    }
    // Drop the foreground toplevel reference so the wallpaper plane
    // composites alone. The session leader's lifecycle is the broker's
    // problem (it's the sole reaper); we just stop showing the
    // surface.
    state.set_keyboard_focus(None);
    if let Some(toplevel) = state.foreground_toplevel.take() {
        state.finish_shutdown_callbacks(toplevel.wl_surface());
        for output in &state.outputs {
            smithay::desktop::utils::output_update(output, None, toplevel.wl_surface());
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
            state
                .render_health
                .failed(Instant::now(), backend.frame_counter());
            tracing::warn!(error = %e, "graceful_shutdown: render_layer_elements failed");
        }
    }

    // R2.2 / R2.3: remove the libinput sources from the calloop loop.
    // halmasuit doesn't need libinput post-shutdown (no input routing
    // to a dying session). With path-based libinput
    // (`setup_libinput_direct`), the device fds are owned by the
    // libinput context — removing the calloop sources stops dispatch
    // and the hotplug watch; dropping the last context handle closes
    // the fds.
    // When enabled, the physical console shortcut remains available.
    if state.kernel_log.is_none()
        && let Some(direct) = state.libinput.take()
    {
        direct.unregister(&state.loop_handle);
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

    // Mark entry separately from the periodic samples so the shutdown
    // tests can identify the start of wallpaper-only rendering.
    let pid = std::process::id();
    let frames = state
        .drm_backend
        .as_ref()
        .map_or(0, drm::DrmBackend::frame_counter);
    write_liveness(&format!(
        "halmasuit-shutdown-liveness pid={pid} frames={frames} init"
    ));
}

/// Keep tracing best-effort when the journal stream closes mid-shutdown.
/// Reporting a write error on the same broken stream can panic and abort
/// the renderer while it still owns the display.
struct ShutdownSafeStderr(std::io::StderrLock<'static>);

impl io::Write for ShutdownSafeStderr {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.0.write(buf);
        // Always claim full success so tracing's `_eprint` path never
        // sees an `Err` and never panics.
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

/// Production stdout goes to /dev/null. Shutdown fixtures direct it to
/// /dev/kmsg so samples survive journald exit and the shutdown pivot.
/// As with tracing, a missing sink must never stop painting.
fn write_liveness(line: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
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
        .spawn(move || zbus::block_on(prepare_for_shutdown_loop(&tx)))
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
/// the next loop turn). The handler forwards the canonical cue name
/// and value to the active wallpaper. Uniform writes generate diagnostic
/// markers, which have no canonical name and cannot trigger another write.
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
        backend.notify_wallpaper_event(event_name, value);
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

/// Drain coalesced SIGCHLD notifications for the renderer's own
/// children. Only the supervisor socket reports greeter exits.
fn reap_zombie_children() {
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    loop {
        match waitpid(None, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) | Err(_) => return,
            Ok(status) => tracing::debug!(?status, "reaped child"),
        }
    }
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

fn send_frame_callbacks(state: &HalmasuitState, output: &Output) {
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
    // Use the same CRTC for a child's frame callback and presentation.
    // The spanning parent remains eligible on whichever output flips first.
    let frame_output = |_: &WlSurface, states: &smithay::wayland::compositor::SurfaceData| {
        Some(desktop::frame_output(states, &state.outputs, output).clone())
    };
    if let Some(toplevel) = state.foreground_toplevel.as_ref() {
        smithay::desktop::utils::send_frames_surface_tree(
            toplevel.wl_surface(),
            output,
            time,
            None,
            frame_output,
        );
    }
}

fn presentation_clock_id() -> u32 {
    u32::try_from(libc::CLOCK_MONOTONIC).expect("CLOCK_MONOTONIC fits u32 on Linux")
}

/// DRM vblank / error handler invoked by the calloop source registered
/// inside `drm::setup_drm_backend` and `drm::setup_drm_direct`. Lifted
/// to a free function so both DRM-bootstrap paths share the exact same
/// per-frame logic (R5 popup cleanup, R2 frame callbacks, R9
/// `wp_presentation_feedback`) — the libseat and direct-open paths
/// differ only in fd acquisition.
fn handle_drm_event(
    event: smithay::backend::drm::DrmEvent,
    meta: &mut Option<smithay::backend::drm::DrmEventMetadata>,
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
                backend.frame_submitted(crtc, *meta).unwrap_or_else(|e| {
                    state
                        .render_health
                        .failed(Instant::now(), backend.frame_counter());
                    tracing::warn!(error = %e, "DRM frame_submitted failed");
                    None
                })
            });
            let Some(output) = flipped else {
                return;
            };
            // The backend scheduled any animation for this head. Deliver
            // callbacks now and collect same-dispatch commits before drawing.
            if !state.shutting_down {
                state.popups.cleanup();
                send_frame_callbacks(state, &output);
            }
        }
        smithay::backend::drm::DrmEvent::Error(e) => {
            let frames = state
                .drm_backend
                .as_ref()
                .map_or(0, drm::DrmBackend::frame_counter);
            state.render_health.failed(Instant::now(), frames);
            if let Some(backend) = &mut state.drm_backend {
                backend.discard_presentations();
            }
            tracing::warn!(error = %e, "DRM device error");
        }
    }
}

// Disarm the actual calloop source while covered. Returning early from
// the callback would still wake the event loop ten times a second.
struct WallpaperTimer {
    token: RegistrationToken,
    enabled: bool,
}

impl WallpaperTimer {
    fn set_enabled<S>(&mut self, handle: &LoopHandle<'_, S>, enabled: bool) -> io::Result<()> {
        if enabled != self.enabled {
            if enabled {
                handle.enable(&self.token)
            } else {
                handle.disable(&self.token)
            }
            .map_err(io::Error::other)?;
            self.enabled = enabled;
        }
        Ok(())
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "main() is the wiring point — splitting smithay+greetd+calloop \
              setup into helpers obscures the sequential boot story without \
              meaningfully helping reviewers"
)]
fn main() -> io::Result<()> {
    // A creator command never adopts bootstrap descriptors or starts the server.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("backdrop")) {
        #[cfg(feature = "backdrop")]
        {
            if let Err(error) = backdrop::run() {
                eprintln!("halmasuit backdrop: {error}");
                std::process::exit(1);
            }
            return Ok(());
        }
        #[cfg(not(feature = "backdrop"))]
        return Err(io::Error::other("this build lacks the backdrop feature"));
    }

    // SAFETY: first operation on the server path. No other code owns seat fds.
    #[expect(
        unsafe_code,
        reason = "exclusive adoption of the bootstrap manifest at process entry"
    )]
    unsafe {
        halmasuit::seat_fds::capture()?;
    }
    // Check the inherited credentials before even the preview path loads graphics.
    audit_renderer()?;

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
    // the DBus and watcher threads later). New threads inherit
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
    vt_switch::block_vt_signals()?;
    let home_vt = vt_switch::HomeVt::from_env()?;

    // Epic #71 R-honest.8: reset the systemd watchdog clock as early as
    // possible (the watchdog starts counting at exec, but DRM/EGL/GBM
    // bring-up before the event loop's first ping can take >10s). The
    // loop-driven timer below takes over once we're running.
    notify_systemd_watchdog();

    let compositor_uid = compositor_uid_from_env()?;
    let initial_input = input_hotplug::inherited()?;
    let kernel_log = kernel_log::KernelLog::inherited().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "kernel log shortcut unavailable");
        None
    });

    // Detect an initramfs launch once. Defer greetd and greeter startup
    // until rootfs systemd publishes seat readiness in the shared /run.
    let in_initramfs = context::is_initramfs();
    if in_initramfs {
        context::set_argv0_marker();
        emit_phase(Phase::InitramfsInit);
    }

    // Claim inherited devices before driver initialization. Only unmanaged
    // dev launches do their own discovery or use the no-DRM bypass.
    let drm_devices = halmasuit::seat_drm::for_renderer()?;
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

    let video_wallpaper = matches!(
        wallpaper_config,
        Some(wallpaper::WallpaperConfig::Video { .. })
    );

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
            Some(crate::wallpaper::WallpaperConfig::Hexrain { .. }) => "hexrain",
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

    // The dev/test bypass gets a synthetic output. Both production
    // deployments build the backend on bootstrap's original descriptors.
    let (drm_backend, drm_token, outputs, libinput) = if let Some(devices) = drm_devices {
        let (backend, token, real_outputs) =
            drm::setup_drm_direct(devices, &loop_handle, handle_drm_event, wallpaper_config)?;
        // One wl_output global per connector (extended multi-output).
        for output in &real_outputs {
            output.create_global::<HalmasuitState>(&display_handle);
        }
        emit_phase(Phase::DrmMasterAcquired);
        // Initramfs needs input for the interactive LUKS prompt. It starts
        // the hotplug watch later, after switch-root.
        let libinput = if in_initramfs {
            // Graceful: a libinput-context failure must not fail the boot
            // (the non-interactive `--passphrase-from` auto-unlock path
            // needs no input). Zero devices is already logged + non-fatal.
            match setup_libinput_direct(&loop_handle, initial_input) {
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
            let mut direct = setup_libinput_direct(&loop_handle, initial_input)?;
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
        drop(initial_input);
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

    smithay::wayland::pointer_warp::PointerWarpManager::new::<HalmasuitState>(&display_handle);

    // DRM timestamps and the fallback clock share this absolute epoch.
    refresh::register(&display_handle);
    let presentation_state = smithay::wayland::presentation::PresentationState::new::<HalmasuitState>(
        &display_handle,
        presentation_clock_id(),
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

    // The boot prompt and greeter keep the stable name. The setgid
    // runtime directory supplies the greeter group in both deployments.
    let xdg_runtime_dir =
        std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/run/halmasuit".into());
    let abs_socket_path = PathBuf::from(xdg_runtime_dir).join(&socket_path);
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(if in_initramfs { 0o666 } else { 0o660 });
        std::fs::set_permissions(&abs_socket_path, perms)
            .map_err(|e| io::Error::other(format!("chmod {}: {e}", abs_socket_path.display())))?;
        check_wayland_group_gid(&abs_socket_path)?;
    }

    loop_handle
        .insert_source(socket, |stream, (), state| {
            WaylandListener::Greeter.accept(stream, state);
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
            if matches!(sig, Signal::SIGINT | Signal::SIGTERM) {
                // Sample before any shutdown handling can restore the VT.
                // This is the mode at dispatch, not proof of what generated
                // the signal. Log only signalfd metadata, never its payload.
                let (mode, errno) = match state
                    .vt
                    .as_ref()
                    .map(vt_switch::VtController::keyboard_mode)
                {
                    Some(Ok(mode)) => (Some(mode), None),
                    Some(Err(error)) => (None, error.raw_os_error()),
                    None => (None, None),
                };
                tracing::info!(
                    target: "halmasuit::stop_signal",
                    signal = ?sig,
                    ssi_code = event.code(),
                    ssi_pid = event.pid(),
                    ssi_uid = event.uid(),
                    vt_controller = state.vt.is_some(),
                    vt_keyboard_mode = mode,
                    vt_keyboard_errno = errno,
                    shutdown_armed = state.shutdown_armed,
                    shutting_down = state.shutting_down,
                    "stop signal received"
                );
            }
            match sig {
                // Console VINTR can race a VT reset. A signal already pending
                // at repair is still a terminal interrupt. Keep explicit
                // kill -INT and systemd SIGTERM on the normal stop path.
                Signal::SIGINT if state.vt.is_some() && event.code() == libc::SI_KERNEL => {
                    tracing::warn!("ignoring kernel SIGINT on compositor VT");
                    state.check_vt_keyboard("kernel-sigint");
                }
                Signal::SIGCHLD => reap_zombie_children(),
                // The controlling tty can hang up even during bootstrap.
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
    // VT_RELDISP(ackacq). Both act on the retained VT controller; no-op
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

    // K_OFF suppresses the kernel switch chord. Only arm VT_PROCESS
    // and mute once both the signalfd and libinput can handle switching.
    let vt = home_vt.filter(|_| libinput.is_some()).and_then(|home| {
        home.start()
            .inspect_err(|e| tracing::warn!(error = %e, "VT keyboard and switching unavailable"))
            .ok()
    });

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
                state.check_vt_keyboard("maintenance");
                TimeoutAction::ToDuration(Duration::from_secs(1))
            },
        )
        .map_err(|e| io::Error::other(format!("insert popup-cleanup timer: {e}")))?;

    // Sample throughout an instrumented run, independently of signal
    // delivery. The pivot tests use 25 ms to catch the short interval
    // before kernel halt. Production leaves this timer disabled.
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
                    write_liveness(&format!(
                        "halmasuit-shutdown-liveness pid={pid} frames={frames} shutdown_flips={flips}"
                    ));
                    TimeoutAction::ToDuration(interval)
                },
            )
            .map_err(|e| io::Error::other(format!("insert liveness timer: {e}")))?;
    }

    // Forward lifecycle events as early as possible. Earlier events
    // are not replayed. The engine supplies its own visual boot cue.
    spawn_wallpaper_event_consumer(&loop_handle);

    // greetd socket setup. Production: NixOS module sets
    // HALMASUIT_GREETD_SOCKET to `/run/halmasuit/greetd.sock` and
    // HALMASUIT_GREETER_UID to the greeter system user's uid.
    // Unprivileged dev launches default to XDG_RUNTIME_DIR and
    // the running user's uid.
    //
    // The initramfs LUKS prompt runs as root. Post-pivot setup
    // replaces that identity before registering the greetd listener.
    let (greetd_listener_token, greeter_uid, pam_service) = if in_initramfs {
        (None, 0_u32, String::new())
    } else {
        let uid = greeter_uid_from_env(compositor_uid)?;
        let (token, svc) = setup_greetd_listener(&loop_handle, uid)?;
        (Some(token), uid, svc)
    };

    // Input and xdg configuration cover the same desktop.
    let desktop = desktop::Desktop::new(&outputs);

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
        cursor_status: CursorImageStatus::default_named(),
        frame_pending: false,
        render_health: RenderHealth::default(),
        vt_released: false,
        suspended_input: Vec::new(),
        desktop,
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
        libinput,
        loop_handle: loop_handle.clone(),
        connections: HashMap::new(),
        next_conn_id: 0,
        pam_service,
        broker_socket: broker_socket_path_from_env(),
        greeter_uid,
        shutdown_armed: !in_initramfs,
        // Drives the LUKS-prompt windowing/emit path in `new_toplevel`.
        in_initramfs,
        // Epic #71 R3.1: overlay starts closed. Toggled by chord.
        intercepted_keys: std::collections::HashSet::new(),
        overlay: None,
        kernel_log,
        vt,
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
        greeter: None,
        session: SessionState::Greeter,
        switching: switching::Switching::configured(),
        greeter_swap: swap_gate::GreeterSwapGate::new(),
        start_time: std::time::Instant::now(),
    };

    // VT_ACTIVATE is asynchronous and may also fail. Wait for a
    // confirmed acquire if startup didn't bring the home VT forward.
    if state.vt.as_ref().is_some_and(|vt| !vt.is_foreground()) {
        state.suspend_vt_input();
    }

    // Epic #71 R-honest.1: share the Compositor1 observability frame
    // counter into the render backend so `GetFrameCounter` (DBus)
    // observes the live render count — one Arc,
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

    // Include driver and recorder threads in the startup check. Keep the
    // rootfs phase after GreetdReady and the dev event stream unchanged.
    if compositor_uid.is_some() {
        audit_renderer()?;
        emit_phase(Phase::Deprivileged);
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
    // to the per-vblank render loop (each flip schedules only its
    // own output), so animated shader/video wallpapers advance at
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
    // animation rate. Re-registering an overdue timer fires it once.
    let mut wallpaper_timer = if wallpaper_needs_tick {
        let wallpaper_tick = calloop::timer::Timer::immediate();
        // Epic #42 R3 diagnostic: tick counter + timer-start instant for
        // the 100-tick heartbeat. Wraps in u64; production won't reach the
        // wrap point this side of decades of continuous uptime.
        let mut tick_count: u64 = 0;
        let timer_start = std::time::Instant::now();
        let token = loop_handle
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
                        let foreground = state
                            .foreground_toplevel
                            .as_ref()
                            .filter(|_| !state.shutting_down)
                            .map(ToplevelSurface::wl_surface);
                        if action == drm::WallpaperTickAction::RenderAndSwapped {
                            // A fallback swap renders immediately. Keep its
                            // failure visible to watchdog health even if the
                            // replacement wallpaper is static afterward.
                            if let Err(e) =
                                backend.render_layer_elements(foreground, HALMASUIT_BRAND_CLEAR)
                            {
                                state
                                    .render_health
                                    .failed(Instant::now(), backend.frame_counter());
                                tracing::warn!(error = %e, "wallpaper fallback render failed");
                            }
                        } else {
                            backend.recover_wallpaper(action, foreground, HALMASUIT_BRAND_CLEAR);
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
        Some(WallpaperTimer {
            token,
            enabled: true,
        })
    } else {
        None
    };

    // Epic #71 R-honest.8: systemd watchdog at WatchdogSec/2. The
    // calloop timer detects a hung event loop; RenderHealth also withholds
    // pings when a required render stops making progress. Static scenes
    // can idle indefinitely after a healthy frame. Disabled when the
    // unit sets no WatchdogSec. Shutdown wallpaper continues to ping
    // while it paints, preserving the SurviveFinalKillSignal window.
    if let Some(interval) = watchdog_interval() {
        let watchdog_tick = calloop::timer::Timer::immediate();
        loop_handle
            .insert_source(
                watchdog_tick,
                move |_deadline, &mut (), state: &mut HalmasuitState| {
                    let backend = state.drm_backend.as_ref();
                    let frames = backend.map_or(0, drm::DrmBackend::frame_counter);
                    let continuous = !state.vt_released
                        && backend.is_some_and(|b| b.wallpaper_tick_needed(false));
                    if state.render_health.should_ping(
                        Instant::now(),
                        frames,
                        continuous,
                        state.vt_released,
                        interval,
                    ) {
                        notify_systemd_watchdog();
                    } else {
                        tracing::error!(frames, "render health stalled; withholding watchdog ping");
                    }
                    calloop::timer::TimeoutAction::ToDuration(interval)
                },
            )
            .map_err(|e| io::Error::other(format!("insert watchdog tick timer: {e}")))?;
    }

    if !in_initramfs {
        #[cfg(feature = "seat-lab")]
        state.switching.playback.load_providers();
        state.show_greeter_wallpaper();
        if let Err(e) = state.spawn_greeter(true) {
            tracing::error!(error = %e, "could not request initial greeter");
        }
        spawn_bus_servers(&state);
        spawn_prepare_for_shutdown_watcher(&loop_handle);
        state.watch_system_lock();
    }

    // Disk unlock can take arbitrarily long. Check the shared marker
    // once per tick while input and page flips continue on this loop.
    if in_initramfs {
        let interval = Duration::from_secs(1);
        let mut boot_ending = false;
        loop_handle
            .insert_source(
                Timer::from_duration(interval),
                move |_deadline, (), state: &mut HalmasuitState| {
                    // The outer dispatch loop recovers from panics. Never
                    // resume dispatch after a partial pivot or failed audit.
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // The early marker is cosmetic. Missing it falls
                        // back to rootfs setup and cannot block boot.
                        if !boot_ending
                            && std::path::Path::new("/run/halmasuit-boot-ending").is_file()
                        {
                            boot_ending = true;
                            tracing::info!("boot ending, targeting locked wallpaper");
                            if let Some(backend) = &mut state.drm_backend {
                                backend.set_wallpaper_phase(wallpaper::Phase::Greeter);
                            }
                        }
                        if !context::seat_ready()? {
                            return Ok(TimeoutAction::ToDuration(interval));
                        }
                        run_post_pivot_setup(state, compositor_uid)?;
                        Ok(TimeoutAction::Drop)
                    }))
                    .unwrap_or_else(|_| Err(io::Error::other("post-pivot setup panicked")))
                    .unwrap_or_else(|e| {
                        tracing::error!(error = %e, "fatal post-pivot setup failure");
                        std::process::exit(1);
                    })
                },
            )
            .map_err(|e| io::Error::other(format!("insert pivot-poll timer: {e}")))?;
    }

    // Wait for a source or a deadline, then flush any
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
    let mut closing: Option<(Vec<ClientId>, Instant)> = None;
    let mut pull = None;
    loop {
        run_loop_iteration(&mut consecutive_errors, || {
            let now = Instant::now();
            let timeout = [
                state
                    .drm_backend
                    .as_ref()
                    .and_then(drm::DrmBackend::next_animation),
                state
                    .lock_retry()
                    .map(|at| at.saturating_duration_since(now)),
                pull.map(|at: Instant| at.saturating_duration_since(now)),
                closing
                    .as_ref()
                    .map(|(_, at)| at.saturating_duration_since(now)),
                (state.overlay == Some(Overlay::Kernel)).then_some(Duration::from_millis(150)),
            ]
            .into_iter()
            .flatten()
            .min();
            event_loop
                .dispatch(timeout, &mut state)
                .map_err(io::Error::other)?;
            #[cfg(feature = "seat-lab")]
            {
                state.advance_playback();
                if state.switching.playback.release_vt && !state.switching.playback.closing() {
                    state.switching.playback.release_vt = false;
                    state.release_home_vt();
                }
            }
            state.advance_lock();
            if state.overlay == Some(Overlay::Kernel) {
                state.refresh_kernel_log(false);
            }
            // Deliver input and completed frame callbacks before potentially
            // expensive GPU work. Rendering may release buffers or finish
            // feedback, so flush those events again before sleeping.
            state
                .display_handle
                .flush_clients()
                .map_err(io::Error::other)?;
            if matches!(state.session, SessionState::Starting(_))
                && !state.vt_released
                && !state.shutting_down
                && let Some(backend) = &mut state.drm_backend
            {
                backend.prime_wallpaper_target();
            }
            pull = state.dispatch_wallpaper();
            state.repaint();
            // Coverage is known only after composing. Pulls have their own
            // fd and fence deadlines, so they never need the stall timer.
            if let (Some(timer), Some(backend)) = (&mut wallpaper_timer, &state.drm_backend) {
                timer.set_enabled(&loop_handle, backend.wallpaper_tick_needed(video_wallpaper))?;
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
            if let Some((clients, deadline)) = &closing {
                let backend = state.display_handle.backend_handle();
                if clients
                    .iter()
                    .all(|id| backend.get_client_data(id.clone()).is_err())
                {
                    tracing::info!("session Wayland client disconnected after close");
                    break;
                }
                if Instant::now() >= *deadline {
                    tracing::warn!("session Wayland client still connected at close deadline");
                    break;
                }
            } else if let Some(clients) = state.begin_graceful_session_close() {
                closing = Some((clients, Instant::now() + GRACEFUL_SESSION_CLOSE_GRACE));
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
    fn watchdog_requires_render_progress_when_continuous() {
        let start = Instant::now();
        let grace = Duration::from_secs(10);
        let mut health = RenderHealth::default();
        assert!(health.should_ping(start, 1, true, false, grace));
        assert!(health.should_ping(start + Duration::from_secs(5), 1, true, false, grace));
        assert!(!health.should_ping(start + grace, 1, true, false, grace));
        assert!(health.should_ping(
            start + grace + Duration::from_secs(1),
            2,
            true,
            false,
            grace
        ));
        assert!(health.should_ping(start + grace * 2, 2, false, false, grace));
    }

    #[test]
    fn watchdog_recovers_only_after_successful_render() {
        let start = Instant::now();
        let grace = Duration::from_secs(10);
        let mut health = RenderHealth::default();
        assert!(health.should_ping(start, 1, false, false, grace));
        health.failed(start + Duration::from_secs(1), 1);
        assert!(health.should_ping(start + Duration::from_secs(2), 1, false, false, grace));
        assert!(!health.should_ping(start + Duration::from_secs(11), 1, false, false, grace));
        // A different output may still queue frames while one fails.
        health.failed(start + Duration::from_secs(12), 2);
        assert!(!health.should_ping(start + Duration::from_secs(12), 2, false, false, grace));
        assert!(health.should_ping(start + Duration::from_secs(13), 3, false, false, grace));
        health.failed(start + Duration::from_secs(14), 3);
        assert!(health.should_ping(start + Duration::from_secs(15), 4, false, false, grace));
    }

    #[test]
    fn watchdog_ignores_expected_drm_errors_while_vt_is_released() {
        let start = Instant::now();
        let grace = Duration::from_secs(10);
        let mut health = RenderHealth::default();
        health.failed(start, 1);
        assert!(health.should_ping(start + grace, 1, false, true, grace));
        assert!(health.should_ping(start + grace * 2, 1, false, true, grace));
        assert!(health.should_ping(start + grace * 2, 1, true, false, grace));
        assert!(!health.should_ping(start + grace * 3, 1, true, false, grace));
        assert!(health.should_ping(start + grace * 3, 2, true, false, grace));
    }

    const fn login(connection: usize) -> ActiveSession {
        ActiveSession {
            connection,
            uid: 1001,
            username: String::new(),
            endpoint: None,
            swap: swap_gate::SwapGate::new(),
            desktops: desktops::Desktops::new(),
            pending: None,
            orphaned: false,
        }
    }

    #[test]
    fn wallpaper_timer_cancels_a_due_wake_and_rearms_once_on_reveal() {
        let mut events = EventLoop::try_new().unwrap();
        let handle = events.handle();
        let token = handle
            .insert_source(Timer::immediate(), |_, (), ticks: &mut u32| {
                *ticks += 1;
                TimeoutAction::Drop
            })
            .unwrap();
        let mut timer = WallpaperTimer {
            token,
            enabled: true,
        };
        let mut ticks = 0;
        for enabled in [false, false, true, true] {
            timer.set_enabled(&handle, enabled).unwrap();
            events.dispatch(Duration::ZERO, &mut ticks).unwrap();
            assert_eq!(ticks, u32::from(enabled));
        }
    }

    #[test]
    fn wallpaper_requires_both_keys_and_the_visible_generation() {
        let mut seat = SessionState::Starting(login(7));
        let peer = ClientState::accepted(1001, 10, false, seat.as_ref());
        let previous = ClientState::accepted(1001, 11, false, Some(&login(6)));
        let greeter = ClientState::accepted(1001, 12, false, None);
        seat.as_mut().unwrap().swap.session_opened();
        assert!(seat.wallpaper_login(&peer).is_none());
        seat.as_mut().unwrap().swap.session_first_frame();
        assert!(seat.wallpaper_login(&peer).is_none());
        seat.promote().unwrap();
        assert!(seat.wallpaper_login(&peer).is_some());
        assert!(seat.wallpaper_login(&previous).is_none());
        assert!(seat.wallpaper_login(&greeter).is_none());
        seat.as_mut().unwrap().uid = 1002;
        assert!(seat.wallpaper_login(&peer).is_none());
        seat = SessionState::Greeter;
        assert!(seat.wallpaper_login(&peer).is_none());
    }

    #[test]
    fn resume_requires_the_parked_login_and_an_empty_seat() {
        let mut switching = switching::Switching::default();
        let mut seat = SessionState::Greeter;
        switching.parked.insert(7, login(7));
        assert!(!switching.restore(&mut seat, 7));
        let first = switching.parked.get_mut(&7).unwrap();
        first.swap.session_opened();
        first.swap.session_first_frame();
        let peer = ClientState::accepted(1001, 10, false, Some(first));
        assert!(!peer.owns_foreground(&seat, false, 999));
        assert!(!switching.restore(&mut seat, 8));
        seat = SessionState::Starting(login(9));
        assert!(!switching.restore(&mut seat, 7));
        assert_eq!(seat.as_ref().unwrap().connection, 9);
        seat = SessionState::Greeter;
        assert!(switching.restore(&mut seat, 7));
        assert!(seat.promote().is_some());
        assert!(peer.owns_foreground(&seat, false, 999));
        assert!(seat.take_gate_for(7).is_some());
        assert!(!switching.restore(&mut seat, 7));
    }

    #[test]
    fn focus_tracks_the_visible_principal_across_login_and_logout() {
        let mut session = SessionState::Starting(login(1));
        let greeter = ClientState::accepted(999, 10, false, None);
        let user = ClientState::accepted(1001, 11, false, session.as_ref());
        // Even a mapped session keeps input with the greeter until open.
        let gate = &mut session.as_mut().unwrap().swap;
        assert_eq!(gate.session_first_frame(), swap_gate::SwapAction::None);
        assert!(session.promote().is_none());
        assert!(greeter.owns_foreground(&session, false, 999));
        assert!(!user.owns_foreground(&session, false, 999));

        let gate = &mut session.as_mut().unwrap().swap;
        assert_eq!(gate.session_opened(), swap_gate::SwapAction::Swap);
        assert!(session.promote().is_some());
        assert!(!greeter.owns_foreground(&session, false, 999));
        assert!(user.owns_foreground(&session, false, 999));
        assert!(session.take_gate_for(2).is_none());
        assert!(user.owns_foreground(&session, false, 999));

        let mut gate = session.take_gate_for(1).unwrap();
        assert_eq!(gate.session_client_gone(), swap_gate::SwapAction::Revert);
        assert!(session.take_gate_for(1).is_none());
        assert!(greeter.owns_foreground(&session, false, 999));
        assert!(!user.owns_foreground(&session, false, 1001));
        assert!(!user.owns_foreground(&SessionState::Visible(login(2)), false, 999));
        let mut other = login(1);
        other.uid = 1002;
        assert!(!user.owns_foreground(&SessionState::Visible(other), false, 999));
    }

    #[test]
    fn orphaned_primary_reserves_login_until_broker_teardown() {
        let mut seat = SessionState::Visible(login(7));
        let peer = ClientState::accepted(1001, 11, false, seat.as_ref());
        seat.as_mut().unwrap().swap.session_opened();
        seat.as_mut().unwrap().swap.session_first_frame();
        seat.as_mut().unwrap().orphaned = true;
        assert!(seat.is_some());
        assert_eq!(seat.foreground(), Foreground::Greeter);
        assert!(!peer.owns_foreground(&seat, false, 999));
        assert!(seat.take_gate_for(8).is_none());
        assert!(seat.is_some());
        assert_eq!(
            seat.take_gate_for(7).unwrap().session_ended(),
            swap_gate::SwapAction::Revert
        );
        assert!(seat.is_none());
    }

    #[test]
    fn orphaned_parked_login_cannot_be_restored() {
        let mut switching = switching::Switching::default();
        let mut login = login(7);
        login.swap.session_opened();
        login.swap.session_first_frame();
        login.orphaned = true;
        switching.parked.insert(7, login);
        let mut seat = SessionState::Greeter;
        assert!(!switching.restore(&mut seat, 7));
        assert!(seat.is_none());
        assert!(switching.parked.contains_key(&7));
    }

    #[test]
    fn prompt_expires_at_pivot_and_rootfs_uses_the_configured_uid() {
        let session = SessionState::Greeter;
        let prompt = ClientState::accepted(0, 10, true, None);
        assert!(prompt.owns_foreground(&session, true, 0));
        assert!(!prompt.owns_foreground(&session, false, 0));
        let rootfs = ClientState::accepted(1001, 11, false, None);
        assert!(rootfs.owns_foreground(&session, false, 1001));
        assert!(!rootfs.owns_foreground(&session, false, 999));
        assert!(!rootfs.owns_foreground(&SessionState::Visible(login(1)), false, 1001));
    }

    #[test]
    fn retries_ignore_the_previous_login_even_for_the_same_uid() {
        let mut slot = SessionState::Starting(login(1));
        let old_client = slot.as_ref().unwrap().admit(1001);
        assert!(slot.discard_pending(1));
        assert!(slot.is_none());

        slot = SessionState::Starting(login(2));
        assert!(slot.take_gate_for(1).is_none());
        assert!(!slot.discard_pending(1));
        let current = slot.as_mut().unwrap();
        assert_eq!(current.admit(999), None);
        assert_ne!(old_client, current.admit(1001));
        assert_eq!(current.swap.session_opened(), swap_gate::SwapAction::None);
        assert!(!slot.discard_pending(2));
        assert!(slot.promote().is_none());
        assert_eq!(slot.foreground(), Foreground::Greeter);
        assert_eq!(
            slot.as_mut().unwrap().swap.session_first_frame(),
            swap_gate::SwapAction::Swap
        );
        assert!(slot.promote().is_some());
        assert_eq!(slot.foreground(), Foreground::Session);
        assert_eq!(
            slot.take_gate_for(2).unwrap().session_ended(),
            swap_gate::SwapAction::Revert
        );
        assert!(slot.is_none());

        // An opened login can end without ever presenting a frame.
        slot = SessionState::Starting(login(3));
        slot.as_mut().unwrap().swap.session_opened();
        assert_eq!(
            slot.take_gate_for(3).unwrap().session_ended(),
            swap_gate::SwapAction::None
        );
        assert!(slot.is_none());
        assert_eq!(slot.foreground(), Foreground::Greeter);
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

    fn wayland_peer(
        listener: WaylandListener,
        uid: u32,
        session: Option<&ActiveSession>,
    ) -> Option<ClientState> {
        let creds = halmasuit_greetd::server::PeerCredentials {
            uid,
            pid: 42,
            gid: 1000,
        };
        listener.admit(creds, false, 1000, session)
    }

    #[test]
    fn wayland_peer_greeter_accepted_pre_auth() {
        let greeter = wayland_peer(WaylandListener::Greeter, 1000, None).unwrap();
        assert_eq!(greeter.pid, 42);
        assert_eq!(greeter.session_connection, None);
        assert!(wayland_peer(WaylandListener::Session(1), 1000, None).is_none());
    }

    #[test]
    fn wayland_peer_session_accepted_post_auth() {
        let listener = WaylandListener::Session(1);
        assert!(wayland_peer(listener, 1001, None).is_none());
        let login = login(1);
        let user = wayland_peer(listener, 1001, Some(&login)).unwrap();
        assert_eq!(user.session_connection, Some(1));
        assert_eq!(user.pid, 42);
        assert!(wayland_peer(WaylandListener::Greeter, 1001, Some(&login)).is_none());
    }

    #[test]
    fn wayland_peer_greeter_still_accepted_post_auth() {
        let login = login(1);
        let greeter = wayland_peer(WaylandListener::Greeter, 1000, Some(&login)).unwrap();
        assert_eq!(greeter.session_connection, None);
        assert!(wayland_peer(WaylandListener::Session(1), 1000, Some(&login)).is_none());
    }

    #[test]
    fn wayland_peer_unrelated_uid_rejected_pre_and_post_auth() {
        for listener in [WaylandListener::Greeter, WaylandListener::Session(1)] {
            assert!(wayland_peer(listener, 1234, None).is_none());
            assert!(wayland_peer(listener, 1234, Some(&login(1))).is_none());
        }
    }

    #[test]
    fn wayland_peer_root_rejected() {
        for listener in [WaylandListener::Greeter, WaylandListener::Session(1)] {
            assert!(wayland_peer(listener, 0, Some(&login(1))).is_none());
            assert!(wayland_peer(listener, 0, None).is_none());
        }
    }

    #[test]
    fn wayland_peer_same_uid_cannot_cross_listeners_or_logins() {
        let mut second = login(2);
        second.uid = 1000;
        let greeter = wayland_peer(WaylandListener::Greeter, 1000, Some(&second)).unwrap();
        assert_eq!(greeter.session_connection, None);
        assert!(wayland_peer(WaylandListener::Session(1), 1000, Some(&second)).is_none());
        let user = wayland_peer(WaylandListener::Session(2), 1000, Some(&second)).unwrap();
        assert_eq!(user.session_connection, Some(2));
    }

    #[test]
    fn open_restricted_requires_a_prepared_device() {
        let mut iface = DirectInputInterface {
            held: Rc::new(RefCell::new(input_hotplug::HeldDevices::default())),
        };
        assert_eq!(
            iface
                .open_restricted(Path::new("/dev/null"), libc::O_RDONLY)
                .unwrap_err(),
            libc::EACCES
        );
    }
}
