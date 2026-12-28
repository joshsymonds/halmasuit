//! One ordinary layer-shell client per desktop. No connection to the host
//! Wayland server and no access to its scene or input protocols.

mod dma;
mod provider;

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use halmasuit::wallpaper_wire::{self as wire, FRAME, RELEASE, VISIBLE};
use nix::poll::{PollFd, PollFlags, poll};
use smithay::reexports::rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_output, wl_region, wl_registry, wl_shm, wl_shm_pool,
    wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shell: Option<shell::ZwlrLayerShellV1>,
    dma: Option<dma::Offers>,
    shm: Option<wl_shm::WlShm>,
    outputs: Vec<Output>,
    heads: Vec<Head>,
    closed: bool,
}

struct Output {
    proxy: wl_output::WlOutput,
    x: i32,
}

#[derive(Clone, Copy)]
enum Pull {
    Frame,
    Visible,
}

struct Head {
    surface: wl_surface::WlSurface,
    socket: UnixStream,
    size: [i32; 2],
    // A configure or a frame callback grants at most one pull.
    ready: bool,
    dma: Option<dma::Offers>,
    importing: Option<dma::Params>,
    outstanding: Vec<(wl_buffer::WlBuffer, Option<u64>)>,
    releases: Vec<u64>,
    pending: Option<Pull>,
    still: bool,
    provider: Option<provider::Source>,
    check: Option<Instant>,
}

fn main() -> Result<()> {
    let login = PathBuf::from(std::env::var_os("HALMASUIT_DISPLAY").ok_or("no hosted login")?);
    let name = login
        .file_name()
        .ok_or("missing login name")?
        .as_encoded_bytes();
    if std::env::args().nth(1).as_deref() == Some("--provide") {
        return provider::serve(
            name,
            &login,
            &std::env::args().nth(2).ok_or("expected PNG path")?,
        );
    }
    let conn = Connection::connect_to_env()?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut state = State::default();
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    state.subscribe(&conn, &qh, &login)?;
    let shm = state.shm.take().ok_or("wl_shm unavailable")?;
    while !state.closed {
        queue.dispatch_pending(&mut state)?;
        for (index, head) in state.heads.iter_mut().enumerate() {
            head.advance(&shm, &qh, index, name)?;
        }
        queue.flush()?;
        if let Some(guard) = queue.prepare_read() {
            let mut fds = vec![PollFd::new(conn.as_fd(), PollFlags::POLLIN)];
            for head in &state.heads {
                if head.pending.is_some() {
                    fds.push(PollFd::new(head.socket.as_fd(), PollFlags::POLLIN));
                }
            }
            poll(&mut fds, 250_u16)?;
            if fds[0].any() == Some(true) {
                guard.read()?;
            }
        }
    }
    Ok(())
}

impl State {
    fn subscribe(&mut self, conn: &Connection, qh: &QueueHandle<Self>, login: &Path) -> Result<()> {
        let compositor = self
            .compositor
            .as_ref()
            .ok_or("wl_compositor unavailable")?;
        let shell = self.shell.as_ref().ok_or("layer shell unavailable")?;
        for output in &self.outputs {
            // Sway may expose one spanning output. Tile the host viewports
            // across it. Hosted Niri exposes the exact physical heads.
            let mut left = 0;
            loop {
                let x = output.x.checked_add(left).ok_or("output overflow")?;
                let mut socket = UnixStream::connect(login.with_extension("wallpaper"))?;
                wire::send(&socket, &x.to_le_bytes(), conn)?;
                let mut bytes = [0; 4];
                socket.read_exact(&mut bytes)?;
                let w = i32::from_le_bytes(bytes);
                socket.read_exact(&mut bytes)?;
                let h = i32::from_le_bytes(bytes);
                let mut more = [0];
                socket.read_exact(&mut more)?;
                wire::length(w, h).ok_or("invalid wallpaper extent")?;
                let surface = compositor.create_surface(qh, ());
                let region = compositor.create_region(qh, ());
                surface.set_input_region(Some(&region));
                region.destroy();
                let role = shell.get_layer_surface(
                    &surface,
                    Some(&output.proxy),
                    shell::Layer::Background,
                    "halmasuit-wallpaper".into(),
                    qh,
                    self.heads.len(),
                );
                role.set_anchor(layer::Anchor::Top | layer::Anchor::Left);
                role.set_size(w.unsigned_abs(), h.unsigned_abs());
                role.set_margin(0, 0, 0, left);
                role.set_exclusive_zone(-1);
                role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
                surface.commit();
                socket.set_nonblocking(true)?;
                // Snapshot the v3 offers. Late events cannot expand the
                // set accepted in a reply to an outstanding pull.
                self.heads
                    .push(Head::new(surface, socket, [w, h], self.dma.clone()));
                // Sway can still be negotiating its initial mode. Use
                // the host layout even if the first wl_output.mode is small.
                if self.outputs.len() != 1 || more == [0] {
                    break;
                }
                left = left.checked_add(w).ok_or("output overflow")?;
            }
        }
        if self.heads.is_empty() {
            return Err("no outputs".into());
        }
        Ok(())
    }
}

impl Head {
    const fn new(
        surface: wl_surface::WlSurface,
        socket: UnixStream,
        size: [i32; 2],
        dma: Option<dma::Offers>,
    ) -> Self {
        Self {
            surface,
            socket,
            size,
            dma,
            ready: false,
            importing: None,
            outstanding: Vec::new(),
            releases: Vec::new(),
            pending: None,
            still: false,
            provider: None,
            check: None,
        }
    }

