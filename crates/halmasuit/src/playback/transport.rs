//! The broker creates the delivery pair. Its peer credentials identify
//! the broker even when a provider sends the packet. Check the kernel
//! sender of each packet against the peer of the offered stream.
use std::io::{self, IoSliceMut};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{
    ControlMessageOwned, MsgFlags, SockType, UnixCredentials, getsockopt, recv, recvmsg, send,
    setsockopt, sockopt,
};
use smithay::reexports::rustix::net::{AddressFamily, sockopt::socket_domain};

use crate::broker_session::SeqpacketChannel;

pub fn prepare_delivery(fd: OwnedFd) -> Option<UnixStream> {
    if socket_domain(&fd).ok()? != AddressFamily::UNIX
        || getsockopt(&fd, sockopt::SockType).ok()? != SockType::SeqPacket
    {
        return None;
    }
    setsockopt(&fd, sockopt::PassCred, &true).ok()?;
    Some(fd.into())
}

struct Packet {
    byte: u8,
    sender: UnixCredentials,
    right: Option<OwnedFd>,
}

fn receive(socket: &UnixStream) -> io::Result<Packet> {
    let mut data = [0; 2];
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
    if msg.bytes == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if msg.bytes != 1
        || msg
            .flags
            .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
    {
        return Err(invalid.into());
    }
    let sender = msg
        .cmsgs()?
        .find_map(|item| match item {
            ControlMessageOwned::ScmCredentials(cred) if cred.pid() > 0 => Some(cred),
            _ => None,
        })
        .ok_or(invalid)?;
    Ok(Packet {
        byte: data[0],
        sender,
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
            sender,
            right,
        } = receive(channel)?;
        let gate = right.ok_or(io::ErrorKind::InvalidData)?.into();
        Ok(Self { byte, sender, gate })
    }

    pub fn present(self, expected: Option<u32>) -> Option<Latch> {
        let Self { sender, gate, .. } = self;
        if sender.uid() != expected?
            || socket_domain(&gate).ok()? != AddressFamily::UNIX
            || getsockopt(&gate, sockopt::SockType).ok()? != SockType::Stream
            || !gate.local_addr().ok()?.is_unnamed()
            || !gate.peer_addr().ok()?.is_unnamed()
            || getsockopt(&gate, sockopt::PeerCredentials).ok()? != sender
        {
            return None;
        }
        let service = getsockopt(&gate, sockopt::PeerPidfd).ok()?;
        setsockopt(&gate, sockopt::PassCred, &true).ok()?;
        // A stale offer can already have a reply, EOF or a dead owner.
        // Never send '+' on it, or consume the following recovery offer.
        let flags = MsgFlags::MSG_DONTWAIT;
        if owner_exited(&service) != Some(false)
            || recv(gate.as_raw_fd(), &mut [0], flags | MsgFlags::MSG_PEEK)
                != Err(nix::errno::Errno::EAGAIN)
            || send(gate.as_raw_fd(), b"+", flags | MsgFlags::MSG_NOSIGNAL) != Ok(1)
        {
            return None;
        }
        Some(Latch {
            gate,
            service,
            owner: Some(sender),
        })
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

pub(super) struct Latch {
    gate: UnixStream,
    service: OwnedFd,
    owner: Option<UnixCredentials>,
}

impl Latch {
    pub fn withdraw(&self) {
        let _ = self.gate.shutdown(Shutdown::Write);
    }

    pub fn cutoff(&mut self) -> bool {
        // A provider may retire independently (including on control
        // loss). Only its exact, authenticated '-' or verified exit
        // proves cutoff. Never reinterpret a malformed stream's suffix.
        if let Some(owner) = self.owner {
            match receive(&self.gate) {
                Ok(Packet {
                    byte: b'-',
                    sender,
                    right: None,
                }) if sender == owner => return true,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                _ => self.owner = None,
            }
        }
        owner_exited(&self.service) == Some(true)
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
        assert!(offer.present(Some(credentials.uid)).is_none());
        assert_eq!(std::io::Read::read(&mut peer, &mut [0]).unwrap(), 0);
    }

    #[test]
    fn death_of_the_pinned_owner_releases_cutoff_without_ack() {
        use smithay::reexports::rustix::process::{Pid, PidfdFlags, pidfd_open};
        use std::process::{Command, Stdio};
        let mut owner = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let service = pidfd_open(Pid::from_child(&owner), PidfdFlags::empty()).unwrap();
        let (gate, peer) = UnixStream::pair().unwrap();
        let mut latch = Latch {
            gate,
            service,
            owner: Some(UnixCredentials::new()),
        };
        drop(peer);
        assert!(!latch.cutoff());
        drop(owner.stdin.take());
        owner.wait().unwrap();
        assert!(latch.cutoff());
    }
}
