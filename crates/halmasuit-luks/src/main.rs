// halmasuit-luks — Phase B systemd password-agent Wayland client.
//
// Watches `/run/systemd/ask-password/` for outstanding LUKS unlock
// requests, prompts the user via a centered `xdg_toplevel`, captures
// keystrokes via `wl_keyboard`, and writes the response to the agent
// socket named in each request file. Replaceable: any other
// implementation of the systemd password-agent protocol can be
// substituted by being placed at the path halmasuit invokes.
//
// Spawned by halmasuit when it starts from initramfs (the Phase B
// boot-from-initrd deployment). Exits when `/etc/initrd-release`
// disappears (= `switch_root` complete; rootfs systemd's own
// password-agents take over from here).
//
// The client paints only while a live request exists. Input is held in
// zeroizing storage. Only a fixed mask can reach the display.

#![deny(unsafe_code)]
// reason: sctk's idiomatic State struct uses the *_state field names;
// renaming would diverge from every sctk downstream example.
#![allow(clippy::struct_field_names)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use calloop::EventLoop;
use calloop::timer::{TimeoutAction, Timer};
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::wl_keyboard::WlKeyboard;
use smithay_client_toolkit::reexports::client::protocol::wl_seat::WlSeat;
use smithay_client_toolkit::reexports::client::protocol::wl_shm::Format;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_surface};
use smithay_client_toolkit::reexports::client::{ConnectError, Connection, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_output, delegate_registry, delegate_seat,
    delegate_shm, delegate_xdg_shell, delegate_xdg_window,
};
use tracing_subscriber::EnvFilter;
use zeroize::{Zeroize, Zeroizing};

mod agent;
mod prompt;

use agent::{Request, live_requests};
use prompt::{Title, View};

/// Polling cadence for the ask-password directory and the
/// `/etc/initrd-release` pivot marker. systemd-cryptsetup writes the
/// ask file once and waits; 200ms is fast enough that the prompt
/// appears within human-perception latency of the unlock attempt.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Canonical path of the systemd ask-password request directory.
const ASK_DIR: &str = "/run/systemd/ask-password";

/// Canonical INITRD_INTERFACE marker; its absence signals
/// `switch_root` complete.
const INITRD_RELEASE: &str = "/etc/initrd-release";

enum UnlockMode {
    Interactive,
    Unattended { path: PathBuf, volumes: Vec<String> },
}

fn parse_args(mut argv: impl Iterator<Item = String>) -> anyhow::Result<UnlockMode> {
    let mut path = None;
    let mut volumes = Vec::new();
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--passphrase-from" => {
                anyhow::ensure!(path.is_none(), "duplicate --passphrase-from");
                path = Some(PathBuf::from(
                    argv.next().context("--passphrase-from requires a path")?,
                ));
            }
            "--volume" => {
                let volume = argv
                    .next()
                    .context("--volume requires a device identifier")?;
                anyhow::ensure!(
                    volume.starts_with("/dev/")
                        && volume.len() > "/dev/".len()
                        && volume
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_+./:@-".contains(&b)),
                    "expected an exact /dev/ identifier for --volume"
                );
                volumes.push(volume);
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    match path {
        None if volumes.is_empty() => Ok(UnlockMode::Interactive),
        None => anyhow::bail!("--volume requires --passphrase-from"),
        Some(_) if volumes.is_empty() => {
            anyhow::bail!("--passphrase-from requires at least one --volume")
        }
        Some(path) => Ok(UnlockMode::Unattended { path, volumes }),
    }
}

/// The initrd compositor may still be bringing up DRM when its
/// systemd unit starts. Allow for the ten-second device wait, then
/// hand persistent failures back to the service manager.
fn connect_wayland() -> anyhow::Result<Connection> {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match Connection::connect_to_env() {
            Err(ConnectError::NoCompositor)
                if Instant::now() < deadline && Path::new(INITRD_RELEASE).exists() =>
            {
                std::thread::sleep(POLL_INTERVAL);
            }
            result => return result.context("connect to wayland (is WAYLAND_DISPLAY set?)"),
        }
    }
}

