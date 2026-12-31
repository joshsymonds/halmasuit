//! Studio-only simulation. Prompts are painted artwork. The separate
//! action buttons emit local recording commands and never collect input.
use super::super::story::Schedule;
use super::{
    Art, BG, Color, FIELD, GOLD, INK, LABEL, PHASES, Pos2, Rect, RichText, TEAL, Value, e, index,
    json, vec2,
};
pub(super) const ERROR: Color = Color::from_rgb(255, 139, 121);

fn legacy_cue(s: &Value) -> bool {
    s["legacy_cue"]
        .as_bool()
        .unwrap_or_else(|| !s["events"].is_array())
}

pub(super) fn controls(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    if !legacy_cue(s) {
        return;
    }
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
    fn prompt(&self, ui: &e::Ui, art: &Art, phase: &str, elapsed: Option<f32>, failures: u64) {
        let (icon, title, subtitle, retry) = match phase {
            "luks" => (
                1,
                "Unlock disk",
                "Encrypted volume",
                "Unlock failed. Try again.",
            ),
            "lock" => (4, "12:48", "Session locked", "Unlock failed. Try again."),
            _ => (2, "Sign in", "Studio guest", "Sign-in failed. Try again."),
        };
        let accent = if elapsed.is_some() { ERROR } else { GOLD };
        let failed = elapsed.is_some();
        self.panel(
            0.,
            0.,
            268.,
            if failed { 266. } else { 236. },
            16.,
            Color::from_rgba_unmultiplied(13, 18, 28, 244),
        );
        self.text(-90., 11., accent, "SIMULATED PROMPT");
        let avatar = self.at(0., -46.);
        self.p.circle(
            avatar,
            23. * self.scale,
            GOLD.gamma_multiply(0.09),
            (1., GOLD.gamma_multiply(0.4)),
        );
        art.cue(
            ui,
            icon,
            Rect::from_center_size(avatar, e::Vec2::splat(24. * self.scale)),
            GOLD,
        );
        self.text(0., 28., INK, title);
        self.text(30., 14., LABEL, subtitle);
        let t = elapsed.unwrap_or(0.);
        let offset = (t * 0.055).sin() * 6. * (1. - t / 380.).max(0.);
        self.panel(offset, 75., 216., 39., 10., BG);
        for x in 0..8_u8 {
            self.p.circle_filled(
                self.at(f32::from(x).mul_add(10., offset) - 88., 75.),
                2.5 * self.scale,
                INK,
            );
        }
        let button = self.at(offset + 87., 75.);
        self.p.circle_filled(button, 13. * self.scale, accent);
        self.p.arrow(
            button - vec2(6., 0.) * self.scale,
            vec2(12., 0.) * self.scale,
            (1.6 * self.scale, BG),
        );
        if elapsed.is_some() {
            if failures == 0 {
                self.text(112., 13., ERROR, retry);
            } else {
                self.text(
                    112.,
                    13.,
                    ERROR,
                    &format!("Attempt {failures} failed · Try again"),
                );
            }
        }
    }
    fn desktop(&self, session: Option<u64>) {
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
        if let Some(session) = session {
            self.panel(0., -165., 289., 31., 16., FIELD);
            self.text(
                -165.,
                12.,
                INK,
                &format!("Studio preview   ·   Desktop {session}   ·   12:48"),
            );
        } else {
            self.panel(0., -165., 251., 31., 16., FIELD);
            self.text(-165., 12., INK, "Studio preview     ·     12:48");
        }
    }
}

fn legacy_retry(s: &Value, ms: f64, at: usize) -> Option<f64> {
    let phases = &s["draft"]["phases"];
    let i = index(s);
    let schedule = Schedule::read(phases);
    // Match retry audition even when imported events have been retimed.
    let start = s["events"][at]["ms"]
        .as_f64()
        .unwrap_or_else(|| schedule.start(i));
    let end = s["events"][at + 1]["ms"]
        .as_f64()
        .or_else(|| s["end_ms"].as_f64())
        .unwrap_or_else(|| schedule.start(i + 1));
    let since = ms - start.midpoint(end);
    (phases[i]["chrome"] == "failure" && since >= 0.).then_some(since)
}

