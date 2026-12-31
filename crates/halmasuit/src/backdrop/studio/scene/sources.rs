//! Cache compiled sources independently of sampled control values.
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use image::RgbaImage;
use serde_json::Value;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::{
    ImportMem,
    gles::{GlesRenderer, GlesTexture},
};

use super::super::{Edits, MANIFEST, Manifest, media::Media, story};
use super::{History, Inputs, Layer};
use crate::wallpaper::{
    ShaderBackend,
    config::{StaticValue, UniformBinding},
    hexrain::Hexrain,
};

pub(super) enum Source {
    Rain(Box<Hexrain>, Value),
    Shader(Box<ShaderBackend>),
    Picture(GlesTexture),
    Video(Weak<RgbaImage>, GlesTexture),
}

pub(super) struct Cached {
    asset: Value,
    id: String,
    kind: String,
    native: bool,
    manifest: Option<Manifest>,
    pub source: Source,
}

fn path(asset: &Value) -> io::Result<&Path> {
    asset["path"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("relink missing Studio asset"))
}

fn rain_files() -> impl Iterator<Item = &'static str> {
    super::super::project::PASSES
        .into_iter()
        .chain(["scene.json"])
}

pub(in super::super) fn input_paths(draft: &Value, index: usize) -> Vec<PathBuf> {
    let phase = &draft["phases"][index];
    let Some(id) = phase["source"].as_str() else {
        return vec![];
    };
    let asset = &draft["assets"][id];
    match (phase["type"].as_str(), id) {
        (Some("shader"), "hexrain") => {
            let root = super::super::export::bundle(draft["nativeTurns"].as_bool().unwrap_or(true));
            rain_files()
                .filter(|name| !asset["files"][*name].is_string())
                .map(|name| root.join(name))
                .collect()
        }
        (Some("shader"), "hanami" | "horizon") => {
            let root = super::super::project::preset_dir(id);
            let mut paths = vec![root.join("wallpaper.json")];
            if !asset["text"].is_string() {
                paths.push(root.join("main.glsl"));
            }
            paths
        }
        (Some("shader"), _) if asset["text"].is_string() => vec![],
        (Some("shader" | "video" | "image"), _) => asset["path"]
            .as_str()
            .map(PathBuf::from)
            .into_iter()
            .collect(),
        _ => vec![],
    }
}

pub(in super::super) fn rain_overlay(
    dir: &Path,
    files: &Value,
    inputs: &mut Inputs,
) -> io::Result<tempfile::TempDir> {
    let edited = tempfile::tempdir()?;
    for name in rain_files() {
        let dest = edited.path().join(name);
        if let Some(text) = files[name].as_str() {
            fs::write(dest, text)?;
        } else {
            std::os::unix::fs::symlink(inputs.pin(&dir.join(name))?, dest)?;
        }
    }
    Ok(edited)
}

fn rain(
    renderer: &mut GlesRenderer,
    files: &Value,
    native: bool,
    inputs: &mut Inputs,
) -> io::Result<Hexrain> {
    let dir = super::super::export::bundle(native);
    let edited = rain_overlay(&dir, files, inputs)?;
    let scene = Hexrain::new(renderer, edited.path(), HashMap::new())?;
    if scene.scaled_turns() == native {
        return Err(io::Error::other(
            "Hexrain color pass conflicts with nativeTurns",
        ));
    }
    Ok(scene)
}

pub(super) fn color(value: &Value) -> io::Result<[f32; 3]> {
    let raw = value
        .as_str()
        .and_then(|s| s.strip_prefix('#'))
        .filter(|s| s.len() == 6 && s.is_ascii())
        .ok_or_else(|| io::Error::other("expected #RRGGBB"))?;
    let channel = |i| {
        u8::from_str_radix(&raw[i..i + 2], 16)
            .map(|n| f32::from(n) / 255.)
            .map_err(io::Error::other)
    };
    Ok([channel(0)?, channel(2)?, channel(4)?])
}

