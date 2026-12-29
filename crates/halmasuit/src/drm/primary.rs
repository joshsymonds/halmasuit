//! Only broaden primary-plane import for one opaque desktop surface.
//! Smithay still owns framebuffer export, plane tests and buffer lifetime.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Fourcc, Modifier};
use smithay::backend::drm::compositor::FrameFlags;
use smithay::backend::drm::exporter::gbm::NodeFilter;
use smithay::backend::renderer::element::{
    Element, Kind, RenderElementPresentationState, RenderElementStates, RenderingReason,
};
use smithay::utils::{Physical, Rectangle, Size, Transform};
use smithay::wayland::dmabuf::get_dmabuf;

use super::{OutputSurface, Repaint, Scanout, SceneElement};

// A Wayland DMA-BUF may have no sampling-device hint. NodeFilter::None
// rejects even those buffers. The single-device GBM path can try import
// on its own card. Split rendering never uses this exporter.
pub(super) const IMPORT_NODES: NodeFilter = NodeFilter::All;

const fn flags(candidate: bool) -> FrameFlags {
    // Smithay exports an opaque primary with the X counterpart of the
    // EGL format. Even ARGB8888 -> XRGB8888 fails exact slot equality.
    // Keep overlay promotion off, including when primary import fails.
    let cursor = FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    if candidate {
        cursor.union(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY)
    } else {
        cursor
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fallback {
    Scene,
    Buffer,
    Format,
    Rejected,
    Other,
}

pub(super) struct Submission {
    pub(super) can_defer: bool,
    candidate: Result<usize, Fallback>,
}

impl Submission {
    pub(super) fn new(
        surface: &OutputSurface,
        elements: &[SceneElement],
        repaint: Repaint,
        desktop: bool,
    ) -> Self {
        // An outstanding flip can promote a successor while we wait on
        // GLES. Keep initial scanout and immediate transitions synchronous.
        let can_defer = matches!(repaint, Repaint::Scheduled)
            && !surface.presentation.in_flight()
            && !surface.inherited_flip;
        let candidate = if desktop
            && can_defer
            && surface.presentation.can_coalesce()
            && surface.dissolve.is_none()
            && matches!(&surface.scanout, Scanout::Compositor(c) if !c.surface().is_legacy())
        {
            let size = surface
                .output
                .current_mode()
                .expect("configured output")
                .size;
            candidate(elements, size)
        } else {
            Err(Fallback::Scene)
        };
        Self {
            can_defer,
            candidate,
        }
    }

    pub(super) const fn flags(&self) -> FrameFlags {
        flags(self.candidate.is_ok())
    }

    pub(super) const fn rejected(&mut self) {
        self.candidate = Err(Fallback::Rejected);
    }

    // Only called for a swapchain result with timing enabled.
    pub(super) fn fallback(
        &self,
        elements: &[impl Element],
        states: &RenderElementStates,
    ) -> Fallback {
        let index = match self.candidate {
            Ok(index) => index,
            Err(reason) => return reason,
        };
        match states
            .states
            .get(elements[index].id())
            .map(|s| s.presentation_state)
        {
            Some(RenderElementPresentationState::Rendering {
                reason: Some(RenderingReason::FormatUnsupported),
            }) => Fallback::Format,
            Some(RenderElementPresentationState::Rendering {
                reason: Some(RenderingReason::ScanoutFailed),
            }) => Fallback::Rejected,
            _ => Fallback::Other,
        }
    }
}

fn candidate(elements: &[SceneElement], size: Size<i32, Physical>) -> Result<usize, Fallback> {
    let index = fullscreen(elements, size).ok_or(Fallback::Scene)?;
    let SceneElement::Surface(surface) = &elements[index] else {
        return Err(Fallback::Buffer);
    };
    let dma = get_dmabuf(surface.buffer()).map_err(|_| Fallback::Buffer)?;
    if !supported_buffer(dma, size) {
        return Err(Fallback::Buffer);
    }
    Ok(index)
}

fn supported_buffer(dma: &Dmabuf, size: Size<i32, Physical>) -> bool {
    let format = dma.format();
    dma.flags().is_empty()
        && dma.size() == (size.w, size.h).into()
        && format.modifier != Modifier::Invalid
        && matches!(
            format.code,
            Fourcc::Argb8888
                | Fourcc::Xrgb8888
                | Fourcc::Abgr8888
                | Fourcc::Xbgr8888
                | Fourcc::Argb2101010
                | Fourcc::Xrgb2101010
                | Fourcc::Abgr2101010
                | Fourcc::Xbgr2101010
        )
}

// The first visible non-cursor must cover this head by itself. Adjacent
// hosted heads are outside its viewport. If a cursor cannot get its own
// plane Smithay will composite the whole scene. Never infer opacity from
// the title, the clear color or a union with lower surfaces.
fn fullscreen(elements: &[impl Element], size: Size<i32, Physical>) -> Option<usize> {
    let head = Rectangle::from_size(size);
    let scale = 1.0.into();
    for (index, element) in elements.iter().enumerate() {
        let geometry = element.geometry(scale);
        if !geometry.overlaps(head) {
            continue;
        }
        if element.kind() == Kind::Cursor && !geometry.contains_rect(head) {
            continue;
        }
        return (element.kind() != Kind::Cursor
            && geometry == head
            && element.transform() == Transform::Normal
            && element.src() == Rectangle::from_size((size.w, size.h).into()).to_f64()
            && element.alpha().to_bits() == 1.0_f32.to_bits()
            && !element.is_framebuffer_effect()
            && element.opaque_regions(scale).contains(&head))
        .then_some(index);
    }
    None
}

#[cfg(test)]
mod tests {
    use smithay::backend::allocator::dmabuf::DmabufFlags;
    use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};

    use super::*;

    #[test]
    fn primary_accepts_an_untagged_wayland_dmabuf_for_kms_validation() {
        assert_eq!(IMPORT_NODES, None);
    }

    #[test]
    fn primary_can_differ_from_the_host_swapchain_only_for_a_candidate() {
        let cursor = FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
        assert_eq!(
            flags(true),
            cursor | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY
        );
        assert_eq!(flags(false), cursor);
    }

    #[test]
    fn only_one_visible_opaque_head_can_supply_the_primary() {
        let size = (100, 40).into();
        let layer = |x, w, alpha, kind| {
            SolidColorRenderElement::from_buffer(
                &SolidColorBuffer::new((w, 40), [1.; 4]),
                (x, 0),
                1.,
                alpha,
                kind,
            )
        };
        let panel = |x, w, alpha| layer(x, w, alpha, Kind::Unspecified);
        let full = || panel(0, 100, 1.);
        assert_eq!(fullscreen(&[panel(-100, 100, 1.), full()], size), Some(1));
        assert_eq!(
            fullscreen(&[layer(2, 4, 1., Kind::Cursor), full()], size),
            Some(1)
        );
        for top in [
            panel(0, 100, 0.999),
            panel(1, 100, 1.),
            panel(0, 99, 1.),
            panel(0, 200, 1.),
            layer(0, 100, 1., Kind::Cursor),
        ] {
            assert_eq!(fullscreen(&[top, full()], size), None);
        }
        assert_eq!(
            fullscreen(&[panel(0, 50, 1.), panel(50, 50, 1.)], size),
            None
        );
    }

    #[test]
    fn require_explicit_native_rgb_layout_before_trying_kms() {
        // Only exercise metadata. No device, import or plane access.
        let (reader, _writer) = std::io::pipe().unwrap();
        let check = |code, modifier, flags, output| {
            let mut dma = Dmabuf::builder((100, 40), code, modifier, flags);
            assert!(dma.add_plane(
                std::os::fd::OwnedFd::from(reader.try_clone().unwrap()),
                0,
                400
            ));
            supported_buffer(&dma.build().unwrap(), output)
        };
        let size = (100, 40).into();
        let plain = DmabufFlags::empty();
        assert!(check(Fourcc::Argb8888, Modifier::Linear, plain, size));
        assert!(check(Fourcc::Xbgr2101010, Modifier::Linear, plain, size));
        assert!(!check(Fourcc::Argb8888, Modifier::Invalid, plain, size));
        assert!(!check(
            Fourcc::Argb8888,
            Modifier::Linear,
            plain,
            (99, 40).into()
        ));
        assert!(!check(Fourcc::Nv12, Modifier::Linear, plain, size));
        assert!(!check(
            Fourcc::Argb8888,
            Modifier::Linear,
            DmabufFlags::Y_INVERT,
            size
        ));
    }

    #[test]
    fn swapchain_reason_belongs_to_the_candidate_even_with_a_cursor_plane() {
        use smithay::backend::renderer::element::RenderElementState;

        let element = |kind| {
            SolidColorRenderElement::from_buffer(
                &SolidColorBuffer::new((1, 1), [1.; 4]),
                (0, 0),
                1.,
                1.,
                kind,
            )
        };
        let elements = [element(Kind::Cursor), element(Kind::Unspecified)];
        let submission = Submission {
            can_defer: true,
            candidate: Ok(1),
        };
        let mut states = RenderElementStates::default();
        let state = RenderElementState {
            visible_area: 1,
            presentation_state: RenderElementPresentationState::ZeroCopy,
            needs_capture: false,
        };
        states.states.insert(elements[0].id().clone(), state);
        for (reason, expected) in [
            (None, Fallback::Other),
            (Some(RenderingReason::FormatUnsupported), Fallback::Format),
            (Some(RenderingReason::ScanoutFailed), Fallback::Rejected),
        ] {
            states.states.insert(
                elements[1].id().clone(),
                RenderElementState {
                    presentation_state: RenderElementPresentationState::Rendering { reason },
                    ..state
                },
            );
            assert_eq!(submission.fallback(&elements, &states), expected);
        }
    }

    #[test]
    fn rejected_primary_retries_only_composition() {
        let mut submission = Submission {
            can_defer: true,
            candidate: Ok(0),
        };
        assert_eq!(submission.flags(), flags(true));
        submission.rejected();
        assert_eq!(submission.flags(), flags(false));
        assert_eq!(submission.candidate, Err(Fallback::Rejected));
    }
}
