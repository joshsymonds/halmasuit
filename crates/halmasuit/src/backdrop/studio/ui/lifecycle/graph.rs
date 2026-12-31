//! Geometry follows design/studio/lifecycle. Keep full hit targets at small sizes.
use super::{Color, Editor, GOLD, INK, Rect, TEAL, Value, e, name, preview, vec2};

fn outline(ui: &e::Ui, rect: Rect, selected: bool, hovered: bool, node: bool) {
    let painter = ui.painter();
    if selected {
        painter.rect_stroke(
            rect.expand(2.),
            10,
            (3., GOLD.gamma_multiply(0.25)),
            e::StrokeKind::Inside,
        );
    }
    if node || selected || hovered {
        let color = if selected {
            GOLD
        } else if hovered {
            TEAL
        } else {
            Color::from_rgb(67, 81, 106)
        };
        painter.rect_stroke(rect, 9, (1., color), e::StrokeKind::Inside);
    }
}

fn text(ui: &e::Ui, pos: e::Pos2, label: &str, size: f32, color: Color) {
    ui.painter().text(
        pos,
        e::Align2::CENTER_CENTER,
        label,
        e::FontId::proportional(size),
        color,
    );
}

impl Editor {
    pub(super) fn graph(&mut self, ui: &mut e::Ui, s: &Value, narrow: bool) {
        let size = ui.available_size();
        let w = (size.x * 0.94).clamp(360., 1120.);
        let h = (size.y * 0.96).clamp(270., 760.);
        let (area, _) = ui.allocate_exact_size(size.max(vec2(w, h)), e::Sense::hover());
        let map = Rect::from_center_size(area.center(), vec2(w, h));
        let center = |x: f32, y: f32| map.min + vec2(w * x / 4.32, h * y);
        let card = vec2(w / 4.32, h * 0.29);

        for (y, end) in [(0.065, 0.13), (0.935, 0.87)] {
            ui.painter().line(
                vec![
                    center(0.5, end),
                    center(0.5, y),
                    center(3.82, y),
                    center(3.82, end),
                ],
                (1.5, Color::from_rgb(74, 115, 119)),
            );
        }
        for (row, x, y) in [
            (0, 0.5, 0.275),
            (1, 2.16, 0.275),
            (2, 3.82, 0.275),
            (6, 0.5, 0.725),
            (4, 2.16, 0.725),
            (3, 3.82, 0.725),
        ] {
            let rect = Rect::from_center_size(center(x, y), card);
            let response = ui.interact(rect, ui.id().with(("state", row)), e::Sense::click());
            if response.clicked() {
                self.select(None, row, narrow);
            }
            let selected = self.row == row && self.from.is_none();
            let fill = if selected {
                Color::from_rgb(49, 43, 37)
            } else {
                Color::from_rgb(27, 34, 48)
            };
            ui.painter().rect_filled(rect, 9, fill);
            let caption = (h * 0.07).clamp(21., 33.);
            let mut image = rect;
            image.max.y -= caption;
            preview(ui, image, &s["draft"]["phases"][row], row, None);
            let radius = (image.height() * 0.31).min(23.);
            ui.painter().circle(
                image.center(),
                radius,
                Color::from_black_alpha(165),
                (1., Color::from_white_alpha(95)),
            );
            let icons = self.icons.get_or_insert_with(|| super::Art::load(ui.ctx()));
            icons.cue(
                ui,
                u8::try_from(row).expect("seven cue icons"),
                Rect::from_center_size(image.center(), vec2(radius, radius)),
                INK,
            );
            text(
                ui,
                rect.center_bottom() - vec2(0., caption / 2.),
                name(row),
                if w < 500. { 12. } else { 14. },
                if selected { GOLD } else { INK },
            );
            outline(ui, rect, selected, response.hovered(), true);
            if s["phase"] == super::PHASES[row] || (row == 3 && s["phase"] == "unlock") {
                ui.painter().circle_filled(
                    rect.right_bottom() - vec2(11., caption * 0.5),
                    4.,
                    super::TEAL,
                );
            }
        }

        self.arrows(ui, map, narrow);
    }

