//! Optional login-local still image producer. Its only protocol is size in,
//! sealed XBGR pixels out. No producer FD or data enters Halmasuit.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use halmasuit::wallpaper_wire::{self as wire, STATIC};
use halmasuit_greetd::server::peer_credentials;
use nix::poll::{PollFd, PollFlags, poll};
use nix::unistd::getuid;
use smithay::reexports::rustix::net;

pub struct Source {
    socket: UnixStream,
    pub mapped: bool,
}

fn same_user(socket: &UnixStream) -> bool {
    peer_credentials(socket).is_ok_and(|peer| peer.uid == getuid().as_raw())
}

impl Source {
    pub fn connect(name: &[u8], size: [i32; 2]) -> io::Result<Self> {
        let fd = net::socket_with(
            net::AddressFamily::UNIX,
            net::SocketType::STREAM,
            net::SocketFlags::CLOEXEC | net::SocketFlags::NONBLOCK,
            None,
        )?;
        net::connect(&fd, &net::SocketAddrUnix::new_abstract_name(name)?)?;
        let mut socket = UnixStream::from(fd);
        if !same_user(&socket) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        socket.write_all(&[size[0].to_le_bytes(), size[1].to_le_bytes()].concat())?;
        Ok(Self {
            socket,
            mapped: false,
        })
    }

    pub fn disconnected(&self) -> bool {
        disconnected(&self.socket)
    }

    pub fn has_frame(&self) -> bool {
        let mut fds = [PollFd::new(self.socket.as_fd(), PollFlags::POLLIN)];
        !self.mapped && poll(&mut fds, 0_u8).is_ok_and(|n| n > 0)
    }

    pub fn frame(&self, size: [i32; 2]) -> io::Result<File> {
        let mut code = [0];
        let frame = File::from(wire::receive(&self.socket, &mut code)?);
        if code != [STATIC] || !wire::valid(&frame, size[0], size[1]) || self.disconnected() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(frame)
    }
}

fn disconnected(socket: &UnixStream) -> bool {
    let mut fds = [PollFd::new(socket.as_fd(), PollFlags::empty())];
    poll(&mut fds, 0_u8).map_or(true, |n| n > 0)
}

pub fn serve(name: &[u8], login: &Path, path: &str) -> super::Result<()> {
    let image = image::open(path)?;
    let listener = UnixListener::bind_addr(&SocketAddr::from_abstract_name(name)?)?;
    let mut clients = Vec::new();
    while login.with_extension("wallpaper").exists() {
        clients.retain(|client| !disconnected(client));
        let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        if poll(&mut fds, 500_u16)? == 0 {
            continue;
        }
        let (mut client, _) = listener.accept()?;
        if clients.len() >= 32 || !same_user(&client) {
            continue;
        }
        client.set_read_timeout(Some(Duration::from_millis(250)))?;
        let mut bytes = [0; 8];
        if client.read_exact(&mut bytes).is_err() {
            continue;
        }
        let [w, h] = bytes
            .as_chunks::<4>()
            .0
            .first_chunk::<2>()
            .ok_or("invalid request")?
            .map(u32::from_le_bytes);
        if w == 0 || h == 0 || w.saturating_mul(h) > 8192 * 4320 {
            continue;
        }
        let pixels = image
            .resize_exact(w, h, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let file = wire::immutable(&pixels)?;
        if wire::send(&client, &[STATIC], &file).is_ok() {
            clients.push(client);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_name_scopes_the_producer_and_same_user_can_receive() {
        let name = format!("wallpaper-test-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(&name).unwrap();
        let listener = UnixListener::bind_addr(&address).unwrap();
        assert!(Source::connect(format!("{name}-other").as_bytes(), [1, 1]).is_err());
        let source = Source::connect(name.as_bytes(), [1, 1]).unwrap();
        let (mut writer, _) = listener.accept().unwrap();
        let mut size = [0; 8];
        writer.read_exact(&mut size).unwrap();
        assert_eq!(size, [1, 0, 0, 0, 1, 0, 0, 0]);
        let frame = wire::immutable(&[1, 2, 3, 4]).unwrap();
        wire::send(&writer, &[STATIC], &frame).unwrap();
        assert!(source.has_frame());
        assert!(source.frame([1, 1]).is_ok());
    }

    #[test]
    fn invalid_frame_and_producer_loss_leave_system_in_charge() {
        let (writer, reader) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source = Source {
            socket: reader,
            mapped: false,
        };
        assert!(!source.has_frame());
        assert!(source.frame([1, 1]).is_err());
        let short = wire::immutable(&[1]).unwrap();
        wire::send(&writer, &[STATIC], &short).unwrap();
        assert!(source.frame([1, 1]).is_err());
        let valid = wire::immutable(&[1, 2, 3, 4]).unwrap();
        wire::send(&writer, &[STATIC], &valid).unwrap();
        assert!(source.has_frame());
        assert!(source.frame([1, 1]).is_ok());
        drop(writer);
        assert!(source.disconnected());
    }
}
