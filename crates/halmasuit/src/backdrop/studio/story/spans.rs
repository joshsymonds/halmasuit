//! Transition strips are computed on document change, outside the frame loop.
use super::{Edits, History, Manifest, PHASES, Schedule, Track, Value, number};
use crate::backdrop::studio::project;

type Span = [f64; 2];

fn preset(id: &str, schedule: Schedule, spans: &mut Vec<Span>) {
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
        for (i, (_, name)) in crate::backdrop::CUES.iter().enumerate() {
            let target = &track["targets"][*name];
            let start = schedule.start(i) + target["delay_ms"].as_f64().unwrap_or_default();
            spans.push([
                start,
                start + target["duration_ms"].as_f64().unwrap_or_default(),
            ]);
        }
    }
}

fn shader(draft: &Value, id: &str, schedule: Schedule) -> Vec<Span> {
    let mut spans = Vec::new();
    preset(id, schedule, &mut spans);
    let Some(manifest) = project::describe(draft, id)
        .ok()
        .and_then(|v| serde_json::from_value::<Manifest>(v).ok())
    else {
        return spans;
    };
    let edits: Edits = serde_json::from_value(draft["controls"][id].clone()).unwrap_or_default();
    let Ok(history) = History::legacy(schedule) else {
        return spans;
    };
    let Ok(replay) = history.replay(24000.) else {
        return spans;
    };
    for (key, control) in &manifest.controls {
        if control.phase_defaults.is_none() && !edits.phases.values().any(|m| m.contains_key(key)) {
            continue;
        }
        if control.kind == "color" {
            for (i, cue) in PHASES.into_iter().enumerate() {
                if let Some(t) = edits.phases.get(cue).and_then(|m| m.get(key)) {
                    let start = schedule.start(i) + f64::from(t.delay_ms);
                    if start < schedule.start(i + 1) {
                        spans.push([start, start + f64::from(t.duration_ms)]);
                    }
                }
            }
        } else if let Ok(track) = Track::replay(key, control, &edits, replay, number) {
            for (i, ramp) in track.ramps.iter().enumerate() {
                if (ramp.from - ramp.to).abs() > 0. {
                    let end = track.ramps.get(i + 1).map_or(24000., |r| r.start);
                    spans.push([ramp.start, (ramp.start + ramp.duration).min(end)]);
                }
            }
        }
    }
    spans
}

pub(in crate::backdrop::studio) fn transitions(draft: &Value) -> [Vec<Span>; 7] {
    let phases = &draft["phases"];
    let schedule = Schedule::read(phases);
    let mut tracks = std::collections::HashMap::new();
    let mut previous = &Value::Null;
    std::array::from_fn(|i| {
        let p = &phases[i];
        let start = schedule.start(i);
        let end = schedule.start(i + 1);
        let mut spans = vec![];
        if p["type"] != "hold" {
            let same_shader = p["type"] == "shader"
                && previous["type"] == "shader"
                && p["source"] == previous["source"];
            let blend = match p["effect"].as_str() {
                Some("cut") => false,
                Some("wipe" | "dip") => true,
                Some("auto") if p["type"] == "video" && previous["type"] == "video" => false,
                _ => !same_shader,
            };
            if i > 0 && blend {
                spans.push([start, start + p["ms"].as_f64().unwrap_or(800.)]);
            }
            previous = p;
        }
        if previous["type"] == "shader"
            && let Some(id) = previous["source"].as_str()
        {
            spans.extend_from_slice(
                tracks
                    .entry(id)
                    .or_insert_with(|| shader(draft, id, schedule)),
            );
        }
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
    })
}
