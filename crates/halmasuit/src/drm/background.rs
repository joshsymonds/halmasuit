//! Per-output, compositor-private desktop wallpaper. Reuse the latest
//! complete image while the GPU works on at most one replacement.
//! Neither buffer is ever shared with a wallpaper subscriber.

use std::io;
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::texture::TextureBuffer;
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::utils::{Rectangle, Transform};

use super::{
    Fourcc, GlesRenderer, GlesTexture, SceneElement, TextureRenderElement, feed, render_sync,
};

struct Latest<T> {
    current: Option<T>,
    pending: Option<T>,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Self {
            current: None,
            pending: None,
        }
    }
}

impl<T> Latest<T> {
    const fn can_sample(&self) -> bool {
        self.pending.is_none()
    }

    fn poll(&mut self, ready: impl FnOnce(&T) -> io::Result<bool>) -> io::Result<Option<T>> {
        let Some(candidate) = self.pending.take() else {
            return Ok(None);
        };
        // Drop only the failed candidate on a fence query error.
        if ready(&candidate)? {
            return Ok(self.current.replace(candidate));
        }
        self.pending = Some(candidate);
        Ok(None)
    }
}

struct Sample {
    texture: GlesTexture,
    buffer: TextureBuffer<GlesTexture>,
    fence: SyncPoint,
}

#[derive(Default)]
pub(super) struct Background {
    images: Latest<Sample>,
    spare: Option<GlesTexture>,
    due: Option<Instant>,
    pub(super) requested: bool,
}

impl Background {
    /// A cache hit without damage produces no flip to wake the next
    /// draw. Poll at most once per refresh until the replacement lands.
    pub(super) fn retry(&self, now: Instant, period: Option<Duration>) -> Option<Instant> {
        (self.requested || !self.images.can_sample())
            .then(|| now + period.unwrap_or(Duration::from_millis(16)))
    }

    /// Never wait for wallpaper. Only a completed replacement gets a
    /// new element identity, so an unchanged image incurs no damage.
    pub(super) fn latest(&mut self) -> Option<SceneElement> {
        match self
            .images
            .poll(|sample| render_sync::reached(&sample.fence))
        {
            Ok(Some(old)) => self.spare = Some(old.texture),
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "discarding wallpaper fence"),
        }
        self.requested = self.images.can_sample() && self.due.is_none_or(|at| Instant::now() >= at);
        self.element()
    }

    fn element(&self) -> Option<SceneElement> {
        let current = self.images.current.as_ref()?;
        Some(SceneElement::Wallpaper(
            TextureRenderElement::from_texture_buffer(
                (0., 0.),
                &current.buffer,
                None,
                None,
                None,
                Kind::Unspecified,
            ),
        ))
    }

    /// Initial draw seeds the cache. Subsequent draws run after the
    /// client pass, with the current desktop clock, skipping missed ticks.
    pub(super) fn stage(
        &mut self,
        renderer: &mut GlesRenderer,
        size: [i32; 2],
        source: &SceneElement,
        next: Option<Instant>,
    ) -> io::Result<Option<SceneElement>> {
        self.requested = false;
        let [w, h] = size;
        let mut texture = match self.spare.take() {
            Some(texture) => texture,
            None => renderer
                .create_buffer(Fourcc::Abgr8888, (w, h).into())
                .map_err(io::Error::other)?,
        };
        let mut target = renderer.bind(&mut texture).map_err(io::Error::other)?;
        let fence = feed::draw(renderer, &mut target, size, source)?;
        drop(target);
        let buffer = TextureBuffer::from_texture(
            renderer,
            texture.clone(),
            1,
            Transform::Normal,
            Some(vec![Rectangle::from_size((w, h).into())]),
        );
        let sample = Sample {
            texture,
            buffer,
            fence,
        };
        self.due = next;
        // The first desktop composite already needs the wallpaper.
        // Consume that draw in GLES command order without a CPU wait.
        if self.images.current.is_none() {
            self.images.current = Some(sample);
            return Ok(self.element());
        }
        self.images.pending = Some(sample);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_wallpaper_rearms_only_while_waiting_for_an_image() {
        let mut cache = Background::default();
        let now = Instant::now();
        let period = Duration::from_millis(8);
        assert_eq!(cache.retry(now, Some(period)), None);
        cache.requested = true;
        assert_eq!(cache.retry(now, Some(period)), Some(now + period));
        assert!(cache.retry(now, None).unwrap() > now);
    }

    #[test]
    fn a_failed_fence_discards_only_the_candidate() {
        let mut images = Latest {
            current: Some(11),
            pending: Some(12),
        };
        assert!(
            images
                .poll(|_| Err(io::Error::other("fence failed")))
                .is_err()
        );
        assert_eq!(images.current, Some(11));
        assert!(images.can_sample());
    }

    #[test]
    fn slow_wallpaper_never_consumes_a_client_slot_or_queues_a_backlog() {
        let mut slow = Latest {
            current: Some(0),
            pending: Some(1),
        };
        let mut fast = Latest {
            current: Some(0),
            pending: None,
        };
        for frame in 1..=120 {
            assert_eq!(slow.poll(|_| Ok(false)).unwrap(), None);
            assert_eq!(slow.current, Some(0));
            assert!(!slow.can_sample());
            assert!(fast.can_sample());
            fast.pending = Some(frame);
            assert_eq!(fast.poll(|_| Ok(true)).unwrap(), Some(frame - 1));
            assert_eq!(fast.current, Some(frame));
        }
        assert_eq!(slow.poll(|_| Ok(true)).unwrap(), Some(0));
        assert!(slow.can_sample());
        slow.pending = Some(121);
        assert_eq!(slow.poll(|_| Ok(true)).unwrap(), Some(1));
        assert_eq!(slow.current, Some(121));
    }
}