    fn arrows(&mut self, ui: &e::Ui, map: Rect, narrow: bool) {
        let h = map.height();
        let w = map.width();
        let center = |x: f32, y: f32| map.min + vec2(w * x / 4.32, h * y);
        let card = vec2(w / 4.32, h * 0.29);
        let gap = card.x * 0.66;
        let half = card.x / 2.;
        let vertical = h.mul_add(0.16, -4.).min(54.);
        let pair = (card.y / 2. - 2.).min(50.);
        let bypass = vec2(114., 30.);
        let single = vec2(gap - 2., 54.);
        // Share the space between rows with the vertical sign-in/out pair.
        let middle = vec2(card.x.mul_add(0.72, -2.), vertical);
        let down_left = e::vec2(-1., 1.).normalized();
        let routes = [
            (0, 2, "Skip disk", e::Vec2::X, center(2.16, 0.065), bypass),
            (0, 1, "Prompt", e::Vec2::X, center(1.33, 0.275), single),
            (1, 2, "Decrypt", e::Vec2::X, center(2.99, 0.275), single),
            (
                2,
                3,
                "Sign in",
                e::Vec2::Y,
                center(3.82, 0.5) - vec2(half / 2., 0.),
                vec2(half, vertical),
            ),
            (
                3,
                2,
                "Sign out",
                -e::Vec2::Y,
                center(3.82, 0.5) + vec2(half / 2., 0.),
                vec2(half, vertical),
            ),
            (4, 6, "Power off", -e::Vec2::X, center(1.33, 0.725), single),
            (
                3,
                4,
                "Lock",
                -e::Vec2::X,
                center(2.99, 0.725) - vec2(0., pair / 2. + 2.),
                vec2(gap - 2., pair),
            ),
            (
                4,
                5,
                "Resume",
                e::Vec2::X,
                center(2.99, 0.725) + vec2(0., pair / 2. + 2.),
                vec2(gap - 2., pair),
            ),
            (3, 6, "Shut down", -e::Vec2::X, center(2.16, 0.935), bypass),
            (0, 6, "Shut down", e::Vec2::Y, center(0.5, 0.5), middle),
            (1, 6, "Shut down", down_left, center(1.52, 0.5), middle),
            (4, 2, "Sign out", -down_left, center(2.24, 0.5), middle),
            (2, 6, "Shut down", down_left, center(2.96, 0.5), middle),
        ];
        for (from, row, label, dir, pos, extent) in routes {
            let rect = Rect::from_center_size(pos, extent);
            let response = ui.interact(rect, ui.id().with(("arrow", from, row)), e::Sense::click());
            if response.clicked() {
                self.select(Some(from), row, narrow);
            }
            let selected = self.row == row && self.from == Some(from);
            let color = if selected { GOLD } else { TEAL };
            let fill = if selected {
                Color::from_rgb(49, 43, 37)
            } else {
                Color::from_rgb(16, 23, 33)
            };
            ui.painter().rect_filled(rect, 8, fill);
            let inline = extent == bypass || (dir.y != 0. && extent.x > 105.);
            let font = if extent.x < 48. {
                9.
            } else if extent.x < 72. {
                10.5
            } else {
                12.
            };
            let (title, arrow) = if inline {
                (pos - vec2(13., 0.), pos + vec2(extent.x / 2. - 17., 0.))
            } else {
                (pos - vec2(0., 8.), pos + vec2(0., 9.))
            };
            text(ui, title, label, font, color);
            ui.painter()
                .arrow(arrow - dir * 8., dir * 16., (1.7, color));
            outline(ui, rect, selected, response.hovered(), false);
            response.on_hover_text(format!("{} → {}", name(from), name(row)));
        }
    }
}
