//! Synchronization between GLES and primary-plane submission.

use std::io;
use std::time::{Duration, Instant};

use smithay::backend::egl::fence::EGLFence;
use smithay::backend::renderer::sync::SyncPoint;

use super::{OutputSurface, Scanout, SceneElement, presentation};

// Bound calloop's sleep only while KMS cannot wait on our behalf. In
// particular a KHR-only EGL fence has no fd to register for readiness.
pub(super) const RECHECK: Duration = Duration::from_millis(1);

pub(super) fn reached(point: &SyncPoint) -> io::Result<bool> {
    // Smithay flushes GLES when creating the point. Surface EGL errors
    // here instead of treating them as a permanently unsignalled fence.
    if let Some(fence) = point.get::<EGLFence>() {
        return fence
            .client_wait(Some(Duration::ZERO), false)
            .map_err(io::Error::other);
    }
    Ok(point.is_reached())
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum RenderSync {
    Direct,
    Kms,
    Ready,
    NoFence,
    Pending,
    Wait,
    Copy,
}

impl RenderSync {
    pub(super) fn prepare(
        point: Option<&SyncPoint>,
        needs_sync: bool,
        can_defer: bool,
    ) -> io::Result<Self> {
        let Some(point) = point else {
            return Ok(Self::Direct);
        };
        if !needs_sync {
            return Ok(Self::Kms);
        }
        if !point.contains_fence() {
            return Ok(Self::NoFence);
        }
        if reached(point)? {
            return Ok(Self::Ready);
        }
        if can_defer {
            return Ok(Self::Pending);
        }
        point.wait().map_err(io::Error::other)?;
        Ok(Self::Wait)
    }
}

/// Smithay retains the corresponding next_frame until queue_frame or
/// another render_frame. Never render over it except to replace the scene.
/// It has no scanout cookie and cannot yet satisfy a presentation request.
pub(super) struct PreparedFrame {
    pub(super) fence: SyncPoint,
    pub(super) feedback: presentation::Snapshot,
    pub(super) elements: Vec<SceneElement>,
    pub(super) marked: bool,
}

impl PreparedFrame {
    /// Only an unsignalled fence keeps the slot occupied. On failure the
    /// caller must invalidate buffer ages and request a new draw.
    pub(super) fn submit(
        slot: &mut Option<Self>,
        queue: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Option<Self>> {
        let Some(frame) = slot.take() else {
            return Ok(None);
        };
        if !reached(&frame.fence)? {
            *slot = Some(frame);
            return Ok(None);
        }
        queue()?;
        Ok(Some(frame))
    }
}

impl OutputSurface {
    pub(super) fn cancel_prepared(&mut self) -> Option<PreparedFrame> {
        let frame = self.prepared.take()?;
        if let Scanout::Compositor(compositor) = &mut self.scanout {
            // The damage tracker saw a draw that never reached scanout.
            compositor.reset_buffer_ages();
        }
        Some(frame)
    }

    pub(super) fn submit_prepared(&mut self) -> io::Result<Option<Vec<SceneElement>>> {
        let Scanout::Compositor(compositor) = &mut self.scanout else {
            unreachable!("only GBM defers a primary-plane fence");
        };
        let cookie = self.presentation.next_cookie();
        let Some(frame) = PreparedFrame::submit(&mut self.prepared, || {
            if let Some(timing) = &mut self.cadence {
                timing.queue(RenderSync::Pending);
            }
            compositor.queue_frame(cookie).map_err(io::Error::other)
        })
        .inspect_err(|_| {
            compositor.reset_buffer_ages();
            self.redraw.dirty = true;
        })?
        else {
            return Ok(None);
        };
        self.redraw.last_activity = Some(Instant::now());
        self.queued(cookie, frame.feedback, frame.marked);
        Ok(Some(frame.elements))
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::sync::atomic::{AtomicBool, Ordering};

    use smithay::backend::renderer::sync::{Fence, Interrupted};

    use super::*;

    #[derive(Debug, Default)]
    struct TestFence {
        native: bool,
        ready: AtomicBool,
    }

    fn signal(point: &SyncPoint) {
        point
            .get::<TestFence>()
            .unwrap()
            .ready
            .store(true, Ordering::Relaxed);
    }

    impl Fence for TestFence {
        fn is_signaled(&self) -> bool {
            self.ready.load(Ordering::Relaxed)
        }

        fn wait(&self) -> Result<(), Interrupted> {
            Err(Interrupted)
        }

        fn is_exportable(&self) -> bool {
            self.native
        }

        fn export(&self) -> Option<OwnedFd> {
            panic!("Smithay owns fence export")
        }
    }

    #[test]
    fn direct_and_kms_fenced_frames_need_no_host_wait() {
        let point = SyncPoint::from(TestFence {
            native: true,
            ..TestFence::default()
        });
        assert_eq!(
            RenderSync::prepare(None, false, true).unwrap(),
            RenderSync::Direct
        );
        assert_eq!(
            RenderSync::prepare(Some(&point), false, false).unwrap(),
            RenderSync::Kms
        );
    }

    #[test]
    fn a_slow_head_does_not_block_a_ready_sibling_even_with_an_exportable_fence() {
        let slow = SyncPoint::from(TestFence {
            native: true,
            ..TestFence::default()
        });
        let fast = SyncPoint::signaled();
        for _ in 0..2 {
            assert_eq!(
                RenderSync::prepare(Some(&slow), true, true).unwrap(),
                RenderSync::Pending
            );
            assert_eq!(
                RenderSync::prepare(Some(&fast), true, true).unwrap(),
                RenderSync::NoFence
            );
        }
        signal(&slow);
        assert_eq!(
            RenderSync::prepare(Some(&slow), true, true).unwrap(),
            RenderSync::Ready
        );
    }

    fn prepared(fence: SyncPoint) -> PreparedFrame {
        PreparedFrame {
            fence,
            feedback: vec![],
            elements: vec![],
            marked: true,
        }
    }

    #[test]
    fn pending_submission_is_once_only_after_signal() {
        let point = SyncPoint::from(TestFence::default());
        assert_eq!(
            RenderSync::prepare(Some(&point), true, true).unwrap(),
            RenderSync::Pending
        );
        let mut slot = Some(prepared(point.clone()));
        let mut count = 0;
        let mut queue = || {
            count += 1;
            Ok(())
        };
        let mut poll = || PreparedFrame::submit(&mut slot, &mut queue).unwrap();
        assert!(poll().is_none());
        signal(&point);
        assert!(poll().unwrap().marked);
        assert!(poll().is_none());
        assert_eq!(count, 1);
    }

    #[test]
    fn rejected_queue_cannot_resubmit_the_same_frame() {
        let mut slot = Some(prepared(SyncPoint::signaled()));
        assert!(PreparedFrame::submit(&mut slot, || Err(io::Error::other("rejected"))).is_err());
        assert!(slot.is_none());
    }

    #[test]
    fn interrupted_immediate_wait_cannot_authorize_scanout() {
        let point = SyncPoint::from(TestFence::default());
        assert!(RenderSync::prepare(Some(&point), true, false).is_err());
    }
}
