// halmasuit/src/drm.rs — DRM backend: GLES + GBM + DrmCompositor.
//
// Production renderer wiring. halmasuit owns the DRM device, runs a
// GLES renderer through smithay's `DrmCompositor`, and composites
// the wallpaper plane as the bottom-most element on every frame —
// including frame 0, before any wl_client connects. There is no
// pre-client solid phase (epic amendment G1/R3/R6): the GL clear
// color is a transient fully covered by the wallpaper on every
// frame. wlr-layer-shell surfaces, the foreground toplevel, and (in
// halmasuit-debug) frame_audit layer on top of this same pipeline.
//
// The wallpaper plane is owned by the [`WallpaperEngine`](crate::wallpaper::WallpaperEngine);
// three pluggable backends (image / shader / video) share a single
// trait surface and synchronously commit their first renderable
// state before halmasuit's first composite. Phase-A wires the image
// backend; shader and video are typed stubs the wallpaper-engine
// epic fills in.
//
// Pattern lifted from niri's `src/backend/tty.rs` + smithay's anvil
// example at the pinned `ff5fa7df` rev, simplified to:
//
//   * One scan-out device, one CRTC per output, optional separate
//     render node. Output routing is resolved at startup.
//   * Render loop driven by `DrmEvent::VBlank` from the
//     `DrmDeviceNotifier` calloop source
//   * The wallpaper plane is the bottom-most render element; the
//     front-to-back element list composites every surface over it

use std::io;
use std::time::{Duration, Instant};

use halmasuit::seat_drm;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::{DrmCompositor, FrameError, PrimaryPlaneElement};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{
    CreateDrmNodeError, DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, DrmSurface, NodeType,
};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::render_elements;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::output::{Mode as OutputMode, Output, OutputModeSource, PhysicalProperties, Subpixel};
use smithay::reexports::drm::Device as BaseDrmDevice;
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay::reexports::drm::control::{connector, crtc};
use smithay::utils::DeviceFd;

use crate::wallpaper::dissolve::Dissolve;
use crate::wallpaper::{
    ImageBackend, ShaderBackend, VideoBackend, WallpaperBackend, WallpaperConfig, WallpaperEngine,
    wallpaper_slot,
};

mod background;
#[cfg(feature = "seat-lab")]
mod capture_indicator;
mod coverage;
pub mod feed;
mod presentation;
mod primary;
mod redraw;
mod render_sync;
mod scanout_copy;
mod takeover;
mod timing;
mod vrr;

use coverage::{Coverage, coverage};
use render_sync::{PreparedFrame, RenderSync};

/// The transient GL clear color, as the RGB bytes of an `#0a0014`
/// pixel: `red=0x0A, green=0x00, blue=0x14`. Under epic amendment
/// G1/R6 there is no observable pre-client solid phase — the
/// wallpaper plane covers the entire output on every frame including
/// frame 0, so this clear is never scanned out. It is retained as
/// THE single source of truth shared by the renderer clear
/// (`HALMASUIT_BRAND_CLEAR` = `xrgb_le(CLEAR_RGB[0..3])`) and
/// `frame_audit`/`offscreen`: the no-flash audit treats a pixel
/// byte-equal to this as the uncovered sentinel ("wallpaper not
/// covering"), so renderer and audit must never disagree about its
/// value. This module is compiled into BOTH `halmasuit` and
/// `halmasuit-debug` (not `frame_audit`-gated), the only place all
/// consumers can share it. Keep the value stable: the audit math
/// keys on it as the sentinel even though it is never visible.
pub const CLEAR_RGB: [u8; 3] = [0x0A, 0x00, 0x14];

/// Color formats we'll accept for scanout. ARGB2101010 first (preferred
/// 10-bit), then 8-bit ARGB8888 / ABGR8888 as fallbacks. Matches anvil's
/// list and is widely supported across virtio-gpu and real GPUs.
const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Abgr2101010,
    Fourcc::Argb2101010,
    Fourcc::Abgr8888,
    Fourcc::Argb8888,
];

/// Encode `#RRGGBB` as XRGB8888 little-endian for filling a dumb
/// buffer (`[B, G, R, X]`). Retained from the B.1 slice so existing
/// callers / unit tests continue to compile. The GLES render path
/// uses [`xrgb_le_to_color32f`] instead; the dumb-buffer path is no
/// longer used by halmasuit's production scanout.
///
/// `const fn` so callers can build constants at compile time. Pinned
/// by `xrgb_le_pins_byte_order` in tests below — any channel
/// transpose trips a fast unit test.
#[must_use]
pub const fn xrgb_le(r: u8, g: u8, b: u8) -> [u8; 4] {
    [b, g, r, 0]
}

/// Convert an XRGB8888 little-endian byte array (the storage form
/// from [`xrgb_le`]) into a `Color32F` for smithay's `render_frame`.
/// Reads back the R/G/B channels by index, normalizes to [0.0, 1.0].
#[must_use]
pub fn xrgb_le_to_color32f(bytes: [u8; 4]) -> Color32F {
    Color32F::new(
        f32::from(bytes[2]) / 255.0,
        f32::from(bytes[1]) / 255.0,
        f32::from(bytes[0]) / 255.0,
        1.0,
    )
}

render_elements! {
    /// One frame's render elements. smithay element lists are
    /// front-to-back (index 0 = topmost, drawn last). `Surface` wraps
    /// a committed wl_client subtree (including client-attached
    /// cursor surface trees set via `wl_pointer.set_cursor` — they
    /// share the variant; smithay's `Kind::Cursor` marker on the
    /// inner element handles cursor-specific damage tracking).
    /// `Wallpaper` / `WallpaperShader` are halmasuit's internal
    /// full-output background plane (image-backed and shader-backed
    /// respectively), always the LAST element when present so every
    /// surface composites over it (epic G1/R3/R6). A fully obscured
    /// head can omit this element. `Memory` is a memory-backed element used
    /// for BOTH the named-cursor pixmap from the loaded xcursor theme
    /// (R8b-render; prepended at INDEX 0, topmost) AND the Epic #71
    /// diagnostic overlay (R3.2/R-honest.6): a full-output buffer with
    /// a semitransparent dark backdrop + the diagnostic text (phase,
    /// broker status) rasterized via the
    /// console-font blitter, composited above every surface but BELOW
    /// the cursor. The two share one variant because they're the same
    /// inner type (the `render_elements!` macro requires distinct
    /// per-variant types); z-order is set by position in the element
    /// list, not the variant.
    pub SceneElement<=GlesRenderer>;
    Surface         = WaylandSurfaceRenderElement<GlesRenderer>,
    Wallpaper       = TextureRenderElement<GlesTexture>,
    WallpaperShader = smithay::backend::renderer::gles::element::PixelShaderElement,
    Firmware        = smithay::backend::renderer::gles::element::TextureShaderElement,
    Memory          = MemoryRenderBufferRenderElement<GlesRenderer>,
}

/// R8b-render cursor state. Lives on `DrmBackend` (next to the
/// renderer and the wallpaper engine) because cursor pixmap upload
/// uses the same renderer; main.rs is sans-Renderer and forwards
/// state changes via `set_cursor_status` / `set_pointer_location`.
struct CursorRenderState {
    theming: crate::cursor::CursorTheming,
    status: smithay::input::pointer::CursorImageStatus,
    /// Current pointer position in PHYSICAL pixels (= LOGICAL for
    /// halmasuit's 1:1 scale single output). `(0, 0)` until the first
    /// pointer-motion event arrives.
    pointer_loc: smithay::utils::Point<i32, smithay::utils::Physical>,
    /// `true` once a pointer event has arrived. The cursor render
    /// path no-ops while this is `false` — a system compositor at
    /// idle (greeter waiting, no user input yet) shows no cursor,
    /// matching the UX of every production display server and
    /// keeping deterministic boot-frame goldens cursor-free.
    has_moved: bool,
    /// Cached `(name, hotspot, buffer)` for the currently displayed
    /// Named cursor. Re-baked from the xcursor theme when `status`
    /// changes to a different name.
    cached: Option<CachedNamed>,
    started_at: std::time::Instant,
}

struct CachedNamed {
    name: String,
    hotspot: (i32, i32),
    buffer: MemoryRenderBuffer,
}

const STALL: Duration = Duration::from_millis(200);

#[derive(Clone, Copy)]
pub enum Repaint {
    Scheduled,
    Immediate,
}

#[derive(Debug, PartialEq, Eq)]
enum Work {
    Idle,
    Submit,
    Scene,
    Export,
}

impl Work {
    const fn priority(&self, dirty: bool) -> u8 {
        match self {
            Self::Submit => 0,
            Self::Scene if dirty => 1,
            Self::Scene => 2,
            Self::Export | Self::Idle => 3,
        }
    }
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
        if recovered || (self.failed_frames.is_none() && (advanced || !continuous)) {
            self.stalled_since = None;
            self.failed_frames = None;
        } else if continuous || self.stalled_since.is_some() {
            self.stalled_since.get_or_insert(now);
        }
        self.stalled_since
            .is_none_or(|since| now.saturating_duration_since(since) < grace)
    }
}

/// Sample every head even when a sibling is stalled, so each deadline
/// reflects its own progress. Opaque coverage suspends animation only.
fn watchdog_ready<'a>(
    heads: impl IntoIterator<Item = &'a mut Redraw>,
    now: Instant,
    animated: bool,
    vt_released: bool,
    grace: Duration,
) -> bool {
    let mut healthy = true;
    for head in heads {
        healthy &= head.health.should_ping(
            now,
            head.frames,
            animated && !head.covered,
            vt_released,
            grace,
        );
    }
    healthy
}

/// One request per head, checked before scene construction. A dirty
/// scene takes priority over an animation deadline. The scanout cookie
/// queue is the authority on whether a flip is still outstanding.
#[derive(Default)]
struct Redraw {
    frames: u64,
    health: RenderHealth,
    dirty: bool,
    /// Last scene's opaque coverage, independent of one-shot exports.
    covered: bool,
    animation: Option<Instant>,
    last_activity: Option<Instant>,
    had_update: bool,
}

impl Redraw {
    const fn queued(&mut self) {
        self.frames = self.frames.wrapping_add(1);
    }

    fn failed(&mut self, now: Instant) {
        self.health.failed(now, self.frames);
    }

    fn needs_tick<'a>(video: bool, mut heads: impl Iterator<Item = &'a Self>) -> bool {
        video || heads.any(|head| !head.covered)
    }

    fn work(&self, timing: Repaint, busy: bool, prepared: bool, pull: bool, now: Instant) -> Work {
        if prepared && matches!(timing, Repaint::Scheduled) {
            Work::Submit
        } else if self.ready(timing, busy, now) {
            Work::Scene
        } else if pull && (self.covered || self.animation.is_some()) {
            // Export to the feed's own target. Never let a pull advance a
            // scheduled wallpaper flip or consume pending client damage.
            Work::Export
        } else if pull && !busy {
            Work::Scene
        } else {
            Work::Idle
        }
    }

    fn deadline(&self, busy: bool, now: Instant) -> Option<Instant> {
        let due = if self.dirty { now } else { self.animation? };
        // A flip usually wakes us first. A past deadline must not spin
        // the event loop while that head still owns the scanout slot.
        if busy && let Some(last) = self.last_activity {
            return Some(due.max(last + STALL));
        }
        Some(due)
    }

    fn ready(&self, timing: Repaint, busy: bool, now: Instant) -> bool {
        matches!(timing, Repaint::Immediate)
            || self.deadline(busy, now).is_some_and(|due| now >= due)
    }

    fn rendered(&mut self, now: Instant, busy: bool, next_sample: Option<Instant>) {
        // Bound retries while scanout is occupied. No-damage animation
        // attempts must not postpone the wallpaper timer's next retry.
        if busy {
            self.last_activity = Some(now);
        }
        self.had_update = std::mem::take(&mut self.dirty);
        // A cache hit with no damage produces no flip to rearm the timer.
        self.animation = if self.covered { None } else { next_sample };
    }

    fn flipped(&mut self, now: Instant, animation_wait: Option<Duration>) {
        self.last_activity = Some(now);
        if self.covered || self.animation.is_some() {
            return;
        }
        // After a client update, let a frame-paced client respond to
        // its callback before committing the next wallpaper frame.
        self.animation = animation_wait.map(|wait| if self.had_update { now + wait } else { now });
    }

    /// An overdue animation would otherwise take the very next scanout
    /// slot before the client can answer its presentation event. Delay
    /// only that wakeup. Scene damage still wins immediately, and drawing
    /// the scene samples the current wallpaper time, not the deferred one.
    fn defer_wallpaper(&mut self, until: Instant) {
        if let Some(due) = &mut self.animation {
            *due = (*due).max(until);
        }
    }

    fn needs_repaint(&self, action: WallpaperTickAction, now: Instant) -> bool {
        match action {
            WallpaperTickAction::Idle => false,
            WallpaperTickAction::RenderAndSwapped => true,
            WallpaperTickAction::RenderContinuous => {
                !self.covered
                    && self.animation.is_none()
                    && self
                        .last_activity
                        .is_none_or(|last| now.duration_since(last) >= STALL)
            }
        }
    }
}

/// One physical output: its smithay `Output` (logical — owns the
/// per-output `LayerMap`, the current mode, and the position in the
/// global compositor space), the CRTC scanning it out (the vblank
/// routing key), and the `Scanout` presenting frames on that CRTC.
///
/// NVIDIA's open kernel module exposes one CRTC ("head") per connector
/// and never sets `possible_clones`, so binding two connectors to one
/// CRTC is rejected by the kernel at the first atomic commit (inside
/// `DrmCompositor::new`'s test commit). Per-CRTC — one of these per
/// connector — is the only viable multi-output path, and it is what
/// niri and cosmic-comp do. A single-connector substrate (the headless
/// VM test matrix, single-monitor laptops) degrades to a Vec of one,
/// byte-identical to the prior single-output behavior.
struct OutputSurface {
    vrr: vrr::Adaptive,
    refresh_dirty: bool,
    feed: feed::Feed,
    background: background::Background,
    /// Logical output. Cloned into `HalmasuitState.outputs` (Arc bump)
    /// so the layer-shell / frame-callback / global-advertisement paths
    /// share the same underlying output (LayerMap is keyed by the
    /// output's internal id, shared across clones).
    output: Output,
    /// The CRTC this output scans out on. `DrmEvent::VBlank(crtc)` is
    /// routed back to this surface by matching this handle.
    crtc: crtc::Handle,
    /// How this output's frames reach the CRTC.
    scanout: Scanout,
    prepared: Option<PreparedFrame>,
    presentation: presentation::Presentation,
    redraw: Redraw,
    desktop_damage: redraw::DesktopDamage,
    /// True until the first flip on an unchanged atomic display completes.
    inherited_flip: bool,
    /// Only the primary can inherit the firmware picture. A modeset
    /// cancels it for this output before the first buffer reaches DRM.
    dissolve: Option<Dissolve>,
    camera_sync: Option<CameraSync>,
    cadence: Option<Box<timing::Timing>>,
    /// frame_audit only: the seq the render-node split's deferred frame
    /// carries when its flip completes.
    #[cfg(feature = "frame_audit")]
    seqs: scanout_copy::SeqBook,
}

/// Lab only. Keep measuring both outputs after the camera marker retires.
/// A window counts intervals, sharing its last flip with the next window.
#[derive(Default, Debug, PartialEq, Eq)]
struct FlipWindow {
    start_us: u64,
    flip_us: u64,
    intervals: u64,
    max_gap_us: u64,
    // Applied commits during this head's window, including hidden surfaces.
    commits: u64,
    renders: u64,
    wallpaper_changes: u64,
    wallpaper_pulls: u64,
    feed_ready_total_us: u64,
    replaced: u64,
    paths: timing::Paths,
}

impl FlipWindow {
    fn observe(&mut self, timestamp: Option<u64>) -> Option<Self> {
        let now = timestamp.unwrap_or_default();
        if self.flip_us == 0 || now <= self.flip_us {
            *self = Self {
                start_us: now,
                flip_us: now,
                ..Self::default()
            };
            return None;
        }
        self.max_gap_us = self.max_gap_us.max(now - self.flip_us);
        self.flip_us = now;
        self.intervals += 1;
        if now - self.start_us < 1_000_000 {
            return None;
        }
        Some(std::mem::replace(
            self,
            Self {
                start_us: now,
                flip_us: now,
                ..Self::default()
            },
        ))
    }
}

// Event dispatch can lag the flip, particularly during boot. Only
// monotonic DRM times share a clock with the kernel trace.
fn flip_timestamp(meta: Option<smithay::backend::drm::DrmEventMetadata>) -> Option<u64> {
    match meta?.time {
        smithay::backend::drm::DrmEventTime::Monotonic(t) if !t.is_zero() => {
            u64::try_from(t.as_micros()).ok()
        }
        _ => None,
    }
}

