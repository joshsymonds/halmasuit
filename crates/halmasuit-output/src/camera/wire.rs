//! Only the broker sends us rights. Only the renderer receives a right,
//! a fresh presentation latch made here in the device-owning process.
use rustix::{
    cmsg_space,
    net::{
        self, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    },
};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};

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

pub(super) fn latch(delivery: &OwnedFd, tag: u8) -> io::Result<OwnedFd> {
    let (gate, display) = net::socketpair(
        net::AddressFamily::UNIX,
        net::SocketType::SEQPACKET,
        super::FLAGS,
        None,
    )?;
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let rights = [display.as_fd()];
    if !control.push(SendAncillaryMessage::ScmRights(&rights))
        || net::sendmsg(delivery, &[IoSlice::new(&[tag])], &mut control, SEND)? != 1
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
    let mut data = [0; 17];
    let count = receive(socket, &mut data, &mut RecvAncillaryBuffer::default())?;
    // Never carry a queued approval into a request, or open hardware if a
    // stop or write-half shutdown is already behind the matching reply.
    if &data[..count] != expected || crate::ready(socket) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub(super) struct Challenge([u8; 17]);

impl Challenge {
    pub fn issue(gate: &OwnedFd) -> io::Result<Self> {
        let mut packet = [b'?'; 17];
        File::open("/dev/urandom")?.read_exact(&mut packet[1..])?;
        if crate::ready(gate) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        send(gate, &packet)?;
        Ok(Self(packet))
    }

    pub fn approve(&self, gate: &OwnedFd) -> io::Result<()> {
        expect(gate, &self.packet(b'+'))
    }

    pub fn finish(self, gate: &OwnedFd) -> io::Result<()> {
        // A client or the device can disappear without a renderer command.
        // Only consume an already available stop. EOF retires the gate.
        if crate::ready(gate) {
            expect(gate, &self.packet(b'!'))?;
        }
        send(gate, &self.packet(b'.'))
    }

    const fn packet(&self, command: u8) -> [u8; 17] {
        let mut packet = self.0;
        packet[0] = command;
        packet
    }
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
    fn native_offers_deliver_one_nonblocking_packet_gate_per_class() {
        use nix::fcntl::{FcntlArg, fcntl};

        let (tx, rx) = pair();
        for tag in *b"VM" {
            let gate = latch(&tx, tag).unwrap();
            let mut data = [0];
            let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            assert_eq!(receive(&rx, &mut data, &mut control).unwrap(), 1);
            assert_eq!(data, [tag]);
            let mut messages = control.drain();
            let Some(RecvAncillaryMessage::ScmRights(mut rights)) = messages.next() else {
                panic!("missing gate");
            };
            let display = rights.next().unwrap();
            assert!(rights.next().is_none());
            assert!(messages.next().is_none());
            for fd in [&gate, &display] {
                assert_eq!(
                    net::sockopt::socket_domain(fd).unwrap(),
                    AddressFamily::UNIX
                );
                assert_eq!(
                    net::sockopt::socket_type(fd).unwrap(),
                    SocketType::SEQPACKET
                );
                assert_ne!(fcntl(fd, FcntlArg::F_GETFL).unwrap() & libc::O_NONBLOCK, 0);
            }
            send(&display, b"+").unwrap();
            expect(&gate, b"+").unwrap();
        }
    }

    #[test]
    fn early_queued_or_withdrawn_approval_never_authorizes_start() {
        let (gate, display) = pair();
        send(&display, b"+").unwrap();
        send(&display, &[b'+'; 17]).unwrap();
        assert!(expect(&gate, b"+").is_err());
        assert!(Challenge::issue(&gate).is_err());
        assert!(!crate::ready(&display));

        for withdraw in [false, true] {
            let (gate, display) = pair();
            let challenge = Challenge::issue(&gate).unwrap();
            send(&display, &challenge.packet(b'+')).unwrap();
            if withdraw {
                net::shutdown(&display, net::Shutdown::Write).unwrap();
            } else {
                send(&display, &challenge.packet(b'+')).unwrap();
            }
            assert!(challenge.approve(&gate).is_err());
        }
    }

    #[test]
    fn stale_nonce_cannot_approve_or_stop_a_later_request() {
        let (gate, display) = pair();
        let first = Challenge::issue(&gate).unwrap();
        expect(&display, &first.packet(b'?')).unwrap();
        let stale = first.packet(b'+');
        let stop = first.packet(b'!');
        let idle = first.packet(b'.');
        first.finish(&gate).unwrap();
        expect(&display, &idle).unwrap();
        let next = Challenge::issue(&gate).unwrap();
        expect(&display, &next.packet(b'?')).unwrap();
        send(&display, &stale).unwrap();
        assert!(next.approve(&gate).is_err());
        send(&display, &stop).unwrap();
        assert!(next.finish(&gate).is_err());
        assert!(!crate::ready(&display));
    }

    #[test]
    fn challenge_requires_one_exact_packet_without_rights() {
        let (tx, rx) = pair();
        for len in [1, 16, 18] {
            send(&tx, &[3; 18][..len]).unwrap();
            assert!(expect(&rx, &[3; 17]).is_err());
        }
        send(&tx, &[4; 17]).unwrap();
        assert!(expect(&rx, &[3; 17]).is_err());
        let _gate = latch(&tx, b'V').unwrap();
        assert!(expect(&rx, b"V").is_err());
        send(&tx, &[3; 17]).unwrap();
        expect(&rx, &[3; 17]).unwrap();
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
