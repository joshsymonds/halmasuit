//! Coordinate Studio windows in one private runtime directory. The profile
//! lease pauses live scenes, while the shorter sample lease lets user-driven
//! UI repaints run between measurements. Closing the file releases the lease.
use std::fs::File;
use std::io;
use std::path::Path;

fn lease(dir: &Path, name: &str) -> io::Result<File> {
    File::options()
        .create(true)
        .append(true)
        .open(dir.join(name))
}

fn runtime(name: &str) -> io::Result<File> {
    lease(&super::ipc::directory().map_err(io::Error::other)?, name)
}

pub(super) fn profile(cancel: &std::sync::atomic::AtomicBool) -> io::Result<File> {
    let file = runtime("profile")?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Studio job cancelled",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub(super) fn live() -> Option<File> {
    shared(runtime("profile").ok()?)
}

fn shared(file: File) -> Option<File> {
    file.try_lock_shared().ok()?;
    Some(file)
}

pub(super) fn interactive() -> Option<File> {
    shared(runtime("sample").ok()?)
}

pub(super) fn sample() -> io::Result<File> {
    let file = runtime("sample")?;
    file.lock()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_scene_pauses_until_worker_releases_lease() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || lease(dir.path(), "profile");
        let first = shared(open()?).unwrap();
        assert!(shared(open()?).is_some());
        let worker = open()?;
        assert!(worker.try_lock().is_err());
        drop(first);
        worker.try_lock().map_err(io::Error::from)?;
        assert!(shared(open()?).is_none());
        drop(worker);
        assert!(shared(open()?).is_some());
        Ok(())
    }
}
