//! A single in-flight PBO per output. Only the engine element enters the
//! private framebuffer. The scene can sample its texture immediately,
//! while the CPU waits for a *later* turn with a signalled fence.

use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

use halmasuit::wallpaper_wire::{self as wire, FRAME, STATIC};
use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::fence::EGLFence;
use smithay::backend::renderer::element::texture::{TextureBuffer, TextureRenderElement};
use smithay::backend::renderer::element::{Element, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesMapping, GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, ExportMem, Frame, Offscreen, Renderer};
use smithay::output::Output;
use smithay::utils::{Rectangle, Transform};

use super::{DrmBackend, SceneElement, timing, xrgb_le_to_color32f};
use crate::HALMASUIT_BRAND_CLEAR;

#[derive(Default)]
pub(super) struct Feed {
    pub(super) requested: bool,
    pending: Option<(GlesMapping, EGLFence, u8)>,
    image: Option<File>,
    last: Option<Instant>,
}

impl Feed {
    pub(super) fn sample(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        source: SceneElement,
        animated: bool,
        timing: Option<&mut timing::Timing>,
    ) -> SceneElement {
        if !std::mem::take(&mut self.requested) {
            return source;
        }
        self.last = Some(Instant::now());
        let timer = timing.map(|t| (t, timing::now_us()));
        let result = render(renderer, output, &source);
        if let Some((timing, start)) = timer {
            timing.sampled(start);
        }
        match result {
            Ok((texture, mapping, fence)) => {
                self.pending = Some((mapping, fence, if animated { FRAME } else { STATIC }));
                let buffer =
                    TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None);
                SceneElement::Wallpaper(TextureRenderElement::from_texture_buffer(
                    (0., 0.),
                    &buffer,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ))
            }
            Err(error) => {
                tracing::warn!(%error, "wallpaper export unavailable");
                source
            }
        }
    }

    fn ready(&mut self, renderer: &mut GlesRenderer) -> io::Result<Option<(u8, File)>> {
        if let Some(image) = &self.image {
            return Ok(Some((STATIC, image.try_clone()?)));
        }
        let Some((_, fence, _)) = &self.pending else {
            return Ok(None);
        };
        if !fence
            .client_wait(Some(Duration::ZERO), false)
            .map_err(io::Error::other)?
        {
            return Ok(None);
        }
        let (mapping, _, kind) = self.pending.take().expect("checked above");
        let bytes = renderer.map_texture(&mapping).map_err(io::Error::other)?;
        let frame = wire::immutable(bytes)?;
        if kind == STATIC {
            self.image = Some(frame.try_clone()?);
        }
        Ok(Some((kind, frame)))
    }
}

fn render(
    renderer: &mut GlesRenderer,
    output: &Output,
    source: &SceneElement,
) -> io::Result<(GlesTexture, GlesMapping, EGLFence)> {
    if !matches!(
        source,
        SceneElement::Wallpaper(_) | SceneElement::WallpaperShader(_)
    ) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let size = crate::desktop::viewport(output).size;
    wire::length(size.w, size.h).ok_or(io::ErrorKind::InvalidInput)?;
    let mut tex: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
        .map_err(io::Error::other)?;
    let mut target = renderer.bind(&mut tex).map_err(io::Error::other)?;
    let area = Rectangle::from_size((size.w, size.h).into());
    {
        let mut frame = renderer
            .render(&mut target, area.size, Transform::Normal)
            .map_err(io::Error::other)?;
        // Always initialize every texel. A damage tracker may skip the clear
        // below an opaque element, even if a custom fragment shader discards.
        frame
            .clear(xrgb_le_to_color32f(HALMASUIT_BRAND_CLEAR), &[area])
            .map_err(io::Error::other)?;
        source
            .draw(&mut frame, source.src(), area, &[area], &[], None)
            .map_err(io::Error::other)?;
        // Same GL queue. The fence below covers both the draw and the transfer.
        drop(frame.finish().map_err(io::Error::other)?);
    }
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size((size.w, size.h).into()),
            Fourcc::Abgr8888,
        )
        .map_err(io::Error::other)?;
    let fence = EGLFence::create(renderer.egl_context().display()).map_err(io::Error::other)?;
    fence
        .client_wait(Some(Duration::ZERO), true)
        .map_err(io::Error::other)?;
    drop(target);
    Ok((tex, mapping, fence))
}

impl DrmBackend {
    pub(crate) fn pull_wallpaper(&mut self, head: usize) -> io::Result<Option<(u8, File)>> {
        let surface = &mut self.outputs[head];
        let feed = &mut surface.feed;
        if feed.image.is_some() || feed.pending.is_some() {
            let timer = surface.cadence.as_mut().map(|t| (t, timing::now_us()));
            let result = feed.ready(&mut self.renderer);
            if let Some((timing, start)) = timer {
                timing.ready(start);
            }
            return result;
        }
        // Bound readback bandwidth even if a client ignores frame callbacks.
        if feed
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_millis(33))
        {
            return Ok(None);
        }
        feed.requested = true;
        if self.wallpaper.wants_continuous_render() {
            // An opaque desktop can leave no flip or deadline to wake us.
            // Schedule only this head, through the normal in-flight gate.
            surface.redraw.dirty = true;
        } else {
            // Static scanout may be idle indefinitely. Sample its existing
            // texture once without scheduling a repaint.
            let viewport = crate::desktop::viewport(&surface.output);
            let Some(element) = self.wallpaper.render_element(
                &mut self.renderer,
                viewport,
                self.desktop_size,
                false,
            )?
            else {
                return Err(io::ErrorKind::NotFound.into());
            };
            feed.sample(
                &mut self.renderer,
                &surface.output,
                element,
                false,
                surface.cadence.as_deref_mut(),
            );
        }
        Ok(None)
    }
}
