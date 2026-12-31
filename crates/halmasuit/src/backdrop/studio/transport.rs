//! Transport actions don't need a window or wall clock. Only tick receives real time.
use super::{PHASES, story};
use serde_json::{Value, json};
use std::{io, time::Duration};

const END: f64 = 24_000.;

pub(super) struct Clock {
    pub ms: f64,
    pub playing: bool,
    reverse: bool,
    speed: f64,
    looping: bool,
    until: Option<f64>,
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
        self.playing = false;
        self.until = None;
    }
    pub fn tick(&mut self, elapsed: Duration) {
        if !self.playing {
            return;
        }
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
                self.ms = story::START[i];
                self.until = Some(story::START.get(i + 1).copied().unwrap_or(END));
                self.reverse = false;
                self.playing = true;
            }
            "step" => {
                let frames: i32 = serde_json::from_value(cmd["frames"].clone())?;
                self.seek(
                    f64::from(frames)
                        .mul_add(1000. / f64::from(hz), self.ms)
                        .clamp(0., END),
                );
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
    use super::*;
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
