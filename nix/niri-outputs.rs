//! Halmasuit supplies one input and session boundary (winit's xdg toplevel).
//! Each physical monitor gets its own Niri output and EGL window below it.
use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::task::{self, Wake, Waker};
use std::time::Duration;

use anyhow::{ensure, Context};
use calloop::LoopSignal;
use smithay::backend::egl::{EGLError, EGLSurface, SwapBuffersError};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Id, RenderElement, RenderElementStates};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Bind, Frame, Renderer};
use smithay::backend::winit::WinitGraphicsBackend;
use smithay::desktop::layer_map_for_output;
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::winit::platform::wayland::Window;
use smithay::utils::{ClockSource, Monotonic, Physical, Rectangle, Transform};
use smithay::wayland::presentation::Refresh;
use smithay::wayland::shell::wlr_layer::Layer;
use wayland_client::backend::{ObjectId, WaylandError};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_callback, wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry::WlRegistry,
    wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
};
use wayland_client::protocol::{wl_pointer, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_egl::WlEglSurface;
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};

use crate::backend::{tty, RenderResult};
use crate::niri::{Hosted, Niri, RedrawState};
use crate::render_helpers::RenderTarget;
use niri_config::OutputName;

#[path = "coverage.rs"]
mod coverage;
use coverage::{coverage, Coverage};

