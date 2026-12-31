//! Absolute position along Black → Boot → Locked → Desktop. The shader
//! turns a slab by half a revolution per unit. A new target begins at the
//! current angle, including when login overtakes the first greeter frame.
use super::super::{
    Phase,
    config::UniformBinding,
    track::{Target, Track},
};
use std::collections::HashMap;
use std::io;
use std::time::Duration;

pub(super) struct Motion {
    track: Track,
    targets: HashMap<String, Target>,
    target: Phase,
    closing: Option<Duration>,
    timeout: Option<Duration>,
    last_activity: Duration,
}

impl Default for Motion {
    fn default() -> Self {
        let mut track = Track::new(0.);
        track.retarget(Duration::ZERO, 1., Duration::ZERO, Duration::from_secs(3));
        Self {
            track,
            targets: HashMap::new(),
            target: Phase::Boot,
            closing: None,
            timeout: None,
            last_activity: Duration::ZERO,
        }
    }
}

impl Motion {
    pub(super) fn for_display(timeout: Option<Duration>) -> Self {
        // The first scanout may lack a firmware overlay. Start with
        // some blue tiles visible, even with a custom fullscreen cue.
        let mut motion = Self {
            track: Track::new(0.5),
            timeout,
            ..Self::default()
        };
        motion.turn_to(Duration::ZERO, Phase::Boot);
        motion
    }

    pub(super) fn configure(
        &mut self,
        mut bindings: HashMap<String, UniformBinding>,
    ) -> io::Result<()> {
        if bindings.is_empty() {
            return Ok(());
        }
        let Some(UniformBinding::EventTrack { initial, targets }) = bindings.remove("stage") else {
            return Err(io::Error::other(
                "Hexrain expects an event_track named stage",
            ));
        };
        let initial = initial.unwrap_or_else(|| self.position(Duration::ZERO));
        if !bindings.is_empty()
            || !(0.0..=3.0).contains(&initial)
            || targets.values().any(|t| !(0.0..=3.0).contains(&t.value))
        {
            return Err(io::Error::other(
                "Hexrain supports only stage values from 0 to 3",
            ));
        }
        self.track = Track::new(initial);
        self.turn_to(Duration::ZERO, Phase::Boot);
        self.targets = targets;
        Ok(())
    }

    pub(super) fn cue(&mut self, at: Duration, name: &str) -> bool {
        if self.target == Phase::Shutdown {
            return false;
        }
        let phase = Phase::for_event(name);
        if let Some(target) = self.targets.get(name) {
            self.track.schedule(at, *target);
            if let Some(phase) = phase {
                self.target = phase;
            }
            self.activity(at);
            return true;
        }
        phase.is_some_and(|phase| self.retarget(at, phase))
    }

    pub(super) const fn activity(&mut self, at: Duration) {
        self.last_activity = at;
    }

    fn pause_at(&self) -> Option<Duration> {
        if self.target != Phase::Greeter {
            return None;
        }
        let deadline = self.last_activity.checked_add(self.timeout?)?;
        Some(deadline.max(self.track.end()))
    }

    pub(super) fn idle(&self, at: Duration) -> bool {
        self.pause_at().is_some_and(|deadline| at >= deadline)
    }

    pub(super) fn retarget(&mut self, at: Duration, target: Phase) -> bool {
        if self.target == target || self.target == Phase::Shutdown {
            return false;
        }
        self.turn_to(at, target);
        self.target = target;
        self.activity(at);
        true
    }

    fn turn_to(&mut self, at: Duration, target: Phase) {
        let to: f32 = match target {
            Phase::Boot => 1.,
            Phase::Greeter | Phase::Locked => 2.,
            Phase::Desktop => 3.,
            Phase::Shutdown => {
                // Freeze the palette and any interrupted turn. The cell pass
                // closes each tile directly from its current orientation.
                self.track
                    .retarget(at, self.position(at), Duration::ZERO, Duration::ZERO);
                self.closing = Some(at);
                return;
            }
        };
        // Keep the same turn speed even if login overtakes the greeter.
        let duration = Duration::from_secs_f32((to - self.position(at)).abs() * 3.0);
        self.track.retarget(at, to, Duration::ZERO, duration);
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
        let settled = self.track.end();
        let Some(elapsed) = at.checked_sub(settled) else {
            return (at, None);
        };
        let second = settled + Duration::from_secs(elapsed.as_secs());
        let frame = u64::from(elapsed.subsec_nanos()) * HZ / NS;
        // Round up so waking exactly at the deadline selects the next frame.
        let boundary = |n: u64| second + Duration::from_nanos((n * NS).div_ceil(HZ));
        (boundary(frame), Some(boundary(frame + 1)))
    }

