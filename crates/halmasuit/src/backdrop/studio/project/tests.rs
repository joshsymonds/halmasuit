use super::*;

#[test]
fn portable_mixed_draft_and_conflict() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    fs::write(
        &path,
        br#"{"format":"halmasuit-studio-draft","version":1,"extra":[42],"nativeTurns":false}"#,
    )?;
    let mut project = Project::open(Some(&path))?;
    let mut stale = Project::open(Some(&path))?;
    for (i, kind) in ["image", "video", "shader"].iter().enumerate() {
        let file = dir.path().join(kind);
        fs::write(&file, "content")?;
        let id = import(&mut project.draft, &file, kind)?;
        let phase = &mut project.draft["phases"][i];
        phase["source"] = json!(id);
        phase["type"] = json!(kind);
        phase["effect"] = json!("dip");
        phase["extension"] = json!(true);
    }
    project.save(&path)?;
    assert!(!fs::read_to_string(&path)?.contains(dir.path().to_str().unwrap()));
    assert!(stale.save(&path).is_err());
    assert_eq!(Project::open(Some(&path))?.draft, project.draft);
    assert_eq!(project.draft["extra"][0], 42);
    assert_eq!(project.draft["nativeTurns"], false);
    Ok(())
}

#[test]
fn typed_timing_and_reset_are_atomic() -> io::Result<()> {
    let mut d = Project::open(None)?.draft;
    let mut cmd =
        json!({"op":"set","key":"tiltMax","phase":"lock","value":"8deg","duration_ms":"1200"});
    let first = edit(&mut d, "hexrain", &cmd)?;
    assert_eq!(first["value"], json!(8_f64.to_radians()));
    cmd.as_object_mut().unwrap().remove("duration_ms");
    cmd["value"] = json!(0.12);
    assert_eq!(
        edit(&mut d, "hexrain", &cmd)?["target"]["duration_ms"],
        1200
    );
    let before = d.clone();
    assert!(
        edit(
            &mut d,
            "hexrain",
            &json!({"op":"set","key":"frontSunCount","value":1.5})
        )
        .is_err()
    );
    assert_eq!(before, d);
    let reset = edit(
        &mut d,
        "hexrain",
        &json!({"op":"reset","key":"tiltMax","phase":"lock"}),
    )?;
    assert!(reset["target"].is_null());
    assert_eq!(
        reset["value"],
        describe(&d, "hexrain")?["controls"]["tiltMax"]["default"]
    );
    Ok(())
}

#[test]
fn local_source_and_failed_reload() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("local.glsl");
    fs::write(&path, "uniform int count;")?;
    let mut d = Project::open(Some(&path))?.draft;
    let id = d["phases"][0]["source"].as_str().unwrap().to_owned();
    let manifest = json!({"version":1,"transition":{"default":{"duration_ms":400,"delay_ms":0,"easing":"linear"},"max_ms":5000,"easings":["linear"]},
    "controls":{"lights":{"binding":"uniform.count","type":"integer","default":2,"min":0,"max":10,"step":1,"animatable":true}}});
    fs::write(dir.path().join("controls.json"), manifest.to_string())?;
    reload(&mut d, &id)?;
    assert_eq!(describe(&d, &id)?, manifest);
    edit(&mut d, &id, &json!({"op":"set","key":"lights","value":"4"}))?;
    let before = d.clone();
    fs::write(&path, "// uniform int count;\nuniform float count;")?;
    assert!(reload(&mut d, &id).is_err());
    fs::remove_file(&path)?;
    assert!(reload(&mut d, &id).is_err());
    assert_eq!(d, before);
    Ok(())
}