/// Both presenters allow one flip in flight and replace the waiting scene
/// on each successful queue. Keep the marker bit attached to those frames.
#[derive(Default)]
struct CameraSync {
    pulse_enabled: bool,
    in_flight: Option<bool>,
    deferred: Option<bool>,
    phase: CameraPhase,
}

#[derive(Default)]
enum CameraPhase {
    #[default]
    Startup,
    Submitted,
    Delay(Instant),
    Pulse(Instant),
}

impl CameraSync {
    fn wants_marker(&self) -> bool {
        match self.phase {
            CameraPhase::Startup | CameraPhase::Submitted => false,
            CameraPhase::Delay(start) => start.elapsed() >= Duration::from_secs(3),
            CameraPhase::Pulse(start) => start.elapsed() < Duration::from_millis(600),
        }
    }

    fn submitted(&mut self, output: &Output) {
        if matches!(self.phase, CameraPhase::Startup) {
            self.phase = CameraPhase::Submitted;
            tracing::info!(connector = %output.name(), "handoff submit");
        }
    }

    /// Retire after the first flip unless filming the primary's pulse.
    fn completed(&mut self, output: &Output, primary: bool, flip_us: Option<u64>) -> bool {
        let Some(visible) = std::mem::replace(&mut self.in_flight, self.deferred.take()) else {
            return false;
        };
        match (&self.phase, visible) {
            (CameraPhase::Submitted, _) => {
                self.phase = CameraPhase::Delay(Instant::now());
                tracing::info!(connector = %output.name(), flip_us, "handoff complete");
                !primary || !self.pulse_enabled
            }
            (CameraPhase::Delay(_), true) | (CameraPhase::Pulse(_), false) => {
                if visible {
                    self.phase = CameraPhase::Pulse(Instant::now());
                }
                tracing::info!(connector = %output.name(), visible, flip_us, "camera sync");
                !visible
            }
            _ => false,
        }
    }
}

fn camera_marker(renderer: &mut GlesRenderer, w: i32, h: i32) -> io::Result<SceneElement> {
    use smithay::backend::renderer::element::Kind;

    let side = (w.min(h) * 8 / 100).max(1);
    let white = MemoryRenderBuffer::from_slice(
        &[255; 4],
        Fourcc::Argb8888,
        (1, 1),
        1,
        smithay::utils::Transform::Normal,
        None,
    );
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        smithay::utils::Point::from((f64::from(w / 50), f64::from(h / 50))),
        &white,
        None,
        None,
        Some((side, side).into()),
        Kind::Unspecified,
    )
    .map(SceneElement::Memory)
    .map_err(|e| io::Error::other(format!("camera sync marker: {e}")))
}

/// The presentation path of one output. `Compositor` is the GBM path,
/// where GLES renders into scan-out buffers. `CpuCopy` is the render-node
/// split, where GLES renders on the render node and the frame is copied
/// to dumb buffers on the scan-out device.
enum Scanout {
    /// The smithay `DrmCompositor` driving this CRTC's surface. Owns the
    /// `DrmSurface`, a per-output GBM allocator + framebuffer exporter,
    /// and its own swapchain. Dropping it releases the surface (and thus
    /// the CRTC).
    Compositor(
        Box<
            DrmCompositor<
                GbmAllocator<DrmDeviceFd>,
                GbmFramebufferExporter<DrmDeviceFd>,
                u64,
                DrmDeviceFd,
            >,
        >,
    ),
    /// The render-node split presenter for this CRTC.
    CpuCopy(Box<scanout_copy::CopyScanout>),
}

impl Scanout {
    /// The DRM device this output's CRTC lives on. DRM master is per
    /// device, so `pause` and `resume` act through this fd.
    fn device_fd(&self) -> &DrmDeviceFd {
        match self {
            Self::Compositor(compositor) => compositor.surface().device_fd(),
            Self::CpuCopy(copy) => copy.device_fd(),
        }
    }
}

/// The full GLES + GBM stack plus one `Scanout` per connected
/// connector (each on its own dedicated CRTC). Pinned for the process
/// lifetime in `HalmasuitState`. Dropping this value releases master,
/// tears down EGL, and lets the kernel reset every CRTC.
pub struct DrmBackend {
    refresh_listener: Option<crate::refresh::Listener>,
    /// One per connected connector — extended multi-output. The first
    /// entry is the primary (leftmost, at x=0; honors
    /// `services.halmasuit.rendering.primaryOutput`). All share the
    /// `renderer` below; on the single-device path each also holds its
    /// own allocator/exporter clone of the GBM device. Always non-empty (`setup`
    /// errors if zero outputs initialize).
    outputs: Vec<OutputSurface>,
    commits: presentation::Commits,
    desktop_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    /// GLES renderer bound to the GBM device's EGL display (the render
    /// node when one is configured), SHARED across every output. Used to
    /// clear + composite each output's scene every vblank.
    pub renderer: GlesRenderer,
    wallpaper_allocator: GbmAllocator<DrmDeviceFd>,
    /// `dev_t` of the render node that `zwp_linux_dmabuf_v1` default
    /// feedback names as its main device. `None` when the opened DRM
    /// device has no render node; the dmabuf global then stays at
    /// version 3 without feedback.
    pub dmabuf_main_device: Option<libc::dev_t>,
    /// The wallpaper engine — owns the active backend (image / shader
    /// / video) and builds the bottom-most render element every frame
    /// (epic G1/R3/R6). When no backend is configured the engine
    /// produces no element — the legacy clear-only path for
    /// non-visual integration tests; production/visual deployments
    /// always configure one.
    wallpaper: WallpaperEngine,
    /// R8b-render cursor state. `theming` is the loaded xcursor theme
    /// (or procedural fallback); `status` is the latest client-
    /// requested CursorImageStatus; `pointer_loc` is the current
    /// pointer position in physical pixels; `cached` is the
    /// MemoryRenderBuffer for the currently-displayed Named icon
    /// (re-baked when `status` changes to a different name).
    /// `started_at` anchors animation timing — `Instant`-based
    /// elapsed time chooses the active animation frame.
    cursor: CursorRenderState,
    /// Monotonic frame counter, incremented on every successful render
    /// path through `render_one_frame` / `render_layer_elements` /
    /// the wallpaper-engine tick. Always present (not feature-gated):
    /// production halmasuit exposes it via the shutdown-liveness line
    /// so the pivot-survival test can assert the render loop is
    /// actually advancing the counter post-pivot (not just dispatching
    /// the calloop liveness timer). `halmasuit-debug` also surfaces it
    /// as `Event::FrameRendered.frame_id` for the `frame_audit` stream.
    ///
    /// Epic #71 R-honest.1: this is an `Arc<AtomicU64>` — the SAME
    /// counter the Compositor1 DBus surface (`GetFrameCounter`)
    /// reads. `main` swaps in the shared
    /// `CompositorObservability::frame_counter` clone via
    /// `set_frame_counter` before the render loop starts, so there is
    /// exactly ONE counter (epic anti-pattern: no second copy).
    frame_counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Set on entry to wallpaper-only shutdown. Count actual DRM flip
    /// completions separately from frames queued by the render loop.
    shutdown_flips: Option<u64>,
    #[cfg(feature = "seat-lab")]
    capture_indicator: Option<capture_indicator::Indicator>,
    overlay: Option<crate::Overlay>,
    /// Operational status or the separately enabled kernel log.
    /// Switching panels clears both the text and its rasterized buffer.
    overlay_text: String,
    /// Cached rasterized overlay buffer (semitransparent dark backdrop
    /// plus the text blitted via the console font). A value of `None`
    /// means the cache is invalid and the next composite rebuilds it;
    /// `set_overlay_text` resets it to `None` on every content change.
    /// The rebuild happens only while the overlay is open, so a closed
    /// overlay costs nothing.
    overlay_buffer: Option<MemoryRenderBuffer>,
    /// Whether halmasuit is running in the Phase-B initramfs. When set,
    /// the single foreground toplevel (the `halmasuit-luks` prompt) is
    /// composited as a centered, self-sized window over the wallpaper
    /// rather than fullscreen at the origin. `false` in the rootfs
    /// deployment, where the greeter/session toplevel stays fullscreen.
    /// Set once via [`Self::set_in_initramfs`] before the render loop.
    in_initramfs: bool,

    /// Latest composited frame, published every audited frame for the
    /// D-Bus `Snapshot()` method to read. Only exists in
    /// `halmasuit-debug`.
    #[cfg(feature = "frame_audit")]
    snapshot_buf: crate::dbus::SnapshotBuffer,
    /// Latest wallpaper-plane-only frame, captured by re-rendering just
    /// the wallpaper element to an offscreen GLES texture. Published
    /// alongside `snapshot_buf` so the test driver can request a
    /// variant-distinct golden uncoupled from any layer-shell /
    /// xdg-toplevel overlay. Only exists in `halmasuit-debug`.
    #[cfg(feature = "frame_audit")]
    wallpaper_only_buf: crate::dbus::SnapshotBuffer,
    /// Lossless per-frame recorder (`HALMASUIT_RECORD_FRAMES`). `None`
    /// unless `main` started one. Only exists in `halmasuit-debug`.
    #[cfg(feature = "frame_audit")]
    recorder: Option<crate::recorder::Recorder>,
}

/// Top-left origin that centers a `surface`-sized window on an
/// `output`-sized screen. Clamped to a non-negative origin: a surface
/// at least as large as the output is pinned to `(0, 0)` rather than
/// offset off the top-left. Pure (integer math) so it is unit-tested
/// without a renderer; used to place the initramfs LUKS prompt.
fn centered_origin(output: (i32, i32), surface: (i32, i32)) -> (i32, i32) {
    (
        ((output.0 - surface.0) / 2).max(0),
        ((output.1 - surface.1) / 2).max(0),
    )
}

impl DrmBackend {
    pub fn scanout_card(&self) -> Option<u32> {
        let fd = self.outputs.first()?.scanout.device_fd();
        let node = DrmNode::from_dev_id(fd.dev_id().ok()?).ok()?;
        (node.ty() == NodeType::Primary).then(|| node.minor())
    }

    /// Clones of the shared snapshot slots (current composition +
    /// wallpaper-plane-only), to hand to the D-Bus server. The render
    /// loop publishes into both; `Snapshot(path, scene)` reads from one
    /// based on the `scene` arg.
    #[cfg(feature = "frame_audit")]
    #[must_use]
    pub fn snapshot_handle(&self) -> crate::dbus::SnapshotHandles {
        crate::dbus::SnapshotHandles {
            current: self.snapshot_buf.clone(),
            wallpaper_only: self.wallpaper_only_buf.clone(),
        }
    }

    pub fn watchdog_ready(&mut self, now: Instant, vt_released: bool, grace: Duration) -> bool {
        watchdog_ready(
            self.outputs.iter_mut().map(|head| &mut head.redraw),
            now,
            self.wallpaper.wants_continuous_render(),
            vt_released,
            grace,
        )
    }

    /// A device error has no CRTC attribution. Give every output, even
    /// a static one, an opportunity to demonstrate recovery.
    pub fn device_error(&mut self, now: Instant) {
        self.discard_presentations();
        for surface in &mut self.outputs {
            surface.redraw.failed(now);
        }
        self.request_repaint();
    }

    /// Video drains the decoder and handles relay death even if every
    /// display is covered. A static fallback ends that obligation.
    pub fn wallpaper_tick_needed(&self, video: bool) -> bool {
        self.wallpaper.wants_continuous_render()
            && Redraw::needs_tick(video, self.outputs.iter().map(|head| &head.redraw))
    }

    /// Periodic tick that drives the wallpaper backend's
    /// render-loop-independent polling AND the fallback-swap
    /// check. Called from a calloop timer registered in
    /// [`setup_drm_backend`] for `WallpaperConfig::Video`
    /// configurations. For non-video backends this is a no-op.
    ///
    /// Returns the wallpaper-tick decision: drives the per-tick render
    /// AND the fallback-swap state machine in a single call. The
    /// `main.rs` wallpaper-tick callback consumes this and renders if
    /// the action is non-`Idle`.
    pub fn tick_wallpaper(&mut self) -> WallpaperTickAction {
        let fallback_swapped = self.wallpaper.tick(&mut self.renderer);
        let wants_continuous = self.wallpaper.wants_continuous_render();
        match (fallback_swapped, wants_continuous) {
            (true, _) => WallpaperTickAction::RenderAndSwapped,
            (false, true) => WallpaperTickAction::RenderContinuous,
            (false, false) => WallpaperTickAction::Idle,
        }
    }

    /// Forward a lifecycle cue. The wallpaper tick picks up the
    /// scheduled animation or clip on its next dispatch.
    pub fn notify_wallpaper_event(&mut self, event_name: &str, value: f32) {
        self.wallpaper.notify_event(event_name, value);
    }
}

/// Outcome of `DrmBackend::tick_wallpaper` — encodes both the
/// fallback-swap state-machine step AND whether the active backend
/// needs a per-tick render. `main.rs`'s wallpaper-tick callback
/// passes it to `DrmBackend::recover_wallpaper` for each output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperTickAction {
    /// No render needed this tick. Static-wallpaper config (image)
    /// with no fallback swap pending — the kernel keeps scanning out
    /// the last-flipped framebuffer.
    Idle,
    /// Render this tick because the active backend wants continuous
    /// renders (shader, video — `wants_continuous_render() == true`),
    /// not because a swap fired.
    RenderContinuous,
    /// A fallback swap fired this tick (e.g. video relay died); the
    /// freshly-installed fallback must reach the screen, so the
    /// caller queues a render.
    RenderAndSwapped,
}

/// Map a drm-rs `Interface` enum variant to the canonical Wayland
/// short-name prefix that compositors surface to users ("DP" for
/// DisplayPort, "HDMI-A" for HDMI Type-A, "eDP" for embedded
/// DisplayPort, etc.). Lives in a pure helper so unit tests can pin
/// the mapping without needing a real `connector::Info` (which is
/// opaque / kernel-supplied).
///
/// Follows libdrm's `drmModeGetConnectorName` convention — matches
/// `wlr-randr`, `niri msg outputs`, and the major compositors.
const fn interface_prefix(
    iface: smithay::reexports::drm::control::connector::Interface,
) -> &'static str {
    use smithay::reexports::drm::control::connector::Interface;
    match iface {
        Interface::DisplayPort => "DP",
        Interface::HDMIA => "HDMI-A",
        Interface::HDMIB => "HDMI-B",
        Interface::DVII => "DVI-I",
        Interface::DVID => "DVI-D",
        Interface::DVIA => "DVI-A",
        Interface::VGA => "VGA",
        Interface::EmbeddedDisplayPort => "eDP",
        Interface::Composite => "Composite",
        Interface::SVideo => "SVIDEO",
        Interface::LVDS => "LVDS",
        Interface::Component => "Component",
        Interface::NinePinDIN => "DIN",
        Interface::DSI => "DSI",
        Interface::DPI => "DPI",
        Interface::Writeback => "Writeback",
        Interface::SPI => "SPI",
        Interface::USB => "USB",
        Interface::TV => "TV",
        Interface::Virtual => "Virtual",
        // `Interface::Unknown` AND any future `#[non_exhaustive]`
        // additions (DisplayPort-MST, VirtIO, etc.) collapse to
        // "Unknown" — a new drm-rs variant won't break the build,
        // and users see the actual name via the journal's
        // `available` list when matching fails.
        _ => "Unknown",
    }
}

/// Render a DRM connector's `(interface, interface_id)` as the
/// canonical Wayland short-name ("DP-3", "HDMI-A-1", "eDP-1", etc.).
/// Used to match against `services.halmasuit.rendering.primaryOutput`
/// (env `HALMASUIT_PRIMARY_OUTPUT`) when selecting which output is the
/// primary (leftmost, at x=0 in the global compositor space).
fn connector_short_name(info: &connector::Info) -> String {
    format!(
        "{}-{}",
        interface_prefix(info.interface()),
        info.interface_id()
    )
}

