//! Transition strips are computed on document change, outside the frame loop.
use super::{Edits, History, Manifest, Track, Value, history::Action, number};
use crate::backdrop::studio::{journey, project};

type Span = [f64; 2];

fn preset(id: &str, history: &History, spans: &mut Vec<Span>) {
    if !matches!(id, "hanami" | "horizon") {
        return;
    }
    let Ok(text) = std::fs::read_to_string(project::preset_dir(id).join("wallpaper.json")) else {
        return;
    };
    let Ok(config) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    for track in config["uniforms"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for event in history
            .events()
            .iter()
            .filter(|e| e.action != Action::Retry)
        {
            let name = crate::backdrop::CUES[event.row()].1;
            let target = &track["targets"][name];
            let start = event.ms + target["delay_ms"].as_f64().unwrap_or_default();
            spans.push([
                start,
                start + target["duration_ms"].as_f64().unwrap_or_default(),
            ]);
        }
    }
}

fn shader(draft: &Value, id: &str, history: &History) -> Vec<Span> {
    let mut spans = Vec::new();
    preset(id, history, &mut spans);
    let Some(manifest) = project::describe(draft, id)
        .ok()
        .and_then(|v| serde_json::from_value::<Manifest>(v).ok())
    else {
        return spans;
    };
    let edits: Edits = serde_json::from_value(draft["controls"][id].clone()).unwrap_or_default();
    let Ok(replay) = history.replay(journey::end(draft)) else {
        return spans;
    };
    for (key, control) in &manifest.controls {
        if control.phase_defaults.is_none() && !edits.phases.values().any(|m| m.contains_key(key)) {
            continue;
        }
        let mut collect = |result: std::io::Result<Track>| {
            let Ok(track) = result else { return };
            for (i, ramp) in track.ramps.iter().enumerate() {
                if (ramp.from - ramp.to).abs() > 0. {
                    let end = track.ramps.get(i + 1).map_or(replay.ms, |r| r.start);
                    spans.push([ramp.start, (ramp.start + ramp.duration).min(end)]);
                }
            }
        };
        if control.kind == "color" {
            // A retarget can interrupt some channels while others stay constant.
            for offset in [1, 3, 5] {
                collect(Track::replay(key, control, &edits, replay, |value| {
                    value
                        .as_str()
                        .and_then(|s| s.get(offset..offset + 2))
                        .and_then(|s| u8::from_str_radix(s, 16).ok())
                        .map(f64::from)
                        .ok_or_else(|| std::io::Error::other("invalid storyboard color"))
                }));
            }
        } else {
            collect(Track::replay(key, control, &edits, replay, number));
        }
    }
    merge(spans, 0., replay.ms)
}

pub(in crate::backdrop::studio) fn transitions(draft: &Value) -> Vec<Vec<Span>> {
    let phases = &draft["phases"];
    let history = journey::history(draft).expect("validated draft");
    let events = history.events();
    let mut tracks = std::collections::HashMap::new();
    let mut previous = &Value::Null;
    let mut blend_end = 0_f64;
    events
        .iter()
        .enumerate()
        .map(|(i, event)| {
            let p = &phases[event.row()];
            let start = event.ms;
            let end = events
                .get(i + 1)
                .map_or_else(|| journey::end(draft), |e| e.ms);
            let mut spans = vec![];
            if event.action != Action::Retry && p["type"] != "hold" {
                let same_shader = p["type"] == "shader"
                    && previous["type"] == "shader"
                    && p["source"] == previous["source"];
                let blend = match p["effect"].as_str() {
                    Some("cut") => false,
                    Some("wipe" | "dip") => true,
                    Some("auto") if p["type"] == "video" && previous["type"] == "video" => false,
                    _ => !same_shader,
                };
                blend_end = if i > 0 && blend {
                    start + p["ms"].as_f64().unwrap_or(800.)
                } else {
                    start
                };
                previous = p;
            }
            if start < blend_end {
                spans.push([start, blend_end]);
            }
            if previous["type"] == "shader"
                && let Some(id) = previous["source"].as_str()
            {
                let all = tracks
                    .entry(id)
                    .or_insert_with(|| shader(draft, id, &history));
                let first = all.partition_point(|[_, b]| *b <= start);
                spans.extend(all[first..].iter().take_while(|[a, _]| *a < end));
            }
            merge(spans, start, end)
        })
        .collect()
}

fn merge(mut spans: Vec<Span>, start: f64, end: f64) -> Vec<Span> {
    spans.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
    let mut merged: Vec<Span> = vec![];
    for [a, b] in spans {
        let (a, b) = (a.max(start), b.min(end));
        if a >= b {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && last[1] >= a
        {
            last[1] = last[1].max(b);
        } else {
            merged.push([a, b]);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::{Span, Value, journey, project, transitions};
    use serde_json::json;
    use std::io;

    fn color_draft() -> Value {
        let mut draft = json!({
            "phases":vec![json!({"type":"shader","source":"sky"}); 7],
            "assets":{"sky":{"type":"shader","text":"uniform vec3 tint;",
                "manifest":{"version":1,
                    "transition":{"default":{"duration_ms":0,"delay_ms":0,"easing":"linear"},
                                  "max_ms":10000,"easings":["linear"]},
                    "controls":{"tint":{"type":"color","binding":"uniform.tint",
                                        "default":"#000000","animatable":true}}
                }}},
            "controls":{"sky":{"base":{},"phases":{"desktop":{"tint":{
                "value":"#ffffff","duration_ms":10000,"delay_ms":0,"easing":"linear"
            }}}}}
        });
        journey::start(&mut draft);
        draft
    }

    fn tint(draft: &Value, ms: f64) -> io::Result<Value> {
        let manifest = serde_json::from_value(project::describe(draft, "sky")?)?;
        let edits = serde_json::from_value(draft["controls"]["sky"].clone())?;
        Ok(journey::history(draft)?.sample(&manifest, &edits, ms)?["tint"].clone())
    }

    #[test]
    fn unedited_lock_ends_desktop_color_ramp() -> io::Result<()> {
        let draft = color_draft();
        let spans = transitions(&draft);
        assert_eq!(tint(&draft, 15000.)?, "#000000");
        assert_eq!(spans[4], [[9000., 14000.]]);
        assert_eq!(spans[5], [] as [Span; 0]);
        assert_eq!(spans[6], [] as [Span; 0]);
        Ok(())
    }

    #[test]
    fn desktop_color_continues_until_delayed_lock_retarget() {
        let mut draft = color_draft();
        draft["controls"]["sky"]["phases"]["lock"] = json!({"tint":{
            "value":"#000000","duration_ms":500,"delay_ms":1000,"easing":"linear"
        }});
        assert_eq!(transitions(&draft)[5], [[14000., 15500.]]);
    }

    #[test]
    fn retry_does_not_interrupt_the_ramp_or_restart_the_lock_delay() -> io::Result<()> {
        let mut draft = color_draft();
        draft["controls"]["sky"]["phases"]["lock"] = json!({"tint":{
            "value":"#000000","duration_ms":0,"delay_ms":4000,"easing":"linear"
        }});
        let spans = transitions(&draft);
        assert_eq!(tint(&draft, 17000.)?, "#cccccc");
        assert_eq!(tint(&draft, 17500.)?, "#d9d9d9");
        assert_eq!(tint(&draft, 18000.)?, "#000000");
        assert_eq!(spans[5], [[14000., 17250.]]);
        assert_eq!(spans[6], [[17250., 18000.]]);
        Ok(())
    }
}
