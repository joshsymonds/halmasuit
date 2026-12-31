use super::{
    CUES, GOLD, INK, Id, PHASES, Pos2, Rect, RichText, Value,
    chrome::{Art, EDGE, Icon, Kind, MUTED},
    combo, display, e, index, json, number, op, play, vec2,
};
use e::Color32 as Color;
use std::fmt::Write as _;

pub(super) fn show(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
    let frame = e::Frame::NONE
        .fill(super::SURFACE)
        .stroke((1., EDGE))
        .corner_radius(e::CornerRadius {
            nw: 0,
            ne: 0,
            sw: 12,
            se: 12,
        })
        .inner_margin(e::Margin::symmetric(16, 9));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.spacing_mut().button_padding.x = 6.;
            let phase = index(s);
            if art.button(ui, Icon::Previous, "", "Previous cue", Kind::Plain) {
                out.push(json!({"op":"cue","phase":PHASES[phase.saturating_sub(1)]}));
            }
            let active = |v: &str| {
                if s[v] == true {
                    Kind::Active
                } else {
                    Kind::Plain
                }
            };
            if art.button(ui, Icon::Reverse, "", "Reverse (J)", active("reverse")) {
                out.push(op("reverse"));
            }
            if art.play(ui, s["playing"] == true) {
                out.push(play(s));
            }
            if art.button(ui, Icon::Next, "", "Next cue", Kind::Plain) {
                out.push(json!({"op":"cue","phase":PHASES[(phase+1).min(6)]}));
            }
            ui.add_space(6.);
            let t = s["ms"].as_f64().unwrap_or_default() / 1000.;
            ui.label(RichText::new(format!("00:{t:06.3}")).monospace().size(13.));
            ui.label(
                RichText::new("/ 00:24.000")
                    .color(MUTED)
                    .monospace()
                    .size(13.),
            );
            ui.add_space((ui.available_size_before_wrap().x - 196.).max(0.));
            for (frames, icon, hint) in [
                (-1, Icon::Back, "Step back one frame (←)"),
                (1, Icon::Forward, "Step forward one frame (→)"),
            ] {
                if art.button(ui, icon, "", hint, Kind::Plain) {
                    out.push(json!({"op":"step","frames":frames}));
                }
            }
            if art.button(ui, Icon::Loop, "", "Loop playback", active("loop")) {
                out.push(json!({"op":"loop","value":s["loop"]!=true}));
            }
            if let Some(rate) = combo(
                ui,
                "speed",
                &format!("{}×", display(&s["speed"])),
                &["0.25×", "0.5×", "1×", "1.5×", "2×"],
            ) {
                out.push(
                    json!({"op":"speed","value":rate.trim_end_matches('×').parse::<f64>().ok()}),
                );
            }
        });
        timeline(ui, art, s, out);
    });
}

use super::super::story::{DEFAULT, MIN_MS, Schedule};
use e::emath::Numeric;

struct Strip {
    rect: Rect,
    times: Schedule,
}

impl Strip {
    fn x(&self, ms: f32) -> f32 {
        self.rect.left() + self.rect.width() * ms / 24000.
    }
    fn edge(&self, i: usize) -> f32 {
        self.x(self.times.0[i].into())
    }
    fn ms(&self, pos: Pos2) -> u16 {
        let at = ((pos.x - self.rect.left()) / self.rect.width()).clamp(0., 1.) * 24000.;
        u16::from_f64(f64::from(at.round()))
    }
    fn band(&self, i: usize) -> Rect {
        Rect::from_min_max(
            Pos2::new(self.edge(i) + 2., self.rect.top() + 34.),
            Pos2::new(self.edge(i + 1) - 2., self.rect.bottom() - 2.),
        )
    }
    fn handle(&self, i: usize) -> Rect {
        Rect::from_center_size(
            Pos2::new(self.edge(i), self.rect.top() + 52.),
            vec2(12., 58.),
        )
    }