/// Build the DRM/GBM/EGL/GLES stack on the supplied open devices.
///
/// The kernel grants master to the first opener of the card. Reuse
/// that same open file description across the credential drop and
/// exec, then verify master with the idempotent SET_MASTER ioctl.
///
/// Enumerates every connected connector, builds a shared GBM + EGL +
/// GLES stack, then gives each connector its own dedicated CRTC +
/// `DrmSurface` + `DrmCompositor` (extended multi-output, laid out
/// left-to-right with the `primaryOutput` at x=0), registers the DRM
/// event source with calloop for vblank notifications, and returns the
/// retained backend plus one smithay `Output` per connector for the
/// caller to register as globals.
///
/// The caller is responsible for calling
/// `output.create_global::<S>(&display_handle)` for EACH returned
/// `Output` after this returns — that call requires
/// `S: GlobalDispatch<WlOutput, …>` which is implemented at the
/// caller's site, not in this module.
///
/// `drm_event_handler` is invoked from inside the calloop callback
/// when `DrmEvent::VBlank(crtc)` fires; `crtc` routes back to the
/// originating output.
///
/// With a separate render node, GBM, EGL and GLES run on it and it
/// supplies the dmabuf feedback main device. The card scans out
/// CPU-copied dumb buffers (`scanout_copy::CopyScanout`). Otherwise
/// the card handles both rendering and scanout.
///
/// # Errors
///
/// Bubbles any SET_MASTER ioctl / DRM / GBM / EGL / GLES / calloop
/// failure with context. Errors if zero outputs initialize or if the
/// supplied render descriptor is not a DRM render node.
pub fn setup_drm_direct<S, F>(
    devices: seat_drm::Devices,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, S>,
    drm_event_handler: F,
    wallpaper_config: Option<WallpaperConfig>,
) -> io::Result<(
    DrmBackend,
    smithay::reexports::calloop::RegistrationToken,
    Vec<Output>,
)>
where
    S: 'static,
    F: FnMut(DrmEvent, &mut Option<smithay::backend::drm::DrmEventMetadata>, &mut S) + 'static,
{
    let render_node_dev = devices
        .render
        .as_ref()
        .map(render_node_dev_id)
        .transpose()?;
    let device_fd = DrmDeviceFd::new(DeviceFd::from(devices.card.fd));
    let render_fd = devices
        .render
        .map(|node| DrmDeviceFd::new(DeviceFd::from(node.fd)));
    build_drm_pipeline(
        device_fd,
        render_fd,
        loop_handle,
        drm_event_handler,
        wallpaper_config,
        render_node_dev,
    )
}

/// The `zwp_linux_dmabuf_v1` default-feedback main device: the `dev_t`
/// of the render node for the opened DRM device. An opened render node
/// is its own render node. `None` means there is no render node to name,
/// so the global stays at version 3 without feedback.
fn dmabuf_feedback_main_device<E>(
    opened_dev: libc::dev_t,
    opened_ty: NodeType,
    render: Result<Option<libc::dev_t>, E>,
) -> Option<libc::dev_t> {
    if opened_ty == NodeType::Render {
        return Some(opened_dev);
    }
    render.ok().flatten()
}

/// The `zwp_linux_dmabuf_v1` default-feedback main device. A configured
/// render node names it; otherwise `derive` supplies it from the scan-out
/// device.
fn select_dmabuf_main_device(
    configured: Option<libc::dev_t>,
    derive: impl FnOnce() -> Option<libc::dev_t>,
) -> Option<libc::dev_t> {
    configured.or_else(derive)
}

/// Name the device actually used by GBM, even if the path has changed.
fn render_node_dev_id(render: &seat_drm::Node) -> io::Result<libc::dev_t> {
    let node = DrmNode::from_file(&render.fd)
        .map_err(|e| io::Error::other(format!("render node {}: {e}", render.path.display())))?;
    if node.ty() != NodeType::Render {
        return Err(io::Error::other("expected a DRM render node"));
    }
    Ok(node.dev_id())
}

/// Looks up the dmabuf feedback main device for the DRM device behind
/// `device_fd`. Lookup failures are logged here and resolve to `None`.
fn resolve_dmabuf_main_device(device_fd: &DrmDeviceFd) -> Option<libc::dev_t> {
    let opened = match device_fd
        .dev_id()
        .map_err(|e| CreateDrmNodeError::Io(io::Error::from(e)))
        .and_then(DrmNode::from_dev_id)
    {
        Ok(node) => node,
        Err(e) => {
            tracing::warn!(error = %e, "opened DRM device is not a DRM node; no dmabuf feedback");
            return None;
        }
    };
    let render = opened.node_with_type(NodeType::Render).transpose();
    if let Err(e) = &render {
        tracing::warn!(error = %e, "render node lookup failed; no dmabuf feedback");
    }
    let render = render.map(|node| node.map(|n| n.dev_id()));
    let main_device = dmabuf_feedback_main_device(opened.dev_id(), opened.ty(), render);
    if main_device.is_none() {
        tracing::info!(
            "no render node for the opened DRM device; zwp_linux_dmabuf_v1 stays at version 3"
        );
    }
    main_device
}

/// Smithay owns the display and its context for both GBM and surfaceless rendering.
pub fn create_renderer(
    native: impl smithay::backend::egl::native::EGLNativeDisplay + 'static,
) -> io::Result<GlesRenderer> {
    #[expect(
        unsafe_code,
        reason = "only Smithay creates or terminates EGL displays in this process"
    )]
    let egl_display = unsafe { EGLDisplay::new(native) }
        .map_err(|e| io::Error::other(format!("EGLDisplay::new: {e}")))?;
    let egl_context = EGLContext::new(&egl_display)
        .map_err(|e| io::Error::other(format!("EGLContext::new: {e}")))?;
    #[expect(
        unsafe_code,
        reason = "GlesRenderer::new is unsafe by smithay API contract; the EGLContext is owned and not made current on another thread"
    )]
    unsafe { GlesRenderer::new(egl_context) }
        .map_err(|e| io::Error::other(format!("GlesRenderer::new: {e}")))
}

// reason: a single linear DRM→GBM→EGL→GLES→DrmCompositor→calloop
// init sequence used by `setup_drm_direct`. The ordering is
// load-bearing (master before GBM, EGL before GLES, surface before
// compositor); splitting it into more helpers scatters that ordering
// across the module for no readability or testability gain.
#[allow(
    clippy::too_many_lines,
    reason = "linear hardware-init sequence; ordering is load-bearing"
)]
fn build_drm_pipeline<S, F>(
    device_fd: DrmDeviceFd,
    render_fd: Option<DrmDeviceFd>,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, S>,
    drm_event_handler: F,
    wallpaper_config: Option<WallpaperConfig>,
    render_node_dev: Option<libc::dev_t>,
) -> io::Result<(
    DrmBackend,
    smithay::reexports::calloop::RegistrationToken,
    Vec<Output>,
)>
where
    S: 'static,
    F: FnMut(DrmEvent, &mut Option<smithay::backend::drm::DrmEventMetadata>, &mut S) + 'static,
{
    // Resolved before `device_fd` moves into the GBM device below.
    let dmabuf_main_device =
        select_dmabuf_main_device(render_node_dev, || resolve_dmabuf_main_device(&device_fd));
    // DrmDevice + its event notifier. `drm` must be `mut` so we can
    // call `create_surface` on it below.
    // Snapshot before changing anything. Passing true here blanks every
    // connector, including a live console already driving our chosen mode.
    let (mut drm, notifier) = DrmDevice::new(device_fd.clone(), false)
        .map_err(|e| io::Error::other(format!("DrmDevice::new: {e}")))?;

    // SET_MASTER. drm-rs's `ControlDevice::acquire_master_lock` issues
    // `DRM_IOCTL_SET_MASTER`; idempotent on an fd that already has
    // master (which it should, courtesy of the kernel's "first opener
    // wins" rule — but call this explicitly so the master designation
    // is recorded against this fd before we touch CRTCs).
    drm.acquire_master_lock()
        .map_err(|e| io::Error::other(format!("DRM SET_MASTER: {e}")))?;

    // Enumerate connected connectors and give EACH its own dedicated
    // CRTC + DrmSurface + DrmCompositor (extended multi-output). This
    // is the idiomatic smithay path (niri / cosmic-comp): NVIDIA's
    // open kernel module exposes one CRTC per connector and never sets
    // `possible_clones`, so binding multiple connectors to one CRTC is
    // rejected at the first atomic commit (the prior kernel-clone
    // approach crash-looped here on real hardware). Single-connector
    // substrates (the headless VM test matrix, single-monitor laptops)
    // produce a Vec of one — byte-identical to the prior single-output
    // behavior, so the login-flash gate and the visual suite are
    // unaffected.
    let res = drm
        .resource_handles()
        .map_err(|e| io::Error::other(format!("resource_handles: {e}")))?;

    let mut connected: Vec<_> = res
        .connectors()
        .iter()
        .filter_map(|&h| drm.get_connector(h, true).ok())
        .filter(|info| info.state() == connector::State::Connected)
        .collect();

    // Honor `services.halmasuit.rendering.primaryOutput` (env
    // HALMASUIT_PRIMARY_OUTPUT). When set to a connector short-name
    // like "DP-3", reorder `connected` so the matching connector is
    // first — it becomes the primary (leftmost, at x=0 in the global
    // compositor space) and the index-0 output used for frame-audit.
    // When the env is unset or doesn't match any connected connector,
    // fall back to enumeration order.
    if let Ok(want) = std::env::var("HALMASUIT_PRIMARY_OUTPUT") {
        if let Some(idx) = connected
            .iter()
            .position(|info| connector_short_name(info) == want)
        {
            if idx != 0 {
                connected.swap(0, idx);
            }
            tracing::info!(
                target: "halmasuit",
                primary = %want,
                "primary output pinned"
            );
        } else {
            let available: Vec<_> = connected.iter().map(connector_short_name).collect();
            tracing::warn!(
                target: "halmasuit",
                requested = %want,
                ?available,
                "HALMASUIT_PRIMARY_OUTPUT not found among connected connectors; using enumeration order"
            );
        }
    }

    if connected.is_empty() {
        return Err(io::Error::other("no connected DRM connector"));
    }

    let inherited = takeover::inherit(&mut drm, &res, &connected)?;

    // With a render node, GBM and GLES run on the render node and every
    // output is presented through the CPU-copy path. Without one, GBM
    // sits on the scan-out fd and each output scans out GLES-rendered
    // GBM buffers through its own `DrmCompositor`.
    let copy_scanout = render_fd.is_some();
    // GBM device on the render or scan-out fd, SHARED by every output's
    // allocator, exporter, and compositor (each takes its own clone —
    // GbmDevice is ref-counted). Allocators pull SCANOUT-capable buffers
    // from this device; the framebuffer exporters wrap the resulting BOs
    // as DRM framebuffer handles.
    let gbm = GbmDevice::new(render_fd.unwrap_or(device_fd))
        .map_err(|e| io::Error::other(format!("GbmDevice::new: {e}")))?;

    let mut renderer = create_renderer(gbm.clone())?;

    let render_formats = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    let cursor_size = drm.cursor_size();
    let camera_sync = std::env::var("HALMASUIT_LAB_CAMERA_SYNC").as_deref() == Ok("1");
    let lab_timing = std::env::var("HALMASUIT_LAB_FLIP_TIMING").as_deref() == Ok("1");
    let flip_timing = camera_sync || lab_timing;
    let turn_trace = lab_timing && std::env::var("HALMASUIT_LAB_TURN_TRACE").as_deref() == Ok("1");

    // One CRTC + surface + DrmCompositor + Output per connected
    // connector. Outputs are laid out left-to-right starting at x=0
    // with the primary (front of `connected`) first.
    let mut output_surfaces: Vec<OutputSurface> = Vec::with_capacity(connected.len());
    let mut outputs: Vec<Output> = Vec::with_capacity(connected.len());
    let mut used_crtcs: Vec<crtc::Handle> = Vec::new();
    let mut x_offset: i32 = 0;

    for info in &connected {
        let name = connector_short_name(info);
        let Some(desired) = info.modes().first().copied() else {
            tracing::warn!(
                target: "halmasuit",
                connector = %name,
                "connected connector reports no modes; skipping"
            );
            continue;
        };

        let current = inherited.get(&info.handle());
        let mode = takeover::select_mode(current.and_then(crtc::Info::mode), desired);
        let crtc_handle = current.map(crtc::Info::handle).or_else(|| {
            info.encoders()
                .iter()
                .filter_map(|&eh| drm.get_encoder(eh).ok())
                .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
                .find(|c| !used_crtcs.contains(c) && !inherited.values().any(|h| h.handle() == *c))
        });
        let Some(crtc_handle) = crtc_handle else {
            tracing::warn!(
                target: "halmasuit",
                connector = %name,
                "no free CRTC reachable from connector; skipping"
            );
            continue;
        };

        // Single-element connector slice — one connector per CRTC. This
        // is the only shape NVIDIA accepts (see OutputSurface docs).
        let surface: DrmSurface = match drm.create_surface(crtc_handle, mode, &[info.handle()]) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    target: "halmasuit",
                    connector = %name,
                    error = %e,
                    "create_surface failed; skipping connector"
                );
                continue;
            }
        };
        used_crtcs.push(crtc_handle);
        let inherited_flip = takeover::probe(&surface, info);

        let (w, h) = mode.size();
        // Preserve fractional rates and the actual selected timing. Smithay
        // derives millihertz from the pixel clock and horizontal/vertical totals.
        let output_mode = OutputMode::from(mode);
        let physical = PhysicalProperties {
            // (0, 0) signals "unknown" per the wl_output spec.
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "halmasuit".to_owned(),
            model: format!("drm-{w}x{h}"),
            serial_number: String::new(),
        };
        // Name the Output after the connector short-name ("DP-3") so
        // the journal + the client-visible wl_output name identify the
        // physical monitor. Position it at the running x-offset; the
        // caller registers a wl_output global per returned Output.
        let output = Output::new(name.clone(), physical);
        output.change_current_state(Some(output_mode), None, None, Some((x_offset, 0).into()));
        output.set_preferred(output_mode);

        let scanout = if copy_scanout {
            Scanout::CpuCopy(Box::new(scanout_copy::CopyScanout::new(
                &mut renderer,
                surface,
                &output,
                (w, h),
            )?))
        } else {
            // Per-output allocator and exporter on the same GBM device.
            let allocator = GbmAllocator::new(
                gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            );
            let exporter = GbmFramebufferExporter::new(gbm.clone(), primary::IMPORT_NODES);

            // DrmCompositor: drives this CRTC's surface + swapchain.
            // `OutputModeSource::Auto(output.downgrade())` ties its working
            // size/scale to this output. `DrmCompositor::new` issues a TEST
            // atomic commit — the layer the prior kernel-clone approach was
            // rejected at; per-CRTC it passes.
            let compositor = DrmCompositor::<
                GbmAllocator<DrmDeviceFd>,
                GbmFramebufferExporter<DrmDeviceFd>,
                u64,
                DrmDeviceFd,
            >::new(
                OutputModeSource::Auto(output.downgrade()),
                surface,
                None,
                allocator,
                exporter,
                SUPPORTED_COLOR_FORMATS.iter().copied(),
                render_formats.clone(),
                cursor_size,
                Some(gbm.clone()),
            )
            .map_err(|e| io::Error::other(format!("DrmCompositor::new ({name}): {e}")))?;
            Scanout::Compositor(Box::new(compositor))
        };

        tracing::info!(
            target: "halmasuit",
            connector = %name,
            crtc = ?crtc_handle,
            x = x_offset,
            mode_w = w,
            mode_h = h,
            mode_hz = mode.vrefresh(),
            mode_millihz = output_mode.refresh,
            copy_scanout,
            "DRM output: connector bound to dedicated CRTC"
        );

        outputs.push(output.clone());
        output_surfaces.push(OutputSurface {
            vrr: vrr::Adaptive::detect(&scanout, info.handle()),
            refresh_dirty: false,
            feed: feed::Feed::default(),
            background: background::Background::default(),
            output,
            crtc: crtc_handle,
            scanout,
            prepared: None,
            presentation: presentation::Presentation::new(output_mode.refresh),
            redraw: Redraw::default(),
            desktop_damage: redraw::DesktopDamage::default(),
            inherited_flip,
            dissolve: None,
            camera_sync: flip_timing.then_some(CameraSync {
                pulse_enabled: camera_sync,
                ..CameraSync::default()
            }),
            cadence: flip_timing.then(|| Box::new(timing::Timing::new(&name, turn_trace))),
            #[cfg(feature = "frame_audit")]
            seqs: scanout_copy::SeqBook::default(),
        });
        x_offset += i32::from(w);
    }

    if output_surfaces.is_empty() {
        return Err(io::Error::other(
            "no DRM outputs could be initialized (every connected connector failed CRTC allocation or create_surface)",
        ));
    }

    tracing::info!(
        target: "halmasuit",
        outputs = output_surfaces.len(),
        "DRM scanout: per-CRTC multi-output initialized"
    );

    // Build the wallpaper engine ONCE (shared across outputs; each
    // output's scene renders the wallpaper element at its own size).
    // Each backend's constructor decodes / compiles synchronously, so
    // the engine is frame-0 ready when this returns (epic G1/R3/R6).
    // `renderer` is no longer borrowed by the compositors (they took
    // `render_formats.clone()`) and is moved into `DrmBackend` below.
    let wallpaper = match wallpaper_config {
        Some(cfg) => {
            let backend: Box<dyn WallpaperBackend> = match cfg {
                WallpaperConfig::Image { source } => {
                    Box::new(ImageBackend::new(&mut renderer, &source)?)
                }
                WallpaperConfig::Hexrain { source, uniforms } => Box::new(
                    crate::wallpaper::hexrain::Hexrain::new(&mut renderer, &source, uniforms)?,
                ),
                WallpaperConfig::Shader { source, uniforms } => {
                    Box::new(ShaderBackend::new(&mut renderer, &source, uniforms)?)
                }
                WallpaperConfig::Video {
                    source,
                    loop_playback,
                    cues,
                    fallback,
                } => Box::new(VideoBackend::new(
                    &mut renderer,
                    &source,
                    loop_playback,
                    cues,
                    fallback,
                )?),
            };
            WallpaperEngine::with_backend(backend)
        }
        None => WallpaperEngine::empty(),
    };

    let primary = &mut output_surfaces[0];
    primary.dissolve = outputs
        .first()
        .filter(|_| wallpaper.has_backend())
        .and_then(Output::current_mode)
        .and_then(|mode| {
            Some((
                u32::try_from(mode.size.w).ok()?,
                u32::try_from(mode.size.h).ok()?,
            ))
        })
        .and_then(|size| Dissolve::from_env(&mut renderer, size, primary.inherited_flip));

    // Register the DRM event notifier with calloop. The notifier
    // emits `DrmEvent::VBlank(crtc)` on every page-flip ack and
    // `DrmEvent::Error(e)` on async DRM errors. The caller-provided
    // handler is what drives our render loop.
    let registration_token = loop_handle
        .insert_source(notifier, drm_event_handler)
        .map_err(|e| io::Error::other(format!("calloop register DrmDeviceNotifier: {e}")))?;

    Ok((
        DrmBackend {
            refresh_listener: None,
            outputs: output_surfaces,
            commits: presentation::Commits::default(),
            desktop_size: crate::desktop::Desktop::new(&outputs).size,
            renderer,
            wallpaper_allocator: GbmAllocator::new(gbm, GbmBufferFlags::RENDERING),
            dmabuf_main_device,
            wallpaper,
            cursor: CursorRenderState {
                theming: crate::cursor::CursorTheming::load(),
                status: smithay::input::pointer::CursorImageStatus::default_named(),
                pointer_loc: (0, 0).into(),
                has_moved: false,
                cached: None,
                started_at: std::time::Instant::now(),
            },
            // Own counter until `main` swaps in the shared
            // CompositorObservability clone via `set_frame_counter`
            // (before the render loop starts, so this initial Arc is
            // never incremented).
            frame_counter: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            shutdown_flips: None,
            // Epic #71 R3.2: overlay starts hidden; chord toggles it.
            #[cfg(feature = "seat-lab")]
            capture_indicator: None,
            overlay: None,
            overlay_text: String::new(),
            overlay_buffer: None,
            // Set by `main` via `set_in_initramfs` before the render
            // loop, once the boot context is known.
            in_initramfs: false,
            #[cfg(feature = "frame_audit")]
            snapshot_buf: crate::dbus::new_buffer(),
            #[cfg(feature = "frame_audit")]
            wallpaper_only_buf: crate::dbus::new_buffer(),
            #[cfg(feature = "frame_audit")]
            recorder: None,
        },
        registration_token,
        outputs,
    ))
}