#[test]
fn browser_media_and_extensions_survive_missing_paths() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("browser.json");
    let mut draft = defaults();
    draft.as_object_mut().unwrap().remove("nativeTurns");
    draft["assets"] = json!({"file-1":{"name":"night","type":"shader","text":"void main(){}","custom":42},
        "file-2":{"name":"video","type":"video"}});
    for (index, (kind, source)) in [
        ("shader", "file-1"),
        ("video", "file-2"),
        ("image", "alpine"),
        ("video", "petals"),
    ]
    .iter()
    .enumerate()
    {
        draft["phases"][index]["type"] = json!(kind);
        draft["phases"][index]["source"] = json!(source);
    }
    fs::write(&path, draft.to_string())?;
    let mut p = Project::open(Some(&path))?;
    assert_eq!(p.draft["nativeTurns"], true);
    assert!(reload(&mut p.draft, "file-2").is_err());
    p.save(&path)?;
    let reopened = Project::open(Some(&path))?;
    assert_eq!(reopened.draft["assets"]["file-1"]["custom"], 42);
    assert_eq!(reopened.draft["assets"]["file-1"]["text"], "void main(){}");
    Ok(())
}

#[test]
fn save_as_rebases_missing_media_and_refuses_existing_files() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let child = dir.path().join("child");
    fs::create_dir(&child)?;
    let media = dir.path().join("image.png");
    fs::write(&media, "image")?;
    let mut p = Project::open(None)?;
    let id = import(&mut p.draft, &media, "image")?;
    assert!(p.save(&media).is_err());
    assert_eq!(fs::read_to_string(&media)?, "image");
    fs::remove_file(media)?;
    let dest = child.join("draft.json");
    p.save(&dest)?;
    let raw: Value = serde_json::from_slice(&fs::read(&dest)?)?;
    assert_eq!(raw["assets"][&id]["path"], "../image.png");
    let mut reopened = Project::open(Some(&dest))?;
    assert!(reload(&mut reopened.draft, &id).is_err());
    reopened.save(&dest)?;
    let resaved: Value = serde_json::from_slice(&fs::read(&dest)?)?;
    assert_eq!(resaved, raw);
    Ok(())
}

#[test]
fn documented_controls_validate_and_preserve_precision() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("main.glsl");
    fs::write(&path, custom_example("glsl"))?;
    fs::write(dir.path().join("controls.json"), custom_example("json"))?;
    let mut draft = Project::open(Some(&path))?.draft;
    let id = "file-1";
    let get = json!({"op":"get","key":"speed"});
    assert_eq!(edit(&mut draft, id, &get)?["value"], 1.29);
    let cmd = json!({"op":"set","key":"speed","value":"2.31rad/s"});
    edit(&mut draft, id, &cmd)?;
    let get_lock = json!({"op":"get","phase":"lock","key":"speed"});
    assert_eq!(edit(&mut draft, id, &get_lock)?["value"], 2.31);
    let cmd = json!({"op":"set","key":"speed","phase":"lock","value":2.0,"easing":"bounce"});
    assert!(edit(&mut draft, id, &cmd).is_err());
    assert_eq!(edit(&mut draft, id, &get_lock)?["value"], 2.31);
    draft["assets"][id]["manifest"]["controls"]["speed"]["binding"] = json!("uniform.uStripes");
    assert!(validate(&draft).is_err());
    Ok(())
}

#[test]
fn invalid_drafts_leave_saved_file_intact() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("original.json");
    let alias = dir.path().join("alias.json");
    let mut p = Project::open(None)?;
    p.save(&path)?;
    std::os::unix::fs::symlink(&path, &alias)?;
    let mut opened = Project::open(Some(&alias))?;
    opened.draft["nativeTurns"] = json!(false);
    opened.save(&alias)?;
    assert!(alias.is_symlink());
    let saved = fs::read(&path)?;
    let valid = opened.draft.clone();
    for (field, value) in [
        ("type", json!("hold")),
        ("cue", json!("Lock")),
        ("ms", json!(-1)),
        ("source", json!("missing")),
        ("a", json!("#gggggg")),
    ] {
        opened.draft["phases"][0][field] = value;
        assert!(opened.save(&alias).is_err());
        assert_eq!(fs::read(&path)?, saved);
        opened.draft.clone_from(&valid);
    }
    Ok(())
}

