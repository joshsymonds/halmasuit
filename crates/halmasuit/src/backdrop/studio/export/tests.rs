use super::*;

fn project(kind: &str, source: &str) -> Value {
    json!({"phases":PHASES.map(|cue|json!({"cue":cue, "type":kind, "source":source,"effect":"auto","ms":800}))})
}

fn shader() -> Value {
    let mut draft = project("shader", "local");
    draft["assets"]["local"] = json!({
        "type":"shader","name":"${throw 1}.frag",
        "text":"uniform float uGlow;\nvoid mainImage(out vec4 c, in vec2 p){c=vec4(uGlow);} // ${throw 1}",
        "manifest":{
            "transition":{"default":{"duration_ms":800,"delay_ms":0,"easing":"linear"},"max_ms":60000,"easings":["linear","smoothstep"]},
            "controls":{"glow":{"type":"float","binding":"uniform.uGlow","min":0,"max":1,"default":0.5,"animatable":true}}
        }
    });
    let up = json!({"value":1,"duration_ms":432,"delay_ms":32,"easing":"linear"});
    draft["controls"]["local"] = json!({"base":{},"phases":{
        "lock":{"glow":{"value":0,"duration_ms":900,"delay_ms":15,"easing":"linear"}},
        "desktop":{"glow":up},"unlock":{"glow":up}
    }});
    draft
}

#[test]
fn edited_tracks_and_private_assets() -> io::Result<()> {
    let mut draft = shader();
    draft["assets"]["private"] = json!({"type":"video","path":"/missing/private.mp4"});
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("export");
    let report = write(&draft, &dir)?;
    assert_eq!(report["initrdAssets"], json!(["main.glsl"]));
    assert_eq!(
        fs::read_to_string(dir.join("main.glsl"))?,
        draft["assets"]["local"]["text"]
    );
    assert_eq!(fs::read_dir(&dir)?.count(), 3);
    let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
    let targets = &config["uniforms"]["uGlow"]["targets"];
    assert_eq!(
        targets["halmasuit.visual.locked"],
        json!({"value":0,"duration_ms":900,"delay_ms":15})
    );
    assert_eq!(
        targets["halmasuit.visual.desktop"],
        json!({"value":1,"duration_ms":432,"delay_ms":32})
    );
    assert_eq!(targets["halmasuit.visual.shutdown"]["value"], 0.5);
    assert!(write(&draft, &dir).is_err());
    Ok(())
}

