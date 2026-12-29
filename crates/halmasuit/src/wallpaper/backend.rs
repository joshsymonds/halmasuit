// halmasuit/src/wallpaper/backend.rs — the WallpaperBackend trait.
//
// Image, shader, Hexrain and video share one shape. Each
// produces a [`SceneElement`] per frame and is opaque-by-default
// (the no-flash test fixture is opaque; production wallpapers'
// opacity is the user's choice). Each backend's constructor is
// required to synchronously commit its first renderable state
// BEFORE halmasuit's first composite — that is the frame-0 readiness
// invariant the no-flash test depends on (epic G1/R3/R6). For
// [`ImageBackend`](super::ImageBackend) that means decoding the PNG
// into a `TextureBuffer` during `new`; for `ShaderBackend` it will
// mean compiling and running the first pass synchronously; for
// `VideoBackend` it will mean decoding the first frame synchronously.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::texture::{TextureBuffer, TextureRenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::utils::{Logical, Rectangle, Size};

use crate::drm::SceneElement;

/// What kind of fallback a backend is asking the engine to swap in
/// (Epic #12 Req #4/#10 — relay-dead fallback for the video backend).
/// Phase A: image only. Future expansions (solid color, shader) plug
/// in here without changing the engine's swap logic.
#[derive(Debug, Clone)]
pub enum FallbackKind {
    /// Construct an `ImageBackend` against this path and swap.
    Image(PathBuf),
}

/// A compositor-owned image that the producer will never overwrite
/// while retained. Preserve both damage identity and viewport cropping.
#[derive(Clone)]
pub struct Retained {
    pub(super) buffer: Arc<TextureBuffer<GlesTexture>>,
    pub(super) pixels: Size<i32, Logical>,
    pub(super) viewport: Rectangle<i32, Logical>,
    pub(super) canvas: Size<i32, Logical>,
}

impl Retained {
    pub(crate) fn full(buffer: TextureBuffer<GlesTexture>, size: Size<i32, Logical>) -> Self {
        Self {
            buffer: Arc::new(buffer),
            pixels: size,
            viewport: Rectangle::from_size(size),
            canvas: size,
        }
    }

    pub(crate) fn element(&self) -> SceneElement {
        texture_element(&self.buffer, self.pixels, self.viewport, self.canvas)
    }
}

/// One wallpaper backend. All GLES calls run on the compositor's render
/// thread. Video decoding lives in its own process.
pub trait WallpaperBackend: Send {
    /// All heads due in this dispatch share one instant. A head that
    /// becomes ready later advances independently on its own flip.
    /// Return an absolute deadline when the current sample can be reused
    /// across flips. Otherwise the ordinary per-flip policy applies.
    fn begin_frame(&mut self) -> Option<Instant> {
        None
    }

    /// Can the same viewport be requested again after drawing other heads
    /// in this dispatch, without advancing time, decoding or drawing again?
    fn caches_viewports(&self) -> bool {
        false
    }

    /// True when physical activity resumes a paused wallpaper.
    fn activity(&mut self) -> bool {
        false
    }

    /// Render this output's viewport of the shared desktop wallpaper.
    /// The returned element covers the output starting at its local (0, 0).
    ///
    /// # Errors
    ///
    /// Bubbles any backend-specific render-time failure with context.
    fn render_element(
        &mut self,
        renderer: &mut GlesRenderer,
        viewport: Rectangle<i32, Logical>,
        desktop_size: Size<i32, Logical>,
    ) -> io::Result<SceneElement>;

    /// Optional zero-copy reference to the last successful draw of this
    /// viewport. Procedural sources without a private image return None.
    fn retained(
        &self,
        _viewport: Rectangle<i32, Logical>,
        _canvas: Size<i32, Logical>,
    ) -> Option<Retained> {
        None
    }

    /// Advance a fully covered head without preparing a draw. Keep draining
    /// video frames so the latest one is ready for upload on reveal.
    fn occluded(&mut self, _viewport: Rectangle<i32, Logical>) {
        self.poll_pending();
    }

    /// Optional background tick — called by a periodic calloop timer
    /// independent of the render path. Default no-op; only
    /// [`super::VideoBackend`] overrides this to drive
    /// `DecoderRelay::poll_frames`, which guarantees the relay
    /// observes decoder death (IPC EOF) and runs its respawn-budget
    /// machinery even when the render loop has stopped firing
    /// (e.g. wallpaper has reached a static visual state with no
    /// surface commits forcing new vblanks). The render path's
    /// `render_element` ALSO calls `poll_frames` when it runs; this
    /// hook is the keepalive that doesn't rely on the render loop.
    fn poll_pending(&mut self) {}

    /// Has this backend hit a terminal failure and want the engine
    /// to swap in a fallback? Default `None` (no fallback requested).
    /// [`super::VideoBackend`] returns `Some(FallbackKind::Image(_))`
    /// once its `DecoderRelay` exhausts its restart budget AND the
    /// operator configured a fallback image (Epic #12 Req #4/#10).
    ///
    /// `WallpaperEngine` calls this on every `render_element` cycle
    /// and performs the swap before the render call. The swap is
    /// expected to be idempotent at the engine level — implementers
    /// may return `Some` repeatedly until swapped out.
    fn requested_fallback(&self) -> Option<FallbackKind> {
        None
    }