fn main() -> anyhow::Result<()> {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_env_filter(env_filter)
        .init();

    let mode = parse_args(std::env::args().skip(1))?;

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        non_interactive = matches!(mode, UnlockMode::Unattended { .. }),
        "halmasuit-luks starting"
    );

    if let UnlockMode::Unattended { path, volumes } = mode {
        return run_noninteractive(
            &path,
            &volumes,
            Path::new(ASK_DIR),
            Path::new(INITRD_RELEASE),
        );
    }

    let conn = connect_wayland()?;
    let (globals, event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg_shell = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let seat_state = SeatState::new(&globals, &qh);

    let surface = compositor.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("halmasuit-luks");
    window.set_app_id("halmasuit.luks");
    window.commit();

    let pool = SlotPool::new(2 * prompt::FRAME_BYTES, &shm)?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state,
        shm,
        _compositor_state: compositor,
        _xdg_shell: xdg_shell,
        window,
        pool,
        keyboard: None,
        displayed: None,
        configured: false,
        passphrase: Zeroizing::new(Vec::with_capacity(128)),
        current_request: None,
        last_volume: None,
        ask_dir: PathBuf::from(ASK_DIR),
        initrd_release: PathBuf::from(INITRD_RELEASE),
        should_exit: false,
    };

    // calloop event loop: drives both the Wayland source AND a 200ms
    // polling timer that scans the ask-password dir and checks for the
    // post-pivot exit condition. Wayland-only would miss the pivot;
    // poll-only would lose keyboard responsiveness.
    let mut event_loop: EventLoop<'static, State> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();

    WaylandSource::new(conn, event_queue)
        .insert(loop_handle.clone())
        .map_err(|e| anyhow::anyhow!("insert WaylandSource into calloop: {e}"))?;

    loop_handle
        .insert_source(
            Timer::from_duration(POLL_INTERVAL),
            |_deadline, (): &mut (), state: &mut State| {
                state.poll_external_state();
                if state.should_exit {
                    return TimeoutAction::Drop;
                }
                TimeoutAction::ToDuration(POLL_INTERVAL)
            },
        )
        .map_err(|e| anyhow::anyhow!("insert poll timer: {e}"))?;

    while !state.should_exit {
        event_loop.dispatch(Some(POLL_INTERVAL), &mut state)?;
        state.refresh();
    }

    tracing::info!("halmasuit-luks exiting (pivot complete)");
    Ok(())
}

