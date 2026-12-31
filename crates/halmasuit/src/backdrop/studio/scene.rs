//! The live viewport and exact offline draws publish complete frames atomically.
//! Keep two sets of heads and one reusable scratch texture for blended shaders.
//! Only capture maps the finished frame back into CPU memory.
mod audition;
mod plan;
mod sources;
#[cfg(test)]
mod tests;

use super::{jobs::Inputs, story::history::History};
pub(super) use sources::{input_paths, rain_overlay, validate_shader};

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::Duration;

use image::RgbaImage;
use serde_json::Value;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{
    GlesPixelProgram, GlesRenderer, GlesTexture, Uniform, UniformName, UniformType, UniformValue,
};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Frame, Offscreen, Renderer, Texture};
use smithay::utils::{Buffer, Logical, Rectangle, Size, Transform};

use super::{super::Layout, media::Media};
use plan::{Layer, plan};
use sources::{Cached, Sample, Source, color};

const FORMAT: Fourcc = Fourcc::Abgr8888;
const GRADIENT: &str = r"
precision highp float;
uniform vec3 first;
uniform vec3 last;
uniform float alpha;
varying vec2 v_coords;
void main() {
    gl_FragColor = vec4(mix(first,last,v_coords.y),1.0)*alpha;
}";

pub struct Scene {
    main: RenderState,
    audition: RenderState,
    gpu: Gpu,
}

struct Gpu {
    gradient: GlesPixelProgram,
    renderer: GlesRenderer,
}

// All mutable frame and loader state belongs to one playback history.
#[derive(Default)]
struct RenderState {
    front: Vec<GlesTexture>,
    rendered: Vec<Value>,
    asset_layers: Vec<bool>,
    values: Value,
    back: Vec<GlesTexture>,
    scratch: Option<GlesTexture>,
    sources: HashMap<(String, Option<usize>), Option<Cached>>,
    media: Media,
    inputs: Inputs,
    replay: bool,
}

pub(super) fn contributing(
    draft: &Value,
    ms: f64,
    width: i32,
    history: &History,
) -> io::Result<impl Iterator<Item = usize>> {
    Ok(plan(&draft["phases"], history, ms, width)?
        .into_iter()
        .map(|layer| layer.index))
}

fn checked_layout(layout: [u32; 3]) -> io::Result<Layout> {
    let [width, height, heads] = layout.map(u16::try_from);
    Layout::new(
        (
            width.map_err(io::Error::other)?,
            height.map_err(io::Error::other)?,
        ),
        heads.map_err(io::Error::other)?,
    )
}

impl Scene {
    pub(crate) fn new(mut renderer: GlesRenderer) -> io::Result<Self> {
        let gradient = renderer
            .compile_custom_pixel_shader(
                GRADIENT,
                &[
                    UniformName::new("first", UniformType::_3f),
                    UniformName::new("last", UniformType::_3f),
                ],
            )
            .map_err(io::Error::other)?;
        Ok(Self {
            main: RenderState {
                values: Value::Object(serde_json::Map::new()),
                ..RenderState::default()
            },
            audition: RenderState::default(),
            gpu: Gpu { gradient, renderer },
        })
    }

