//! Transport actions don't need a window or wall clock. Only tick receives real time.
use super::{PHASES, story};
use serde_json::{Value, json};
use std::{io, time::Duration};

const END: f64 = 24_000.;

// Keep the frame offset exact across steps at the same refresh rate.
// Adding rounded frame durations can leave a cut one ULP out of reach.
struct Steps {
    origin_ms: f64,
    hz: u16,
    frames: i32,
}

pub(super) struct Clock {
    pub ms: f64,
    pub playing: bool,
    reverse: bool,
    speed: f64,
    looping: bool,
    until: Option<f64>,
    steps: Option<Steps>,
}
impl Default for Clock {
    fn default() -> Self {
        Self {
            ms: 10_000.,
            playing: false,
            reverse: false,
            speed: 1.,
            looping: true,
            until: None,
            steps: None,
        }
    }
}
impl Clock {
    pub fn index(&self) -> usize {
        story::phase(self.ms)
    }
    pub fn status(&self) -> Value {
        json!({"ms":self.ms,"playing":self.playing,"phase":PHASES[self.index()],
               "speed":self.speed,"loop":self.looping,"reverse":self.reverse})
    }
    pub const fn seek(&mut self, ms: f64) {
        self.ms = ms;
        self.steps = None;
        self.playing = false;
        self.until = None;
    }
    pub fn tick(&mut self, elapsed: Duration) {
        if !self.playing {
            return;
        }
        self.steps = None;
        let rate = if self.reverse {
            -self.speed
        } else {
            self.speed
        };
        let at = elapsed.as_secs_f64().mul_add(rate * 1000., self.ms);
        if let Some(limit) = self.until
            && at >= limit
        {
            self.seek(limit);
        } else if self.looping && self.until.is_none() {
            self.ms = at.rem_euclid(END);
        } else if at <= 0. || at >= END {
            self.seek(at.clamp(0., END));
        } else {
            self.ms = at;
        }
    }
    pub fn apply(&mut self, cmd: &Value, hz: u16) -> io::Result<()> {
        let invalid = || io::Error::other("invalid transport command, cue or time");
        match cmd["op"].as_str().ok_or_else(invalid)? {
            "play" | "reverse" => {
                self.reverse = cmd["op"] == "reverse";
                self.playing = true;
                self.until = None;
            }
            "pause" => self.seek(self.ms),
            "cue" => {
                let phase = cmd["phase"].as_str().ok_or_else(invalid)?;
                let i = PHASES
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(phase))
                    .ok_or_else(invalid)?;
                self.seek(story::START[i]);
            }
            "audition" => {
                let i = self.index();
                self.seek(story::START[i]);
                self.until = Some(story::START.get(i + 1).copied().unwrap_or(END));
                self.reverse = false;
                self.playing = true;
            }
            "step" => {
                let frames: i32 = serde_json::from_value(cmd["frames"].clone())?;
                if hz == 0 {
                    return Err(invalid());
                }
                let mut steps = self.steps.take().filter(|s| s.hz == hz).unwrap_or(Steps {
                    origin_ms: self.ms,
                    hz,
                    frames: 0,
                });
                // Even at u16::MAX Hz, an overflowing step is far past either end.
                steps.frames = steps.frames.saturating_add(frames);
                let ms = steps.origin_ms + f64::from(steps.frames) * 1000. / f64::from(hz);
                self.seek(ms.clamp(0., END));
                if ms > 0. && ms < END {
                    self.steps = Some(steps);
                }
            }
            "seek" => self.seek(
                cmd["ms"]
                    .as_f64()
                    .filter(|x| (0.0..=END).contains(x))
                    .ok_or_else(invalid)?,
            ),
            "loop" => self.looping = cmd["value"].as_bool().ok_or_else(invalid)?,
            "speed" => {
                self.speed = cmd["value"]
                    .as_f64()
                    .filter(|x| *x > 0. && (*x * 1000.).is_finite())
                    .ok_or_else(invalid)?;
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MANIFEST, Manifest, scene};
    use super::*;

    fn arrivals(start: f64, hz: u16, frames: i32, end: f64) -> io::Result<[Clock; 3]> {
        let mut direct = Clock::default();
        direct.seek(end);
        let mut batch = Clock::default();
        batch.seek(start);
        batch.apply(&json!({"op":"step","frames":frames}), hz)?;
        let mut repeated = Clock::default();
        repeated.seek(start);
        for _ in 0..frames.unsigned_abs() {
            repeated.apply(&json!({"op":"step","frames":frames.signum()}), hz)?;
        }
        Ok([direct, batch, repeated])
    }

    #[test]
    fn stepping_to_cut_selects_greeter_for_edits_and_rendering() -> io::Result<()> {
        let phases = json!([
            {"type":"hold"},
            {"type":"solid","a":"#ff0000"},
            {"type":"solid","a":"#0000ff","effect":"cut"}
        ]);
        for clock in arrivals(4975., 120, 3, 5000.)? {
            assert_eq!(clock.status()["phase"], "greeter");
            assert!(scene::contributing(&phases, clock.ms, 800)?.eq([2]));
            assert_eq!(clock.ms.to_bits(), 5000_f64.to_bits());
        }
        Ok(())
    }

    #[test]
    fn stepping_to_integer_completion_applies_target() -> io::Result<()> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST)?;
        manifest.controls.clear();
        manifest.controls.insert(
            "count".into(),
            serde_json::from_value(json!({
                "type":"integer","binding":"uniform.uCount","default":1,"animatable":true
            }))?,
        );
        let edits = serde_json::from_value(json!({"base":{},"phases":{"boot":{
            "count":{"value":2,"duration_ms":1000,"delay_ms":0,"easing":"linear"}
        }}}))?;
        assert_eq!(story::sample(&manifest, &edits, 999.999)?["count"], 1);
        let clocks = arrivals(0., 60, 60, 1000.)?;
        for clock in &clocks {
            assert_eq!(story::sample(&manifest, &edits, clock.ms)?["count"], 2);
        }
        for clock in clocks {
            assert_eq!(clock.ms.to_bits(), 1000_f64.to_bits());
        }
        Ok(())
    }

    #[test]
    fn steps_rebase_after_rate_changes_clamping_and_playback() -> io::Result<()> {
        let mut clock = Clock::default();
        let forward = json!({"op":"step","frames":1});
        clock.seek(4975.25);
        clock.apply(&forward, 120)?;
        clock.apply(&forward, 60)?;
        assert_eq!(clock.ms.to_bits(), 5000.25_f64.to_bits());
        clock.apply(&json!({"op":"step","frames":i32::MAX}), 60)?;
        assert_eq!(clock.ms.to_bits(), END.to_bits());
        clock.apply(&json!({"op":"step","frames":-3}), 60)?;
        assert_eq!(clock.ms.to_bits(), 23950_f64.to_bits());
        clock.apply(&json!({"op":"play"}), 60)?;
        clock.tick(Duration::from_millis(10));
        clock.apply(&json!({"op":"step","frames":-3}), 60)?;
        assert_eq!(clock.ms.to_bits(), 23910_f64.to_bits());
        Ok(())
    }

    #[test]
    fn parity_and_boundaries() -> io::Result<()> {
        let mut c = Clock::default();
        c.apply(&json!({"op":"cue","phase":"shutdown"}), 120)?;
        c.apply(&json!({"op":"reverse"}), 120)?;
        c.tick(Duration::from_millis(3501));
        assert_eq!(c.index(), 4);
        c.apply(&json!({"op":"step","frames":1}), 100)?;
        assert_eq!(c.index(), 5);
        assert!(!c.playing);
        c.apply(&json!({"op":"seek","ms":0}), 120)?;
        c.apply(&json!({"op":"reverse"}), 120)?;
        c.tick(Duration::from_millis(200));
        assert!((c.ms - 23_800.).abs() < 0.001);
        c.apply(&json!({"op":"audition"}), 120)?;
        c.tick(Duration::from_secs(6));
        assert!(!c.playing);
        assert_eq!(c.index(), 6);
        Ok(())
    }
    #[test]
    fn reject_bad_seeks() {
        for bad in [json!(-1), json!(24001), json!("hello"), Value::Null] {
            assert!(
                Clock::default()
                    .apply(&json!({"op":"seek","ms":bad}), 120)
                    .is_err()
            );
        }
    }
}