mod refresh {
    use wayland_client;
    use wayland_client::protocol::wl_surface;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::{WL_SURFACE_INTERFACE, wl_surface_interface};
        wayland_scanner::generate_interfaces!("refresh.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("refresh.xml");
}
use refresh::halmasuit_refresh_v1::{self, HalmasuitRefreshV1};

type Graphics = WinitGraphicsBackend<GlesRenderer>;

pub(super) const DESKTOP_TITLE: &str = "niri (hosted desktop)";
const LOCKED_TITLE: &str = "niri (hosted locked)";

pub(super) struct Head {
    pub output: Output,
    /// Damage relative to this head's last submitted frame.
    pub damage: OutputDamageTracker,
    pub target: Option<Target>,
}

// Drop the EGL window before the Wayland surface, and all children before
// the parent window owning the display.
pub(super) struct Target {
    egl: EGLSurface,
    /// Repair history for the buffers of this EGL window only.
    repaint: OutputDamageTracker,
    has_buffer_age: bool,
    locked: bool,
    opaque: bool,
    surface: WlSurface,
    role: WlSubsurface,
    submitted: bool,
    fullscreen: (bool, bool),
    prefer_vrr: bool,
}

pub(super) struct Host {
    compositor: WlCompositor,
    queue: EventQueue<Events>,
    events: Events,
    presentation: Option<wp_presentation::WpPresentation>,
    warp: Option<WpPointerWarpV1>,
    mapped: bool,
    locked_title: bool,
    refresh: Option<(HalmasuitRefreshV1, WlSurface)>,
    waker: Option<Waker>,
}

// The host and the session can use different GPUs. Resolve the exact
// scanout connector, and fall back to its short name if EDID is unavailable.
fn output_name(card: Option<u32>, connector: String) -> OutputName {
    let info = card.and_then(|card| {
        if connector.is_empty() || connector.contains('/') {
            return None;
        }
        let path = format!("/sys/class/drm/card{card}-{connector}/edid");
        let bytes = std::fs::read(path).ok()?;
        libdisplay_info::info::Info::parse_edid(&bytes).ok()
    });
    OutputName {
        connector,
        make: info.as_ref().and_then(|i| i.make()),
        model: info.as_ref().and_then(|i| i.model()),
        serial: info.as_ref().and_then(|i| i.serial()),
    }
}

impl Host {
    pub fn connect(backend: &mut Graphics) -> anyhow::Result<(Self, Vec<Head>)> {
        let window = backend.window();
        // Niri renders the pointer into the hosted outputs.
        window.set_cursor_visible(false);
        // Share Winit's backend so its pump thread also wakes on events
        // for our children. A second libwayland queue on the same display
        // can have pending events while Winit sees an empty socket.
        let parent = window
            .cast_ref::<Window>()
            .context("hosted niri needs a Wayland window")?
            .surface()
            .clone();
        let conn = Connection::from_backend(
            parent
                .backend()
                .upgrade()
                .context("Wayland display closed")?,
        );
        let (globals, mut queue) = registry_queue_init::<Events>(&conn)?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=5, ())?;
        let sub: WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
        let presentation = globals.bind(&qh, 1..=2, ()).ok();
        // Winit only exposes cursor position hints for locked pointers.
        // Observe enter/leave on the same seat and parent while Winit
        // remains the sole source of motion and buttons for Niri.
        let warp = globals.bind(&qh, 1..=1, ()).ok();
        if warp.is_some() {
            let _: wl_seat::WlSeat = globals.bind(&qh, 3..=7, parent.clone())?;
        }
        let mut events = Events::default();
        let mut refresh = None;
        if let Ok(observer) = globals.bind::<HalmasuitRefreshV1, _, _>(&qh, 1..=2, ()) {
            observer.watch(&parent);
            if observer.version() >= 2 {
                // Startup only, before matching Niri's output configuration.
                queue.roundtrip(&mut events)?;
                refresh = Some((observer, parent.clone()));
            }
        }
        let empty = compositor.create_region(&qh, ());
        // Winit seeds its list from the registry and can also append the
        // same outputs on initial new_output callbacks. Deduplicate by
        // wl_output identity before creating workspaces or EGL targets.
        let mut monitors: Vec<_> = window.available_monitors().collect();
        monitors.sort_unstable_by_key(|monitor| monitor.native_id());
        monitors.dedup_by_key(|monitor| monitor.native_id());
        ensure!(!monitors.is_empty(), "Halmasuit advertised no monitors");
        let ctx = backend.renderer().egl_context();
        let has_buffer_age = ctx
            .display()
            .extensions()
            .iter()
            .any(|ext| ext == "EGL_EXT_buffer_age");
        let mut heads = Vec::new();
        for monitor in monitors {
            let name = monitor
                .name()
                .context("missing wl_output name")?
                .into_owned();
            let pos = monitor.position().context("missing output position")?;
            let mode = monitor
                .current_video_mode()
                .context("missing current mode")?;
            let size = (
                i32::try_from(mode.size().width)?,
                i32::try_from(mode.size().height)?,
            )
                .into();
            let refresh = i32::try_from(
                mode.refresh_rate_millihertz()
                    .context("missing refresh")?
                    .get(),
            )?;
            let mode = Mode { size, refresh };
            let identity = output_name(events.card, name.clone());
            let output = Output::new(
                name.clone(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: identity.make.clone().unwrap_or_else(|| "Unknown".into()),
                    model: identity.model.clone().unwrap_or_else(|| "Unknown".into()),
                    serial_number: identity.serial.clone().unwrap_or_else(|| "Unknown".into()),
                },
            );
            let origin = (pos.x, pos.y).into();
            output.user_data().insert_if_missing(|| Hosted {
                origin,
                wallpaper_hidden: Default::default(),
                wallpaper_revealed: Default::default(),
            });
            output.user_data().insert_if_missing(|| identity);
            output.change_current_state(Some(mode), None, None, Some(origin));
            output.set_preferred(mode);

            let surface = compositor.create_surface(&qh, ());
            // Pointer and touch stay in the parent's desktop coordinates.
            surface.set_input_region(Some(&empty));
            let role = sub.get_subsurface(&surface, &parent, &qh, ());
            role.set_position(pos.x, pos.y);
            let native = WlEglSurface::new(surface.id(), size.w, size.h)?;
            // SAFETY: the display and config belong to the same EGL context
            // that binds this surface. The target keeps its wl_surface alive.
            let egl = unsafe {
                EGLSurface::new(
                    ctx.display(),
                    ctx.pixel_format().context("missing EGL format")?,
                    ctx.config_id(),
                    native,
                )?
            };
            // Winit EGL needs a Y flip. Apply it to the target only so clients
            // see a normal, untransformed monitor.
            heads.push(Head {
                output,
                damage: OutputDamageTracker::new(size, 1., Transform::Flipped180),
                target: Some(Target {
                    egl,
                    has_buffer_age,
                    repaint: OutputDamageTracker::new(size, 1., Transform::Flipped180),
                    locked: false,
                    opaque: false,
                    surface,
                    role,
                    submitted: false,
                    fullscreen: (false, false),
                    prefer_vrr: false,
                }),
            });
        }
        empty.destroy();
        heads.sort_by_key(|head| head.output.current_location().x);
        Ok((
            Self {
                compositor,
                waker: None,
                queue,
                events,
                refresh,
                presentation,
                warp,
                mapped: false,
                locked_title: false,
            },
            heads,
        ))
    }

