//! Each authenticated login owns its own listener. A subscription is
//! bound to the inner display's kernel peer, never a PID from the wire.
//! Only service pulls for the current foreground at dispatch boundaries.

mod wake;

use std::cell::Cell;
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::LoopHandle;
use halmasuit::wallpaper_wire::{self as wire, DMA, FRAME, RELEASE, VISIBLE};
use halmasuit_greetd::server::peer_credentials;
use smithay::output::Output;
use wake::Wake;

use crate::{ClientState, HalmasuitState, Resource, SessionState, desktop, drm::DrmBackend};

pub struct Listener {
    wake: Wake<HalmasuitState>,
    socket: UnixListener,
    path: PathBuf,
    peers: Vec<Peer>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Listener {
    pub fn bind(login: &Path, handle: &LoopHandle<'static, HalmasuitState>) -> io::Result<Self> {
        let path = login.with_extension("wallpaper");
        let socket = UnixListener::bind(&path)?;
        let listener = Self {
            wake: Wake::new(handle, &socket).inspect_err(|_| {
                let _ = fs::remove_file(&path);
            })?,
            socket,
            path,
            peers: Vec::new(),
        };
        listener.socket.set_nonblocking(true)?;
        fs::set_permissions(&listener.path, Permissions::from_mode(0o666))?;
        Ok(listener)
    }

    fn dispatch(
        &mut self,
        uid: u32,
        foreground: u32,
        outputs: &[Output],
        backend: &mut DrmBackend,
        handle: &LoopHandle<'static, HalmasuitState>,
    ) -> Option<Instant> {
        // Fixed work and fd budget, even with a full accept backlog.
        if self.wake.ready()
            && let Ok((socket, _)) = self.socket.accept()
            && self.peers.len() < 32
            && socket.set_nonblocking(true).is_ok()
            && peer_credentials(&socket).is_ok_and(|peer| peer.uid == uid)
            && let Ok(wake) = Wake::new(handle, &socket)
        {
            self.peers.push(Peer {
                wake,
                socket,
                accepted: Instant::now(),
                target: None,
                request: None,
            });
        }
        backend.retain_wallpaper(foreground);
        if let Err(error) = self.wake.rearm() {
            tracing::warn!(%error, "cannot rearm wallpaper listener");
        }
        self.peers.retain_mut(|peer| {
            if peer.wake.ready() || peer.request.is_some() || peer.target.is_none() {
                let result = peer.step(uid, foreground, outputs, backend);
                if result.is_err_and(|e| e.kind() != io::ErrorKind::WouldBlock) {
                    return false;
                }
                return peer.wake.rearm().is_ok();
            }
            true
        });
        self.peers
            .iter()
            .filter_map(|peer| {
                let target = peer.target.as_ref()?;
                (target.pid == foreground && peer.request.is_some())
                    .then(|| backend.next_pull(target.head))
            })
            .min()
    }
}

// Pointer identity distinguishes subscriptions from the same desktop.
// The serial survives parking with the socket, while its pool is retired.
pub struct Subscription {
    pub pid: u32,
    pub head: usize,
    serial: Cell<u64>,
}

impl Subscription {
    pub fn new(pid: u32, head: usize) -> Rc<Self> {
        Rc::new(Self {
            pid,
            head,
            serial: Cell::new(0),
        })
    }