    pub(crate) const fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.gpu.renderer
    }

    pub(crate) fn textures(&self) -> Vec<u32> {
        self.main.front.iter().map(GlesTexture::tex_id).collect()
    }

    /// File contents can change without a change to the asset descriptor.
    pub(super) fn invalidate_media(&mut self) {
        self.main.media = Media::default();
        self.main.inputs = Inputs::default();
        self.main.sources.clear();
        self.main.replay = false;
    }

    pub(super) const fn inputs(&mut self) -> &mut Inputs {
        &mut self.main.inputs
    }

    pub(super) fn bind_inputs(&mut self, inputs: Inputs) {
        self.invalidate_media();
        self.main.inputs = inputs;
    }

    pub(super) fn replay(&mut self, inputs: Inputs) {
        self.bind_inputs(inputs);
        self.main.replay = true;
    }

    pub(super) const fn poll_exact(&mut self) {
        self.main.media.set_poll_exact(true);
    }

    // Poll decoders outside the sample lease and the GL query. While waiting,
    // other windows can repaint and the user can interrupt even a cold seek.
    pub(super) fn wait_for_video(
        &mut self,
        draft: &Value,
        ms: f64,
        layout: [u32; 3],
        cancel: &std::sync::atomic::AtomicBool,
        history: &History,
    ) -> io::Result<()> {
        let canvas = layout[0]
            .checked_mul(layout[2])
            .and_then(|w| i32::try_from(w).ok())
            .ok_or_else(|| io::Error::other("invalid canvas"))?;
        let layers = plan(&draft["phases"], history, ms, canvas)?;
        self.main.retain_runs(&layers);
        loop {
            super::jobs::check(cancel)?;
            let result = self.main.prime(draft, ms, &layers, true);
            super::jobs::check(cancel)?;
            match result {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                other => return other,
            }
        }
    }

    pub(super) fn rendered_ids(&self) -> impl Iterator<Item = &str> {
        self.main
            .rendered
            .iter()
            .zip(&self.main.asset_layers)
            .filter(|(_, asset)| **asset)
            .filter_map(|(id, _)| id.as_str())
    }

    pub(super) fn rendered_source(&self) -> Value {
        match self.main.rendered.as_slice() {
            [] => Value::Null,
            [single] => single.clone(),
            multiple => Value::Array(multiple.to_vec()),
        }
    }

    pub(super) fn sampled(&self) -> Value {
        self.main.values.clone()
    }

    #[cfg(test)]
    fn draw(&mut self, draft: &Value, ms: f64, layout: [u32; 3], exact: bool) -> io::Result<()> {
        self.render(draft, ms, layout, exact, &super::journey::history(draft)?)
    }

    pub(super) fn render(
        &mut self,
        draft: &Value,
        ms: f64,
        layout: [u32; 3],
        exact: bool,
        history: &History,
    ) -> io::Result<()> {
        self.main
            .draw_history(&mut self.gpu, draft, history, ms, layout, exact)
    }

    pub(crate) fn capture(&mut self, path: &Path) -> io::Result<()> {
        self.readback()?
            .save_with_format(path, image::ImageFormat::Png)
            .map_err(io::Error::other)
    }

    pub(super) fn readback(&mut self) -> io::Result<RgbaImage> {
        self.main.readback(&mut self.gpu.renderer)
    }
}

impl RenderState {
    fn retain_sources(&mut self, phases: &Value, layers: &[Layer]) {
        self.sources.retain(|(id, origin), _| {
            layers.iter().any(|layer| {
                phases[layer.index]["source"] == *id && layer.run.map(|run| run.origin) == *origin
            })
        });
    }

    fn retain_runs(&mut self, layers: &[Layer]) {
        self.media.retain_runs(|origin| {
            layers
                .iter()
                .any(|l| l.run.is_some_and(|r| r.origin == origin))
        });
    }

    fn prime(&mut self, draft: &Value, ms: f64, layers: &[Layer], exact: bool) -> io::Result<()> {
        for layer in layers {
            if draft["phases"][layer.index]["type"] == "video" {
                sources::video(&mut self.media, &mut self.inputs, draft, *layer, ms, exact)?;
            }
        }
        Ok(())
    }

    fn allocate(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Buffer>,
        heads: usize,
    ) -> io::Result<()> {
        if self.back.len() != heads || self.back.first().is_none_or(|t| t.size() != size) {
            self.back.clear();
            self.scratch = None;
            for c in self.sources.values_mut().flatten() {
                if let Source::Rain(r, _) = &mut c.source {
                    r.preview_resize();
                }
            }
            for _ in 0..heads {
                self.back.push(
                    renderer
                        .create_buffer(FORMAT, size)
                        .map_err(io::Error::other)?,
                );
            }
        }
        Ok(())
    }

