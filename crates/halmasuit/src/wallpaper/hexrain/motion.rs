//! Absolute position along Black → Boot → Locked → Desktop. The shader
//! turns a slab by half a revolution per unit. A new target begins at the
//! current angle, including when login overtakes the first greeter frame.
use super::super::Phase;
use std::time::Duration;

pub(super) struct Motion {
    start: Duration,
    from: f32,
    target: Phase,
    timeout: Option<Duration>,
    last_activity: Duration,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            start: Duration::ZERO,
            from: 0.,
            target: Phase::Boot,
            timeout: None,
            last_activity: Duration::ZERO,
        }
    }
}

impl Motion {
    pub(super) fn with_timeout(timeout: Option<Duration>) -> Self {
        Self {
            timeout,
            ..Self::default()
        }
    }

    pub(super) const fn activity(&mut self, at: Duration) {
        self.last_activity = at;
    }

    fn pause_at(&self) -> Option<Duration> {
        if self.target != Phase::Greeter {
            return None;
        }
        let deadline = self.last_activity.checked_add(self.timeout?)?;
        Some(deadline.max(self.start + Duration::from_secs_f32(self.turn().1)))
    }

    pub(super) fn idle(&self, at: Duration) -> bool {
        self.pause_at().is_some_and(|deadline| at >= deadline)
    }

    pub(super) fn retarget(&mut self, at: Duration, target: Phase) -> bool {
        if self.target == target || self.target == Phase::Shutdown {
            return false;
        }
        self.from = self.position(at);
        self.start = at;
        self.target = target;
        self.activity(at);
        true
    }

    fn turn(&self) -> (f32, f32) {
        let to: f32 = match self.target {
            Phase::Boot => 1.,
            Phase::Greeter | Phase::Locked => 2.,
            Phase::Desktop => 3.,
            Phase::Shutdown => 0.,
        };
        // Keep the same turn speed even if login overtakes the greeter.
        // Power-off gets a shorter window and never waits for animation.
        let seconds_per_turn = if self.target == Phase::Shutdown {
            1.5
        } else {
            3.0
        };
        let delta = to - self.from;
        (to, delta.abs() * seconds_per_turn)
    }

    /// Sample the shared timeline at display rate through the last turn.
    /// Once settled, all heads use the same 30 Hz boundaries, including
    /// after missing any number of samples while covered or awaiting a flip.
    pub(super) fn sample(&self, at: Duration) -> (Duration, Option<Duration>) {
        const HZ: u64 = 30;
        const NS: u64 = 1_000_000_000;
        if self.target != Phase::Desktop {
            return (
                self.pause_at().map_or(at, |deadline| at.min(deadline)),
                None,
            );
        }
        let settled = self.start + Duration::from_secs_f32(self.turn().1);
        let Some(elapsed) = at.checked_sub(settled) else {
            return (at, None);
        };
        let second = settled + Duration::from_secs(elapsed.as_secs());
        let frame = u64::from(elapsed.subsec_nanos()) * HZ / NS;
        // Round up so waking exactly at the deadline selects the next frame.
        let boundary = |n: u64| second + Duration::from_nanos((n * NS).div_ceil(HZ));
        (boundary(frame), Some(boundary(frame + 1)))
    }

    pub(super) fn position(&self, at: Duration) -> f32 {
        let (to, duration) = self.turn();
        let delta = to - self.from;
        let elapsed = at.saturating_sub(self.start).as_secs_f32();
        if elapsed >= duration {
            to
        } else {
            delta.mul_add(elapsed / duration, self.from)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Motion, Phase};

    #[test]
    fn only_settled_desktop_shares_thirty_samples_per_second() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        assert_eq!(m.sample(ms(4000)), (ms(4000), None));
        m.retarget(ms(4000), Phase::Locked);
        assert_eq!(m.sample(ms(8000)), (ms(8000), None));
        assert!(m.retarget(ms(8000), Phase::Desktop));
        assert_eq!(m.sample(ms(10999)), (ms(10999), None));
        assert!(!m.retarget(ms(11000), Phase::Desktop));

        let mut at = ms(11000);
        for _ in 0..30 {
            let (sample, next) = m.sample(at);
            let next = next.unwrap();
            assert_eq!(sample, at);
            // A second head, late flip or client commit uses the same sample.
            assert_eq!(
                m.sample(next.checked_sub(Duration::from_nanos(1)).unwrap()),
                (sample, Some(next))
            );
            at = next;
        }
        assert_eq!(at, ms(12000));
        // Skip missed frames after a long cover without pausing the clock.
        assert_eq!(m.sample(ms(601_023)).0, ms(601_000));
        m.retarget(ms(601_023), Phase::Locked);
        assert_eq!(m.sample(ms(601_024)), (ms(601_024), None));
        m.retarget(ms(601_025), Phase::Shutdown);
        assert_eq!(m.sample(ms(601_026)), (ms(601_026), None));
    }

    #[test]
    fn idle_is_opt_in_and_only_pauses_a_finished_lock_turn() {
        let s = Duration::from_secs;
        let mut m = Motion::default();
        m.retarget(s(3), Phase::Greeter);
        assert!(!m.idle(s(600)));
        let mut m = Motion {
            timeout: Some(s(30)),
            ..Motion::default()
        };
        assert!(!m.idle(s(60)));
        m.retarget(s(1), Phase::Locked);
        assert!(!m.idle(s(59)));
        m.retarget(s(60), Phase::Greeter);
        assert!(!m.idle(s(89)));
        assert!(m.idle(s(90)));
        assert_eq!(m.sample(s(600)), (s(90), None));
        m.activity(s(90));
        assert!(!m.idle(s(91)));
        assert!(m.idle(s(120)));
        assert!(m.retarget(s(120), Phase::Desktop));
        assert!(!m.idle(s(130)));
        assert_eq!(m.position(s(123)), 3.);
        m.retarget(s(130), Phase::Greeter);
        assert!(m.idle(s(160)));
        m.retarget(s(160), Phase::Shutdown);
        assert!(!m.idle(s(160)));
        assert_eq!(m.position(s(163)), 0.);
    }

    #[test]
    fn early_login_and_mid_flip_relock_are_continuous() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        assert_eq!(m.position(ms(0)), 0.);
        assert_eq!(m.position(ms(1500)), 0.5);
        assert_eq!(m.position(ms(3000)), 1.);
        for (at, target) in [
            (140, Phase::Locked),
            (530, Phase::Desktop),
            (7600, Phase::Locked),
        ] {
            let before = m.position(ms(at));
            m.retarget(ms(at), target);
            assert_eq!(m.position(ms(at)), before);
        }
        assert_eq!(m.position(ms(10800)), 2.);
        m.retarget(ms(11000), Phase::Desktop);
        assert_eq!(m.position(ms(12500)), 2.5);
        m.retarget(ms(11300), Phase::Desktop);
        assert_eq!(m.position(ms(12500)), 2.5);
        assert_eq!(m.position(ms(14000)), 3.);
    }

    #[test]
    fn shutdown_runs_back_through_wall_and_boot_and_stays_black() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        m.retarget(ms(0), Phase::Desktop);
        assert_eq!(m.position(ms(4500)), 1.5);
        m.retarget(ms(9500), Phase::Shutdown);
        m.retarget(ms(9600), Phase::Locked);
        for (at, expected) in [
            (9500, 3.),
            (11000, 2.),
            (12500, 1.),
            (14000, 0.),
            (15000, 0.),
        ] {
            assert!((m.position(ms(at)) - expected).abs() < 0.0001);
        }
    }
}
