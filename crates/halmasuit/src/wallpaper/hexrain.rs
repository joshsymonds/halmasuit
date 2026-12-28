//! DMS Hexrain. A dispatch samples one desktop clock, builds one grid
//! and one light field, and shades just the viewports that are due.
//! All passes stay on the compositor's GLES context.
mod pipeline;
mod scene;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::Offscreen;
use smithay::backend::renderer::element::texture::TextureBuffer;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::utils::{Logical, Rectangle, Size, Transform};

use super::backend::{WallpaperBackend, texture_element};
use crate::drm::SceneElement;

type Uniforms = HashMap<String, Vec<f32>>;

struct Prepared {
    at: Duration,
    canvas: Size<i32, Logical>,
    frame: scene::Frame,
}

pub struct Hexrain {
    scene: scene::Scene,
    pipeline: pipeline::Pipeline,
    epoch: Instant,
    time: Duration,
    prepared: Option<Prepared>,
    // Retain separate textures even for identically-sized outputs. Frame
    // audit and presentation can use the first head after drawing the next.
    targets: HashMap<[i32; 4], GlesTexture>,
}

impl Hexrain {
    pub fn new(renderer: &mut GlesRenderer, dir: &Path) -> io::Result<Self> {
        Ok(Self {
            scene: scene::Scene::load(dir)?,
            pipeline: pipeline::Pipeline::new(renderer, dir)?,
            epoch: Instant::now(),
            time: Duration::ZERO,
            prepared: None,
            targets: HashMap::new(),
        })
    }

    pub(crate) fn frame(
        &mut self,
        renderer: &mut GlesRenderer,
        viewport: Rectangle<i32, Logical>,
        canvas: Size<i32, Logical>,
        at: Duration,
    ) -> io::Result<SceneElement> {
        let size = viewport.size;
        let extent = [viewport.loc.x, viewport.loc.y, size.w, size.h];
        let (frame, update) = match &mut self.prepared {
            Some(p) if p.canvas == canvas => {
                let advance = p.at != at;
                if advance {
                    self.scene.advance(&mut p.frame, at.as_secs_f64())?;
                    p.at = at;
                }
                (&mut p.frame, advance)
            }
            slot => {
                let frame = self
                    .scene
                    .frame(at.as_secs_f64(), [canvas.w, canvas.h], extent)?;
                (&mut slot.insert(Prepared { at, canvas, frame }).frame, true)
            }
        };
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
        let target = match self.targets.entry(extent) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
                Offscreen::<GlesTexture>::create_buffer(
                    renderer,
                    Fourcc::Abgr8888,
                    (size.w, size.h).into(),
                )
                .map_err(io::Error::other)?,
            ),
        };
        if let Err(error) = self.pipeline.draw(renderer, frame, target, update) {
            self.prepared = None;
            return Err(error);
        }
        // Each draw gets a fresh element identity for Smithay damage tracking.
        let buffer = TextureBuffer::from_texture(
            renderer,
            target.clone(),
            1,
            Transform::Normal,
            Some(vec![Rectangle::from_size((size.w, size.h).into())]),
        );
        Ok(texture_element(
            &buffer,
            size,
            Rectangle::from_size(size),
            size,
        ))
    }
}

impl WallpaperBackend for Hexrain {
    fn begin_frame(&mut self) {
        self.time = self.epoch.elapsed();
    }

    fn wants_continuous_render(&self) -> bool {
        true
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
