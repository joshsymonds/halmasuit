use super::*;

#[test]
fn native_jobs_keep_dwell_after_the_recording_ends() -> io::Result<()> {
    let mut draft = json!({"journeys":{}});
    let mut status = json!({"scenario":"Fork 1","end_ms":25500,"ms":25495,
        "width":640,"height":360,"heads":1,"hz":100});
    let profile = Snapshot::new(&draft, &status, &json!({"op":"profile","frames":3}))?;
    status["ms"] = json!(30250);
    let capture = Snapshot::new(&draft, &status, &json!({"op":"capture"}))?;
    draft["journeys"] = Value::Null;
    assert_eq!(profile.draft["journeys"], json!({}));
    status["scenario"] = json!("Main");
    assert_eq!(profile.state["scenario"], "Fork 1");
    assert_eq!(profile.state["end_ms"], 25500);
    assert_eq!(json!(profile.ms(2)), 25515.);
    assert_eq!(json!(capture.ms(0)), 30250.);
    assert!(Snapshot::new(&json!({}), &status, &json!({"op":"capture"})).is_err());
    Ok(())
}

#[test]
fn sweep_range_is_bounded_and_includes_decimal_endpoint() -> io::Result<()> {
    let manifest = serde_json::from_str(super::super::MANIFEST)?;
    let range = |cmd: &Value| range(&manifest, "speed", cmd);
    let values = range(&json!({"min":0.1,"max":0.3,"step":0.1}))?;
    assert_eq!(values, [json!(0.1), json!(0.2), json!(0.3)]);
    for step in [0., -1., 0.001] {
        assert!(range(&json!({"min":0,"max":1,"step":step})).is_err());
    }
    Ok(())
}

#[test]
fn replay_uses_original_source_layout_clock_and_nondefault_sweep_value() -> io::Result<()> {
    let mut draft = json!({"nativeTurns":false,"assets":{"local":{"text":"unsaved"}},
        "controls":{"hexrain":{"base":{},"phases":{}}}});
    let mut status = json!({"scenario":"Main","end_ms":24000,"revision":17,"ms":8500,"width":640,"height":360,
        "heads":2,"hz":120,"active":"hexrain","asset_id":"hexrain"});
    let cmd = json!({"op":"sweep","key":"frontSunCount","min":4,"max":6,
        "step":1,"frames":4,"warmup":0});
    let snapshot = Snapshot::new(&draft, &status, &cmd)?;
    draft["assets"]["local"]["text"] = json!("changed");
    status["heads"] = json!(1);
    status["scenario"] = json!("Fork 1");
    let (point, state) = snapshot.replay(1, 3)?;
    assert_eq!(point["controls"]["hexrain"]["base"]["frontSunCount"], 5);
    assert_eq!(point["assets"]["local"]["text"], "unsaved");
    assert_eq!(point["nativeTurns"], false);
    assert_eq!(state["heads"], 2);
    assert_eq!(state["scenario"], "Main");
    assert_eq!(state["end_ms"], 24000);
    assert_eq!(state["ms"], 8525.);
    assert!(snapshot.replay(3, 0).is_err());
    assert!(snapshot.replay(0, 4).is_err());
    Ok(())
}

#[test]
fn missing_timer_preserves_wall_index() {
    let mut samples = Samples::default();
    samples.push(
        7,
        &Timing {
            submit_ns: 2,
            wall_ns: 5,
            gl_elapsed_ns: None,
            disjoint: false,
        },
    );
    let result = samples.report(120);
    assert!(result["gpu"].is_null());
    assert_eq!(result["wall"]["slowest_index"], 7);
}

