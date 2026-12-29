//! The broker creates the delivery pair. Its peer credentials identify
//! the broker even when a provider sends the packet. Check the kernel
//! sender of each packet against the peer of the offered socket.
use std::cell::Cell;
use std::io::{self, IoSliceMut};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken, generic::Generic};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{
    ControlMessageOwned, MsgFlags, SockType, UnixCredentials, getsockopt, recv, recvmsg, send,
    setsockopt, sockopt,
};
use smithay::reexports::rustix::net::{AddressFamily, sockopt::socket_domain};

use crate::{HalmasuitState, broker_session::SeqpacketChannel};

pub fn prepare_delivery(fd: OwnedFd) -> Option<UnixStream> {
    if socket_domain(&fd).ok()? != AddressFamily::UNIX
        || getsockopt(&fd, sockopt::SockType).ok()? != SockType::SeqPacket
    {
        return None;
    }
    setsockopt(&fd, sockopt::PassCred, &true).ok()?;
    Some(fd.into())
}

pub(super) type Nonce = [u8; 16];

struct Packet {
    byte: u8,
    nonce: Option<Nonce>,
    sender: UnixCredentials,
    right: Option<OwnedFd>,
}

fn receive(socket: &UnixStream) -> io::Result<Packet> {
    let mut data = [0; 17];
    let mut iov = [IoSliceMut::new(&mut data)];
    // nix cannot iterate truncated ancillary data. Allow the full Linux
    // SCM_MAX_FD so every installed right can be adopted even on rejection.
    let mut control = nix::cmsg_space!(UnixCredentials, [RawFd; 253]);
    let msg = recvmsg::<()>(
        socket.as_raw_fd(),
        &mut iov,
        Some(&mut control),
        MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_CMSG_CLOEXEC,
    )?;
    let invalid = io::ErrorKind::InvalidData;
    let right = SeqpacketChannel::received_fd(&msg).map_err(|_| invalid)?;
    let len = msg.bytes;
    if msg
        .flags
        .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
    {
        return Err(invalid.into());
    }
    let sender = msg.cmsgs()?.find_map(|item| match item {
        ControlMessageOwned::ScmCredentials(cred) if cred.pid() > 0 => Some(cred),
        _ => None,
    });
    if len == 0 && sender.is_none() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let nonce = match len {
        1 => None,
        17 => Some(data[1..].try_into().map_err(|_| invalid)?),
        _ => return Err(invalid.into()),
    };
    Ok(Packet {
        byte: data[0],
        nonce,
        sender: sender.ok_or(invalid)?,
        right,
    })
}

pub(super) struct Offer {
    pub byte: u8,
    sender: UnixCredentials,
    gate: UnixStream,
}

impl Offer {
    pub fn receive(channel: &UnixStream) -> io::Result<Self> {
        let Packet {
            byte,
            nonce: None,
            sender,
            right: Some(right),
        } = receive(channel)?
        else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        Ok(Self {
            byte,
            sender,
            gate: right.into(),
        })
    }

    pub fn present(
        self,
        expected: Option<u32>,
        handle: &LoopHandle<'static, HalmasuitState>,
    ) -> Option<Latch> {
        let Self { byte, sender, gate } = self;
        let kind = match byte {
            b'?' | b'C' => SockType::Stream,
            b'V' | b'M' => SockType::SeqPacket,
            _ => return None,
        };
        if sender.uid() != expected?
            || socket_domain(&gate).ok()? != AddressFamily::UNIX
            || getsockopt(&gate, sockopt::SockType).ok()? != kind
            || !gate.local_addr().ok()?.is_unnamed()
            || !gate.peer_addr().ok()?.is_unnamed()
            || getsockopt(&gate, sockopt::PeerCredentials).ok()? != sender
        {
            return None;
        }
        let service = getsockopt(&gate, sockopt::PeerPidfd).ok()?;
        gate.set_nonblocking(true).ok()?;
        setsockopt(&gate, sockopt::PassCred, &true).ok()?;
        // Register both wakeups before authorizing any public route.
        let latch = Latch::watch(handle, gate, service, sender, kind)?;
        // A stale offer can already have a reply, EOF or a dead owner.
        if !latch.quiet() || !latch.send(b"+") {
            return None;
        }
        Some(latch)
    }
}

fn owner_exited(service: &OwnedFd) -> Option<bool> {
    let mut watch = [PollFd::new(service.as_fd(), PollFlags::POLLIN)];
    match poll(&mut watch, PollTimeout::ZERO).ok()? {
        0 => Some(false),
        1 if watch[0].revents()?.contains(PollFlags::POLLIN) => Some(true),
        _ => None,
    }
}

// Process readiness after dispatch, when lock/switch callbacks have run.
// Level triggering lets us bound work to one packet per gate per dispatch.
struct Watch<S: 'static> {
    handle: LoopHandle<'static, S>,
    token: RegistrationToken,
    ready: Rc<Cell<bool>>,
}

