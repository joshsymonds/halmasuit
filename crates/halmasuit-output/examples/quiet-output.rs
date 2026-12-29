//! Hardware-only comparison. No public listener, broker or login.
//! Receives only the lab adapter's inherited seqpacket on standard input.
//! Run in the private, single-device unit described in playback-measurements.md.
#[path = "../src/output.rs"]
mod output;

use std::io;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{getsockopt, sockopt::PeerPidfd};
use rustix::net::{self, RecvFlags, SocketType, sockopt};

fn quiet(data: &[u8]) -> bool {
    data.len() <= 1920
        && data.len().is_multiple_of(4)
        && data
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| i16::from_le_bytes(*pair).unsigned_abs() <= 32)
}

fn main() -> io::Result<()> {
    let input = io::stdin();
    if sockopt::socket_type(&input)? != SocketType::SEQPACKET
        || sockopt::socket_peercred(&input)?.uid != rustix::process::getuid()
        || rustix::process::getuid().is_root()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // The private harness checks the adapter's PID before handing us
    // this connected socket. Observe that same process through exit.
    let peer = getsockopt(&input, PeerPidfd)?;
    let mut output = output::Output::new("seat0")?;
    let mut next = Instant::now() + Duration::from_secs(1);
    let mut data = [0; 1921];
    let mut frames = 0u64;
    let mut peak = 0u16;
    loop {
        let mut fds = [
            PollFd::new(input.as_fd(), PollFlags::POLLIN),
            PollFd::new(output.as_fd(), PollFlags::POLLIN),
        ];
        poll(&mut fds, 1000u16)?;
        let received = fds[0].any().unwrap_or(false);
        if fds[1].any().unwrap_or(true) || Instant::now() >= next {
            output.refresh();
            next = Instant::now() + Duration::from_secs(1);
        }
        if !received {
            continue;
        }
        let (size, _) = net::recv(&input, &mut data, RecvFlags::empty())?;
        if size == 0 {
            break;
        }
        let block = &data[..size];
        if !quiet(block) {
            return Err(io::Error::other("invalid or loud lab packet"));
        }
        for pair in block.as_chunks::<2>().0 {
            peak = peak.max(i16::from_le_bytes(*pair).unsigned_abs());
        }
        frames += u64::try_from(size / 4).expect("bounded packet");
        output.write(block, || {
            let mut alive = [PollFd::new(peer.as_fd(), PollFlags::POLLIN)];
            poll(&mut alive, PollTimeout::ZERO) == Ok(0)
        });
    }
    output.close();
    eprintln!("lab frames {frames} peak {peak}");
    if peak == 0 {
        return Err(io::Error::other("test burst missing"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reject_oversize_partial_or_loud_stereo() {
        assert!(super::quiet(&[32, 0, 224, 255]));
        for bad in [&[33, 0, 0, 0][..], &[0, 0, 0, 128], &[0, 0], &[0; 1924]] {
            assert!(!super::quiet(bad));
        }
    }
}
