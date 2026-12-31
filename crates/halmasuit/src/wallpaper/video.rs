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
//! Check the non-root identity before every launch, including respawns.
//! Cue files are opened once, after this check. No event carries a path.
//!
//! ## Frame-0 readiness
//!
//! The existing opaque 1×1 black placeholder covers the output during
//! initrd and until the first decoded frame. A failed respawn or an
//! exhausted restart budget leaves the last good frame available
//! until the engine switches to any configured fallback image.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::texture::TextureBuffer;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::utils::{Logical, Rectangle, Size, Transform};
use tracing::{debug, error, info, warn};

use super::backend::{FallbackKind, Retained, WallpaperBackend, texture_element};
use super::config::VideoCue;
use super::decoder_relay::{DecoderRelay, IpcError, RelayError};
use crate::drm::SceneElement;

/// Video wallpaper backend. Owns the relay (lazily spawned post-
/// privilege-drop; see module doc) and the currently-uploaded
/// frame's GLES texture.
pub struct VideoBackend {
    /// Wallpaper source path, retained for the lazy
    /// [`DecoderRelay::spawn`] call.
    source: PathBuf,
    loop_playback: bool,
    relay: Option<DecoderRelay>,
    spawn_attempted: bool,
    cues: HashMap<String, VideoCue>,
    files: HashMap<PathBuf, File>,
    pending: Option<(Instant, String)>,
    /// Optional fallback image path to swap to when the decoder
    /// relay exhausts its restart budget (Epic #12 Req #4/#10).
    /// `None` keeps the last-good-frame / placeholder behavior;
    /// `Some(path)` makes [`Self::requested_fallback`] return
    /// `FallbackKind::Image(path)` once the relay is dead.
    fallback: Option<PathBuf>,
    /// Currently-uploaded GLES texture. Initially a 1×1 black
    /// placeholder so frame-0 has something to paint; replaced with
    /// each new decoded frame.
    current_buffer: Arc<TextureBuffer<GlesTexture>>,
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
        loop_playback: bool,
        cues: HashMap<String, VideoCue>,
        fallback: Option<PathBuf>,
    ) -> io::Result<Self> {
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
            loop_playback,
            relay: None,
            spawn_attempted: false,
            files: HashMap::new(),
            cues,
            pending: None,
            fallback,
            current_buffer: Arc::new(buffer),
            current_size: Size::from((1, 1)),
            last_uploaded_idx: None,
        })
    }

    /// Waiting for the drop costs no spawn attempt. A real launch
    /// failure remains terminal to avoid retrying on every vblank.
    fn ensure_relay_spawned(&mut self) {
        if self.spawn_attempted {
            return;
        }
        match DecoderRelay::spawn(&self.source, self.loop_playback) {
            Err(RelayError::AwaitingDrop) => return,
            Ok(relay) => {
                info!(
                    source = %self.source.display(),
                    "video wallpaper: decoder started after privilege drop"
                );
                self.relay = Some(relay);
                for cue in self.cues.values() {
                    if self.files.contains_key(&cue.source) {
                        continue;
                    }
                    match File::open(&cue.source) {
                        Ok(file) => {
                            self.files.insert(cue.source.clone(), file);
                        }
                        Err(e) => {
                            warn!(source = %cue.source.display(), error=%e, "video wallpaper: clip unavailable");
                        }
                    }
                }
            }
            Err(err) => {
                warn!(
                    error = %err,
                    source = %self.source.display(),
                    "video wallpaper: decoder spawn failed; keeping placeholder"
                );
            }
        }
        self.spawn_attempted = true;
    }

    fn play_due_clip(&mut self, now: Instant) {
        let Some((at, event)) = self.pending.as_ref() else {
            return;
        };
        if now < *at {
            return;
        }
        let Some(relay) = &mut self.relay else { return };
        let cue = &self.cues[event];
        if let Some(file) = self.files.get(&cue.source) {
            match relay.switch(cue, file) {
                Ok(false) => {}
                Ok(true) => {
                    info!(event, source = %cue.source.display(), "video wallpaper: switched clip");
                }
                Err(IpcError::Io(nix::errno::Errno::EAGAIN)) => return,
                Err(err) => warn!(%err,"video wallpaper: could not switch clip"),
            }
        }
        self.pending = None;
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

    fn notify_event(&mut self, name: &str, _value: f32) -> Vec<String> {
        if let Some(cue) = self.cues.get(name) {
            let delay = Duration::from_millis(cue.delay_ms.into());
            self.pending = Some((Instant::now() + delay, name.to_owned()));
        }
        Vec::new()
    }

    fn requested_fallback(&self) -> Option<FallbackKind> {
        // Waiting for the privilege drop must never swap out video.
        let relay_dead = self.relay.as_ref().is_some_and(DecoderRelay::is_dead);
        if relay_dead {
            self.fallback.clone().map(FallbackKind::Image)
        } else {
            None
        }
    }

    fn poll_pending(&mut self) {
        self.ensure_relay_spawned();
        self.play_due_clip(Instant::now());
        if let Some(r) = self.relay.as_ref()
            && !r.is_dead()
        {
            r.poll_frames();
        }
    }

    fn retained(
        &self,
        viewport: Rectangle<i32, Logical>,
        canvas: Size<i32, Logical>,
    ) -> Option<Retained> {
        Some(Retained {
            buffer: Arc::clone(&self.current_buffer),
            pixels: self.current_size,
            viewport,
            canvas,
        })
    }

    fn render_element(
        &mut self,
        renderer: &mut GlesRenderer,
        viewport: Rectangle<i32, Logical>,
        desktop_size: Size<i32, Logical>,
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
            self.relay.as_ref().and_then(|r| {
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
            self.current_buffer = Arc::new(buffer);
            self.current_size = Size::from((w_i32, h_i32));
            self.last_uploaded_idx = Some(idx);
            debug!(
                frame_idx = idx,
                width = w_i32,
                height = h_i32,
                "video: uploaded frame"
            );
        }

        Ok(texture_element(
            &self.current_buffer,
            self.current_size,
            viewport,
            desktop_size,
        ))
    }
}
