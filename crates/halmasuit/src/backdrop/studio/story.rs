//! Random-access replay of the Studio storyboard. Isolated benchmarks use timeline.
pub(super) mod history;
use history::{History, Replay};
#[cfg(test)]
mod journeys;
mod spans;
pub(super) use spans::transitions;
use std::fmt::Write;
use std::io;
use std::time::Duration;

use serde_json::{Value, json};

use super::{Control, Edits, Manifest, PHASES};

pub const DEFAULT: Schedule = Schedule([0, 3000, 5000, 8000, 13000, 16000, 19500, 24000]);
pub const MIN_MS: u16 = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Schedule(pub [u16; 8]);

impl Schedule {
    // Draft validation checks any explicit overrides before playback.
    pub fn read(phases: &Value) -> Self {
        let mut schedule = DEFAULT;
        for i in 0..PHASES.len() {
            if let Some(ms) = phases[i]["start_ms"]
                .as_u64()
                .and_then(|t| u16::try_from(t).ok())
            {
                schedule.0[i] = ms;
            }
        }
        schedule
    }

    pub fn start(self, i: usize) -> f64 {
        f64::from(self.0[i])
    }
    #[cfg(test)]
    pub fn phase(self, ms: f64) -> usize {
        self.0[..PHASES.len()]
            .partition_point(|&start| f64::from(start) <= ms)
            .saturating_sub(1)
    }
}

fn renderer_value(value: f64) -> io::Result<f32> {
    let value: f32 = serde_json::from_value(json!(value))?;
    if !value.is_finite() {
        return Err(io::Error::other("storyboard value outside renderer range"));
    }
    Ok(value)
}

// Match hexrain::Motion::turn_to, including rounding to a Duration.
pub(super) fn turn_ms(from: f64, to: f64, shutdown: bool) -> io::Result<f64> {
    if shutdown {
        return Ok(crate::wallpaper::hexrain::CLOSE_DURATION.as_secs_f64() * 1000.);
    }
    let distance = (renderer_value(to)? - renderer_value(from)?).abs();
    let seconds = distance * 3.;
    Ok(Duration::from_secs_f32(seconds).as_secs_f64() * 1000.)
}

pub(super) fn incoming_ms(draft: &Value, h: &History) -> io::Result<f64> {
    let manifest: Manifest = serde_json::from_str(super::MANIFEST)?;
    let edits: Edits = serde_json::from_value(draft["controls"]["hexrain"].clone())?;
    let at = h.events().last().expect("Boot").ms;
    let track = Track::replay(
        "stage",
        manifest.control("stage")?,
        &edits,
        h.replay(at)?,
        number,
    )?;
    Ok(track
        .ramps
        .last()
        .map_or(0., |r| (r.start + r.duration - at).max(0.)))
}

struct Ramp {
    start: f64,
    duration: f64,
    from: f64,
    to: f64,
    interpolation: Interpolation,
}

enum Interpolation {
    Close,
    Linear,
    Smooth,
    Renderer { from: f32, to: f32 },
}

impl Ramp {
    fn at(&self, ms: f64) -> f64 {
        if ms >= self.start + self.duration {
            return self.to;
        }
        let elapsed = ms - self.start;
        let t = elapsed / self.duration;
        let weight = match self.interpolation {
            Interpolation::Close => return self.from,
            Interpolation::Smooth => t * t * 2.0_f64.mul_add(-t, 3.),
            Interpolation::Linear => t,
            Interpolation::Renderer { from, to } => {
                // Match wallpaper::track::Ramp before passing the in-flight
                // value to the next cue. Rounding only at upload can flip step().
                let seconds = |ms| Duration::from_secs_f64(ms / 1000.).as_secs_f32();
                let fraction = seconds(elapsed) / seconds(self.duration);
                return f64::from(crate::wallpaper::interpolate_uniform(from, to, fraction));
            }
        };
        (self.to - self.from).mul_add(weight, self.from)
    }
}

struct Track {
    base: f64,
    ramps: Vec<Ramp>,
}

impl Track {
    fn at(&self, ms: f64) -> f64 {
        // Replay discards starts past the next cue, so starts are ordered.
        // Include all ties so the last retarget at this instant wins.
        let end = self.ramps.partition_point(|r| r.start <= ms);
        self.ramps[..end].last().map_or(self.base, |r| r.at(ms))
    }