impl DrmBackend {
    /// Epic #71 R-honest.7: release DRM master so another VT (text
    /// console fbcon, or a getty) can take over the display while
    /// halmasuit is backgrounded. Called from
    /// `HalmasuitState::handle_vt_relsig` on the kernel's relsig BEFORE
    /// it `VT_RELDISP`s the switch away.
    ///
    /// Idempotent (the underlying DROP_MASTER ioctl is no-op if we
    /// already don't hold master). Does NOT tear down the
    /// `DrmCompositor` — its CRTC / framebuffer state is preserved
    /// in our address space; only the kernel-side master designation
    /// is released. `resume()` reacquires.
    ///
    /// Note: pageflip attempts that race the master drop will EACCES.
    /// The render loop's existing DRM-error path swallows transient
    /// EACCES; the wallpaper-tick timer keeps polling so the next
    /// successful frame after `resume()` re-paints.
    ///
    /// # Errors
    /// Bubbles DROP_MASTER ioctl errno. The caller logs and continues —
    /// the VT switch proceeds regardless.
    pub fn pause(&mut self) -> io::Result<()> {
        self.discard_presentations();
        // DRM master is per-DEVICE: every per-CRTC `OutputSurface`
        // shares the one /dev/dri/card0 fd, so releasing once via any
        // surface drops the device's master designation.
        let Some(first) = self.outputs.first() else {
            return Ok(());
        };
        first
            .scanout
            .device_fd()
            .release_master_lock()
            .map_err(|e| io::Error::other(format!("DRM DROP_MASTER: {e}")))?;
        Ok(())
    }

    /// Epic #71 R-honest.7: re-acquire DRM master after the kernel
    /// switches back to halmasuit's home VT. Idempotent. Called from
    /// `HalmasuitState::handle_vt_acqsig` on the kernel's acqsig before
    /// it `VT_RELDISP(ackacq)`s.
    ///
    /// # Errors
    /// Bubbles SET_MASTER ioctl errno. If this fails the display
    /// stays blank — the caller (`handle_vt_acqsig`) logs loudly. The
    /// user can switch away + back to retry.
    pub fn resume(&self) -> io::Result<()> {
        // Per-device master (see `pause`): one acquire via any surface
        // reacquires for the whole device / all CRTCs.
        let Some(first) = self.outputs.first() else {
            return Ok(());
        };
        first
            .scanout
            .device_fd()
            .acquire_master_lock()
            .map_err(|e| io::Error::other(format!("DRM SET_MASTER: {e}")))?;
        Ok(())
    }

    pub fn set_overlay(&mut self, overlay: Option<crate::Overlay>) {
        self.overlay = overlay;
        self.overlay_buffer = None;
        self.overlay_text.clear();
    }

    /// Epic #71 R-honest.6: set the diagnostic text the overlay
    /// renders and invalidate the cached buffer so the next composite
    /// rebuilds the panel with the fresh content.
    pub fn set_overlay_text(&mut self, text: String) {
        if self.overlay_text != text {
            self.overlay_text = text;
            self.overlay_buffer = None; // force rebuild on next composite
        }
    }

    /// R8b-render: install the latest `CursorImageStatus` from the
    /// focused client (or halmasuit's own default). When the status
    /// transitions to a new Named icon, drop the cached buffer so
    /// the next render bakes the new pixmap from the xcursor theme.
    pub fn set_cursor_status(&mut self, status: smithay::input::pointer::CursorImageStatus) {
        let name_changed = match (&self.cursor.status, &status) {
            (
                smithay::input::pointer::CursorImageStatus::Named(a),
                smithay::input::pointer::CursorImageStatus::Named(b),
            ) => a != b,
            _ => true,
        };
        if name_changed {
            self.cursor.cached = None;
        }
        self.cursor.status = status;
    }