    fn edges(&mut self, ui: &e::Ui, out: &mut Vec<Value>) -> Option<usize> {
        let mut active = None;
        for (i, phase) in PHASES.iter().enumerate().skip(1) {
            let response = ui
                .interact(
                    self.handle(i),
                    Id::new(("cue-edge", i)),
                    e::Sense::click_and_drag(),
                )
                .on_hover_cursor(e::CursorIcon::ResizeHorizontal);
            if response.hovered() || response.dragged() {
                active = Some(i);
            }
            if response.double_clicked() {
                self.times.0[i] =
                    DEFAULT.0[i].clamp(self.times.0[i - 1] + MIN_MS, self.times.0[i + 1] - MIN_MS);
            } else if (response.dragged() || response.drag_stopped())
                && let Some(pos) = response.interact_pointer_pos()
            {
                self.times.0[i] = ((self.ms(pos) + 50) / 100 * 100)
                    .clamp(self.times.0[i - 1] + MIN_MS, self.times.0[i + 1] - MIN_MS);
            }
            if response.drag_stopped() || response.double_clicked() {
                out.push(json!({"op":"retime","phase":phase,"ms":self.times.0[i]}));
            }
            response.on_hover_text(format!(
                "Drag to move {}. Double-click to restore its start.",
                CUES[i]
            ));
        }
        active
    }

    fn ruler(&self, ui: &e::Ui, drag: Option<usize>) {
        let painter = ui.painter();
        let top = self.rect.top();
        for tick in 0..=96_u16 {
            let x = self.x(f32::from(tick) * 250.);
            painter.vline(
                x,
                (if tick % 4 == 0 { top + 20. } else { top + 25. })..=top + 30.,
                (1., EDGE),
            );
        }
        let mut last = self.rect.left() - 50.;
        for (i, ms) in self.times.0.into_iter().enumerate() {
            let x = self.edge(i);
            let color = if drag == Some(i) { GOLD } else { super::LABEL };
            let align = match i {
                0 => e::Align2::LEFT_TOP,
                7 => e::Align2::RIGHT_TOP,
                _ => e::Align2::CENTER_TOP,
            };
            if i == 7
                || drag == Some(i)
                || (x - last > 36.
                    && self.rect.right() - x > 44.
                    && drag.is_none_or(|d| d < i || self.edge(d) - x > 40.))
            {
                painter.text(
                    Pos2::new(x, top),
                    align,
                    format!("{}s", f32::from(ms) / 1000.),
                    e::FontId::monospace(11.5),
                    color,
                );
                last = x;
            }
            if (1..7).contains(&i) {
                painter.vline(
                    x,
                    top + 17. ..=self.rect.bottom() - 2.,
                    (1., color.gamma_multiply(0.65)),
                );
                let grip = Rect::from_center_size(Pos2::new(x, top + 31.), vec2(10., 9.));
                painter.rect_filled(grip, 3., color);
                for dx in [-1.5, 1.5] {
                    painter.vline(
                        x + dx,
                        grip.top() + 2. ..=grip.bottom() - 2.,
                        (1., super::BG),
                    );
                }
            }
        }
    }
}

fn label(ui: &e::Ui, art: &Art, band: Rect, n: u8, active: bool) {
    let name = CUES[usize::from(n)];
    let color = if active { GOLD } else { INK };
    let center = band.center() - vec2(0., 3.);
    let painter = ui.painter().with_clip_rect(band);
    let font = e::FontId::proportional(if band.width() < 54. {
        10.
    } else if band.width() < 77. {
        11.5
    } else {
        13.
    });
    let text = painter.layout_no_wrap(name.into(), font, color);
    let width = text.size().x;
    let icon = |x| {
        art.cue(
            ui,
            n,
            Rect::from_center_size(Pos2::new(x, center.y), vec2(15., 15.)),
            color,
        );
    };
    if band.width() > width + 6. {
        let both = band.width() > width + 33.;
        if both {
            icon(width.mul_add(-0.5, center.x) - 3.);
        }
        painter.galley(
            center - text.size() * 0.5 + vec2(if both { 11. } else { 0. }, 0.),
            text,
            color,
        );
    } else if band.width() > 16. {
        icon(center.x);
    }
}

