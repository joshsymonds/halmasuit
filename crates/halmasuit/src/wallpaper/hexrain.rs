//! DMS Hexrain. A dispatch samples one desktop clock, builds one grid
//! and one light field, and shades just the viewports that are due.
//! All passes stay on the compositor's GLES context.
mod motion;
mod pipeline;
#[cfg(feature = "backdrop")]
pub(in crate::wallpaper) use pipeline::preview_uniforms;
mod scene;
mod targets;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::Offscreen;
use smithay::backend::renderer::element::texture::TextureBuffer;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::utils::{Logical, Rectangle, Size, Transform};

use super::backend::{Retained, WallpaperBackend};
use crate::drm::SceneElement;

pub const CLOSE_DURATION: Duration = Duration::from_millis(1800);

type Uniforms = HashMap<String, Vec<f32>>;

struct Prepared {
    at: Duration,
    canvas: Size<i32, Logical>,
    frame: scene::Frame,
    // Smithay tracks damage by buffer identity. Only a successful new
    // color pass earns a new identity for this viewport.
    buffers: HashMap<[i32; 4], Retained>,
}

type ColorTargets = targets::Targets<GlesTexture, TextureBuffer<GlesTexture>>;

const fn extent_of(viewport: Rectangle<i32, Logical>) -> [i32; 4] {
    [
        viewport.loc.x,
        viewport.loc.y,
        viewport.size.w,
        viewport.size.h,
    ]
}

pub struct Hexrain {
    scene: scene::Scene,
    pipeline: pipeline::Pipeline,
    epoch: Option<Instant>,
    motion: motion::Motion,
    stage: f32,
    closure: f32,
    time: Duration,
    prepared: Option<Prepared>,
    // Retain separate textures even for identically-sized outputs. Frame
    // audit and presentation can use the first head after drawing the next.
    targets: HashMap<[i32; 4], (u16, ColorTargets)>,
}

// Only the color pass changes resolution. The cell grid, lights, and
// output rectangle all stay in native canvas coordinates.
fn color_target(
    size: Size<i32, Logical>,
    stage: f32,
    scaled_turns: bool,
) -> (Size<i32, Logical>, u16) {
    if scaled_turns && stage.fract() != 0. {
        let half = |n: i32| n / 2 + n % 2;
        ((half(size.w), half(size.h)).into(), 2)
    } else {
        (size, 1)
    }
}

impl Hexrain {
    pub fn new(
        renderer: &mut GlesRenderer,
        dir: &Path,
        uniforms: HashMap<String, super::config::UniformBinding>,
    ) -> io::Result<Self> {
        let mut motion = motion::Motion::for_display(
            std::env::var("HALMASUIT_GREETER_IDLE_SECS")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|s| *s > 0)
                .map(Duration::from_secs),
        );
        motion.configure(uniforms)?;
        Ok(Self {
            scene: scene::Scene::load(dir)?,
            pipeline: pipeline::Pipeline::new(renderer, dir)?,
            epoch: None,
            motion,
            // Offline stills and benchmarks default to the ordinary desktop.
            stage: 3.,
            closure: 0.,
            time: Duration::ZERO,
            prepared: None,
            targets: HashMap::new(),
        })
    }

    #[cfg(feature = "backdrop")]
    pub(crate) fn preview_resize(&mut self) {
        self.targets.clear();
        self.prepared = None;
    }

    #[cfg(feature = "backdrop")]
    pub(crate) const fn scaled_turns(&self) -> bool {
        self.pipeline.scaled_turns
    }

    #[cfg(feature = "backdrop")]
    pub(crate) fn preview_scene(&mut self, values: &serde_json::Value) -> io::Result<()> {
        self.scene = scene::Scene::parse(values)?;
        self.prepared = None;
        Ok(())
    }

    #[cfg(any(feature = "preview", feature = "backdrop"))]
    pub(crate) fn preview_stage(&mut self, stage: f32) -> io::Result<()> {
        if !(0.0..=3.0).contains(&stage) {
            return Err(io::Error::other("expected Hexrain stage between 0 and 3"));
        }
        self.stage = stage;
        self.closure = 0.;
        // Stage changes invalidate the draws, but the shared grid and
        // uniform storage remain reusable throughout a profile sweep.
        if let Some(prepared) = &mut self.prepared {
            prepared.buffers.clear();
        }
        Ok(())
    }

    #[cfg(feature = "backdrop")]
    pub(crate) fn preview_motion(&mut self, values: &serde_json::Value) -> io::Result<()> {
        self.preview_stage(serde_json::from_value(values["stage"].clone())?)?;
        if let Some(progress) = values.get("shutdown_progress") {
            self.closure = serde_json::from_value(progress.clone())?;
        }
        Ok(())
    }

    pub(crate) fn frame(
        &mut self,
        renderer: &mut GlesRenderer,
        viewport: Rectangle<i32, Logical>,
        canvas: Size<i32, Logical>,
        at: Duration,
    ) -> io::Result<SceneElement> {
        let size = viewport.size;
        let extent = extent_of(viewport);
        let (pixels, pitch) = color_target(
            size,
            self.stage,
            self.pipeline.scaled_turns && self.closure == 0.,
        );
        let prepared = match &mut self.prepared {
            Some(p) if p.canvas == canvas => {
                if p.at != at {
                    self.scene.advance(&mut p.frame, at.as_secs_f64())?;
                    p.at = at;
                    p.buffers.clear();
                } else if let Some(buffer) = p.buffers.get(&extent) {
                    return Ok(buffer.element());
                }
                p
            }
            slot => {
                let frame = self
                    .scene
                    .frame(at.as_secs_f64(), [canvas.w, canvas.h], extent)?;
                slot.insert(Prepared {
                    at,
                    canvas,
                    frame,
                    buffers: HashMap::new(),
                })
            }
        };
        let frame = &mut prepared.frame;
        frame
            .values
            .get_mut("hsClose")
            .expect("scene supplies hsClose")[0] = self.closure;
        frame
            .values
            .get_mut("hsStage")
            .expect("scene supplies hsStage")[0] = self.stage;
        frame
            .values
            .get_mut("turnPitch")
            .expect("scene supplies turnPitch")[0] = f32::from(pitch);
        // Coordinates in the GLES viewport fit exactly in f32.
        #[expect(
            clippy::cast_precision_loss,
            reason = "GLES viewport coordinates fit the 24-bit mantissa"
        )]
        let geometry = extent.map(|x| x as f32);
        frame
            .values
            .get_mut("windowGeom")
            .expect("scene supplies windowGeom")
            .copy_from_slice(&geometry);
        let (old_pitch, targets) = self.targets.entry(extent).or_default();
        if *old_pitch != pitch {
            *old_pitch = pitch;
            *targets = ColorTargets::default();
        }
        let target = match targets.take() {
            Some(target) => target,
            None => Offscreen::<GlesTexture>::create_buffer(
                renderer,
                Fourcc::Abgr8888,
                (pixels.w, pixels.h).into(),
            )
            .map_err(io::Error::other)?,
        };
        // If a sibling failed to allocate its target, the first successful
        // draw still needs to build the shared grid and light field.
        let update = prepared.buffers.is_empty();
        if let Err(error) = self.pipeline.draw(renderer, frame, &target, update) {
            self.prepared = None;
            return Err(error);
        }
        let buffer = TextureBuffer::from_texture(
            renderer,
            target.clone(),
            1,
            Transform::Normal,
            Some(vec![Rectangle::from_size((pixels.w, pixels.h).into())]),
        );
        let image = Retained {
            viewport: Rectangle::from_size(size),
            canvas: size,
            ..Retained::full(buffer, pixels)
        };
        targets.store(target, &image.buffer);
        let drawn = image.element();
        prepared.buffers.insert(extent, image);
        Ok(drawn)
    }
}

