//! Cache compiled sources independently of sampled control values.
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::RgbaImage;
use serde_json::Value;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::{
    ImportMem,
    gles::{GlesRenderer, GlesTexture},
};

use super::super::{Edits, MANIFEST, Manifest, media::Media, story};
use crate::wallpaper::{
    ShaderBackend,
    config::{StaticValue, UniformBinding},
    hexrain::Hexrain,
};

pub(super) enum Source {
    Rain(Box<Hexrain>, Value),
    Shader(Box<ShaderBackend>),
    Picture(GlesTexture),
    Video(Arc<RgbaImage>, GlesTexture),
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

fn rain(renderer: &mut GlesRenderer, files: &Value, native: bool) -> io::Result<Hexrain> {
    let dir = super::super::export::bundle(native);
    let edited;
    let root = if let Some(files) = files.as_object() {
        edited = tempfile::tempdir()?;
        for name in [
            "chrome_hexrain_cells.frag",
            "chrome_hexrain_light.frag",
            "chrome_hexrain.frag",
            "chrome_hexrain_scatter.frag",
            "chrome_hexrain_desktop.frag",
            "scene.json",
        ] {
            let dest = edited.path().join(name);
            if let Some(text) = files.get(name).and_then(Value::as_str) {
                fs::write(dest, text)?;
            } else {
                fs::copy(dir.join(name), dest)?;
            }
        }
        edited.path()
    } else {
        &dir
    };
    let scene = Hexrain::new(renderer, root, HashMap::new())?;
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
            "integer" => StaticValue::Int(serde_json::from_value(value.clone())?),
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
) -> io::Result<ShaderBackend> {
    let mut bindings = HashMap::new();
    let dir = std::env::var_os("HALMASUIT_STUDIO_BACKDROPS")
        .map(PathBuf::from)
        .or_else(|| option_env!("HALMASUIT_STUDIO_BACKDROPS").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../backdrops"))
        .join(id);
    let builtin = matches!(id, "hanami" | "horizon");
    if builtin {
        bindings = super::super::super::manifest(&dir)?;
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
            fs::read_to_string(dir.join("main.glsl"))?
        } else {
            fs::read_to_string(path(asset)?)?
        };
        &file
    };
    ShaderBackend::preview_source(renderer, id, text, bindings)
}

// Wallpaper is opaque. Flatten straight-alpha image pixels over black
// once at import, before filtering or crossfading in premultiplied GLES.
fn picture(renderer: &mut GlesRenderer, path: &Path) -> io::Result<GlesTexture> {
    let mut pixels = image::open(path).map_err(io::Error::other)?.into_rgba8();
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
    pub draft: &'a Value,
    pub ms: f64,
    pub exact: bool,
    pub media: &'a mut Media,
}

impl Sample<'_> {
    pub fn prepare<'a>(
        &mut self,
        renderer: &mut GlesRenderer,
        slot: &'a mut Option<Cached>,
        index: usize,
    ) -> io::Result<&'a mut Source> {
        let phase = &self.draft["phases"][index];
        let id = phase["source"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing phase source"))?;
        let asset = &self.draft["assets"][id];
        let kind = phase["type"].as_str().unwrap_or_default();
        let native = self.draft["nativeTurns"].as_bool().unwrap_or(true);
        let reload = slot.as_ref().is_none_or(|c| {
            c.id != id
                || c.kind != kind
                || c.asset != *asset
                || (id == "hexrain" && c.native != native)
        });
        if kind == "video" {
            let pixels = self.media.frame(
                path(asset)?,
                self.ms - super::plan::clip_start(&self.draft["phases"], index),
                super::super::project::clip_loop(asset)?,
                self.exact,
            )?;
            if reload
                || !matches!(slot.as_ref().map(|c|&c.source),Some(Source::Video(old,_)) if Arc::ptr_eq(old,&pixels))
            {
                let texture = upload(renderer, &pixels)?;
                *slot = Some(Cached {
                    asset: asset.clone(),
                    id: id.into(),
                    kind: kind.into(),
                    native,
                    manifest: None,
                    source: Source::Video(pixels, texture),
                });
            }
        } else if reload {
            let manifest = if id == "hexrain" {
                Some(serde_json::from_str(MANIFEST)?)
            } else if asset["manifest"].is_null() {
                None
            } else {
                Some(serde_json::from_value(asset["manifest"].clone())?)
            };
            let source = match kind {
                "shader" if id == "hexrain" => Source::Rain(
                    Box::new(rain(renderer, &asset["files"], native)?),
                    Value::Null,
                ),
                "shader" => {
                    Source::Shader(Box::new(shader(renderer, id, asset, manifest.as_ref())?))
                }
                "image" => Source::Picture(picture(renderer, path(asset)?)?),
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

    fn animate(&self, c: &mut Cached, id: &str) -> io::Result<()> {
        if let Some(m) = &c.manifest {
            let raw = &self.draft["controls"][id];
            let edits = if raw.is_null() {
                Edits::default()
            } else {
                serde_json::from_value(raw.clone())?
            };
            let values = story::sample(m, &edits, self.ms)?;
            match &mut c.source {
                Source::Rain(r, previous) => {
                    let stage = serde_json::from_value(values["stage"].clone())?;
                    previous["stage"] = values["stage"].clone();
                    if *previous != values {
                        r.preview_scene(&m.scene(&values)?)?;
                        *previous = values;
                    }
                    r.preview_stage(stage)?;
                }
                Source::Shader(s) => s.preview_values(&uniforms(m, &values)?),
                _ => {}
            }
        }
        if let Source::Shader(s) = &mut c.source {
            let mut cues = super::super::super::CUES;
            for ((at, _), start) in cues.iter_mut().zip(story::START) {
                *at = u16::try_from(std::time::Duration::from_secs_f64(start / 1000.).as_millis())
                    .map_err(io::Error::other)?;
            }
            s.replay(&cues[..=story::phase(self.ms)]);
        }
        Ok(())
    }
}
