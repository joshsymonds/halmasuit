use super::super::media::encode;
use super::super::story::history::Action;
use super::*;
use crate::studio_gl::preview_renderer;
use serde_json::json;

fn shader_draft() -> Value {
    json!({
        "phases":[{"type":"shader","source":"sky"},
                  {"type":"solid","a":"#113355","effect":"crossfade","ms":1000}],
        "assets":{"sky":{"type":"shader",
            "text":"uniform float brightness; void mainImage(out vec4 c, in vec2 p) { c=vec4(brightness); }",
            "manifest":{"version":1,
                "transition":{"default":{"duration_ms":0,"delay_ms":0,"easing":"linear"},
                              "max_ms":2000,"easings":["linear"]},
                "controls":{"level":{"type":"float","binding":"uniform.brightness",
                                     "default":0.0,"min":0,"max":1,"step":0.1,"animatable":true}}
            }}},
        "controls":{"sky":{"base":{},"phases":{"luks":{"level":{
            "value":1.0,"duration_ms":1000,"delay_ms":0,"easing":"linear"
        }}}}}
    })
}

#[test]
fn front_frame_keeps_its_sources_and_samples_until_replaced() -> io::Result<()> {
    let mut scene = Scene::new(preview_renderer()?)?;
    let mut draft = shader_draft();
    let layout = [32, 24, 2];
    scene.draw(&draft, 3000., layout, true)?;
    assert_eq!(scene.rendered_source(), "sky");
    scene.draw(&draft, 3500., layout, true)?;
    assert_eq!(scene.rendered_source(), json!(["sky", "solid"]));
    assert_eq!(scene.sampled(), json!({"sky":{"level":0.5}}));
    draft["assets"]["ground"] = draft["assets"]["sky"].clone();
    draft["controls"]["ground"] = draft["controls"]["sky"].clone();
    draft["phases"][0]["source"] = json!("ground");
    draft["phases"][1]["a"] = json!("invalid");
    let error = scene.draw(&draft, 3750., layout, true).unwrap_err();
    assert_eq!(error.to_string(), "expected #RRGGBB");
    assert_eq!(scene.rendered_source(), json!(["sky", "solid"]));
    assert_eq!(scene.sampled(), json!({"sky":{"level":0.5}}));
    scene.draw(&shader_draft(), 4000., layout, true)?;
    assert_eq!(scene.rendered_source(), "solid");
    assert_eq!(scene.sampled(), json!({}));
    Ok(())
}

#[test]
fn blended_shaders_report_both_control_objects() -> io::Result<()> {
    let mut draft = shader_draft();
    draft["assets"]["ground"] = draft["assets"]["sky"].clone();
    draft["controls"]["ground"] = json!({"base":{"level":0.25},"phases":{}});
    draft["phases"][1] = json!({"type":"shader","source":"ground","effect":"wipe","ms":1000});
    let mut scene = Scene::new(preview_renderer()?)?;
    scene.draw(&draft, 3500., [32, 24, 2], true)?;
    assert_eq!(scene.rendered_source(), json!(["sky", "ground"]));
    assert_eq!(
        scene.sampled(),
        json!({"sky":{"level":0.5},"ground":{"level":0.25}})
    );
    Ok(())
}

#[test]
fn export_checks_linked_uniforms() -> io::Result<()> {
    let mut draft = shader_draft();
    draft["phases"] = json!(vec![draft["phases"][0].clone(); 7]);
    validate_shader(&draft)?;
    draft["assets"]["sky"]["text"] =
        json!("uniform float brightness; void mainImage(out vec4 c, in vec2 p) { c=vec4(1.0); }");
    assert!(
        validate_shader(&draft)
            .unwrap_err()
            .to_string()
            .contains("brightness")
    );
    Ok(())
}

fn write_media(path: &Path, kind: &str, color: &str, rgb: [u8; 3]) -> io::Result<()> {
    if kind == "image" {
        image::RgbImage::from_pixel(32, 24, image::Rgb(rgb))
            .save(path)
            .map_err(io::Error::other)?;
    } else {
        let pattern = format!("color={color}:size=32x24:rate=1:duration=1");
        encode(path, &pattern, false)?;
    }
    Ok(())
}

