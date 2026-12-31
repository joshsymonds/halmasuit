//! Rebuild the stack from cue times. A later transition covers the moving
//! composite underneath it. Once opaque, it retires all earlier sources.
use std::io;
use std::time::Duration;

use super::super::{PHASES, story};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layer {
    pub index: usize,
    pub alpha: f32,
    pub width: i32,
}

impl Layer {
    const fn full(index: usize) -> Self {
        Self {
            index,
            alpha: 1.,
            width: i32::MAX,
        }
    }
    pub const fn black() -> Self {
        Self::full(PHASES.len())
    }
}

// A video switch starts the new clip. Repeated cues and hold rows keep
// the same origin. This is a pure function of the storyboard, even in reverse.
pub(super) fn clip_origin(phases: &Value, index: usize) -> usize {
    let mut first = index;
    for i in (0..index).rev() {
        if phases[i]["type"] == "hold" {
            continue;
        }
        if phases[i]["type"] != "video" || phases[i]["source"] != phases[index]["source"] {
            break;
        }
        first = i;
    }
    first
}

pub(super) fn plan(phases: &Value, ms: f64, width: i32) -> io::Result<Vec<Layer>> {
    let mut layers = vec![Layer::black()];
    let mut previous_was_video = false;
    let schedule = story::Schedule::read(phases);
    for index in 0..=schedule.phase(ms) {
        let start = schedule.start(index);
        let p = &phases[index];
        if p["type"] == "hold" {
            continue;
        }
        let effect = p["effect"].as_str().unwrap_or("auto");
        let duration = p["ms"].as_f64().unwrap_or(800.);
        let elapsed = ms - start;
        // A dip can cover the previous cue with black. Holds keep that cue.
        let is_video = p["type"] == "video";
        let switch = effect == "auto" && is_video && previous_was_video;
        previous_was_video = is_video;
        if index == 0 || effect == "cut" || switch || elapsed >= duration {
            layers.clear();
            layers.push(Layer::full(index));
            continue;
        }
        let t = (elapsed / duration).clamp(0., 1.);
        if t == 0. {
            continue;
        }
        let mut next = Layer {
            index,
            alpha: 1.,
            width,
        };
        let fraction = |v| Duration::from_secs_f64(v).as_secs_f32();
        match effect {
            "auto" | "crossfade" | "fade" => {
                if let [old] = layers.as_slice()
                    && old.index < PHASES.len()
                    && p["type"] == "shader"
                    && phases[old.index]["type"] == "shader"
                    && phases[old.index]["source"] == p["source"]
                {
                    continue;
                }
                next.alpha = fraction(t);
            }
            "wipe" => {
                // The edge is bounded by the validated desktop width.
                let edge = smithay::utils::Point::<f64, smithay::utils::Logical>::from((
                    t * f64::from(width),
                    0.,
                ));
                next.width = edge.to_i32_round::<i32>().x;
            }
            "dip" => {
                if t < 0.5 {
                    next.index = PHASES.len();
                    next.alpha = fraction(t * 2.);
                } else {
                    layers.clear();
                    layers.push(Layer::black());
                    next.alpha = fraction(t.mul_add(2., -1.));
                }
            }
            _ => return Err(io::Error::other(format!("unsupported effect {effect}"))),
        }
        if next.width > 0 && next.alpha > 0. {
            // A wipe can round to the last pixel just before its end.
            if next.width == width && effect == "wipe" {
                layers.clear();
                next = Layer::full(next.index);
            }
            layers.push(next);
        }
    }
    Ok(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn seek_rebuilds_interrupted_blend_and_hold() -> io::Result<()> {
        let phases = json!([
            {"type":"solid"}, {"type":"image","effect":"crossfade","ms":8000},
            {"type":"gradient","effect":"wipe","ms":4000}, {"type":"hold"}
        ]);
        let seek = |ms| plan(&phases, ms, 100);
        let mid = seek(6000.)?;
        assert_eq!(
            mid,
            [
                Layer::full(0),
                Layer {
                    index: 1,
                    alpha: 0.375,
                    width: 100
                },
                Layer {
                    index: 2,
                    alpha: 1.,
                    width: 25
                }
            ]
        );
        assert_eq!(seek(8999.)?, [Layer::full(2)]);
        assert_eq!(seek(9500.)?, [Layer::full(2)]);
        assert_eq!(seek(6000.)?, mid);
        assert_eq!(seek(3000.)?, [Layer::full(0)]);
        Ok(())
    }

    #[test]
    fn video_origin_survives_hold_and_resets_at_switch() -> io::Result<()> {
        let phases = json!([{"type":"video","source":"a"},{"type":"hold"},{"type":"video","source":"a"},{"type":"video","source":"b"}]);
        assert_eq!(clip_origin(&phases, 2), 0);
        assert_eq!(plan(&phases, 8000., 100)?, [Layer::full(3)]);
        assert_eq!(clip_origin(&phases, 3), 3);
        Ok(())
    }

    #[test]
    fn auto_video_cut_interrupts_dip_at_cue() -> io::Result<()> {
        let phases = json!([
            {"type":"video","source":"a"},
            {"type":"video","source":"b","effect":"dip","ms":5000},
            {"type":"video","source":"c","effect":"auto","ms":1000}
        ]);
        for ms in [5000., 5250., 5499., 5500., 5501.] {
            assert_eq!(plan(&phases, ms, 100)?, [Layer::full(2)], "at {ms} ms");
        }
        Ok(())
    }

    #[test]
    fn dip_goes_through_black() -> io::Result<()> {
        let phases = json!([{"type":"solid"},{"type":"gradient","effect":"dip","ms":2000}]);
        assert_eq!(plan(&phases, 4000., 100)?, [Layer::black()]);
        assert_eq!(
            plan(&phases, 4500., 100)?,
            [
                Layer::black(),
                Layer {
                    index: 1,
                    alpha: 0.5,
                    width: 100
                }
            ]
        );
        Ok(())
    }
}
