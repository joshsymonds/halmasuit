//! One accepted systemd SOCK_SEQPACKET connection on stdin per process.
//! The service runs with the input group. Only a successful open has a
//! reply, and exit closes the connection in all cases.

use std::io::{self, IoSlice, IoSliceMut};
use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd};

use halmasuit::seat_input;
use nix::sys::socket::{ControlMessage, MsgFlags, SockType, getsockopt, recvmsg, sendmsg, sockopt};

fn main() -> io::Result<()> {
    if nix::unistd::geteuid().is_root() {
        return Err(io::Error::other("halmasuit-input must run unprivileged"));
    }
    let uid = std::env::var("HALMASUIT_COMPOSITOR_UID").map_err(io::Error::other)?;
    let stdin = io::stdin();
    let socket = stdin.as_fd();
    let rdev = request(socket, compositor_uid(&uid)?)?;
    let device = seat_input::open_hotplug(rdev)?;
    reply(socket, rdev, device.as_fd())
}

fn compositor_uid(value: &str) -> io::Result<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|&uid| !matches!(uid, 0 | u32::MAX) && value.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| io::Error::other("invalid HALMASUIT_COMPOSITOR_UID"))
}

fn request(socket: BorrowedFd<'_>, uid: u32) -> io::Result<u64> {
    if getsockopt(&socket, sockopt::SockType)? != SockType::SeqPacket {
        return Err(io::Error::other("expected SOCK_SEQPACKET on stdin"));
    }
    if getsockopt(&socket, sockopt::PeerCredentials)?.uid() != uid {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }

    // No control buffer: the kernel discards any incoming rights and
    // reports MSG_CTRUNC. Reject oversized records even with a valid prefix.
    let mut bytes = [0; 8];
    let mut payload = [IoSliceMut::new(&mut bytes)];
    let msg = recvmsg::<()>(socket.as_raw_fd(), &mut payload, None, MsgFlags::empty())?;
    if msg.bytes != 8
        || msg
            .flags
            .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid input request",
        ));
    }
    Ok(u64::from_le_bytes(bytes))
}

fn reply(socket: BorrowedFd<'_>, rdev: u64, device: BorrowedFd<'_>) -> io::Result<()> {
    let bytes = rdev.to_le_bytes();
    let sent = sendmsg::<()>(
        socket.as_raw_fd(),
        &[IoSlice::new(&bytes)],
        &[ControlMessage::ScmRights(&[device.as_raw_fd()])],
        MsgFlags::MSG_NOSIGNAL,
        None,
    )?;
    if sent != bytes.len() {
        return Err(io::Error::from(io::ErrorKind::WriteZero));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::{AddressFamily, ControlMessageOwned, SockFlag, send, socketpair};
    use nix::unistd::geteuid;
    use std::os::fd::{OwnedFd, RawFd};

    fn pair() -> (OwnedFd, OwnedFd) {
        socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_NONBLOCK,
        )
        .expect("socketpair")
    }

    #[test]
    fn uid_must_be_a_nonroot_decimal_uid() {
        assert_eq!(compositor_uid("998").unwrap(), 998);
        for uid in ["", "root", "0", "-1", "+1", "4294967295", "4294967296"] {
            assert!(compositor_uid(uid).is_err(), "{uid}");
        }
    }

    #[test]
    fn authenticates_before_reading_one_little_endian_number() {
        let (client, server) = pair();
        let uid = geteuid().as_raw();
        send(
            client.as_raw_fd(),
            &[1, 2, 3, 4, 5, 6, 7, 8],
            MsgFlags::empty(),
        )
        .unwrap();
        assert_eq!(
            request(server.as_fd(), uid ^ 1).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(request(server.as_fd(), uid).unwrap(), 0x0807_0605_0403_0201);
    }

    #[test]
    fn rejects_short_long_and_ancillary_requests() {
        let (client, server) = pair();
        let uid = geteuid().as_raw();
        for bytes in [&[0; 7][..], &[0; 9][..]] {
            send(client.as_raw_fd(), bytes, MsgFlags::empty()).unwrap();
            assert_eq!(
                request(server.as_fd(), uid).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        reply(client.as_fd(), 1, client.as_fd()).unwrap();
        assert_eq!(
            request(server.as_fd(), uid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn reply_contains_one_descriptor_and_the_device_number() {
        let (client, server) = pair();
        reply(server.as_fd(), 0x0d40, server.as_fd()).unwrap();
        let mut bytes = [0; 8];
        let mut payload = [IoSliceMut::new(&mut bytes)];
        let mut control = nix::cmsg_space!([RawFd; 1]);
        let msg = recvmsg::<()>(
            client.as_raw_fd(),
            &mut payload,
            Some(&mut control),
            MsgFlags::MSG_CMSG_CLOEXEC,
        )
        .unwrap();
        assert_eq!(msg.bytes, 8);
        assert!(!msg.flags.contains(MsgFlags::MSG_TRUNC));
        let mut controls = msg.cmsgs().unwrap();
        let Some(ControlMessageOwned::ScmRights(fds)) = controls.next() else {
            panic!("expected SCM_RIGHTS");
        };
        assert_eq!(fds.len(), 1);
        nix::unistd::close(fds[0]).unwrap();
        assert!(controls.next().is_none());
        assert_eq!(bytes, [0x40, 0x0d, 0, 0, 0, 0, 0, 0]);
    }
}