fn check_capture(scene: &mut Scene, capture: &Path, rgb: [u8; 3]) -> io::Result<()> {
    scene.capture(capture)?;
    let pixels = image::open(capture).map_err(io::Error::other)?.into_rgb8();
    let actual = pixels.get_pixel(10, 10).0;
    for (got, expected) in actual.into_iter().zip(rgb) {
        // Allow for the video codec's RGB/YUV round trip.
        assert!(got.abs_diff(expected) < 15, "{actual:?}");
    }
    Ok(())
}

fn video_textures(scene: &Scene) -> Vec<u32> {
    let mut ids: Vec<_> = scene
        .main
        .sources
        .values()
        .flatten()
        .filter_map(|cached| match &cached.source {
            Source::Video(_, texture) => Some(texture.tex_id()),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    ids
}

#[test]
fn overlapping_runs_reuse_only_active_video_textures() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runs.mkv");
    encode(&path, "testsrc=size=32x24:rate=12:duration=6", false)?;
    let draft = json!({
        "phases":[{"type":"video","source":"clip"},
                  {"type":"solid","a":"#113355","effect":"crossfade","ms":10000},
                  {"type":"video","source":"clip","effect":"crossfade","ms":10000},
                  {"type":"hold"},{"type":"hold"}],
        "assets":{"clip":{"path":path}}
    });
    let mut scene = Scene::new(preview_renderer()?)?;
    let layout = [32, 24, 1];
    scene.draw(&draft, 5500., layout, true)?;
    let reference = scene.readback()?;
    let ids = video_textures(&scene);
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    for ms in [5508., 5516.] {
        scene.draw(&draft, ms, layout, false)?;
        assert_eq!(video_textures(&scene), ids);
    }
    scene.draw(&draft, 4999., layout, true)?;
    let remaining = video_textures(&scene);
    assert_eq!(remaining.len(), 1);

    // Shift both transitions by sixteen complete loops. The old run
    // keeps playing while the new one starts at the actual Greeter cue.
    let mut history = History::new();
    history.record(99_000., Action::ShowLuks)?;
    for i in 1..=8 {
        history.record(99_000. + f64::from(i), Action::Retry)?;
    }
    history.record(101_000., Action::UnlockDisk)?;
    scene
        .main
        .draw_history(&mut scene.gpu, &draft, &history, 101_500., layout, true)?;
    assert_eq!(video_textures(&scene).len(), 2);
    assert_eq!(scene.readback()?, reference);
    Ok(())
}

#[test]
fn mixed_custom_shader_replays_desktop_controls_on_unlock() -> io::Result<()> {
    let mut history = History::new();
    history.record(500., Action::ShowGreeter)?;
    history.record(700., Action::Login)?;
    history.record(1200., Action::Lock)?;
    history.record(90_000., Action::Retry)?;
    history.record(99_000., Action::Unlock)?;
    let mut draft = shader_draft();
    draft["controls"]["sky"]["phases"]["desktop"] =
        draft["controls"]["sky"]["phases"]["luks"].clone();
    draft["phases"] = json!([
        {"type":"solid","a":"#000000"}, {"type":"image","source":"skipped"},
        {"type":"hold"}, {"type":"shader","source":"sky","effect":"cut"},
        {"type":"solid","a":"#000000","effect":"cut"},
        {"type":"shader","source":"sky","effect":"crossfade","ms":1000},
        {"type":"hold"}
    ]);
    let mut scene = Scene::new(preview_renderer()?)?;
    let mut draw = |ms| -> io::Result<_> {
        scene
            .main
            .draw_history(&mut scene.gpu, &draft, &history, ms, [32, 24, 1], true)?;
        Ok((scene.rendered_source(), scene.sampled(), scene.readback()?))
    };
    let mid = draw(99_500.)?;
    assert_eq!(mid.0, json!(["solid", "sky"]));
    assert_eq!(mid.1, json!({"sky":{"level":0.5}}));
    assert!(mid.2.get_pixel(0, 0)[0].abs_diff(64) <= 1);
    assert_eq!(draw(90_000.)?.0, "solid");
    assert_eq!(draw(950.)?.1, json!({"sky":{"level":0.25}}));
    assert_eq!(draw(99_500.)?, mid);
    Ok(())
}

#[test]
fn audition_uses_its_own_shader_history_and_preserves_main_on_error() -> io::Result<()> {
    let mut scene = Scene::new(preview_renderer()?)?;
    let mut draft = shader_draft();
    let mut history = History::new();
    history.record(100., Action::ShowLuks)?;
    scene.draw(&draft, 3500., [32, 24, 2], true)?;
    let pixels = scene.readback()?;
    let main = scene.textures();
    assert_eq!(scene.audition_textures(), Vec::<u32>::new());
    scene.audition(&draft, &history, 350., [16, 16, 1])?;
    let preview = scene.audition_textures();
    assert_eq!(scene.audition.values, json!({"sky":{"level":0.25}}));
    assert_eq!(preview.len(), 1);
    assert!(!main.contains(&preview[0]));
    draft["phases"][1]["a"] = json!("invalid");
    assert!(scene.audition(&draft, &history, 600., [32, 24, 2]).is_err());
    assert_eq!(scene.audition_textures(), preview);
    scene.clear_audition();
    assert_eq!(scene.audition_textures(), Vec::<u32>::new());
    assert_eq!(scene.textures(), main);
    assert_eq!(scene.rendered_source(), json!(["sky", "solid"]));
    assert_eq!(scene.sampled(), json!({"sky":{"level":0.5}}));
    assert_eq!(scene.readback()?, pixels);
    Ok(())
}

#[test]
fn audition_pins_replacements_until_main_invalidates_images_and_clips() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for (kind, name) in [("image", "still.png"), ("video", "clip.mkv")] {
        let mut scene = Scene::new(preview_renderer()?)?;
        let path = dir.path().join(name);
        let draft =
            json!({"phases":[{"type":kind,"source":"local"}],"assets":{"local":{"path":path}}});
        let layout = [32, 24, 1];
        write_media(&path, kind, "red", [255, 0, 0])?;
        scene.draw(&draft, 0., layout, true)?;
        let capture = dir.path().join("frame.png");
        check_capture(&mut scene, &capture, [255, 0, 0])?;
        let red = scene.readback()?;
        assert!(red.get_pixel(10, 10)[0] > 240);
        let replacement = dir.path().join(format!("new-{name}"));
        write_media(&replacement, kind, "blue", [0, 0, 255])?;
        std::fs::rename(replacement, &path)?;

        let history = History::new();
        let start = std::time::Instant::now();
        loop {
            match scene.audition(&draft, &history, 0., layout) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    assert!(start.elapsed() < Duration::from_secs(10), "{kind}");
                    assert_eq!(scene.audition_textures(), Vec::<u32>::new());
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => break result?,
            }
        }
        let blue = scene.audition.readback(&mut scene.gpu.renderer)?;
        assert!(blue.get_pixel(10, 10)[2] > 240);
        scene.audition.inputs.verify()?;
        assert!(scene.inputs().verify().is_err());
        scene.clear_audition();
        assert!(scene.audition.inputs.reader(&path).is_err());
        scene.draw(&draft, 0., layout, true)?;
        assert_eq!(scene.readback()?, red);
        scene.invalidate_media();
        scene.draw(&draft, 0., layout, true)?;
        check_capture(&mut scene, &capture, [0, 0, 255])?;
    }
    Ok(())
}

