use super::{
    CUES, GOLD, Id, PHASES, Pos2, Rect, RichText, START, Value,
    chrome::{Art, EDGE, Icon, Kind, MUTED},
    combo, display, e, index, json, number, op, play, vec2,
};
use e::Color32 as Color;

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
        timeline(ui, s, out);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.spacing_mut().button_padding.x = 2.;
            let width = ui.available_width() / 7.;
            for (n, name) in (0u8..).zip(CUES) {
                if art.cue(ui, n, name, width, index(s) == usize::from(n)) {
                    out.push(json!({"op":"cue","phase":PHASES[usize::from(n)]}));
                }
            }
        });
    });
}

fn timeline(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 57.));
    let response = ui
        .interact(rect, Id::new("storyboard"), e::Sense::click_and_drag())
        .on_hover_cursor(e::CursorIcon::PointingHand);
    let time_x = |ms: f32| rect.left() + rect.width() * ms / 24000.;
    let painter = ui.painter();
    let baseline = rect.top() + 25.;
    painter.hline(rect.x_range(), baseline, (1., EDGE));
    for i in 0..=96_u16 {
        let position = time_x(f32::from(i) * 250.);
        if i % 12 == 0 && (rect.width() > 450. || i % 24 == 0) {
            let align = if i == 96 {
                e::Align2::RIGHT_TOP
            } else {
                e::Align2::LEFT_TOP
            };
            painter.text(
                Pos2::new(position, rect.top()),
                align,
                format!("{}s", i / 4),
                e::FontId::monospace(10.5),
                MUTED,
            );
        }
        painter.vline(
            position,
            (baseline - if i % 4 == 0 { 7. } else { 4. })..=baseline,
            (1., Color::from_rgb(65, 75, 91)),
        );
    }
    let colors = [
        ([52, 69, 94], [66, 121, 188]),
        ([66, 108, 161], [73, 85, 121]),
        ([92, 89, 134], [147, 129, 159]),
        ([80, 122, 166], [64, 156, 152]),
        ([55, 100, 103], [86, 87, 122]),
        ([112, 100, 148], [146, 114, 79]),
        ([153, 104, 76], [70, 55, 56]),
    ];
    for (n, (span, (a, b))) in START.windows(2).zip(colors).enumerate() {
        let band = Rect::from_min_max(
            Pos2::new(time_x(span[0].into()), baseline + 5.),
            Pos2::new(time_x(span[1].into()) - 2., rect.bottom()),
        );
        let active = n == index(s);
        let shade = |[red, green, blue]: [u8; 3]| {
            Color::from_rgb(red, green, blue).gamma_multiply(if active { 1. } else { 0.78 })
        };
        let band = band.shrink(1.);
        let mut mesh = e::Mesh::default();
        for (pos, c) in [
            (band.left_top(), a),
            (band.right_top(), b),
            (band.right_bottom(), b),
            (band.left_bottom(), a),
        ] {
            mesh.colored_vertex(pos, shade(c));
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(e::Shape::mesh(mesh));

        if active {
            painter.rect_stroke(
                band,
                1.,
                (1., Color::from_white_alpha(150)),
                e::StrokeKind::Inside,
            );
        }
    }
    let position = time_x(number(&s["ms"], 0.).clamp(0., 24000.));
    let tip = Pos2::new(position, rect.top());
    painter.vline(position, rect.top() + 8.0..=rect.bottom() + 2., (2., GOLD));
    let points =
        [(-6., 1.), (6., 1.), (6., 9.), (0., 15.), (-6., 9.)].map(|(a, b)| tip + vec2(a, b));
    painter.add(e::Shape::convex_polygon(
        points.to_vec(),
        GOLD,
        e::Stroke::NONE,
    ));
    if (response.clicked() || response.dragged())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let ms = ((pos.x - rect.left()) / rect.width()).clamp(0., 1.) * 24000.;
        out.push(
            json!({"op":"seek","ms":<u16 as e::emath::Numeric>::from_f64(f64::from(ms.round()))}),
        );
    }
}
