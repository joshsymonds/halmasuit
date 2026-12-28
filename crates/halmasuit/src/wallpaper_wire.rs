//! A login-local socket. The first message carries the output's desktop
//! x coordinate and a connection to the inner display for SO_PEERCRED.
//!
//! The host replies with its width, height (little-endian i32) and one
//! byte indicating whether another head follows. Subsequently each
//! FRAME pull gets one byte and an immutable, tightly packed XBGR8888 file.
//! A DMA pull is D, count (u8), then that many distinct explicit XRGB8888
//! modifiers (u64). The host may reply with FRAME or STATIC instead.
//! A DMA reply is D, F/S, stride (u32), lease (u64), modifier (u64)
//! and one fd for plane 0 at offset 0, same extent. RELEASE + lease
//! returns that frame. Integers are LE. Send each small request in one
//! write and each fd packet in one sendmsg. A short or malformed packet
//! closes only this subscription.

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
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

pub const DMA: u8 = b'D';
pub const RELEASE: u8 = b'R';
pub const FORMAT: smithay::backend::allocator::Fourcc =
    smithay::backend::allocator::Fourcc::Xrgb8888;
pub const SLOTS: usize = 2;
const PLANE_LEN: usize = 22;
const MAX_MODIFIERS: u8 = 64;
const MODIFIER_BYTES: usize = MAX_MODIFIERS as usize * 8;