pub(super) fn paint(ui: &e::Ui, art: &Art, rect: Rect, s: &Value) {
    let i = index(s);
    let legacy = legacy_cue(s);
    if s["chrome_visible"] == false
        || !rect.is_positive()
        || (legacy && !s["draft"]["phases"][i]["chrome"].is_string())
    {
        return;
    }
    let canvas = Canvas {
        p: ui.painter().with_clip_rect(rect),
        center: rect.center(),
        scale: (rect.width() / 800.).min(rect.height() / 448.).min(1.45),
    };
    let ms = s["ms"].as_f64().unwrap_or_default();
    let at = s["event_index"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or_default();
    let session = s["session"].as_u64().unwrap_or(1);
    let phase = PHASES[i];
    if matches!(phase, "desktop" | "unlock" | "lock") {
        canvas.desktop((!legacy).then_some(session));
        if phase == "lock" {
            canvas.p.rect_filled(rect, 0., Color::from_black_alpha(120));
        }
    }
    match phase {
        "luks" | "greeter" | "lock" => {
            let failures = s["failures"].as_u64().unwrap_or_default();
            let since = if failures > 0 {
                Some(ms - s["events"][at]["ms"].as_f64().unwrap_or(ms))
            } else if legacy {
                legacy_retry(s, ms, at)
            } else {
                None
            };
            let elapsed = since.map(<f32 as e::emath::Numeric>::from_f64);
            if let Some(time) = elapsed {
                let pulse = (1. - time / 750.).clamp(0., 1.);
                canvas
                    .p
                    .rect_filled(rect, 0., ERROR.gamma_multiply(0.17 * pulse * pulse));
            }
            canvas.prompt(ui, art, phase, elapsed, failures);
        }
        "boot" | "shutdown" => {
            if phase == "shutdown" {
                let start = s["events"][at]["ms"]
                    .as_f64()
                    .unwrap_or_else(|| Schedule::read(&s["draft"]["phases"]).start(i));
                let stage = &s["draft"]["controls"]["hexrain"]["phases"]["shutdown"]["stage"];
                let end = start
                    + stage["delay_ms"].as_f64().unwrap_or_default()
                    + stage["duration_ms"].as_f64().unwrap_or_else(|| {
                        crate::wallpaper::hexrain::CLOSE_DURATION.as_secs_f64() * 1000.
                    });
                if ms >= end {
                    return;
                }
            }
            canvas.panel(0., 0., 248., 130., 16., FIELD.gamma_multiply(0.95));
            art.wordmark(
                &canvas.p,
                Rect::from_center_size(canvas.at(0., -14.), vec2(176., 32.) * canvas.scale),
            );
            canvas.text(
                27.,
                12.,
                GOLD,
                if phase == "boot" {
                    "Simulation · Starting"
                } else {
                    "Simulation · Shutting down"
                },
            );
        }
        _ => {}
    }
}

pub(super) fn title(s: &Value) -> &'static str {
    match s["prompt"].as_str() {
        Some("luks") => "LUKS",
        _ => match s["state"].as_str() {
            Some("locked") => "Locked",
            Some("desktop") => "Desktop",
            _ => super::CUES[index(s)],
        },
    }
}

fn label(action: &str) -> &str {
    match action {
        "boot" => "Boot",
        "show_luks" => "Show disk prompt",
        "show_greeter" => "Go to greeter",
        "unlock_disk" => "Unlock disk",
        "login" => "Sign in",
        "logout" => "Sign out",
        "retry" => "Simulate failure",
        "lock" => "Lock",
        "unlock" => "Unlock",
        "shutdown" => "Shut down",
        _ => action,
    }
}

fn card() -> e::Frame {
    e::Frame::NONE
        .fill(super::SURFACE)
        .stroke((1., super::EDGE))
        .corner_radius(12)
        .inner_margin(16)
}

