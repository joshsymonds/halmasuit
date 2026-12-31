//! The draft stores inputs only. Reconstruct every path through History so
//! loading, editing and sampling agree about ties, prompts and legal actions.
use super::{
    PHASES,
    document::field,
    story::{
        Schedule,
        history::{Action, History},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, io, time::Duration};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    ms: f64,
    action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Path {
    name: String,
    cursor_ms: f64,
    end_ms: f64,
    #[serde(default)]
    legacy_count: usize,
    events: Vec<Input>,
}

impl Path {
    fn from_history(name: String, history: &History, cursor_ms: f64, end_ms: f64) -> Self {
        let events = history.events();
        Self {
            name,
            cursor_ms,
            end_ms,
            legacy_count: events.iter().take_while(|e| e.legacy()).count(),
            events: events
                .iter()
                .map(|e| Input {
                    ms: e.ms,
                    action: e.action,
                })
                .collect(),
        }
    }
    fn history(&self) -> io::Result<History> {
        let mut history = History::new();
        let Some((first, tail)) = self.events.split_first() else {
            return Err(invalid());
        };
        if first.ms != 0.
            || first.action != Action::Boot
            || self.name.trim().is_empty()
            || !valid_ms(self.end_ms)
            || !valid_ms(self.cursor_ms)
            || self.cursor_ms > self.end_ms
        {
            return Err(invalid());
        }
        let mut last = 0.;
        for event in tail {
            if event.ms < last || event.ms > self.end_ms {
                return Err(invalid());
            }
            history.record(event.ms, event.action)?;
            last = event.ms;
        }
        history.mark_imported(self.legacy_count)?;
        Ok(history)
    }
}

fn invalid() -> io::Error {
    io::Error::other("invalid Studio journey, name or event time")
}

pub fn valid_ms(ms: f64) -> bool {
    ms >= 0. && Duration::try_from_secs_f64(ms / 1000.).is_ok()
}

pub fn start(draft: &mut Value) {
    let events = [
        (0, Action::Boot),
        (3000, Action::ShowLuks),
        (3750, Action::Retry),
        (5000, Action::UnlockDisk),
        (9000, Action::Login),
        (14000, Action::Lock),
        (17250, Action::Retry),
        (18500, Action::Unlock),
        (23000, Action::Shutdown),
    ]
    .map(|(ms, action)| Input {
        ms: f64::from(ms),
        action,
    });
    draft["journeys"] = json!({"selected":"Main","paths":[{"name":"Main","cursor_ms":8500.,"end_ms":25500.,"events":events}]});
}

fn paths(draft: &Value) -> Option<&Vec<Value>> {
    draft["journeys"]["paths"].as_array()
}

fn active(draft: &Value) -> Option<&Value> {
    paths(draft)?
        .iter()
        .find(|p| p["name"] == draft["journeys"]["selected"])
}

pub fn validate(draft: &Value) -> io::Result<()> {
    if draft.get("journeys").is_none() {
        return Ok(());
    }
    active(draft).ok_or_else(invalid)?;
    let mut seen = HashSet::new();
    for path in paths(draft).ok_or_else(invalid)? {
        let path = Path::deserialize(path)?;
        path.history()?;
        if !seen.insert(path.name) {
            return Err(invalid());
        }
    }
    Ok(())
}

pub fn history(draft: &Value) -> io::Result<History> {
    if draft.get("journeys").is_none() {
        return History::legacy(Schedule::read(&draft["phases"]));
    }
    Path::deserialize(active(draft).ok_or_else(invalid)?)?.history()
}

pub fn end(draft: &Value) -> f64 {
    active(draft)
        .and_then(|p| p["end_ms"].as_f64())
        .unwrap_or(24000.)
}

pub fn cursor(draft: &Value) -> f64 {
    active(draft)
        .and_then(|p| p["cursor_ms"].as_f64())
        .unwrap_or(10000.)
}

pub fn describe(draft: &Value, details: &mut Value) {
    let h = history(draft).expect("validated journey");
    details["scenario"] = active(draft).map_or_else(|| json!("Main"), |p| p["name"].clone());
    details["scenarios"] = paths(draft).map_or_else(
        || json!(["Main"]),
        |list| list.iter().map(|p| p["name"].clone()).collect(),
    );
    details["events"] = h
        .events()
        .iter()
        .map(|e| json!({"action":e.action,"ms":e.ms,"phase":PHASES[e.row()]}))
        .collect();
}

fn unique(paths: &[Value], prefix: &str) -> String {
    (1..=paths.len() + 1)
        .map(|i| format!("{prefix} {i}"))
        .find(|name| !paths.iter().any(|p| p["name"] == *name))
        .expect("finite paths")
}

fn retime(path: &mut Path, cmd: &Value) -> io::Result<()> {
    let i: usize = serde_json::from_value(cmd["index"].clone())?;
    let ms = cmd["ms"].as_f64().ok_or_else(invalid)?;
    if i == 0 || i >= path.events.len() {
        return Err(invalid());
    }
    if i + 1 == path.events.len() {
        path.end_ms = ms + (path.end_ms - path.events[i].ms);
    }
    path.events[i].ms = ms;
    path.cursor_ms = ms;
    path.history()?;
    Ok(())
}

/// Each preset uniform keeps its most recent matching cue. A later
/// retarget replaces even a pending delay, while unrelated tracks continue.
fn preset_ms(id: &str, h: &History) -> io::Result<f64> {
    use crate::{
        backdrop::{CUES, manifest},
        wallpaper::config::UniformBinding,
    };

    let uniforms = manifest(&super::project::preset_dir(id))?;
    let at = h.events().last().expect("Boot").ms;
    Ok(uniforms
        .values()
        .filter_map(|binding| {
            let UniformBinding::EventTrack { targets, .. } = binding else {
                return None;
            };
            h.events()
                .iter()
                .rev()
                .filter(|e| e.action != Action::Retry)
                .find_map(|e| {
                    let target = targets.get(CUES[e.row()].1)?;
                    Some(f64::from(target.delay_ms) + f64::from(target.duration_ms) - (at - e.ms))
                })
        })
        .fold(0., f64::max))
}

/// Holds keep the last assigned source, but the shader still receives the
/// incoming cue. Resolve both from this prefix, including ties and forks.
pub fn duration(draft: &Value, h: &History) -> io::Result<f64> {
    let events = h.events();
    let e = events.last().expect("Boot");
    if e.action == Action::Retry {
        return Ok(0.);
    }
    let mut assignments = events
        .iter()
        .rev()
        .filter(|event| event.action != Action::Retry)
        .map(|event| (event, &draft["phases"][event.row()]))
        .filter(|(_, phase)| phase["type"] != "hold");
    let (assigned, source) = assignments.next().ok_or_else(invalid)?;
    let shader = source["type"] == "shader";
    let same_shader = shader
        && assignments.next().is_some_and(|(_, previous)| {
            previous["type"] == "shader" && previous["source"] == source["source"]
        });
    let blend = match source["effect"].as_str() {
        Some("cut") => false,
        Some("wipe" | "dip") => true,
        _ => !same_shader,
    };
    let blend_ms = if assigned.row() != 0 && blend {
        (source["ms"].as_f64().unwrap_or(800.) - (e.ms - assigned.ms)).max(0.)
    } else {
        0.
    };
    let travel = match source["source"].as_str().filter(|_| shader) {
        Some("hexrain") => hexrain_ms(draft, h)?,
        Some(id @ ("hanami" | "horizon")) => preset_ms(id, h)?,
        _ => 0.,
    };
    Ok(travel.max(blend_ms))
}

fn hexrain_ms(draft: &Value, h: &History) -> io::Result<f64> {
    let e = h.events().last().expect("Boot");
    let row = e.row();
    let stages = &draft["controls"]["hexrain"]["phases"];
    let key = if row == 5 && !e.legacy() && stages["unlock"]["stage"].is_null() {
        "desktop"
    } else {
        PHASES[row]
    };
    let turn = &stages[key]["stage"];
    if let Some(ms) = turn["duration_ms"].as_f64() {
        Ok(ms + turn["delay_ms"].as_f64().unwrap_or_default())
    } else if row == 1 && !e.legacy() {
        Ok(0.)
    } else {
        super::story::incoming_ms(draft, h)
    }
}

/// Called on the candidate draft. The caller commits the edit as one undo
/// entry only after validating every path, including the abandoned future.
pub fn edit(draft: &mut Value, cmd: &Value) -> io::Result<()> {
    if draft.get("journeys").is_none() {
        let old = Path::from_history("Main".into(), &history(draft)?, cursor(draft), end(draft));
        draft["journeys"] = json!({"selected":"Main","paths":[old]});
    }
    let list = paths(draft).ok_or_else(invalid)?;
    let mut path = Path::deserialize(active(draft).ok_or_else(invalid)?)?;
    let mut replace = true;
    match field(cmd, "op")? {
        "scenario" => {
            draft["journeys"]["selected"] = json!(field(cmd, "name")?);
            return Ok(());
        }
        "new_scenario" => {
            let name = if cmd.get("name").is_some() {
                field(cmd, "name")?.to_owned()
            } else {
                unique(list, "Journey")
            };
            path = Path::from_history(name, &History::new(), 0., 0.);
            replace = false;
        }
        "retime_event" => retime(&mut path, cmd)?,
        "record" => {
            let ms = cmd["ms"].as_f64().ok_or_else(invalid)?;
            let mut h = path.history()?;
            h.record(ms, Action::deserialize(&cmd["action"])?)?;
            if ms < path.events.last().expect("Boot").ms
                || (cmd["advance"] == true && ms < path.end_ms)
            {
                path.name = unique(list, "Fork");
                replace = false;
            }
            let end = ms + duration(draft, &h)? + 1000.;
            let cursor = if cmd["advance"] == true { end } else { ms };
            path = Path::from_history(path.name, &h, cursor, end);
        }
        _ => return Err(invalid()),
    }
    let index = if replace {
        list.iter().position(|p| p["name"] == path.name)
    } else {
        None
    };
    draft["journeys"]["selected"] = json!(path.name);
    let list = draft["journeys"]["paths"]
        .as_array_mut()
        .expect("validated paths");
    if let Some(i) = index {
        list[i] = json!(path);
    } else {
        list.push(json!(path));
    }
    Ok(())
}

/// An imported prefix can end before Unlock on a fork. Other paths
/// still constrain export, but do not determine this path's turn.
pub fn imported(draft: &Value, row: usize) -> bool {
    active(draft).map_or_else(
        || draft.get("journeys").is_none(),
        |path| {
            path["legacy_count"].as_u64().unwrap_or_default()
                > u64::try_from(row).expect("phase index")
        },
    )
}

pub fn inherits(draft: &Value) -> bool {
    paths(draft).is_some_and(|list| {
        list.iter()
            .all(|p| p["legacy_count"].as_u64().unwrap_or(0) == 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop::studio::{document::Document, export, transport::Clock};

    #[test]
    fn main_turns_follow_events_and_close_before_the_end() -> io::Result<()> {
        let mut doc = Document::simulator(None)?;
        let details = doc.inspect(2);
        let spans = &details["transitions"];
        assert_eq!(spans[4], json!([[9000., 12000.]]));
        assert_eq!(spans[6], json!([]));
        assert_eq!(spans[8], json!([[23000., 24800.]]));
        doc.edit(2, &json!({"op":"turn","phase":"desktop","ms":700}))?;
        let details = doc.inspect(2);
        assert_eq!(details["transitions"][7], json!([[18500., 19200.]]));
        // Keep this unit check independent of the packaging symlinks.
        for file in super::super::project::PASSES {
            doc.edit(
                2,
                &json!({"op":"source","file":file,"text":"void main() {}"}),
            )?;
        }
        assert_eq!(export::diagnostics(doc.draft()), [] as [String; 0]);
        doc.edit(2, &json!({"op":"turn","phase":"unlock","ms":400}))?;
        assert!(
            export::diagnostics(doc.draft())
                .iter()
                .any(|e| e.contains("share"))
        );
        Ok(())
    }

    #[test]
    fn explicit_tied_records_reopen_in_order_and_reject_invalid_inactive_paths() -> io::Result<()> {
        let mut doc = Document::simulator(None)?;
        doc.edit(0, &json!({"op":"new_scenario","name":"Ties"}))?;
        for action in ["show_greeter", "retry", "login", "lock", "unlock"] {
            doc.edit(0, &json!({"op":"record","ms":90001.75,"action":action}))?;
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ties.json");
        doc.save(path.to_str())?;
        let mut doc = Document::open(Some(&path))?;
        let mut clock = Clock::default();
        clock.sync(doc.draft());
        assert_eq!(doc.inspect(5)["scenarios"], json!(["Main", "Ties"]));
        assert_eq!(clock.status()["event_index"], 5);
        assert_eq!(clock.status()["session"], 1);
        assert_eq!(clock.status()["phase"], "unlock");
        clock.apply(&json!({"op":"seek","ms":90001.5}), 120)?;
        assert_eq!(clock.status()["state"], "boot");
        let mut broken = doc.draft().clone();
        broken["journeys"]["paths"][0]["events"][4]["action"] = json!("unlock");
        assert!(doc.replace(broken).is_err());
        assert!(!doc.dirty());
        Ok(())
    }
}

#[cfg(test)]
mod motion {
    use super::*;
    use crate::backdrop::studio::{
        audition::{Clip, Selection},
        document::Document,
    };

    #[test]
    fn held_shutdown_closes_the_recorded_shader() -> io::Result<()> {
        let mut doc = Document::simulator(None)?;
        doc.edit(6, &json!({"op":"assign","type":"hold"}))?;
        doc.edit(
            6,
            &json!({"op":"record","ms":13000.,"action":"shutdown","advance":true}),
        )?;
        assert_eq!(cursor(doc.draft()).to_bits(), 15800_f64.to_bits());
        let selection = Selection {
            from: Some(3),
            row: 6,
            imported_resume: false,
        };
        let mut clip = Clip::new(doc.draft(), selection)?;
        let start = clip.ms();
        clip.tick(Duration::from_millis(2150));
        let manifest = serde_json::from_str(super::super::MANIFEST)?;
        assert_eq!(
            clip.history
                .sample(&manifest, &super::super::Edits::default(), clip.ms())?["shutdown_progress"],
            1.
        );
        clip.tick(Duration::from_millis(650));
        assert_eq!(clip.ms().to_bits(), start.to_bits());
        doc.edit(6, &json!({"op":"undo"}))?;
        doc.edit(
            6,
            &json!({"op":"turn","phase":"shutdown","delay_ms":500,"ms":1500}),
        )?;
        doc.edit(
            6,
            &json!({"op":"record","ms":13000.,"action":"shutdown","advance":true}),
        )?;
        assert_eq!(cursor(doc.draft()).to_bits(), 16000_f64.to_bits());
        let mut card = Clip::new(
            doc.draft(),
            Selection {
                from: None,
                ..selection
            },
        )?;
        let start = card.ms();
        card.tick(Duration::from_millis(2999));
        assert!(card.ms() > start + 2500.);
        card.tick(Duration::from_millis(1));
        assert_eq!(card.ms().to_bits(), start.to_bits());
        Ok(())
    }

    #[test]
    fn preset_turn_completes_before_looping_even_on_cut() -> io::Result<()> {
        for (id, travel) in [("horizon", 2910_u64), ("hanami", 2050)] {
            let mut doc = Document::simulator(None)?;
            doc.edit(
                0,
                &json!({"op":"assign","phase":"all","source":id,"effect":"cut"}),
            )?;
            if id == "horizon" {
                doc.edit(
                    0,
                    &json!({"op":"assign","phase":"all","effect":"auto","ms":800}),
                )?;
                doc.edit(0, &json!({"op":"new_scenario"}))?;
                doc.edit(0, &json!({"op":"record","action":"show_greeter","ms":3000}))?;
                doc.edit(
                    2,
                    &json!({"op":"record","action":"login","ms":9000,"advance":true}),
                )?;
                assert_eq!(cursor(doc.draft()).to_bits(), 12910_f64.to_bits());
            }
            let mut clip = Clip::new(
                doc.draft(),
                Selection {
                    from: Some(2),
                    row: 3,
                    imported_resume: false,
                },
            )?;
            let start = clip.ms();
            clip.tick(Duration::from_millis(travel + 999));
            assert!(clip.ms() > start + 1000., "{id}");
            clip.tick(Duration::from_millis(1));
            assert_eq!(clip.ms().to_bits(), start.to_bits(), "{id}");
        }
        Ok(())
    }

    #[test]
    fn held_login_uses_the_fork_prefix_and_keeps_the_longer_blend() -> io::Result<()> {
        let mut doc = Document::simulator(None)?;
        doc.edit(
            2,
            &json!({"op":"assign","source":"horizon","effect":"wipe","ms":4000}),
        )?;
        doc.edit(3, &json!({"op":"assign","type":"hold"}))?;
        // Greeter started at 5000. Fork before Main's Login, while the wipe
        // is still running. The held row's own source is irrelevant.
        for (ms, expected) in [(5500., 10000_f64), (8500., 12410.)] {
            doc.edit(
                3,
                &json!({"op":"record","ms":ms,"action":"login","advance":true}),
            )?;
            assert_eq!(end(doc.draft()).to_bits(), expected.to_bits());
            doc.edit(3, &json!({"op":"scenario","name":"Main"}))?;
        }
        Ok(())
    }
}
