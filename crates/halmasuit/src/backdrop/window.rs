//! A regular xdg_toplevel client. Frame callbacks pace playback. A paused
//! window sleeps until input, a configure, or an edit in the project folder.
use std::io;
use std::path::Path;
use std::time::Instant;

use calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic};
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{
            CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
        },
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{
        wl_keyboard::WlKeyboard, wl_output, wl_pointer::WlPointer, wl_seat::WlSeat, wl_shm,
        wl_surface::WlSurface,
    },
};

use super::{
    Layout, MANIFEST, SOURCE,
    controls::{self, Action, Controls, MIN_HEIGHT, MIN_WIDTH},
    panel,
    render::Studio,
};

struct App {
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    compositor: CompositorState,
    shm: Shm,
    window: Window,
    keyboard: Option<WlKeyboard>,
    pointer: Option<ThemedPointer>,
    controls: Controls,
    ready: bool,
    pending: Request,
}

#[derive(PartialEq, Eq)]
enum Request {
    Idle,
    Paint,
    Reload,
    Close,
}

fn watch(dir: &Path) -> io::Result<Inotify> {
    let watcher = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC)?;
    watcher.add_watch(
        dir,
        AddWatchFlags::IN_CLOSE_WRITE
            | AddWatchFlags::IN_MOVED_TO
            | AddWatchFlags::IN_DELETE
            | AddWatchFlags::IN_MOVED_FROM,
    )?;
    Ok(watcher)
}

fn changed(watcher: &Inotify) -> io::Result<bool> {
    Ok(watcher.read_events()?.iter().any(|event| {
        event
            .name
            .as_ref()
            .is_none_or(|name| name == SOURCE || name == MANIFEST)
    }))
}

