//! A clock-driven scalar with at most one scheduled retarget. No timers,
//! callbacks or per-frame work for a head whose wallpaper is hidden.
use std::time::Duration;

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub value: f32,
    #[serde(default)]
    pub delay_ms: u32,
    #[serde(default)]
    pub duration_ms: u32,
}

#[derive(Clone, Copy, Debug)]
struct Ramp {
    start: Duration,
    duration: Duration,
    from: f32,
    to: f32,
}

impl Ramp {
    fn sample(self, now: Duration) -> f32 {
        let elapsed = now.saturating_sub(self.start);
        if elapsed >= self.duration {
            self.to
        } else {
            let fraction = elapsed.as_secs_f32() / self.duration.as_secs_f32();
            (self.to - self.from).mul_add(fraction, self.from)
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Track {
    active: Ramp,
    pending: Option<Ramp>,
}

impl Track {
    pub const fn new(value: f32) -> Self {
        Self {
            active: Ramp {
                start: Duration::ZERO,
                duration: Duration::ZERO,
                from: value,
                to: value,
            },
            pending: None,
        }
    }

    fn current(&self, now: Duration) -> Ramp {
        self.pending
            .filter(|r| r.start <= now)
            .unwrap_or(self.active)
    }

    pub fn sample(&self, now: Duration) -> f32 {
        self.current(now).sample(now)
    }

    pub fn end(&self) -> Duration {
        let last = self.pending.unwrap_or(self.active);
        last.start.saturating_add(last.duration)
    }

    pub fn schedule(&mut self, now: Duration, target: Target) {
        self.retarget(
            now,
            target.value,
            Duration::from_millis(target.delay_ms.into()),
            Duration::from_millis(target.duration_ms.into()),
        );
    }

    pub fn retarget(&mut self, now: Duration, to: f32, delay: Duration, duration: Duration) {
        // The current ramp keeps moving during the delay. A newer cue
        // cancels any earlier target whose delay has not expired.
        self.active = self.current(now);
        let start = now.saturating_add(delay);
        self.pending = Some(Ramp {
            start,
            duration,
            from: self.active.sample(start),
            to,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn delayed_reverse_continues_then_turns_from_the_in_flight_value() {
        let mut t = Track::new(0.);
        t.retarget(ms(0), 1., ms(0), ms(1000));
        t.retarget(ms(100), 0., ms(400), ms(500));
        for (at, expected) in [(250, 0.25), (500, 0.5), (750, 0.25), (5000, 0.)] {
            assert!((t.sample(ms(at)) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn latest_target_replaces_stale_delays_even_when_covered() {
        let mut t = Track::new(0.);
        t.retarget(ms(0), 1., ms(800), ms(100));
        t.retarget(ms(500), 2., ms(500), ms(0));
        assert!(t.sample(ms(999)).abs() < 1e-6);
        assert!((t.sample(ms(1000)) - 2.).abs() < 1e-6);
        assert!((t.sample(ms(5000)) - 2.).abs() < 1e-6);
    }
}
