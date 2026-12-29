//! Only the broker sends us rights. Only the renderer receives a right,
//! a fresh presentation latch made here in the device-owning process.
use rustix::{
    cmsg_space,
    net::{
        self, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    },
};
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

pub(super) struct Offer {
    pub uid: u32,
    pub delivery: OwnedFd,
    pub leader: OwnedFd,
}

fn receive(
    socket: &impl AsFd,
    data: &mut [u8],
    control: &mut RecvAncillaryBuffer<'_>,
) -> io::Result<usize> {
    let msg = net::recvmsg(
        socket,
        &mut [IoSliceMut::new(data)],
        control,
        RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
    )?;
    if msg
        .flags
        .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(msg.bytes)
}

pub(super) fn offer(broker: &OwnedFd) -> io::Result<Offer> {
    let mut data = [0; 4];
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(2))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    if receive(broker, &mut data, &mut control)? != data.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut fds = Vec::new();
    for item in control.drain() {
        let RecvAncillaryMessage::ScmRights(rights) = item else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        fds.extend(rights);
    }
    let [delivery, leader] = fds.try_into().map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Offer {
        uid: u32::from_ne_bytes(data),
        delivery,
        leader,
    })
}

const SEND: SendFlags = SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL);

pub(super) fn latch(delivery: &OwnedFd) -> io::Result<UnixStream> {
    let (gate, display) = UnixStream::pair()?;
    gate.set_nonblocking(true)?;
    display.set_nonblocking(true)?;
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let rights = [display.as_fd()];
    if !control.push(SendAncillaryMessage::ScmRights(&rights))
        || net::sendmsg(delivery, &[IoSlice::new(b"C")], &mut control, SEND)? != 1
    {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(gate)
}

pub(super) fn send(socket: &impl AsFd, packet: &[u8]) -> io::Result<()> {
    if net::send(socket, packet, SEND)? != packet.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub(super) fn expect(socket: &impl AsFd, expected: &[u8]) -> io::Result<()> {
    // Also catch trailing bytes on the stream latch, which lacks MSG_TRUNC.
    let mut data = [0; 17];
    let count = receive(socket, &mut data, &mut RecvAncillaryBuffer::default())?;
    if &data[..count] != expected {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::{AddressFamily, SocketFlags, SocketType};

    fn pair() -> (OwnedFd, OwnedFd) {
        net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap()
    }

    #[test]
    fn challenge_requires_one_exact_packet_without_rights() {
        let (tx, rx) = pair();
        for len in [15, 17, 18] {
            send(&tx, &[3; 18][..len]).unwrap();
            assert!(expect(&rx, &[3; 16]).is_err());
        }
        send(&tx, &[4; 16]).unwrap();
        assert!(expect(&rx, &[3; 16]).is_err());
        let _gate = latch(&tx).unwrap();
        assert!(expect(&rx, b"C").is_err());
        send(&tx, &[3; 16]).unwrap();
        expect(&rx, &[3; 16]).unwrap();
    }

    #[test]
    fn offer_rejects_truncation_and_missing_or_extra_rights() {
        let (tx, rx) = pair();
        let uid = 1234_u32.to_ne_bytes();
        for (len, count) in [(3, 2), (5, 2), (4, 1), (4, 3), (4, 2)] {
            let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(3))];
            let mut control = SendAncillaryBuffer::new(&mut space);
            let rights = [tx.as_fd(); 3];
            assert!(control.push(SendAncillaryMessage::ScmRights(&rights[..count])));
            let mut data = [0; 5];
            data[..4].copy_from_slice(&uid);
            net::sendmsg(&tx, &[IoSlice::new(&data[..len])], &mut control, SEND).unwrap();
            let result = offer(&rx);
            if (len, count) == (4, 2) {
                assert_eq!(result.unwrap().uid, 1234);
            } else {
                assert!(result.is_err());
            }
        }
    }
}