#[test]
fn reject_alias_easing_and_mixed_effects_before_writing() -> io::Result<()> {
    let mut draft = shader();
    draft["controls"]["local"]["phases"]["unlock"]["glow"]["delay_ms"] = json!(0);
    assert!(diagnostics(&draft).join(" ").contains("Unlock"));
    draft = shader();
    draft["controls"]["local"]["phases"]["lock"]["glow"]["easing"] = json!("smoothstep");
    assert!(diagnostics(&draft).join(" ").contains("smoothstep"));
    draft["phases"][2]["type"] = json!("image");
    draft["phases"][4]["effect"] = json!("wipe");
    let errors = diagnostics(&draft).join(" ");
    assert!(errors.contains("greeter") && errors.contains("wipe"));
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("output");
    assert!(write(&draft, &dir).is_err());
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn replaced_fallback_cannot_be_published_as_the_dispatched_revision() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("export");
    let clip = temp.path().join("clip.mp4");
    let png = temp.path().join("fallback.png");
    fs::write(&clip, "clip")?;
    let image = image::RgbaImage::new(2, 2);
    image.save(&png).map_err(io::Error::other)?;
    let mut draft = project("video", "clip");
    draft["assets"] = json!({"clip":{"type":"video","path":clip,"fallback":"still"},
        "still":{"type":"image","path":png}, "unused":{"type":"image","path":"/not-selected"}});
    let inputs = Inputs::for_export(&draft, &mut Inputs::default())?;
    let next = temp.path().join("replacement.png");
    image::RgbaImage::new(3, 3)
        .save(&next)
        .map_err(io::Error::other)?;
    fs::rename(next, png)?;
    let error = write_pinned(&draft, &dir, &AtomicBool::new(false), &inputs).unwrap_err();
    assert!(error.to_string().contains("media changed"), "{error}");
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn selected_clips_and_fallback_use_generated_names() -> io::Result<()> {
    let mut draft = project("video", "first");
    let temp = tempfile::tempdir()?;
    for (key, kind) in [
        ("first", "video"),
        ("second", "video"),
        ("still", "image"),
        ("private", "video"),
    ] {
        let path = temp.path().join(format!("{key} ${{throw 1}}"));
        if kind == "image" {
            png(&path)?;
        } else {
            fs::write(&path, key)?;
        }
        draft["assets"][key] =
            json!({"type":kind,"path":path,"fallback":"still","loop":key=="first"});
    }
    for index in [3, 5] {
        draft["phases"][index]["source"] = json!("second");
    }
    let dir = temp.path().join("export");
    let report = write(&draft, &dir)?;
    assert_eq!(
        report["initrdAssets"],
        json!(["clip-0.mp4", "clip-1.mp4", "fallback.png"])
    );
    assert_eq!(fs::read_to_string(dir.join("clip-1.mp4"))?, "second");
    assert_eq!(
        fs::read(dir.join("fallback.png"))?,
        fs::read(temp.path().join("still ${throw 1}"))?
    );
    assert_eq!(fs::read_dir(&dir)?.count(), 5);
    let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
    assert_eq!(
        config["cues"]["halmasuit.visual.desktop"],
        json!({"source":"clip-1.mp4","loop":false,"delay_ms":0})
    );
    assert_eq!(
        config["cues"]["halmasuit.visual.locked"]["source"],
        "clip-0.mp4"
    );
    draft["phases"][5]["source"] = json!("first");
    assert!(diagnostics(&draft).join(" ").contains("Unlock"));
    Ok(())
}

#[test]
fn only_compiled_passes_and_static_scene_enter_bundle() -> io::Result<()> {
    let mut draft = project("shader", "hexrain");
    for pass in PASSES {
        draft["assets"]["hexrain"]["files"][pass] = json!("void main(){}");
    }
    draft["controls"]["hexrain"] = json!({"base":{"frontSunCount":6},"phases":{"lock":{"stage":{"value":1.25,"duration_ms":512,"delay_ms":40,"easing":"linear"}}}});
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("export");
    let report = write(&draft, &dir)?;
    assert_eq!(report["nativeTurns"], true);
    let bundle = dir.join("hexrain");
    let scene: Value = serde_json::from_slice(&fs::read(bundle.join("scene.json"))?)?;
    assert_eq!(scene["shader"]["frontSunCount"], 6);
    let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
    let targets = &config["uniforms"]["stage"]["targets"];
    assert_eq!(
        targets["halmasuit.visual.locked"],
        json!({"value":1.25,"duration_ms":512,"delay_ms":40})
    );
    assert_eq!(targets.as_object().unwrap().len(), 1);
    assert_eq!(fs::read_dir(&bundle)?.count(), 6);
    draft["assets"]["hexrain"]["files"][PASSES[0]] = json!("// turnPitch\nvoid main(){}");
    assert_eq!(diagnostics(&draft), Vec::<String>::new());
    // Mode compatibility requires active uniforms from the worker GL context.
    draft["nativeTurns"] = json!("false");
    assert!(
        diagnostics(&draft)
            .join(" ")
            .contains("nativeTurns must be boolean")
    );
    draft["nativeTurns"] = json!(false);
    draft["assets"]["hexrain"]["files"][PASSES[0]] = json!("float turnPitch; void main(){}");
    let reduced = temp.path().join("scaled");
    assert_eq!(write(&draft, &reduced)?["nativeTurns"], false);
    assert!(fs::read_to_string(reduced.join("hexrain/chrome_hexrain.frag"))?.contains("turnPitch"));
    draft["assets"]["hexrain"]["files"]["../private"] = json!("not a pass");
    assert!(
        diagnostics(&draft)
            .join(" ")
            .contains("compiled Hexrain passes")
    );
    Ok(())
}

#[test]
fn reject_invalid_bindings_and_discrete_event_tracks() {
    let mut draft = shader();
    draft["assets"]["local"]["manifest"]["controls"]["glow"]["binding"] =
        json!("uniform.${throw 1}");
    assert!(diagnostics(&draft).join(" ").contains("unique uniform"));
    draft = shader();
    draft["assets"]["local"]["text"] = json!("// uniform float uGlow;\nuniform int uGlow;");
    assert!(
        diagnostics(&draft)
            .join(" ")
            .contains("uniform float uGlow")
    );
    draft["assets"]["local"]["manifest"]["controls"]["glow"]["type"] = json!("integer");
    draft["assets"]["local"]["manifest"]["controls"]["glow"]["default"] = json!(1);
    assert!(diagnostics(&draft).join(" ").contains("float"));
}

#[test]
fn holds_inherit_the_previous_source_and_ignore_unused_effects() -> io::Result<()> {
    let mut draft = shader();
    for index in [1, 2, 4] {
        draft["phases"][index]["type"] = json!("hold");
        draft["phases"][index]["source"] = json!("unused");
        draft["phases"][index]["effect"] = json!("wipe");
    }
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("output");
    write(&draft, &dir)?;
    let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
    assert_eq!(
        config["uniforms"]["uGlow"]["targets"][EVENTS[4]]["duration_ms"],
        900
    );
    draft["phases"][0]["type"] = json!("hold");
    assert!(diagnostics(&draft).join(" ").contains("boot: cannot hold"));
    Ok(())
}

#[test]
fn block_comments_can_contain_line_comment_markers() {
    let mut draft = shader();
    draft["assets"]["local"]["text"] =
        json!("/* https://example.org */ uniform highp float iChannelGain;");
    draft["assets"]["local"]["manifest"]["controls"]["glow"]["binding"] =
        json!("uniform.iChannelGain");
    assert_eq!(diagnostics(&draft), Vec::<String>::new());
}

#[test]
fn cancelled_and_conflicting_exports_leave_no_staging_directory() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("export");
    let error = write_cancellable(&shader(), &dir, &AtomicBool::new(true)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read_dir(temp.path())?.count(), 0);

    fs::create_dir(&dir)?;
    assert_eq!(
        write(&shader(), &dir).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_dir(temp.path())?.count(), 1);
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    Ok(())
}

