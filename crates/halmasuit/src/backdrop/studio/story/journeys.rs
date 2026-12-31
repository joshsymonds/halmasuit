//! Simulated journeys. All times are local to one disposable history.
use super::super::MANIFEST;
use super::history::{Action, Event, History, Prompt};
use super::tests::linear;
use super::{Edits, Schedule, io, json};
use crate::wallpaper::Phase;

fn journey(events: &[(f64, Action)]) -> io::Result<History> {
    let mut history = History::new();
    for &(ms, action) in events {
        history.record(ms, action)?;
    }
    Ok(history)
}

#[test]
fn prompts_and_same_time_retries_stay_with_their_visit() -> io::Result<()> {
    let history = journey(&[
        (125., Action::ShowLuks),
        (125., Action::Retry),
        (125., Action::Retry),
        (500., Action::UnlockDisk),
        (550., Action::Retry),
        (550., Action::Retry),
        (550., Action::Login),
        (551., Action::Lock),
        (552., Action::Retry),
        (552., Action::Unlock),
        (553., Action::Logout),
        (554., Action::Login),
    ])?;
    let events = history.events();
    assert_eq!(history.through(124.99)?.len(), 1);
    assert_eq!(history.through(125.)?, &events[..4]);
    assert_eq!(events[1].action, Action::ShowLuks);
    assert_eq!(events[2].action, Action::Retry);
    assert_eq!(events[3].prompt(), Some(Prompt::Luks));
    assert_eq!(events[3].phase, Phase::Boot);
    assert_eq!(events[6].prompt(), Some(Prompt::Login));
    assert_eq!(events[9].prompt(), Some(Prompt::Unlock));
    assert_eq!(events[10].prompt(), None);
    assert_eq!(events[11].prompt(), Some(Prompt::Login));
    assert_eq!(
        events.iter().filter_map(Event::visit).collect::<Vec<_>>(),
        [
            Phase::Boot,
            Phase::Greeter,
            Phase::Desktop,
            Phase::Locked,
            Phase::Desktop,
            Phase::Greeter,
            Phase::Desktop
        ]
    );
    Ok(())
}

#[test]
fn invalid_branches_are_atomic_and_shutdown_is_terminal() -> io::Result<()> {
    let mut history = journey(&[
        (10., Action::ShowGreeter),
        (20., Action::Login),
        (30., Action::Shutdown),
    ])?;
    let original = history.events().to_vec();
    assert!(history.through(f64::INFINITY).is_err());
    for (ms, action) in [
        (-1., Action::ShowGreeter),
        (f64::NAN, Action::ShowGreeter),
        (0., Action::Retry),
        (0., Action::UnlockDisk),
        (10., Action::Unlock),
        (20., Action::Retry),
        (30., Action::Logout),
    ] {
        assert!(history.record(ms, action).is_err());
        assert_eq!(history.events(), original);
    }
    assert_eq!(history.events()[3].actions(), []);
    history.record(10., Action::Retry)?;
    assert_eq!(&history.events()[..2], &original[..2]);
    assert_eq!(history.events()[2].action, Action::Retry);
    assert_eq!(history.events().len(), 3);
    history.record(10., Action::Login)?;
    history.record(11., Action::Lock)?;
    assert!(history.record(12., Action::Login).is_err());
    Ok(())
}

#[test]
fn long_desktop_and_interrupted_lock_cycles_seek_in_any_order() -> io::Result<()> {
    let history = journey(&[
        (3000., Action::ShowGreeter),
        (6000., Action::Login),
        (100_000., Action::Lock),
        (100_750., Action::Unlock),
        (101_125., Action::Lock),
        (101_500., Action::Unlock),
        (101_875., Action::Shutdown),
    ])?;
    let manifest = serde_json::from_str(MANIFEST)?;
    let edits = Edits::default();
    for (ms, expected) in [
        (103_675., 0.),
        (101_500., 2.75),
        (90_000., 3.),
        (101_125., 2.875),
        (100_750., 2.75),
    ] {
        let frame = history.sample(&manifest, &edits, ms)?;
        assert_eq!(frame["stage"], expected, "at {ms} ms");
    }
    let mid = history.sample(&manifest, &edits, 102_775.)?;
    assert_eq!(mid["stage"], 2.875);
    assert_eq!(mid["shutdown_progress"], 0.5);
    let authored = serde_json::from_value(json!({"base":{},"phases":{
        "shutdown":{"stage":linear(1., 1000, 0)}
    }}))?;
    let frame = history.sample(&manifest, &authored, 102_375.)?;
    assert_eq!(frame["stage"], 1.9375);
    assert!(frame.get("shutdown_progress").is_none());
    Ok(())
}

