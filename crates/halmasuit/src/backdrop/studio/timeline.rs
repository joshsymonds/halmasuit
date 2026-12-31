//! Sample one incoming transition independently of playback order.
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io;
use std::time::Duration;

use super::{Edits, Manifest, PHASES, Target};
use serde_json::{Value, json};

// Same cue clock as the 24 s Studio storyboard.
const START_MS: [u32; 7] = [0, 3000, 5000, 8000, 13000, 16000, 19500];

pub(super) struct Clip {
    pub phase: &'static str,
    start_ms: u32,
    duration_ms: f64,
    turn_ms: f64,
    from: Value,
    pub to: Value,
    ramps: BTreeMap<String, Target>,
}

fn fraction(elapsed: f64, delay: u32, duration: f64) -> f64 {
    let t = elapsed - f64::from(delay);
    if t < 0. {
        0.
    } else if t >= duration {
        1.
    } else {
        t / duration
    }
}

fn blend(a: &Value, b: &Value, t: f64) -> io::Result<Value> {
    if t <= 0. {
        return Ok(a.clone());
    }
    if t >= 1. {
        return Ok(b.clone());
    }
    let lerp = |a: f64, b: f64| (b - a).mul_add(t, a);
    if let (Some(a), Some(b)) = (a.as_f64(), b.as_f64()) {
        // Hexrain weights the last light by the fractional count.
        return Ok(json!(lerp(a, b)));
    }
    let mut color = String::from("#");
    for i in [1, 3, 5] {
        let channel = |v: &Value| {
            v.as_str()
                .and_then(|s| s.get(i..i + 2))
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .map(f64::from)
                .ok_or_else(|| io::Error::other("invalid color"))
        };
        let value = lerp(channel(a)?, channel(b)?).round();
        let byte = value.to_string().parse::<u8>().map_err(io::Error::other)?;
        write!(color, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(json!(color))
}

impl Clip {
    pub fn new(manifest: &Manifest, edits: &Edits, name: &str) -> io::Result<Self> {
        let index = PHASES
            .iter()
            .position(|p| *p == name)
            .ok_or_else(|| io::Error::other(format!("unknown phase {name}")))?;
        let phase = PHASES[index];
        let from = manifest.resolve(edits, index.checked_sub(1).map(|i| PHASES[i]));
        let to = manifest.resolve(edits, Some(phase));
        let ramps = edits.phases.get(phase).cloned().unwrap_or_default();

        let default_ms = if ramps.contains_key("stage") {
            0.
        } else {
            super::story::turn_ms(stage(&from)?, stage(&to)?, phase == "shutdown")?
        };
        let duration_ms = ramps
            .values()
            .map(|r| f64::from(r.duration_ms + r.delay_ms))
            .fold(default_ms, f64::max);
        Ok(Self {
            phase,
            start_ms: START_MS[index],
            duration_ms,
            turn_ms: default_ms,
            from,
            to,
            ramps,
        })
    }

    pub fn point(
        &self,
        progress: f64,
        override_ms: Option<u32>,
        advance: f64,
    ) -> io::Result<(Value, Duration)> {
        let elapsed = self.duration_ms * progress;
        let mut values = self.to.clone();
        let closing = self.phase == "shutdown" && !self.ramps.contains_key("stage");
        if closing {
            let progress = fraction(elapsed, 0, self.turn_ms);
            values["shutdown_progress"] = json!(progress);
            if progress < 1. {
                values["stage"] = json!(stage(&self.from)?);
            }
        }
        if progress < 1. {
            if !closing && !self.ramps.contains_key("stage") {
                values["stage"] = blend(
                    &self.from["stage"],
                    &self.to["stage"],
                    fraction(elapsed, 0, self.turn_ms),
                )?;
            }
            for (key, target) in &self.ramps {
                let mut t = fraction(elapsed, target.delay_ms, f64::from(target.duration_ms));
                if target.easing == "smoothstep" {
                    t = t * t * 2.0_f64.mul_add(-t, 3.);
                }
                values[key] = blend(&self.from[key], &target.value, t)?;
            }
        }
        let ms =
            override_ms.map_or_else(|| f64::from(self.start_ms) + elapsed + advance, f64::from);
        Ok((values, Duration::from_secs_f64(ms / 1000.)))
    }
}

fn stage(values: &Value) -> io::Result<f64> {
    values["stage"]
        .as_f64()
        .ok_or_else(|| io::Error::other("invalid stage"))
}
