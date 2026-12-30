//! Seamless adaptive sync on one CRTC. A visible fullscreen window is
//! a hint. Neither the hint nor a successful TEST_ONLY is a flip.
use smithay::backend::drm::{DrmSurface, VrrSupport};
use smithay::reexports::drm::control::{Device as _, connector};

use super::{DrmBackend, OutputSurface, Scanout};
use crate::refresh::Listener;

#[derive(Debug, Default)]
pub(super) struct Adaptive {
    supported: bool,
    requested: bool,
    pub(super) enabled: bool,
    waiting: Option<(u64, bool)>,
    refused: Option<bool>,
}

impl Adaptive {
    pub(super) fn detect(scanout: &Scanout, connector: connector::Handle) -> Self {
        let supported = std::env::var("HALMASUIT_FULLSCREEN_VRR").as_deref() == Ok("1")
            && matches!(scanout, Scanout::Compositor(c)
                if matches!(c.vrr_supported(connector), Ok(VrrSupport::Supported)));
        Self {
            supported,
            ..Self::default()
        }
    }

    const fn target(&self) -> bool {
        self.supported && self.requested
    }

    const fn queued(&mut self, cookie: u64, staged: bool) {
        if self.waiting.is_none() && self.enabled != staged {
            self.waiting = Some((cookie, staged));
        }
    }

    fn confirm(&mut self, cookie: u64, read: impl FnOnce() -> Option<bool>) -> bool {
        let Some((pending, staged)) = self.waiting else {
            return false;
        };
        if cookie != pending {
            return false;
        }
        self.waiting = None;
        let actual = read();
        if actual != Some(staged) {
            // Never leave an unverified enable staged on the next commit.
            self.supported = false;
        }
        self.enabled = actual.unwrap_or(false);
        true
    }
}

fn read_enabled(surface: &DrmSurface) -> Option<bool> {
    surface
        .get_properties(surface.crtc())
        .ok()?
        .iter()
        .find_map(|(&id, &raw)| {
            (surface.get_property(id).ok()?.name().to_bytes() == b"VRR_ENABLED").then_some(raw != 0)
        })
}

impl OutputSurface {
    pub(super) fn request_vrr(&mut self, requested: bool) {
        if self.vrr.requested != requested {
            self.vrr.requested = requested;
            self.vrr.refused = None;
            tracing::info!(connector = %self.output.name(), requested, supported = self.vrr.supported, "fullscreen VRR request");
            self.redraw.dirty |= self.vrr.supported;
        }
    }

    // Only change Smithay's pending state when there is no older queued
    // frame that could be submitted with the new property.
    pub(super) fn prepare_vrr(&mut self) -> bool {
        let Scanout::Compositor(c) = &mut self.scanout else {
            return false;
        };
        let target = self.vrr.target();
        if self.presentation.in_flight()
            || self.vrr.refused == Some(target)
            || c.surface().commit_pending()
        {
            return false;
        }
        if c.vrr_enabled() != target {
            let prior = c.vrr_enabled();
            if let Err(error) = c.use_vrr(target) {
                tracing::warn!(connector = %self.output.name(), target, %error, "VRR test failed");
                self.vrr.supported = false;
                self.vrr.refused = Some(target);
                self.refresh_dirty = true;
                return false;
            }
            // Smithay tries a second TEST_ONLY with ALLOW_MODESET on failure.
            // Never promote that state to a modeset for an appearance hint.
            if c.surface().commit_pending() {
                if let Err(error) = c.use_vrr(prior) {
                    tracing::warn!(%error, "failed to restore prior VRR setting");
                }
                self.vrr.supported = false;
                self.vrr.refused = Some(target);
                self.refresh_dirty = true;
                tracing::warn!(connector = %self.output.name(), "VRR requires a modeset");
                return false;
            }
            c.reset_buffer_ages();
            return true;
        }
        false
    }

    // If the real submit rejects an otherwise tested enable, give the
    // same scene another chance at fixed refresh, including static content.
    pub(super) fn recover_vrr(&mut self) {
        if let Scanout::Compositor(c) = &self.scanout
            && self.vrr.supported
            && c.vrr_enabled()
        {
            self.vrr.supported = false;
            self.vrr.waiting = None;
            self.refresh_dirty = true;
            self.redraw.dirty = true;
        }
    }

    pub(super) fn queue_vrr(&mut self, cookie: u64) {
        if let Scanout::Compositor(c) = &self.scanout {
            self.vrr.queued(cookie, c.vrr_enabled());
        }
    }

    pub(super) fn finish_vrr(&mut self, cookie: Option<u64>) {
        let Scanout::Compositor(c) = &self.scanout else {
            return;
        };
        let Some(cookie) = cookie else {
            self.vrr.waiting = None;
            return;
        };
        if self.vrr.confirm(cookie, || read_enabled(c.surface())) {
            tracing::info!(connector = %self.output.name(), supported = self.vrr.supported,
                enabled = self.vrr.enabled, "fullscreen VRR flip");
            self.refresh_dirty = true;
        }
        self.redraw.dirty |=
            self.vrr.target() != c.vrr_enabled() && self.vrr.refused != Some(self.vrr.target());
    }

    pub(super) fn report_vrr(&mut self, listener: &Listener, selected: bool) {
        listener.status(
            self.output.name(),
            self.vrr.supported,
            selected && self.vrr.enabled,
        );
        self.refresh_dirty = false;
    }
}

impl DrmBackend {
    pub fn observe_refresh(&mut self, listener: Option<Listener>) {
        if self.refresh_listener == listener {
            return;
        }
        for head in &mut self.outputs {
            if let Some(old) = &self.refresh_listener {
                head.report_vrr(old, false);
            }
            if let Some(new) = &listener {
                head.report_vrr(new, true);
            }
        }
        self.refresh_listener = listener;
    }

    pub fn update_vrr(&mut self, eligible: impl Fn(&str) -> bool) {
        for head in &mut self.outputs {
            head.request_vrr(eligible(&head.output.name()));
        }
    }

    pub fn clear_vrr(&mut self) {
        for head in &mut self.outputs {
            head.request_vrr(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_flip_confirms_an_enable() {
        let mut head = Adaptive {
            supported: true,
            requested: true,
            ..Adaptive::default()
        };
        head.queued(3, head.target());
        head.queued(4, head.target());
        assert!(!head.confirm(2, || panic!()));
        assert!(!head.enabled);
        head.requested = false;
        assert!(head.confirm(3, || Some(true)));
        assert!(head.enabled && !head.target());
        head.queued(5, head.target());
        assert!(head.confirm(5, || Some(false)));
        assert!(!head.enabled);
    }

    #[test]
    fn unsupported_or_unconfirmed_heads_stay_fixed() {
        for readback in [None, Some(false)] {
            let mut head = Adaptive {
                requested: true,
                ..Adaptive::default()
            };
            assert!(!head.target());
            head.supported = true;
            head.queued(1, true);
            assert!(head.confirm(1, || readback));
            assert!(!head.target() && !head.enabled);
        }
    }
}
