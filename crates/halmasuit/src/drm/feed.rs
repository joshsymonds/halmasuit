//! One sample in progress per output. Only draw the engine element. A
//! DMA target is writable by the desktop forever and can never be a host
//! scene element. Only the private SHM staging texture can serve both.

mod dma;
#[cfg(feature = "preview")]
pub mod preview;

use std::fs::File;
use std::io;
use std::os::unix::net::UnixStream;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use halmasuit::wallpaper_wire::{self as wire, FRAME, STATIC};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer, Fourcc};
use smithay::backend::egl::fence::EGLFence;
use smithay::backend::renderer::element::texture::{TextureBuffer, TextureRenderElement};
use smithay::backend::renderer::element::{Element, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesMapping, GlesRenderer, GlesTarget, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, ExportMem, Frame, Offscreen, Renderer};
use smithay::output::Output;
use smithay::utils::{Rectangle, Transform};

use super::{DrmBackend, SceneElement, timing, xrgb_le_to_color32f};
use crate::HALMASUIT_BRAND_CLEAR;
use crate::wallpaper_feed::Subscription;

enum Pixels {
    Dma(Dmabuf),
    Shm(GlesMapping),
}

#[derive(Default)]
pub(super) struct Feed {
    pub(super) requested: bool,
    owner: Weak<Subscription>,
    pool: dma::Pool<Dmabuf>,
    prepared: Option<dma::Preparation<Dmabuf>>,
    target: Option<Dmabuf>,
    pending: Option<(Pixels, EGLFence, u8)>,
    image: Option<File>,
    last_readback: Option<Instant>,
    pub(super) next_sample: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    Scene,
    Export,
}

impl Feed {
    pub(super) fn subscribed(&self) -> bool {
        self.owner.strong_count() != 0
    }

    // Keep the request and its private target until all ready displays
    // have submitted their work. Only a backend retaining this exact
    // sample can serve a second visit without another draw.
    pub(super) fn take_sample(&mut self, pass: Pass, cached: bool) -> bool {
        (pass == Pass::Export || !cached) && std::mem::take(&mut self.requested)
    }

    // Never copy the same cached animation frame on each client callback.
    // Keep the readback bandwidth limit independent of the shader rate.
    fn due(&self) -> Option<Instant> {
        self.next_sample
            .max(self.last_readback.map(|at| at + PERIOD))
    }