fn finish(jobs: &mut Jobs) -> Value {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    loop {
        if let Some(report) = jobs.poll() {
            return report;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn compare_runs_without_egl_and_reports_once() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let before = dir.path().join("before.png");
    let after = dir.path().join("after.png");
    let mut image = image::RgbaImage::new(2, 2);
    image.save(&before).map_err(io::Error::other)?;
    image.put_pixel(1, 1, image::Rgba([1, 2, 3, 4]));
    image.save(&after).map_err(io::Error::other)?;
    let mut jobs = Jobs::default();
    let cmd = json!({"op":"compare","before":before,"after":after});
    jobs.start(&Value::Null, &json!({"revision":5}), &cmd)?;
    assert!(jobs.busy());
    assert!(!jobs.blocks_scene());
    assert!(jobs.start(&Value::Null, &Value::Null, &cmd).is_err());
    let report = finish(&mut jobs);
    assert_eq!(report["revision"], 5);
    assert_eq!(report["changed_pixels"], 1);
    assert_eq!(report["sum_absolute_rgba"], 10);
    assert!(!jobs.busy());
    assert!(jobs.poll().is_none());
    Ok(())
}

#[test]
fn cancellation_preserves_previous_profile() -> io::Result<()> {
    let state = json!({"ms":24000,"width":640,"height":360,"heads":2,"hz":120});
    let snapshot = Snapshot::new(
        &json!({"nativeTurns":false}),
        &state,
        &json!({"op":"profile"}),
    )?;
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let (send, recv) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        recv.recv().map_err(io::Error::other)?;
        check(&flag)?;
        Ok((json!({}), None))
    });
    let mut jobs = Jobs {
        current: Some(Running {
            preparing: Arc::default(),
            header: json!({}),
            handle,
            cancel,
        }),
        last: Some(snapshot),
    };
    assert!(jobs.poll().is_none());
    jobs.cancel();
    send.send(()).map_err(io::Error::other)?;
    assert_eq!(finish(&mut jobs)["cancelled"], true);
    let (draft, replay, _) = jobs.replay(0, 1)?;
    assert_eq!(draft["nativeTurns"], false);
    assert_eq!(replay["ms"], 24000.);
    Ok(())
}

fn tracked_stamp(snapshot: &mut Snapshot) -> io::Result<(&String, &mut MediaStamp)> {
    snapshot
        .media
        .files
        .iter_mut()
        .map(|(path, input)| (path, &mut input.original))
        .next()
        .ok_or_else(|| io::Error::other("missing clip"))
}

fn tracked_clip(path: &std::path::Path) -> io::Result<Snapshot> {
    let draft = json!({"phases":[{"type":"video","source":"clip"}],"assets":{
        "clip":{"type":"video","path":path},
        "unused":{"type":"image","path":"missing.png"}
    }});
    let state = json!({"ms":0,"width":640,"height":360,"heads":1,"hz":60});
    let mut snapshot = Snapshot::new(&draft, &state, &json!({"op":"profile"}))?;
    snapshot.track_media(&AtomicBool::new(false))?;
    snapshot.replay(0, 0)?;
    Ok(snapshot)
}

#[test]
fn replay_rejects_replaced_media_but_ignores_unused_assets() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let clip = dir.path().join("clip");
    std::fs::write(&clip, b"")?;
    let mut snapshot = tracked_clip(&clip)?;
    tempfile::NamedTempFile::new_in(dir.path())?.persist(&clip)?;

    // Model replacement within a single filesystem tick so only the inode differs.
    let (path, original) = tracked_stamp(&mut snapshot)?;
    let replacement = stamp(path)?;
    assert_eq!(original.device, replacement.device);
    assert_ne!(original.inode, replacement.inode);
    original.changed = replacement.changed;
    assert!(snapshot.replay(0, 0).is_err());
    Ok(())
}

#[test]
fn replay_keeps_sampled_bytes_even_when_the_filesystem_stamp_repeats() -> io::Result<()> {
    let clip = tempfile::NamedTempFile::new()?;
    std::fs::write(clip.path(), b"red")?;
    let mut snapshot = tracked_clip(clip.path())?;
    std::fs::write(clip.path(), b"blu")?;
    // Model a dirty shared page rewritten within one timestamp.
    let (path, original) = tracked_stamp(&mut snapshot)?;
    original.changed = stamp(path)?.changed;
    let mut frame = snapshot.selected(0)?;
    assert_eq!(std::fs::read(frame.pin(clip.path())?)?, b"red");
    Ok(())
}

#[test]
fn replay_rejects_ctime_change_on_same_inode() -> io::Result<()> {
    let clip = tempfile::NamedTempFile::new()?;
    let mut snapshot = tracked_clip(clip.path())?;
    // Age the recorded stamp without waiting for the filesystem clock.
    let (_, original) = tracked_stamp(&mut snapshot)?;
    original.changed.0 -= 1;
    assert!(snapshot.replay(0, 0).is_err());
    Ok(())
}

