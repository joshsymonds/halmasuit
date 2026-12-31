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
        if control.kind == "color" {
            let mut cues = history
                .events()
                .iter()
                .filter_map(|event| Some((event.ms, event.cue(&edits, key)?)))
                .peekable();
            while let Some((ms, cue)) = cues.next() {
                if let Some(t) = edits.phases.get(cue).and_then(|m| m.get(key)) {
                    let start = ms + f64::from(t.delay_ms);
                    if cues.peek().is_none_or(|(next, _)| start <= *next) {
                        spans.push([start, start + f64::from(t.duration_ms)]);
                    }
                }
            }
        } else if let Ok(track) = Track::replay(key, control, &edits, replay, number) {
            for (i, ramp) in track.ramps.iter().enumerate() {
                if (ramp.from - ramp.to).abs() > 0. {
                    let end = track.ramps.get(i + 1).map_or(replay.ms, |r| r.start);
                    spans.push([ramp.start, (ramp.start + ramp.duration).min(end)]);
                }
            }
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
