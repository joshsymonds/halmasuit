use super::*;
use crate::studio_gl::preview_renderer;
use serde_json::json;
use std::process::Command;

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

#[test]
fn invalidate_reopens_replaced_images_and_clips() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let capture = dir.path().join("frame.png");
    let mut scene = Scene::new(preview_renderer()?)?;
    for (kind, name) in [("image", "still.png"), ("video", "clip.mkv")] {
        let path = dir.path().join(name);
        let draft =
            json!({"phases":[{"type":kind,"source":"local"}],"assets":{"local":{"path":path}}});
        for (color, rgb) in [("red", [255, 0, 0]), ("blue", [0, 0, 255])] {
            if kind == "image" {
                image::RgbImage::from_pixel(32, 24, image::Rgb(rgb))
                    .save(&path)
                    .map_err(io::Error::other)?;
            } else {
                let pattern = format!("color={color}:size=32x24:rate=1:duration=1");
                assert!(
                    Command::new("ffmpeg")
                        .args([
                            "-v", "error", "-y", "-f", "lavfi", "-i", &pattern, "-threads", "1"
                        ])
                        .arg(&path)
                        .status()?
                        .success()
                );
            }
            scene.invalidate_media();
            scene.draw(&draft, 0., [32, 24, 1], true)?;
            scene.capture(&capture)?;
            let pixels = image::open(&capture).map_err(io::Error::other)?.into_rgb8();
            let actual = pixels.get_pixel(10, 10).0;
            for (got, expected) in actual.into_iter().zip(rgb) {
                // Allow for the video codec's RGB/YUV round trip.
                assert!(got.abs_diff(expected) < 15, "{kind} {color}: {actual:?}");
            }
        }
    }
    Ok(())
}

fn video_textures(scene: &Scene) -> Vec<u32> {
    let mut ids: Vec<_> = scene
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
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x24:rate=12:duration=6",
                "-threads",
                "1"
            ])
            .arg(&path)
            .status()?
            .success()
    );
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
    Ok(())
}
