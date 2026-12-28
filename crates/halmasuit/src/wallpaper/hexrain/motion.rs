//! Absolute position along Black → Boot → Locked → Desktop. The shader
//! turns a slab by half a revolution per unit. A new target begins at the
//! current angle, including when login overtakes the first greeter frame.
use super::super::Phase;
use std::time::Duration;

pub(super) struct Motion {
    start: Duration,
    from: f32,
    target: Phase,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            start: Duration::ZERO,
            from: 0.,
            target: Phase::Boot,
        }
    }
}

impl Motion {
    pub(super) fn retarget(&mut self, at: Duration, target: Phase) {
        if self.target == target || self.target == Phase::Shutdown {
            return;
        }
        self.from = self.position(at);
        self.start = at;
        self.target = target;
    }

    pub(super) fn position(&self, at: Duration) -> f32 {
        let (to, seconds): (f32, f32) = match self.target {
            Phase::Boot => (1., 1.05),
            Phase::Locked => (2., 0.82),
            Phase::Desktop => (3., 0.86),
            Phase::Shutdown => (0., 0.46),
        };
        let delta = to - self.from;
        let duration = (delta.abs() * seconds).min(1.38);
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
    fn early_login_and_mid_flip_relock_are_continuous() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        assert_eq!(m.position(ms(0)), 0.);
        assert_eq!(m.position(ms(1100)), 1.);
        for (at, target) in [
            (140, Phase::Locked),
            (530, Phase::Desktop),
            (1600, Phase::Locked),
        ] {
            let before = m.position(ms(at));
            m.retarget(ms(at), target);
            assert_eq!(m.position(ms(at)), before);
        }
        assert_eq!(m.position(ms(3000)), 2.);
        m.retarget(ms(3100), Phase::Desktop);
        let next = m.position(ms(3500));
        m.retarget(ms(3250), Phase::Desktop);
        assert_eq!(m.position(ms(3500)), next);
        assert_eq!(m.position(ms(4000)), 3.);
    }

    #[test]
    fn shutdown_runs_back_through_wall_and_boot_and_stays_black() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        m.retarget(ms(0), Phase::Desktop);
        m.retarget(ms(2000), Phase::Shutdown);
        m.retarget(ms(2100), Phase::Locked);
        for (at, expected) in [(2000, 3.), (2460, 2.), (2920, 1.), (3380, 0.), (5000, 0.)] {
            assert!((m.position(ms(at)) - expected).abs() < 0.0001);
        }
    }
}