    pub fn warp_pointer(&self, x: f64, y: f64) {
        if let (Some(warp), Some(pointer), Some((surface, serial))) =
            (&self.warp, &self.events.pointer, &self.events.enter)
        {
            warp.warp_pointer(surface, pointer, x, y, *serial);
            // This is Winit's connection. Its normal pump retries on EAGAIN.
            let _ = self.queue.flush();
        }
    }

    // Only publish changes in the appearance of the active workspace on
    // each head. The host sees the outer desktop as permanently fullscreen.
    // Never include the title, PID or app ID of the inner window.
    pub fn update_title(
        &mut self,
        backend: &Graphics,
        heads: &mut [Head],
        niri: &Niri,
        locked: bool,
    ) {
        let mut preference_changed = false;
        let mut changed = self.locked_title != locked;
        self.locked_title = locked;
        for head in &mut *heads {
            let Some(target) = &mut head.target else {
                continue;
            };
            let state = niri
                .layout
                .monitor_for_output(&head.output)
                .filter(|_| !locked)
                .map(|monitor| {
                    (
                        monitor
                            .active_workspace_ref()
                            .is_active_pending_fullscreen(),
                        monitor.fullscreen_window_above_top_layer().is_some(),
                    )
                })
                .unwrap_or_default();
            // Keep window rules inside Niri. The TTY and hosted paths share
            // refresh_on_demand_vrr; the host confirms the actual flip.
            if let Some((observer, root)) = &self.refresh {
                let name = head.output.user_data().get::<OutputName>().unwrap();
                let wanted = state.1 && niri.config.borrow().outputs.find(name).is_some_and(|config| {
                    config.is_vrr_always_on()
                        || (config.is_vrr_on_demand() && niri.output_state[&head.output].on_demand_vrr_enabled)
                });
                if target.prefer_vrr != wanted {
                    observer.prefer_vrr(root, head.output.name(), u32::from(wanted));
                    target.prefer_vrr = wanted;
                    preference_changed = true;
                }
            }
            changed |= target.fullscreen != state;
            target.fullscreen = state;
        }
        if !changed {
            if preference_changed {
                let _ = self.queue.flush();
            }
            return;
        }
        let mut title = if locked { LOCKED_TITLE } else { DESKTOP_TITLE }.to_owned();
        for head in heads {
            let Some(target) = &head.target else { continue };
            let (requested, visible) = target.fullscreen;
            if requested {
                title.push_str(" requested:");
                title.push_str(&head.output.name());
            }
            if visible {
                title.push_str(" fullscreen:");
                title.push_str(&head.output.name());
            }
        }
        backend.window().set_title(&title);
        if let Err(err) = self.queue.flush() {
            warn!("could not flush hosted window title: {err}");
        }
    }

