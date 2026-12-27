//! The outputs are laid out left to right at scale one. The nested
//! compositor sees one canvas. A CRTC sees a translated slice of it.
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Size};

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
