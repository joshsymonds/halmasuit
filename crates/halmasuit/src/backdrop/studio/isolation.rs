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
    exclusive(runtime("profile")?, cancel)
}

fn exclusive(file: File, cancel: &std::sync::atomic::AtomicBool) -> io::Result<File> {
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Studio job cancelled",
            ));
        }
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub(super) fn live() -> io::Result<Option<File>> {
    shared(runtime("profile")?)
}

fn shared(file: File) -> io::Result<Option<File>> {
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(super) fn interactive() -> io::Result<Option<File>> {
    shared(runtime("sample")?)
}

pub(super) fn sample(cancel: &std::sync::atomic::AtomicBool) -> io::Result<File> {
    exclusive(runtime("sample")?, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_scene_pauses_until_worker_releases_lease() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || lease(dir.path(), "profile");
        let first = shared(open()?)?.unwrap();
        assert!(shared(open()?)?.is_some());
        let worker = open()?;
        assert!(worker.try_lock().is_err());
        drop(first);
        worker.try_lock().map_err(io::Error::from)?;
        assert!(shared(open()?)?.is_none());
        drop(worker);
        assert!(shared(open()?)?.is_some());
        Ok(())
    }

    #[test]
    fn cancellation_interrupts_sample_while_peer_is_painting() -> io::Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir()?;
        let peer = shared(lease(dir.path(), "sample")?)?.unwrap();
        let worker = lease(dir.path(), "sample")?;
        let cancelled = AtomicBool::new(false);
        std::thread::scope(|threads| {
            let task = threads.spawn(|| exclusive(worker, &cancelled));
            std::thread::sleep(std::time::Duration::from_millis(20));
            cancelled.store(true, Ordering::Relaxed);
            let start = std::time::Instant::now();
            while !task.is_finished() && start.elapsed() < std::time::Duration::from_secs(2) {
                std::thread::yield_now();
            }
            let interrupted = task.is_finished();
            drop(peer);
            assert!(interrupted);
            assert_eq!(
                task.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        });
        Ok(())
    }
}