#[test]
fn pending_seek_retires_video() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("one.mkv");
    write_media(&path, "video", "red", [255, 0, 0])?;
    let draft = json!({"phases":[{"type":"video","source":"a"},
        {"type":"video","source":"b","effect":"cut"}],
        "assets":{"a":{"path":path},"b":{"path":dir.path().join("two.mkv")}}});
    let mut scene = Scene::new(preview_renderer()?)?;
    let layout = [32, 24, 1];
    scene.draw(&draft, 0., layout, true)?;
    let before = scene.readback()?;
    assert!(scene.draw(&draft, 3500., layout, false).is_err());
    assert_eq!(video_textures(&scene), Vec::<u32>::new());
    assert_eq!(before, scene.readback()?);
    scene.invalidate_media();
    scene.draw(&draft, 0., layout, true)?;
    std::fs::copy(&path, dir.path().join("two.mkv"))?;
    assert_eq!(
        scene.draw(&draft, 3500., layout, false).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(video_textures(&scene), Vec::<u32>::new());
    assert_eq!(before, scene.readback()?);
    Ok(())
}

#[test]
fn absolute_clock_outlasts_signed_shader_counter() -> io::Result<()> {
    let mut scene = Scene::new(preview_renderer()?)?;
    let dir = tempfile::tempdir()?;
    let capture = dir.path().join("long.png");
    let mut draft = shader_draft();
    let greeter = draft["phases"][0].clone();
    draft["phases"].as_array_mut().unwrap().push(greeter);
    let ms = 36_000_000_000.;
    let mut history = History::new();
    history.record(ms, Action::ShowGreeter)?;
    scene.render(&draft, ms, [32, 24, 1], true, &history)?;
    scene.capture(&capture)?;
    assert_eq!(
        image::image_dimensions(capture).map_err(io::Error::other)?,
        (32, 24)
    );
    Ok(())
}

