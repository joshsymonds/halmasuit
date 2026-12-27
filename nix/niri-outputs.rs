//! Halmasuit supplies one input and session boundary (winit's xdg toplevel).
//! Each physical monitor gets its own Niri output and EGL window below it.
use std::mem;
use std::time::Duration;

use anyhow::{ensure, Context};
use smithay::backend::egl::EGLSurface;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Frame, Renderer};
use smithay::backend::winit::WinitGraphicsBackend;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use smithay::utils::{Rectangle, Transform};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_callback, wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry::WlRegistry,
    wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_egl::WlEglSurface;

use crate::niri::{Hosted, Niri, RedrawState};
use crate::utils::get_monotonic_time;
use niri_config::OutputName;

type Graphics = WinitGraphicsBackend<GlesRenderer>;

pub(super) struct Head {
    pub output: Output,
    pub damage: OutputDamageTracker,
    pub target: Option<Target>,
}

// Drop the EGL window before the Wayland surface, and all children before
// the parent window owning the foreign display.
pub(super) struct Target {
    pub egl: EGLSurface,
    surface: WlSurface,
    role: WlSubsurface,
    submitted: bool,
}

pub(super) struct Host {
    queue: EventQueue<Events>,
    mapped: bool,
}

impl Host {
    pub fn connect(backend: &mut Graphics) -> anyhow::Result<(Self, Vec<Head>)> {
        let window = backend.window();
        let RawDisplayHandle::Wayland(display) = window.display_handle()?.as_raw() else {
            anyhow::bail!("hosted niri needs a Wayland display");
        };
        let RawWindowHandle::Wayland(parent) = window.window_handle()?.as_raw() else {
            anyhow::bail!("hosted niri needs a Wayland window");
        };
        // SAFETY: both raw handles come from the same live winit window.
        // The guest connection never owns its display. Winit outlives the
        // hosts' event queue and targets, and owns all reads from the fd.
        let conn = Connection::from_backend(unsafe {
            Backend::from_foreign_display(display.display.as_ptr().cast())
        });
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), parent.surface.as_ptr().cast())? };
        let parent = WlSurface::from_id(&conn, id)?;
        let (globals, queue) = registry_queue_init::<Events>(&conn)?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=5, ())?;
        let sub: WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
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
                queue,
                mapped: false,
            },
            heads,
        ))
    }

    pub fn submit(
        &mut self,
        backend: &mut Graphics,
        heads: &mut [Head],
        index: usize,
    ) -> anyhow::Result<()> {
        let head = &mut heads[index];
        let target = head.target.as_mut().unwrap();
        target
            .surface
            .frame(&self.queue.handle(), head.output.clone());
        target.egl.swap_buffers(None)?;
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
        let mut ready = Events::default();
        if let Err(err) = self.queue.dispatch_pending(&mut ready) {
            error!("host event dispatch failed: {err}");
            niri.stop_signal.stop();
            return;
        }
        for output in ready.0 {
            let state = niri.output_state.get_mut(&output).unwrap();
            let RedrawState::WaitingForVBlank { redraw_needed } =
                mem::take(&mut state.redraw_state)
            else {
                unreachable!("frame callback without submission");
            };
            state.frame_clock.presented(get_monotonic_time());
            if redraw_needed || state.unfinished_animations_remain {
                niri.queue_redraw(&output);
            } else {
                niri.send_frame_callbacks(&output);
            }
        }
    }
}

impl Head {
    pub fn interval(&self) -> Option<Duration> {
        self.target.as_ref()?;
        let refresh = self.output.current_mode()?.refresh;
        Some(Duration::from_nanos(1_000_000_000_000 / refresh as u64))
    }
}

#[derive(Default)]
struct Events(Vec<Output>);
delegate_noop!(Events: ignore WlCompositor);
delegate_noop!(Events: ignore WlSubcompositor);
delegate_noop!(Events: ignore WlRegion);
delegate_noop!(Events: ignore WlSurface);
delegate_noop!(Events: ignore WlSubsurface);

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
        state.0.push(output.clone());
    }
}
