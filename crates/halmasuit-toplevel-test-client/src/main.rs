// halmasuit-toplevel-test-client — test wl_client for F1.
//
// Maps a single fullscreen-ish solid-colour `xdg_toplevel` via
// `wl_shm` and holds. Used by tests/visual-halmasuit-toplevel.nix to
// verify halmasuit composites a real xdg toplevel fullscreen over the
// splash BACKGROUND (z-order + xdg-shell mapping). Not production
// code; patterned on sctk's xdg `window` example, trimmed to one
// solid colour by default. HALMASUIT_TESTCLIENT_DESKTOP encodes each
// column's x coordinate and reports pointer motion for the two-head VM.
// An absolute HALMASUIT_TIMING_FILE selects the finite presentation probe.

#![deny(unsafe_code)]
// reason: sctk's idiomatic State struct uses the *_state field names;
// renaming would diverge from every sctk downstream example.
#![allow(clippy::struct_field_names)]

mod timing;

use std::path::PathBuf;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::wl_shm::Format;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_output, wl_pointer, wl_seat, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle, delegate_noop};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_output, delegate_registry, delegate_shm, delegate_xdg_shell,
    delegate_xdg_window,
};

/// Default solid colour `#FF22AA` (ARGB8888-LE `[B,G,R,A]`) — a
/// magenta distinct from the splash fixture quadrants, the layer
/// client's green, and the brand clear, so the golden is unambiguous.
const DEFAULT_COLOR_BGRA: [u8; 4] = [0xAA, 0x22, 0xFF, 0xFF];

fn parse_color(spec: &str) -> anyhow::Result<[u8; 4]> {
    let hex = spec.strip_prefix('#').unwrap_or(spec);
    anyhow::ensure!(hex.len() == 6, "color must be 6 hex digits, got {spec:?}");
    let red = u8::from_str_radix(&hex[0..2], 16)?;
    let green = u8::from_str_radix(&hex[2..4], 16)?;
    let blue = u8::from_str_radix(&hex[4..6], 16)?;
    Ok([blue, green, red, 0xFF])
}

fn main() -> anyhow::Result<()> {
    let timing_file = std::env::var_os("HALMASUIT_TIMING_FILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let color = match std::env::var("HALMASUIT_TESTCLIENT_COLOR") {
        Ok(s) => parse_color(&s)?,
        Err(_) => DEFAULT_COLOR_BGRA,
    };

    let conn =
        Connection::connect_to_env().map_err(|e| anyhow::anyhow!("connect to wayland: {e}"))?;
    let (globals, mut event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg_shell = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let desktop =
        timing_file.is_none() && std::env::var_os("HALMASUIT_TESTCLIENT_DESKTOP").is_some();
    if desktop {
        // Halmasuit's single seat always has a pointer.
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ())?;
        seat.get_pointer(&qh, ());
    }

    let surface = compositor.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("halmasuit-toplevel-test-client");
    window.set_app_id("halmasuit.test.toplevel");
    if timing_file.is_none() {
        window.commit();
    }

    let pool = SlotPool::new(1920 * 1080 * 4, &shm)?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm,
        _compositor_state: compositor,
        _xdg_shell: xdg_shell,
        window,
        pool,
        color,
        desktop,
        width: 0,
        height: 0,
        timing: None,
    };

    if let Some(path) = timing_file {
        return timing::run(&path, &globals, conn, event_queue, &mut state);
    }

    eprintln!("toplevel-test-client: bound, waiting for configure");
    loop {
        event_queue.blocking_dispatch(&mut state)?;
    }
}

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    _compositor_state: CompositorState,
    _xdg_shell: XdgShell,
    window: Window,
    pool: SlotPool,
    color: [u8; 4],
    desktop: bool,
    width: u32,
    height: u32,
    timing: Option<timing::Timing>,
}

impl WindowHandler for State {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        if self.timing.is_some() {
            eprintln!("toplevel-test-client: closed before timing completed");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        if self.desktop {
            // Report the actual configure before applying any fallback.
            assert!(configure.is_fullscreen());
            let (Some(w), Some(h)) = configure.new_size else {
                panic!("missing desktop size");
            };
            eprintln!("toplevel-test-client: fullscreen {w}x{h}");
        }
        let w = configure.new_size.0.map_or(1280, std::num::NonZeroU32::get);
        let h = configure.new_size.1.map_or(800, std::num::NonZeroU32::get);
        self.width = w;
        self.height = h;
        if let Some(timing) = &mut self.timing {
            timing.fullscreen =
                configure.is_fullscreen() && matches!(configure.new_size, (Some(_), Some(_)));
            return;
        }
        self.paint().expect("paint toplevel");
        eprintln!("toplevel-test-client: painted {w}x{h}");
    }
}

impl State {
    fn background(&mut self) -> anyhow::Result<Buffer> {
        let (w, h) = (i32::try_from(self.width)?, i32::try_from(self.height)?);
        let stride = w
            .checked_mul(4)
            .ok_or_else(|| anyhow::anyhow!("SHM stride overflow"))?;
        let (buffer, canvas) = self.pool.create_buffer(w, h, stride, Format::Argb8888)?;
        let pixels = canvas.as_chunks_mut::<4>().0;
        if self.desktop {
            for row in pixels.chunks_exact_mut(usize::try_from(w).expect("positive width")) {
                for (x, pixel) in row.iter_mut().enumerate() {
                    let [low, high, ..] = x.to_le_bytes();
                    *pixel = [high, 0xAB, low, 0xFF];
                }
            }
        } else {
            pixels.fill(self.color);
        }
        Ok(buffer)
    }

    fn paint(&mut self) -> anyhow::Result<()> {
        let buffer = self.background()?;
        let surface = self.window.wl_surface();
        surface.damage_buffer(0, 0, buffer.stride() / 4, buffer.height());
        buffer.attach_to(surface)?;
        self.window.commit();
        Ok(())
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } = event
        {
            eprintln!("toplevel-test-client: motion {surface_x:.0},{surface_y:.0}");
        }
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        if let Some(timing) = &mut self.timing {
            timing.frame_ready = true;
        }
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_compositor!(State);
delegate_output!(State);
delegate_shm!(State);
delegate_xdg_shell!(State);
delegate_xdg_window!(State);
delegate_registry!(State);
