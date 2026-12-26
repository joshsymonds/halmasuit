//! Adopt the bootstrap's descriptor manifest once, before starting threads.
//!
//! Subsystems consume individual entries. No later environment lookup can
//! turn a recycled descriptor number back into an owned device.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;

static DEVICES: Mutex<Vec<(RawFd, OwnedFd)>> = Mutex::new(Vec::new());

fn parse(value: &str) -> io::Result<RawFd> {
    value
        .parse::<RawFd>()
        .ok()
        .filter(|fd| *fd >= 3)
        .ok_or_else(|| io::Error::other("invalid seat descriptor"))
}

/// # Safety
/// Call once on entry to the renderer, before any other code takes
/// ownership of bootstrap descriptors or creates threads.
#[expect(
    unsafe_code,
    reason = "adopting raw descriptors across exec requires an ownership contract"
)]
pub unsafe fn capture() -> io::Result<()> {
    if std::env::var_os("HALMASUIT_BOOTSTRAPPED").is_none() {
        return Ok(());
    }
    let manifest = std::env::var("HALMASUIT_SEAT_FDS").map_err(io::Error::other)?;
    let mut devices = DEVICES.lock().expect("seat descriptors poisoned");
    if !manifest.is_empty() {
        for item in manifest.split(',') {
            let fd = parse(item)?;
            // SAFETY: fcntl rejects closed descriptors. Every inherited
            // descriptor starts with CLOEXEC clear. Setting it here also
            // rejects duplicate entries before taking ownership twice.
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } != 0
                || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
            {
                return Err(io::Error::other(format!(
                    "missing or duplicate seat descriptor {fd}"
                )));
            }
            // SAFETY: validated inherited fd, transferred exclusively by exec.
            devices.push((fd, unsafe { OwnedFd::from_raw_fd(fd) }));
        }
    }
    drop(devices);
    Ok(())
}

pub fn take(raw: RawFd) -> io::Result<OwnedFd> {
    let mut devices = DEVICES.lock().expect("seat descriptors poisoned");
    let index = devices
        .iter()
        .position(|(fd, _)| *fd == raw)
        .ok_or_else(|| io::Error::other(format!("no inherited seat descriptor {raw}")))?;
    Ok(devices.swap_remove(index).1)
}

pub fn from_env(key: &str) -> io::Result<Option<OwnedFd>> {
    match std::env::var(key) {
        Ok(value) => take(parse(&value)?).map(Some),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(io::Error::other(error)),
    }
}