#[test]
fn dispatch_freezes_visible_input_before_worker_planning() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("displayed.png");
    std::fs::write(&path, b"old")?;
    let draft = json!({"phases":[{"type":"image","source":"image"}],
        "assets":{"image":{"type":"image","path":path}}});
    let status = json!({"width":32,"height":24,"heads":1,"hz":60,"ms":0,"frame":1});
    let mut snapshot = Snapshot::new(&draft, &status, &json!({"op":"capture"}))?;
    tempfile::NamedTempFile::new_in(dir.path())?.persist(&path)?;
    assert!(
        snapshot
            .track_media(&AtomicBool::new(false))
            .and_then(|()| snapshot.verify_media())
            .is_err()
    );
    Ok(())
}

#[test]
fn decoder_reads_pinned_input_even_during_symlink_retarget() -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let red = dir.path().join("red");
    let blue = dir.path().join("blue");
    let link = dir.path().join("current");
    std::fs::write(&red, b"red")?;
    std::fs::write(&blue, b"blue")?;
    symlink(&red, &link)?;
    let mut run = tracked_clip(&link)?;
    let mut replay = run.selected(0)?;
    std::fs::remove_file(&link)?;
    symlink(&blue, &link)?;
    assert!(replay.verify().is_err());
    assert_eq!(std::fs::read(run.media.pin(&link)?)?, b"red");
    assert_eq!(std::fs::read(replay.pin(&link)?)?, b"red");
    std::fs::remove_file(&link)?;
    symlink(&red, &link)?;
    run.verify_media()
}

#[test]
fn disk_shader_changes_only_invalidate_contributing_frames() -> io::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let draft = json!({"phases":[{"type":"shader","source":"sky"},{"type":"solid","effect":"cut"}],
        "assets":{"sky":{"type":"shader","path":file.path(),"text":null}}});
    let status = json!({"width":32,"height":24,"heads":1,"hz":100,"ms":2990});
    let mut run = Snapshot::new(&draft, &status, &json!({"op":"profile","frames":2}))?;
    run.track_media(&AtomicBool::new(false))?;
    let held = run.selected(0)?;
    std::fs::remove_file(file.path())?;
    assert!(held.verify().is_err());
    assert!(run.replay(0, 0).is_err());
    run.replay(0, 1)?;
    Ok(())
}