    fn draw_history(
        &mut self,
        gpu: &mut Gpu,
        draft: &Value,
        history: &History,
        ms: f64,
        layout: [u32; 3],
        exact: bool,
    ) -> io::Result<()> {
        let Layout {
            width,
            height,
            heads,
        } = checked_layout(layout)?;
        let at = Duration::try_from_secs_f64(ms / 1000.).map_err(io::Error::other)?;
        let frame =
            i32::try_from((at.as_micros() * 60 + 500_000) / 1_000_000).map_err(io::Error::other)?;
        let size = (i32::from(width), i32::from(height));
        let canvas = Size::from((size.0 * i32::from(heads), size.1));
        let phases = &draft["phases"];
        let layers = plan(phases, history, ms, canvas.w)?;
        self.retain_runs(&layers);
        if self.replay {
            self.inputs.verify()?;
        }
        if !exact {
            self.inputs.use_live_loader();
            self.prime(draft, ms, &layers, false)?;
        }
        self.allocate(&mut gpu.renderer, size.into(), heads.into())?;
        self.retain_sources(phases, &layers);
        let mut rendered = Vec::with_capacity(layers.len());
        let mut asset_layers = Vec::with_capacity(layers.len());
        let mut sample = Sample {
            values: Value::Object(serde_json::Map::new()),
            history,
            draft,
            ms,
            exact,
            media: &mut self.media,
            inputs: &mut self.inputs,
        };
        for layer in layers {
            let phase = &phases[layer.index];
            let mut source = if phase.is_null()
                || matches!(phase["type"].as_str(), Some("solid" | "gradient"))
            {
                rendered.push(phase["type"].as_str().unwrap_or("black").into());
                None
            } else {
                let id = phase["source"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing phase source"))?;
                rendered.push(id.into());
                let key = (id.into(), layer.run.map(|run| run.origin));
                Some(sample.prepare(
                    &mut gpu.renderer,
                    self.sources.entry(key).or_default(),
                    layer,
                )?)
            };
            asset_layers.push(source.is_some());
            for (i, target) in self.back.iter_mut().enumerate() {
                let x = i32::try_from(i).map_err(io::Error::other)? * size.0;
                if layer.width <= x {
                    continue;
                }
                let view = Rectangle::new((x, 0).into(), size.into());
                let pass = Pass {
                    view,
                    canvas,
                    layer,
                    phase,
                    gradient: &gpu.gradient,
                };
                let element = match source.as_deref_mut() {
                    Some(Source::Rain(r, _)) => r.frame(&mut gpu.renderer, view, canvas, at)?,
                    Some(Source::Shader(s)) => s.frame(
                        view,
                        canvas,
                        at,
                        if frame == 0 { 0. } else { 1. / 60. },
                        frame,
                    ),
                    Some(Source::Picture(t) | Source::Video(_, t)) => {
                        pass.paint(&mut gpu.renderer, target, Some((t, pass.crop(t))))?;
                        continue;
                    }
                    None => {
                        pass.paint(&mut gpu.renderer, target, None)?;
                        continue;
                    }
                };
                pass.composite(&mut gpu.renderer, target, &mut self.scratch, element)?;
            }
        }
        if self.replay {
            sample.inputs.verify()?;
            self.replay = false;
        }
        self.rendered = rendered;
        self.asset_layers = asset_layers;
        self.values = sample.values;
        self.swap_buffers(size.into());
        Ok(())
    }

    fn swap_buffers(&mut self, size: Size<i32, Buffer>) {
        std::mem::swap(&mut self.front, &mut self.back);
        if self.back.len() != self.front.len()
            || self.back.first().is_some_and(|t| t.size() != size)
        {
            self.back.clear();
        }
    }

    fn readback(&mut self, renderer: &mut GlesRenderer) -> io::Result<RgbaImage> {
        let size = self
            .front
            .first()
            .ok_or_else(|| io::Error::other("draw before capture"))?
            .size();
        let w = u32::try_from(size.w).map_err(io::Error::other)?;
        let h = u32::try_from(size.h).map_err(io::Error::other)?;
        let n = u32::try_from(self.front.len()).map_err(io::Error::other)?;
        let stride = usize::try_from(w * 4).map_err(io::Error::other)?;
        let mut image = RgbaImage::new(w * n, h);
        for (i, t) in self.front.iter_mut().enumerate() {
            let fb = renderer.bind(t).map_err(io::Error::other)?;
            let mapping = renderer
                .copy_framebuffer(&fb, Rectangle::from_size(size), FORMAT)
                .map_err(io::Error::other)?;
            drop(fb);
            let bytes = renderer.map_texture(&mapping).map_err(io::Error::other)?;
            if bytes.len() != stride * usize::try_from(h).map_err(io::Error::other)? {
                return Err(io::Error::other("invalid GLES readback size"));
            }
            let full_stride = stride * usize::try_from(n).map_err(io::Error::other)?;
            for (row, src) in image
                .as_mut()
                .chunks_exact_mut(full_stride)
                .zip(bytes.chunks_exact(stride))
            {
                row[i * stride..(i + 1) * stride].copy_from_slice(src);
            }
        }
        Ok(image)
    }
}

struct Pass<'a> {
    view: Rectangle<i32, Logical>,
    canvas: Size<i32, Logical>,
    layer: Layer,
    phase: &'a Value,
    gradient: &'a GlesPixelProgram,
}