#[test]
fn retries_do_not_cancel_delayed_turns_or_restart_motion() -> io::Result<()> {
    let history = journey(&[
        (3000., Action::ShowGreeter),
        (3250., Action::Retry),
        (3750., Action::Retry),
    ])?;
    let manifest = serde_json::from_str(MANIFEST)?;
    let edits = serde_json::from_value(json!({"base":{},"phases":{
        "greeter":{"stage":linear(3., 1000, 500)}
    }}))?;
    assert_eq!(history.sample(&manifest, &edits, 4000.)?["stage"], 2.);
    Ok(())
}

#[test]
fn retimed_draft_cues_keep_their_actual_starts() -> io::Result<()> {
    let schedule = Schedule([0, 1500, 3500, 6750, 12000, 16000, 17500, 24000]);
    let history = History::legacy(schedule)?;
    for (event, start) in history.events().iter().zip(schedule.0) {
        assert_eq!(event.ms.to_bits(), f64::from(start).to_bits());
    }
    let manifest = serde_json::from_str(MANIFEST)?;
    let edits = Edits::default();
    for (ms, expected) in [(18400., 2.5), (5000., 1.5), (8250., 2.5), (24000., 0.)] {
        let frame = history.sample(&manifest, &edits, ms)?;
        assert_eq!(frame["stage"], expected);
    }
    Ok(())
}

#[test]
fn unbound_luks_keeps_boot_moving_except_in_legacy_drafts() -> io::Result<()> {
    let history = journey(&[
        (3000., Action::ShowLuks),
        (3100., Action::Retry),
        (5000., Action::UnlockDisk),
    ])?;
    let manifest = serde_json::from_str(MANIFEST)?;
    let mut edits: Edits = serde_json::from_value(json!({"base":{},"phases":{
        "boot":{"stage":linear(3.,6000,0)}
    }}))?;
    let legacy = History::legacy(super::DEFAULT)?;
    assert_eq!(legacy.sample(&manifest, &edits, 4500.)?["stage"], 1.);
    assert_eq!(history.sample(&manifest, &edits, 4500.)?["stage"], 2.25);
    edits.phases.insert(
        "luks".into(),
        serde_json::from_value(json!({
            "stage":linear(0.,1000,1000)
        }))?,
    );
    for ms in [3000., 4000., 4500., 5000., 6000.] {
        assert_eq!(
            legacy.sample(&manifest, &edits, ms)?,
            history.sample(&manifest, &edits, ms)?
        );
    }
    Ok(())
}

#[test]
fn branching_a_draft_keeps_imported_cues_and_resumes_desktop_on_unlock() -> io::Result<()> {
    let mut history = History::legacy(super::DEFAULT)?;
    let manifest = serde_json::from_str(MANIFEST)?;
    let edits = serde_json::from_value(json!({"base":{},"phases":{
        "boot":{"stage":linear(3.,6000,0)},
        "desktop":{"stage":linear(1.,0,0)}
    }}))?;
    let luks = history.sample(&manifest, &edits, 4500.)?;
    assert_eq!(luks["stage"], 1.);
    assert_eq!(history.sample(&manifest, &edits, 19000.)?["stage"], 3.);

    history.record(12000., Action::Lock)?;
    history.record(15000., Action::Unlock)?;
    assert_eq!(history.sample(&manifest, &edits, 4500.)?, luks);
    assert_eq!(history.sample(&manifest, &edits, 19000.)?["stage"], 1.);
    Ok(())
}

#[test]
fn tied_visits_apply_in_order_and_branching_replaces_future_turns() -> io::Result<()> {
    let mut history = journey(&[
        (3000., Action::ShowGreeter),
        (6000., Action::Login),
        (6500., Action::Lock),
        (6500., Action::Unlock),
        (7000., Action::Logout),
    ])?;
    let manifest = serde_json::from_str(MANIFEST)?;
    let mut controls = json!({"base":{},"phases":{
        "desktop":{"stage":linear(3.,1000,0)},
        "lock":{"stage":linear(1.,0,0)},
        "greeter":{"stage":linear(2.,0,0)}
    }});
    let edits = serde_json::from_value(controls.clone())?;
    let frame = |history: &History, ms| history.sample(&manifest, &edits, ms);
    // Lock steps immediately, then Unlock starts from it toward Desktop.
    assert_eq!(frame(&history, 6500.)?["stage"], 1.);
    assert_eq!(frame(&history, 6750.)?["stage"], 1.5);
    controls["phases"]["unlock"] = json!({"stage":linear(0.,0,0)});
    let authored = serde_json::from_value(controls)?;
    assert_eq!(history.sample(&manifest, &authored, 6750.)?["stage"], 0.);
    assert_eq!(frame(&history, 7500.)?["stage"], 2.);
    let past = frame(&history, 6400.)?;
    history.record(6750., Action::Lock)?;
    assert_eq!(frame(&history, 6400.)?, past);
    assert_eq!(frame(&history, 7500.)?["stage"], 1.);
    Ok(())
}