    pub fn next_lease(&self) -> io::Result<u64> {
        let id = self
            .serial
            .get()
            .checked_add(1)
            .ok_or(io::ErrorKind::InvalidData)?;
        self.serial.set(id);
        Ok(id)
    }
}

struct Peer {
    wake: Wake<HalmasuitState>,
    socket: UnixStream,
    accepted: Instant,
    target: Option<Rc<Subscription>>,
    request: Option<Request>,
}

enum Request {
    Frame(wire::Modifiers),
    Visible,
}

impl Peer {
    fn step(
        &mut self,
        uid: u32,
        foreground: u32,
        outputs: &[Output],
        backend: &mut DrmBackend,
    ) -> io::Result<()> {
        let Some(target) = &self.target else {
            if self.accepted.elapsed() > Duration::from_secs(5) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut x = [0; 4];
            let display = UnixStream::from(wire::receive(&self.socket, &mut x)?);
            let peer = peer_credentials(&display)?;
            drop(display);
            if peer.uid != uid {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let index = outputs
                .iter()
                .position(|o| o.current_location().x == i32::from_le_bytes(x))
                .ok_or(io::ErrorKind::InvalidInput)?;
            let size = desktop::viewport(&outputs[index]).size;
            let more = u8::from(index + 1 < outputs.len());
            let mut header = [0; 9];
            header[..4].copy_from_slice(&size.w.to_le_bytes());
            header[4..8].copy_from_slice(&size.h.to_le_bytes());
            header[8] = more;
            self.socket.write_all(&header)?;
            self.target = Some(Subscription::new(peer.pid, index));
            return Ok(());
        };
        if self.request.is_none() {
            // Up to two releases can precede the next pull. Do not leave
            // that pull waiting for an unrelated event-loop wake.
            for _ in 0..=wire::SLOTS {
                let mut byte = [0];
                self.socket.read_exact(&mut byte)?;
                self.request = Some(match byte[0] {
                    RELEASE => {
                        let mut lease = [0; 8];
                        self.socket
                            .read_exact(&mut lease)
                            .map_err(|_| io::ErrorKind::InvalidData)?;
                        backend.release_wallpaper(target, u64::from_le_bytes(lease));
                        continue;
                    }
                    FRAME => Request::Frame(wire::Modifiers::default()),
                    DMA => Request::Frame(wire::Modifiers::receive(&self.socket)?),
                    VISIBLE => Request::Visible,
                    _ => return Err(io::ErrorKind::InvalidData.into()),
                });
                break;
            }
        }
        if target.pid != foreground {
            // Do not retain dead secondary desktops awaiting activation.
            let mut byte = [0];
            if self.socket.read(&mut byte).is_ok() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            return Ok(());
        }
        match &self.request {
            Some(Request::Frame(modifiers)) => {
                if !backend.pull_wallpaper(target, &self.socket, modifiers.as_slice())? {
                    return Ok(());
                }
            }
            Some(Request::Visible) => self.socket.write_all(&[VISIBLE])?,
            None => return Err(io::ErrorKind::InvalidData.into()),
        }
        self.request = None;
        Ok(())
    }
}

impl SessionState {
    pub(super) fn wallpaper_login(
        &mut self,
        peer: &ClientState,
    ) -> Option<&mut crate::ActiveSession> {
        let Self::Visible(login) = self else {
            return None;
        };
        (login.swap.swapped()
            && peer.session_connection == Some(login.connection)
            && !peer.in_initramfs
            && peer.uid == login.uid)
            .then_some(login)
    }
}

impl HalmasuitState {
    /// Lock integration point. A protected scene must have no eligible
    /// foreground, including while the system lock is being acquired.
    pub(super) fn dispatch_wallpaper(&mut self) -> Option<Instant> {
        if self.switching.lock.owner.is_some()
            || self.switching.lock.sleeping
            || self.in_initramfs
            || self.vt_released
            || self.should_exit
            || self.shutting_down
        {
            return None;
        }
        let root = self
            .foreground_toplevel
            .as_ref()
            .filter(|root| crate::switching::mapped(root))?;
        let client = root.wl_surface().client()?;
        let peer = client.get_data::<ClientState>()?;
        let login = self.session.wallpaper_login(peer)?;
        let feed = login.endpoint.as_mut()?.wallpaper.as_mut()?;
        feed.dispatch(
            login.uid,
            peer.pid,
            &self.outputs,
            self.drm_backend.as_mut()?,
            &self.loop_handle,
        )
    }
}
