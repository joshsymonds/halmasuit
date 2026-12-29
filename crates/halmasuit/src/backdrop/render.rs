//! Each head sees the full desktop resolution and its own origin. Only
//! drawing is timed, excluding readback, compositing the UI and PNG encoding.
use std::io;
use std::path::Path;
use std::time::Duration;

use image::RgbaImage;
use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen, Texture};
use smithay::utils::{Rectangle, Size, Transform};

use crate::studio_gl::{device, measure, preview_renderer};
use crate::wallpaper::ShaderBackend;

use super::{Layout, SOURCE, cues_at, manifest};

pub(super) struct Studio {
    renderer: GlesRenderer,
    target: Option<GlesTexture>,
    bits: i32,
    hardware: bool,
}

pub(super) struct Frame {
    pub image: RgbaImage,
    pub timing: String,
}

impl Studio {
    pub fn new() -> io::Result<Self> {
        let mut renderer = preview_renderer()?;
        crate::audit_renderer()?;
        let (info, bits) = renderer.with_context(device).map_err(io::Error::other)?;
        let hardware = EGLDevice::device_for_display(renderer.egl_context().display())
            .is_ok_and(|device| !device.is_software());
        eprintln!("Renderer {} ({bits} timer bits)", info["renderer"]);
        Ok(Self {
            renderer,
            target: None,
            bits,
            hardware,
        })
    }

    // Test the linked program with a real draw before replacing a working
    // shader. This also catches GL errors in the uniform uploads.
    pub fn load(&mut self, dir: &Path) -> io::Result<ShaderBackend> {
        let mut shader = ShaderBackend::new(&mut self.renderer, &dir.join(SOURCE), manifest(dir)?)?;
        self.draw(&mut shader, Layout::new((64, 36), 1)?, 2500)?;
        Ok(shader)
    }

    pub fn draw(
        &mut self,
        shader: &mut ShaderBackend,
        layout: Layout,
        ms: u16,
    ) -> io::Result<Frame> {
        let Layout {
            width,
            height,
            heads,
        } = layout;
        let size = (i32::from(width), i32::from(height));
        if self.target.as_ref().is_none_or(|t| t.size() != size.into()) {
            self.target = Some(
                self.renderer
                    .create_buffer(Fourcc::Abgr8888, size.into())
                    .map_err(io::Error::other)?,
            );
        }
        let target = self.target.as_mut().expect("allocated above");
        let mut fb = self.renderer.bind(target).map_err(io::Error::other)?;
        let mut damage = OutputDamageTracker::new(size, 1.0, Transform::Normal);
        let canvas = Size::from((size.0 * i32::from(heads), size.1));
        let mut image = RgbaImage::new(u32::from(width) * u32::from(heads), height.into());
        let mut gpu_ns = Some(0_u64);
        let mut wall_ns = 0;
        shader.replay(cues_at(ms));
        let at = Duration::from_millis(ms.into());
        let frame = (i32::from(ms) * 60 + 500) / 1000;
        for head in 0..heads {
            let viewport = Rectangle::new((i32::from(head) * size.0, 0).into(), size.into());
            let element = shader.frame(
                viewport,
                canvas,
                at,
                if frame == 0 { 0. } else { 1. / 60. },
                frame,
            );
            let ((), timing) = measure(&mut self.renderer, self.bits, |renderer| {
                let result = damage
                    .render_output(renderer, &mut fb, 0, &[element], Color32F::BLACK)
                    .map_err(io::Error::other)?;
                if result.damage.is_none() {
                    return Err(io::Error::other("backdrop draw skipped"));
                }
                Ok(())
            })?;
            gpu_ns = gpu_ns
                .zip(timing.gl_elapsed_ns)
                .and_then(|(a, b)| a.checked_add(b));
            wall_ns += timing.wall_ns;
            let mapping = self
                .renderer
                .copy_framebuffer(&fb, Rectangle::from_size(size.into()), Fourcc::Abgr8888)
                .map_err(io::Error::other)?;
            let bytes = self
                .renderer
                .map_texture(&mapping)
                .map_err(io::Error::other)?;
            let stride = usize::from(width) * 4;
            let x = usize::from(head) * stride;
            if bytes.len() != stride * usize::from(height) {
                return Err(io::Error::other("invalid GLES readback size"));
            }
            for (row, src) in image
                .as_mut()
                .chunks_exact_mut(stride * usize::from(heads))
                .zip(bytes.chunks_exact(stride))
            {
                row[x..x + stride].copy_from_slice(src);
            }
        }
        drop(fb);
        let timing = match gpu_ns {
            Some(ns) if self.hardware => format!(
                "GPU {:.2} ms",
                Duration::from_nanos(ns).as_secs_f64() * 1000.
            ),
            _ => format!(
                "Draw + sync {}.{:02} ms (wall)",
                wall_ns / 1_000_000,
                (wall_ns / 10_000) % 100
            ),
        };
        Ok(Frame { image, timing })
    }
}
