//! Coordinate Studio windows in one private runtime directory. The profile
//! lease pauses live scenes, while the shorter sample lease lets user-driven
//! UI repaints run between measurements. Closing the file releases the lease.
use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn lease(dir: &Path, name: &str) -> io::Result<File> {
    File::options()
        .create(true)
        .append(true)
        .open(dir.join(name))
}

fn directory() -> io::Result<std::path::PathBuf> {
    super::ipc::directory().map_err(io::Error::other)
}

const PROFILE: Gate = Gate {
    active: "profile",
    admission: "profile-admission",
};
const SAMPLE: Gate = Gate {
    active: "sample",
    admission: "sample-admission",
};

// Close admission before draining outstanding shared leases. A busy scene
// (or continuous UI input) can otherwise keep a writer out indefinitely.
struct Gate {
    active: &'static str,
    admission: &'static str,
}

impl Gate {
    fn enter(&self, dir: &Path) -> io::Result<Option<File>> {
        let Some(_admitted) = shared(lease(dir, self.admission)?)? else {
            return Ok(None);
        };
        shared(lease(dir, self.active)?)
    }

    fn drain(&self, dir: &Path, cancel: &AtomicBool) -> io::Result<File> {
        let _closed = exclusive(lease(dir, self.admission)?, cancel)?;
        exclusive(lease(dir, self.active)?, cancel)
    }
}

pub(super) fn profile(cancel: &AtomicBool) -> io::Result<File> {
    PROFILE.drain(&directory()?, cancel)
}

fn exclusive(file: File, cancel: &AtomicBool) -> io::Result<File> {
    loop {
        super::jobs::check(cancel)?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub(super) fn live() -> io::Result<Option<File>> {
    PROFILE.enter(&directory()?)
}

pub(super) fn capture() -> io::Result<File> {
    live()?.ok_or_else(|| io::Error::other("profiling in progress"))
}

fn shared(file: File) -> io::Result<Option<File>> {
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

// Keep a shared request while waiting for a redraw. The sampler checks
// for these requests *between* timed regions. Never wait for a hidden
// window to receive a Wayland callback, or for an endless stream of input.
#[derive(Default)]
pub(super) struct Paint {
    request: Option<File>,
}

impl Paint {
    pub(super) fn acquire(&mut self) -> io::Result<Option<File>> {
        self.try_paint(&directory()?)
    }

    fn try_paint(&mut self, dir: &Path) -> io::Result<Option<File>> {
        let guard = SAMPLE.enter(dir)?;
        if guard.is_some() {
            self.request = None;
        } else if self.request.is_none() {
            self.request = shared(lease(dir, "paint-request")?)?;
        }
        Ok(guard)
    }
}

pub(super) fn sample(cancel: &AtomicBool) -> io::Result<File> {
    next_sample(&directory()?, cancel)
}

fn next_sample(dir: &Path, cancel: &AtomicBool) -> io::Result<File> {
    let request = lease(dir, "paint-request")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(32) {
        super::jobs::check(cancel)?;
        match request.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    drop(request);
    SAMPLE.drain(dir, cancel)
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
    fn pending_profile_stops_new_frames_while_old_work_drains() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        let frame = PROFILE.enter(dir)?.unwrap();
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| PROFILE.drain(dir, &cancel));
            let start = Instant::now();
            while PROFILE.enter(dir).unwrap().is_some() {
                if start.elapsed() > Duration::from_secs(2) {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    panic!("profile could not close admission");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!worker.is_finished());
            drop(frame);
            let profile = worker.join().unwrap().unwrap();
            assert!(PROFILE.enter(dir).unwrap().is_none());
            drop(profile);
            assert!(PROFILE.enter(dir).unwrap().is_some());
        });
        Ok(())
    }

    #[test]
    fn requested_paint_can_run_between_samples_but_cannot_starve_them() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        let cancel = AtomicBool::new(false);
        let mut paint = Paint::default();
        let first = next_sample(dir, &cancel)?;
        assert!(paint.try_paint(dir)?.is_none());
        assert!(paint.request.is_some());
        drop(first);
        let ui = paint.try_paint(dir)?.unwrap();
        assert!(paint.request.is_none());
        assert!(lease(dir, "sample")?.try_lock().is_err());
        drop(ui);

        // A second request never receives a redraw. It can delay a sample
        // only for the grace period, even if the window stays hidden.
        let second = next_sample(dir, &cancel)?;
        assert!(paint.try_paint(dir)?.is_none());
        drop(second);
        let start = Instant::now();
        let third = next_sample(dir, &cancel)?;
        assert!(start.elapsed() >= Duration::from_millis(32));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(paint.try_paint(dir)?.is_none());
        drop(third);
        Ok(())
    }

    #[test]
    fn cancellation_interrupts_sample_while_peer_is_painting() -> io::Result<()> {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir()?;
        let peer = shared(lease(dir.path(), "sample")?)?.unwrap();
        let dir = dir.path();
        let cancelled = AtomicBool::new(false);
        std::thread::scope(|threads| {
            let task = threads.spawn(|| next_sample(dir, &cancelled));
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
