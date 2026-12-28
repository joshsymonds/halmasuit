//! Each authenticated login owns its own listener. A subscription is
//! bound to the inner display's kernel peer, never a PID from the wire.
//! Only service pulls for the current foreground at dispatch boundaries.

use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use halmasuit::wallpaper_wire::{self as wire, FRAME, VISIBLE};
use halmasuit_greetd::server::peer_credentials;
use smithay::output::Output;

use crate::{ClientState, HalmasuitState, Resource, SessionState, desktop, drm::DrmBackend};

pub struct Listener {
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
    pub fn bind(login: &Path) -> io::Result<Self> {
        let path = login.with_extension("wallpaper");
        let socket = UnixListener::bind(&path)?;
        let listener = Self {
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
    ) {
        // Fixed work and fd budget, even with a full accept backlog.
        if let Ok((socket, _)) = self.socket.accept()
            && self.peers.len() < 32
            && socket.set_nonblocking(true).is_ok()
            && peer_credentials(&socket).is_ok_and(|peer| peer.uid == uid)
        {
            self.peers.push(Peer {
                socket,
                accepted: Instant::now(),
                target: None,
                request: None,
            });
        }
        self.peers
            .retain_mut(|peer| match peer.step(uid, foreground, outputs, backend) {
                Ok(()) => true,
                Err(e) => e.kind() == io::ErrorKind::WouldBlock,
            });
    }
}

struct Peer {
    socket: UnixStream,
    accepted: Instant,
    target: Option<(u32, usize)>,
    request: Option<u8>,
}

impl Peer {
    fn step(
        &mut self,
        uid: u32,
        foreground: u32,
        outputs: &[Output],
        backend: &mut DrmBackend,
    ) -> io::Result<()> {
        let Some((pid, index)) = self.target else {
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
            self.target = Some((peer.pid, index));
            return Ok(());
        };
        if self.request.is_none() {
            let mut byte = [0];
            self.socket.read_exact(&mut byte)?;
            self.request = Some(byte[0]);
        }
        if pid != foreground {
            // Do not retain dead secondary desktops awaiting activation.
            let mut byte = [0];
            if self.socket.read(&mut byte).is_ok() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            return Ok(());
        }
        match self.request {
            Some(FRAME) => {
                let Some((kind, frame)) = backend.pull_wallpaper(index)? else {
                    return Ok(());
                };
                wire::send(&self.socket, &[kind], &frame)?;
            }
            Some(VISIBLE) => self.socket.write_all(&[VISIBLE])?,
            _ => return Err(io::ErrorKind::InvalidData.into()),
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
    pub(super) fn dispatch_wallpaper(&mut self) {
        if self.switching.lock.owner.is_some()
            || self.switching.lock.sleeping
            || self.in_initramfs
            || self.vt_released
            || self.should_exit
            || self.shutting_down
        {
            return;
        }
        let Some(root) = self
            .foreground_toplevel
            .as_ref()
            .filter(|root| crate::switching::mapped(root))
        else {
            return;
        };
        let Some(client) = root.wl_surface().client() else {
            return;
        };
        let Some(peer) = client.get_data::<ClientState>() else {
            return;
        };
        if let Some(login) = self.session.wallpaper_login(peer)
            && let Some(feed) = login.endpoint.as_mut().and_then(|ep| ep.wallpaper.as_mut())
            && let Some(backend) = self.drm_backend.as_mut()
        {
            feed.dispatch(login.uid, peer.pid, &self.outputs, backend);
        }
    }
}
