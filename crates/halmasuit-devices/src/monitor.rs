//! Lab-only bridge. Run once under the output account, with one private
//! SOCK_SEQPACKET socket as stdout. No broker, client or PCM descriptors.
#![forbid(unsafe_code)]

use std::io;
use std::os::fd::AsFd;

use halmasuit_devices::{Preference, Token, alsa::Monitor};
use nix::poll::{PollFd, PollFlags, poll};
use nix::unistd::write;

fn main() -> io::Result<()> {
    let seat = std::env::args().nth(1).ok_or(io::ErrorKind::InvalidInput)?;
    let mut monitor = Monitor::new(&seat)?;
    let mut generation = 0_u64;
    let mut previous: Option<Token> = None;
    loop {
        let status = monitor.refresh(&Preference::Only);
        let record = if let Ok(output) = monitor.current() {
            if previous.as_ref() != Some(&output.token) {
                generation = generation
                    .checked_add(1)
                    .ok_or(io::ErrorKind::InvalidData)?;
                previous = Some(output.token.clone());
            }
            let node = output.endpoint.node;
            let stamp = output.endpoint.connection.stamp();
            format!(
                "{generation} {} {} {} {} {}",
                node.card, node.device, stamp.dev, stamp.ino, stamp.rdev
            )
        } else {
            previous = None;
            String::from("-")
        };
        if write(io::stdout(), record.as_bytes())? != record.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        // Heartbeat also reconciles delayed udev metadata. A racing scan
        // retires the old selection immediately, then retries sooner.
        let timeout = if status.is_ok() { 1000_u16 } else { 100 };
        poll(
            &mut [PollFd::new(monitor.as_fd(), PollFlags::POLLIN)],
            timeout,
        )?;
    }
}
