//! Seat 0 evdev descriptors for bootstrap and the one-shot hotplug service.
//! Both select nodes locally. Only a device number crosses the socket.

use std::env;
use std::fs::{self, Metadata, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::PathBuf;
use std::process::Command;

use nix::sys::stat::{major, minor};

const INPUT_MAJOR: u64 = 13;

/// Bootstrap keeps these descriptors alive and clears CLOEXEC for the
/// renderer exec. Always overwrite the list, including on a headless boot.
pub fn prepare(cmd: &mut Command) -> io::Result<Vec<OwnedFd>> {
    let mut devices = Vec::new();
    if env::var_os("HALMASUIT_SKIP_DRM_MASTER").is_none() {
        for node in event_nodes()? {
            match node.open(Phase::Bootstrap) {
                Ok(fd) => devices.push(fd),
                Err(e) => eprintln!("skipping {}: {e}", node.path.display()),
            }
        }
    }
    let numbers = devices
        .iter()
        .map(|fd| fd.as_raw_fd().to_string())
        .collect::<Vec<_>>();
    cmd.env("HALMASUIT_INPUT_FDS", numbers.join(","));
    Ok(devices)
}

/// Resolve a hotplug request against the current event nodes. Never open
/// unrelated devices while looking up the requested number.
pub fn open_hotplug(rdev: u64) -> io::Result<OwnedFd> {
    event_nodes()?
        .find(|node| node.metadata.rdev() == rdev)
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?
        .open(Phase::Hotplug)
}

#[derive(Clone, Copy)]
enum Phase {
    Bootstrap,
    Hotplug,
}

struct EventNode {
    path: PathBuf,
    metadata: Metadata,
}

fn event_name(name: &str) -> bool {
    name.strip_prefix("event")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn event_nodes() -> io::Result<impl Iterator<Item = EventNode>> {
    let entries = match fs::read_dir("/dev/input") {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    Ok(entries.into_iter().flatten().filter_map(|entry| {
        let entry = entry.ok()?;
        if !event_name(entry.file_name().to_str()?) {
            return None;
        }
        // DirEntry::metadata doesn't follow symlinks. Unplug can race
        // enumeration, so a vanished entry mustn't hide other keyboards.
        let metadata = entry.metadata().ok()?;
        (metadata.file_type().is_char_device() && major(metadata.rdev()) == INPUT_MAJOR).then(
            || EventNode {
                path: entry.path(),
                metadata,
            },
        )
    }))
}

/// udev omits ID_SEAT for the default seat. Other properties may contain
/// non-UTF-8 bytes and mustn't obscure an explicit seat assignment.
fn seat0(record: &[u8]) -> bool {
    record
        .split(|&b| b == b'\n')
        .filter_map(|line| line.strip_prefix(b"E:ID_SEAT="))
        .all(|seat| seat == b"seat0")
}

impl EventNode {
    fn open(&self, phase: Phase) -> io::Result<OwnedFd> {
        let rdev = self.metadata.rdev();
        let record = format!("/run/udev/data/c{}:{}", major(rdev), minor(rdev));
        match fs::read(record) {
            Ok(data) if !seat0(&data) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "outside seat0",
                ));
            }
            Ok(_) => {}
            // Early keyboards can precede udev in the initrd. Hotplug
            // rescans already wait for the record, so require it there.
            Err(e) if matches!(phase, Phase::Bootstrap) && e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&self.path)?;
        let opened = file.metadata()?;
        // A replacement may reuse the same event number during hotplug.
        if !opened.file_type().is_char_device()
            || opened.rdev() != rdev
            || opened.dev() != self.metadata.dev()
            || opened.ino() != self.metadata.ino()
        {
            return Err(io::Error::other("input node changed during open"));
        }
        Ok(file.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_decimal_event_nodes() {
        assert!(event_name("event0"));
        assert!(event_name("event123"));
        for name in [
            "event", "event+1", "event2x", "event3/4", "mouse0", "event９",
        ] {
            assert!(!event_name(name), "{name}");
        }
    }

    #[test]
    fn default_or_explicit_seat0_only() {
        assert!(seat0(b"E:ID_INPUT=1\n"));
        assert!(seat0(b"E:ID_SEAT=seat0\nE:ID_INPUT=1\n"));
        assert!(!seat0(b"E:NAME=\xff\nE:ID_SEAT=seat1\n"));
        assert!(!seat0(b"E:ID_SEAT=seat0\nE:ID_SEAT=seat01"));
        assert!(!seat0(b"E:ID_SEAT=\n"));
    }
}
