//! Rebuild the stack from cue times. A later transition covers the moving
//! composite underneath it. Once opaque, it retires all earlier sources.
use std::io;
use std::time::Duration;

use super::super::{
    PHASES,
    story::history::{Action, History},
};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Run {
    pub origin: usize,
    pub start: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layer {
    pub run: Option<Run>,
    pub index: usize,
    pub alpha: f32,
    pub width: i32,
}

impl Layer {
    const fn full(index: usize) -> Self {
        Self {
            run: None,
            index,
            alpha: 1.,
            width: i32::MAX,
        }
    }
    pub const fn black() -> Self {
        Self::full(PHASES.len())
    }
}

pub(super) fn plan(
    phases: &Value,
    history: &History,
    ms: f64,
    width: i32,
) -> io::Result<Vec<Layer>> {
    let mut layers = vec![Layer::black()];
    let mut previous_video: Option<(usize, Run)> = None;
    for (origin, event) in history.through(ms)?.iter().enumerate() {
        if event.action == Action::Retry {
            continue;
        }
        let index = event.row();
        let start = event.ms;
        let p = &phases[index];
        if p["type"] == "hold" {
            continue;
        }
        let effect = p["effect"].as_str().unwrap_or("auto");
        let duration = p["ms"].as_f64().unwrap_or(800.);
        let elapsed = ms - start;
        // A dip can cover the previous cue with black. Holds keep that cue.
        let is_video = p["type"] == "video";
        let switch = effect == "auto" && is_video && previous_video.is_some();
        // Carry the clock through holds and consecutive uses of one clip.
        // A return after another source starts a new run, even at a tied cue.
        let run = is_video.then(|| match previous_video {
            Some((old, run)) if phases[old]["source"] == p["source"] => run,
            _ => Run { origin, start },
        });
        previous_video = run.map(|r| (index, r));
        if index == 0 || effect == "cut" || switch || elapsed >= duration {
            layers.clear();
            layers.push(Layer {
                run,
                ..Layer::full(index)
            });
            continue;
        }
        let t = (elapsed / duration).clamp(0., 1.);
        if t == 0. {
            continue;
        }
        let mut next = Layer {
            run,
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
                    next.run = None;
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
                next.width = i32::MAX;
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

    fn legacy(phases: &Value, ms: f64, width: i32) -> io::Result<Vec<Layer>> {
        let history = History::legacy(crate::backdrop::studio::story::Schedule::read(phases))?;
        plan(phases, &history, ms, width)
    }

    #[test]
    fn seek_rebuilds_interrupted_blend_and_hold() -> io::Result<()> {
        let phases = json!([
            {"type":"solid"}, {"type":"image","effect":"crossfade","ms":8000},
            {"type":"gradient","effect":"wipe","ms":4000}, {"type":"hold"}
        ]);
        let seek = |ms| legacy(&phases, ms, 100);
        let mid = seek(6000.)?;
        assert_eq!(
            mid,
            [
                Layer::full(0),
                Layer {
                    run: None,
                    index: 1,
                    alpha: 0.375,
                    width: 100
                },
                Layer {
                    run: None,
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
        assert_eq!(
            legacy(&phases, 5000., 100)?,
            [Layer {
                run: Some(Run {
                    origin: 0,
                    start: 0.
                }),
                ..Layer::full(2)
            }]
        );
        assert_eq!(
            legacy(&phases, 8000., 100)?,
            [Layer {
                run: Some(Run {
                    origin: 3,
                    start: 8000.
                }),
                ..Layer::full(3)
            }]
        );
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
            assert_eq!(
                legacy(&phases, ms, 100)?,
                [Layer {
                    run: Some(Run {
                        origin: 2,
                        start: 5000.
                    }),
                    ..Layer::full(2)
                }],
                "at {ms} ms"
            );
        }
        Ok(())
    }

    #[test]
    fn dip_goes_through_black() -> io::Result<()> {
        let phases = json!([{"type":"solid"},{"type":"gradient","effect":"dip","ms":2000}]);
        assert_eq!(legacy(&phases, 4000., 100)?, [Layer::black()]);
        assert_eq!(
            legacy(&phases, 4500., 100)?,
            [
                Layer::black(),
                Layer {
                    run: None,
                    index: 1,
                    alpha: 0.5,
                    width: 100
                }
            ]
        );
        Ok(())
    }

    #[test]
    fn revisiting_a_clip_during_a_blend_keeps_independent_clocks() -> io::Result<()> {
        let phases = json!([
            {"type":"solid"}, {"type":"image"},
            {"type":"video","source":"clip","effect":"crossfade","ms":1000},
            {"type":"solid","effect":"crossfade","ms":1000},
            {"type":"hold"}, {"type":"video","source":"clip"}, {"type":"hold"}
        ]);
        let mut history = History::new();
        for (ms, action) in [
            (100., Action::ShowGreeter),
            (200., Action::Retry),
            (100_000., Action::Login),
            (100_010., Action::Lock),
            (100_020., Action::Retry),
            (100_030., Action::Retry),
            (100_040., Action::Retry),
            (100_050., Action::Logout),
            (100_060., Action::Retry),
            (100_100., Action::Shutdown),
        ] {
            history.record(ms, action)?;
        }
        let seek = |ms| plan(&phases, &history, ms, 100);
        let mid = seek(100_300.)?;
        assert_eq!(mid.iter().map(|l| l.index).collect::<Vec<_>>(), [2, 3, 2]);
        assert_eq!(
            mid[0].run,
            Some(Run {
                origin: 1,
                start: 100.
            })
        );
        assert_eq!(mid[1].alpha, 0.3);
        assert_eq!(mid[2].alpha, 0.25);
        assert_eq!(
            mid[2].run,
            Some(Run {
                origin: 8,
                start: 100_050.
            })
        );
        assert_eq!(seek(105_000.)?.len(), 1);
        assert_eq!(seek(99_000.)?, [mid[0]]);
        assert_eq!(seek(100_300.)?, mid);
        Ok(())
    }
}