impl Pass<'_> {
    // Center-cover the whole desktop, then take this head's slice.
    fn crop(&self, t: &GlesTexture) -> Rectangle<f64, Buffer> {
        let size = t.size().to_f64();
        let canvas = self.canvas.to_f64();
        let scale = (size.w / canvas.w).min(size.h / canvas.h);
        let x = f64::from(self.view.loc.x).mul_add(scale, canvas.w.mul_add(-scale, size.w) * 0.5);
        let y = canvas.h.mul_add(-scale, size.h) * 0.5;
        Rectangle::new(
            (x, y).into(),
            (f64::from(self.view.size.w) * scale, canvas.h * scale).into(),
        )
    }

    fn composite(
        &self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTexture,
        scratch: &mut Option<GlesTexture>,
        element: crate::drm::SceneElement,
    ) -> io::Result<()> {
        let size = target.size();
        let render = |renderer: &mut GlesRenderer, dest: &mut GlesTexture| -> io::Result<()> {
            let mut fb = renderer.bind(dest).map_err(io::Error::other)?;
            OutputDamageTracker::new((size.w, size.h), 1., Transform::Normal)
                .render_output(renderer, &mut fb, 0, &[element], Color32F::BLACK)
                .map_err(io::Error::other)?;
            Ok(())
        };
        if self.layer.width == i32::MAX {
            return render(renderer, target);
        }
        let temp = match scratch {
            Some(t) => t,
            None => scratch.insert(
                renderer
                    .create_buffer(FORMAT, size)
                    .map_err(io::Error::other)?,
            ),
        };
        render(renderer, temp)?;
        self.paint(
            renderer,
            target,
            Some((temp, Rectangle::from_size(size.to_f64()))),
        )
    }

    fn paint(
        &self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTexture,
        picture: Option<(&GlesTexture, Rectangle<f64, Buffer>)>,
    ) -> io::Result<()> {
        let mut fb = renderer.bind(target).map_err(io::Error::other)?;
        let mut frame = renderer
            .render(
                &mut fb,
                (self.view.size.w, self.view.size.h).into(),
                Transform::Normal,
            )
            .map_err(io::Error::other)?;
        self.paint_frame(&mut frame, picture)?;
        frame.finish().map(drop).map_err(io::Error::other)
    }

    fn paint_frame(
        &self,
        frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
        picture: Option<(&GlesTexture, Rectangle<f64, Buffer>)>,
    ) -> io::Result<()> {
        let (w, h) = (self.view.size.w, self.view.size.h);
        let dest = Rectangle::from_size((w, h).into());
        let damage = [Rectangle::from_size(
            ((self.layer.width - self.view.loc.x).min(w), h).into(),
        )];
        let alpha = self.layer.alpha;
        if let Some((texture, src)) = picture {
            if self.layer.width == i32::MAX {
                frame
                    .clear(Color32F::BLACK, &damage)
                    .map_err(io::Error::other)?;
            }
            Frame::render_texture_from_to(
                frame,
                texture,
                src,
                dest,
                &damage,
                &[],
                Transform::Normal,
                alpha,
            )
        } else if self.phase["type"] == "gradient" {
            let rgb = |[r, g, b]: [f32; 3]| UniformValue::_3f(r, g, b);
            let uniforms = [
                Uniform::new("first", rgb(color(&self.phase["a"])?)),
                Uniform::new("last", rgb(color(&self.phase["b"])?)),
            ];
            let size = Size::from((w, h));
            frame.render_pixel_shader_to(
                self.gradient,
                Rectangle::from_size(size.to_f64()),
                dest,
                size,
                Some(&damage),
                alpha,
                &uniforms,
            )
        } else {
            let [red, green, blue] = if self.phase.is_null() {
                [0.; 3]
            } else {
                color(&self.phase["a"])?
            };
            frame.draw_solid(dest, &damage, Color32F::new(red, green, blue, 1.) * alpha)
        }
        .map_err(io::Error::other)
    }
}