/// Non-interactive mode: no Wayland UI. Poll `ask_dir` for outstanding
/// ask-password requests, answer only configured volumes with
/// `passphrase_path`, exit when `initrd_release` disappears. Keep the
/// file open so a path replacement cannot change the key source.
fn run_noninteractive(
    passphrase_path: &Path,
    volumes: &[String],
    ask_dir: &Path,
    initrd_release: &Path,
) -> anyhow::Result<()> {
    use nix::sys::stat::Mode;
    use std::os::unix::fs::MetadataExt;

    let key = std::fs::File::open(passphrase_path)
        .with_context(|| format!("open passphrase file {}", passphrase_path.display()))?;
    let meta = key.metadata()?;
    anyhow::ensure!(meta.is_file(), "expected a regular passphrase file");
    anyhow::ensure!(
        meta.uid() == 0
            && !Mode::from_bits_truncate(meta.mode()).intersects(Mode::S_IRWXG | Mode::S_IRWXO),
        "passphrase file must be private to root"
    );
    tracing::info!(ask_dir = %ask_dir.display(), "non-interactive responder ready");

    loop {
        if !initrd_release.exists() {
            tracing::info!("pivot complete (/etc/initrd-release gone); exiting");
            return Ok(());
        }
        for req in live_requests(ask_dir).filter(|req| req.accepts_keyfile(volumes)) {
            match req.send_keyfile(&key, volumes) {
                Ok(()) => tracing::info!(
                    request = %req.path.display(),
                    "responded to ask-password request"
                ),
                Err(e) => tracing::warn!(
                    request = %req.path.display(),
                    error = %e,
                    "send_passphrase failed"
                ),
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Wipe one UTF-8 character before shortening the buffer.
fn erase_last_character(input: &mut Vec<u8>) {
    while let Some(last) = input.last_mut() {
        let continuation = (0x80..=0xbf).contains(last);
        last.zeroize();
        input.pop();
        if !continuation {
            break;
        }
    }
}

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    _compositor_state: CompositorState,
    _xdg_shell: XdgShell,
    window: Window,
    pool: SlotPool,
    /// `wl_keyboard` for the bound seat. Set when the seat advertises
    /// the Keyboard capability; cleared if it goes away.
    keyboard: Option<WlKeyboard>,
    displayed: Option<View>,
    /// `true` once we have received the first `configure` event; the
    /// surface is committable from this point on.
    configured: bool,
    /// Typed passphrase, zeroed on drop / clear. Submitted to the
    /// agent socket on Enter, cleared after submit.
    passphrase: Zeroizing<Vec<u8>>,
    /// The ask-password request currently being prompted, if any.
    /// `None` means we're idle — no outstanding request, splash-only.
    current_request: Option<Request>,
    /// The last volume we answered, for a subsequent cryptsetup retry.
    last_volume: Option<String>,
    /// `/run/systemd/ask-password/` (override-friendly for unit
    /// tests; defaults to the canonical path).
    ask_dir: PathBuf,
    /// `/etc/initrd-release` (override-friendly for unit tests).
    initrd_release: PathBuf,
    /// Set by the polling timer when the pivot has completed; the
    /// main loop observes this and tears the event loop down.
    should_exit: bool,
}

impl State {
    /// Recheck the prompt each tick, including when the file still
    /// exists. A stale request must not hide a live one behind it.
    fn poll_external_state(&mut self) {
        if !self.initrd_release.exists() {
            tracing::info!("pivot complete (/etc/initrd-release gone); exiting");
            self.cancel();
            self.should_exit = true;
            return;
        }

        if let Some(req) = &self.current_request {
            if req.is_current() {
                return;
            }
            tracing::info!(request = %req.path.display(), "ask-password request ended");
            self.current_request = None;
            self.clear_input();
        }

        if let Some(req) = live_requests(&self.ask_dir).next() {
            tracing::info!(request = %req.path.display(), "new ask-password request");
            self.current_request = Some(req);
        }
    }

    fn clear_input(&mut self) {
        self.passphrase.zeroize();
    }

    /// Append a typed printable character to the passphrase buffer.
    fn type_char(&mut self, b: u8) {
        if self.current_request.is_none() {
            return;
        }
        // Vec growth would free the old allocation without wiping it.
        if self.passphrase.len() == self.passphrase.capacity() {
            let mut larger = Zeroizing::new(Vec::with_capacity(self.passphrase.capacity() * 2));
            larger.extend_from_slice(&self.passphrase);
            self.passphrase = larger;
        }
        self.passphrase.push(b);
    }

    /// Submit the typed passphrase to the agent and clear.
    fn submit(&mut self) {
        let Some(req) = self.current_request.take() else {
            return;
        };
        let result = req.send_passphrase(&self.passphrase);
        self.last_volume = req.question().volume.map(str::to_owned);
        self.clear_input();
        match result {
            Ok(()) => tracing::info!(
                request = %req.path.display(),
                "passphrase submitted"
            ),
            Err(e) => tracing::warn!(
                request = %req.path.display(),
                error = %e,
                "send_passphrase failed; the request file may be rewritten by systemd"
            ),
        }
    }

    /// Cancel the current prompt (user pressed ESC).
    fn cancel(&mut self) {
        let Some(req) = self.current_request.take() else {
            return;
        };
        self.clear_input();
        self.last_volume = None;
        if let Err(e) = req.send_cancel() {
            tracing::warn!(
                request = %req.path.display(),
                error = %e,
                "send_cancel failed"
            );
        }
    }

    /// Coalesce changes after dispatch. With no request, leave the
    /// wallpaper visible. Never redraw for individual masked keystrokes.
    fn refresh(&mut self) {
        let view = View::select(
            self.current_request.as_ref().map(Request::question),
            self.last_volume.as_deref(),
            !self.passphrase.is_empty(),
        );
        if !self.configured || view == self.displayed {
            return;
        }
        let (w, h) = (prompt::WIDTH, prompt::HEIGHT);
        let Ok((buffer, canvas)) = self.pool.create_buffer(w, h, w * 4, Format::Argb8888) else {
            tracing::warn!("create_buffer failed; retrying on next dispatch");
            return;
        };
        prompt::draw(canvas, view);
        let surface = self.window.wl_surface();
        surface.damage_buffer(0, 0, w, h);
        if let Err(e) = buffer.attach_to(surface) {
            tracing::warn!(error = %e, "attach_to failed");
            return;
        }
        self.window.commit();
        if self.displayed.is_none() {
            match view.map(|v| v.title) {
                Some(Title::Retry) => tracing::info!("disk unlock retry prompt committed"),
                Some(Title::Unlock) => tracing::info!("disk unlock prompt committed"),
                _ => (),
            }
        }
        self.displayed = view;
    }
}

// ─── Wayland handler impls ──────────────────────────────────────────

impl WindowHandler for State {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        // halmasuit doesn't send close requests in v1 (no decorations,
        // no client-driven close). If one ever arrives, treat it as
        // ESC: cancel current prompt and exit.
        self.cancel();
        self.should_exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        _configure: WindowConfigure,
        _serial: u32,
    ) {
        self.configured = true;
        self.displayed = None;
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
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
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

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat_state.get_keyboard(qh, &seat, None) {
                Ok(kbd) => self.keyboard = Some(kbd),
                Err(e) => tracing::warn!(error = %e, "get_keyboard failed"),
            }
        }
    }
    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(kbd) = self.keyboard.take()
        {
            kbd.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}

impl KeyboardHandler for State {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &wl_surface::WlSurface,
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
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _kbd: &WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let utf8 = event.utf8.map(Zeroizing::new);
        let keysym = event.keysym;
        // xkbcommon constants. Avoid the dep by matching on the raw
        // values of the few keysyms we care about. The sctk
        // `seat::keyboard::Keysym` type wraps the raw u32; we read it
        // via .raw().
        match keysym.raw() {
            // XKB_KEY_Return = 0xff0d, XKB_KEY_KP_Enter = 0xff8d.
            0xff0d | 0xff8d => self.submit(),
            // XKB_KEY_Escape = 0xff1b.
            0xff1b => self.cancel(),
            // XKB_KEY_BackSpace = 0xff08.
            0xff08 => erase_last_character(&mut self.passphrase),
            _ => {
                // Use the UTF-8 character (already translated by
                // xkbcommon for us by sctk). Only accept printable
                // single-byte ASCII for the LUKS prompt — multi-byte
                // UTF-8 is fine to admit, but the LUKS keyfile is the
                // UTF-8 byte sequence directly, so passing bytes
                // through is correct.
                if let Some(utf8) = utf8 {
                    for &b in utf8.as_bytes() {
                        if accept_passphrase_byte(b) {
                            self.type_char(b);
                        }
                    }
                }
            }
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

    fn repeat_key(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        kbd: &WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        // xkbcommon's per-key auto-repeat: re-deliver the keystroke at
        // the seat's repeat rate. We treat repeats identically to
        // press_key — the same Backspace/printable-byte handling applies.
        self.press_key(conn, qh, kbd, serial, event);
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

    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: smithay_client_toolkit::seat::keyboard::Keymap<'_>,
    ) {
    }

    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: RepeatInfo,
    ) {
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(State);
delegate_output!(State);
delegate_shm!(State);
delegate_seat!(State);
delegate_keyboard!(State);
delegate_xdg_shell!(State);
delegate_xdg_window!(State);

/// Filter for keystroke bytes admitted into the passphrase buffer.
///
/// Accepts: printable ASCII (`0x20..=0x7E`) and any UTF-8
/// continuation/lead byte (`>= 0x80`). xkbcommon has already
/// translated key events into their UTF-8 byte sequence; passing the
/// bytes through is correct because the LUKS keyfile is exactly the
/// UTF-8 byte sequence.
///
/// Rejects: C0 control bytes (`< 0x20`) and DEL (`0x7F`). Tab,
/// Backspace, Enter, ESC are handled by the `match` above this — by
/// the time bytes reach this filter they're already the
/// printable-character path.
fn accept_passphrase_byte(b: u8) -> bool {
    (0x20..=0x7E).contains(&b) || b >= 0x80
}

#[cfg(test)]
mod tests {
    use super::accept_passphrase_byte;

    #[test]
    fn unattended_unlock_requires_an_exact_volume_list() {
        let parse = |args: &[&str]| super::parse_args(args.iter().map(ToString::to_string));
        assert!(matches!(parse(&[]), Ok(super::UnlockMode::Interactive)));
        assert!(parse(&["--passphrase-from", "/run/key"]).is_err());
        assert!(parse(&["--volume", "/dev/vdb"]).is_err());
        for invalid in [
            "",
            "*",
            "/dev/vd*",
            "cryptsetup:/dev/vdb",
            "/dev/vdb ",
            "--volume",
        ] {
            assert!(parse(&["--passphrase-from", "/run/key", "--volume", invalid]).is_err());
        }
        let mode = parse(&[
            "--volume",
            "/dev/vdb",
            "--passphrase-from",
            "/run/key",
            "--volume",
            "/dev/disk/by-uuid/abcd-1234",
        ])
        .expect("valid volumes");
        let super::UnlockMode::Unattended { path, volumes } = mode else {
            panic!("missing key")
        };
        assert_eq!(path, std::path::Path::new("/run/key"));
        assert_eq!(volumes, ["/dev/vdb", "/dev/disk/by-uuid/abcd-1234"]);
    }

    #[test]
    fn backspace_removes_a_whole_character_and_clears_the_mask() {
        let mut input = zeroize::Zeroizing::new("aé💡".as_bytes().to_vec());
        for expected in ["aé", "a", "", ""] {
            super::erase_last_character(&mut input);
            assert_eq!(input.as_slice(), expected.as_bytes());
            let question = super::prompt::Question {
                volume: Some("disk"),
                silent: false,
            };
            let view = |typed| super::View::select(Some(question), None, typed);
            assert_eq!(view(!input.is_empty()), view(!expected.is_empty()));
        }
    }

    /// The keystroke filter must accept printable ASCII, accept UTF-8
    /// continuation/lead bytes (multi-byte chars pass through whole),
    /// and reject C0 control bytes + DEL. The previous condition
    /// `b >= 0x20 || b >= 0x80` had a dead second arm and accepted
    /// DEL (0x7F) — a control char.
    #[test]
    fn accept_passphrase_byte_filter() {
        // C0 controls (< 0x20): rejected. Sample a few corners.
        assert!(!accept_passphrase_byte(0x00)); // NUL
        assert!(!accept_passphrase_byte(0x07)); // BEL
        assert!(!accept_passphrase_byte(0x19)); // EM
        assert!(!accept_passphrase_byte(0x1F)); // US

        // Printable ASCII: accepted.
        assert!(accept_passphrase_byte(0x20)); // SP
        assert!(accept_passphrase_byte(b'a'));
        assert!(accept_passphrase_byte(b'~')); // 0x7E, the last printable

        // DEL (0x7F): rejected — the bug-fix's whole point.
        assert!(!accept_passphrase_byte(0x7F));

        // UTF-8: every byte >= 0x80 is either a lead or a
        // continuation. Both must be accepted so multi-byte
        // characters arrive in the passphrase buffer intact.
        assert!(accept_passphrase_byte(0x80)); // continuation
        assert!(accept_passphrase_byte(0xC3)); // 2-byte lead (é = 0xC3 0xA9)
        assert!(accept_passphrase_byte(0xA9));
        assert!(accept_passphrase_byte(0xFF));
    }
}
delegate_registry!(State);
