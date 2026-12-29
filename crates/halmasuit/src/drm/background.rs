//! Per-output, compositor-private desktop wallpaper. Reuse the latest
//! complete image while the GPU works on at most one replacement.
//! Neither buffer is ever shared with a wallpaper subscriber.

use std::io;
use std::time::{Duration, Instant};

use smithay::backend::egl::fence::EGLFence;
use smithay::backend::renderer::element::texture::TextureBuffer;
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::utils::{Rectangle, Transform};

use super::{Fourcc, GlesRenderer, GlesTexture, SceneElement, feed, render_sync};
use crate::wallpaper::backend::Retained;

struct Latest<T> {
    current: Option<T>,
    pending: Option<T>,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Self {
            current: None,
            pending: None,
        }
    }
}

impl<T> Latest<T> {
    const fn can_sample(&self) -> bool {
        self.pending.is_none()
    }

    fn export_source(&self, reuse_current: bool) -> Option<&T> {
        self.pending
            .as_ref()
            .or_else(|| self.current.as_ref().filter(|_| reuse_current))
    }

    fn poll(&mut self, ready: impl FnOnce(&T) -> io::Result<bool>) -> io::Result<Option<T>> {
        let Some(candidate) = self.pending.take() else {
            return Ok(None);
        };
        // Drop only the failed candidate on a fence query error.
        if ready(&candidate)? {
            return Ok(self.current.replace(candidate));
        }
        self.pending = Some(candidate);
        Ok(None)
    }
}

struct Sample {
    // Only shaders without their own backing texture need a copy.
    spare: Option<GlesTexture>,
    image: Retained,
    fence: SyncPoint,
}

#[derive(Default)]
pub(super) struct Background {
    images: Latest<Sample>,
    spare: Option<GlesTexture>,
    budget: budget::Budget,
    pub(super) requested: bool,
}

impl Background {
    /// A cache hit without damage produces no flip to wake the next
    /// draw. Poll at most once per refresh until the replacement lands.
    pub(super) fn retry(&self, now: Instant, period: Option<Duration>) -> Option<Instant> {
        (self.requested || !self.images.can_sample())
            .then(|| now + period.unwrap_or(Duration::from_millis(16)))
    }

    /// Never wait for wallpaper. Only a completed replacement gets a
    /// new element identity, so an unchanged image incurs no damage.
    pub(super) fn latest(
        &mut self,
        next: Option<Instant>,
        period: Option<Duration>,
    ) -> Option<SceneElement> {
        match self
            .images
            .poll(|sample| render_sync::reached(&sample.fence))
        {
            Ok(Some(old)) => self.spare = old.spare,
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "discarding wallpaper fence"),
        }
        self.requested =
            self.budget
                .request(Instant::now(), next, period, !self.images.can_sample());
        self.element()
    }

    pub(super) fn deadline(&self, next: Option<Instant>) -> Option<Instant> {
        self.budget.deadline(next)
    }

    pub(super) fn feed_deadline(&self, next: Option<Instant>) -> Option<Instant> {
        self.budget.feed_deadline(Instant::now(), next)
    }

    fn element(&self) -> Option<SceneElement> {
        Some(self.images.current.as_ref()?.image.element())
    }

    /// A feed pull during a slow draw may copy its result in GLES
    /// command order. During backoff even an export-only dispatch must
    /// use the private cache unless the scene requested a replacement.
    pub(super) fn export_source(&self, next: Option<Instant>) -> Option<SceneElement> {
        let reuse = next.is_some() && self.budget.reduced() && !self.requested;
        Some(self.images.export_source(reuse)?.image.element())
    }

    /// Initial draw seeds the cache. Subsequent draws run after the
    /// client pass, with the current desktop clock, skipping missed ticks.
    pub(super) fn stage(
        &mut self,
        renderer: &mut GlesRenderer,
        size: [i32; 2],
        source: &SceneElement,
        retained: Option<Retained>,
    ) -> io::Result<Option<SceneElement>> {
        self.requested = false;
        let sample = if let Some(image) = retained
            && let Some(fence) = producer_fence(renderer)
        {
            Sample {
                image,
                spare: None,
                fence,
            }
        } else {
            self.copy(renderer, size, source)?
        };
        if self.images.current.is_none() {
            self.images.current = Some(sample);
            return Ok(self.element());
        }
        self.images.pending = Some(sample);
        Ok(None)
    }

    fn copy(
        &mut self,
        renderer: &mut GlesRenderer,
        size: [i32; 2],
        source: &SceneElement,
    ) -> io::Result<Sample> {
        let [w, h] = size;
        let mut texture = match self.spare.take() {
            Some(texture) => texture,
            None => renderer
                .create_buffer(Fourcc::Abgr8888, (w, h).into())
                .map_err(io::Error::other)?,
        };
        let mut target = renderer.bind(&mut texture).map_err(io::Error::other)?;
        let fence = feed::draw(renderer, &mut target, size, source)?;
        drop(target);
        let buffer = TextureBuffer::from_texture(
            renderer,
            texture.clone(),
            1,
            Transform::Normal,
            Some(vec![Rectangle::from_size((w, h).into())]),
        );
        Ok(Sample {
            spare: Some(texture),
            image: Retained::full(buffer, (w, h).into()),
            fence,
        })
    }
}

