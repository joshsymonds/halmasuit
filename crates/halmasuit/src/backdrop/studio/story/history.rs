//! A Studio-local recording. Only a visual phase change starts a visit.
//! Prompt events carry no input and never reach the live wallpaper.
use serde::{Deserialize, Serialize};
use std::io;

use super::{Edits, Manifest, Schedule, Value};
use crate::wallpaper::Phase;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Boot,
    ShowLuks,
    UnlockDisk,
    ShowGreeter,
    Retry,
    Login,
    Lock,
    Unlock,
    Logout,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    Luks,
    Login,
    Unlock,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub ms: f64,
    pub action: Action,
    pub phase: Phase,
    // Only imported events retain seven-row defaults across a branch.
    legacy: bool,
}

impl Event {
    pub const fn legacy(&self) -> bool {
        self.legacy
    }

    /// The assigned visual row. Retry never changes the active row.
    pub const fn row(&self) -> usize {
        match self.action {
            Action::Boot => 0,
            Action::ShowLuks => 1,
            Action::UnlockDisk | Action::ShowGreeter | Action::Logout => 2,
            Action::Login => 3,
            Action::Lock => 4,
            Action::Unlock => 5,
            Action::Shutdown => 6,
            Action::Retry => match self.phase {
                Phase::Boot => 1,
                Phase::Greeter => 2,
                _ => 4,
            },
        }
    }

    pub const fn prompt(&self) -> Option<Prompt> {
        match self.phase {
            Phase::Boot if matches!(self.action, Action::ShowLuks | Action::Retry) => {
                Some(Prompt::Luks)
            }
            Phase::Greeter => Some(Prompt::Login),
            Phase::Locked => Some(Prompt::Unlock),
            _ => None,
        }
    }

    pub const fn actions(&self) -> &'static [Action] {
        match self.phase {
            Phase::Boot if self.prompt().is_some() => {
                &[Action::Retry, Action::UnlockDisk, Action::Shutdown]
            }
            Phase::Boot => &[Action::ShowLuks, Action::ShowGreeter, Action::Shutdown],
            Phase::Greeter => &[Action::Retry, Action::Login, Action::Shutdown],
            Phase::Desktop => &[Action::Lock, Action::Logout, Action::Shutdown],
            Phase::Locked => &[
                Action::Retry,
                Action::Unlock,
                Action::Logout,
                Action::Shutdown,
            ],
            Phase::Shutdown => &[],
        }
    }

    /// Filter the recording by this method to find each visit's first
    /// event. Its index distinguishes even zero-duration visits at a tie.
    pub const fn visit(&self) -> Option<Phase> {
        match self.action {
            Action::ShowLuks | Action::Retry => None,
            _ => Some(self.phase),
        }
    }

    // A seven-row draft always has distinct LUKS and Unlock rows. In a
    // native journey an unbound prompt leaves Boot running, and returning
    // to Desktop inherits its controls unless Unlock overrides them.
    pub(super) fn cue(&self, edits: &Edits, key: &str) -> Option<&'static str> {
        let explicit = |cue| {
            self.legacy
                || edits
                    .phases
                    .get(cue)
                    .is_some_and(|map| map.contains_key(key))
        };
        match self.visit() {
            Some(Phase::Boot) => Some("boot"),
            Some(Phase::Greeter) => Some("greeter"),
            Some(Phase::Desktop) if self.action == Action::Unlock && explicit("unlock") => {
                Some("unlock")
            }
            Some(Phase::Desktop) => Some("desktop"),
            Some(Phase::Locked) => Some("lock"),
            Some(Phase::Shutdown) => Some("shutdown"),
            None if self.action == Action::ShowLuks && explicit("luks") => Some("luks"),
            None => None,
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct History {
    events: Vec<Event>,
}

impl History {
    pub fn new() -> Self {
        Self {
            events: vec![Event {
                ms: 0.,
                action: Action::Boot,
                phase: Phase::Boot,
                legacy: false,
            }],
        }
    }

    pub fn legacy(schedule: Schedule) -> io::Result<Self> {
        let mut history = Self::new();
        for (i, action) in [
            Action::ShowLuks,
            Action::UnlockDisk,
            Action::Login,
            Action::Lock,
            Action::Unlock,
            Action::Shutdown,
        ]
        .into_iter()
        .enumerate()
        {
            history.record(schedule.start(i + 1), action)?;
        }
        history.mark_imported(history.events.len())?;
        Ok(history)
    }

    pub fn mark_imported(&mut self, count: usize) -> io::Result<()> {
        let rows = self
            .events
            .get_mut(..count)
            .ok_or_else(|| io::Error::other("invalid imported prefix"))?;
        for (index, event) in rows.iter_mut().enumerate() {
            if index != event.row() || event.action == Action::Retry {
                return Err(io::Error::other(
                    "expected imported cues in storyboard order",
                ));
            }
            event.legacy = true;
        }
        Ok(())
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Inclusive prefix in insertion order. The last event describes
    /// the phase, prompt and valid next actions at the playhead.
    pub fn through(&self, ms: f64) -> io::Result<&[Event]> {
        if !ms.is_finite() || ms < 0. {
            return Err(io::Error::other(
                "expected a finite non-negative journey time",
            ));
        }
        let events = self.events();
        Ok(&events[..events.partition_point(|event| event.ms <= ms)])
    }

    /// Acting at an earlier playhead branches after all events there.
    /// A rejected action leaves the entire recording intact.
    pub fn record(&mut self, ms: f64, action: Action) -> io::Result<()> {
        let prefix = self.through(ms)?;
        let current = prefix.last().expect("Boot at zero");
        if !current.actions().contains(&action) {
            return Err(io::Error::other(format!(
                "invalid {action:?} after {:?}",
                current.action
            )));
        }
        let phase = match action {
            Action::Boot | Action::ShowLuks => Phase::Boot,
            Action::ShowGreeter | Action::UnlockDisk | Action::Logout => Phase::Greeter,
            Action::Login | Action::Unlock => Phase::Desktop,
            Action::Lock => Phase::Locked,
            Action::Retry => current.phase,
            Action::Shutdown => Phase::Shutdown,
        };
        self.events.truncate(prefix.len());
        self.events.push(Event {
            ms,
            action,
            phase,
            legacy: false,
        });
        Ok(())
    }

    pub fn sample(&self, manifest: &Manifest, edits: &Edits, ms: f64) -> io::Result<Value> {
        super::sample_replay(manifest, edits, self.replay(ms)?)
    }

    pub(super) fn replay(&self, ms: f64) -> io::Result<Replay<'_>> {
        Ok(Replay {
            events: self.through(ms)?,
            ms,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Replay<'a> {
    pub events: &'a [Event],
    pub ms: f64,
}