    pub fn render(
        &mut self,
        backend: &mut Graphics,
        heads: &mut [Head],
        output: &Output,
        niri: &mut Niri,
        elements: &[impl RenderElement<GlesRenderer>],
    ) -> anyhow::Result<RenderResult> {
        let head = heads.iter_mut().find(|h| h.output == *output).unwrap();
        let size = output.current_mode().unwrap().size;
        let locked = niri.is_locked();
        // An XRGB background can make the parent opaque all by itself.
        // Only use elements above the background and its blur inputs as
        // proof that the subscriber can sleep. The mirror is omitted from
        // this output pass but can still be sampled by an xray effect.
        let mut background: Vec<_> = layer_map_for_output(output)
            .layers()
            .filter(|layer| layer.layer() == Layer::Background)
            .map(|layer| Id::from_wayland_resource(layer.wl_surface()))
            .collect();
        let xray = &niri.output_state[output].xray;
        for buffers in [&xray.background, &xray.backdrop] {
            background.push(buffers[RenderTarget::Output as usize].borrow().id().clone());
        }
        let coverage = coverage(size, elements, &background);
        let opaque = !locked && coverage != Coverage::Exposed;
        let hosted = output.user_data().get::<Hosted>().unwrap();
        let hidden = locked || coverage == Coverage::Hidden;
        let was_hidden = hosted.wallpaper_hidden.replace(hidden);
        hosted.wallpaper_revealed.set(was_hidden && !hidden);
        if hidden != was_hidden {
            info!("hosted wallpaper hidden={hidden} output={}", output.name());
        }
        let target = head.target.as_ref().unwrap();
        if target.locked != locked || target.opaque != opaque {
            // Never carry pre-lock pixels or an old coverage proof across a transition.
            head.invalidate();
        }

        // Smithay recreates the EGL window on BAD_SURFACE. Retry once with
        // fresh histories, keeping the synchronized first map all-or-nothing.
        let mut retry = true;
        loop {
            // Scene damage compares against the last swap. An old (or unknown)
            // back buffer alone must never cause a new frame on an idle head.
            let (damage, states) = head.damage.damage_output(1, elements)?;
            niri.update_primary_scanout_output(output, &states);
            let Some(damage) = damage else {
                niri.take_presentation_feedbacks(output, &states)
                    .discarded();
                let next = niri.output_state[output]
                    .frame_clock
                    .next_presentation_time();
                tty::queue_estimated_vblank_timer(niri, output.clone(), next);
                return Ok(RenderResult::NoDamage);
            };
            let target = head.target.as_mut().unwrap();
            let wait = niri
                .config
                .borrow()
                .debug
                .wait_for_frame_completion_before_queueing;
            let states = target.paint(backend.renderer(), elements, states, wait)?;
            let qh = self.queue.handle();
            if target.opaque != opaque {
                if opaque {
                    let region = self.compositor.create_region(&qh, ());
                    region.add(0, 0, size.w, size.h);
                    target.surface.set_opaque_region(Some(&region));
                    region.destroy();
                } else {
                    target.surface.set_opaque_region(None);
                }
            }
            let frame = target.surface.frame(&qh, output.clone());
            let feedbacks = self.events.outputs.entry(output.clone()).or_default();
            let request = self
                .presentation
                .as_ref()
                .filter(|_| feedbacks.pending.len() < MAX_PENDING_PER_OUTPUT)
                .map(|p| p.feedback(&target.surface, &qh, output.clone()));
            // EGL damage is relative to the front buffer. Repairs of older
            // back buffers are private to this renderer.
            let mut damage = egl_damage(size.h, damage);
            match target.egl.swap_buffers(Some(&mut damage)) {
                Err(SwapBuffersError::EGLSwapBuffers(EGLError::BadSurface)) if retry => {
                    retry = false;
                    head.invalidate();
                    continue;
                }
                result => result?,
            }

            feedbacks.frame = Some(frame.id());
            let mut feedback = niri.take_presentation_feedbacks(output, &states);
            if let Some(request) = request {
                feedbacks.pending.insert(request.id(), feedback);
            } else {
                feedback.discarded();
            }
            target.locked = locked;
            target.opaque = opaque;
            target.submitted = true;
            break;
        }

        if !self.mapped && heads.iter().all(|h| h.target.as_ref().unwrap().submitted) {
            self.map(backend, heads)?;
        }
        // Winit retries a full shared socket on its next pump.
        match self.queue.flush() {
            Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => (),
            result => result?,
        }

        let state = niri.output_state.get_mut(output).unwrap();
        if let RedrawState::WaitingForEstimatedVBlankAndQueued(token) = state.redraw_state {
            niri.event_loop.remove(token);
        }
        state.frame_callback_sequence = state.frame_callback_sequence.wrapping_add(1);
        state.redraw_state = RedrawState::WaitingForVBlank {
            redraw_needed: false,
        };
        Ok(RenderResult::Submitted)
    }

