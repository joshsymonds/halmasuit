//! A window has one ordered GLES command stream, including the surfaceless
//! Smithay draws. A later fence covers all earlier submissions on that stream.
//! Keep one batch in the waiter and at most one newer batch queued. Neither
//! retirement nor flushing depends on another event or a successful swap.
use std::{
    fs::File,
    io,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

use glow::HasContext;
use smithay::backend::{
    egl::{EGLDisplay, fence::EGLFence},
    renderer::gles::{Capability, GlesRenderer},
};

#[derive(Default)]
struct Leases {
    scene: Option<File>,
    paint: Option<File>,
}

impl Leases {
    const fn scene(lease: File) -> Self {
        Self {
            scene: Some(lease),
            paint: None,
        }
    }

    const fn paint(lease: File) -> Self {
        Self {
            scene: None,
            paint: Some(lease),
        }
    }

    // Replacing a shared lock with an already-held lock on the same file
    // leaves no gap in which a measurement could start.
    fn merge(&mut self, other: Self) {
        if other.scene.is_some() {
            self.scene = other.scene;
        }
        if other.paint.is_some() {
            self.paint = other.paint;
        }
    }
}

struct Queue<F> {
    next: Option<(F, Leases)>,
    failed: Option<(io::Error, Leases)>,
    closing: bool,
}

impl<F> Queue<F> {
    fn submit(&mut self, fence: io::Result<F>, leases: Leases) {
        match fence {
            Ok(fence) => {
                let mut batch = self
                    .next
                    .take()
                    .map_or_else(Leases::default, |(_, old)| old);
                batch.merge(leases);
                self.next = Some((fence, batch));
            }
            Err(error) => self
                .failed
                .get_or_insert_with(|| (error, Leases::default()))
                .1
                .merge(leases),
        }
    }
}

type Shared<F> = Arc<(Mutex<Queue<F>>, Condvar)>;

struct Waiter<F> {
    shared: Shared<F>,
    thread: Option<JoinHandle<()>>,
}

impl<F: Send + 'static> Waiter<F> {
    fn new(wait: impl Fn(F) -> io::Result<()> + Send + 'static) -> io::Result<Self> {
        let shared = Arc::new((
            Mutex::new(Queue {
                next: None,
                failed: None,
                closing: false,
            }),
            Condvar::new(),
        ));
        let worker = shared.clone();
        let thread = thread::Builder::new()
            .name("studio-fences".into())
            .spawn(move || {
                let (lock, wake) = &*worker;
                loop {
                    let mut queue = wake
                        .wait_while(lock.lock().unwrap(), |q| q.next.is_none() && !q.closing)
                        .unwrap();
                    let Some((fence, leases)) = queue.next.take() else {
                        break;
                    };
                    drop(queue);
                    // Never hold the queue mutex while waiting on the GPU.
                    if let Err(error) = wait(fence) {
                        lock.lock().unwrap().submit(Err(error), leases);
                    }
                }
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    fn submit(&self, fence: io::Result<F>, leases: Leases) {
        self.shared.0.lock().unwrap().submit(fence, leases);
        self.shared.1.notify_one();
    }
}

impl<F> Waiter<F> {
    // Failed creation or waiting proves nothing about outstanding work.
    // Hold both kinds of lease through an exceptional drain on the owner.
    fn recover(&self, drain: impl FnOnce() -> io::Result<()>) -> io::Result<Option<io::Error>> {
        let mut queue = self.shared.0.lock().unwrap();
        if queue.failed.is_some() {
            drain()?;
        }
        Ok(queue.failed.take().map(|(error, _)| error))
    }

    fn close(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.shared.0.lock().unwrap().closing = true;
            self.shared.1.notify_one();
            thread.join().expect("Studio fence worker");
        }
    }
}

impl<F> Drop for Waiter<F> {
    fn drop(&mut self) {
        self.close();
    }
}

pub(super) struct Completion {
    display: EGLDisplay,
    waiter: Waiter<EGLFence>,
}

impl Completion {
    pub(super) fn new(renderer: &mut GlesRenderer) -> io::Result<Self> {
        // Smithay itself falls back to glFinish at every Frame::finish
        // without GL_OES_EGL_sync and working EGL fence support.
        if !renderer.capabilities().contains(&Capability::ExportFence) {
            return Err(io::Error::other("Studio requires GL_OES_EGL_sync"));
        }
        let display = renderer.egl_context().display().clone();
        renderer
            .with_context(|_| EGLFence::create(&display))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        let waiter = Waiter::new(|fence: EGLFence| {
            if fence.client_wait(None, false).map_err(io::Error::other)? {
                Ok(())
            } else {
                Err(io::Error::other("Studio EGL fence did not signal"))
            }
        })?;
        Ok(Self { display, waiter })
    }

    #[expect(unsafe_code, reason = "flush a fence on the current Smithay context")]
    pub(super) fn scene(&self, renderer: &mut GlesRenderer, lease: File) {
        let fence = renderer
            .with_context(|gl| {
                let fence = EGLFence::create(&self.display);
                // SAFETY: with_context made this command stream current.
                unsafe { gl.Flush() };
                fence.map_err(io::Error::other)
            })
            .map_err(io::Error::other)
            .flatten();
        self.waiter.submit(fence, Leases::scene(lease));
    }

    #[expect(
        unsafe_code,
        reason = "flush the window context before handing off the lease"
    )]
    pub(super) fn paint(&self, gl: &glow::Context, lease: File) {
        let fence = EGLFence::create(&self.display).map_err(io::Error::other);
        // SAFETY: Called immediately after painting on this current context.
        unsafe { gl.flush() };
        self.waiter.submit(fence, Leases::paint(lease));
    }

    pub(super) fn recover(
        &self,
        drain: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Option<io::Error>> {
        self.waiter.recover(drain)
    }

    pub(super) fn close(&mut self) {
        self.waiter.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn held(file: &File) -> bool {
        match file.try_lock() {
            Ok(()) => {
                file.unlock().unwrap();
                false
            }
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(e) => panic!("{e}"),
        }
    }

    fn shared(file: &tempfile::NamedTempFile) -> io::Result<File> {
        let lease = file.reopen()?;
        lease.try_lock_shared()?;
        Ok(lease)
    }

    #[test]
    fn blocked_swap_needs_no_more_submissions_to_release_both_leases() -> io::Result<()> {
        let scene = tempfile::NamedTempFile::new()?;
        let paint = tempfile::NamedTempFile::new()?;
        let (started, waiting) = mpsc::channel();
        let (signal, gpu) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        let waiter = Waiter::new(move |id: u32| {
            started.send(id).unwrap();
            gpu.recv_timeout(timeout).map_err(io::Error::other)
        })?;
        let draw = || -> io::Result<Leases> { Ok(Leases::scene(shared(&scene)?)) };
        waiter.submit(Ok(1), draw()?);
        assert_eq!(waiting.recv_timeout(timeout).unwrap(), 1);
        waiter.submit(Ok(2), Leases::paint(shared(&paint)?));
        for id in 3..=100 {
            waiter.submit(Ok(id), draw()?);
        }
        assert!(held(scene.as_file()) && held(paint.as_file()));
        signal.send(()).unwrap();
        // All later submissions share a command stream. Only its last
        // fence needs a wait, even though both lock classes remain held.
        assert_eq!(waiting.recv_timeout(timeout).unwrap(), 100);
        assert!(held(scene.as_file()) && held(paint.as_file()));
        signal.send(()).unwrap();
        let start = Instant::now();
        while held(scene.as_file()) || held(paint.as_file()) {
            assert!(start.elapsed() < timeout);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(waiter.recover(|| panic!("unexpected drain"))?.is_none());
        Ok(())
    }

    #[test]
    fn creation_and_wait_errors_keep_exclusion_until_successful_recovery() -> io::Result<()> {
        let scene = tempfile::NamedTempFile::new()?;
        let paint = tempfile::NamedTempFile::new()?;
        let mut waiter = Waiter::new(|()| Err(io::Error::other("wait failed")))?;
        waiter.submit(Ok(()), Leases::scene(shared(&scene)?));
        waiter.submit(
            Err(io::Error::other("no fence")),
            Leases::paint(shared(&paint)?),
        );
        waiter.close();
        assert!(
            waiter
                .recover(|| Err(io::Error::other("no context")))
                .is_err()
        );
        let error = waiter.recover(|| {
            assert!(held(scene.as_file()) && held(paint.as_file()));
            Ok(())
        })?;
        assert!(error.is_some());
        assert!(!held(scene.as_file()) && !held(paint.as_file()));
        Ok(())
    }

    #[test]
    fn flushed_egl_fence_retires_without_swap_or_another_frame() -> io::Result<()> {
        let mut renderer = crate::studio_gl::preview_renderer()?;
        let completion = Completion::new(&mut renderer)?;
        let lease = tempfile::NamedTempFile::new()?;
        completion.scene(&mut renderer, shared(&lease)?);
        let start = Instant::now();
        while held(lease.as_file()) {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}