    fn replay(
        key: &str,
        control: &Control,
        edits: &Edits,
        replay: Replay<'_>,
        read: impl Fn(&Value) -> io::Result<f64>,
    ) -> io::Result<Self> {
        let base = read(edits.base.get(key).unwrap_or(&control.default))?;
        let mut track = Self {
            base,
            ramps: Vec::new(),
        };
        let mut cues = replay
            .events
            .iter()
            .filter_map(|event| Some((event.ms, event.cue(edits, key)?)))
            .peekable();
        while let Some((at, cue)) = cues.next() {
            let target = edits.phases.get(cue).and_then(|map| map.get(key));
            let start = at + target.map_or(0., |t| f64::from(t.delay_ms));
            // Hexrain starts turning toward stage 1 before it receives Boot.
            // A delayed Boot edit leaves that native turn running.
            if cue == "boot" && control.binding == "track.stage" && start > 0. {
                track.ramps.push(Ramp {
                    start: 0.,
                    duration: turn_ms(base, 1., false)?,
                    from: base,
                    to: 1.,
                    interpolation: Interpolation::Renderer {
                        from: renderer_value(base)?,
                        to: 1.,
                    },
                });
            }
            // A newer cue replaces a still pending retarget. Until the delay
            // expires the previous ramp remains active, even across the cue.
            if start > replay.ms || cues.peek().is_some_and(|(next, _)| start > *next) {
                continue;
            }
            let from = track.at(start);
            let (to, duration, smooth) = if let Some(t) = target {
                (
                    read(&t.value)?,
                    f64::from(t.duration_ms),
                    t.easing == "smoothstep",
                )
            } else {
                let preset = control.phase_defaults.as_ref().and_then(|map| map.get(cue));
                let to = preset.map_or(Ok(base), &read)?;
                let duration = if control.binding == "track.stage" {
                    turn_ms(from, to, cue == "shutdown")?
                } else {
                    0.
                };
                (to, duration, false)
            };
            if track.ramps.is_empty() && (to - base).abs() == 0. {
                continue;
            }
            let interpolation =
                if cue == "shutdown" && control.binding == "track.stage" && target.is_none() {
                    Interpolation::Close
                } else if smooth {
                    Interpolation::Smooth
                } else if control.binding == "track.stage"
                    || (control.kind == "float" && control.binding.starts_with("uniform."))
                {
                    Interpolation::Renderer {
                        from: renderer_value(from)?,
                        to: renderer_value(to)?,
                    }
                } else {
                    Interpolation::Linear
                };
            track.ramps.push(Ramp {
                start,
                duration,
                from,
                to,
                interpolation,
            });
        }
        Ok(track)
    }
}

// Split at every change of polynomial. Five-point Gauss-Legendre integrates
// even three simultaneous smoothsteps (degree nine) exactly up to rounding.
fn integrated(ms: f64, rates: &[&Track]) -> f64 {
    let mut cuts = vec![0., ms];
    for rate in rates {
        for ramp in &rate.ramps {
            cuts.push(ramp.start);
            cuts.push((ramp.start + ramp.duration).min(ms));
        }
    }
    cuts.sort_unstable_by(f64::total_cmp);
    cuts.dedup();
    cuts.windows(2)
        .map(|pair| {
            let half = (pair[1] - pair[0]) * 0.5;
            let mid = pair[0] + half;
            let product = |x: f64| {
                rates
                    .iter()
                    .map(|r| r.at(x.mul_add(half, mid)))
                    .product::<f64>()
            };
            let symmetric = |x: f64| product(-x) + product(x);
            let center = 128. / 225. * product(0.);
            let inner =
                0.478_628_670_499_366_5_f64.mul_add(symmetric(0.538_469_310_105_683_1), center);
            half * 0.236_926_885_056_189_1_f64.mul_add(symmetric(0.906_179_845_938_664), inner)
        })
        .sum()
}

fn number(value: &Value) -> io::Result<f64> {
    value
        .as_f64()
        .ok_or_else(|| io::Error::other("expected numeric storyboard control"))
}