    // Commit the transparent input root exactly once, after every child
    // has a buffer. Subsequent swaps are independent of the other heads.
    fn map(&mut self, backend: &mut Graphics, heads: &[Head]) -> anyhow::Result<()> {
        let size = backend.window_size();
        {
            let (renderer, mut fb) = backend.bind()?;
            let mut frame = renderer.render(&mut fb, size, Transform::Normal)?;
            frame.clear([0.; 4].into(), &[Rectangle::from_size(size)])?;
            let _ = frame.finish()?;
        }
        backend.submit(None)?;
        for head in heads {
            head.target.as_ref().unwrap().role.set_desync();
        }
        self.mapped = true;
        Ok(())
    }

    // Winit pumps the shared Wayland socket. Only dispatch events on our
    // private queue here, never register a second reader for the same fd.
    pub fn dispatch(
        &mut self,
        niri: &mut Niri,
        ipc: &std::sync::Mutex<super::IpcOutputMap>,
    ) {
        // Winit may dispatch the shared backend during its final pre-sleep
        // pump. Arm the Rust queue's waker as part of draining it.
        let waker = self
            .waker
            .get_or_insert_with(|| Waker::from(Arc::new(WakeLoop(niri.stop_signal.clone()))));
        let mut cx = task::Context::from_waker(waker);
        if let task::Poll::Ready(Err(err)) =
            self.queue.poll_dispatch_pending(&mut cx, &mut self.events)
        {
            error!("host event dispatch failed: {err}");
            niri.stop_signal.stop();
            return;
        }
        for (name, (supported, enabled)) in self.events.refresh.drain() {
            let Some(output) = niri.output_state.keys().find(|o| o.name() == name).cloned() else {
                continue;
            };
            niri.output_state.get_mut(&output).unwrap().frame_clock.set_vrr(enabled);
            if let Some(head) = ipc.lock().unwrap().values_mut().find(|o| o.name == name) {
                head.vrr_supported = supported;
                head.vrr_enabled = enabled;
                niri.ipc_outputs_changed = true;
            }
        }
        for (output, time) in self.events.presented.drain(..) {
            let state = niri.output_state.get_mut(&output).unwrap();
            state.frame_clock.presented(time);
        }
        for output in self.events.ready.drain(..) {
            let state = niri.output_state.get_mut(&output).unwrap();
            let RedrawState::WaitingForVBlank { redraw_needed } =
                mem::take(&mut state.redraw_state)
            else {
                unreachable!("frame callback without submission");
            };
            if redraw_needed || state.unfinished_animations_remain {
                niri.queue_redraw(&output);
            } else {
                niri.send_frame_callbacks(&output);
            }
        }
    }
}

impl Target {
    fn paint(
        &mut self,
        renderer: &mut GlesRenderer,
        elements: &[impl RenderElement<GlesRenderer>],
        states: RenderElementStates,
        wait: bool,
    ) -> anyhow::Result<RenderElementStates> {
        // Drain offscreen FBO deletions before switching targets (NVIDIA).
        renderer.cleanup_texture_cache()?;
        let age = if self.has_buffer_age {
            // Bind only wraps the target. EGL requires this exact draw
            // surface to be current before querying its back buffer.
            // SAFETY: Winit owns this context on the event thread alone.
            unsafe {
                renderer
                    .egl_context()
                    .make_current_with_surface(&self.egl)?
            };
            self.egl
                .buffer_age()
                .and_then(|a| usize::try_from(a).ok())
                .unwrap_or(0)
        } else {
            0
        };
        // Smithay repaints the whole head for zero or insufficient history.
        let mut fb = renderer.bind(&mut self.egl)?;
        let res = self
            .repaint
            .render_output_with_states(renderer, &mut fb, age, elements, [0.; 4], states)?;
        ensure!(res.damage.is_some(), "missing hosted repaint");
        if wait {
            if let Err(err) = res.sync.wait() {
                warn!("error waiting for frame completion: {err:?}");
            }
        }
        Ok(res.states)
    }
}

struct WakeLoop(LoopSignal);

impl Wake for WakeLoop {
    fn wake(self: Arc<Self>) {
        self.0.wakeup();
    }
}

impl Head {
    pub fn invalidate(&mut self) {
        if let Some(target) = &mut self.target {
            let mode = self.damage.mode().clone();
            self.damage = OutputDamageTracker::from_mode_source(mode.clone());
            target.repaint = OutputDamageTracker::from_mode_source(mode);
        }
    }