#[test]
fn copy_stops_between_chunks() {
    struct Stop<'a>(&'a AtomicBool);
    impl io::Write for Stop<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert!(!self.0.swap(true, Ordering::Relaxed));
            assert!(bytes.len() < 1024 * 1024);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let flag = AtomicBool::new(false);
    let source = vec![0; 1024 * 1024];
    let error = copy_chunks(source.as_slice(), Stop(&flag), &flag).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn held_video_keeps_playing_without_restarting_at_shared_events() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut draft = project("video", "opening");
    for key in ["opening", "loop"] {
        let path = temp.path().join(key);
        fs::write(&path, key)?;
        draft["assets"][key] = json!({"type":"video","path":path,"loop":true});
    }
    draft["phases"][2]["source"] = json!("loop");
    for index in 3..7 {
        draft["phases"][index]["type"] = json!("hold");
    }
    let dir = temp.path().join("export");
    write(&draft, &dir)?;
    let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
    assert_eq!(
        config["cues"],
        json!({"halmasuit.visual.greeter":{"source":"clip-1.mp4","loop":true,"delay_ms":0,"continue_if_current":true}})
    );

    // A switch at Desktop would replay that switch at Unlock, violating hold.
    draft["phases"][2]["source"] = json!("opening");
    draft["phases"][3]["type"] = json!("video");
    draft["phases"][3]["source"] = json!("loop");
    assert!(diagnostics(&draft).join(" ").contains("Unlock"));
    Ok(())
}

#[test]
fn desktop_and_unlock_can_hold_different_running_videos() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut draft = project("video", "opening");
    let still = temp.path().join("still");
    png(&still)?;
    draft["assets"]["still"] = json!({"type":"image","path":still});
    for key in ["opening", "locked"] {
        let path = temp.path().join(key);
        fs::write(&path, key)?;
        draft["assets"][key] = json!({"type":"video","path":path,"loop":true,"fallback":"still"});
    }
    for index in [1, 2, 3, 5, 6] {
        draft["phases"][index]["type"] = json!("hold");
    }
    draft["phases"][4]["source"] = json!("locked");
    draft["phases"][4]["effect"] = json!("cut");
    let dir = temp.path().join("export");
    write(&draft, &dir)?;
    let config: Value = serde_json::from_slice(&fs::read(dir.join("wallpaper.json"))?)?;
    assert_eq!(config["source"], "clip-0.mp4");
    assert_eq!(
        config["cues"],
        json!({"halmasuit.visual.locked":{"source":"clip-1.mp4","loop":true,"delay_ms":0}})
    );

    // Explicitly selecting each running clip still requests conflicting sources.
    draft["phases"][3]["type"] = json!("video");
    draft["phases"][5]["type"] = json!("video");
    draft["phases"][5]["source"] = json!("locked");
    assert!(diagnostics(&draft).join(" ").contains("Unlock"));
    Ok(())
}

