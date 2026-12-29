//! One ordered broker connection. Ancillary rights stay owned even when
//! a packet is truncated or rejected before its payload is decoded.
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

#[derive(Debug)]
pub enum Command {
    Begin,
    End(u64),
    Offer {
        login: u64,
        uid: u32,
        recovery: bool,
        delivery: OwnedFd,
        leader: OwnedFd,
    },
}

const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

fn number<T: std::str::FromStr>(word: &str) -> io::Result<T> {
    if !word.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID.into());
    }
    word.parse().map_err(|_| INVALID.into())
}

fn parse(data: &[u8], fds: Vec<OwnedFd>, serial: &mut u64) -> io::Result<Command> {
    let text = std::str::from_utf8(data).map_err(|_| INVALID)?;
    let fields: Vec<_> = text.split(' ').collect();
    match fields.as_slice() {
        ["begin"] if fds.is_empty() => Ok(Command::Begin),
        ["end", key] if fds.is_empty() => Ok(Command::End(number(key)?)),
        [op @ ("offer" | "recover"), seq, key, user] => {
            let [delivery, leader] = fds.try_into().map_err(|_| INVALID)?;
            let next = number(seq)?;
            if next <= *serial {
                return Err(INVALID.into());
            }
            let command = Command::Offer {
                login: number(key)?,
                uid: number(user)?,
                recovery: *op == "recover",
                delivery,
                leader,
            };
            *serial = next;
            Ok(command)
        }
        _ => Err(INVALID.into()),
    }
}

pub fn receive(socket: &OwnedFd, serial: &mut u64) -> io::Result<Option<Command>> {
    let mut data = [0; 64];
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(2))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = net::recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut data)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
    )?;
    if msg
        .flags
        .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(INVALID.into());
    }
    let mut fds = Vec::new();
    for item in control.drain() {
        let RecvAncillaryMessage::ScmRights(rights) = item else {
            return Err(INVALID.into());
        };
        fds.extend(rights);
    }
    if msg.bytes == 0 && fds.is_empty() {
        return Ok(None);
    }
    parse(&data[..msg.bytes], fds, serial).map(Some)
}

/// Only the process holding the PCM can create a new cutoff latch.
pub fn offer(delivery: &OwnedFd) -> io::Result<UnixStream> {
    let (gate, display) = UnixStream::pair()?;
    gate.set_nonblocking(true)?;
    display.set_nonblocking(true)?;
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [display.as_fd()];
    if !control.push(SendAncillaryMessage::ScmRights(&fds))
        || net::sendmsg(
            delivery,
            &[IoSlice::new(b"?")],
            &mut control,
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        )? != 1
    {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(gate)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    fn rights() -> Vec<OwnedFd> {
        let (a, b) = UnixStream::pair().unwrap();
        vec![a.into(), b.into()]
    }

    #[test]
    fn serial_is_shared_across_login_and_recovery() {
        let mut serial = 0;
        assert!(matches!(
            parse(b"offer 9 3 1000", rights(), &mut serial),
            Ok(Command::Offer {
                login: 3,
                uid: 1000,
                recovery: false,
                ..
            })
        ));
        assert!(matches!(
            parse(b"begin", vec![], &mut serial),
            Ok(Command::Begin)
        ));
        assert!(parse(b"recover 9 3 1000", rights(), &mut serial).is_err());
        assert!(matches!(
            parse(b"recover 10 3 1000", rights(), &mut serial),
            Ok(Command::Offer {
                login: 3,
                uid: 1000,
                recovery: true,
                ..
            })
        ));
        assert!(matches!(
            parse(b"end 3", vec![], &mut serial),
            Ok(Command::End(3))
        ));
    }

    #[test]
    fn malformed_offers_cannot_consume_the_next_serial() {
        let mut serial = 4;
        for record in [
            b"begin".as_slice(),
            b"end 3",
            b"offer 5 1 4294967296",
            b"recover 5 1 +42",
            b"offer 5 1 42 junk",
        ] {
            assert!(parse(record, rights(), &mut serial).is_err());
        }
        assert!(parse(b"offer 5 1 42", vec![], &mut serial).is_err());
        assert_eq!(serial, 4);
    }

    #[test]
    fn truncation_releases_delivered_descriptors_and_does_not_advance() {
        use net::{AddressFamily, SocketFlags, SocketType};
        use std::io::Read;
        let (tx, rx) = net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        for (len, count) in [(65, 2), (15, 4)] {
            let mut serial = 0;
            let (mut local, remote) = UnixStream::pair().unwrap();
            local.set_nonblocking(true).unwrap();
            let mut bytes = Vec::from(b"offer 1 20 1000");
            bytes.resize(len, b' ');
            let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(4))];
            let mut msg = SendAncillaryBuffer::new(&mut space);
            let rights = [remote.as_fd(); 4];
            assert!(msg.push(SendAncillaryMessage::ScmRights(&rights[..count])));
            net::sendmsg(&tx, &[IoSlice::new(&bytes)], &mut msg, SendFlags::NOSIGNAL).unwrap();
            drop(remote);
            assert_eq!(receive(&rx, &mut serial).unwrap_err().kind(), INVALID);
            assert_eq!(serial, 0);
            assert_eq!(local.read(&mut [0]).unwrap(), 0);
        }
    }
}
