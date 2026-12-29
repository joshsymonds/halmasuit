//! A small seat-owned banner, independent of desktop and diagnostic layers.
use super::{
    DrmBackend, Fourcc, GlesRenderer, MemoryRenderBuffer, MemoryRenderBufferRenderElement, Output,
};
use crate::console_font::{GLYPH_H, GLYPH_W, blit_str};
use smithay::backend::renderer::element::Kind;

pub(super) struct Indicator {
    pixels: MemoryRenderBuffer,
    width: i32,
    height: i32,
}

fn banner(text: &str) -> Option<Indicator> {
    let columns = i32::try_from(text.lines().map(str::len).max()?).ok()?;
    let lines = i32::try_from(text.lines().count()).ok()?;
    let width = columns * GLYPH_W + 32;
    let height = lines * (GLYPH_H + 6) + 14;
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    let mut pixels = vec![0; w * h * 4];
    for row in pixels.chunks_exact_mut(w * 4) {
        let (stripe, bg) = row.split_at_mut(4 * 5);
        stripe.as_chunks_mut::<4>().0.fill([52, 183, 255, 255]);
        bg.as_chunks_mut::<4>().0.fill([36, 26, 23, 255]);
    }
    for (line, y) in text.lines().zip((10..height).step_by(14)) {
        blit_str(&mut pixels, w, h, 18, y, line, [255; 4]);
    }
    Some(Indicator {
        pixels: MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (width, height),
            1,
            smithay::utils::Transform::Normal,
            None,
        ),
        width,
        height,
    })
}

impl DrmBackend {
    pub fn set_capture_indicator(&mut self, text: &str) {
        self.capture_indicator = banner(text);
    }

    pub(super) fn capture_element(
        &mut self,
        output: &Output,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        let badge = self.capture_indicator.as_ref()?;
        let size = output.current_mode()?.size;
        let scale = if size.w >= 3200 { 3 } else { 2 };
        let width = size.w.min(scale * badge.width);
        let height = size.h.min(scale * badge.height);
        let pos = ((size.w - width) / 2, ((size.h - height) / 20).min(32));
        MemoryRenderBufferRenderElement::from_buffer(
            &mut self.renderer,
            (f64::from(pos.0), f64::from(pos.1)),
            &badge.pixels,
            None,
            None,
            Some((width, height).into()),
            Kind::Unspecified,
        )
        .map_err(|error| tracing::error!(%error, "cannot render capture indicator"))
        .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_has_no_surface_and_each_source_has_its_own_line() {
        assert!(banner("").is_none());
        let one = banner("Camera").unwrap();
        let both = banner("Camera\nMicrophone").unwrap();
        assert!(both.height > one.height && both.width > one.width);
    }
}