#[test]
fn shared_float_targets_compare_numbers_and_preserve_timing() -> io::Result<()> {
    let mut draft = shader();
    draft["controls"]["local"]["phases"]["unlock"]["glow"]["value"] = json!(1.0);
    let config = plan(&draft, &mut Vec::new())?.config;
    let desktop = &config["uniforms"]["uGlow"]["targets"]["halmasuit.visual.desktop"];
    assert_eq!(desktop["value"].as_f64(), Some(1.));
    assert_eq!(desktop["duration_ms"], 432);
    assert_eq!(desktop["delay_ms"], 32);
    draft["controls"]["local"]["phases"]["unlock"]["glow"]["value"] = json!(0.999_999_999);
    assert!(diagnostics(&draft).join(" ").contains("Unlock"));
    Ok(())
}

#[test]
fn edited_boot_needs_an_explicit_luks_stage_turn() -> io::Result<()> {
    let mut draft = project("shader", "hexrain");
    for pass in PASSES {
        draft["assets"]["hexrain"]["files"][pass] = json!("void main(){}");
    }
    draft["controls"]["hexrain"] = json!({"base":{},"phases":{
        "boot":{"stage":{"value":2,"duration_ms":500,"delay_ms":0,"easing":"linear"}}
    }});
    assert!(diagnostics(&draft).join(" ").contains("LUKS"));
    let boot = &mut draft["controls"]["hexrain"]["phases"]["boot"]["stage"];
    boot["value"] = json!(1.0);
    boot["duration_ms"] = json!(3000);
    assert_eq!(diagnostics(&draft), Vec::<String>::new());
    draft["controls"]["hexrain"]["phases"]["boot"]["stage"]["delay_ms"] = json!(1);
    assert!(diagnostics(&draft).join(" ").contains("LUKS"));
    draft["controls"]["hexrain"]["phases"]["luks"]["stage"] =
        json!({"value":1,"duration_ms":3000,"delay_ms":0,"easing":"linear"});
    let config = plan(&draft, &mut Vec::new())?.config;
    assert_eq!(
        config["uniforms"]["stage"]["targets"]["halmasuit.luks.prompt"]["duration_ms"],
        3000
    );
    Ok(())
}

#[test]
fn greeter_video_returns_after_desktop_even_when_it_matches_boot() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut draft = project("video", "opening");
    for key in ["opening", "session"] {
        let path = temp.path().join(key);
        fs::write(&path, key)?;
        draft["assets"][key] = json!({"type":"video","path":path,"loop":true});
    }
    assert_eq!(plan(&draft, &mut Vec::new())?.config["cues"], json!({}));
    for index in [3, 5] {
        draft["phases"][index]["source"] = json!("session");
    }
    let config = plan(&draft, &mut Vec::new())?.config;
    assert_eq!(
        config["cues"]["halmasuit.visual.greeter"],
        json!({"source":"clip-0.mp4","loop":true,"delay_ms":0,"continue_if_current":true})
    );
    // LUKS is optional. A Greeter matching LUKS must also work from Boot.
    draft["phases"][0]["source"] = json!("session");
    for index in [3, 5] {
        draft["phases"][index]["source"] = json!("opening");
    }
    let config = plan(&draft, &mut Vec::new())?.config;
    assert_eq!(
        config["cues"]["halmasuit.visual.greeter"]["source"],
        "clip-1.mp4"
    );
    Ok(())
}

fn png(path: &Path) -> io::Result<()> {
    image::RgbaImage::new(2, 2)
        .save_with_format(path, image::ImageFormat::Png)
        .map_err(io::Error::other)
}