impl<S> Watch<S> {
    fn new(handle: &LoopHandle<'static, S>, fd: &Rc<impl AsFd + 'static>) -> Option<Self> {
        let ready = Rc::new(Cell::new(false));
        let notify = Rc::clone(&ready);
        let token = handle
            .insert_source(
                Generic::new(Rc::clone(fd), Interest::READ, Mode::Level),
                move |_, _, _| {
                    notify.set(true);
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|error| tracing::error!(%error, "cannot watch media provider"))
            .ok()?;
        Some(Self {
            handle: handle.clone(),
            token,
            ready,
        })
    }
}

impl<S> Drop for Watch<S> {
    fn drop(&mut self) {
        self.handle.remove(self.token);
    }
}

pub(super) enum Event {
    Request(Nonce),
    Idle(Nonce),
    Released,
    Disconnected,
    None,
}

pub(super) struct Latch {
    gate: Rc<UnixStream>,
    service: Rc<OwnedFd>,
    owner: UnixCredentials,
    kind: SockType,
    read: Option<Watch<HalmasuitState>>,
    exit: Watch<HalmasuitState>,
}

impl Latch {
    fn watch(
        handle: &LoopHandle<'static, HalmasuitState>,
        gate: UnixStream,
        service: OwnedFd,
        owner: UnixCredentials,
        kind: SockType,
    ) -> Option<Self> {
        let gate = Rc::new(gate);
        let service = Rc::new(service);
        Some(Self {
            read: Some(Watch::new(handle, &gate)?),
            exit: Watch::new(handle, &service)?,
            gate,
            service,
            owner,
            kind,
        })
    }

    pub fn ready(&self) -> bool {
        self.exit.ready.replace(false)
            || self
                .read
                .as_ref()
                .is_some_and(|watch| watch.ready.replace(false))
    }

    pub fn withdraw(&self) {
        let _ = self.gate.shutdown(Shutdown::Write);
    }

    fn quiet(&self) -> bool {
        self.read.is_some()
            && owner_exited(&self.service) == Some(false)
            && recv(
                self.gate.as_raw_fd(),
                &mut [0],
                MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_PEEK,
            ) == Err(nix::errno::Errno::EAGAIN)
    }

    fn send(&self, data: &[u8]) -> bool {
        send(
            self.gate.as_raw_fd(),
            data,
            MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL,
        ) == Ok(data.len())
    }

    pub fn reply(&self, action: u8, nonce: Nonce) -> bool {
        let mut packet = [action; 17];
        packet[1..].copy_from_slice(&nonce);
        // Don't approve a request with a cancellation already queued.
        self.quiet() && self.send(&packet)
    }

    pub fn cutoff(&mut self) -> bool {
        matches!(self.event(), Event::Released)
    }

    pub fn event(&mut self) -> Event {
        if owner_exited(&self.service) == Some(true) {
            return Event::Released;
        }
        if self.read.is_none() {
            return Event::Disconnected;
        }
        let sequenced = self.kind == SockType::SeqPacket;
        match receive(&self.gate) {
            Ok(Packet {
                byte,
                nonce,
                sender,
                right: None,
            }) if sender == self.owner => match (byte, nonce) {
                (b'-', None) => return Event::Released,
                (b'?', Some(nonce)) if sequenced => return Event::Request(nonce),
                (b'.', Some(nonce)) if sequenced => return Event::Idle(nonce),
                _ => {}
            },
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Event::None;
            }
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return self.disconnect(),
            _ => {}
        }
        // Seqpacket preserves the next frame boundary. A malformed
        // stream has no such boundary: never trust a later suffix.
        if sequenced {
            Event::None
        } else {
            self.disconnect()
        }
    }

    fn disconnect(&mut self) -> Event {
        // EOF remains readable forever. Only the pinned pidfd can now
        // prove cutoff, even if another process holds the peer socket.
        self.read = None;
        self.withdraw();
        Event::Disconnected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sender_must_be_the_process_that_created_the_pair() {
        let (mut peer, gate) = UnixStream::pair().unwrap();
        let mut credentials = libc::ucred::from(UnixCredentials::new());
        credentials.pid += 1;
        let offer = Offer {
            byte: b'?',
            sender: credentials.into(),
            gate,
        };
        let events = calloop::EventLoop::try_new().unwrap();
        assert!(
            offer
                .present(Some(credentials.uid), &events.handle())
                .is_none()
        );
        assert_eq!(std::io::Read::read(&mut peer, &mut [0]).unwrap(), 0);
    }

    #[test]
    fn gate_and_pidfd_wake_a_static_scene_and_unregister_on_drop() {
        use smithay::reexports::rustix::process::{Pid, PidfdFlags, pidfd_open};
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        use std::time::Duration;
        let mut events = calloop::EventLoop::try_new().unwrap();
        let (gate, mut peer) = UnixStream::pair().unwrap();
        let gate = Rc::new(gate);
        let read = Watch::new(&events.handle(), &gate).unwrap();
        let mut owner = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let fd = Rc::new(pidfd_open(Pid::from_child(&owner), PidfdFlags::empty()).unwrap());
        let exit = Watch::new(&events.handle(), &fd).unwrap();
        events.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(!read.ready.get() && !exit.ready.get());
        peer.write_all(b"?").unwrap();
        events.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(read.ready.replace(false) && !exit.ready.get());
        (&*gate).read_exact(&mut [0]).unwrap();
        drop(owner.stdin.take());
        owner.wait().unwrap();
        events.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(exit.ready.get() && !read.ready.get());
        let tokens = [read.token, exit.token];
        drop((read, exit));
        for token in tokens {
            assert!(events.handle().update(&token).is_err());
        }
    }

    #[test]
    fn death_of_the_pinned_owner_releases_cutoff_without_ack() {
        use smithay::reexports::rustix::process::{Pid, PidfdFlags, pidfd_open};
        use std::process::{Command, Stdio};
        let mut owner = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let service = pidfd_open(Pid::from_child(&owner), PidfdFlags::empty()).unwrap();
        let (gate, peer) = UnixStream::pair().unwrap();
        let events = calloop::EventLoop::try_new().unwrap();
        let mut latch = Latch::watch(
            &events.handle(),
            gate,
            service,
            UnixCredentials::new(),
            SockType::Stream,
        )
        .unwrap();
        drop(peer);
        assert!(!latch.cutoff());
        assert!(latch.read.is_none());
        drop(owner.stdin.take());
        owner.wait().unwrap();
        assert!(latch.cutoff());
    }
}