    pub(super) fn closure(&self, at: Duration) -> f32 {
        self.closing.map_or(0., |start| {
            (at.saturating_sub(start).as_secs_f32() / super::CLOSE_DURATION.as_secs_f32()).min(1.)
        })
    }

    pub(super) fn position(&self, at: Duration) -> f32 {
        if self.closure(at) >= 1. {
            0.
        } else {
            self.track.sample(at)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Motion, Phase};

    #[test]
    fn live_boot_is_already_visible_without_a_firmware_overlay() {
        for idle in [None, Some(Duration::from_secs(20))] {
            let mut motion = Motion::for_display(idle);
            let start = motion.position(Duration::ZERO);
            assert!((0.5..1.).contains(&start), "first live stage was {start}");
            let early = Duration::from_millis(100);
            let before = motion.position(early);
            assert!(before > start);
            motion.retarget(early, Phase::Greeter);
            assert_eq!(motion.position(early), before);
            motion.retarget(Duration::from_secs(6), Phase::Shutdown);
            assert_eq!(motion.position(Duration::from_secs(10)), 0.);
        }
    }

    #[test]
    fn fullscreen_customization_preserves_visible_boot() {
        let mut motion = Motion::for_display(None);
        motion
            .configure(
                serde_json::from_str(
                    r#"{
            "stage": { "kind": "event_track", "targets": {
                "halmasuit.fullscreen.entered": { "value": 2 }
            }}
        }"#,
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(motion.position(Duration::ZERO), 0.5);
        assert_eq!(motion.position(Duration::from_millis(1500)), 1.);
    }

    #[test]
    fn configurable_fullscreen_track_reverses_and_lock_supersedes_it() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        let config = serde_json::from_str(
            r#"{
            "stage": { "kind": "event_track", "targets": {
                "halmasuit.fullscreen.entered": { "value": 2, "duration_ms": 500, "delay_ms": 100 },
                "halmasuit.fullscreen.left": { "value": 3, "duration_ms": 1000 }
            }}
        }"#,
        )
        .unwrap();
        m.configure(config).unwrap();
        m.retarget(ms(0), Phase::Desktop);
        assert!(m.cue(ms(10000), "halmasuit.fullscreen.entered"));
        assert_eq!(m.position(ms(10100)), 3.);
        assert_eq!(m.position(ms(10350)), 2.5);
        assert!(m.cue(ms(10350), "halmasuit.fullscreen.left"));
        assert_eq!(m.position(ms(10850)), 2.75);
        assert!(m.cue(ms(10850), "halmasuit.visual.locked"));
        assert_eq!(m.position(ms(15000)), 2.);
        assert!(m.cue(ms(15000), "halmasuit.visual.shutdown"));
        assert!(!m.cue(ms(15001), "halmasuit.fullscreen.left"));
        assert_eq!(m.position(ms(19000)), 0.);
    }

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
    fn shutdown_preserves_an_interrupted_turn_and_rejects_late_cues() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        m.retarget(ms(3000), Phase::Desktop);
        let start = m.position(ms(7150));
        m.retarget(ms(7150), Phase::Shutdown);
        assert_eq!(m.closure(ms(7150)), 0.);
        assert_eq!(m.position(ms(8050)), start);
        assert_eq!(m.closure(ms(8050)), 0.5);
        assert!(!m.retarget(ms(8100), Phase::Greeter));
        assert_eq!(m.closure(ms(8950)), 1.);
        assert_eq!(m.position(ms(8950)), 0.);
    }

    #[test]
    fn shutdown_holds_the_source_palette_then_stays_black() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        m.retarget(ms(0), Phase::Desktop);
        assert_eq!(m.position(ms(4500)), 1.5);
        m.retarget(ms(9500), Phase::Shutdown);
        m.retarget(ms(9600), Phase::Locked);
        for (at, expected) in [
            (9500, 3.),
            (10400, 3.),
            (11299, 3.),
            (11300, 0.),
            (14000, 0.),
            (15000, 0.),
        ] {
            assert!((m.position(ms(at)) - expected).abs() < 0.0001);
        }
    }
}