pub fn run(dir: &Path, layout: Layout, ms: Option<u16>) -> io::Result<()> {
    let watcher = watch(dir)?;
    let conn = Connection::connect_to_env()
        .map_err(|e| io::Error::other(format!("preview needs a Wayland desktop: {e}")))?;
    let (globals, queue) = registry_queue_init::<App>(&conn).map_err(io::Error::other)?;
    let qh = queue.handle();
    let mut events = EventLoop::<App>::try_new().map_err(io::Error::other)?;
    WaylandSource::new(conn, queue)
        .insert(events.handle())
        .map_err(|e| io::Error::other(e.to_string()))?;
    events
        .handle()
        .insert_source(
            Generic::new(watcher, Interest::READ, Mode::Level),
            |_, watcher, app| {
                if changed(watcher)? {
                    app.action(Action::Reload);
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(e.to_string()))?;

    let compositor = CompositorState::bind(&globals, &qh).map_err(io::Error::other)?;
    let shell = XdgShell::bind(&globals, &qh).map_err(io::Error::other)?;
    let shm = Shm::bind(&globals, &qh).map_err(io::Error::other)?;
    let window = shell.create_window(
        compositor.create_surface(&qh),
        WindowDecorations::RequestServer,
        &qh,
    );
    window.set_title(format!("Halmasuit Backdrop  |  {}", dir.display()));
    window.set_app_id("org.halmasuit.Backdrop");
    window.set_min_size(Some((MIN_WIDTH.into(), MIN_HEIGHT.into())));
    window.commit();

    let mut pool = SlotPool::new(4096, &shm).map_err(io::Error::other)?;
    let mut studio = Studio::new()?;
    let mut app = App {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor,
        shm,
        window,
        keyboard: None,
        pointer: None,
        controls: Controls::new(layout, ms, Instant::now()),
        ready: false,
        pending: Request::Reload,
    };
    let mut error = None;
    let mut shader = None;
    loop {
        events.dispatch(None, &mut app).map_err(io::Error::other)?;
        if app.pending == Request::Close {
            return Ok(());
        }
        if !app.ready || app.pending == Request::Idle {
            continue;
        }
        if app.pending == Request::Reload {
            match studio.load(dir) {
                Ok(candidate) => {
                    shader = Some(candidate);
                    error = None;
                    eprintln!("Loaded {}", dir.display());
                }
                Err(e) => {
                    eprintln!("Reload failed: {e}");
                    error = Some(e.to_string());
                }
            }
        }
        let controls = &app.controls;
        let at = controls.position(Instant::now());
        let frame = shader
            .as_mut()
            .map(|shader| studio.draw(shader, controls.layout, at))
            .transpose()?;
        let (w, h) = controls.window;
        let (buffer, bytes) = pool
            .create_buffer(
                w.into(),
                h.into(),
                i32::from(w) * 4,
                wl_shm::Format::Xrgb8888,
            )
            .map_err(io::Error::other)?;
        panel::paint(bytes, controls, at, frame.as_ref(), error.as_deref());
        let surface = app.window.wl_surface();
        buffer.attach_to(surface).map_err(io::Error::other)?;
        surface.damage(0, 0, w.into(), h.into());
        surface.frame(&qh, surface.clone());
        surface.commit();
        app.pending = if shader.is_some() && controls.playing() {
            Request::Paint
        } else {
            Request::Idle
        };
        app.ready = false;
    }
}

impl App {
    fn action(&mut self, action: Action) {
        if self.pending == Request::Close {
            return;
        }
        match action {
            Action::Close => self.pending = Request::Close,
            Action::Reload => self.pending = Request::Reload,
            _ => {
                self.controls.apply(action, Instant::now());
                if self.pending == Request::Idle {
                    self.pending = Request::Paint;
                }
            }
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.action(Action::Close);
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        config: WindowConfigure,
        _: u32,
    ) {
        let (width, height) = config.new_size;
        let (w, h) = self.controls.window;
        self.controls.window = (
            width
                .and_then(|v| u16::try_from(v.get()).ok())
                .unwrap_or(w)
                .clamp(MIN_WIDTH, 8192),
            height
                .and_then(|v| u16::try_from(v.get()).ok())
                .unwrap_or(h)
                .clamp(MIN_HEIGHT, 4320),
        );
        self.ready = true;
        if self.pending == Request::Idle {
            self.pending = Request::Paint;
        }
    }
}

impl CompositorHandler for App {
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &WlSurface, _: u32) {
        if surface == self.window.wl_surface() {
            self.ready = true;
        }
    }
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Keyboard if self.keyboard.is_none() => {
                self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
            }
            Capability::Pointer if self.pointer.is_none() => {
                let cursor = self.compositor.create_surface(qh);
                self.pointer = self
                    .seats
                    .get_pointer_with_theme(
                        qh,
                        &seat,
                        self.shm.wl_shm(),
                        cursor,
                        ThemeSpec::default(),
                    )
                    .ok();
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Keyboard => {
                if let Some(keyboard) = self.keyboard.take() {
                    keyboard.release();
                }
            }
            Capability::Pointer => self.pointer = None,
            _ => {}
        }
    }
}

impl KeyboardHandler for App {
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if let Some(action) = controls::keyboard(event.keysym) {
            self.action(action);
        }
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if let Some(action @ Action::Step(_)) = controls::keyboard(event.keysym) {
            self.action(action);
        }
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &WlSurface,
        _: u32,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        _: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    if let Some(pointer) = &self.pointer {
                        let _ = pointer.set_cursor(conn, CursorIcon::Default);
                    }
                }
                PointerEventKind::Press { button: 0x110, .. } => {
                    if let Some(action) = self.controls.click(event.position) {
                        self.action(action);
                    }
                }
                PointerEventKind::Motion { .. } if self.controls.dragging => {
                    self.action(self.controls.scrub(event.position.0));
                }
                PointerEventKind::Leave { .. }
                | PointerEventKind::Release { button: 0x110, .. } => self.controls.dragging = false,
                _ => {}
            }
        }
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState,];
}
delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn watches_direct_saves_and_atomic_replacements_but_ignores_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let watcher = watch(dir.path()).unwrap();
        let temp = dir.path().join("temp");
        fs::write(&temp, "shader").unwrap();
        assert!(!changed(&watcher).unwrap());
        fs::rename(temp, dir.path().join(SOURCE)).unwrap();
        assert!(changed(&watcher).unwrap());
        fs::write(dir.path().join(MANIFEST), "{}").unwrap();
        assert!(changed(&watcher).unwrap());
    }
}