#[test]
fn shader_asset_hexrain_requires_pass_specific_text() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("draft.json");
    let mut draft = defaults();
    draft["assets"]["hexrain"] = json!({"type":"shader","name":"hexrain","text":"ignored"});
    for pass in [None, Some("edited")] {
        if let Some(text) = pass {
            draft["assets"]["hexrain"]["files"]["chrome_hexrain.frag"] = json!(text);
        }
        fs::write(&path, serde_json::to_vec(&draft)?)?;
        assert!(
            Project::open(Some(&path))
                .is_err_and(|e| e.to_string().contains("assets.hexrain.files"))
        );
        assert!(
            super::super::export::diagnostics(&draft)
                .iter()
                .any(|e| e.contains("assets.hexrain.files"))
        );
    }
    Ok(())
}

#[test]
fn standalone_shader_beside_custom_example() -> io::Result<()> {
    standalone_beside("main.glsl")
}

#[test]
fn standalone_shader_beside_renamed_example() -> io::Result<()> {
    standalone_beside("stripes.glsl")
}

fn standalone_beside(name: &str) -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let main = dir.path().join(name);
    let plain = dir.path().join("plain.glsl");
    let source = "void mainImage(out vec4 c, in vec2 p) { c = vec4(1.0); }";
    fs::write(&main, custom_example("glsl"))?;
    fs::write(dir.path().join("controls.json"), custom_example("json"))?;
    fs::write(&plain, source)?;
    let opened = Project::open(Some(&plain))?;
    assert_eq!(opened.draft["assets"]["file-1"]["text"], source);
    let mut draft = Project::open(Some(&main))?.draft;
    let id = import(&mut draft, &plain, "shader")?;
    reload(&mut draft, &id)?;
    assert!(draft["assets"][&id]["manifest"].is_null());
    assert_eq!(describe(&draft, "file-1")?["id"], "stripes");
    fs::write(&main, source)?;
    if name == "main.glsl" {
        assert!(Project::open(Some(&main)).is_err());
    }
    assert!(reload(&mut draft, "file-1").is_err());
    Ok(())
}

#[test]
fn missing_link_defers_only_shader_declarations() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("draft.json");
    let shader = dir.path().join("main.glsl");
    let mut draft = defaults();
    draft["assets"]["linked"] = json!({"type":"shader","name":"linked","path":"main.glsl",
        "manifest":serde_json::from_str::<Value>(custom_example("json"))?});
    draft["controls"]["linked"] = json!({"base":{"stripes":7},"phases":{}});
    fs::write(&file, draft.to_string())?;
    let mut project = Project::open(Some(&file))?;
    project.save(&file)?;
    let mut reopened = Project::open(Some(&file))?;
    assert_eq!(
        reopened.draft["controls"]["linked"],
        draft["controls"]["linked"]
    );
    let mut invalid = reopened.draft.clone();
    invalid["controls"]["linked"]["base"]["stripes"] = json!(0);
    assert!(validate(&invalid).is_err());
    fs::write(&shader, "")?;
    assert!(Project::open(Some(&file)).is_err());
    fs::write(&shader, "uniform float uStripes;")?;
    assert!(reload(&mut reopened.draft, "linked").is_err());
    fs::write(&shader, custom_example("glsl"))?;
    reload(&mut reopened.draft, "linked")?;
    assert_eq!(describe(&reopened.draft, "linked")?["id"], "stripes");
    fs::remove_file(shader)?;
    draft["assets"]["linked"]["manifest"]["version"] = json!(2);
    fs::write(&file, draft.to_string())?;
    assert!(Project::open(Some(&file)).is_err());
    Ok(())
}

#[test]
fn contended_save_returns_before_unlock_and_can_retry() -> io::Result<()> {
    use std::time::Duration;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("draft.json");
    let mut project = Project::open(None)?;
    project.save(&path)?;
    let original = fs::read(&path)?;
    project.draft["nativeTurns"] = json!(false);
    let directory = fs::File::open(dir.path())?;
    directory.lock()?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| sender.send(project.save(&path)).unwrap());
        let result = receiver.recv_timeout(Duration::from_secs(2));
        drop(directory);
        result
    });
    assert_eq!(
        result.unwrap().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(&path)?, original);
    project.save(&path)?;
    assert_eq!(Project::open(Some(&path))?.draft, project.draft);
    Ok(())
}
