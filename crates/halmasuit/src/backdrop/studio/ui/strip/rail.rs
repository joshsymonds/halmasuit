use super::{
    Art, Color, ERROR, GOLD, Id, MUTED, Pos2, Rect, Value, e, editing::time, json, string, vec2,
};
use e::emath::Numeric;

fn sought_time(ms: f64) -> Value {
    if ms.fract() == 0. {
        json!(u64::from_f64(ms))
    } else {
        json!(ms)
    }
}

struct Rail {
    rect: Rect,
    end: f64,
}

impl Rail {
    fn x(&self, ms: f64) -> f32 {
        self.rect.width().mul_add(
            f32::from_f64((ms / self.end).clamp(0., 1.)),
            self.rect.left(),
        )
    }

    fn ruler(&self, p: &e::Painter) {
        let step = (self.end / 1000. / f64::from((self.rect.width() / 94.).floor().max(2.)))
            .ceil()
            .max(1.);
        let ticks = u32::from_f64((self.end / 1000. / step).ceil());
        for tick in 0..ticks {
            let sec = f64::from(tick) * step;
            let x = self.x(sec * 1000.);
            let y = self.rect.top();
            p.vline(x, y + 15. ..=y + 22., (1., MUTED));
            if x + 40. < self.rect.right() {
                p.text(
                    Pos2::new(x, y),
                    e::Align2::LEFT_TOP,
                    format!("{sec}s"),
                    e::FontId::monospace(11.),
                    MUTED,
                );
            }
        }
    }

    fn band(&self, start: f64, end: f64) -> Rect {
        Rect::from_x_y_ranges(self.x(start)..=self.x(end), self.rect.y_range())
    }

    fn retry(&self, ui: &e::Ui, index: usize, ms: f64, last: &mut f32, out: &mut Vec<Value>) {
        let x = self.x(ms);
        let y = self.rect.bottom() - 11.;
        let p = ui.painter();
        p.circle_filled(Pos2::new(x, y), 3., ERROR);
        let label = *last - x > 50. && x + 41. < self.rect.right();
        let rect = Rect::from_center_size(
            Pos2::new(x + if label { 16. } else { 0. }, y),
            vec2(if label { 52. } else { 16. }, 20.),
        );
        if label {
            p.text(
                Pos2::new(x + 6., y),
                e::Align2::LEFT_CENTER,
                "Retry",
                e::FontId::proportional(12.),
                ERROR,
            );
        }
        *last = x;
        if ui
            .interact(rect, Id::new(("retry", index)), e::Sense::click())
            .on_hover_cursor(e::CursorIcon::PointingHand)
            .on_hover_text(format!("Retry at {}", time(ms)))
            .clicked()
        {
            out.push(json!({"op":"seek","ms":sought_time(ms)}));
        }
    }
}

pub(super) fn hatch(p: &e::Painter, rect: Rect) {
    if !rect.is_positive() {
        return;
    }
    let clipped = p.with_clip_rect(rect);
    let slant = rect.height() * 0.55;
    let count = u32::from_f64(f64::from(((rect.width() + slant) / 7.).ceil()));
    for i in 0..count {
        let x = f32::from_f64(f64::from(i)).mul_add(7., rect.left());
        clipped.line_segment(
            [
                Pos2::new(x, rect.top()),
                Pos2::new(x - slant, rect.bottom()),
            ],
            (2., Color::from_white_alpha(22)),
        );
    }
    clipped.vline(
        rect.right() - 1.,
        rect.y_range(),
        (1., Color::from_white_alpha(40)),
    );
}

fn state(action: &str) -> (&'static str, u8, Color, Color) {
    let blue = Color::from_rgb(39, 52, 72);
    let violet = Color::from_rgb(57, 50, 78);
    let purple = Color::from_rgb(226, 211, 255);
    let sea = Color::from_rgb(26, 62, 67);
    match action {
        "show_luks" => ("LUKS", 1, violet, purple),
        "show_greeter" | "unlock_disk" | "logout" => {
            ("Greeter", 2, Color::from_rgb(67, 55, 42), GOLD)
        }
        "login" => ("Desktop", 3, sea, super::TEAL),
        "lock" => ("Locked", 4, violet, purple),
        "unlock" => ("Resume", 5, sea, super::TEAL),
        "shutdown" => ("Shutdown", 6, blue, super::INK),
        _ => ("Boot", 0, blue, super::INK),
    }
}

