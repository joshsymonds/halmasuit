//! A login-local socket. The first message carries the output's desktop
//! x coordinate and a connection to the inner display for SO_PEERCRED.
//!
//! The host replies with its width, height (little-endian i32) and one
//! byte indicating whether another head follows. Subsequently each
//! pull gets exactly one byte and (for pixels) an immutable, tightly packed
//! XBGR8888 file. Stream framing errors close only this subscription.

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

use smithay::reexports::rustix::{
    cmsg_space,
    fs::{self, MemfdFlags, SealFlags},
    net::{
        self, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
        SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    },
};

pub const FRAME: u8 = b'F';
pub const STATIC: u8 = b'S';
pub const VISIBLE: u8 = b'V';

pub fn send(stream: &UnixStream, bytes: &[u8], fd: &impl AsFd) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd.as_fd()];
    if !control.push(SendAncillaryMessage::ScmRights(&fds))
        || net::sendmsg(
            stream,
            &[IoSlice::new(bytes)],
            &mut control,
            SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
        )? != bytes.len()
    {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub fn receive(stream: &UnixStream, packet: &mut [u8]) -> io::Result<OwnedFd> {
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = net::recvmsg(
        stream,
        &mut [IoSliceMut::new(packet)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg.bytes != packet.len()
        || msg
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut messages = control.drain();
    if let Some(RecvAncillaryMessage::ScmRights(mut rights)) = messages.next()
        && let Some(fd) = rights.next()
        && rights.next().is_none()
        && messages.next().is_none()
    {
        return Ok(fd);
    }
    Err(io::ErrorKind::InvalidData.into())
}

fn seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL
}

pub fn immutable(bytes: &[u8]) -> io::Result<File> {
    let mut file = File::from(fs::memfd_create(
        "wallpaper",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    file.write_all(bytes)?;
    fs::fcntl_add_seals(&file, seals())?;
    Ok(file)
}

pub fn length(w: i32, h: i32) -> Option<i32> {
    (w > 0 && h > 0)
        .then_some(w)?
        .checked_mul(h)?
        .checked_mul(4)
}

pub fn valid(file: &File, w: i32, h: i32) -> bool {
    fs::fcntl_get_seals(file).is_ok_and(|flags| flags.contains(seals()))
        && length(w, h).is_some_and(|n| {
            file.metadata()
                .is_ok_and(|m| m.len() == n.unsigned_abs().into())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sealed_complete_frames_survive_handoff() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let mut frame = immutable(&[1, 2, 3, 4]).unwrap();
        send(&sender, &[FRAME], &frame).unwrap();
        assert!(frame.write_all(&[0]).is_err());
        assert!(frame.set_len(2).is_err());
        drop(frame);
        let mut header = [0];
        let received = File::from(receive(&receiver, &mut header).unwrap());
        assert_eq!(header, [FRAME]);
        assert!(valid(&received, 1, 1));
        assert!(!valid(&received, 2, 1));
        assert!(!valid(&received, i32::MAX, 2));
        assert!(!valid(&tempfile::tempfile().unwrap(), 1, 1));
    }
}