    /// Does this backend need the wallpaper-engine tick to keep
    /// driving render calls regardless of whether [`Self::requested_fallback`]
    /// has fired?
    ///
    /// Default `false` — suitable for static backends ([`super::ImageBackend`])
    /// where the kernel keeps scanning out the last-flipped framebuffer
    /// and no per-frame state advances.
    ///
    /// [`super::ShaderBackend`] and [`super::VideoBackend`] override this
    /// to `true`: a shader's `iTime` uniform advances every
    /// `begin_frame` call (so cadence == animation rate), and a video
    /// backend's decoder produces frames asynchronously that the render
    /// path must consume on every tick. Without this, the wallpaper-tick
    /// timer in `main.rs` would only call `render_one_frame` when a
    /// fallback swap fires, leaving shader/video frozen on the last
    /// frame whenever no Wayland client commits drive `frame_pending`
    /// — most visibly during the post-PrepareForShutdown window.
    fn wants_continuous_render(&self) -> bool {
        false
    }

    /// Notify the backend that a system event named `event_name` fired,
    /// carrying scalar `value`. A backend with event-bound uniforms
    /// records the fire (the shader backend stamps the time in its own
    /// `AutoTime` epoch and the value) and returns the GLSL uniform
    /// names it updated, so the caller can emit one
    /// `WallpaperUniformApplied` marker per uniform. Default: no
    /// event-bound uniforms, so nothing is updated.
    /// Video cues schedule a clip switch without writing uniforms.
    fn notify_event(&mut self, event_name: &str, value: f32) -> Vec<String> {
        let _ = (event_name, value);
        Vec::new()
    }
}

/// Stretch the texture across the desktop once. Keep fractional texels at
/// output boundaries, even for the video backend's 1×1 placeholder.
fn texture_source(
    viewport: Rectangle<i32, Logical>,
    desktop_size: Size<i32, Logical>,
    texture_size: Size<i32, Logical>,
) -> Rectangle<f64, Logical> {
    let desktop = desktop_size.to_f64();
    let texture = texture_size.to_f64();
    viewport
        .to_f64()
        .downscale((desktop.w, desktop.h))
        .upscale((texture.w, texture.h))
}

pub(super) fn texture_element(
    buffer: &TextureBuffer<GlesTexture>,
    texture_size: Size<i32, Logical>,
    viewport: Rectangle<i32, Logical>,
    desktop_size: Size<i32, Logical>,
) -> SceneElement {
    let src = texture_source(viewport, desktop_size, texture_size);
    SceneElement::Wallpaper(TextureRenderElement::from_texture_buffer(
        (0.0, 0.0),
        buffer,
        None,
        Some(src),
        Some(viewport.size),
        Kind::Unspecified,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::renderer::gles::GlesRenderer;
    use smithay::utils::{Logical, Rectangle, Size};

    #[test]
    fn texture_spans_outputs_with_fractional_source_edges() {
        let desktop = (3200, 1200).into();
        let texture = (5, 4).into();
        let source = |viewport| texture_source(viewport, desktop, texture);
        assert_eq!(
            source(Rectangle::from_size(desktop)),
            Rectangle::from_size(texture.to_f64())
        );
        assert_eq!(
            source(Rectangle::from_size((1200, 900).into())),
            Rectangle::new((0.0, 0.0).into(), (1.875, 3.0).into())
        );
        assert_eq!(
            source(Rectangle::new((1200, 0).into(), (2000, 1200).into())),
            Rectangle::new((1.875, 0.0).into(), (3.125, 4.0).into())
        );
    }

    /// Minimal backend that inherits every default. Verifies the
    /// trait's default `wants_continuous_render` is `false` — the
    /// behavior `ImageBackend` relies on without overriding.
    struct DefaultBackend;
    impl WallpaperBackend for DefaultBackend {
        fn render_element(
            &mut self,
            _renderer: &mut GlesRenderer,
            _viewport: Rectangle<i32, Logical>,
            _desktop_size: Size<i32, Logical>,
        ) -> io::Result<SceneElement> {
            unreachable!("DefaultBackend is for trait-method tests only")
        }
    }

    /// Backend that overrides `wants_continuous_render` to `true`.
    /// Verifies the override path compiles and dispatches correctly —
    /// the contract `ShaderBackend` and `VideoBackend` both rely on.
    struct ContinuousBackend;
    impl WallpaperBackend for ContinuousBackend {
        fn render_element(
            &mut self,
            _renderer: &mut GlesRenderer,
            _viewport: Rectangle<i32, Logical>,
            _desktop_size: Size<i32, Logical>,
        ) -> io::Result<SceneElement> {
            unreachable!("ContinuousBackend is for trait-method tests only")
        }
        fn wants_continuous_render(&self) -> bool {
            true
        }
    }

    #[test]
    fn wants_continuous_render_defaults_to_false() {
        assert!(!DefaultBackend.wants_continuous_render());
    }

    #[test]
    fn wants_continuous_render_can_be_overridden_to_true() {
        assert!(ContinuousBackend.wants_continuous_render());
    }

    /// Dynamic dispatch through a `Box<dyn WallpaperBackend>` reaches
    /// the override — this is what `WallpaperEngine` actually does
    /// (it stores `Option<Box<dyn WallpaperBackend>>`). Guards against
    /// a future regression where someone makes the method `Self`-bound.
    #[test]
    fn wants_continuous_render_dispatches_through_dyn_trait() {
        let static_b: Box<dyn WallpaperBackend> = Box::new(DefaultBackend);
        let continuous_b: Box<dyn WallpaperBackend> = Box::new(ContinuousBackend);
        assert!(!static_b.wants_continuous_render());
        assert!(continuous_b.wants_continuous_render());
    }
}
