//! Halmasuit supplies one input and session boundary (winit's xdg toplevel).
//! Each physical monitor gets its own Niri output and EGL window below it.
use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::task::{self, Wake, Waker};
use std::time::Duration;

use anyhow::{ensure, Context};
use calloop::LoopSignal;
use smithay::backend::egl::EGLSurface;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Frame, Renderer};
use smithay::backend::winit::WinitGraphicsBackend;
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::winit::platform::wayland::Window;
use smithay::utils::{ClockSource, Monotonic, Rectangle, Transform};
use smithay::wayland::presentation::Refresh;
use wayland_client::backend::ObjectId;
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

use crate::niri::{Hosted, Niri, RedrawState};
use niri_config::OutputName;

type Graphics = WinitGraphicsBackend<GlesRenderer>;

pub(super) const DESKTOP_TITLE: &str = "niri (hosted desktop)";
const LOCKED_TITLE: &str = "niri (hosted locked)";

pub(super) struct Head {
    pub output: Output,
    pub damage: OutputDamageTracker,
    pub target: Option<Target>,
}

// Drop the EGL window before the Wayland surface, and all children before
// the parent window owning the display.
pub(super) struct Target {
    pub egl: EGLSurface,
    surface: WlSurface,
    role: WlSubsurface,
    submitted: bool,
}

pub(super) struct Host {
    queue: EventQueue<Events>,
    events: Events,
    presentation: Option<wp_presentation::WpPresentation>,
    warp: Option<WpPointerWarpV1>,
    mapped: bool,
    locked_title: bool,
    waker: Option<Waker>,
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
        let (globals, queue) = registry_queue_init::<Events>(&conn)?;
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
        let empty = compositor.create_region(&qh, ());
        // Winit seeds its list from the registry and can also append the
        // same outputs on initial new_output callbacks. Deduplicate by
        // wl_output identity before creating workspaces or EGL targets.
        let mut monitors: Vec<_> = window.available_monitors().collect();
        monitors.sort_unstable_by_key(|monitor| monitor.native_id());
        monitors.dedup_by_key(|monitor| monitor.native_id());
        ensure!(!monitors.is_empty(), "Halmasuit advertised no monitors");
        let ctx = backend.renderer().egl_context();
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
            let output = Output::new(
                name.clone(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Halmasuit".into(),
                    model: name.clone(),
                    serial_number: "Unknown".into(),
                },
            );
            let origin = (pos.x, pos.y).into();
            output.user_data().insert_if_missing(|| Hosted { origin });
            output.user_data().insert_if_missing(|| OutputName {
                connector: name,
                make: None,
                model: None,
                serial: None,
            });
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
                    surface,
                    role,
                    submitted: false,
                }),
            });
        }
        empty.destroy();
        heads.sort_by_key(|head| head.output.current_location().x);
        Ok((
            Self {
                waker: None,
                queue,
                events: Events::default(),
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

    // Mirror the confirmed lock on the shared root, once per change.
    // The wallpaper hint is independent of lock acknowledgement and input.
    pub fn update_title(&mut self, backend: &Graphics, locked: bool) {
        if self.locked_title == locked {
            return;
        }
        self.locked_title = locked;
        let title = if locked { LOCKED_TITLE } else { DESKTOP_TITLE };
        backend.window().set_title(title);
        if let Err(err) = self.queue.flush() {
            warn!("could not flush hosted window title: {err}");
        }
    }

    pub fn submit(
        &mut self,
        backend: &mut Graphics,
        heads: &mut [Head],
        index: usize,
        mut feedback: OutputPresentationFeedback,
    ) -> anyhow::Result<()> {
        let head = &mut heads[index];
        let target = head.target.as_mut().unwrap();
        let qh = self.queue.handle();
        target.surface.frame(&qh, head.output.clone());

        // EGL commits this child surface. Its frame callback can release the
        // next redraw before the host resolves this particular submission.
        let output = self.events.outputs.entry(head.output.clone()).or_default();
        let request = self
            .presentation
            .as_ref()
            .filter(|_| output.pending.len() < MAX_PENDING_PER_OUTPUT)
            .map(|p| p.feedback(&target.surface, &qh, head.output.clone()));
        target.egl.swap_buffers(None)?;
        if let Some(request) = request {
            output.pending.insert(request.id(), feedback);
        } else {
            feedback.discarded();
        }
        target.submitted = true;

        // The first commit is synchronized across every output. Never map an
        // empty root while an output is still waiting for its first frame.
        if !self.mapped && heads.iter().all(|h| h.target.as_ref().unwrap().submitted) {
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
        }
        self.queue.flush()?;
        Ok(())
    }

    // Winit pumps the shared Wayland socket. Only dispatch events on our
    // private queue here, never register a second reader for the same fd.
    pub fn dispatch(&mut self, niri: &mut Niri) {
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

struct WakeLoop(LoopSignal);

impl Wake for WakeLoop {
    fn wake(self: Arc<Self>) {
        self.0.wakeup();
    }
}

impl Head {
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
    pending: HashMap<ObjectId, OutputPresentationFeedback>,
    latest: Duration,
}

#[derive(Default)]
struct Events {
    pointer: Option<wl_pointer::WlPointer>,
    enter: Option<(WlSurface, u32)>,
    ready: Vec<Output>,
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
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event {
            if caps.contains(wl_seat::Capability::Pointer) {
                state.pointer.get_or_insert_with(|| seat.get_pointer(qh, parent.clone()));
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
            wl_pointer::Event::Enter { surface, serial, .. } => {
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
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        output: &Output,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.ready.push(output.clone());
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