    pub fn interval(&self) -> Option<Duration> {
        self.target.as_ref()?;
        let refresh = self.output.current_mode()?.refresh;
        Some(Duration::from_nanos(1_000_000_000_000 / refresh as u64))
    }
}

// Bound outstanding protocol objects if a host keeps sending frame callbacks
// but stops answering presentation requests. Never reuse a pending slot.
const MAX_PENDING_PER_OUTPUT: usize = 8;

#[derive(Default)]
struct OutputFeedback {
    frame: Option<ObjectId>,
    pending: HashMap<ObjectId, OutputPresentationFeedback>,
    latest: Duration,
    variable: bool,
}

#[derive(Default)]
struct Events {
    card: Option<u32>,
    pointer: Option<wl_pointer::WlPointer>,
    enter: Option<(WlSurface, u32)>,
    ready: Vec<Output>,
    refresh: HashMap<String, (bool, bool)>,
    presented: Vec<(Output, Duration)>,
    clock_id: Option<u32>,
    outputs: HashMap<Output, OutputFeedback>,
}

delegate_noop!(Events: ignore WlCompositor);
delegate_noop!(Events: ignore WlSubcompositor);
delegate_noop!(Events: ignore WlRegion);
delegate_noop!(Events: ignore WlSurface);
delegate_noop!(Events: ignore WlSubsurface);
delegate_noop!(Events: ignore WpPointerWarpV1);