fn uniforms(manifest: &Manifest, values: &Value) -> io::Result<HashMap<String, StaticValue>> {
    let mut out = HashMap::new();
    for (key, c) in &manifest.controls {
        let name = c
            .binding
            .strip_prefix("uniform.")
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .ok_or_else(|| io::Error::other(format!("invalid uniform binding for {key}")))?;
        let value = &values[key];
        let sample = match c.kind.as_str() {
            "integer" => StaticValue::Int(
                value
                    .as_f64()
                    .ok_or_else(|| io::Error::other(format!("expected integer for {key}")))?
                    .to_string()
                    .parse()
                    .map_err(io::Error::other)?,
            ),
            "float" => StaticValue::Float(serde_json::from_value(value.clone())?),
            "color" => StaticValue::Vec3(color(value)?),
            _ => return Err(io::Error::other(format!("unknown control type for {key}"))),
        };
        if out.insert(name.to_owned(), sample).is_some() {
            return Err(io::Error::other(format!("duplicate uniform {name}")));
        }
    }
    Ok(out)
}

fn shader(
    renderer: &mut GlesRenderer,
    id: &str,
    asset: &Value,
    manifest: Option<&Manifest>,
    inputs: &mut Inputs,
) -> io::Result<ShaderBackend> {
    let mut bindings = HashMap::new();
    let dir = super::super::project::preset_dir(id);
    let builtin = matches!(id, "hanami" | "horizon");
    if builtin {
        let root = tempfile::tempdir()?;
        std::os::unix::fs::symlink(
            inputs.pin(&dir.join("wallpaper.json"))?,
            root.path().join("wallpaper.json"),
        )?;
        bindings = super::super::super::manifest(root.path())?;
    }
    if let Some(m) = manifest {
        for (name, value) in uniforms(m, &m.resolve(&Edits::default(), None))? {
            bindings.insert(name, UniformBinding::Static { value });
        }
    }
    let file;
    let text = if let Some(text) = asset["text"].as_str() {
        text
    } else {
        file = if builtin {
            fs::read_to_string(inputs.pin(&dir.join("main.glsl"))?)?
        } else {
            fs::read_to_string(inputs.pin(path(asset)?)?)?
        };
        &file
    };
    ShaderBackend::preview_source(renderer, id, text, bindings)
}

/// The export planner already checks that the rows represent one wallpaper.
/// Legacy drafts without rows are Hexrain. Media exports need no EGL context.
pub(in super::super) fn validate_shader(draft: &Value) -> io::Result<()> {
    let id = if draft.get("phases").is_none() {
        "hexrain"
    } else {
        let phase = &draft["phases"][0];
        if phase["type"] != "shader" {
            return Ok(());
        }
        phase["source"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing phase source"))?
    };
    let mut renderer = crate::studio_gl::preview_renderer()?;
    crate::audit_renderer()?;
    compile(
        &mut renderer,
        id,
        &draft["assets"][id],
        draft["nativeTurns"].as_bool().unwrap_or(true),
        &mut Inputs::default(),
    )?;
    Ok(())
}

fn compile(
    renderer: &mut GlesRenderer,
    id: &str,
    asset: &Value,
    native: bool,
    inputs: &mut Inputs,
) -> io::Result<(Option<Manifest>, Source)> {
    if id == "hexrain" {
        let manifest = serde_json::from_str(MANIFEST)?;
        let files = super::super::project::hexrain_files(asset)?;
        let rain = rain(renderer, files, native, inputs)?;
        return Ok((Some(manifest), Source::Rain(Box::new(rain), Value::Null)));
    }
    let manifest = asset
        .get("manifest")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?;
    let shader = shader(renderer, id, asset, manifest.as_ref(), inputs)?;
    Ok((manifest, Source::Shader(Box::new(shader))))
}

// Wallpaper is opaque. Flatten straight-alpha image pixels over black
// once at import, before filtering or crossfading in premultiplied GLES.
fn picture(renderer: &mut GlesRenderer, path: &Path) -> io::Result<GlesTexture> {
    let mut pixels = image::ImageReader::open(path)?
        .with_guessed_format()?
        .decode()
        .map_err(io::Error::other)?
        .into_rgba8();
    for pixel in pixels.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        if a != 255 {
            let blend = |channel: u8| {
                u8::try_from((u16::from(channel) * u16::from(a) + 127) / 255)
                    .expect("normalized channel")
            };
            pixel.0 = [blend(r), blend(g), blend(b), 255];
        }
    }
    upload(renderer, &pixels)
}

