//! Per-head desktop damage, independent of which scanout buffer is free.

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Element;
use smithay::utils::{Physical, Size, Transform};

#[derive(Default)]
pub(super) struct DesktopDamage {
    history: Option<Box<OutputDamageTracker>>,
    pub(super) callbacks: bool,
}

impl DesktopDamage {
    /// Compare against the last scene (age one). Only after a change
    /// should the presenter acquire a buffer and repair its actual age.
    /// A client requesting frame or presentation events must still go
    /// through the presenter even when it supplied no pixel damage.
    pub(super) fn needs_frame(
        &mut self,
        size: Size<i32, Physical>,
        elements: &[impl Element],
    ) -> bool {
        let tracker = self
            .history
            .get_or_insert_with(|| Box::new(OutputDamageTracker::new(size, 1., Transform::Normal)));
        let (damage, _) = tracker
            .damage_output(1, elements)
            .expect("fixed output mode");
        std::mem::take(&mut self.callbacks) || damage.is_some()
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::renderer::element::Kind;
    use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};

    use super::*;

    fn at(buffer: &SolidColorBuffer, x: i32, alpha: f32) -> SolidColorRenderElement {
        SolidColorRenderElement::from_buffer(buffer, (x, 0), 1., alpha, Kind::Unspecified)
    }

    #[test]
    fn desktop_ignores_buffer_repairs_but_preserves_callbacks_and_local_changes() {
        let size = (100, 40).into();
        let mut panel = SolidColorBuffer::new((100, 40), [1.; 4]);
        let cursor = SolidColorBuffer::new((4, 4), [1.; 4]);
        let mut head = DesktopDamage::default();
        let scene = [at(&cursor, 0, 1.), at(&panel, 0, 1.)];
        assert!(head.needs_frame(size, &scene));
        assert!(!head.needs_frame(size, &scene));
        head.callbacks = true;
        assert!(head.needs_frame(size, &scene));
        assert!(!head.needs_frame(size, &scene));
        assert!(head.needs_frame(size, &[at(&cursor, 1, 1.), at(&panel, 0, 1.)]));
        panel.set_color([0., 0., 0., 1.]);
        assert!(head.needs_frame(size, &[at(&cursor, 1, 1.), at(&panel, 0, 1.)]));
    }

    #[test]
    fn only_heads_with_visible_wallpaper_need_each_new_sample() {
        let size = (100, 40).into();
        let panel = SolidColorBuffer::new((100, 40), [1.; 4]);
        let mut hidden = DesktopDamage::default();
        let mut visible = DesktopDamage::default();
        for first in [true, false, false] {
            let wallpaper = SolidColorBuffer::new((100, 40), [1.; 4]);
            let scene = |alpha| [at(&panel, 0, alpha), at(&wallpaper, 0, 1.)];
            assert_eq!(hidden.needs_frame(size, &scene(1.)), first);
            assert!(visible.needs_frame(size, &scene(0.9)));
            assert!(!visible.needs_frame(size, &scene(0.9)));
        }
    }
}