    /// R8b-render: latest pointer location in physical pixels. Called
    /// from main.rs's pointer-motion / touch handlers after they
    /// route the event through smithay's `PointerHandle`.
    pub fn set_pointer_location(
        &mut self,
        loc: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) {
        // All outputs use 1:1 scale, so logical == physical;
        // round-to-nearest for pixel alignment.
        #[allow(
            clippy::cast_possible_truncation,
            reason = "cursor position bounded by output dimensions, well within i32"
        )]
        let (x, y) = (loc.x.round() as i32, loc.y.round() as i32);
        self.cursor.pointer_loc = (x, y).into();
        self.cursor.has_moved = true;
    }

    /// R8b-render: build the cursor render element(s) for the current
    /// status + location. Returns empty when Hidden, the cached or
    /// freshly-baked Named pixmap when Named, or surface-tree
    /// elements when Surface. Always at index 0 (topmost — drawn LAST
    /// in front-to-back order).
    fn cursor_elements(&mut self, output: &Output) -> Vec<SceneElement> {
        use smithay::backend::renderer::element::Kind;
        use smithay::input::pointer::CursorImageStatus;

        // Skip the default-named cursor at boot before the user
        // moves the mouse. A client-attached cursor surface
        // (`set_cursor(surface)`) overrides this — that's an
        // explicit client request to display its own cursor and
        // honored regardless of `has_moved`.
        if !self.cursor.has_moved && !matches!(self.cursor.status, CursorImageStatus::Surface(_)) {
            return Vec::new();
        }
        let scale = smithay::utils::Scale::from(1.0);
        let pointer = self.cursor.pointer_loc - output.current_location().to_physical(1);
        match self.cursor.status.clone() {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Named(name) => {
                let name_str = name.name();
                let elapsed = self.cursor.started_at.elapsed();
                let needs_bake = self
                    .cursor
                    .cached
                    .as_ref()
                    .is_none_or(|c| c.name != name_str);
                if needs_bake {
                    let icons = self.cursor.theming.load_named(name_str);
                    let frame = icons.current_frame(elapsed);
                    #[allow(
                        clippy::cast_possible_wrap,
                        reason = "xcursor image dimensions ≤ a sane cursor size, fit i32"
                    )]
                    let size = (frame.width as i32, frame.height as i32);
                    let buf = MemoryRenderBuffer::from_slice(
                        &frame.pixels_rgba,
                        Fourcc::Argb8888,
                        size,
                        1,
                        smithay::utils::Transform::Normal,
                        None,
                    );
                    #[allow(
                        clippy::cast_possible_wrap,
                        reason = "hotspot ≤ image size ≤ sane cursor dimension; fits i32"
                    )]
                    let hotspot = (frame.xhot as i32, frame.yhot as i32);
                    self.cursor.cached = Some(CachedNamed {
                        name: name_str.to_owned(),
                        hotspot,
                        buffer: buf,
                    });
                }
                let cached = self
                    .cursor
                    .cached
                    .as_ref()
                    .expect("just baked above if needs_bake was true");
                let loc = smithay::utils::Point::from((
                    pointer.x - cached.hotspot.0,
                    pointer.y - cached.hotspot.1,
                ));
                match MemoryRenderBufferRenderElement::from_buffer(
                    &mut self.renderer,
                    loc.to_f64(),
                    &cached.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                ) {
                    Ok(el) => vec![SceneElement::Memory(el)],
                    Err(e) => {
                        tracing::warn!(error = %e, "cursor MemoryRenderBufferRenderElement::from_buffer");
                        Vec::new()
                    }
                }
            }
            CursorImageStatus::Surface(surface) => {
                // Client-attached cursor surface tree. Hotspot is on
                // the smithay-side `CursorImageSurfaceData` set by
                // `wl_pointer.set_cursor`'s hot_x/hot_y; smithay
                // tracks it via the surface's data map.
                let hotspot = smithay::wayland::compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<std::sync::Mutex<smithay::input::pointer::CursorImageAttributes>>()
                        .map_or((0, 0), |d| {
                            let l = d.lock().unwrap();
                            (l.hotspot.x, l.hotspot.y)
                        })
                });
                let loc =
                    smithay::utils::Point::from((pointer.x - hotspot.0, pointer.y - hotspot.1));
                let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                    smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                        &mut self.renderer,
                        &surface,
                        loc,
                        scale,
                        1.0,
                        Kind::Cursor,
                    );
                elements.into_iter().map(SceneElement::Surface).collect()
            }
        }
    }

    /// Build one frame's front-to-back render-element list (index 0 =
    /// topmost). Walks the output's LayerMap in scene z-order — top →
    /// bottom: Overlay, Top, the foreground xdg toplevel
    /// (greeter/session), Bottom, Background — wrapping each committed
    /// surface subtree as a `SceneElement::Surface`
    /// (`render_elements_from_surface_tree`; the renderer lazily
    /// imports committed `wl_shm` buffers as `GlesTexture`s during the
    /// draw). The wallpaper plane, when configured and visible, is
    /// appended LAST as the bottom-most element, so
    /// every surface composites over it and frame 0 (no surfaces) is
    /// already the wallpaper, never a solid clear (epic G1/R3/R6).
    /// The foreground toplevel sits above the wallpaper layers and
    /// below OSK/lock/notification overlays. The returned bit follows the
    /// camera marker through queueing until this particular scene flips.
    ///
    /// # Errors
    ///
    /// Bubbles any wallpaper-backend render error (the image backend
    /// is infallible after construction; shader/video backends may
    /// fail per-frame once they land).
    fn scene_elements(
        &mut self,
        output: &smithay::output::Output,
        foreground: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
        desktop_sample: Option<Instant>,
    ) -> io::Result<(Vec<SceneElement>, bool)> {
        use smithay::backend::renderer::element::Kind;
        use smithay::backend::renderer::element::surface::render_elements_from_surface_tree;
        use smithay::desktop::layer_map_for_output;
        use smithay::utils::Scale;
        use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

        // Avoid client surfaces, diagnostics and cursor buffers as
        // their owners disappear, including on timer-driven repaints.
        if self.shutdown_flips.is_some() {
            return self.shutdown_scene(output);
        }

        let scale = Scale::from(1.0);
        let map = layer_map_for_output(output);
        // R8b-render: cursor goes at INDEX 0 (topmost — drawn LAST in
        // front-to-back order). Build first so we can prepend at the
        // end without an extra Vec move.
        let cursor_elements = self.cursor_elements(output);
        let mut elements: Vec<SceneElement> = Vec::new();
        // A surface's popups (greeter dropdowns, menus) sit above it:
        // render is front-to-back, so they go first, topmost popup
        // first, each at the surface's origin plus its offset in the
        // popup tree less its own window-geometry origin.
        let mut push_surface_at =
            |renderer: &mut GlesRenderer,
             surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
             loc: smithay::utils::Point<i32, smithay::utils::Physical>| {
                let popups: Vec<_> =
                    smithay::desktop::PopupManager::popups_for_surface(surface).collect();
                for (popup, offset) in popups.into_iter().rev() {
                    let popup_loc = loc + (offset - popup.geometry().loc).to_physical(1);
                    let es: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                        render_elements_from_surface_tree(
                            renderer,
                            popup.wl_surface(),
                            popup_loc,
                            scale,
                            1.0,
                            Kind::Unspecified,
                        );
                    elements.extend(es.into_iter().map(SceneElement::Surface));
                }
                let es: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                    render_elements_from_surface_tree(
                        renderer,
                        surface,
                        loc,
                        scale,
                        1.0,
                        Kind::Unspecified,
                    );
                elements.extend(es.into_iter().map(SceneElement::Surface));
            };

        for which in [WlrLayer::Overlay, WlrLayer::Top] {
            for layer in map.layers_on(which) {
                let loc = map.layer_geometry(layer).map(|g| g.loc).unwrap_or_default();
                push_surface_at(
                    &mut self.renderer,
                    layer.wl_surface(),
                    (loc.x, loc.y).into(),
                );
            }
        }
        if let Some(top) = foreground {
            // Translate the desktop into this CRTC's viewport. Popups and
            // subsurfaces inherit the same translation, layers stay local.
            // Initramfs: the LUKS prompt is a self-sized window centered
            // over the wallpaper, which shows (and reacts) around it.
            let loc = if self.in_initramfs {
                let output_size = output
                    .current_mode()
                    .map_or((0, 0), |m| (m.size.w, m.size.h));
                // surface_size() is logical; at the single-output scale
                // of 1.0 it maps 1:1 to physical (same convention the
                // layer-geometry placement above uses).
                let surface_size =
                    smithay::backend::renderer::utils::with_renderer_surface_state(top, |s| {
                        s.surface_size()
                    })
                    .flatten()
                    .map_or((0, 0), |s| (s.w, s.h));
                centered_origin(output_size, surface_size).into()
            } else {
                let origin = output.current_location();
                (-origin.x, -origin.y).into()
            };
            push_surface_at(&mut self.renderer, top, loc);
        }
        for which in [WlrLayer::Bottom, WlrLayer::Background] {
            for layer in map.layers_on(which) {
                let loc = map.layer_geometry(layer).map(|g| g.loc).unwrap_or_default();
                push_surface_at(
                    &mut self.renderer,
                    layer.wl_surface(),
                    (loc.x, loc.y).into(),
                );
            }
        }
        drop(map);

        let marked = self.append_wallpaper(output, &mut elements, desktop_sample)?;
        // Epic #71 R3.2/R-honest.6: diagnostic overlay composites
        // above every surface (so it covers the focused app cleanly)
        // but BELOW the cursor (so the user can still see their
        // pointer). Insert at index 0 of `elements` now — after the
        // cursor logic below it'll move to index 1 (one below cursor).
        if self.overlay.is_some()
            && let Some(overlay) = self.build_overlay_element(output)
        {
            elements.insert(0, SceneElement::Memory(overlay));
        }
        #[cfg(feature = "seat-lab")]
        if let Some(badge) = self.capture_element(output) {
            elements.insert(0, SceneElement::Memory(badge));
        }
        // R8b-render: prepend cursor elements so they sit at index 0
        // (topmost). Smithay's render is front-to-back; the cursor
        // composites OVER all layers + foreground.
        if !cursor_elements.is_empty() {
            let mut combined = cursor_elements;
            combined.append(&mut elements);
            return Ok((combined, marked));
        }
        Ok((elements, marked))
    }
    fn shutdown_scene(
        &mut self,
        output: &smithay::output::Output,
    ) -> io::Result<(Vec<SceneElement>, bool)> {
        let mut elements = Vec::new();
        if self.overlay == Some(crate::Overlay::Kernel)
            && let Some(panel) = self.build_overlay_element(output)
        {
            elements.push(SceneElement::Memory(panel));
        }
        let marked = self.append_wallpaper(output, &mut elements, None)?;
        Ok((elements, marked))
    }

    /// The feed can only see the engine element. Share sample accounting
    /// with exports that do not need a host scene at all.
    fn wallpaper_element(
        &mut self,
        i: usize,
        occluded: bool,
        pass: feed::Pass,
        next: Option<Instant>,
    ) -> io::Result<Option<SceneElement>> {
        let surface = &mut self.outputs[i];
        let viewport = crate::desktop::viewport(&surface.output);
        let paced = !occluded
            && self.wallpaper.phase() == crate::wallpaper::Phase::Desktop
            && self.wallpaper.wants_continuous_render()
            && surface.presentation.can_coalesce()
            && surface.camera_sync.is_none()
            && surface.dissolve.is_none();
        if pass == feed::Pass::Scene {
            if paced {
                let clock = next.filter(|_| !surface.redraw.covered);
                if let Some(image) = surface
                    .background
                    .latest(clock, surface.presentation.period())
                {
                    return Ok(Some(image));
                }
            } else {
                surface.background = background::Background::default();
            }
        }
        let mut element = if pass == feed::Pass::Export
            && let Some(image) = surface.background.export_source(next)
        {
            image
        } else if let Some(image) = self.wallpaper.render_element(
            &mut self.renderer,
            viewport,
            self.desktop_size,
            occluded,
        )? {
            image
        } else {
            return Ok(None);
        };
        let export = surface.feed.requested
            && surface
                .feed
                .take_sample(pass, self.wallpaper.caches_viewports());
        if let Some(timing) = &mut surface.cadence {
            timing.wallpaper(&element, export);
        }
        if surface.background.requested {
            let size = [viewport.size.w, viewport.size.h];
            match surface.background.stage(
                &mut self.renderer,
                size,
                &element,
                self.wallpaper.retained(viewport, self.desktop_size),
            ) {
                Ok(Some(first)) => element = first,
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "dropped wallpaper sample"),
            }
        }
        if !export {
            return Ok(Some(element));
        }
        Ok(Some(surface.feed.sample(
            &mut self.renderer,
            &surface.output,
            element,
            self.wallpaper.wants_continuous_render(),
            surface.cadence.as_deref_mut(),
        )))
    }

    fn append_wallpaper(
        &mut self,
        output: &Output,
        elements: &mut Vec<SceneElement>,
        desktop_sample: Option<Instant>,
    ) -> io::Result<bool> {
        let mut marked = false;
        if let Some(slot) = wallpaper_slot(elements.len(), self.wallpaper.has_backend()) {
            debug_assert_eq!(slot, elements.len(), "wallpaper is the bottom-most element");
            let viewport = crate::desktop::viewport(output);
            let osize = viewport.size;
            // The primary audit takes a separate wallpaper-only snapshot.
            // Keep the whole stack for takeover retries and camera pulses too.
            let primary = output == &self.outputs[0].output;
            let transition = primary
                && (self.outputs[0].dissolve.is_some() || self.outputs[0].camera_sync.is_some());
            let i = self
                .outputs
                .iter()
                .position(|s| &s.output == output)
                .expect("configured output");
            let surface = &mut self.outputs[i];
            surface.redraw.covered = !transition
                && self.shutdown_flips.is_none()
                && coverage(osize.to_physical(1), elements, &[]) == Coverage::Hidden;
            // A newly opaque scene can go straight to scanout. Leave its
            // pull for the same offscreen pass as an already covered head.
            let occluded = surface.redraw.covered && !(primary && cfg!(feature = "frame_audit"));
            if occluded && (surface.feed.requested || surface.feed.subscribed()) {
                surface.background = background::Background::default();
                return Ok(false);
            }
            if let Some(element) =
                self.wallpaper_element(i, occluded, feed::Pass::Scene, desktop_sample)?
            {
                // Keep clients (including the LUKS prompt) above the dissolve.
                // The wallpaper itself remains the final, full-screen layer.
                if primary && let Some(dissolve) = &self.outputs[0].dissolve {
                    if let Some(frame) = dissolve.live_frame() {
                        elements.push(frame);
                    } else {
                        self.outputs[0].dissolve = None;
                        tracing::info!(connector = %output.name(), "firmware dissolve finished");
                    }
                }
                if primary
                    && self.shutdown_flips.is_none()
                    && self.outputs[0].dissolve.is_none()
                    && self.outputs[0]
                        .camera_sync
                        .as_ref()
                        .is_some_and(CameraSync::wants_marker)
                {
                    elements.push(camera_marker(&mut self.renderer, osize.w, osize.h)?);
                    marked = true;
                }
                elements.push(element);
            }
        }
        Ok(marked)
    }

    /// Only the boot picture may postpone the initial greeter. If a flip
    /// never arrives, retire the layer and recover on the next repaint.
    pub fn wait_for_boot_reveal(&mut self, expired: bool) -> bool {
        let primary = &mut self.outputs[0];
        if primary.dissolve.is_none() {
            return false;
        }
        if !expired {
            return true;
        }
        primary.dissolve = None;
        primary.redraw.dirty = true;
        tracing::warn!("firmware dissolve timed out before greeter");
        false
    }

    pub fn greeter_activity(&mut self) {
        if self.wallpaper.activity() {
            self.request_repaint();
        }
    }

    pub fn set_wallpaper_phase(&mut self, phase: crate::wallpaper::Phase) {
        self.clear_vrr();
        self.set_wallpaper_appearance(phase.into());
    }

    pub fn set_wallpaper_appearance(&mut self, appearance: crate::wallpaper::Appearance) {
        if self.wallpaper.set_appearance(appearance) {
            for head in &mut self.outputs {
                head.feed.next_sample = None;
                head.background = background::Background::default();
                if !head.redraw.covered {
                    head.redraw.dirty = true;
                }
            }
        }
    }

    pub const fn wallpaper_phase(&self) -> crate::wallpaper::Phase {
        self.wallpaper.phase()
    }

    pub fn mark_desktop_swap(&mut self) {
        if self.outputs[0].cadence.is_some() {
            let desktop_us = timing::now_us();
            for timing in self.outputs.iter_mut().filter_map(|o| o.cadence.as_mut()) {
                timing.desktop_swap(desktop_us);
            }
        }
    }

    /// Discard pending exports before replacing the login scene.
    pub fn retire_wallpaper_feed(&mut self) {
        for head in &mut self.outputs {
            head.feed = feed::Feed::default();
        }
    }

    /// All desktop surfaces and layers have already been retired. Never
    /// carry a dissolve or an undamaged head across the lock boundary.
    pub fn begin_lock(&mut self) {
        self.clear_vrr();
        self.discard_presentations();
        for head in &mut self.outputs {
            head.dissolve = None;
            head.presentation.begin_lock();
        }
        self.retry_lock();
    }

    pub fn retry_lock(&mut self) {
        for head in &mut self.outputs {
            if !head.presentation.lock_presented() {
                match &mut head.scanout {
                    Scanout::Compositor(c) => c.reset_buffer_ages(),
                    Scanout::CpuCopy(c) => c.invalidate_age(),
                }
            }
        }
    }

    pub fn lock_presented(&self) -> bool {
        let Some(first) = self.outputs.first() else {
            return false;
        };
        if !self.outputs.iter().all(|h| h.presentation.lock_presented()) {
            return false;
        }
        // The backend has a fixed layout. Before acknowledging, also
        // reject untracked active CRTCs (e.g. a skipped connector).
        let device = first.scanout.device_fd();
        device.resource_handles().is_ok_and(|resources| {
            resources.crtcs().iter().all(|&crtc| {
                self.outputs.iter().any(|head| head.crtc == crtc)
                    || device
                        .get_crtc(crtc)
                        .is_ok_and(|info| info.mode().is_none())
            })
        })
    }

    pub fn end_lock(&mut self) {
        for head in &mut self.outputs {
            head.presentation.end_lock();
        }
    }

    pub fn begin_shutdown(&mut self) {
        self.retire_wallpaper_feed();
        self.set_wallpaper_phase(crate::wallpaper::Phase::Shutdown);
        self.discard_presentations();
        self.outputs[0].dissolve = None;
        self.shutdown_flips = Some(0);
    }

    pub fn shutdown_flips(&self) -> u64 {
        self.shutdown_flips.unwrap_or(0)
    }

    /// Epic #71 R-honest.6: build the diagnostic-overlay render
    /// element — a full-output memory buffer holding a semitransparent
    /// dark backdrop with diagnostic text rasterized via the console-font
    /// blitter. The buffer is cached (`overlay_buffer`) and rebuilt
    /// only when `set_overlay_text` invalidates it, so a steady
    /// open overlay costs one upload, not one per frame. Returns
    /// `None` if the element can't be built (logged; the overlay just
    /// doesn't show that frame).
    fn build_overlay_element(
        &mut self,
        output: &smithay::output::Output,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        use smithay::backend::renderer::element::Kind;

        let size = output.current_mode()?.size;
        let kernel = self.overlay == Some(crate::Overlay::Kernel);
        let (w, h) = if kernel { (992, 436) } else { (size.w, size.h) };
        let scale = if kernel && size.w >= 2400 { 2 } else { 1 };
        let width = (w * scale).min(size.w);
        let height = (h * scale).min(size.h);
        let origin = (
            f64::from(size.w - width) / 2.0,
            f64::from(size.h - height) / 2.0,
        );
        if self.overlay_buffer.is_none() {
            self.overlay_buffer = Some(self.rasterize_overlay(w, h));
        }
        // Disjoint field borrows: `buffer` borrows `self.overlay_buffer`,
        // `from_buffer` borrows `self.renderer` — different fields, OK.
        let buffer = self.overlay_buffer.as_ref()?;
        match MemoryRenderBufferRenderElement::from_buffer(
            &mut self.renderer,
            smithay::utils::Point::from(origin),
            buffer,
            None,
            None,
            Some((width, height).into()),
            Kind::Unspecified,
        ) {
            Ok(el) => Some(el),
            Err(e) => {
                tracing::warn!(error = %e, "diagnostic overlay from_buffer failed");
                None
            }
        }
    }

    /// Rasterize the diagnostic overlay into a full-output RGBA buffer:
    /// a semitransparent dark backdrop (so the wallpaper/app dims but
    /// stays faintly visible — the Force-Quit look) with `overlay_text`
    /// blitted in light console-font glyphs at the top-left. Pure
    /// CPU work; called only when the cached buffer is invalidated.
    fn rasterize_overlay(&self, w: i32, h: i32) -> MemoryRenderBuffer {
        /// Backdrop: black at ~60% alpha. Premultiplied-safe (black is
        /// 0 in every channel regardless of alpha convention).
        const OVERLAY_BG: [u8; 4] = [0, 0, 0, 153];
        /// Text: opaque light grey (alpha 255 → premult == straight).
        const OVERLAY_FG: [u8; 4] = [220, 220, 220, 255];

        let wu = usize::try_from(w).expect("w >= 1");
        let hu = usize::try_from(h).expect("h >= 1");

        let mut px = vec![0_u8; wu * hu * 4];
        if self.overlay == Some(crate::Overlay::Kernel) {
            crate::kernel_log::draw_panel(&mut px, wu, hu, &self.overlay_text);
        } else {
            px.as_chunks_mut::<4>().0.fill(OVERLAY_BG);
            crate::console_font::blit_str(&mut px, wu, hu, 8, 8, &self.overlay_text, OVERLAY_FG);
        }

        // Same Fourcc/byte-order convention as the cursor path:
        // [R,G,B,A] bytes with Fourcc::Argb8888.
        MemoryRenderBuffer::from_slice(
            &px,
            Fourcc::Argb8888,
            (w, h),
            1,
            smithay::utils::Transform::Normal,
            None,
        )
    }

    pub fn surface_committed(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        local: Option<usize>,
    ) {
        let heads = local.map_or(0..self.outputs.len(), |i| i..i + 1);
        let callbacks = self.commits.commit(surface, heads.clone());
        if let Some(i) = local {
            self.outputs[i].redraw.dirty = true;
        }
        for head in &mut self.outputs[heads] {
            head.desktop_damage.callbacks |= callbacks;
            if let Some(timing) = &mut head.cadence {
                timing.window.commits += 1;
            }
        }
        if self.shutdown_flips.is_some() {
            self.commits.clear();
        }
    }

    pub fn discard_presentations(&mut self) {
        self.commits.clear();
        for surface in &mut self.outputs {
            surface.desktop_damage = redraw::DesktopDamage::default();
            if surface.cancel_prepared().is_some() {
                surface.redraw.dirty = true;
            }
            surface.presentation.discard();
        }
    }

    /// Render one frame with no foreground toplevel — the frame-0 /
    /// no-layers shape. The scene is the wallpaper plane (when
    /// configured); `clear_color` is the transient GL clear the
    /// wallpaper fully covers (epic G1/R6). With no wallpaper
    /// configured it is the legacy clear-only path used by
    /// non-visual integration tests. Returns `Ok(true)` if a frame
    /// was queued (non-empty damage), `Ok(false)` if nothing changed.
    ///
    /// # Errors
    ///
    /// Returns an error if `scene_elements`, `render_frame`, or
    /// `queue_frame` fail.
    pub fn render_one_frame(&mut self, clear_color: [u8; 4]) -> io::Result<bool> {
        self.render_layer_elements(None, clear_color)
    }

    /// Render a frame composed of the mapped layer-shell surfaces and
    /// the optional foreground toplevel over the wallpaper plane, on
    /// EVERY output (extended multi-output). Each output composites its
    /// own scene from its own `LayerMap` at its own size.
    /// See [`scene_elements`](Self::scene_elements) for z-order.
    ///
    /// # Errors
    ///
    /// Returns an error if `scene_elements`, `render_frame`, or
    /// `queue_frame` fail on any output.
    pub fn render_layer_elements(
        &mut self,
        foreground: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
        clear_color: [u8; 4],
    ) -> io::Result<bool> {
        self.render_all(foreground, clear_color, Repaint::Immediate)
    }

    /// Commits, cursor and overlay changes invalidate the scene. A
    /// busy head keeps its own request across any number of dispatches.
    pub fn request_repaint(&mut self) {
        for surface in &mut self.outputs {
            surface.redraw.dirty = true;
        }
    }

    /// Wake for the earliest animation or outstanding host fence check.
    /// A static head with no prepared frame needs no timer.
    pub fn next_animation(&self) -> Option<Duration> {
        let now = Instant::now();
        self.outputs
            .iter()
            .filter_map(|s| {
                if s.prepared.is_some() {
                    Some(render_sync::RECHECK)
                } else {
                    s.redraw
                        .deadline(s.presentation.in_flight(), now)
                        .map(|t| t.saturating_duration_since(now))
                }
            })
            .min()
    }

    /// A timer on the first connector must not run before a client
    /// frame on the last. Preserve connector order for transitions.
    fn render_order(&self, timing: Repaint, now: Instant) -> Vec<(usize, Work)> {
        let mut order: Vec<_> = self
            .outputs
            .iter()
            .enumerate()
            .filter_map(|(i, head)| {
                let work = head.redraw.work(
                    timing,
                    head.presentation.in_flight(),
                    head.prepared.is_some(),
                    head.feed.requested,
                    now,
                );
                (work != Work::Idle).then_some((i, work))
            })
            .collect();
        if matches!(timing, Repaint::Scheduled) {
            order.sort_by_key(|(i, work)| work.priority(self.outputs[*i].redraw.dirty));
        }
        order
    }

    /// Render ready heads together at the end of dispatch. Initial
    /// scanout and explicit scene transitions may also queue a successor
    /// behind an outstanding flip. Count one batch and audit the primary
    /// only when it actually queued a frame.
    pub fn render_all(
        &mut self,
        foreground: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
        clear_color: [u8; 4],
        timing: Repaint,
    ) -> io::Result<bool> {
        let mut error = None;
        let mut any = false;
        let now = Instant::now();
        let mut sample = None;
        let mut exports = Vec::new();
        // Frame-audit needs the PRIMARY output's element set after the
        // loop; capture it (only built under the feature gate).
        #[cfg(feature = "frame_audit")]
        let mut primary_audit: Option<(Output, Vec<SceneElement>)> = None;

        for (i, work) in self.render_order(timing, now) {
            let surface = &mut self.outputs[i];
            let result = match work {
                Work::Idle => continue,
                Work::Export => {
                    exports.push(i);
                    continue;
                }
                // Polling must never consume damage or sample another commit.
                Work::Submit => surface.submit_prepared(),
                Work::Scene => {
                    let next = *sample.get_or_insert_with(|| self.wallpaper.begin_frame());
                    let drawn = self.draw_scene(i, foreground, clear_color, timing, next);
                    let head = &self.outputs[i];
                    // A covered head skipped its wallpaper. A visible cached
                    // head left the same sample ready for a private copy.
                    if (head.feed.requested || head.background.requested)
                        && (head.redraw.covered || drawn.is_ok())
                    {
                        exports.push(i);
                    }
                    drawn
                }
            };
            match result {
                Ok(Some(elements)) => {
                    self.outputs[i].redraw.queued();
                    any = true;
                    #[cfg(feature = "frame_audit")]
                    {
                        let output = self.outputs[i].output.clone();
                        self.record_queued(i, &output, &elements, clear_color);
                        if i == 0 {
                            primary_audit = Some((output, elements));
                        }
                    }
                    #[cfg(not(feature = "frame_audit"))]
                    drop(elements);
                }
                Ok(None) => {}
                Err(e) => {
                    self.outputs[i].redraw.failed(now);
                    self.outputs[i].recover_vrr();
                    self.outputs[i].desktop_damage = redraw::DesktopDamage::default();
                    error.get_or_insert(e);
                }
            }
        }

        // Give ready scanouts priority over offscreen work. Both passes
        // share the same timeline, even on a dispatch with only pulls.
        for i in exports {
            let next = *sample.get_or_insert_with(|| self.wallpaper.begin_frame());
            let head = &mut self.outputs[i];
            if head.feed.requested {
                head.feed.next_sample = head.background.feed_deadline(next);
            }
            if let Err(error) = self.wallpaper_element(i, false, feed::Pass::Export, next) {
                tracing::warn!(%error, "dropped wallpaper sample");
            }
        }

        if any {
            // Advance the always-on render counter once per logical
            // frame. `audit_frame` reads (counter - 1) for
            // `Event::FrameRendered.frame_id` so the first emitted frame
            // is still id=0; production halmasuit exposes the
            // post-increment value via `frame_counter()` for the
            // shutdown-liveness line's `frames=N` field AND the
            // Compositor1 DBus `GetFrameCounter` (R-honest.1: same Arc).
            // `fetch_add` wraps on u64 overflow. Relaxed: one-way value
            // flow, no happens-before dependency on other fields.
            self.frame_counter
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

            // Best-effort offscreen readback of the PRIMARY output's
            // scene. An audit failure must never take down the
            // compositor (Epic #1 req 6/7).
            #[cfg(feature = "frame_audit")]
            if let Some((output, elements)) = primary_audit
                && let Err(e) = self.audit_frame(&output, &elements, clear_color)
            {
                tracing::warn!(error = %e, "frame_audit readback failed");
            }
        }

        error.map_or(Ok(any), Err)
    }

    fn draw_scene(
        &mut self,
        i: usize,
        foreground: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
        clear_color: [u8; 4],
        timing: Repaint,
        next_sample: Option<Instant>,
    ) -> io::Result<Option<Vec<SceneElement>>> {
        let surface = &mut self.outputs[i];
        // Keep unchanged commits alive through a replacement snapshot.
        let _replaced = surface.cancel_prepared();
        if surface.feed.requested {
            surface.feed.next_sample = next_sample;
        }
        let output = surface.output.clone();
        let result = self.render_output(i, &output, foreground, clear_color, timing, next_sample);
        let surface = &mut self.outputs[i];
        let next_sample = surface.background.deadline(next_sample);
        let deadline = if result.is_err() {
            // A failed scene cannot establish coverage. Keep the
            // existing stall backstop eligible for an animated head.
            surface.redraw.covered = false;
            None
        } else if surface.dissolve.is_some() {
            None
        } else if surface.prepared.is_none()
            && !surface.presentation.in_flight()
            && let Some(retry) = surface
                .background
                .retry(Instant::now(), surface.presentation.period())
        {
            Some(next_sample.map_or(retry, |due| due.min(retry)))
        } else {
            next_sample
        };
        surface
            .redraw
            .rendered(Instant::now(), surface.presentation.in_flight(), deadline);
        self.commits.finish_repaint(i);
        result
    }

    fn render_output(
        &mut self,
        i: usize,
        output: &Output,
        foreground: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
        clear_color: [u8; 4],
        repaint: Repaint,
        next_sample: Option<Instant>,
    ) -> io::Result<Option<Vec<SceneElement>>> {
        if let Some(timing) = &mut self.outputs[i].cadence {
            timing.scene();
        }
        let desktop_sample =
            next_sample.filter(|_| foreground.is_some() && matches!(repaint, Repaint::Scheduled));
        let (mut elements, marked) = self.scene_elements(output, foreground, desktop_sample)?;
        let surface = &mut self.outputs[i];
        // Only the settled desktop supplies a reusable sample deadline.
        // A transition, lock or recovery must take the normal presenter
        // path, even if its pixels match the last desktop scene.
        if !surface.prepare_vrr()
            && next_sample.is_some()
            && foreground.is_some()
            && matches!(repaint, Repaint::Scheduled)
            && surface.presentation.can_coalesce()
            && surface.dissolve.is_none()
            && surface.camera_sync.is_none()
        {
            let size = crate::desktop::viewport(output).size.to_physical(1);
            if !surface.desktop_damage.needs_frame(size, &elements) {
                return Ok(None);
            }
        } else {
            surface.desktop_damage = redraw::DesktopDamage::default();
        }
        let submission = primary::Submission::new(
            surface,
            &elements,
            repaint,
            foreground.is_some() && self.wallpaper.phase() == crate::wallpaper::Phase::Desktop,
        );
        let queued = render_one_output(
            surface,
            &self.commits,
            &mut self.renderer,
            &mut elements,
            clear_color,
            marked,
            submission,
        )?;
        Ok(queued.then_some(elements))
    }

    /// A static wallpaper needs flips only during the primary display's dissolve.
    #[must_use]
    pub fn wallpaper_wants_continuous(&self, output: &Output) -> bool {
        self.wallpaper.wants_continuous_render()
            || (self.outputs[0].dissolve.is_some() && output == &self.outputs[0].output)
    }

    /// Recover an animated output independently. A busy sibling cannot
    /// mask a stall or force a healthy head to repaint. A replacement
    /// wallpaper still needs to reach all outputs on the same tick.
    pub fn recover_wallpaper(
        &mut self,
        action: WallpaperTickAction,
        foreground: Option<&smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
        clear_color: [u8; 4],
    ) {
        if action == WallpaperTickAction::RenderAndSwapped {
            if let Err(e) = self.render_layer_elements(foreground, clear_color) {
                tracing::warn!(error = %e, "wallpaper fallback render failed");
            }
            return;
        }
        let now = Instant::now();
        for surface in &mut self.outputs {
            if surface.redraw.needs_repaint(action, now) {
                surface.redraw.dirty = true;
            }
        }
    }

    /// Total frames the render path has queued for scanout. Monotonic,
    /// wraps on u64 overflow. Read by the shutdown-liveness timer to
    /// prove (via the `frames=N` field of the liveness line) that the
    /// render loop is actually advancing through shutdown — not just
    /// that the calloop event loop is firing the liveness timer.
    #[must_use]
    pub fn frame_counter(&self) -> u64 {
        self.frame_counter
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Epic #71 R-honest.1: replace this backend's frame counter with
    /// the shared `CompositorObservability` counter so the render
    /// path, the shutdown-liveness line, `frame_audit`, and the
    /// Compositor1 DBus `GetFrameCounter` all observe ONE counter.
    /// Called by `main` after state construction and BEFORE the render
    /// loop starts, so the backend's initial own-counter is never
    /// incremented (no frames lost, no second copy).
    pub fn set_frame_counter(&mut self, shared: std::sync::Arc<std::sync::atomic::AtomicU64>) {
        self.frame_counter = shared;
    }

    /// frame_audit only: install the frame recorder `main` started from
    /// `HALMASUIT_RECORD_FRAMES`. Called before the initial render so the
    /// first presented frame is recorded.
    #[cfg(feature = "frame_audit")]
    pub fn set_recorder(&mut self, recorder: Option<crate::recorder::Recorder>) {
        self.recorder = recorder;
    }

    /// frame_audit only: submit the frame just queued on output `i` to the
    /// recorder. Call after successful queueing and before the frame
    /// counter advances, so `seq` is this logical frame's id.
    /// The readback failing skips the frame and never fails the render.
    #[cfg(feature = "frame_audit")]
    fn record_queued(
        &mut self,
        i: usize,
        output: &Output,
        elements: &[SceneElement],
        clear_color: [u8; 4],
    ) {
        if self.recorder.is_none() {
            return;
        }
        let seq = self
            .frame_counter
            .load(std::sync::atomic::Ordering::Relaxed);
        if matches!(self.outputs[i].scanout, Scanout::CpuCopy(_)) {
            self.record_split_queued(i, seq);
            return;
        }
        let mono_us = crate::recorder::monotonic_us();
        let name = output.name();
        let captured = self
            .read_frame_rgba(output, elements, clear_color)
            .and_then(|(rgba, w, h)| {
                Ok(crate::recorder::Frame {
                    output: name.clone(),
                    seq,
                    mono_us,
                    width: u32::try_from(w)
                        .map_err(|_| io::Error::other("recorder: width exceeds u32"))?,
                    height: u32::try_from(h)
                        .map_err(|_| io::Error::other("recorder: height exceeds u32"))?,
                    rgba,
                })
            });
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        match captured {
            Ok(frame) => recorder.submit(frame),
            Err(e) => recorder.skip(&name, seq, &e),
        }
    }

    /// frame_audit only: a render-node split frame was queued on output `i`.
    /// It is presented now when its render's flip was accepted; otherwise
    /// it waits behind the flip in flight and is recorded at completion.
    #[cfg(feature = "frame_audit")]
    fn record_split_queued(&mut self, i: usize, seq: u64) {
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        let surface = &mut self.outputs[i];
        let Scanout::CpuCopy(copy) = &mut surface.scanout else {
            return;
        };
        let presented = copy.take_presented();
        let action = if presented.is_some() {
            scanout_copy::FrameAction::Present
        } else {
            scanout_copy::FrameAction::Defer
        };
        let rendered = surface.seqs.frame_rendered(action, seq);
        if let Some(superseded) = rendered.superseded {
            halmasuit_introspect::emit(&halmasuit_introspect::Event::FrameSuperseded {
                frame_id: superseded,
            });
        }
        if let (Some(presented), Some(carried)) = (presented, rendered.presented) {
            submit_presented(recorder, &surface.output.name(), presented, carried);
        }
    }

    /// frame_audit only: the flip in flight on output `i` completed. The
    /// deferred frame it presents, if any, is recorded with the seq it
    /// carries.
    #[cfg(feature = "frame_audit")]
    fn record_split_completed(&mut self, i: usize) {
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        let surface = &mut self.outputs[i];
        let Scanout::CpuCopy(copy) = &mut surface.scanout else {
            return;
        };
        let carried = surface.seqs.flip_completed();
        let presented = copy.take_presented();
        if let (Some(presented), Some(carried)) = (presented, carried) {
            submit_presented(recorder, &surface.output.name(), presented, carried);
        }
    }

    /// Record whether halmasuit is running in the Phase-B initramfs.
    /// When set, the foreground toplevel (the LUKS prompt) is centered
    /// as a self-sized window rather than fullscreened. Called by `main`
    /// after state construction and BEFORE the render loop starts.
    pub const fn set_in_initramfs(&mut self, in_initramfs: bool) {
        self.in_initramfs = in_initramfs;
    }

    /// Re-render `elements` (+ the clear color) into an offscreen
    /// texture, read the pixels back to the CPU, analyze them, and
    /// emit `Event::FrameRendered`. Test-only — see Epic #1 req 6/7.
    ///
    /// We render a second time into our own target rather than reading
    /// back the `DrmCompositor` swapchain buffer: the swapchain frame
    /// is page-flip-owned and not portably CPU-mappable, whereas a
    /// fresh `Offscreen<GlesTexture>` + `ExportMem` is the canonical
    /// smithay screenshot path and yields pixel-identical content for
    /// the same element set and clear. The cost (an extra render +
    /// GPU→CPU sync) is exactly why this is feature-gated.
    #[cfg(feature = "frame_audit")]
    fn audit_frame(
        &mut self,
        output: &smithay::output::Output,
        elements: &[SceneElement],
        clear_color: [u8; 4],
    ) -> io::Result<()> {
        let (rgba, wu, hu) = self.read_frame_rgba(output, elements, clear_color)?;
        let stats = crate::frame_audit::analyze(&rgba, wu, hu);
        // Publish the frame for the D-Bus `Snapshot()` reader. A
        // poisoned lock must not abort the render loop.
        if let Ok(mut slot) = self.snapshot_buf.lock() {
            *slot = Some(crate::dbus::FrameBuf {
                rgba,
                width: wu,
                height: hu,
            });
        }
        // The caller (`render_one_frame`) bumped `frame_counter`
        // after `queue_frame` succeeded; subtract one so the first
        // frame is still emitted as id=0 (matches every existing
        // visual test's frame-id assumptions).
        halmasuit_introspect::emit(&halmasuit_introspect::Event::FrameRendered {
            frame_id: self
                .frame_counter
                .load(std::sync::atomic::Ordering::Relaxed)
                .wrapping_sub(1),
            pixel_count: stats.pixel_count,
            clear_pixel_count: stats.clear_pixel_count,
            black_pixel_count: stats.black_pixel_count,
            degenerate: stats.degenerate,
            phash: stats.phash,
        });
        // Wallpaper-plane-only auxiliary capture (closes C-G1: the
        // session-scene golden has niri's opaque fullscreen toplevel
        // covering the wallpaper plane, so all six matrix cells'
        // session goldens otherwise end up byte-identical). Re-render
        // ONLY the wallpaper element to an offscreen texture and
        // publish it to a separate slot the D-Bus
        // `SnapshotScene(path, "wallpaper-only")` call can read.
        //
        // We REUSE the wallpaper element the live render already
        // built — do NOT call `self.wallpaper.render_element` again.
        // Re-calling could consume another decoded video frame
        // and upload a texture, so the live render's NEXT frame would see
        // mid-frame state drift. Best-effort: a failure logs and
        // skips the publish so the main snapshot path keeps working.
        if let Err(e) = self.audit_wallpaper_only(output, elements, clear_color) {
            tracing::warn!(error = %e, "frame_audit wallpaper-only readback failed");
        }
        Ok(())
    }

    /// Render JUST the wallpaper element from `elements` (no cursor /
    /// no layers / no foreground toplevel) into an offscreen texture
    /// and publish the bytes to `wallpaper_only_buf`.
    ///
    /// Reuses the already-built wallpaper element from the live
    /// composition's `elements` slice to avoid advancing playback. If no
    /// wallpaper element is in the list (legacy-clear path), returns
    /// Ok without publishing.
    #[cfg(feature = "frame_audit")]
    fn audit_wallpaper_only(
        &mut self,
        output: &smithay::output::Output,
        elements: &[SceneElement],
        clear_color: [u8; 4],
    ) -> io::Result<()> {
        // Wallpaper variants live in the SceneElement enum.
        // `scene_elements` pushes the wallpaper at the bottom of the
        // front-to-back list (its `debug_assert_eq!(slot,
        // elements.len(), "wallpaper is the bottom-most element")`
        // pins this invariant), and the cursor is prepended AT THE
        // FRONT — so after cursor prepend the wallpaper is at the
        // back, i.e. `elements.last()`. `O(1)`; falls through to
        // `Ok(())` on the legacy-clear path where no wallpaper
        // element was pushed (the bottom element is then a layer or
        // toplevel, which the variant filter rejects).
        let Some(wallpaper_elem) = elements.last().filter(|e| {
            matches!(
                e,
                SceneElement::Wallpaper(_) | SceneElement::WallpaperShader(_)
            )
        }) else {
            return Ok(());
        };
        let one = std::slice::from_ref(wallpaper_elem);
        let (rgba, wu, hu) = self.read_frame_rgba(output, one, clear_color)?;
        if let Ok(mut slot) = self.wallpaper_only_buf.lock() {
            *slot = Some(crate::dbus::FrameBuf {
                rgba,
                width: wu,
                height: hu,
            });
        }
        Ok(())
    }

    /// Render `elements` (+ the clear color) into an offscreen texture
    /// and read it back as tightly-packed RGBA8 (`[R, G, B, A]` per
    /// pixel). Shared by `audit_frame` (analysis + `FrameRendered`)
    /// and the D-Bus `Snapshot()` publisher so the GL plumbing exists
    /// once. Returns `(rgba, width_px, height_px)`.
    ///
    /// Thin delegate to [`crate::offscreen::read_frame_rgba`] — the
    /// offscreen GLES render-target mechanism lives in its own cohesive
    /// `frame_audit`-gated module so production never compiles it.
    #[cfg(feature = "frame_audit")]
    fn read_frame_rgba(
        &mut self,
        output: &smithay::output::Output,
        elements: &[SceneElement],
        clear_color: [u8; 4],
    ) -> io::Result<(Vec<u8>, usize, usize)> {
        let color = xrgb_le_to_color32f(clear_color);
        crate::offscreen::read_frame_rgba(&mut self.renderer, output, elements, color)
    }

    /// Acknowledge a page-flip completion for the output scanning out
    /// on `crtc`. Called from the `DrmEvent::VBlank(crtc)` callback in
    /// calloop. Releases that output's previous front buffer for reuse.
    /// Returns the flipped `Output` (cloned) so the caller can drive
    /// per-output frame callbacks. Presentation feedback is resolved
    /// here from the scanout cookie. Returns `None` for an unknown CRTC
    /// or a vblank with no outstanding frame.
    ///
    /// # Errors
    ///
    /// Returns an error if smithay's `frame_submitted` reports an
    /// underlying DRM failure.
    pub fn frame_submitted(
        &mut self,
        crtc: crtc::Handle,
        meta: Option<smithay::backend::drm::DrmEventMetadata>,
    ) -> io::Result<Option<Output>> {
        let Some(i) = self.outputs.iter().position(|o| o.crtc == crtc) else {
            return Ok(None);
        };
        let surface = &mut self.outputs[i];
        if let Some(timing) = &mut surface.cadence {
            timing.dispatch();
        }
        let completed = match &mut surface.scanout {
            Scanout::Compositor(compositor) => compositor
                .frame_submitted()
                .map_err(|e| io::Error::other(format!("frame_submitted: {e}"))),
            Scanout::CpuCopy(copy) => copy.frame_submitted(&mut self.renderer),
        };
        if let Some(timing) = &mut surface.cadence {
            timing.completed(&completed);
        }
        surface.finish_vrr(completed.as_ref().ok().copied().flatten());
        if surface.refresh_dirty
            && let Some(listener) = &self.refresh_listener
        {
            surface.report_vrr(listener, true);
        }
        surface.presentation.set_variable(surface.vrr.enabled);
        let completion = surface
            .presentation
            .completed(&surface.output, &completed, meta);
        if matches!(completion, presentation::Completion::Invalid) {
            surface.desktop_damage = redraw::DesktopDamage::default();
        }
        if let Some(timing) = &mut surface.cadence {
            // The vblank still acknowledges the old frame if submitting
            // the deferred one failed. Never credit that failed successor.
            let acknowledged = match &completed {
                Ok(flipped) => flipped.is_some(),
                Err(_) => surface
                    .camera_sync
                    .as_mut()
                    .is_some_and(|sync| sync.deferred.take().is_some()),
            };
            if acknowledged {
                let timestamp = flip_timestamp(meta);
                timing.observe(&surface.output, timestamp);
                if let Some(sync) = &mut surface.camera_sync
                    && sync.completed(&surface.output, i == 0, timestamp)
                {
                    surface.camera_sync = None;
                }
            }
        }
        // A failed deferred submission can strand even a static
        // transition. Try the current scene again at end of dispatch.
        if completed.is_err() {
            surface.redraw.failed(Instant::now());
            surface.recover_vrr();
            surface.redraw.dirty = true;
        }
        if completed?.is_none() {
            return Ok(None);
        }
        let now = Instant::now();
        if let Some(dissolve) = &mut surface.dissolve {
            dissolve.presented();
        }
        if std::mem::take(&mut surface.inherited_flip) {
            tracing::info!(target: "halmasuit", connector = %surface.output.name(), ?crtc,
                "DRM takeover: inherited page flip completed");
        }
        if let Some(flips) = &mut self.shutdown_flips {
            *flips = flips.saturating_add(1);
        }
        #[cfg(feature = "frame_audit")]
        self.record_split_completed(i);
        let output = self.outputs[i].output.clone();
        let presentation = &self.outputs[i].presentation;
        let animate = self.wallpaper_wants_continuous(&output) && !presentation.in_flight();
        let wait = animate.then(|| presentation.callback_wait());
        let reply = presentation.reply_window();
        let redraw = &mut self.outputs[i].redraw;
        redraw.flipped(now, wait);
        if animate && matches!(completion, presentation::Completion::Client) {
            redraw.defer_wallpaper(now + reply);
        }
        Ok(Some(output))
    }
}