#[test]
fn repeated_overlap_is_bounded_and_exact_on_retry() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("many.mkv");
    write_media(&path, "video", "red", [255, 0, 0])?;
    let draft = json!({"phases":[{"type":"solid","a":"#000000"},{"type":"hold"},
        {"type":"video","source":"a","effect":"crossfade","ms":1000},
        {"type":"solid","a":"#000000","effect":"crossfade","ms":1000}],
        "assets":{"a":{"path":path}}});
    let mut history = History::new();
    history.record(0., Action::ShowGreeter)?;
    for _ in 0..32 {
        history.record(0., Action::Login)?;
        history.record(0., Action::Logout)?;
    }
    let mut scene = Scene::new(preview_renderer()?)?;
    scene.poll_exact();
    let start = std::time::Instant::now();
    loop {
        match scene
            .main
            .draw_history(&mut scene.gpu, &draft, &history, 500., [32, 24, 1], true)
        {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(2));
            }
            result => break result?,
        }
    }
    assert_eq!(scene.rendered_ids().count(), 33);
    assert!(scene.readback()?.get_pixel(0, 0)[0].abs_diff(169) <= 3);
    assert_eq!(video_textures(&scene).len(), 1);
    Ok(())
}

#[test]
fn rapid_video_returns_share_decoders_and_retire_before_missing_shutdown() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let lock = dir.path().join("lock.mkv");
    let resume = dir.path().join("resume.mkv");
    for (path, color) in [(&lock, "red"), (&resume, "blue")] {
        encode(
            path,
            &format!("color={color}:size=1920x1080:rate=4:duration=1"),
            true,
        )?;
    }
    let mut draft = json!({
        "phases":[{"type":"solid","a":"#000000"},{"type":"hold"},{"type":"hold"},{"type":"hold"},
            {"type":"video","source":"lock","effect":"crossfade","ms":60000},
            {"type":"video","source":"resume","effect":"crossfade","ms":60000},
            {"type":"video","source":"shutdown","effect":"cut"}],
        "assets":{"lock":{"path":lock},"resume":{"path":resume},
            "shutdown":{"path":dir.path().join("missing.mkv")}}
    });
    let layout = [32, 24, 1];
    let mut history = History::new();
    history.record(0., Action::ShowGreeter)?;
    history.record(0., Action::Login)?;
    let mut scene = Scene::new(preview_renderer()?)?;
    for i in 1..=64 {
        history.record(
            f64::from(100 * i),
            if i % 2 == 1 {
                Action::Lock
            } else {
                Action::Unlock
            },
        )?;
        if i == 40 {
            scene.render(&draft, 4100., layout, true, &history)?;
            assert_eq!(scene.rendered_ids().count(), 40);
            assert_eq!(scene.main.media.workers(), 2);
            assert!(video_textures(&scene).len() <= 2);
            let pixel = scene.readback()?.get_pixel(10, 10).0;
            assert!(pixel[0] > 0 && pixel[2] > 0);
            draft["phases"][5] =
                json!({"type":"solid","a":"#000000","effect":"crossfade","ms":60000});
        }
    }
    history.record(6600., Action::Shutdown)?;
    scene.render(&draft, 6500., layout, true, &history)?;
    assert_eq!(scene.rendered_ids().count(), 32);
    assert_eq!(scene.main.media.workers(), 1);
    let before = scene.readback()?;
    let error = scene
        .render(&draft, 6600., layout, false, &history)
        .unwrap_err();
    assert_ne!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(scene.main.media.workers(), 0);
    assert_eq!(video_textures(&scene), Vec::<u32>::new());
    assert_eq!(before, scene.readback()?);
    Ok(())
}
