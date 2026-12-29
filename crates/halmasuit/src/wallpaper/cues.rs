//! Visual state belongs to the wallpaper. Hints never affect input, lock
//! acknowledgement, session admission, or which client can present a frame.

use std::collections::BTreeSet;

use super::Phase;

impl Phase {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Boot => "halmasuit.visual.boot",
            Self::Greeter => "halmasuit.visual.greeter",
            Self::Desktop => "halmasuit.visual.desktop",
            Self::Locked => "halmasuit.visual.locked",
            Self::Shutdown => "halmasuit.visual.shutdown",
        }
    }

    pub(super) fn for_event(name: &str) -> Option<Self> {
        [
            Self::Boot,
            Self::Greeter,
            Self::Desktop,
            Self::Locked,
            Self::Shutdown,
        ]
        .into_iter()
        .find(|phase| phase.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub phase: Phase,
    requested: BTreeSet<String>,
    fullscreen: BTreeSet<String>,
}

impl From<Phase> for Appearance {
    fn from(phase: Phase) -> Self {
        Self {
            phase,
            requested: BTreeSet::new(),
            fullscreen: BTreeSet::new(),
        }
    }
}

impl Appearance {
    // Only accept the existing hosted root and names of physical outputs
    // advertised by this compositor. Never forward arbitrary client strings.
    pub fn hosted(app: &str, title: &str, outputs: &[smithay::output::Output]) -> Option<Self> {
        if app != "niri" || title.len() > 4096 {
            return None;
        }
        if title == "niri (hosted locked)" {
            return Some(Phase::Locked.into());
        }
        let suffix = title.strip_prefix("niri (hosted desktop)")?;
        let mut state = Self::from(Phase::Desktop);
        if !suffix.is_empty() {
            for token in suffix.strip_prefix(' ')?.split(' ') {
                let (kind, output) = token.split_once(':')?;
                let head = outputs.iter().find(|o| o.name() == output)?;
                let set = match kind {
                    "requested" => &mut state.requested,
                    "fullscreen" => &mut state.fullscreen,
                    _ => return None,
                };
                if !set.insert(head.name()) {
                    return None;
                }
            }
        }
        Some(state)
    }

    pub fn fullscreen_on(&self, connector: &str) -> bool {
        self.phase == Phase::Desktop && self.fullscreen.contains(connector)
    }

    pub(super) fn changes(&self, next: &Self, mut send: impl FnMut(&str, Option<&str>)) {
        // Diff whole snapshots. Moving a game A -> B must never signal that
        // the last fullscreen window closed and the first one opened again.
        for (old, new, on, off) in [
            (&self.requested, &next.requested, "requested", "released"),
            (&self.fullscreen, &next.fullscreen, "entered", "left"),
        ] {
            for head in old.symmetric_difference(new) {
                let edge = if new.contains(head) { on } else { off };
                send(
                    &format!("halmasuit.output.{head}.fullscreen.{edge}"),
                    Some(head),
                );
            }
            if old.is_empty() != new.is_empty() {
                let (edge, heads) = if old.is_empty() {
                    (on, new)
                } else {
                    (off, old)
                };
                send(
                    &format!("halmasuit.fullscreen.{edge}"),
                    heads.first().map(String::as_str),
                );
            }
        }
        if self.phase != next.phase {
            send(next.phase.name(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(old: &Appearance, new: &Appearance) -> Vec<String> {
        let mut result = Vec::new();
        old.changes(new, |name, _| result.push(name.to_owned()));
        result
    }

    #[test]
    fn only_visible_fullscreen_on_the_selected_desktop_can_request_vrr() {
        let mut desktop = Appearance::from(Phase::Desktop);
        desktop.requested.insert("DP-3".into());
        assert!(!desktop.fullscreen_on("DP-3"));
        desktop.fullscreen.insert("DP-3".into());
        assert!(desktop.fullscreen_on("DP-3"));
        assert!(!desktop.fullscreen_on("DP-2"));
        for phase in [Phase::Locked, Phase::Greeter, Phase::Boot, Phase::Shutdown] {
            desktop.phase = phase;
            assert!(!desktop.fullscreen_on("DP-3"));
        }
    }

    #[test]
    fn moving_between_monitors_keeps_the_desktop_fullscreen() {
        let mut a = Appearance::from(Phase::Desktop);
        a.fullscreen.insert("A".into());
        let mut b = Appearance::from(Phase::Desktop);
        b.fullscreen.insert("B".into());
        assert_eq!(
            names(&a, &b),
            [
                "halmasuit.output.A.fullscreen.left",
                "halmasuit.output.B.fullscreen.entered"
            ]
        );
        b.fullscreen.insert("A".into());
        assert_eq!(names(&a, &b), ["halmasuit.output.B.fullscreen.entered"]);
        assert_eq!(names(&b, &b), Vec::<String>::new());
        assert_eq!(
            names(&b, &Phase::Locked.into()),
            [
                "halmasuit.output.A.fullscreen.left",
                "halmasuit.output.B.fullscreen.left",
                "halmasuit.fullscreen.left",
                "halmasuit.visual.locked"
            ]
        );
    }

    #[test]
    fn cancelled_request_is_not_a_confirmed_transition() {
        let desk = Appearance::from(Phase::Desktop);
        let mut pending = desk.clone();
        pending.requested.insert("A".into());
        assert_eq!(
            names(&desk, &pending),
            [
                "halmasuit.output.A.fullscreen.requested",
                "halmasuit.fullscreen.requested"
            ]
        );
        assert_eq!(
            names(&pending, &desk),
            [
                "halmasuit.output.A.fullscreen.released",
                "halmasuit.fullscreen.released"
            ]
        );
    }

    #[test]
    fn accept_only_known_hints_and_output_names() {
        let root = "niri (hosted desktop)";
        assert!(Appearance::hosted("niri", root, &[]).is_some());
        assert!(Appearance::hosted("other", root, &[]).is_none());
        assert!(
            Appearance::hosted("niri", "niri (hosted desktop) fullscreen:unknown", &[]).is_none()
        );
        assert!(Appearance::hosted("niri", "niri (hosted locked) fullscreen:A", &[]).is_none());
    }
}