#[test]
fn attached_sweep_uses_manifest_units_defaults_and_bounds() -> io::Result<()> {
    let status = json!({"active":"hexrain","asset_id":"hexrain","width":640,"height":360,"heads":1,"hz":60,"ms":0});
    let points = |cmd: &Value| Snapshot::new(&json!({}), &status, cmd).map(|s| s.values);
    let command = |s: &str| {
        super::super::commands::parse(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    };
    assert_eq!(
        points(&command("sweep tiltMax 4deg..8deg --step 2deg")?)?,
        [
            json!(4_f64.to_radians()),
            json!(6_f64.to_radians()),
            json!(8_f64.to_radians())
        ]
    );
    assert_eq!(
        points(&command("sweep frontSunCount 0..2")?)?,
        [json!(0), json!(1), json!(2)]
    );
    for (key, max, step) in [
        ("frontSunCount", 11, json!(20)),
        ("frontSunCount", 1, json!(1.5)),
        ("missing", 1, json!(1)),
        ("speed", 1, Value::Null),
    ] {
        assert!(points(&json!({"op":"sweep","key":key,"min":0,"max":max,"step":step})).is_err());
    }
    Ok(())
}

#[test]
fn attached_sweep_uses_active_shader_step_and_unit() -> io::Result<()> {
    let manifest = json!({"version":1,"transition":{"default":{"duration_ms":400,
        "delay_ms":0,"easing":"linear"},"max_ms":5000,"easings":["linear"]},
        "controls":{"lights":{"binding":"uniform.count","type":"integer","default":2,
        "min":0,"max":10,"step":2,"unit":"px","animatable":true}}});
    let draft = json!({"assets":{"local":{"type":"shader","text":"uniform int count;",
        "manifest":manifest}},"controls":{}});
    let status = json!({"active":"local","asset_id":"local","width":640,"height":360,"heads":1,"hz":60,"ms":0});
    let cmd = json!({"op":"sweep","key":"lights","min":"2px","max":6});
    let snapshot = Snapshot::new(&draft, &status, &cmd)?;
    assert_eq!(snapshot.values, [json!(2), json!(4), json!(6)]);
    assert_eq!(snapshot.point(1)?["controls"]["local"]["base"]["lights"], 4);
    let mut draft = snapshot.point(1)?;
    project::edit(
        &mut draft,
        "local",
        &json!({"op":"set","phase":"desktop",
        "key":"lights","value":9,"duration_ms":0}),
    )?;
    let mut status = status;
    status["asset_id"] = Value::Null;
    assert!(Snapshot::new(&draft, &status, &cmd).is_err());
    status["asset_id"] = json!("local");
    status["ms"] = json!(10000);
    let mut cmd = cmd;
    cmd["phase"] = json!("desktop");
    let snapshot = Snapshot::new(&draft, &status, &cmd)?;
    for (i, value) in snapshot.values.iter().enumerate() {
        let (point, _) = snapshot.replay(i, 0)?;
        let edits = &point["controls"]["local"];
        assert_eq!(edits["base"]["lights"], 4);
        let target = &edits["phases"]["desktop"]["lights"];
        assert_eq!(target["duration_ms"], 0);
        assert_eq!(&target["value"], value);
    }
    Ok(())
}

#[test]
fn custom_integer_checks_integrality_in_storage_units() -> io::Result<()> {
    let manifest = json!({"version":1,"transition":{"default":{"duration_ms":400,
        "delay_ms":0,"easing":"linear"},"max_ms":5000,"easings":["linear"]},
        "controls":{"angle":{"binding":"uniform.angle","type":"integer","default":0,
        "min":0,"max":10,"step":1,"unit":"rad","animatable":false,"phaseDefaults":{}}}});
    let mut draft = json!({"assets":{"local":{"type":"shader","text":"uniform int angle;",
        "manifest":manifest}},"controls":{}});
    let set = |value: &str| json!({"op":"set","key":"angle","value":value});
    assert_eq!(
        project::edit(&mut draft, "local", &set("3rad"))?["value"],
        3
    );
    assert!(project::edit(&mut draft, "local", &set("3deg")).is_err());
    Ok(())
}

#[test]
fn same_stamp_worker_uses_dispatched_bytes() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("displayed.png");
    std::fs::write(&path, b"red")?;
    let draft = json!({"phases":[{"type":"image","source":"image"}],
        "assets":{"image":{"type":"image","path":path}}});
    let status = json!({"width":32,"height":24,"heads":1,"hz":60,"ms":0,"frame":1});
    let mut displayed = Inputs::default();
    let live = displayed.pin(&path)?;
    assert_eq!(std::fs::read(live)?, b"red");
    let mut snapshot =
        Snapshot::with_inputs(&draft, &status, &json!({"op":"capture"}), &mut displayed)?;
    std::fs::write(&path, b"blu")?;
    let (key, original) = tracked_stamp(&mut snapshot)?;
    original.changed = stamp(key)?.changed;
    snapshot.track_media(&AtomicBool::new(false))?;
    assert_eq!(std::fs::read(snapshot.media.pin(&path)?)?, b"red");
    Ok(())
}

#[test]
fn same_stamp_export_uses_dispatched_fallback() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let clip = dir.path().join("clip.mp4");
    let still = dir.path().join("fallback.png");
    let dest = dir.path().join("export");
    std::fs::write(&clip, b"clip")?;
    let save = |color| {
        image::RgbaImage::from_pixel(1, 1, image::Rgba(color))
            .save(&still)
            .map_err(io::Error::other)
    };
    save([255, 0, 0, 255])?;
    let red = std::fs::read(&still)?;
    let draft = json!({"phases":super::super::PHASES.map(|cue| json!({
        "cue":cue,"type":"video","source":"clip","effect":"auto","ms":800})),
        "assets":{"clip":{"type":"video","path":clip,"fallback":"still"},
            "still":{"type":"image","path":still}}});
    let mut inputs = Inputs::for_export(&draft, &mut Inputs::default())?;
    inputs.freeze(&AtomicBool::new(false))?;
    save([0, 0, 255, 255])?;
    assert_eq!(red.len(), std::fs::read(&still)?.len());
    let key = still.to_str().unwrap();
    inputs.files.get_mut(key).unwrap().original.changed = stamp(key)?.changed;
    export::write_pinned(&draft, &dest, &AtomicBool::new(false), &inputs)?;
    assert_eq!(std::fs::read(dest.join("fallback.png"))?, red);
    Ok(())
}