/// frame_audit only: submit one presented render-node split frame as
/// `seq`, or skip it when its pixels could not be read back.
#[cfg(feature = "frame_audit")]
fn submit_presented(
    recorder: &mut crate::recorder::Recorder,
    output: &str,
    presented: scanout_copy::Presented,
    seq: u64,
) {
    match presented.rgba {
        Ok(rgba) => recorder.submit(crate::recorder::Frame {
            output: output.to_owned(),
            seq,
            mono_us: presented.mono_us,
            width: presented.width,
            height: presented.height,
            rgba,
        }),
        Err(e) => recorder.skip(output, seq, &e),
    }
}

/// A failed page flip has not shown the picture. Discard both the
/// animation and its already-built layer so the retry, recorder and
/// frame audit all see the same wallpaper without advancing it twice.
fn cancel_dissolve(dissolve: &mut Option<Dissolve>, elements: &mut Vec<SceneElement>) {
    if dissolve.take().is_some() {
        elements.retain(|element| !matches!(element, SceneElement::Firmware(_)));
        tracing::info!("firmware dissolve skipped: modeset required");
    }
}

/// Composite `elements` over `clear_color` and queue the resulting frame
/// for scanout on one output. Free function (not a method) so the caller
/// can pass disjoint `&mut` borrows of `self.outputs[i]` and
/// `self.renderer`. Returns `Ok(true)` if a frame was rendered with
/// damage and queued, `Ok(false)` for no damage or a pending fence.
fn render_one_output(
    surface: &mut OutputSurface,
    commits: &presentation::Commits,
    renderer: &mut GlesRenderer,
    elements: &mut Vec<SceneElement>,
    clear_color: [u8; 4],
    marked: bool,
    mut submission: primary::Submission,
) -> io::Result<bool> {
    let color = xrgb_le_to_color32f(clear_color);
    if let Some(timing) = &mut surface.cadence {
        timing.render();
    }
    let cookie = surface.presentation.next_cookie();
    let mut synchronous_retry = false;
    let states = match &mut surface.scanout {
        Scanout::Compositor(compositor) => loop {
            let render_res = timing::measure_render(surface.cadence.as_deref(), || {
                compositor.render_frame(renderer, elements, color, submission.flags())
            })
            .map_err(|e| io::Error::other(format!("render_frame: {e}")))?;

            if render_res.is_empty {
                return Ok(false);
            }

            let direct = matches!(render_res.primary_element, PrimaryPlaneElement::Element(_));
            if let Some(timing) = &mut surface.cadence {
                timing.drawn(if direct {
                    timing::Primary::Direct
                } else {
                    timing::Primary::Gpu(submission.fallback(elements, &render_res.states))
                });
            }
            let point = match &render_res.primary_element {
                PrimaryPlaneElement::Swapchain(slot) => Some(&slot.sync),
                PrimaryPlaneElement::Element(_) => None,
            };
            let sync = RenderSync::prepare(
                point,
                render_res.needs_sync(),
                submission.can_defer && !synchronous_retry,
            )
            .inspect_err(|_| compositor.reset_buffer_ages())?;
            if sync == RenderSync::Pending {
                surface.prepared = Some(PreparedFrame {
                    fence: point.expect("only a swapchain frame can need sync").clone(),
                    feedback: commits.snapshot(&render_res.states),
                    elements: std::mem::take(elements),
                    marked,
                });
                return Ok(false);
            }
            if synchronous_retry {
                // commit_frame permits modesetting without first disconnecting
                // the display. It consumes the frame synchronously, with no
                // VBlank event. Queue a full repaint to start the normal loop.
                drop(render_res);
                compositor.commit_frame().map_err(io::Error::other)?;
                if let Some(sync) = &mut surface.camera_sync {
                    // A blocking modeset submits pixels but has no flip event.
                    sync.submitted(&surface.output);
                }
                compositor.reset_state().map_err(io::Error::other)?;
                synchronous_retry = false;
                continue;
            }
            let states = render_res.states;
            if let Some(timing) = &mut surface.cadence {
                timing.queue(sync);
            }
            match compositor.queue_frame(cookie) {
                Ok(()) => break states,
                Err(error) if direct => {
                    // A real flip can fail after TEST_ONLY. No cookie or
                    // feedback was published. Retry this exact scene once
                    // on the host swapchain, even for a static client.
                    tracing::warn!(%error, crtc = ?surface.crtc, "direct primary rejected");
                    submission.rejected();
                    compositor.reset_buffer_ages();
                }
                Err(FrameError::DrmError(error))
                    if surface.inherited_flip && takeover::requires_modeset(&error) =>
                {
                    // A rejected submission consumes the prepared frame.
                    tracing::warn!(%error, crtc = ?surface.crtc,
                        "DRM takeover: first flip rejected, retrying with modeset");
                    surface.inherited_flip = false;
                    cancel_dissolve(&mut surface.dissolve, elements);
                    compositor.reset_buffers();
                    synchronous_retry = true;
                }
                Err(error) => return Err(io::Error::other(format!("queue_frame: {error}"))),
            }
        },
        Scanout::CpuCopy(copy) => loop {
            let (result, states) = copy
                .render(
                    renderer,
                    elements,
                    color,
                    surface.inherited_flip,
                    cookie,
                    surface.cadence.as_deref_mut(),
                )
                .inspect_err(|_| surface.presentation.discard_deferred())?;
            match result {
                scanout_copy::RenderResult::Unchanged => return Ok(false),
                scanout_copy::RenderResult::Queued => break states,
                scanout_copy::RenderResult::RetryModeset => {
                    surface.inherited_flip = false;
                    cancel_dissolve(&mut surface.dissolve, elements);
                }
            }
        },
    };
    surface.queued(cookie, commits.snapshot(&states), marked);
    Ok(true)
}

