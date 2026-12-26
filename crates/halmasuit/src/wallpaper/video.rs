//! Video wallpaper backend (Epic #12).
//!
//! Forks `halmasuit-decoder` as a sandboxed subprocess (the
//! decoder lives in a private user/net/mount namespace, under
//! rlimits, with PR_SET_NO_NEW_PRIVS set) and consumes decoded RGBA8
//! frames over a SOCK_SEQPACKET back-channel. Every frame is
//! validated (`bytes_len <= MAX_FRAME_BYTES` AND `width * height *
//! 4 == bytes_len`) before becoming a GLES texture.
//!
//! ## Lazy decoder spawn
//!
//! Both renders and wallpaper ticks can run as root before switch-root.
//! The relay checks the current identity on every launch, including
//! respawns. Until the compositor drops privileges, keep the placeholder
//! and leave the initial attempt available for the next render or tick.
//!
//! ## Frame-0 readiness
//!
//! The existing opaque 1×1 black placeholder covers the output during
//! initrd and until the first decoded frame. A failed respawn or an
//! exhausted restart budget leaves the last good frame available
//! until the engine switches to any configured fallback image.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::texture::{TextureBuffer, TextureRenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::utils::{Logical, Point, Rectangle, Size, Transform};
use tracing::{debug, error, info, warn};

use super::backend::{FallbackKind, WallpaperBackend};
use super::decoder_relay::{DecoderRelay, RelayError};
use crate::drm::SceneElement;

/// Video wallpaper backend. Owns the relay (lazily spawned post-
/// privilege-drop; see module doc) and the currently-uploaded
/// frame's GLES texture.
pub struct VideoBackend {
    /// Wallpaper source path, retained for the lazy
    /// [`DecoderRelay::spawn`] call.
    source: PathBuf,
    /// Relay slot, populated on the first [`Self::poll_pending`]
    /// after halmasuit's privilege drop. `RefCell<Option<...>>`
    /// because lazy-spawn happens through a `&self` method and the
    /// slot starts empty. Once spawned (or once spawn fails fatally
    /// — see `spawn_attempted` below), the slot stays as-is.
    relay: RefCell<Option<DecoderRelay>>,
    /// Stays false while waiting for the privilege drop. After a
    /// successful launch, the relay owns the restart budget.
    spawn_attempted: std::cell::Cell<bool>,
    /// Optional fallback image path to swap to when the decoder
    /// relay exhausts its restart budget (Epic #12 Req #4/#10).
    /// `None` keeps the last-good-frame / placeholder behavior;
    /// `Some(path)` makes [`Self::requested_fallback`] return
    /// `FallbackKind::Image(path)` once the relay is dead.
    fallback: Option<PathBuf>,
    /// Currently-uploaded GLES texture. Initially a 1×1 black
    /// placeholder so frame-0 has something to paint; replaced with
    /// each new decoded frame.
    current_buffer: TextureBuffer<GlesTexture>,
    /// Logical size of the current buffer (its texel extent). The
    /// `TextureRenderElement` needs an explicit `src` rect; passing
    /// `None` would default to the destination size and smear the
    /// edge texel.
    current_size: Size<i32, Logical>,
    /// Last-uploaded frame index, so we don't re-upload the same
    /// pixels twice when the decoder hasn't advanced.
    last_uploaded_idx: Option<u64>,
}

impl VideoBackend {
    /// Stage the source and placeholder. The decoder starts on the
    /// first render or keepalive tick after the privilege drop.
    ///
    /// # Errors
    ///
    /// Texture-import failures (placeholder allocation) are
    /// propagated. Decoder spawn failures are deferred and surface
    /// as a warning on the first eligible poll.
    pub fn new(
        renderer: &mut GlesRenderer,
        source: &Path,
        _loop_playback: bool,
        fallback: Option<PathBuf>,
    ) -> io::Result<Self> {
        // Phase A: always loop the wallpaper (decoder's loop_playback
        // = true sent unconditionally by DecoderRelay::spawn). The
        // _loop_playback parameter is reserved for the future
        // dynamic-config epic; for now we ignore it.

        // 1×1 black placeholder texture (RGBA). Stretched to the
        // output by `render_element`, this paints a black wallpaper
        // until the first decoded frame arrives.
        let placeholder = [0u8, 0u8, 0u8, 255u8];
        let buffer = TextureBuffer::from_memory(
            renderer,
            &placeholder,
            Fourcc::Abgr8888,
            (1, 1),
            false,
            1,
            Transform::Normal,
            None,
        )
        .map_err(|e| io::Error::other(format!("video placeholder texture: {e}")))?;

        Ok(Self {
            source: source.to_path_buf(),
            relay: RefCell::new(None),
            spawn_attempted: std::cell::Cell::new(false),
            fallback,
            current_buffer: buffer,
            current_size: Size::from((1, 1)),
            last_uploaded_idx: None,
        })
    }