#[test]
fn live_preparation_yields_and_shares_only_with_its_own_generation() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input");
    let key = path.to_str().unwrap();
    std::fs::write(&path, b"red")?;
    let mut live = Inputs::default();
    live.use_live_loader();
    let cell = live.reserve(key)?.frozen.clone();
    // Hold the writer to force overlap without racing the filesystem.
    let guard = cell.writer.lock().unwrap();
    assert_eq!(
        live.pin(&path).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let draft = json!({"phases":[{"type":"image","source":"still"}],
        "assets":{"still":{"type":"image","path":path}}});
    let mut jobs = Jobs::default();
    jobs.start_with_inputs(
        &draft,
        &json!({"revision":3}),
        &json!({"op":"export","path":dir.path().join("out")}),
        &mut live,
    )?;
    assert!(jobs.preparing());
    jobs.cancel();
    assert_eq!(finish(&mut jobs)["cancelled"], true);
    assert!(!dir.path().join("out").exists());
    assert!(cell.bytes.get().is_none());
    drop(guard);

    let mut held = Inputs::for_export(&draft, &mut live)?;
    held.freeze(&AtomicBool::new(false))?;
    assert_eq!(live.pin(&path)?, held.pin(&path)?);
    assert_eq!(std::fs::read(live.pin(&path)?)?, b"red");

    // A reload starts a fresh generation even for an identical path and
    // stamp. Existing consumers retain the original copy until released.
    std::fs::write(&path, b"blu")?;
    held.files.get_mut(key).unwrap().original.changed = stamp(key)?.changed;
    live = Inputs::default();
    assert_eq!(std::fs::read(live.pin(&path)?)?, b"blu");
    assert_eq!(std::fs::read(held.pin(&path)?)?, b"red");
    assert_ne!(live.pin(&path)?, held.pin(&path)?);
    Ok(())
}

#[test]
fn cancelled_planning_stops_before_missing_media() -> io::Result<()> {
    let mut snapshot = Snapshot::new(
        &json!({"phases":[{"type":"image","source":"missing"}],
            "assets":{"missing":{"path":"missing.png"}}}),
        &json!({"ms":0,"width":640,"height":360,"heads":1,"hz":100}),
        &json!({"op":"profile","frames":3}),
    )?;
    let error = snapshot.track_media(&AtomicBool::new(true)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    Ok(())
}

#[test]
fn replay_reuses_history_from_media_planning() -> io::Result<()> {
    let mut events = vec![
        json!({"action":"boot","ms":0}),
        json!({"action":"show_greeter","ms":3000}),
    ];
    events.extend((4000..5000).map(|ms| json!({"action":"retry","ms":ms})));
    events.push(json!({"action":"login","ms":9000}));
    let draft = json!({"phases":[{"type":"solid","a":"#112233"}],
        "journeys":{"selected":"Main","paths":[{"name":"Main","events":events,
            "cursor_ms":0,"end_ms":10000}]}});
    let mut snapshot = Snapshot::new(
        &draft,
        &json!({"ms":0,"width":32,"height":24,"heads":1,"hz":60}),
        &json!({"op":"profile","frames":120}),
    )?;
    let flag = AtomicBool::new(false);
    snapshot.track_media(&flag)?;
    // Any second attempt to parse the journey would fail. Exercise the
    // actual preflight and timed drawing paths as well as replay selection.
    snapshot.draft["journeys"] = json!({});
    snapshot.selected(2)?;
    let mut offline = timer::Offline::new()?;
    let history = snapshot.history()?;
    for index in [0, 119] {
        let ms = snapshot.ms(index);
        offline
            .scene
            .wait_for_video(&snapshot.draft, ms, snapshot.layout, &flag, history)?;
        offline.sample(&snapshot.draft, ms, snapshot.layout, history)?;
    }
    Ok(())
}

#[test]
fn planning_observes_cancellation_between_samples() -> io::Result<()> {
    let snapshot = Snapshot::new(
        &json!({"phases":[{"type":"image","source":"still"}],"assets":{"still":{"path":"still.png"}}}),
        &json!({"ms":0,"width":640,"height":360,"heads":1,"hz":100}),
        &json!({"op":"profile","frames":65535}),
    )?;
    let cancel = AtomicBool::new(false);
    let mut indices = (0..snapshot.frames).inspect(|&i| {
        if i == 1 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    let error = snapshot.paths(&mut indices, &cancel).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(indices.next(), Some(2));
    Ok(())
}