    fn advance(
        &mut self,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        index: usize,
        name: &[u8],
    ) -> Result<()> {
        if let Some(request) = self.pending {
            let result = self.reply(request, shm, qh, index);
            if result
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
            {
                return Ok(());
            }
            result?;
            self.pending = None;
        }
        while let Some(lease) = self.releases.pop() {
            let mut message = [RELEASE; 9];
            message[1..].copy_from_slice(&lease.to_le_bytes());
            self.socket.write_all(&message)?;
        }
        if self.ready && self.importing.is_none() && self.outstanding.len() < wire::SLOTS {
            if self.check.is_some_and(|time| time <= Instant::now()) {
                self.check = Some(Instant::now() + Duration::from_millis(500));
                if self.provider.is_none() {
                    self.provider = provider::Source::connect(name, self.size).ok();
                }
                if let Some(source) = &self.provider {
                    if source.disconnected() {
                        if source.mapped {
                            self.still = false;
                        }
                        self.provider = None;
                    } else if source.has_frame() {
                        self.pull(Pull::Visible)?;
                        return Ok(());
                    }
                }
            }
            if !self.still {
                self.pull(Pull::Frame)?;
            }
        }
        Ok(())
    }

    fn pull(&mut self, request: Pull) -> io::Result<()> {
        match (request, &self.dma) {
            (Pull::Visible, _) => self.socket.write_all(&[VISIBLE])?,
            (Pull::Frame, Some(dma)) => dma.modifiers.send_pull(&self.socket)?,
            (Pull::Frame, None) => self.socket.write_all(&[FRAME])?,
        }
        self.pending = Some(request);
        Ok(())
    }

    fn reply(
        &mut self,
        request: Pull,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        index: usize,
    ) -> io::Result<()> {
        let mut code = [0];
        let (file, still) = if matches!(request, Pull::Visible) {
            self.socket.read_exact(&mut code)?;
            if code != [VISIBLE] {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let Some(source) = self.provider.as_mut() else {
                return Ok(());
            };
            let Ok(frame) = source.frame(self.size) else {
                self.provider = None;
                return Ok(());
            };
            source.mapped = true;
            (frame, true)
        } else {
            let modifiers = self
                .dma
                .as_ref()
                .map_or(&[][..], |dma| dma.modifiers.as_slice());
            let (file, frame) = wire::receive_frame(&self.socket, self.size, modifiers)?;
            match frame {
                wire::Frame::Dma(plane) => {
                    let dma = self.dma.as_ref().ok_or(io::ErrorKind::InvalidData)?;
                    self.importing = Some(dma::import(
                        &dma.factory,
                        &file,
                        plane,
                        self.size,
                        index,
                        qh,
                    ));
                    return Ok(());
                }
                wire::Frame::Shm(still) => {
                    self.dma = None;
                    (file, still)
                }
            }
        };
        let buffer = self.shm_buffer(&file, shm, qh)?;
        self.commit(buffer, None, still, qh, index);
        Ok(())
    }

    fn commit(
        &mut self,
        buffer: wl_buffer::WlBuffer,
        lease: Option<u64>,
        still: bool,
        qh: &QueueHandle<State>,
        index: usize,
    ) {
        let [w, h] = self.size;
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, w, h);
        self.surface.frame(qh, index);
        self.surface.commit();
        self.outstanding.push((buffer, lease));
        // Wait for this desktop's first authorized frame before
        // contacting a user producer.
        self.check.get_or_insert_with(Instant::now);
        self.still = still;
        self.ready = false;
    }

    fn shm_buffer(
        &self,
        file: &File,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
    ) -> io::Result<wl_buffer::WlBuffer> {
        let [w, h] = self.size;
        let len = wire::length(w, h).ok_or(io::ErrorKind::InvalidInput)?;
        // Inner compositors can require a writable MAP_SHARED wl_shm pool.
        // Never give them the sealed export. XRGB is mandatory on wl_shm.
        let mut bytes = vec![0; usize::try_from(len).map_err(io::Error::other)?];
        file.read_exact_at(&mut bytes, 0)?;
        for pixel in bytes.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let mut local = File::from(memfd_create("background", MemfdFlags::CLOEXEC)?);
        local.write_all(&bytes)?;
        let pool = shm.create_pool(local.as_fd(), len, qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, qh, ());
        pool.destroy();
        Ok(buffer)
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if version >= 4 => {
                    state.compositor = Some(registry.bind(name, 4, qh, ()));
                }
                "zwp_linux_dmabuf_v1" if version >= 3 && state.dma.is_none() => {
                    state.dma = Some(dma::Offers::new(registry.bind(name, 3, qh, ())));
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => state.shell = Some(registry.bind(name, 1, qh, ())),
                "wl_output" => state.outputs.push(Output {
                    proxy: registry.bind(name, version.min(4), qh, state.outputs.len()),
                    x: 0,
                }),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Geometry { x, .. } = event {
            state.outputs[*index].x = x;
        }
    }
}

impl Dispatch<layer::ZwlrLayerSurfaceV1, usize> for State {
    fn event(
        state: &mut Self,
        role: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            layer::Event::Configure { serial, .. } => {
                role.ack_configure(serial);
                state.heads[*index].ready = true;
            }
            layer::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.heads[*index].ready = true;
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        state: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Server-created wl_buffers don't inherit their params' user data.
        // Match the actual proxy, including for out-of-order releases.
        for head in &mut state.heads {
            if let Some(i) = head.outstanding.iter().position(|(b, _)| b == buffer) {
                if let (_, Some(lease)) = head.outstanding.swap_remove(i) {
                    head.releases.push(lease);
                }
                break;
            }
        }
        buffer.destroy();
    }
}
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore shell::ZwlrLayerShellV1);
