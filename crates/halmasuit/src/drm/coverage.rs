//! Shared by the DRM host and hosted Niri. Elements are front to back,
//! already transformed to this head at scale one. Opaque regions are
//! relative to the element, even after cropping or relocation.

use smithay::backend::renderer::element::{Element, Id};
use smithay::utils::{Physical, Rectangle, Size};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Coverage {
    Exposed,
    // The head is opaque, but that proof may include a wallpaper
    // surface or an effect sampling the background.
    Background,
    Hidden,
}

pub(super) fn coverage(
    size: Size<i32, Physical>,
    elements: &[impl Element],
    background: &[Id],
) -> Coverage {
    let head = Rectangle::from_size(size);
    let scale = 1.0.into();
    let mut regions = Vec::new();
    let covers = |regions: &[_]| {
        regions.len() > 1 && head.subtract_rects(regions.iter().copied()).is_empty()
    };
    let mut proof = Coverage::Hidden;
    for element in elements {
        let geo = element.geometry(scale);
        let Some(bounds) = geo.intersection(head) else {
            continue;
        };
        // A background dependency is safe to skip only if the elements
        // above it already cover the head. Smithay can expand the damage
        // behind a visible framebuffer effect, even outside its geometry.
        if element.is_framebuffer_effect() {
            return if covers(&regions) {
                proof
            } else {
                Coverage::Exposed
            };
        }
        if proof == Coverage::Hidden && background.contains(element.id()) {
            if covers(&regions) {
                return Coverage::Hidden;
            }
            proof = Coverage::Background;
        }
        // Even the smallest fade invalidates a coverage proof.
        if element.alpha().to_bits() != 1.0_f32.to_bits() {
            continue;
        }
        for mut region in element.opaque_regions(scale) {
            region.loc += geo.loc;
            if let Some(clipped) = region.intersection(bounds) {
                if clipped == head {
                    return proof;
                }
                // Bound union work even for highly fragmented client regions.
                if regions.len() < 32 {
                    regions.push(clipped);
                }
            }
        }
    }
    if covers(&regions) {
        proof
    } else {
        Coverage::Exposed
    }
}