fn label(ui: &e::Ui, art: &Art, rect: Rect, action: &str) {
    if rect.width() < 18. {
        return;
    }
    let (name, icon, _, ink) = state(action);
    let p = ui.painter();
    let text = p.layout_no_wrap(name.into(), e::FontId::proportional(13.), ink);
    let width = text.size().x;
    let center = rect.center();
    let offset = if rect.width() > width + 30. {
        p.galley(center - text.size() * 0.5 + vec2(11., 0.), text, ink);
        width.mul_add(0.5, 3.)
    } else {
        0.
    };
    art.cue(
        ui,
        icon,
        Rect::from_center_size(center - vec2(offset, 0.), vec2(16., 16.)),
        ink,
    );
}

fn at(event: &Value) -> f64 {
    event["ms"].as_f64().unwrap_or_default()
}

fn bands(ui: &e::Ui, art: &Art, rail: &Rail, s: &Value, expanded: bool, out: &mut Vec<Value>) {
    let Some(events) = s["events"].as_array() else {
        return;
    };
    let mut entries = events.iter().filter(|v| v["action"] != "retry").peekable();
    let mut lane = Rail {
        rect: rail.rect,
        end: rail.end,
    };
    if expanded {
        lane.rect.min.y += 24.;
        lane.rect.max.y -= 24.;
    }
    let p = ui.painter();
    while let Some(event) = entries.next() {
        let end = entries.peek().map_or(rail.end, |v| at(v));
        let rect = lane.band(at(event), end).shrink2(vec2(0.75, 0.));
        if !rect.is_positive() {
            continue;
        }
        let action = string(&event["action"]);
        p.rect_filled(rect, 5., state(action).2);
    }
    for span in s["transitions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
    {
        if let (Some(a), Some(b)) = (span[0].as_f64(), span[1].as_f64()) {
            hatch(p, lane.band(a, b));
        }
    }
    let mut last = f32::INFINITY;
    let mut end = rail.end;
    for (i, event) in events.iter().enumerate().rev() {
        let ms = at(event);
        if event["action"] == "retry" {
            if expanded {
                rail.retry(ui, i, ms, &mut last, out);
            } else {
                p.circle_filled(Pos2::new(rail.x(ms), rail.rect.center().y), 3., ERROR);
            }
        } else {
            if expanded {
                label(ui, art, lane.band(ms, end), string(&event["action"]));
            }
            end = ms;
        }
    }
}

pub(super) fn show(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>, expanded: bool) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), super::rail_height(expanded)));
    let rail = Rail {
        rect,
        end: s["end_ms"]
            .as_f64()
            .unwrap_or_default()
            .max(s["ms"].as_f64().unwrap_or_default())
            .max(1.),
    };
    let response = ui
        .interact(rect, Id::new("storyboard"), e::Sense::click_and_drag())
        .on_hover_cursor(e::CursorIcon::ResizeHorizontal);
    if (response.clicked() || response.dragged() || response.drag_stopped())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let fraction = f64::from((pos.x - rect.left()) / rect.width()).clamp(0., 1.);
        out.push(json!({"op":"seek","ms":u64::from_f64((rail.end*fraction).round())}));
    }
    if let Some(pos) = response.hover_pos() {
        response.on_hover_text(time(
            f64::from((pos.x - rect.left()) / rect.width()) * rail.end,
        ));
    }
    if expanded {
        rail.ruler(ui.painter());
    }
    bands(ui, art, &rail, s, expanded, out);
    let p = ui.painter();
    let x = rail.x(s["ms"].as_f64().unwrap_or_default());
    p.vline(x, rect.y_range(), (2., GOLD));
    p.rect_filled(
        Rect::from_center_size(Pos2::new(x, rect.top() + 4.), vec2(10., 8.)),
        2.,
        GOLD,
    );
}