    /// Waiting for the drop costs no spawn attempt. A real launch
    /// failure remains terminal to avoid retrying on every vblank.
    fn ensure_relay_spawned(&self) {
        if self.spawn_attempted.get() {
            return;
        }
        match DecoderRelay::spawn(&self.source) {
            Err(RelayError::AwaitingDrop) => return,
            Ok(relay) => {
                info!(
                    source = %self.source.display(),
                    "video wallpaper: decoder started after privilege drop"
                );
                *self.relay.borrow_mut() = Some(relay);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    source = %self.source.display(),
                    "video wallpaper: decoder spawn failed; keeping placeholder"
                );
            }
        }
        self.spawn_attempted.set(true);
    }
}

impl WallpaperBackend for VideoBackend {
    /// Video wallpapers need the wallpaper-engine tick to drive
    /// renders unconditionally: the decoder relay produces frames
    /// asynchronously, and `render_element` is what consumes them
    /// (via the `poll_frames()` call at the top + the GPU upload of
    /// the latest decoded frame). Without continuous renders, queued
    /// decoder frames pile up unused and the on-screen video freezes
    /// the moment the render path goes idle — most visibly during
    /// the post-PrepareForShutdown window when no Wayland client
    /// commits drive `frame_pending`.
    fn wants_continuous_render(&self) -> bool {
        true
    }

    fn requested_fallback(&self) -> Option<FallbackKind> {
        // Waiting for the privilege drop must never swap out video.
        let relay = self.relay.borrow();
        let relay_dead = relay.as_ref().is_some_and(DecoderRelay::is_dead);
        if relay_dead {
            self.fallback.clone().map(FallbackKind::Image)
        } else {
            None
        }
    }

    fn poll_pending(&self) {
        self.ensure_relay_spawned();
        if let Some(r) = self.relay.borrow().as_ref()
            && !r.is_dead()
        {
            r.poll_frames();
        }
    }

    fn render_element(
        &mut self,
        renderer: &mut GlesRenderer,
        output_size: Size<i32, Logical>,
    ) -> io::Result<SceneElement> {
        // Poll on vblank as well as the 100 ms keepalive so startup
        // after the drop and frame delivery needn't wait for the timer.
        self.poll_pending();

        // If a new frame is available, re-upload as the current
        // texture. The upload happens INSIDE the relay's
        // `latest_frame()` borrow so smithay's `from_memory` reads
        // the bytes directly out of the relay's buffer — avoids the
        // per-frame `Vec::clone()` (8 MiB at 1080p) the prior shape
        // forced. We rebuild TextureBuffer (rather than mutating in
        // place) — smithay's TextureBuffer doesn't expose a raw-
        // texel-update API, and the GPU driver makes the rebuild
        // cheap for stable sizes.
        let upload: Option<(u64, i32, i32, TextureBuffer<GlesTexture>)> =
            self.relay.borrow().as_ref().and_then(|r| {
                r.latest_frame().and_then(|frame| {
                    if Some(frame.frame_idx) == self.last_uploaded_idx {
                        return None;
                    }
                    let Ok(w_i32) = i32::try_from(frame.width) else {
                        error!(width = frame.width, "video: frame width > i32::MAX");
                        return None;
                    };
                    let Ok(h_i32) = i32::try_from(frame.height) else {
                        error!(height = frame.height, "video: frame height > i32::MAX");
                        return None;
                    };
                    match TextureBuffer::from_memory(
                        renderer,
                        &frame.bytes,
                        Fourcc::Abgr8888,
                        (w_i32, h_i32),
                        false,
                        1,
                        Transform::Normal,
                        None,
                    ) {
                        Ok(buffer) => Some((frame.frame_idx, w_i32, h_i32, buffer)),
                        Err(err) => {
                            // Log but keep the previous frame. A
                            // texture import failure shouldn't break
                            // the wallpaper.
                            error!(
                                error = %err,
                                "video: texture import failed; keeping last frame"
                            );
                            None
                        }
                    }
                })
            });
        if let Some((idx, w_i32, h_i32, buffer)) = upload {
            self.current_buffer = buffer;
            self.current_size = Size::from((w_i32, h_i32));
            self.last_uploaded_idx = Some(idx);
            debug!(
                frame_idx = idx,
                width = w_i32,
                height = h_i32,
                "video: uploaded frame"
            );
        }

        // 3. Render whatever's current (placeholder until first frame
        //    arrives; last good frame thereafter). Source = the
        //    texture's own extent (NOT None — same gotcha as
        //    ImageBackend), so smithay scales it to the full output.
        let src = Rectangle::<f64, Logical>::from_size(self.current_size.to_f64());
        Ok(SceneElement::Wallpaper(
            TextureRenderElement::from_texture_buffer(
                Point::<f64, smithay::utils::Physical>::from((0.0, 0.0)),
                &self.current_buffer,
                None,
                Some(src),
                Some(output_size),
                Kind::Unspecified,
            ),
        ))
    }
}