impl Dispatch<wl_seat::WlSeat, WlSurface> for Events {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        parent: &WlSurface,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                state
                    .pointer
                    .get_or_insert_with(|| seat.get_pointer(qh, parent.clone()));
            } else if let Some(pointer) = state.pointer.take() {
                state.enter = None;
                pointer.release();
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, WlSurface> for Events {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        parent: &WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.pointer.as_ref() != Some(pointer) {
            return;
        }
        match event {
            wl_pointer::Event::Enter {
                surface, serial, ..
            } => {
                state.enter = (&surface == parent).then_some((surface, serial));
            }
            wl_pointer::Event::Leave { .. } => state.enter = None,
            _ => (),
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_callback::WlCallback, Output> for Events {
    fn event(
        state: &mut Self,
        callback: &wl_callback::WlCallback,
        _: wl_callback::Event,
        output: &Output,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // A failed swap can leave a pending callback on the wl_surface.
        let head = state.outputs.get_mut(output).unwrap();
        if head.frame.as_ref() == Some(&callback.id()) {
            head.frame = None;
            state.ready.push(output.clone());
        }
    }
}

impl Dispatch<HalmasuitRefreshV1, ()> for Events {
    fn event(
        state: &mut Self,
        _: &HalmasuitRefreshV1,
        event: halmasuit_refresh_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (connector, supported, enabled) = match event {
            halmasuit_refresh_v1::Event::ScanoutCard { minor } => {
                state.card = Some(minor);
                return;
            }
            halmasuit_refresh_v1::Event::Status { connector, supported, enabled } => (connector, supported, enabled),
        };
        let variable = supported == 1 && enabled == 1;
        // The host queues status before presentation on the same connection.
        // Apply in wire order even if several flips drain in one dispatch.
        for (output, head) in &mut state.outputs {
            if output.name() == connector {
                head.variable = variable;
            }
        }
        state.refresh.insert(connector, (supported == 1, variable));
    }
}

impl Dispatch<wp_presentation::WpPresentation, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, Output> for Events {
    fn event(
        state: &mut Self,
        request: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        output: &Output,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_presentation_feedback::Event;

        // Each child covers exactly one output. Smithay sends sync_output
        // for that Niri output to each client's own wl_output bindings.
        if matches!(event, Event::SyncOutput { .. }) {
            return;
        }
        let head = state.outputs.get_mut(output).unwrap();
        let Some(mut feedback) = head.pending.remove(&request.id()) else {
            return;
        };
        match event {
            Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => {
                // Niri advertises CLOCK_MONOTONIC and Smithay uses signed
                // timespec seconds. Never substitute a local timestamp.
                let seconds = join_words(tv_sec_hi, tv_sec_lo);
                if state.clock_id != Some(Monotonic::ID as u32)
                    || i64::try_from(seconds).is_err()
                    || tv_nsec >= 1_000_000_000
                {
                    feedback.discarded();
                    return;
                }
                let time = Duration::new(seconds, tv_nsec);
                let refresh = match refresh {
                    0 => Refresh::Unknown,
                    ns if head.variable => Refresh::Variable(Duration::from_nanos(u64::from(ns))),
                    ns => Refresh::Fixed(Duration::from_nanos(u64::from(ns))),
                };
                // GLES composited the client buffers even if the host scanned
                // out our EGL buffer directly. Only timing flags carry over.
                let flags = Kind::from_bits_truncate(flags.into())
                    & (Kind::Vsync | Kind::HwClock | Kind::HwCompletion);
                feedback.presented::<_, Monotonic>(
                    time,
                    refresh,
                    join_words(seq_hi, seq_lo),
                    flags,
                );
                // A late result still belongs to its clients, but must not
                // move this output's prediction clock backwards.
                if time > head.latest {
                    head.latest = time;
                    state.presented.push((output.clone(), time));
                }
            }
            Event::Discarded => feedback.discarded(),
            _ => unreachable!(),
        }
    }
}

fn join_words(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

type Rect = Rectangle<i32, Physical>;

// Smithay damage uses top-left coordinates. EGL takes bottom-left rectangles.
fn egl_damage(height: i32, damage: &[Rect]) -> Vec<Rect> {
    damage
        .iter()
        .copied()
        .map(|mut rect| {
            rect.loc.y = height - rect.loc.y - rect.size.h;
            rect
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::utils::Size;
    use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
    use smithay::backend::renderer::element::utils::{
        CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement,
    };
    use smithay::backend::renderer::element::{Element, Kind};

    fn fully_opaque(size: Size<i32, Physical>, elements: &[impl Element]) -> bool {
        coverage(size, elements, &[]) == Coverage::Hidden
    }

    #[test]
    fn damage_is_local_to_the_egl_window() {
        let top = Rectangle::new((3, 0).into(), (8, 5).into());
        let bottom = Rectangle::new((0, 77).into(), (9, 3).into());
        assert_eq!(
            egl_damage(80, &[top, bottom]),
            [
                Rectangle::new((3, 75).into(), top.size),
                Rectangle::new((0, 0).into(), bottom.size),
            ]
        );
    }

    #[test]
    fn wallpaper_coverage_survives_workspace_wrappers_but_not_gaps_or_fades() {
        let size = (100, 80).into();
        let wallpaper = SolidColorBuffer::new((100, 80), [0., 0., 0., 1.]);
        // Match Niri's scale_relocate_crop for the normal background layer.
        let wrap = |buffer: &SolidColorBuffer, x, alpha| {
            let elem = SolidColorRenderElement::from_buffer(
                buffer,
                (0, 0),
                1.,
                alpha,
                Kind::ScanoutCandidate,
            );
            let elem = RescaleRenderElement::from_element(elem, (0, 0).into(), 1.);
            let elem = RelocateRenderElement::from_element(elem, (x, 0), Relocate::Relative);
            CropRenderElement::from_element(elem, 1.0, Rectangle::from_size(size)).unwrap()
        };
        let layer = |x, alpha| wrap(&wallpaper, x, alpha);
        let background = layer(0, 1.);
        let dependency = std::slice::from_ref(background.id());
        let foreground = SolidColorBuffer::new((100, 80), [1.; 4]);
        for (x, alpha, expected) in [
            (0, 1., Coverage::Hidden),
            (1, 1., Coverage::Background),
            (0, 0.999, Coverage::Background),
        ] {
            let scene = [wrap(&foreground, x, alpha), layer(0, 1.)];
            assert_eq!(coverage(size, &scene, dependency), expected);
        }
        assert!(fully_opaque(size, &[layer(0, 0.4), layer(0, 1.)]));
        assert!(!fully_opaque(size, &[layer(0, 0.999)]));
        assert!(!fully_opaque(size, &[layer(1, 1.)]));
        assert!(fully_opaque(size, &[layer(-50, 1.), layer(50, 1.)]));
        assert!(!fully_opaque(size, &[layer(-51, 1.), layer(50, 1.)]));
        assert!(!fully_opaque(size, &[] as &[SolidColorRenderElement]));
    }
}