fn color(key: &str, control: &Control, edits: &Edits, replay: Replay<'_>) -> io::Result<Value> {
    let mut result = String::from("#");
    for offset in [1, 3, 5] {
        let channel = Track::replay(key, control, edits, replay, |value| {
            value
                .as_str()
                .and_then(|s| s.get(offset..offset + 2))
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .map(f64::from)
                .ok_or_else(|| io::Error::other("invalid storyboard color"))
        })?;
        let byte = channel
            .at(replay.ms)
            .round()
            .to_string()
            .parse::<u8>()
            .map_err(io::Error::other)?;
        write!(result, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(json!(result))
}

#[cfg(test)]
pub fn sample(manifest: &Manifest, edits: &Edits, ms: f64) -> io::Result<Value> {
    sample_at(manifest, edits, ms, DEFAULT)
}

pub fn sample_at(
    manifest: &Manifest,
    edits: &Edits,
    ms: f64,
    schedule: Schedule,
) -> io::Result<Value> {
    if !ms.is_finite() || !(0.0..=24_000.).contains(&ms) {
        return Err(io::Error::other("storyboard time outside 0..24000 ms"));
    }
    History::legacy(schedule)?.sample(manifest, edits, ms)
}

fn sample_replay(manifest: &Manifest, edits: &Edits, replay: Replay<'_>) -> io::Result<Value> {
    let ms = replay.ms;
    let mut values = manifest.resolve(edits, None);
    let hexrain = manifest
        .controls
        .get("stage")
        .is_some_and(|c| c.binding == "track.stage");
    let mut rates = Vec::new();
    for (key, control) in &manifest.controls {
        if control.phase_defaults.is_none()
            && !edits.phases.values().any(|map| map.contains_key(key))
        {
            continue;
        }
        if control.kind == "color" {
            values[key] = color(key, control, edits, replay)?;
            continue;
        }
        let track = Track::replay(key, control, edits, replay, number)?;
        if let Some(ramp) = track.ramps.last()
            && matches!(ramp.interpolation, Interpolation::Close)
        {
            values["shutdown_progress"] = json!(((ms - ramp.start) / ramp.duration).clamp(0., 1.));
        }
        if control.kind == "integer" && !hexrain {
            // GLSL integers step only at completion. Hexrain light counts
            // instead weight the final light continuously.
            let mut until = ms;
            for ramp in track.ramps.iter().rev() {
                if ramp.start + ramp.duration <= until {
                    values[key] = json!(
                        ramp.to
                            .to_string()
                            .parse::<i64>()
                            .map_err(io::Error::other)?
                    );
                    break;
                }
                // An interrupted step never completes.
                until = ramp.start;
            }
        } else {
            values[key] = json!(track.at(ms));
        }
        if hexrain && (key == "speed" || key.ends_with("Speed")) {
            rates.push((key.as_str(), track));
        }
    }

    if rates.is_empty() || ms == 0. {
        return Ok(values);
    }

    // Hexrain multiplies elapsed time by speed, then each clock rate.
    // Sun positions additionally multiply by sunDriftSpeed. Divide each
    // integrated clock by its parent to preserve that renderer interface.
    let fixed_speed = Track {
        base: values["speed"].as_f64().unwrap_or(1.),
        ramps: Vec::new(),
    };
    let fixed_drift = Track {
        base: values["sunDriftSpeed"].as_f64().unwrap_or(1.),
        ramps: Vec::new(),
    };
    let lookup = |name| {
        rates
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, track)| track)
    };
    let speed = lookup("speed").unwrap_or(&fixed_speed);
    let drift = lookup("sunDriftSpeed").unwrap_or(&fixed_drift);
    let scene_time = integrated(ms, &[speed]);
    let sun_time = integrated(ms, &[speed, drift]);
    for (key, rate) in &rates {
        let (clock, parent) = match *key {
            "speed" => (scene_time, ms),
            "sunDriftSpeed" => (sun_time, scene_time),
            name if name.ends_with("SunSpeed") => (integrated(ms, &[speed, drift, rate]), sun_time),
            _ => (integrated(ms, &[speed, rate]), scene_time),
        };
        if parent > 0. {
            values[*key] = json!(clock / parent);
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::super::MANIFEST;
    use super::*;
    use history::Action;

    pub(super) fn linear(value: f64, duration: u32, delay: u32) -> Value {
        json!({"value":value,"duration_ms":duration,"delay_ms":delay,"easing":"linear"})
    }

    fn close(value: &Value, expected: f64) {
        assert!(
            (value.as_f64().unwrap() - expected).abs() < 1e-10,
            "{value} != {expected}"
        );
    }

    #[test]
    fn history_clock_accumulates_a_thousand_speed_changes() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({
            "base":{"speed":0.25},
            "phases":{"desktop":{"speed":linear(1.,0,0)}}
        }))?;
        let mut history = History::new();
        history.record(1000., Action::ShowGreeter)?;
        history.record(2000., Action::Login)?;
        for second in 3..=1001 {
            let action = if second % 2 == 0 {
                Action::Unlock
            } else {
                Action::Lock
            };
            history.record(f64::from(second) * 1000., action)?;
        }
        let frame = history.sample(&manifest, &edits, 1_002_000.)?;
        // Two initial seconds at base, then 500 seconds at each speed.
        close(&frame["speed"], 502_f64.mul_add(0.25, 500.) / 1002.);
        Ok(())
    }

    #[test]
    fn history_clocks_interrupt_then_retarget_at_the_same_instant() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({
            "base":{"speed":0.25,"sunDriftSpeed":1.},
            "phases":{
                "desktop":{"speed":linear(1.25,2000,0)},
                "lock":{"speed":linear(0.5,0,0),"sunDriftSpeed":linear(2.,0,0)},
                "unlock":{"speed":linear(1.5,1000,0),"sunDriftSpeed":linear(2.,0,0)}
            }
        }))?;
        let mut history = History::new();
        history.record(1000., Action::ShowGreeter)?;
        history.record(2000., Action::Login)?;
        history.record(3000., Action::Lock)?;
        history.record(3000., Action::Unlock)?;
        // Scene seconds by interval: 0.5 before login, 0.5 on the interrupted
        // ramp, then 1 from the unlock ramp starting at the lock's 0.5.
        let frame = history.sample(&manifest, &edits, 4000.)?;
        close(&frame["speed"], 2. / 4.);
        close(&frame["sunDriftSpeed"], 3. / 2.);
        Ok(())
    }

    #[test]
    fn scaled_lock_turn_stays_fractional_at_two_seconds() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "lock":{"stage":linear(0.,3000,0)}
        }}))?;
        let frame = sample(&manifest, &edits, 15000.)?;
        let stage: f32 = serde_json::from_value(frame["stage"].clone())?;
        assert_eq!(stage.to_bits(), 1_f32.next_down().to_bits());
        Ok(())
    }

    #[test]
    fn opposite_large_uniforms_cross_zero_without_overflow() -> io::Result<()> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST)?;
        manifest.controls = serde_json::from_value(json!({
            "u":{"type":"float","binding":"uniform.u","default":-2e38,
                 "min":-2e38,"max":2e38,"step":1e36,"animatable":true}
        }))?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"u":linear(2e38,1000,0)},
            "luks":{"u":linear(-2e38,1000,0)}
        }}))?;
        for (ms, expected) in [
            (0., -2e38_f32),
            (250., -1e38),
            (500., 0.),
            (1000., 2e38),
            (3500., 0.),
            (3250., 1e38),
            (4000., -2e38),
        ] {
            let frame = sample(&manifest, &edits, ms)?;
            let actual: f32 = serde_json::from_value(frame["u"].clone())?;
            assert_eq!(actual.to_bits(), expected.to_bits(), "at {ms} ms");
        }
        let interrupted = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"u":linear(2e38,4000,0)},
            "luks":{"u":linear(-1e38,1000,0)}
        }}))?;
        for (ms, expected) in [(3000., 1e38_f32), (3500., 0.), (4000., -1e38)] {
            let value = sample(&manifest, &interrupted, ms)?;
            assert_eq!(
                renderer_value(value["u"].as_f64().unwrap())?.to_bits(),
                expected.to_bits()
            );
        }
        Ok(())
    }

    #[test]
    fn shutdown_matches_the_isolated_clip_and_preserves_interrupted_unlock() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = Edits::default();
        let clip = super::super::timeline::Clip::new(&manifest, &edits, "shutdown")?;
        let (point, time) = clip.point(0.5, None, 0.)?;
        assert_eq!(time, Duration::from_millis(20400));
        let frame = sample(&manifest, &edits, 20400.)?;
        for key in ["stage", "shutdown_progress"] {
            assert_eq!(frame[key], point[key]);
        }
        let mut early = DEFAULT;
        early.0[6] = 17500;
        let frame = sample_at(&manifest, &edits, 18400., early)?;
        close(&frame["stage"], 2.5);
        close(&frame["shutdown_progress"], 0.5);
        close(&sample_at(&manifest, &edits, 19300., early)?["stage"], 0.);
        Ok(())
    }

    #[test]
    fn authored_shutdown_stage_overrides_the_native_close() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "shutdown":{"stage":linear(1.,1000,0)}
        }}))?;
        let frame = sample(&manifest, &edits, 20000.)?;
        close(&frame["stage"], 2.);
        assert!(frame.get("shutdown_progress").is_none());
        Ok(())
    }

    #[test]
    fn shared_clock_replays_turns_after_shutdown() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = Edits::default();
        for (i, start) in DEFAULT.0.into_iter().take(7).map(f64::from).enumerate() {
            assert_eq!(DEFAULT.phase(start), i);
            assert_eq!(DEFAULT.phase(start - 0.1), i.saturating_sub(1));
        }
        let times = [
            0., 1500., 3000., 5000., 6500., 8000., 11000., 13000., 16000., 19500., 20400., 21300.,
            21750., 24000.,
        ];
        let mut frames = Vec::new();
        for (ms, stage) in times
            .into_iter()
            .zip([0., 0.5, 1., 1., 1.5, 2., 3., 3., 2., 3., 3., 0., 0., 0.])
        {
            let frame = sample(&manifest, &edits, ms)?;
            close(&frame["stage"], stage);
            frames.push(frame);
        }
        for (ms, frame) in times.into_iter().zip(frames).rev() {
            assert_eq!(sample(&manifest, &edits, ms)?, frame);
        }
        Ok(())
    }

    #[test]
    fn delayed_boot_samples_the_native_turn_at_retarget() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"stage":linear(2.,1000,1000)}
        }}))?;
        for (ms, stage) in [
            (500., f64::from(0.5_f32 / 3.)),
            (1000., f64::from(1_f32 / 3.)),
            (1500., f64::from((2. - 1_f32 / 3.).mul_add(0.5, 1. / 3.))),
            (2000., 2.),
        ] {
            close(&sample(&manifest, &edits, ms)?["stage"], stage);
        }
        Ok(())
    }

    #[test]
    fn delayed_boot_can_reverse_back_to_the_initial_stage() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"stage":linear(0.,1000,1500)}
        }}))?;
        for (ms, stage) in [(1500., 0.5), (2000., 0.25), (2500., 0.)] {
            close(&sample(&manifest, &edits, ms)?["stage"], stage);
        }
        Ok(())
    }

    #[test]
    fn interrupted_float_matches_production_uniform() -> io::Result<()> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST)?;
        manifest.controls.clear();
        manifest.controls.insert(
            "glow".into(),
            serde_json::from_value(json!({
                "type":"float","binding":"uniform.uGlow","default":0.,
                "min":0,"max":1,"step":0.1,"animatable":true
            }))?,
        );
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"glow":linear(1.,7000,0)},
            "luks":{"glow":linear(0.,1000,0)}
        }}))?;
        let turn = 3_f32 / 7.;
        for (ms, expected) in [
            (3999., (-turn).mul_add(0.999, turn)),
            (3000., turn),
            (4000., 0.),
        ] {
            let frame = sample(&manifest, &edits, ms)?;
            let actual: f32 = serde_json::from_value(frame["glow"].clone())?;
            assert_eq!(actual.to_bits(), expected.to_bits(), "at {ms} ms");
        }
        Ok(())
    }

    #[test]
    fn unlock_keeps_the_production_side_of_the_zero_threshold() -> io::Result<()> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST)?;
        manifest.controls = serde_json::from_value(json!({
            "u":{"type":"float","binding":"uniform.u","default":1.,
                 "min":-2,"max":1,"step":0.1,"animatable":true}
        }))?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "desktop":{"u":linear(1.,1000,0)},
            "lock":{"u":linear(-2.,9000,0)},
            "unlock":{"u":linear(1.,1000,0)}
        }}))?;
        let turn = (-3_f32).mul_add(3. / 9., 1.);
        let frame = sample(&manifest, &edits, 16000.)?;
        let actual: f32 = serde_json::from_value(frame["u"].clone())?;
        assert!(
            actual < 0.,
            "step(0.0, u) should be black at unlock: {actual}"
        );
        assert_eq!(actual.to_bits(), turn.to_bits());
        Ok(())
    }

    #[test]
    fn delayed_turn_interrupts_motion_at_its_actual_start() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"stage":linear(3.,6000,0)},
            "luks":{"stage":linear(0.,1000,1000)}
        }}))?;
        for (ms, stage) in [
            (3000., 1.5),
            (3500., 1.75),
            (4000., 2.),
            (4500., 1.),
            (5000., 0.),
            (6500., 0.5),
        ] {
            close(&sample(&manifest, &edits, ms)?["stage"], stage);
        }
        Ok(())
    }

    #[test]
    fn smooth_speed_and_color_continue_until_delayed_cut() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let mut smooth = linear(1., 6000, 0);
        smooth["easing"] = json!("smoothstep");
        let mut white = smooth.clone();
        white["value"] = json!("#ffffff");
        let edits = serde_json::from_value(json!({
            "base":{"speed":0,"colorPrimary":"#000000"},
            "phases":{
                "boot":{"speed":smooth,"colorPrimary":white},
                "luks":{"speed":linear(0.,0,1500),
                    "colorPrimary":{"value":"#000000","duration_ms":0,"delay_ms":1500,"easing":"linear"}}
            }
        }))?;
        let middle = sample(&manifest, &edits, 3000.)?;
        assert_eq!(middle["colorPrimary"], "#808080");
        close(&middle["speed"], 0.1875);
        let cut = sample(&manifest, &edits, 4500.)?;
        assert_eq!(cut["colorPrimary"], "#000000");
        // Integral of smoothstep from 0 to x, divided by x.
        close(&cut["speed"], 0.351_562_5);
        close(
            &sample(&manifest, &edits, 5000.)?["speed"],
            0.351_562_5 * 0.9,
        );
        Ok(())
    }

    #[test]
    fn nested_clocks_integrate_products() -> io::Result<()> {
        let manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({
            "base":{"speed":0,"sunDriftSpeed":0,"frontSunSpeed":0},
            "phases":{"boot":{"speed":linear(1.,1000,0),"sunDriftSpeed":linear(1.,1000,0),
                "frontSunSpeed":linear(0.5,1000,0)}}
        }))?;
        // At one second the clocks are integrals of t, t² and t³/2.
        for (ms, extra) in [(2000., 1.), (1000., 0.)] {
            let frame = sample(&manifest, &edits, ms)?;
            close(&frame["speed"], (0.5 + extra) / (1. + extra));
            close(&frame["sunDriftSpeed"], (1. / 3. + extra) / (0.5 + extra));
            close(
                &frame["frontSunSpeed"],
                f64::mul_add(extra, 0.5, 0.125) / (1. / 3. + extra),
            );
        }
        Ok(())
    }

    #[test]
    fn only_hexrain_counts_have_fractional_weights() -> io::Result<()> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST)?;
        let edits = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"frontSunCount":linear(6.,1000,0)}
        }}))?;
        close(&sample(&manifest, &edits, 500.)?["frontSunCount"], 4.5);
        manifest.controls.retain(|key, _| key == "frontSunCount");
        manifest.controls.get_mut("frontSunCount").unwrap().binding = "uniform.lights".into();
        close(&sample(&manifest, &edits, 500.)?["frontSunCount"], 3.);
        close(&sample(&manifest, &edits, 1000.)?["frontSunCount"], 6.);
        let interrupted = serde_json::from_value(json!({"base":{},"phases":{
            "boot":{"frontSunCount":linear(6.,4000,0)},
            "luks":{"frontSunCount":linear(9.,1800,0)}
        }}))?;
        close(
            &sample(&manifest, &interrupted, 4200.)?["frontSunCount"],
            3.,
        );
        close(
            &sample(&manifest, &interrupted, 4800.)?["frontSunCount"],
            9.,
        );
        Ok(())
    }
}