impl OutputSurface {
    fn queued(&mut self, cookie: u64, feedback: presentation::Snapshot, marked: bool) {
        if let Some(timing) = &mut self.cadence {
            timing.queued(cookie, self.presentation.in_flight());
            if self.presentation.has_deferred() {
                timing.window.replaced += 1;
            }
        }
        self.queue_vrr(cookie);
        self.presentation.queued(feedback);
        if let Some(sync) = &mut self.camera_sync {
            if sync.in_flight.is_some() {
                sync.deferred = Some(marked);
            } else {
                sync.submitted(&self.output);
                sync.in_flight = Some(marked);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::renderer::element::Element;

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
        // A later failure before the next tick preserves the original deadline.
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

    #[test]
    fn watchdog_healthy_sibling_cannot_hide_a_stalled_head() {
        let start = Instant::now();
        let grace = Duration::from_secs(10);
        for stalled in 0..2 {
            let mut heads = [Redraw::default(), Redraw::default()];
            let healthy = 1 - stalled;
            assert!(watchdog_ready(&mut heads, start, true, false, grace));
            heads[healthy].queued();
            assert!(!watchdog_ready(
                &mut heads,
                start + grace,
                true,
                false,
                grace
            ));
            // Even when the first output stalls, sample the second on every tick.
            heads[stalled].queued();
            heads[healthy].queued();
            assert!(watchdog_ready(
                &mut heads,
                start + grace * 2,
                true,
                false,
                grace
            ));
            heads[stalled].covered = true;
            heads[healthy].queued();
            assert!(watchdog_ready(
                &mut heads,
                start + grace * 3,
                true,
                false,
                grace
            ));
            heads[healthy].queued();
            assert!(watchdog_ready(
                &mut heads,
                start + grace * 4,
                true,
                false,
                grace
            ));
        }
    }

    #[test]
    fn watchdog_static_failure_needs_a_queue_on_that_output() {
        let start = Instant::now();
        let grace = Duration::from_secs(10);
        let mut heads = [Redraw::default(), Redraw::default()];
        heads[1].covered = true;
        heads[1].failed(start);
        heads[0].queued();
        assert!(!watchdog_ready(
            &mut heads,
            start + grace,
            false,
            false,
            grace
        ));
        heads[1].queued();
        assert!(watchdog_ready(
            &mut heads,
            start + grace * 2,
            false,
            false,
            grace
        ));
        heads[0].failed(start + grace * 2);
        heads[1].failed(start + grace * 2);
        assert!(watchdog_ready(
            &mut heads,
            start + grace * 3,
            true,
            true,
            grace
        ));
        assert!(watchdog_ready(
            &mut heads,
            start + grace * 4,
            false,
            false,
            grace
        ));
    }

    fn wallpaper_occluded(
        size: smithay::utils::Size<i32, smithay::utils::Physical>,
        elements: &[impl Element],
    ) -> bool {
        coverage(size, elements, &[]) == Coverage::Hidden
    }

    #[test]
    fn hidden_wallpaper_has_no_work_while_an_opaque_sibling_pulls() {
        use smithay::backend::renderer::element::Kind;
        use smithay::backend::renderer::element::solid::{
            SolidColorBuffer, SolidColorRenderElement,
        };

        let size = (100, 40).into();
        let panel = |x| {
            let buffer = SolidColorBuffer::new((100, 40), [1.; 4]);
            SolidColorRenderElement::from_buffer(&buffer, (x, 0), 1., 1., Kind::Unspecified)
        };
        let background = panel(0);
        let dependencies = std::slice::from_ref(background.id());
        let scene = |x| coverage(size, &[panel(x), background.clone()], dependencies);
        let mut heads = [Redraw::default(), Redraw::default()];
        let start = Instant::now();
        for head in &mut heads {
            head.covered = true;
            head.rendered(start, true, Some(start + STALL));
            head.flipped(start, Some(Duration::ZERO));
        }
        assert!(!Redraw::needs_tick(false, heads.iter()));
        assert!(Redraw::needs_tick(true, heads.iter()), "decoder must drain");
        for frame in 1..=120 {
            let now = start + STALL * frame;
            for (head, x) in heads.iter().zip([0, 1]) {
                let inner = scene(x);
                assert_ne!(inner, Coverage::Exposed);
                let pull = inner == Coverage::Background;
                let work = head.work(Repaint::Scheduled, false, false, pull, now);
                assert_eq!(work, if x == 0 { Work::Idle } else { Work::Export });
                assert_eq!(head.deadline(false, now), None);
                assert!(!head.needs_repaint(WallpaperTickAction::RenderContinuous, now));
            }
        }

        // One newly exposed column wakes only the affected head, even
        // before the callback on the newly visible mirror is delivered.
        let now = start + STALL * 121;
        heads[0].dirty = true;
        assert_eq!(
            heads[0].work(Repaint::Scheduled, false, false, false, now),
            Work::Scene
        );
        heads[0].covered = wallpaper_occluded(size, &[panel(1)]);
        heads[0].rendered(now, false, Some(now + STALL));
        assert!(Redraw::needs_tick(false, heads.iter()));
        assert_eq!(heads[0].deadline(false, now), Some(now + STALL));
        assert_eq!(heads[1].deadline(false, now), None);
    }

    #[test]
    fn covered_pulls_export_without_a_flip_and_leave_client_damage_pending() {
        let now = Instant::now();
        let mut head = Redraw {
            covered: true,
            last_activity: Some(now),
            ..Redraw::default()
        };
        let pull = |head: &Redraw, busy| head.work(Repaint::Scheduled, busy, false, true, now);
        assert_eq!(pull(&head, false), Work::Export);
        assert_eq!(pull(&head, true), Work::Export);
        assert_eq!(head.deadline(false, now), None);
        head.dirty = true;
        assert_eq!(pull(&head, true), Work::Export);
        assert_eq!(pull(&head, false), Work::Scene);
        assert_eq!(
            head.work(Repaint::Scheduled, false, true, true, now),
            Work::Submit
        );
        assert_eq!(
            head.work(Repaint::Immediate, true, true, true, now),
            Work::Scene
        );
        head.dirty = false;
        head.covered = false;
        assert_eq!(pull(&head, false), Work::Scene);
        assert_eq!(pull(&head, true), Work::Idle);
    }

    #[test]
    fn all_connectors_submit_before_animated_or_offscreen_work() {
        let mut heads = [
            (Work::Scene, false, 0),
            (Work::Export, false, 1),
            (Work::Scene, true, 2),
            (Work::Submit, false, 3),
            (Work::Scene, true, 4),
        ];
        heads.sort_by_key(|(work, dirty, _)| work.priority(*dirty));
        assert_eq!(heads.map(|(_, _, i)| i), [3, 2, 4, 0, 1]);
    }

    #[test]
    fn variable_refresh_keeps_the_nominal_callback_budget() {
        let mut output = presentation::Presentation::new(120_000);
        let fixed = output.callback_wait();
        output.set_variable(true);
        assert_eq!(output.callback_wait(), fixed);
        output.set_variable(false);
        assert_eq!(output.callback_wait(), fixed);
    }

    #[test]
    fn early_wallpaper_pull_cannot_advance_a_scheduled_flip() {
        let now = Instant::now();
        let due = now + Duration::from_millis(5);
        let head = Redraw {
            animation: Some(due),
            ..Redraw::default()
        };
        assert_eq!(
            head.work(Repaint::Scheduled, false, false, true, now),
            Work::Export
        );
        assert_eq!(
            head.work(Repaint::Scheduled, false, false, true, due),
            Work::Scene
        );
    }

    #[test]
    fn paced_desktop_does_not_lose_every_fourth_slot_to_wallpaper() {
        let start = Instant::now();
        for rate in [60_000, 120_000, 144_000, 240_000] {
            for variable in [false, true] {
                let mut output = presentation::Presentation::new(rate);
                output.set_variable(variable);
                let window = output.reply_window();
                let period = Duration::from_secs(1) / u32::try_from(rate / 1000).unwrap();
                let sample = Duration::from_secs(1) / 30;
                let mut head = Redraw::default();
                let mut due = start + sample;
                for frame in 1..=600 {
                    let flip = start + period * frame;
                    head.dirty = true;
                    head.rendered(start + period * (frame - 1), true, Some(due));
                    head.flipped(flip, Some(output.callback_wait()));
                    head.defer_wallpaper(flip + window);
                    let reply = flip + period / 2;
                    assert!(!head.ready(Repaint::Scheduled, false, reply));
                    assert!(head.ready(Repaint::Immediate, false, flip));
                    head.dirty = true;
                    assert!(head.ready(Repaint::Scheduled, false, reply));
                    if reply >= due {
                        due += sample;
                    }
                }
            }
        }
    }

    #[test]
    fn idle_client_cannot_freeze_the_wallpaper_or_rearm_an_earlier_tick() {
        let now = Instant::now();
        let window = presentation::Presentation::new(120_000).reply_window();
        assert_eq!(window, Duration::from_micros(6250));
        for remaining in [Duration::ZERO, window / 2, window * 3] {
            let mut head = Redraw {
                animation: Some(now + remaining),
                ..Redraw::default()
            };
            head.defer_wallpaper(now + window);
            let due = now + remaining.max(window);
            assert_eq!(head.deadline(false, now), Some(due));
            assert!(head.ready(Repaint::Scheduled, false, due));
            head.rendered(due, false, None);
            head.defer_wallpaper(due + window);
            assert_eq!(head.deadline(false, due), None);
        }
    }

    #[test]
    fn commits_and_animation_share_one_slot_per_head() {
        let now = Instant::now();
        let wait = presentation::Presentation::new(120_000).callback_wait();
        assert_eq!(wait, Duration::from_millis(2));
        assert!(presentation::Presentation::new(240_000).callback_wait() < wait);
        let mut fast = Redraw::default();
        let mut slow = Redraw::default();
        for head in [&mut fast, &mut slow] {
            head.dirty = true;
            assert!(
                head.ready(Repaint::Scheduled, false, now),
                "wake a static display"
            );
            head.rendered(now, true, None);
            for _ in 0..4 {
                head.dirty = true;
                assert!(!head.ready(Repaint::Scheduled, true, now));
            }
        }
        assert!(
            slow.ready(Repaint::Immediate, true, now),
            "transition bypasses pending flip"
        );
        fast.flipped(now, Some(wait));
        assert!(
            fast.ready(Repaint::Scheduled, false, now),
            "already dirty at flip"
        );
        fast.rendered(now, true, None);
        fast.flipped(now, Some(wait));
        assert!(
            !fast.ready(Repaint::Scheduled, false, now),
            "allow callback client to reply"
        );
        assert!(
            fast.ready(Repaint::Scheduled, false, now + wait),
            "animate without a reply"
        );
        fast.dirty = true;
        assert!(
            fast.ready(Repaint::Scheduled, false, now),
            "reply preempts animation deadline"
        );
        assert!(!slow.ready(Repaint::Scheduled, true, now + wait));
        assert!(
            slow.ready(Repaint::Scheduled, true, now + STALL),
            "stalled static head retries"
        );
        slow.rendered(now + STALL, true, None);
        slow.flipped(now + STALL, None);
        assert!(
            !slow.ready(Repaint::Scheduled, false, now + STALL),
            "static stays idle"
        );
    }

    #[test]
    fn client_flips_and_no_damage_preserve_the_desktop_deadline_per_head() {
        let start = Instant::now();
        let wait = Duration::from_millis(2);
        let due = start + Duration::from_millis(33);
        let mut fast = Redraw::default();
        let mut slow = Redraw::default();
        for head in [&mut fast, &mut slow] {
            head.rendered(start, true, Some(due));
        }
        for ms in [8, 16, 24, 32] {
            let now = start + Duration::from_millis(ms);
            fast.flipped(now, Some(wait));
            assert_eq!(fast.deadline(false, now), Some(due));
            assert!(!fast.ready(Repaint::Scheduled, false, now));
            fast.dirty = true;
            assert!(fast.ready(Repaint::Scheduled, false, now));
            fast.rendered(now, ms != 32, Some(due));
        }
        assert!(fast.ready(Repaint::Scheduled, false, due));
        assert!(!slow.ready(Repaint::Scheduled, true, due));
        assert_eq!(slow.deadline(true, due), Some(start + STALL));
        slow.flipped(due, Some(wait));
        assert!(slow.ready(Repaint::Scheduled, false, due));
    }

    #[test]
    fn pull_on_a_covered_head_does_not_restart_animation_or_stall_recovery() {
        let now = Instant::now();
        let mut head = Redraw {
            covered: true,
            ..Redraw::default()
        };
        for deadline in [None, Some(now + Duration::from_millis(33))] {
            head.dirty = true;
            assert!(head.ready(Repaint::Scheduled, false, now));
            head.rendered(now, true, deadline);
            head.flipped(now, Some(Duration::ZERO));
            assert_eq!(head.deadline(false, now), None);
            assert!(!head.needs_repaint(WallpaperTickAction::RenderContinuous, now + STALL));
        }
        head.covered = false;
        head.rendered(now, true, None);
        head.flipped(now, Some(Duration::ZERO));
        assert!(head.ready(Repaint::Scheduled, false, now));
    }

    #[test]
    fn wallpaper_coverage_rejects_effects_and_independent_layer_alpha() {
        use smithay::backend::renderer::element::Id;
        use smithay::backend::renderer::utils::{CommitCounter, OpaqueRegions};
        use smithay::utils::{Buffer, Physical, Rectangle, Scale};

        struct Layer {
            id: Id,
            alpha: f32,
            effect: bool,
        }

        impl Element for Layer {
            fn id(&self) -> &Id {
                &self.id
            }
            fn current_commit(&self) -> CommitCounter {
                CommitCounter::default()
            }
            fn src(&self) -> Rectangle<f64, Buffer> {
                Rectangle::from_size((100., 40.).into())
            }
            fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
                Rectangle::from_size((100, 40).into())
            }
            fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
                OpaqueRegions::from_slice(&[self.geometry(scale)])
            }
            fn alpha(&self) -> f32 {
                self.alpha
            }
            fn is_framebuffer_effect(&self) -> bool {
                self.effect
            }
        }

        let layer = |alpha, effect| Layer {
            id: Id::new(),
            alpha,
            effect,
        };
        let size = (100, 40).into();
        assert!(wallpaper_occluded(size, &[layer(1., false)]));
        assert!(!wallpaper_occluded(size, &[layer(0.999, false)]));
        assert!(wallpaper_occluded(
            size,
            &[layer(1., false), layer(0.1, true)]
        ));
        assert!(!wallpaper_occluded(
            size,
            &[layer(0.1, true), layer(1., false)]
        ));
    }

    #[test]
    fn wallpaper_occlusion_matches_smithay_per_head() {
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::element::Kind;
        use smithay::backend::renderer::element::solid::{
            SolidColorBuffer, SolidColorRenderElement,
        };
        use smithay::utils::Transform;

        let size = (100, 40).into();
        let mut tracker = OutputDamageTracker::new(size, 1., Transform::Normal);
        let panel = |x, width, alpha| {
            let buffer = SolidColorBuffer::new((width, 40), [1.; 4]);
            SolidColorRenderElement::from_buffer(&buffer, (x, 0), 1., alpha, Kind::Unspecified)
        };
        let wallpaper = panel(0, 100, 1.);
        let mut check = |mut foreground: Vec<_>, visible| {
            let hidden = wallpaper_occluded(size, &foreground);
            foreground.push(wallpaper.clone());
            let (_, states) = tracker.damage_output(1, &foreground).unwrap();
            assert_eq!(states.states[wallpaper.id()].visible_area, visible);
            assert_eq!(hidden, visible == 0);
        };
        check(vec![], 4000);
        check(vec![panel(0, 100, 0.9)], 4000);
        // Same surface translated into adjacent output viewports.
        check(vec![panel(0, 100, 1.)], 0);
        check(vec![panel(-100, 100, 1.)], 4000);
        // Overlap cannot pay for a gap. A single column must keep animating.
        check(vec![panel(-10, 70, 1.), panel(50, 50, 1.)], 0);
        check(vec![panel(-10, 70, 1.), panel(50, 49, 1.)], 40);
    }

    #[test]
    fn wallpaper_recovery_only_repaints_stalled_heads_unless_the_source_changed() {
        use WallpaperTickAction::{Idle, RenderAndSwapped, RenderContinuous};
        let start = Instant::now();
        let now = start + Duration::from_millis(200);
        let heads = [Some(now), Some(start), None].map(|last_activity| Redraw {
            last_activity,
            ..Redraw::default()
        });
        assert_eq!(
            heads
                .each_ref()
                .map(|head| head.needs_repaint(RenderContinuous, now)),
            [false, true, true]
        );
        assert_eq!(
            heads.each_ref().map(|head| head.needs_repaint(Idle, now)),
            [false; 3]
        );
        assert_eq!(
            heads
                .each_ref()
                .map(|head| head.needs_repaint(RenderAndSwapped, now)),
            [true; 3]
        );
    }

    #[test]
    fn flip_windows_count_intervals_and_reset_on_missing_or_reversed_time() {
        let mut window = FlipWindow::default();
        for t in [Some(5), None, Some(1_000_005), Some(100), Some(400_100)] {
            assert_eq!(window.observe(t), None);
        }
        assert_eq!(
            window.observe(Some(1_100_100)),
            Some(FlipWindow {
                start_us: 100,
                flip_us: 1_100_100,
                intervals: 2,
                max_gap_us: 700_000,
                ..FlipWindow::default()
            })
        );
        assert_eq!(
            window.observe(Some(2_100_100)),
            Some(FlipWindow {
                start_us: 1_100_100,
                flip_us: 2_100_100,
                intervals: 1,
                max_gap_us: 1_000_000,
                ..FlipWindow::default()
            })
        );
    }

    /// `dev_t` for a DRM node with the given minor on major 226 (the DRM
    /// char major on Linux). Minors 0-63 are primary, 64-127 control,
    /// 128-191 render. The decision takes plain values, so no node is
    /// looked up in sysfs.
    fn drm_dev(minor: u32) -> libc::dev_t {
        libc::makedev(226, minor)
    }

    #[test]
    fn dmabuf_main_device_is_the_render_node_of_a_primary_device() {
        let card = drm_dev(0);
        let render = drm_dev(128);
        assert_eq!(
            dmabuf_feedback_main_device(card, NodeType::Primary, Ok::<_, io::Error>(Some(render))),
            Some(render)
        );
    }

    #[test]
    fn dmabuf_main_device_is_the_opened_node_when_it_is_already_render() {
        let render = drm_dev(128);
        assert_eq!(
            dmabuf_feedback_main_device(render, NodeType::Render, Ok::<_, io::Error>(None)),
            Some(render)
        );
    }

    #[test]
    fn dmabuf_main_device_is_the_configured_render_node() {
        let render = drm_dev(129);
        assert_eq!(
            select_dmabuf_main_device(Some(render), || Some(drm_dev(128))),
            Some(render)
        );
    }

    #[test]
    fn dmabuf_main_device_is_derived_when_no_render_node_is_configured() {
        assert_eq!(
            select_dmabuf_main_device(None, || Some(drm_dev(128))),
            Some(drm_dev(128))
        );
    }

    #[test]
    fn dmabuf_main_device_falls_back_without_a_render_node() {
        assert_eq!(
            dmabuf_feedback_main_device(drm_dev(0), NodeType::Primary, Ok::<_, io::Error>(None)),
            None
        );
    }

    #[test]
    fn dmabuf_main_device_falls_back_on_a_lookup_error() {
        let err = io::Error::other("sysfs unreadable");
        assert_eq!(
            dmabuf_feedback_main_device(drm_dev(0), NodeType::Primary, Err::<Option<_>, _>(err)),
            None
        );
    }

    #[test]
    fn centered_origin_centers_a_smaller_window() {
        // 480x240 prompt on a 1920x1080 output → ((1920-480)/2, (1080-240)/2).
        assert_eq!(centered_origin((1920, 1080), (480, 240)), (720, 420));
    }

    #[test]
    fn centered_origin_clamps_when_surface_exceeds_output() {
        // A surface at least as large as the output pins to the origin,
        // never a negative (off-screen top-left) offset.
        assert_eq!(centered_origin((100, 100), (200, 200)), (0, 0));
        assert_eq!(centered_origin((800, 600), (800, 600)), (0, 0));
    }

    /// Pin the `xrgb_le` byte ordering. The visual goldens depend on
    /// `[B, G, R, X]` little-endian; a refactor that transposes
    /// channels would trip this before any VM test runs.
    #[test]
    fn xrgb_le_pins_byte_order() {
        // #0a0014 → red=0x0a, green=0x00, blue=0x14
        // little-endian XRGB8888 → [B, G, R, X] = [0x14, 0x00, 0x0a, 0x00]
        assert_eq!(xrgb_le(0x0A, 0x00, 0x14), [0x14, 0x00, 0x0A, 0x00]);

        assert_eq!(xrgb_le(0xFF, 0x00, 0x00), [0x00, 0x00, 0xFF, 0x00]);
        assert_eq!(xrgb_le(0x00, 0xFF, 0x00), [0x00, 0xFF, 0x00, 0x00]);
        assert_eq!(xrgb_le(0x00, 0x00, 0xFF), [0xFF, 0x00, 0x00, 0x00]);
        assert_eq!(xrgb_le(0xFF, 0xFF, 0xFF), [0xFF, 0xFF, 0xFF, 0x00]);
    }

    /// Pin the `xrgb_le` → `Color32F` conversion. Reads the byte array
    /// back into floating-point RGB[1.0]A for smithay's `render_frame`.
    #[test]
    fn xrgb_le_to_color32f_round_trips_through_components() {
        let bytes = xrgb_le(0x0A, 0x00, 0x14);
        let color = xrgb_le_to_color32f(bytes);
        // Compare via f32 since Color32F's components are f32.
        let eps = 1.0 / 255.0 / 2.0;
        assert!((color.r() - f32::from(0x0A_u8) / 255.0).abs() < eps);
        assert!(color.g().abs() < eps);
        assert!((color.b() - f32::from(0x14_u8) / 255.0).abs() < eps);
        assert!((color.a() - 1.0).abs() < eps);
    }

    /// Pin the connector Interface → short-name prefix table used by
    /// `services.halmasuit.rendering.primaryOutput` matching. The
    /// exact spellings come from libdrm's drmModeGetConnectorName +
    /// what wlr-randr / niri surface; users will type these in their
    /// config so they must not drift.
    #[test]
    fn interface_prefix_pins_canonical_wayland_short_names() {
        use smithay::reexports::drm::control::connector::Interface;
        assert_eq!(interface_prefix(Interface::DisplayPort), "DP");
        assert_eq!(interface_prefix(Interface::HDMIA), "HDMI-A");
        assert_eq!(interface_prefix(Interface::HDMIB), "HDMI-B");
        assert_eq!(interface_prefix(Interface::EmbeddedDisplayPort), "eDP");
        assert_eq!(interface_prefix(Interface::DVII), "DVI-I");
        assert_eq!(interface_prefix(Interface::DVID), "DVI-D");
        assert_eq!(interface_prefix(Interface::VGA), "VGA");
        assert_eq!(interface_prefix(Interface::Virtual), "Virtual");
        // Unknown is the explicit fallback both for the named variant
        // and for any future #[non_exhaustive] additions.
        assert_eq!(interface_prefix(Interface::Unknown), "Unknown");
    }

    // The wallpaper z-order contract is unit-tested by
    // `crate::wallpaper::tests::wallpaper_is_the_bottom_most_element`
    // — the `wallpaper_slot` helper now lives there alongside the
    // engine that consumes it.
}