fn explicit(modifier: u64) -> bool {
    modifier != u64::from(smithay::backend::allocator::Modifier::Invalid) && modifier != u64::MAX
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Modifiers(Vec<u64>);

impl Modifiers {
    pub fn insert(&mut self, modifier: u64) -> bool {
        if self.0.len() >= usize::from(MAX_MODIFIERS)
            || !explicit(modifier)
            || self.0.contains(&modifier)
        {
            return false;
        }
        self.0.push(modifier);
        true
    }

    pub fn as_slice(&self) -> &[u64] {
        &self.0
    }

    pub fn send_pull(&self, mut socket: &UnixStream) -> io::Result<()> {
        if self.0.is_empty() {
            return socket.write_all(&[FRAME]);
        }
        let mut packet = [0; 2 + MODIFIER_BYTES];
        packet[0] = DMA;
        packet[1] = u8::try_from(self.0.len()).map_err(io::Error::other)?;
        for (dst, modifier) in packet[2..].as_chunks_mut::<8>().0.iter_mut().zip(&self.0) {
            *dst = modifier.to_le_bytes();
        }
        let bytes = &packet[..2 + self.0.len() * 8];
        if socket.write(bytes)? != bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }

    /// The caller consumed D. A short body (including WouldBlock) must
    /// close the subscription so a suffix cannot become a new opcode.
    pub fn receive(mut socket: &UnixStream) -> io::Result<Self> {
        let mut count = [0];
        socket
            .read_exact(&mut count)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        if !(1..=MAX_MODIFIERS).contains(&count[0]) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let n = usize::from(count[0]);
        let mut bytes = [0; MODIFIER_BYTES];
        let body = &mut bytes[..n * 8];
        socket
            .read_exact(body)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let mut modifiers = Self(Vec::with_capacity(n));
        for &raw in body.as_chunks::<8>().0 {
            if !modifiers.insert(u64::from_le_bytes(raw)) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(modifiers)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plane {
    pub stride: u32,
    pub lease: u64,
    pub modifier: u64,
    pub still: bool,
}

impl Plane {
    pub fn encode(self) -> [u8; PLANE_LEN] {
        let mut packet = [0; PLANE_LEN];
        packet[0] = DMA;
        packet[1] = if self.still { STATIC } else { FRAME };
        packet[2..6].copy_from_slice(&self.stride.to_le_bytes());
        packet[6..14].copy_from_slice(&self.lease.to_le_bytes());
        packet[14..].copy_from_slice(&self.modifier.to_le_bytes());
        packet
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Shm(bool),
    Dma(Plane),
}

pub fn valid_plane([w, h]: [i32; 2], stride: u32, bytes: u64) -> bool {
    length(w, h).is_some()
        && stride.is_multiple_of(4)
        && stride >= w.unsigned_abs() * 4
        && stride
            .checked_mul(h.unsigned_abs())
            .is_some_and(|n| u64::from(n) <= bytes)
}

pub fn receive_frame(
    stream: &UnixStream,
    size: [i32; 2],
    modifiers: &[u64],
) -> io::Result<(File, Frame)> {
    // One outstanding pull. Leave room to detect oversized responses.
    let mut packet = [0; PLANE_LEN + 1];
    let (fd, n) = receive_packet(stream, &mut packet)?;
    let file = File::from(fd);
    let info = match &packet[..n] {
        [kind @ (FRAME | STATIC)] if valid(&file, size[0], size[1]) => Frame::Shm(*kind == STATIC),
        [DMA, kind @ (FRAME | STATIC), ..] if n == PLANE_LEN => {
            let stride = u32::from_le_bytes(packet[2..6].try_into().unwrap());
            let lease = u64::from_le_bytes(packet[6..14].try_into().unwrap());
            let modifier = u64::from_le_bytes(packet[14..n].try_into().unwrap());
            if lease == 0
                || !explicit(modifier)
                || !modifiers.contains(&modifier)
                || !valid_plane(size, stride, file.metadata()?.len())
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Frame::Dma(Plane {
                stride,
                lease,
                modifier,
                still: *kind == STATIC,
            })
        }
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    Ok((file, info))
}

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
    let (fd, n) = receive_packet(stream, packet)?;
    if n != packet.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(fd)
}

fn receive_packet(stream: &UnixStream, packet: &mut [u8]) -> io::Result<(OwnedFd, usize)> {
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = net::recvmsg(
        stream,
        &mut [IoSliceMut::new(packet)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg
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
        return Ok((fd, msg.bytes));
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

    #[test]
    fn dma_stride_covers_each_row_and_fits_in_the_plane() {
        assert!(valid_plane([3, 2], 16, 32));
        assert!(!valid_plane([3, 2], 8, 32));
        assert!(!valid_plane([3, 2], 16, 31));
        assert!(!valid_plane([3, 2], 13, 32));
        assert!(!valid_plane([3, -1], 16, 32));
        assert!(!valid_plane([1, 2], u32::MAX - 3, u64::MAX));
    }

    #[test]
    fn dma_pull_is_bounded_and_preserves_explicit_modifiers() {
        let (tx, mut rx) = UnixStream::pair().unwrap();
        rx.set_nonblocking(true).unwrap();
        let mut offers = Modifiers::default();
        assert!(!offers.insert(0x00ff_ffff_ffff_ffff));
        let mut tag = [0];
        offers.send_pull(&tx).unwrap();
        rx.read_exact(&mut tag).unwrap();
        assert_eq!(tag, [FRAME]);
        assert!(offers.insert(0x0300_0000_00e0_8014));
        assert!(!offers.insert(0x0300_0000_00e0_8014));
        for value in 0..MAX_MODIFIERS - 1 {
            assert!(offers.insert(u64::from(value)));
        }
        assert!(!offers.insert(1000));
        offers.send_pull(&tx).unwrap();
        rx.read_exact(&mut tag).unwrap();
        assert_eq!(tag, [DMA]);
        assert_eq!(Modifiers::receive(&rx).unwrap(), offers);
    }

    #[test]
    fn malformed_dma_pull_cannot_be_reinterpreted_as_another_request() {
        for body in [
            vec![],
            vec![0],
            vec![MAX_MODIFIERS + 1],
            vec![1, FRAME],
            [vec![1], 0x00ff_ffff_ffff_ffff_u64.to_le_bytes().to_vec()].concat(),
            [vec![2], vec![0; 16]].concat(),
        ] {
            let (mut tx, rx) = UnixStream::pair().unwrap();
            rx.set_nonblocking(true).unwrap();
            tx.write_all(&body).unwrap();
            assert_eq!(
                Modifiers::receive(&rx).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn dma_and_shm_replies_are_distinct_and_bounded() {
        let (tx, rx) = UnixStream::pair().unwrap();
        let frame = immutable(&[0; 16]).unwrap();
        let plane = Plane {
            stride: 8,
            lease: 42,
            modifier: 0x0300_0000_00e0_8014,
            still: true,
        };
        let offered = &[0, plane.modifier];
        send(&tx, &plane.encode(), &frame).unwrap();
        let (_, info) = receive_frame(&rx, [2, 2], offered).unwrap();
        assert_eq!(info, Frame::Dma(plane));
        send(&tx, &[FRAME], &frame).unwrap();
        assert_eq!(
            receive_frame(&rx, [2, 2], offered).unwrap().1,
            Frame::Shm(false)
        );
        for modifiers in [&[][..], &[0]] {
            send(&tx, &plane.encode(), &frame).unwrap();
            assert!(receive_frame(&rx, [2, 2], modifiers).is_err());
        }
        let implicit = Plane {
            modifier: 0x00ff_ffff_ffff_ffff,
            ..plane
        };
        send(&tx, &implicit.encode(), &frame).unwrap();
        assert!(receive_frame(&rx, [2, 2], &[implicit.modifier]).is_err());
        let mut oversized = plane.encode().to_vec();
        oversized.push(0);
        let stale = Plane { lease: 0, ..plane }.encode();
        for bytes in [
            &oversized[..],
            &stale,
            &plane.encode()[..14],
            &[DMA],
            &[STATIC, 0],
        ] {
            send(&tx, bytes, &frame).unwrap();
            assert!(receive_frame(&rx, [2, 2], offered).is_err());
        }
    }
}