fn band(
    ui: &e::Ui,
    art: &Art,
    strip: &Strip,
    s: &Value,
    n: u8,
    response: e::Response,
    out: &mut Vec<Value>,
) {
    let i = usize::from(n);
    let rect = strip.band(i);
    let active = index(s) == i;
    let painter = ui.painter();
    let [red, green, blue] = [
        [105, 167, 239],
        [137, 147, 233],
        [192, 155, 236],
        [92, 204, 186],
        [107, 163, 211],
        [228, 174, 116],
        [220, 126, 107],
    ][i];
    let tint = Color::from_rgb(red, green, blue);
    let fill = if active {
        0.31
    } else if response.hovered() {
        0.27
    } else {
        0.17
    };
    painter.rect_filled(rect, 5., tint.gamma_multiply(fill));
    if active {
        painter.rect_stroke(rect, 5., (1.5, GOLD), e::StrokeKind::Inside);
    }
    label(ui, art, rect, n, active);
    let track = Rect::from_min_max(
        rect.left_bottom() + vec2(3., -9.),
        rect.right_bottom() - vec2(3., 4.),
    );
    painter.rect_filled(track, 2., super::FIELD);
    let mut hint = format!(
        "{}   {}–{} s",
        CUES[i],
        strip.times.start(i) / 1000.,
        strip.times.start(i + 1) / 1000.
    );
    if let Some(spans) = s["transitions"][i].as_array() {
        if spans.is_empty() {
            hint.push_str("\nHold");
        }
        for span in spans {
            let start = number(&span[0], 0.);
            let end = number(&span[1], 0.);
            let area = Rect::from_x_y_ranges(strip.x(start)..=strip.x(end), track.y_range())
                .intersect(track);
            if area.is_positive() {
                painter.rect_filled(area, 2., tint);
            }
            let _ = write!(hint, "\nTransition   {}–{} s", start / 1000., end / 1000.);
        }
    }
    if s["draft"]["phases"][i]["chrome"] == "failure" {
        painter.circle_filled(track.center(), 4., super::mock::ERROR);
        hint.push_str("\nSimulated retry halfway through");
    }
    if response.clicked() {
        out.push(json!({"op":"cue","phase":PHASES[i]}));
    } else if response.dragged()
        && let Some(pos) = response.interact_pointer_pos()
    {
        out.push(json!({"op":"seek","ms":strip.ms(pos)}));
    }
    response.on_hover_text(hint);
}

fn timeline(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 86.));
    let mut strip = Strip {
        rect,
        times: Schedule::read(&s["draft"]["phases"]),
    };
    let ruler = Rect::from_min_size(rect.min, vec2(rect.width(), 32.));
    let response = ui
        .interact(ruler, Id::new("storyboard"), e::Sense::click_and_drag())
        .on_hover_cursor(e::CursorIcon::PointingHand);
    if (response.clicked() || response.dragged())
        && let Some(pos) = response.interact_pointer_pos()
    {
        out.push(json!({"op":"seek","ms":strip.ms(pos)}));
    }
    response.on_hover_text("Scrub time · Colored strips show transitions, dark strips show holds");
    // Give edge grips priority over the neighbouring bars.
    let responses = std::array::from_fn::<_, 7, _>(|i| {
        ui.interact(
            strip.band(i),
            Id::new(("cue-bar", i)),
            e::Sense::click_and_drag(),
        )
        .on_hover_cursor(e::CursorIcon::PointingHand)
    });
    let drag = strip.edges(ui, out);
    for (n, response) in (0_u8..).zip(responses) {
        band(ui, art, &strip, s, n, response, out);
    }
    strip.ruler(ui, drag);
    let x = strip.x(number(&s["ms"], 0.).clamp(0., 24000.));
    let y = rect.top() + 19.;
    let p = ui.painter();
    p.vline(x, y..=rect.top() + 40., (1.5, GOLD));
    p.vline(x, rect.bottom() - 15. ..=rect.bottom(), (1.5, GOLD));
    p.add(e::Shape::convex_polygon(
        vec![
            Pos2::new(x - 5., y),
            Pos2::new(x + 5., y),
            Pos2::new(x, y + 8.),
        ],
        GOLD,
        e::Stroke::NONE,
    ));
}