#[test]
fn invalid_images_and_fallbacks_never_publish() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("still");
    let dir = temp.path().join("output");
    let mut draft = project("image", "still");
    draft["assets"]["still"] = json!({"type":"image","path":path});
    fs::write(&path, [])?;
    assert!(
        write(&draft, &dir)
            .unwrap_err()
            .to_string()
            .contains("image.png")
    );
    assert!(!dir.exists());
    let mut video = project("video", "clip");
    video["assets"] = draft["assets"].clone();
    video["assets"]["clip"] = json!({"type":"video","path":path,"fallback":"still"});
    assert!(
        write(&video, &dir)
            .unwrap_err()
            .to_string()
            .contains("fallback.png")
    );
    assert_eq!(fs::read_dir(temp.path())?.count(), 1);
    png(&path)?;
    write(&draft, &dir)?;
    assert_eq!(fs::read(dir.join("image.png"))?, fs::read(path)?);
    Ok(())
}

#[test]
fn empty_phase_defaults_keep_integer_uniform_static() -> io::Result<()> {
    let mut draft = shader();
    draft["assets"]["local"]["text"] = json!("uniform float uGlow; uniform int uStripes;");
    draft["assets"]["local"]["manifest"]["controls"]["stripes"] = json!({
        "type":"integer","binding":"uniform.uStripes","min":1,"max":10,"default":5,"animatable":false,"phaseDefaults":{}
    });
    let config = plan(&draft, &mut Vec::new())?.config;
    assert_eq!(
        config["uniforms"]["uStripes"],
        json!({"kind":"static","value":{"type":"int","value":5}})
    );
    Ok(())
}

#[test]
fn delayed_boot_can_leave_a_settled_native_turn_at_luks() -> io::Result<()> {
    let mut draft = project("shader", "hexrain");
    for pass in PASSES {
        draft["assets"]["hexrain"]["files"][pass] = json!("void main(){}");
    }
    let stage = json!({"value":1,"duration_ms":1000,"delay_ms":3000,"easing":"linear"});
    draft["controls"]["hexrain"] = json!({"base":{},"phases":{"boot":{"stage":stage}}});
    let manifest = serde_json::from_str(MANIFEST)?;
    let edits = edits(&draft, "hexrain", &manifest)?;
    for ms in [3000., 3500., 5000.] {
        assert_eq!(
            super::super::story::sample(&manifest, &edits, ms)?["stage"],
            1.0
        );
    }
    let config = plan(&draft, &mut Vec::new())?.config;
    assert_eq!(
        config["uniforms"]["stage"]["targets"],
        json!({
            "halmasuit.visual.boot":{"value":1,"duration_ms":1000,"delay_ms":3000}
        })
    );
    draft["controls"]["hexrain"]["phases"]["boot"]["stage"]["delay_ms"] = json!(2999);
    assert!(diagnostics(&draft).join(" ").contains("LUKS"));
    Ok(())
}

#[test]
fn edited_boot_must_finish_by_every_imported_luks_prompt() -> io::Result<()> {
    use super::super::journey;

    let mut draft = project("shader", "hexrain");
    for pass in PASSES {
        draft["assets"]["hexrain"]["files"][pass] = json!("void main(){}");
    }
    let stage = json!({"value":1,"duration_ms":2000,"delay_ms":0,"easing":"linear"});
    draft["controls"]["hexrain"] = json!({"base":{},"phases":{"boot":{"stage":stage}}});
    let mut storyboard = draft.clone();
    storyboard["phases"][1]["start_ms"] = json!(1000);
    assert!(diagnostics(&storyboard).join(" ").contains("LUKS"));
    journey::edit(
        &mut draft,
        &json!({"op":"retime_event","index":1,"ms":2000}),
    )?;
    assert_eq!(diagnostics(&draft), Vec::<String>::new());
    journey::edit(
        &mut draft,
        &json!({"op":"retime_event","index":1,"ms":1000}),
    )?;
    assert!(diagnostics(&draft).join(" ").contains("LUKS"));
    journey::edit(&mut draft, &json!({"op":"new_scenario"}))?;
    assert!(diagnostics(&draft).join(" ").contains("LUKS"));
    Ok(())
}