fn upload(renderer: &mut GlesRenderer, image: &RgbaImage) -> io::Result<GlesTexture> {
    let w = i32::try_from(image.width()).map_err(io::Error::other)?;
    let h = i32::try_from(image.height()).map_err(io::Error::other)?;
    if w == 0 || h == 0 || w.checked_mul(h).is_none() {
        return Err(io::Error::other("invalid media dimensions"));
    }
    renderer
        .import_memory(image, Fourcc::Abgr8888, (w, h).into(), false)
        .map_err(io::Error::other)
}

pub(super) struct Sample<'a> {
    pub values: Value,
    pub history: &'a History,
    pub draft: &'a Value,
    pub ms: f64,
    pub exact: bool,
    pub media: &'a mut Media,
    pub inputs: &'a mut Inputs,
}

pub(super) fn prime(
    media: &mut Media,
    inputs: &mut Inputs,
    draft: &Value,
    layer: Layer,
    ms: f64,
    exact: bool,
) -> io::Result<usize> {
    let run = layer
        .run
        .ok_or_else(|| io::Error::other("expected video phase"))?;
    let id = draft["phases"][layer.index]["source"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing video"))?;
    let asset = &draft["assets"][id];
    media.stage(
        layer.index,
        &inputs.pin(path(asset)?)?,
        ms - run.start,
        super::super::project::clip_loop(asset)?,
        exact,
    )
}

pub(super) type Cache = HashMap<(String, Option<usize>), Option<Cached>>;

// Keep both sides of an ordinary blend hot. Deeper stacks can release
// each texture after paint since the back buffer owns the composite.
// Tied or looping visits to the same sample only need one upload.
fn video_slot<'a>(
    cache: &'a mut Cache,
    id: &str,
    origin: usize,
    pixels: &Weak<RgbaImage>,
) -> &'a mut Option<Cached> {
    let key = (id.to_owned(), Some(origin));
    for (old, cached) in cache.iter() {
        if old.0 == id
            && let Some(Source::Video(image, _)) = cached.as_ref().map(|c| &c.source)
            && image.ptr_eq(pixels)
        {
            let hit = old.clone();
            return cache.get_mut(&hit).unwrap();
        }
    }
    if !cache.contains_key(&key) {
        let mut videos = cache.keys().filter(|k| k.1.is_some());
        if let Some(old) = videos.next().cloned()
            && videos.next().is_some()
        {
            cache.remove(&old);
        }
    }
    cache.entry(key).or_default()
}

