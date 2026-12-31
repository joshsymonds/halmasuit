//! Lifecycle audition owns no draft. A local clock loops one incoming edge
//! or keeps the selected state alive, independently of scenario playback.
use super::story::history::{Action, History};
use serde_json::Value;
use std::{io, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub from: Option<usize>,
    pub row: usize,
    pub imported_resume: bool,
}

pub struct Clip {
    pub selection: Selection,
    pub history: History,
    origin: f64,
    period: Option<f64>,
    elapsed: f64,
    pub waiting: bool,
}

const fn path(row: usize) -> &'static [Action] {
    use Action::{Lock, Login, ShowGreeter, ShowLuks, Shutdown, Unlock};
    match row {
        0 => &[],
        1 => &[ShowLuks],
        2 => &[ShowGreeter],
        3 => &[ShowGreeter, Login],
        4 => &[ShowGreeter, Login, Lock],
        5 => &[ShowGreeter, Login, Lock, Unlock],
        _ => &[ShowGreeter, Login, Shutdown],
    }
}

impl Clip {
    pub fn new(draft: &Value, selection: Selection) -> io::Result<Self> {
        let Selection {
            from,
            row,
            imported_resume,
        } = selection;
        let mut history = History::new();
        let mut at = 0.;
        let mut duration = super::journey::duration(draft, &history)?;
        let edge = match (from, row) {
            (None, _) => None,
            (Some(1), 2) => Some(Action::UnlockDisk),
            (Some(3 | 4), 2) => Some(Action::Logout),
            _ => path(row).last().copied(),
        };
        // Only a seven-cue route can carry imported defaults. Include
        // its disk prompt so the history marks the correct cue indices.
        let legacy = match (from, row) {
            (_, 5) => imported_resume,
            (None, _) | (Some(0), 1) | (Some(1), 2) | (Some(2), 3) | (Some(3), 4) => {
                super::journey::imported(draft, row)
            }
            _ => false,
        };
        let route = [
            Action::ShowLuks,
            Action::UnlockDisk,
            Action::Login,
            Action::Lock,
            Action::Unlock,
            Action::Shutdown,
        ];
        let mut actions = path(from.unwrap_or(row)).to_vec();
        actions.extend(edge);
        if legacy {
            actions = route[..row].to_vec();
            history.mark_imported(1)?;
        }
        for action in actions {
            at += duration + 1000.;
            history.record(at, action)?;
            if legacy {
                history.mark_imported(history.events().len())?;
            }
            duration = super::journey::duration(draft, &history)?;
        }
        // Let the author see both sides of a cut, including an immediate
        // transition. The native shutdown reaches black and holds it.
        let (origin, period) = if from.is_some() || row == 6 {
            (at - 350., Some(duration + 1000.))
        } else {
            (at + duration, None)
        };
        Ok(Self {
            selection,
            history,
            origin,
            period,
            elapsed: 0.,
            waiting: false,
        })
    }
    pub fn tick(&mut self, delta: Duration) {
        if !self.waiting {
            self.elapsed = delta.as_secs_f64().mul_add(1000., self.elapsed);
            if let Some(period) = self.period {
                self.elapsed %= period;
            }
        }
    }
    pub fn ms(&self) -> f64 {
        self.origin + self.elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop::studio::{document::Document, journey};
    use serde_json::json;

    #[test]
    fn looping_an_edited_resume_leaves_the_recording_alone() -> io::Result<()> {
        let mut doc = Document::simulator(None)?;
        doc.edit(2, &json!({"op":"turn","phase":"unlock","ms":750}))?;
        let before = doc.draft().clone();
        let mut clip = Clip::new(
            doc.draft(),
            Selection {
                from: Some(4),
                row: 5,
                imported_resume: false,
            },
        )?;
        assert_eq!(clip.history.events().last().unwrap().action, Action::Unlock);
        assert_eq!(
            clip.history.through(clip.ms())?.last().unwrap().action,
            Action::Lock
        );
        let start = clip.ms();
        clip.tick(Duration::from_millis(800));
        assert_eq!(
            clip.history.through(clip.ms())?.last().unwrap().action,
            Action::Unlock
        );
        clip.tick(Duration::from_millis(950));
        assert_eq!(clip.ms().to_bits(), start.to_bits());
        assert_eq!(journey::cursor(doc.draft()).to_bits(), 8500_f64.to_bits());
        assert_eq!(doc.draft(), &before);
        doc.edit(2, &json!({"op":"undo"}))?;
        assert!(!doc.dirty());
        Ok(())
    }
}

#[test]
fn legacy_resume_loops_the_independent_unlock_track() -> io::Result<()> {
    use serde_json::json;
    let mut doc = super::document::Document::open(None)?;
    doc.edit(3, &json!({"op":"set","phase":"desktop","key":"stage","value":2.5,"duration_ms":700,"easing":"linear"}))?;
    doc.edit(4, &json!({"op":"record","action":"unlock","ms":15000}))?;
    let manifest = serde_json::from_str(super::MANIFEST)?;
    let edits = serde_json::from_value(doc.draft()["controls"]["hexrain"].clone())?;
    for (name, imported) in [("Main", true), ("Fork 1", false)] {
        doc.edit(5, &json!({"op":"scenario","name":name}))?;
        let details = doc.inspect(5);
        assert_eq!(details["imported_resume"], imported);
        let clip = Clip::new(
            doc.draft(),
            Selection {
                from: Some(4),
                row: 5,
                imported_resume: details["imported_resume"].as_bool().unwrap(),
            },
        )?;
        let unlock = clip.history.events().last().unwrap();
        assert_eq!(unlock.legacy(), imported);
        let sample = |elapsed| clip.history.sample(&manifest, &edits, unlock.ms + elapsed);
        let midpoint = sample(1000.)?["stage"].as_f64().unwrap();
        if imported {
            assert!((2.2..2.4).contains(&midpoint));
        } else {
            assert_eq!(midpoint.to_bits(), 2.5_f64.to_bits());
        }
        assert_eq!(
            sample(4000.)?["stage"].as_f64(),
            details["values"]["stage"].as_f64()
        );
    }
    Ok(())
}
