use super::*;

#[test]
fn sweep_range_is_bounded_and_includes_decimal_endpoint() -> io::Result<()> {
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
    let mut status = json!({"revision":17,"ms":8500,"width":640,"height":360,
        "heads":2,"hz":120,"active":"hexrain"});
    let cmd = json!({"op":"sweep","key":"frontSunCount","min":4,"max":6,
        "step":1,"frames":4,"warmup":0});
    let snapshot = Snapshot::new(&draft, &status, &cmd)?;
    draft["assets"]["local"]["text"] = json!("changed");
    status["heads"] = json!(1);
    let (point, state) = snapshot.replay(1, 3)?;
    assert_eq!(point["controls"]["hexrain"]["base"]["frontSunCount"], 5);
    assert_eq!(point["assets"]["local"]["text"], "unsaved");
    assert_eq!(point["nativeTurns"], false);
    assert_eq!(state["heads"], 2);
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
    let (draft, replay) = jobs.replay(0, 1)?;
    assert_eq!(draft["nativeTurns"], false);
    assert_eq!(replay["ms"], 24000.);
    Ok(())
}

#[test]
fn replay_rejects_replaced_media_but_ignores_unused_assets() -> io::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let draft = json!({"phases":[{"type":"video","source":"clip"}],"assets":{
        "clip":{"type":"video","path":file.path()},
        "unused":{"type":"image","path":"missing.png"}
    }});
    let state = json!({"ms":0,"width":640,"height":360,"heads":1,"hz":60});
    let mut snapshot = Snapshot::new(&draft, &state, &json!({"op":"profile"}))?;
    snapshot.track_media()?;
    snapshot.replay(0, 0)?;
    std::fs::write(file.path(), b"changed")?;
    assert!(snapshot.replay(0, 0).is_err());
    Ok(())
}