pub(super) fn actions(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let n = index(s);
        let desktop = super::display(&s["session"]);
        let description = match PHASES[n] {
            "luks" => "Encrypted volume".to_owned(),
            "greeter" => "Waiting for sign-in".to_owned(),
            "desktop" => format!("New session · Desktop {desktop}"),
            "unlock" => format!("Resumed session · Desktop {desktop}"),
            "lock" => format!("Desktop {desktop} underneath"),
            "shutdown" => "End of session".to_owned(),
            _ => "Starting the system".to_owned(),
        };
        ui.horizontal(|ui| {
            let (badge, _) = ui.allocate_exact_size(vec2(46., 46.), e::Sense::hover());
            ui.painter()
                .rect_filled(badge, 11., GOLD.gamma_multiply(0.1));
            art.cue(
                ui,
                u8::try_from(n).unwrap_or_default(),
                badge.shrink(11.),
                GOLD,
            );
            ui.vertical(|ui| {
                ui.label(RichText::new(title(s)).size(21.).strong().color(INK));
                ui.colored_label(super::MUTED, description);
            });
        });
        ui.add_space(8.);
        let mut choices = s["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        choices.sort_by_key(|action| match *action {
            "retry" => 1,
            "logout" => 2,
            "shutdown" => 3,
            _ => 0,
        });
        for (i, action) in choices.into_iter().enumerate() {
            let retry = action == "retry";
            let color = if i == 0 {
                BG
            } else if retry {
                ERROR
            } else {
                INK
            };
            let mut button = e::Button::new(RichText::new(label(action)).size(14.).color(color))
                .right_text(
                    RichText::new(if retry { "↻" } else { "→" })
                        .size(16.)
                        .color(color),
                )
                .min_size(vec2(ui.available_width(), 38.));
            if i == 0 {
                button = button.fill(GOLD);
            }
            if ui.add(button).clicked() {
                out.push(json!({"op":"record","action":action}));
            }
        }
    });
}

/// Reserve the action and history cards together, leaving the canvas at
/// full width on portrait tiles. Narrow landscape windows use a drawer.
pub(super) fn dock(
    ui: &mut e::Ui,
    art: &Art,
    s: &Value,
    out: &mut Vec<Value>,
    bounds: &mut Rect,
) -> bool {
    let mut rail = *bounds;
    let below =
        rail.width() >= 620. && rail.height() >= 650. && rail.height() >= rail.width() * 0.82;
    if below {
        rail.set_top(rail.bottom() - (rail.height() * 0.4).clamp(288., 460.));
        bounds.set_bottom(rail.top() - 14.);
    } else if rail.width() >= 830. && rail.height() >= 280. {
        rail.set_left(rail.right() - 320.);
        bounds.set_right(rail.left() - 14.);
    } else {
        return false;
    }
    let mut column = ui.new_child(e::UiBuilder::new().max_rect(rail));
    if below {
        column.spacing_mut().item_spacing.x = 14.;
        column.columns_const(|[choices, events]| {
            e::ScrollArea::vertical()
                .id_salt("actions")
                .show(choices, |ui| actions(ui, art, s, out));
            log(events, s, out);
        });
    } else {
        actions(&mut column, art, s, out);
        column.add_space(8.);
        if column.available_height() >= 100. {
            log(&mut column, s, out);
        }
    }
    true
}

fn log(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.strong("Event log");
            ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                ui.colored_label(TEAL, "Auto-record");
            });
        });
        ui.separator();
        if let Some(events) = s["events"].as_array() {
            let id = ui.make_persistent_id("log-position");
            let at = s["event_index"].as_u64().unwrap_or_default();
            let previous =
                ui.data_mut(|d| d.get_temp_mut_or_default::<Option<u64>>(id).replace(at));
            let mut area = e::ScrollArea::vertical()
                .id_salt("event-log")
                .auto_shrink([false, false]);
            if previous != Some(at) {
                let position = super::number(&s["event_index"], 0.);
                area = area.vertical_scroll_offset(
                    position
                        .mul_add(
                            30. + ui.spacing().item_spacing.y,
                            -ui.available_height() / 2.,
                        )
                        .max(0.),
                );
            }
            area.show_rows(ui, 30., events.len(), |ui, rows| {
                for i in rows {
                    let event = &events[i];
                    let action = super::string(&event["action"]);
                    let active = s["event_index"] == i;
                    let tint = if active {
                        GOLD
                    } else if action == "retry" {
                        ERROR
                    } else {
                        LABEL
                    };
                    let ms = event["ms"].as_f64().unwrap_or_default().round();
                    let name = if action == "retry" {
                        "Retry"
                    } else {
                        label(action)
                    };
                    let line = format!(
                        "{:02.0}:{:06.3}     {name}",
                        (ms / 60_000.).floor(),
                        ms % 60_000. / 1000.
                    );
                    if ui
                        .add(
                            e::Button::new(RichText::new(line).monospace().color(tint))
                                .selected(active)
                                .frame_when_inactive(active)
                                .min_size(vec2(ui.available_width(), 30.)),
                        )
                        .clicked()
                    {
                        out.push(json!({"op":"seek","ms":event["ms"]}));
                    }
                }
            });
        }
    });
}
