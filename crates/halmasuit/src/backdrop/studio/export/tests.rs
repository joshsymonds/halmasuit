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
        fs::write(&path, key)?;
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
    assert_eq!(fs::read_to_string(dir.join("fallback.png"))?, "still");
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
    draft["nativeTurns"] = json!(false);
    assert!(diagnostics(&draft).join(" ").contains("nativeTurns=false"));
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