impl Sample<'_> {
    pub fn prepare<'a>(
        &mut self,
        renderer: &mut GlesRenderer,
        cache: &'a mut Cache,
        layer: Layer,
    ) -> io::Result<&'a mut Source> {
        let phase = &self.draft["phases"][layer.index];
        let id = phase["source"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing phase source"))?;
        let asset = &self.draft["assets"][id];
        let kind = phase["type"].as_str().unwrap_or_default();
        let native = self.draft["nativeTurns"].as_bool().unwrap_or(true);
        if let Some(run) = layer.run {
            let pixels = self.media.frame(
                layer.index,
                &self.inputs.pin(path(asset)?)?,
                self.ms - run.start,
                super::super::project::clip_loop(asset)?,
                self.exact,
            )?;
            let image = Arc::downgrade(&pixels);
            let slot = video_slot(cache, id, run.origin, &image);
            if !matches!(slot.as_ref().map(|c|&c.source),Some(Source::Video(old,_)) if old.ptr_eq(&image))
            {
                let texture = upload(renderer, &pixels)?;
                *slot = Some(Cached {
                    asset: asset.clone(),
                    id: id.into(),
                    kind: kind.into(),
                    native,
                    manifest: None,
                    source: Source::Video(image, texture),
                });
            }
            return Ok(&mut slot.as_mut().unwrap().source);
        }
        let slot = cache.entry((id.into(), None)).or_default();
        if slot.as_ref().is_none_or(|c| {
            c.id != id
                || c.kind != kind
                || c.asset != *asset
                || (id == "hexrain" && c.native != native)
        }) {
            let (manifest, source) = match kind {
                "shader" => compile(renderer, id, asset, native, self.inputs)?,
                "image" => (
                    None,
                    Source::Picture(picture(renderer, &self.inputs.pin(path(asset)?)?)?),
                ),
                _ => return Err(io::Error::other(format!("unknown source type {kind}"))),
            };
            *slot = Some(Cached {
                asset: asset.clone(),
                id: id.into(),
                kind: kind.into(),
                native,
                manifest,
                source,
            });
        }
        let c = slot
            .as_mut()
            .ok_or_else(|| io::Error::other("missing source"))?;
        self.animate(c, id)?;
        Ok(&mut c.source)
    }

    fn animate(&mut self, c: &mut Cached, id: &str) -> io::Result<()> {
        if let Some(m) = &c.manifest {
            let raw = &self.draft["controls"][id];
            let edits = if raw.is_null() {
                Edits::default()
            } else {
                serde_json::from_value(raw.clone())?
            };
            let values = self.history.sample(m, &edits, self.ms)?;
            match &mut c.source {
                Source::Rain(r, previous) => {
                    previous["stage"] = values["stage"].clone();
                    if let Some(progress) = values.get("shutdown_progress") {
                        previous["shutdown_progress"] = progress.clone();
                    }
                    if *previous != values {
                        r.preview_scene(&m.scene(&values)?)?;
                        previous.clone_from(&values);
                    }
                    r.preview_motion(&values)?;
                }
                Source::Shader(s) => s.preview_values(&uniforms(m, &values)?),
                _ => {}
            }
            self.values[id] = values;
        }
        if let Source::Shader(s) = &mut c.source {
            s.replay_studio(&shader_cues(self.history, self.ms)?);
        }
        Ok(())
    }
}

fn shader_cues(history: &History, ms: f64) -> io::Result<Vec<(std::time::Duration, &'static str)>> {
    history
        .through(ms)?
        .iter()
        .filter(|event| event.action != story::history::Action::Retry)
        .map(|event| {
            let at = std::time::Duration::try_from_secs_f64(event.ms / 1000.)
                .map_err(io::Error::other)?;
            Ok((at, super::super::super::CUES[event.row()].1))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn glsl_integer_accepts_integral_numbers_only_in_range() -> io::Result<()> {
        let manifest: Manifest = serde_json::from_value(json!({
            "transition": {"default":{"duration_ms":0,"delay_ms":0,"easing":"linear"},
                           "max_ms":1000,"easings":["linear"]},
            "controls":{"count":{"type":"integer","binding":"uniform.n",
                                 "default":3.0,"animatable":false}}
        }))?;
        for value in [json!(3), json!(3.0), serde_json::from_str("3e0")?] {
            let bindings = uniforms(&manifest, &json!({"count":value}))?;
            assert!(matches!(bindings["n"], StaticValue::Int(3)));
        }
        for value in [
            json!(3.1),
            json!(2_147_483_648_u64),
            json!(-2_147_483_649_i64),
            json!("3"),
        ] {
            assert!(uniforms(&manifest, &json!({"count":value})).is_err());
        }
        Ok(())
    }

    #[test]
    fn shader_events_preserve_submillisecond_ties_after_long_dwell() -> io::Result<()> {
        use std::time::Duration;
        use story::history::Action;
        let mut history = History::new();
        history.record(100., Action::ShowLuks)?;
        history.record(150., Action::Retry)?;
        history.record(99_000.5, Action::UnlockDisk)?;
        history.record(99_000.5, Action::Login)?;
        let cues = crate::backdrop::CUES;
        let at = Duration::from_micros(99_000_500);
        assert_eq!(
            shader_cues(&history, 99_000.5)?,
            [
                (Duration::ZERO, cues[0].1),
                (Duration::from_millis(100), cues[1].1),
                (at, cues[2].1),
                (at, cues[3].1)
            ]
        );
        assert_eq!(shader_cues(&history, 99_000.)?.len(), 2);
        Ok(())
    }
}