    pub(super) fn sample(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        source: SceneElement,
        animated: bool,
        timing: Option<&mut timing::Timing>,
    ) -> SceneElement {
        let timer = timing.map(|t| (t, timing::now_us()));
        let size = crate::desktop::viewport(output).size;
        let kind = if animated { FRAME } else { STATIC };
        let result = self.render(renderer, [size.w, size.h], &source, kind);
        if let Some((timing, start)) = timer {
            timing.sampled(start);
        }
        match result {
            Ok(None) => source,
            Ok(Some(texture)) => {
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

    fn render(
        &mut self,
        renderer: &mut GlesRenderer,
        size: [i32; 2],
        source: &SceneElement,
        kind: u8,
    ) -> io::Result<Option<GlesTexture>> {
        let dma = self.target.take();
        if !matches!(
            source,
            SceneElement::Wallpaper(_) | SceneElement::WallpaperShader(_)
        ) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let [w, h] = size;
        wire::length(w, h).ok_or(io::ErrorKind::InvalidInput)?;
        if let Some(mut buffer) = dma {
            match render_dma(renderer, &mut buffer, size, source) {
                Ok(fence) => {
                    self.pending = Some((Pixels::Dma(buffer), fence, kind));
                    return Ok(None);
                }
                Err(error) => tracing::debug!(%error, "wallpaper DMA draw failed, using SHM"),
            }
        }
        self.last_readback = Some(Instant::now());
        let mut tex: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (w, h).into())
            .map_err(io::Error::other)?;
        let mut target = renderer.bind(&mut tex).map_err(io::Error::other)?;
        drop(draw(renderer, &mut target, size, source)?);
        let mapping = renderer
            .copy_framebuffer(
                &target,
                Rectangle::from_size((w, h).into()),
                Fourcc::Abgr8888,
            )
            .map_err(io::Error::other)?;
        let fence = EGLFence::create(renderer.egl_context().display()).map_err(io::Error::other)?;
        fence
            .client_wait(Some(Duration::ZERO), true)
            .map_err(io::Error::other)?;
        drop(target);
        self.pending = Some((Pixels::Shm(mapping), fence, kind));
        Ok(Some(tex))
    }

    fn ready(
        &mut self,
        renderer: &mut GlesRenderer,
        peer: &Rc<Subscription>,
        socket: &UnixStream,
    ) -> io::Result<bool> {
        let Some((_, fence, _)) = &self.pending else {
            return Ok(false);
        };
        if !fence
            .client_wait(Some(Duration::ZERO), false)
            .map_err(io::Error::other)?
        {
            return Ok(false);
        }
        let (pixels, _, kind) = self.pending.take().expect("checked above");
        match pixels {
            Pixels::Dma(buffer) => {
                let lease = peer.next_lease()?;
                let plane = wire::Plane {
                    modifier: u64::from(buffer.format().modifier),
                    stride: buffer.strides().next().unwrap(),
                    lease,
                    still: kind == STATIC,
                };
                wire::send(socket, &plane.encode(), &buffer.handles().next().unwrap())?;
                self.pool.publish(peer, lease, buffer);
            }
            Pixels::Shm(mapping) => {
                let bytes = renderer.map_texture(&mapping).map_err(io::Error::other)?;
                let frame = wire::immutable(bytes)?;
                wire::send(socket, &[kind], &frame)?;
                if kind == STATIC {
                    self.image = Some(frame);
                }
            }
        }
        Ok(true)
    }
}

fn render_dma(
    renderer: &mut GlesRenderer,
    buffer: &mut Dmabuf,
    size: [i32; 2],
    source: &SceneElement,
) -> io::Result<EGLFence> {
    let mut target = renderer.bind(buffer).map_err(io::Error::other)?;
    // Smithay flushes the queue when exporting this fence. No FD is
    // published until a later turn observes completion.
    draw(renderer, &mut target, size, source)?
        .get::<EGLFence>()
        .cloned()
        .ok_or_else(|| io::ErrorKind::Unsupported.into())
}

pub(super) fn draw(
    renderer: &mut GlesRenderer,
    target: &mut GlesTarget<'_>,
    size: [i32; 2],
    source: &SceneElement,
) -> io::Result<SyncPoint> {
    let area = Rectangle::from_size(<(i32, i32)>::from(size).into());
    let mut frame = renderer
        .render(target, area.size, Transform::Normal)
        .map_err(io::Error::other)?;
    // Initialize every texel, even if a custom fragment shader discards.
    frame
        .clear(xrgb_le_to_color32f(HALMASUIT_BRAND_CLEAR), &[area])
        .map_err(io::Error::other)?;
    // Match the scene renderer's coverage. Hexrain declares the entire
    // target opaque, even when its intermediate texture has fractional
    // alpha. Blending it again here would tint the desktop with the clear.
    let opaque = source.opaque_regions(1.0.into());
    source
        .draw(&mut frame, source.src(), area, &[area], &opaque, None)
        .map_err(io::Error::other)?;
    frame.finish().map_err(io::Error::other)
}

const PERIOD: Duration = Duration::from_millis(33);

impl DrmBackend {
    /// Prepare private export targets in parallel with the desktop starting.
    /// No listener or client handles are involved. Dropping the feed cancels
    /// delivery, and a slow or failed allocation never holds up the swap.
    pub(crate) fn prepare_wallpaper_targets(&mut self) {
        if !self.wallpaper.has_backend() {
            return;
        }
        let layouts = dma::layouts(&self.renderer);
        if layouts.is_empty() {
            return;
        }
        let jobs: Vec<_> = self
            .outputs
            .iter_mut()
            .map(|head| {
                let size = crate::desktop::viewport(&head.output).size;
                let (prepared, tx) = dma::Preparation::new();
                head.feed.prepared = Some(prepared);
                ([size.w, size.h], tx)
            })
            .collect();
        let mut allocator = self.wallpaper_allocator.clone();
        let result = std::thread::Builder::new()
            .name("wallpaper-gbm".into())
            .spawn(move || {
                for _ in 0..wire::SLOTS {
                    for (size, tx) in &jobs {
                        let Ok(buffer) = dma::allocate(&mut allocator, *size, &layouts) else {
                            return;
                        };
                        if tx.send(buffer).is_err() {
                            return;
                        }
                    }
                }
            });
        if let Err(error) = result {
            tracing::debug!(%error, "wallpaper allocation deferred to first pull");
        }
    }

    pub(crate) fn prime_wallpaper_target(&mut self) {
        for surface in &mut self.outputs {
            if let Some(prepared) = &mut surface.feed.prepared
                && prepared.prime(&mut self.renderer)
            {
                break;
            }
        }
    }

    /// Only a pending foreground pull needs a deadline. Once a transfer is
    /// queued its GL fence has no calloop fd; check readiness without waiting.
    pub(crate) fn next_pull(&self, head: usize) -> Instant {
        let feed = &self.outputs[head].feed;
        let now = Instant::now();
        if feed.pending.is_none()
            && !feed.requested
            && let Some(deadline) = feed.due().filter(|at| *at > now)
        {
            return deadline;
        }
        now + Duration::from_millis(2)
    }

    pub(crate) fn retain_wallpaper(&mut self, foreground: u32) {
        for surface in &mut self.outputs {
            let feed = &mut surface.feed;
            feed.pool.retain(foreground);
            if feed
                .owner
                .upgrade()
                .is_none_or(|peer| peer.pid != foreground)
            {
                feed.pending = None;
                feed.target = None;
                feed.requested = false;
            }
        }
    }

    pub(crate) fn release_wallpaper(&mut self, peer: &Rc<Subscription>, lease: u64) {
        self.outputs[peer.head].feed.pool.release(peer, lease);
    }

    pub(crate) fn pull_wallpaper(
        &mut self,
        peer: &Rc<Subscription>,
        socket: &UnixStream,
        mut modifiers: &[u64],
    ) -> io::Result<bool> {
        let surface = &mut self.outputs[peer.head];
        let feed = &mut surface.feed;
        if feed.requested {
            return Ok(false);
        }
        if feed.pending.is_some() {
            if !feed.owner.ptr_eq(&Rc::downgrade(peer)) {
                return Ok(false);
            }
            let timer = surface.cadence.as_mut().map(|t| (t, timing::now_us()));
            let result = feed.ready(&mut self.renderer, peer, socket);
            if let Some((timing, start)) = timer {
                timing.ready(start);
            }
            if result.is_err() && matches!(feed.pending, Some((Pixels::Dma(_), _, _))) {
                // Fence query failed. Discard this allocation and retry the
                // same pull through a fresh private SHM staging texture.
                feed.pending = None;
                modifiers = &[];
            } else {
                return result;
            }
        }
        if modifiers.is_empty()
            && let Some(image) = &feed.image
        {
            wire::send(socket, &[STATIC], image)?;
            return Ok(true);
        }
        // Bound readback bandwidth even if a client ignores frame callbacks.
        if feed.due().is_some_and(|at| at > Instant::now()) {
            return Ok(false);
        }
        let viewport = crate::desktop::viewport(&surface.output);
        if modifiers.is_empty() {
            feed.prepared = None;
        } else {
            feed.target = match feed.pool.acquire(
                peer,
                modifiers,
                &mut feed.prepared,
                &self.renderer,
                &mut self.wallpaper_allocator,
                [viewport.size.w, viewport.size.h],
            ) {
                Ok(target) => Some(target),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) => {
                    tracing::info!(%error, head = peer.head, "wallpaper DMA unavailable, using SHM");
                    None
                }
            };
        }
        feed.owner = Rc::downgrade(peer);
        // Scheduled rendering consumes the pull independently of scene
        // damage. An opaque desktop can export without a scanout.
        if self.wallpaper.wants_continuous_render() {
            feed.requested = true;
        } else {
            // Static scanout may be idle indefinitely. Sample its existing
            // texture once without scheduling a repaint.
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
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_wallpaper_waits_for_the_export_pass_without_losing_the_pull() {
        let mut feed = Feed::default();
        assert!(!feed.take_sample(Pass::Scene, true));
        feed.requested = true;
        assert!(!feed.take_sample(Pass::Scene, true));
        assert!(feed.requested);
        assert!(feed.take_sample(Pass::Export, true));
        assert!(!feed.take_sample(Pass::Export, true));

        // A live decoder may advance on every call. Sample it exactly once.
        feed.requested = true;
        assert!(feed.take_sample(Pass::Scene, false));
        assert!(!feed.take_sample(Pass::Export, false));
        // A covered head can go straight to the export pass.
        feed.requested = true;
        assert!(feed.take_sample(Pass::Export, false));
    }

    #[test]
    fn export_follows_the_next_distinct_sample_and_respects_readback_rate() {
        let now = Instant::now();
        let mut feed = Feed {
            next_sample: Some(now + PERIOD * 2),
            ..Feed::default()
        };
        assert_eq!(feed.due(), feed.next_sample);
        feed.last_readback = Some(now);
        assert_eq!(feed.due(), feed.next_sample);
        feed.next_sample = None;
        assert_eq!(feed.due(), Some(now + PERIOD));
        feed.last_readback = None;
        assert_eq!(feed.due(), None);
    }
}