impl WallpaperBackend for Hexrain {
    fn retained(
        &self,
        viewport: Rectangle<i32, Logical>,
        _canvas: Size<i32, Logical>,
    ) -> Option<Retained> {
        self.prepared
            .as_ref()?
            .buffers
            .get(&extent_of(viewport))
            .cloned()
    }

    fn occluded(&mut self, viewport: Rectangle<i32, Logical>) {
        let extent = extent_of(viewport);
        self.targets.remove(&extent);
        if let Some(prepared) = &mut self.prepared {
            prepared.buffers.remove(&extent);
        }
    }

    fn caches_viewports(&self) -> bool {
        // Prepared::buffers retains each head until the next sample.
        true
    }

    fn begin_frame(&mut self) -> Option<Instant> {
        let epoch = *self.epoch.get_or_insert_with(Instant::now);
        let (time, next) = self.motion.sample(epoch.elapsed());
        self.time = time;
        self.stage = self.motion.position(time);
        self.closure = self.motion.closure(time);
        next.map(|deadline| epoch + deadline)
    }

    fn notify_event(&mut self, name: &str, _value: f32) -> Vec<String> {
        let paused = self.motion.idle(self.time);
        let at = if paused {
            self.time
        } else {
            self.epoch.map_or(Duration::ZERO, |start| start.elapsed())
        };
        if !self.motion.cue(at, name) {
            return Vec::new();
        }
        if paused {
            self.epoch = Instant::now().checked_sub(self.time);
        }
        vec!["stage".to_owned()]
    }

    fn activity(&mut self) -> bool {
        let paused = self.motion.idle(self.time);
        if paused {
            // Resume from the exact held frame, without advancing stars by the time away.
            self.epoch = Instant::now().checked_sub(self.time);
        }
        self.motion
            .activity(self.epoch.map_or(Duration::ZERO, |start| start.elapsed()));
        paused
    }

    fn wants_continuous_render(&self) -> bool {
        !self.motion.idle(self.time)
    }

    fn render_element(
        &mut self,
        renderer: &mut GlesRenderer,
        viewport: Rectangle<i32, Logical>,
        desktop_size: Size<i32, Logical>,
    ) -> io::Result<SceneElement> {
        self.frame(renderer, viewport, desktop_size, self.time)
    }
}

#[cfg(test)]
mod tests {
    use super::color_target;

    #[test]
    fn moving_color_pass_shades_one_quarter_as_many_fragments() {
        let head = (2560, 1440).into();
        for stage in [0.5, 1.125, 2.5, 2.999] {
            let (size, pitch) = color_target(head, stage, true);
            assert_eq!(pitch, 2);
            assert_eq!(size.w * size.h * 4, head.w * head.h);
            assert_eq!(color_target(head, stage, false), (head, 1));
        }
        for stage in [0., 1., 2., 3.] {
            assert_eq!(color_target(head, stage, true), (head, 1));
        }
    }

    #[test]
    fn moving_target_rounds_each_axis_up() {
        for (head, pixels) in [
            ((2559, 1441), (1280, 721)),
            ((1081, 1920), (541, 960)),
            ((1, 1), (1, 1)),
        ] {
            assert_eq!(color_target(head.into(), 2.5, true), (pixels.into(), 2));
        }
    }
}
