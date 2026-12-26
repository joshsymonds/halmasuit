//! Keep a live display routed until the first compositor buffer is ready.
use std::collections::HashMap;
use std::io;

use smithay::backend::drm::{DrmDevice, DrmSurface};
use smithay::reexports::drm::control::{Device as _, Mode, ResourceHandles, connector, crtc};

use super::connector_short_name;

type Routes = HashMap<connector::Handle, crtc::Info>;

/// Reserve *all* configured heads before assigning idle connectors. In particular
/// a pinned primary must not steal a secondary monitor's live controller.
pub(super) fn inherit(
    drm: &mut DrmDevice,
    resources: &ResourceHandles,
    connected: &[connector::Info],
) -> io::Result<Routes> {
    let snapshot = if drm.is_atomic() {
        read_routes(drm, resources, connected)
    } else {
        Err(io::Error::other("legacy KMS cannot test without switching"))
    };
    match snapshot {
        Ok(routes) => Ok(routes),
        Err(error) => {
            // Clones and stale bindings can't safely be split by independent
            // per-output commits. Use Smithay's old initialization in this case.
            tracing::warn!(%error, "DRM takeover: resetting incompatible display state");
            drm.reset_state().map_err(io::Error::other)?;
            Ok(Routes::new())
        }
    }
}

fn read_routes(
    drm: &DrmDevice,
    resources: &ResourceHandles,
    connected: &[connector::Info],
) -> io::Result<Routes> {
    let mut configured = HashMap::new();
    for &handle in resources.crtcs() {
        let head = drm.get_crtc(handle)?;
        if let Some(mode) = head.mode() {
            // A configured controller can still be powered down. Smithay
            // also checks ACTIVE when deciding whether to permit a modeset.
            let active = drm.get_properties(handle).ok().and_then(|props| {
                props.iter().find_map(|(&id, &raw)| {
                    (drm.get_property(id).ok()?.name().to_bytes() == b"ACTIVE").then_some(raw != 0)
                })
            });
            tracing::info!(crtc = ?handle, ?active, ?mode, flags = ?mode.flags(), fb = ?head.framebuffer(),
                "DRM takeover: configured controller");
            configured.insert(handle, head);
        }
    }
    let mut routes = Routes::new();
    for info in connected {
        let Some(encoder) = info.current_encoder() else {
            continue;
        };
        let Some(handle) = drm.get_encoder(encoder)?.crtc() else {
            continue;
        };
        let Some(head) = configured.remove(&handle) else {
            return Err(io::Error::other("cloned or inactive display controller"));
        };
        if info.modes().is_empty() {
            return Err(io::Error::other("active connector has no advertised modes"));
        }
        routes.insert(info.handle(), head);
    }
    if !configured.is_empty() {
        return Err(io::Error::other(
            "configured controller without a connected output",
        ));
    }
    Ok(routes)
}

// A mode read back from a CRTC may lack the connector's PREFERRED flag or
// have a different name. Smithay compares the entire mode struct. Retain
// the original struct only if it drives the desired signal, including sync.
pub(super) fn select_mode(current: Option<Mode>, desired: Mode) -> Mode {
    current
        .filter(|m| {
            m.size() == desired.size()
                && m.clock() == desired.clock()
                && m.hsync() == desired.hsync()
                && m.vsync() == desired.vsync()
                && m.hskew() == desired.hskew()
                && m.vscan() == desired.vscan()
                && m.flags() == desired.flags()
        })
        .unwrap_or(desired)
}

pub(super) fn probe(surface: &DrmSurface, info: &connector::Info) -> bool {
    if surface.is_legacy() {
        return false;
    }
    let connector = connector_short_name(info);
    let page_flip = !surface.commit_pending();
    // Keep the current planes for this TEST_ONLY routing probe. A successful
    // probe doesn't prove that the new framebuffer works. Only report takeover
    // once the real page flip (also without ALLOW_MODESET) completes.
    let probe = surface.test_state([], false);
    let current = surface.current_mode();
    tracing::info!(target: "halmasuit", %connector, crtc = ?surface.crtc(),
        prior_w = current.size().0, prior_h = current.size().1, prior_hz = current.vrefresh(),
        route_ok = probe.is_ok(), ?probe, page_flip,
        "DRM takeover: tested routing without ALLOW_MODESET");
    page_flip
}

/// Atomic without ALLOW_MODESET returns EINVAL when a switch is needed.
/// Don't blank a monitor on transient errors such as EBUSY.
pub(super) fn requires_modeset(error: &smithay::backend::drm::DrmError) -> bool {
    matches!(error, smithay::backend::drm::DrmError::Access(e)
        if e.source.kind() == io::ErrorKind::InvalidInput)
}
