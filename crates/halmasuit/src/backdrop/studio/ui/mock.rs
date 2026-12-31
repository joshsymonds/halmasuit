//! Non-interactive overlays in Studio's canvas only. Never create an input
//! widget or send simulated responses to the compositor.
use super::super::story::Schedule;
use super::{
    BG, Color, FIELD, GOLD, INK, LABEL, PHASES, Pos2, Rect, RichText, TEAL, Value, e, index, json,
    vec2,
};
pub(super) const ERROR: Color = Color::from_rgb(255, 139, 121);

pub(super) fn controls(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let i = index(s);
    let phase = PHASES[i];
    let mode = &s["draft"]["phases"][i]["chrome"];
    let enabled = mode.is_string();
    let failed = mode == "failure";
    let command = |value| json!({"op":"chrome","phase":phase,"mode":value});
    ui.add_space(9.);
    ui.horizontal_wrapped(|ui| {
        let label = if enabled { "Remove chrome" } else { "+ Add chrome" };
        let tint = if enabled { LABEL } else { GOLD };
        if ui.button(RichText::new(label).color(tint))
            .on_hover_text("Studio overlay only. Saved with the draft and excluded from exports and frame captures.")
            .clicked()
        {
            out.push(command(if enabled { "off" } else { "on" }));
        }
        if matches!(phase,"greeter"|"luks"|"lock") {
            let color = if failed { ERROR } else { INK };
            let button = e::Button::new(RichText::new("Simulate failure").color(color)).selected(failed);
            if ui.add(button)
                .on_hover_text("Replay a failed attempt halfway through this phase. Click again to clear it.")
                .clicked()
            {
                out.push(command(if failed { "on" } else { "failure" }));
                if !failed {
                    out.push(json!({"op":"audition","retry":true}));
                }
            }
        }
    });
}

struct Canvas {
    p: e::Painter,
    center: Pos2,
    scale: f32,
}

impl Canvas {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.center + vec2(x, y) * self.scale
    }
    fn panel(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, fill: Color) {
        let rect = Rect::from_center_size(self.at(x, y), vec2(w, h) * self.scale);
        self.p.rect(
            rect,
            radius * self.scale,
            fill,
            (1., Color::from_white_alpha(28)),
            e::StrokeKind::Inside,
        );
    }
    fn text(&self, y: f32, size: f32, color: Color, label: &str) {
        self.p.text(
            self.at(0., y),
            e::Align2::CENTER_CENTER,
            label,
            e::FontId::proportional(size * self.scale),
            color,
        );
    }
    fn prompt(&self, phase: &str, elapsed: Option<f32>) {
        let (title, subtitle, retry) = match phase {
            "luks" => (
                "Unlock disk",
                "Encrypted volume",
                "Unlock failed. Try again.",
            ),
            "lock" => ("12:48", "Session locked", "Unlock failed. Try again."),
            _ => ("Sign in", "Studio guest", "Sign-in failed. Try again."),
        };
        let accent = if elapsed.is_some() { ERROR } else { GOLD };
        self.panel(
            0.,
            0.,
            280.,
            198.,
            19.,
            Color::from_rgba_unmultiplied(13, 18, 28, 236),
        );
        self.text(-73., 10.5, accent, "S T U D I O    /    P R E V I E W");
        self.text(-37., 26., INK, title);
        self.text(-9., 13., LABEL, subtitle);
        let t = elapsed.unwrap_or(0.);
        let offset = (t * 0.055).sin() * 6. * (1. - t / 380.).max(0.);
        self.panel(offset, 31., 230., 39., 10., BG);
        for x in 0..8_u8 {
            self.p.circle_filled(
                self.at(f32::from(x).mul_add(10., offset) - 91., 31.),
                2.5 * self.scale,
                INK,
            );
        }
        let button = self.at(offset + 95., 31.);
        self.p.circle_filled(button, 13. * self.scale, accent);
        self.p.arrow(
            button - vec2(6., 0.) * self.scale,
            vec2(12., 0.) * self.scale,
            (1.6 * self.scale, BG),
        );
        if elapsed.is_some() {
            self.text(71., 13., ERROR, retry);
        }
    }
    fn desktop(&self) {
        for (x, y, title) in [(-107., -18., "Files"), (106., 30., "Notes")] {
            self.panel(
                x,
                y,
                294.,
                202.,
                14.,
                Color::from_rgba_unmultiplied(15, 21, 32, 239),
            );
            self.p.text(
                self.at(x - 128., y - 81.),
                e::Align2::LEFT_CENTER,
                title,
                e::FontId::proportional(13. * self.scale),
                INK,
            );
            for (dx, color) in [(89., TEAL), (106., GOLD), (123., ERROR)] {
                self.p
                    .circle_filled(self.at(x + dx, y - 81.), 4. * self.scale, color);
            }
            self.panel(x, y + 16., 275., 149., 8., FIELD);
            for (row, w) in (0_u8..).zip([96., 180., 215., 156., 196., 130.]) {
                let color = if row == 0 {
                    TEAL
                } else {
                    Color::from_rgb(68, 79, 98)
                };
                self.panel(
                    x - 119. + w / 2.,
                    f32::from(row).mul_add(20., y - 39.),
                    w,
                    6.,
                    3.,
                    color,
                );
            }
        }
        self.panel(0., -165., 251., 31., 16., FIELD);
        self.text(-165., 12., INK, "Studio preview     ·     12:48");
    }
}

pub(super) fn paint(ui: &e::Ui, rect: Rect, s: &Value) {
    let i = index(s);
    let phases = &s["draft"]["phases"];
    let mode = &phases[i]["chrome"];
    if !mode.is_string() || !rect.is_positive() {
        return;
    }
    let schedule = Schedule::read(phases);
    let ms = s["ms"].as_f64().unwrap_or_default();
    let start = schedule.start(i);
    let duration = schedule.start(i + 1) - start;
    let elapsed = ms - start;
    let canvas = Canvas {
        p: ui.painter().with_clip_rect(rect),
        center: rect.center(),
        scale: (rect.width() / 680.).min(rect.height() / 410.),
    };
    match PHASES[i] {
        "luks" | "greeter" | "lock" => {
            let since = elapsed - duration / 2.;
            let failure = (mode == "failure" && since >= 0.)
                .then(|| <f32 as e::emath::Numeric>::from_f64(since));
            if let Some(time) = failure {
                let pulse = (1. - time / 750.).clamp(0., 1.);
                canvas
                    .p
                    .rect_filled(rect, 0., ERROR.gamma_multiply(0.17 * pulse * pulse));
            }
            canvas.prompt(PHASES[i], failure);
        }
        "desktop" | "unlock" => canvas.desktop(),
        _ => {
            canvas.text(
                -20.,
                24.,
                INK,
                if i == 0 {
                    "Starting up"
                } else {
                    "Shutting down"
                },
            );
            canvas.panel(0., 17., 200., 5., 2.5, FIELD);
            let width =
                200. * <f32 as e::emath::Numeric>::from_f64((elapsed / duration).clamp(0., 1.));
            canvas.panel(width / 2. - 100., 17., width, 5., 2.5, GOLD);
        }
    }
}
