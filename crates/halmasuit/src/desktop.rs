//! Outputs are laid out left to right at scale one. The session root
//! spans the desktop. Hosted Niri attaches one subsurface per output.
use std::cell::Cell;

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{SurfaceData, get_children, with_states};

#[derive(Default)]
struct SessionHead(Cell<Option<usize>>);

/// Smithay holds the surface tree locked during feedback traversal.
/// Read the route recorded at commit without walking back to the parent.
pub fn frame_output<'a>(
    states: &SurfaceData,
    outputs: &'a [Output],
    flipped: &'a Output,
) -> &'a Output {
    states
        .data_map
        .get::<SessionHead>()
        .and_then(|head| head.0.get())
        .map_or(flipped, |index| &outputs[index])
}

pub fn viewport(output: &Output) -> Rectangle<i32, Logical> {
    let size = output
        .current_mode()
        .expect("output configured at startup")
        .size;
    Rectangle::new(output.current_location(), (size.w, size.h).into())
}

pub struct Desktop {
    areas: Vec<Rectangle<i32, Logical>>,
    pub size: Size<i32, Logical>,
}

impl Desktop {
    pub fn new(outputs: &[Output]) -> Self {
        Self::from_areas(outputs.iter().map(viewport).collect())
    }

    fn from_areas(areas: Vec<Rectangle<i32, Logical>>) -> Self {
        let size = areas
            .iter()
            .copied()
            .reduce(Rectangle::merge)
            .expect("at least one output")
            .size;
        Self { areas, size }
    }

    fn head_index(&self, bounds: Rectangle<i32, Logical>) -> Option<usize> {
        self.areas.iter().position(|area| *area == bounds)
    }

    fn local_head(
        &self,
        previous: Option<usize>,
        bounds: Rectangle<i32, Logical>,
    ) -> Option<usize> {
        previous.filter(|&index| self.areas[index] == bounds)
    }

    /// A desynchronized leaf may update without repainting its siblings.
    /// Both the last mapped bounds and the newly applied view must cover
    /// exactly the same head. Descendants could extend beyond those bounds.
    pub fn local_commit(&self, root: &WlSurface, child: &WlSurface) -> Option<usize> {
        use smithay::wayland::compositor::get_parent;
        if get_parent(child).as_ref() != Some(root) || !get_children(child).is_empty() {
            return None;
        }
        let previous = with_states(child, |states| {
            states.data_map.get::<SessionHead>()?.0.get()
        })?;
        let view = with_renderer_surface_state(child, |state| state.view())??;
        self.local_head(Some(previous), Rectangle::new(view.offset, view.dst))
    }

    /// Only direct children have offsets relative to the desktop. Reserve
    /// output-local pacing for exact viewport matches so spanning clients
    /// and ordinary subsurfaces still advance on the first flip.
    pub fn update_session_heads(&self, root: &WlSurface, outputs: &[Output]) {
        let mapped = with_renderer_surface_state(root, |s| s.view().is_some()).unwrap_or(false);
        for child in get_children(root) {
            let next = with_renderer_surface_state(&child, |s| s.view())
                .flatten()
                .filter(|_| mapped)
                .and_then(|view| self.head_index(Rectangle::new(view.offset, view.dst)));
            let previous = with_states(&child, |states| {
                states
                    .data_map
                    .get_or_insert(SessionHead::default)
                    .0
                    .replace(next)
            });
            if previous != next {
                if let Some(index) = previous {
                    outputs[index].leave(&child);
                }
                if let Some(index) = next {
                    outputs[index].enter(&child);
                }
            }
        }
    }

    /// A warp must land inside both the desktop surface and a real
    /// monitor. Never clamp a client request onto a different target.
    pub fn accepts_warp(&self, pos: Point<f64, Logical>, size: Size<i32, Logical>) -> bool {
        Rectangle::from_size(size).to_f64().contains(pos)
            && self.areas.iter().any(|area| area.to_f64().contains(pos))
    }

    /// Keep the pointer inside the panel under its x coordinate, including
    /// when crossing from a tall display onto a shorter neighbour.
    pub fn clamp(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let x = pos.x.clamp(0., f64::from(self.size.w - 1));
        let index = self
            .areas
            .partition_point(|area| f64::from(area.loc.x) <= x);
        let panel = self.areas[index - 1];
        (x, pos.y.clamp(0., f64::from(panel.size.h - 1))).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mode_sized_children_at_output_origins_match_a_head() {
        let left = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let right = Rectangle::new((1920, 0).into(), left.size);
        let desktop = Desktop::from_areas(vec![left, right]);
        assert_eq!(desktop.local_head(Some(1), right), Some(1));
        assert_eq!(desktop.local_head(Some(0), right), None);
        assert_eq!(desktop.local_head(None, right), None);
        assert_eq!(desktop.local_head(Some(0), left.merge(right)), None);
        assert_eq!(desktop.head_index(left), Some(0));
        assert_eq!(desktop.head_index(right), Some(1));
        assert_eq!(desktop.head_index(left.merge(right)), None);
        assert_eq!(
            desktop.head_index(Rectangle::new((1, 0).into(), left.size)),
            None
        );
        assert_eq!(
            desktop.head_index(Rectangle::new(right.loc, (800, 600).into())),
            None
        );
    }

    #[test]
    fn warps_require_surface_and_output_coverage() {
        let desktop = Desktop::from_areas(vec![
            Rectangle::new((0, 0).into(), (2560, 1440).into()),
            Rectangle::new((2560, 0).into(), (1920, 1080).into()),
        ]);
        assert!(desktop.accepts_warp((2560., 0.).into(), desktop.size));
        assert!(desktop.accepts_warp((4479.75, 1079.5).into(), desktop.size));
        assert!(!desktop.accepts_warp((2560., 1.).into(), (2560, 1440).into()));
        for pos in [(-1., 0.), (0., -1.), (2560., 1080.), (4480., 0.)] {
            assert!(!desktop.accepts_warp(pos.into(), desktop.size));
        }
    }

    #[test]
    fn desktop_extends_across_the_seam_and_keeps_input_visible() {
        let desktop = Desktop::from_areas(vec![
            Rectangle::new((0, 0).into(), (2560, 1440).into()),
            Rectangle::new((2560, 0).into(), (1920, 1080).into()),
        ]);
        assert_eq!(desktop.size, (4480, 1440).into());
        for (x, y, expected) in [
            (-1., 0., (0., 0.)),
            (2559., 1439., (2559., 1439.)),
            (2560., 1439., (2560., 1079.)),
            (3500.25, 108., (3500.25, 108.)),
            (4480., -2., (4479., 0.)),
        ] {
            assert_eq!(desktop.clamp((x, y).into()), expected.into());
        }
    }
}