/// Flush the producer's current GLES queue without a CPU wait. On
/// renderers without EGL sync, retain the existing renderer-fenced draw.
fn producer_fence(renderer: &mut GlesRenderer) -> Option<SyncPoint> {
    let display = renderer.egl_context().display().clone();
    renderer
        .with_context(|_| {
            let fence = EGLFence::create(&display).ok()?;
            fence.client_wait(Some(Duration::ZERO), true).ok()?;
            Some(SyncPoint::from(fence))
        })
        .ok()?
}

mod budget {
    //! Admission for one visible head's private wallpaper producer.
    //!
    //! Keep the engine's absolute deadline at full speed. Under sustained
    //! pressure, space requests by at least 50 then 100 ms. These are gates
    //! on the existing shared sample, never a second animation clock.

    use std::time::{Duration, Instant};

    use super::super::STALL;

    // A whole missed 30 Hz sample, allowing for fractional boundaries.
    const MISSED: Duration = Duration::from_millis(34);
    const BACK_OFF: i8 = 3;
    const RECOVER: i8 = 12;
    const SPACING: [Duration; 3] = [
        Duration::ZERO,
        Duration::from_millis(50),
        Duration::from_millis(100),
    ];

    #[derive(Default)]
    pub(super) struct Budget {
        due: Option<Instant>,
        // Consume once per sample, even if many repaints see the same fence.
        unobserved: Option<Instant>,
        level: usize,
        // Consecutive late observations are positive, healthy ones negative.
        streak: i8,
    }

    impl Budget {
        fn observe(&mut self, late: bool) {
            if late {
                self.streak = self.streak.max(0) + 1;
                if self.streak == BACK_OFF {
                    self.level = (self.level + 1).min(SPACING.len() - 1);
                    self.streak = 0;
                }
            } else {
                self.streak = self.streak.min(0) - 1;
                if self.streak == -RECOVER {
                    self.level = self.level.saturating_sub(1);
                    self.streak = 0;
                }
            }
        }

        pub(super) fn request(
            &mut self,
            now: Instant,
            next: Option<Instant>,
            period: Option<Duration>,
            pending: bool,
        ) -> bool {
            let Some(next) = next else {
                // Unclocked backends and active turns keep per-flip sampling.
                *self = Self::default();
                return !pending;
            };
            let mut missed = false;
            if let Some(due) = self.due {
                // A preceding head may have crossed the boundary while
                // drawing. All heads still share this dispatch's old sample.
                if now < due || next <= due {
                    return false;
                }
                let delay = now - due;
                let refresh = period.unwrap_or(Duration::from_millis(16));
                missed = delay >= (refresh * 2).max(MISSED);
                if delay >= STALL {
                    // A dormant output has no history of missed work to replay.
                    *self = Self::default();
                } else if let Some(start) = self.unobserved {
                    // A draw may have started just before a shared boundary.
                    // Give it a refresh before calling its fence late. Allow
                    // two refreshes of scheduling slack on low-rate displays.
                    if pending && now - start < refresh {
                        return false;
                    }
                    self.unobserved = None;
                    self.observe(pending || missed);
                    self.due = Some(due.max(start + SPACING[self.level]));
                }
            }
            if pending || self.due.is_some_and(|due| now < due) {
                return false;
            }
            // Don't redraw immediately if a long gap ended just before a
            // boundary. Healthy frames keep the engine's exact deadline.
            let mut spacing = SPACING[self.level];
            if missed || next <= now {
                spacing = spacing.max(MISSED / 2);
            }
            self.unobserved = Some(now);
            self.due = Some(next.max(now + spacing));
            true
        }

        pub(super) fn deadline(&self, next: Option<Instant>) -> Option<Instant> {
            Some(next?).max(self.due)
        }

        pub(super) const fn reduced(&self) -> bool {
            self.level != 0
        }

        pub(super) fn feed_deadline(&self, now: Instant, next: Option<Instant>) -> Option<Instant> {
            if self.reduced() {
                Some(next?.max(now + SPACING[self.level]))
            } else {
                self.deadline(next)
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const MS: fn(u64) -> Duration = Duration::from_millis;

        fn request(budget: &mut Budget, now: Instant, pending: bool) -> bool {
            budget.request(now, Some(now + MS(33)), Some(MS(8)), pending)
        }

        fn overload(budget: &mut Budget, mut now: Instant) -> Instant {
            for _ in 0..3 {
                assert!(request(budget, now, false));
                // Repeated client frames observing one late fence count once.
                for ms in 33..40 {
                    assert!(!request(budget, now + MS(ms), true));
                }
                now += MS(40);
            }
            now
        }

        #[test]
        fn transient_pressure_and_young_fences_keep_normal_cadence() {
            let mut budget = Budget::default();
            let mut now = Instant::now();
            for _ in 0..10 {
                assert!(request(&mut budget, now, false));
                // One late sample, followed by a healthy one.
                assert!(!request(&mut budget, now + MS(33), true));
                now += MS(40);
                assert!(budget.request(now, Some(now + MS(2)), Some(MS(8)), false));
                assert!(!request(&mut budget, now + MS(2), true));
                now += MS(6);
                assert!(!budget.reduced());
            }
        }

        #[test]
        fn resuming_near_a_boundary_never_bursts_or_resamples_a_stale_dispatch() {
            let mut budget = Budget::default();
            let start = Instant::now();
            assert!(request(&mut budget, start, false));
            // A sibling held the CPU across the boundary. This dispatch
            // still references the same wallpaper instant.
            assert!(!budget.request(start + MS(35), Some(start + MS(33)), None, false));
            for gap in [95, 5000] {
                let now = start + MS(gap);
                assert!(budget.request(now, Some(now + MS(1)), None, false));
                assert!(!request(&mut budget, now + MS(1), false));
                assert!(request(&mut budget, now + MS(33), false));
            }
        }

        #[test]
        fn export_only_pulls_respect_backoff_without_advancing_the_scene() {
            let mut budget = Budget::default();
            let now = overload(&mut budget, Instant::now());
            let next = Some(now + MS(5));
            assert_eq!(budget.feed_deadline(now, next), Some(now + MS(50)));
            assert_eq!(budget.feed_deadline(now, None), None);
            assert_eq!(budget.deadline(None), None);
            assert_eq!(budget.deadline(next), Some(now + MS(10)));
            assert!(request(&mut budget, now + MS(10), false));
        }

        #[test]
        fn repeated_late_fences_back_off_in_steps_and_recover_slowly() {
            let mut budget = Budget::default();
            let mut now = overload(&mut budget, Instant::now());
            assert!(!request(&mut budget, now, false));
            now += MS(10);
            for spacing in [50, 50, 50, 100, 100, 100, 100] {
                assert!(request(&mut budget, now, false));
                assert!(!request(&mut budget, now + MS(spacing), true));
                assert!(!request(&mut budget, now + MS(spacing + 1), true));
                now = budget.deadline(Some(now + MS(spacing + 2))).unwrap();
            }
            for spacing in [100, 50] {
                for _ in 0..12 {
                    assert!(request(&mut budget, now, false));
                    assert_eq!(budget.deadline(Some(now + MS(33))), Some(now + MS(spacing)));
                    now += MS(spacing);
                }
            }
            assert!(request(&mut budget, now, false));
            assert!(request(&mut budget, now + MS(33), false));
        }

        #[test]
        fn missed_opportunities_skip_debt_but_idle_and_turns_do_not_train_the_budget() {
            let mut budget = Budget::default();
            let start = Instant::now();
            for tick in 0..=3 {
                let now = start + MS(tick * 90);
                assert!(request(&mut budget, now, false));
                assert!(!request(&mut budget, now, false));
            }
            let now = start + MS(270);
            assert_eq!(budget.deadline(Some(now + MS(33))), Some(now + MS(50)));
            let resumed = now + Duration::from_secs(5);
            assert!(request(&mut budget, resumed, false));
            assert_eq!(
                budget.deadline(Some(resumed + MS(33))),
                Some(resumed + MS(33))
            );
            let turn = overload(&mut budget, resumed + Duration::from_secs(5));
            assert!(budget.request(turn, None, None, false));
            assert_eq!(budget.deadline(None), None);
            assert!(budget.request(turn, None, None, false));
            assert!(request(&mut budget, turn, false));
            assert!(request(&mut budget, turn + MS(33), false));
        }

        #[test]
        fn mixed_refresh_heads_track_the_shared_clock_independently() {
            let start = Instant::now();
            for hz in [24, 60, 120, 144, 240] {
                let mut healthy = Budget::default();
                let mut slow = Budget::default();
                let period = Duration::from_secs(1) / hz;
                let slow_hz = if hz == 60 { 144 } else { 60 };
                let slow_period = Duration::from_secs(1) / slow_hz;
                let mut last = None;
                let mut ready = start;
                let mut reduced = false;
                // All refreshes divide 720. Only call each head on its own ticks.
                for frame in 0_u64..720 * 4 {
                    let elapsed = Duration::from_secs(frame) / 720;
                    let now = start + elapsed;
                    let tick = elapsed.as_nanos() * 30 / 1_000_000_000;
                    let end = ((tick + 1) * 1_000_000_000).div_ceil(30);
                    let next = Some(start + Duration::from_nanos(u64::try_from(end).unwrap()));
                    if frame.is_multiple_of(720 / u64::from(slow_hz))
                        && slow.request(now, next, Some(slow_period), now < ready)
                    {
                        ready = now + MS(60);
                        reduced |= slow.deadline(next) > next;
                    }
                    if !frame.is_multiple_of(720 / u64::from(hz)) {
                        continue;
                    }
                    assert_eq!(
                        healthy.request(now, next, Some(period), false),
                        next != last
                    );
                    assert_eq!(healthy.deadline(next), next);
                    last = next;
                }
                assert!(reduced, "{slow_hz} Hz head never reduced sampling");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_reuses_private_images_and_only_defers_animation() {
        use super::super::{Redraw, Repaint, Work};

        let mut images = Latest {
            current: Some(10),
            pending: None,
        };
        let mut cache = Background::default();
        let start = Instant::now();
        let ms = Duration::from_millis;
        for n in 0..=3 {
            let now = start + ms(n * 90);
            assert!(cache.budget.request(now, Some(now + ms(33)), None, false));
        }
        let now = start + ms(270);
        let next = Some(now + ms(33));
        let mut head = Redraw::default();
        head.rendered(now, false, cache.deadline(next));
        assert_eq!(head.deadline(false, now), Some(now + ms(50)));
        let early = now + ms(34);
        let work = |head: &Redraw, pull| head.work(Repaint::Scheduled, false, false, pull, early);
        assert_eq!(work(&head, false), Work::Idle);
        assert_eq!(work(&head, true), Work::Export);
        assert_eq!(images.export_source(cache.budget.reduced()), Some(&10));
        assert_eq!(images.export_source(false), None);
        head.dirty = true;
        assert_eq!(work(&head, false), Work::Scene);
        assert!(!cache.budget.request(early, Some(now + ms(67)), None, false));
        assert_eq!(cache.retry(early, None), None);
        images.pending = Some(11);
        assert_eq!(images.export_source(true), Some(&11));
        assert_eq!(images.export_source(false), Some(&11));
        assert_eq!(images.current, Some(10));
    }

    #[test]
    fn idle_wallpaper_rearms_only_while_waiting_for_an_image() {
        let mut cache = Background::default();
        let now = Instant::now();
        let period = Duration::from_millis(8);
        assert_eq!(cache.retry(now, Some(period)), None);
        cache.requested = true;
        assert_eq!(cache.retry(now, Some(period)), Some(now + period));
        assert!(cache.retry(now, None).unwrap() > now);
    }

    #[test]
    fn a_failed_fence_discards_only_the_candidate() {
        let mut images = Latest {
            current: Some(11),
            pending: Some(12),
        };
        assert!(
            images
                .poll(|_| Err(io::Error::other("fence failed")))
                .is_err()
        );
        assert_eq!(images.current, Some(11));
        assert!(images.can_sample());
    }

    #[test]
    fn slow_wallpaper_never_consumes_a_client_slot_or_queues_a_backlog() {
        let mut slow = Latest {
            current: Some(0),
            pending: Some(1),
        };
        let mut fast = Latest {
            current: Some(0),
            pending: None,
        };
        for frame in 1..=120 {
            assert_eq!(slow.poll(|_| Ok(false)).unwrap(), None);
            assert_eq!(slow.current, Some(0));
            assert!(!slow.can_sample());
            assert!(fast.can_sample());
            fast.pending = Some(frame);
            assert_eq!(fast.poll(|_| Ok(true)).unwrap(), Some(frame - 1));
            assert_eq!(fast.current, Some(frame));
        }
        assert_eq!(slow.poll(|_| Ok(true)).unwrap(), Some(0));
        assert!(slow.can_sample());
        slow.pending = Some(121);
        assert_eq!(slow.poll(|_| Ok(true)).unwrap(), Some(1));
        assert_eq!(slow.current, Some(121));
    }
}
