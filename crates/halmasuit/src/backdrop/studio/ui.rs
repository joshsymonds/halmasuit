//! Studio view. The host applies commands after painting the status snapshot.
use super::PHASES;
use egui::{self as e, Color32 as Color, Context, Id, Key, Pos2, Rect, RichText, TextureId, vec2};
use serde_json::{Value, json};

mod inspector;
mod panels;
#[cfg(test)]
mod tests;

const GOLD: Color = Color::from_rgb(244, 198, 134);
const TEAL: Color = Color::from_rgb(116, 217, 204);
const SURFACE: Color = Color::from_rgb(18, 23, 32);
const INK: Color = Color::from_rgb(252, 245, 233);
const BG: Color = Color::from_rgb(9, 12, 19);
const CUES: [&str; 7] = [
    "Boot", "LUKS", "Greeter", "Desktop", "Lock", "Unlock", "Shutdown",
];
const START: [u16; 8] = [0, 3000, 5000, 8000, 13000, 16000, 19500, 24000];

#[derive(Default)]
pub struct Ui {
    line: String,
    focus_console: bool,
    drawer: Option<&'static str>,
    inspector_hidden: bool,
    query: String,
    scope: Option<usize>,
    files: panels::Files,
    bench: panels::Bench,
}

fn number(v: &Value, fallback: f32) -> f32 {
    v.as_f64()
        .map_or(fallback, <f32 as e::emath::Numeric>::from_f64)
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or("—")
}
fn display(v: &Value) -> String {
    if v.is_null() {
        return "—".into();
    }
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}
fn index(s: &Value) -> usize {
    PHASES
        .iter()
        .position(|&p| s["phase"] == p)
        .unwrap_or_default()
}
fn op(name: &str) -> Value {
    json!({"op":name})
}
fn play(s: &Value) -> Value {
    op(if s["playing"] == true {
        "pause"
    } else {
        "play"
    })
}
fn gold(ui: &mut e::Ui, label: &str) -> bool {
    ui.add(e::Button::new(RichText::new(label).strong().color(BG)).fill(GOLD))
        .clicked()
}
fn combo(ui: &mut e::Ui, id: &str, current: &str, items: &[&str]) -> Option<String> {
    let mut result = None;
    e::ComboBox::from_id_salt(id)
        .width(104.)
        .selected_text(current)
        .show_ui(ui, |ui| {
            for &item in items {
                if ui.selectable_label(current == item, item).clicked() {
                    result = Some(item.to_owned());
                }
            }
        });
    result
}

impl Ui {
    pub fn pending(&self) -> bool {
        self.files.pending()
    }
    pub fn show(&mut self, root: &mut e::Ui, textures: &[TextureId], s: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        let ctx = &root.ctx().clone();
        ctx.global_style_mut(|style| {
            style
                .text_styles
                .insert(e::TextStyle::Small, e::FontId::proportional(11.5));
            style
                .text_styles
                .insert(e::TextStyle::Body, e::FontId::proportional(14.));
            style.spacing.button_padding = vec2(8., 4.);
            let v = &mut style.visuals;
            v.panel_fill = BG;
            v.window_fill = SURFACE;
            v.override_text_color = None;
            v.widgets.noninteractive.fg_stroke.color = INK;
            v.widgets.inactive.weak_bg_fill = Color::from_rgb(35, 42, 55);
            v.selection.bg_fill = Color::from_rgb(47, 87, 86);
            v.selection.stroke.color = TEAL;
            v.hyperlink_color = GOLD;
            style.spacing.interact_size.y = 26.;
            style.spacing.item_spacing = vec2(7., 6.);
        });
        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        self.keys(ctx, full, s, &mut out);
        if !full {
            e::Panel::top("brand")
                .default_size(56.)
                .show_inside(root, |ui| self.header(ui, s, &mut out));
            e::Panel::bottom("terminal")
                .exact_size(70.)
                .show_inside(root, |ui| self.console(ui, s, &mut out));
            if !self.inspector_hidden && ctx.content_rect().width() >= 850. {
                e::Panel::right("settings")
                    .default_size(336.)
                    .size_range(310.0..=460.)
                    .show_inside(root, |ui| self.inspector(ui, s, &mut out));
            }
            e::Panel::bottom("deck")
                .exact_size(if root.available_width() < 720. {
                    186.
                } else {
                    126.
                })
                .show_inside(root, |ui| transport(ui, s, &mut out));
        }
        e::CentralPanel::default()
            .frame(
                e::Frame::NONE
                    .fill(BG)
                    .inner_margin(if full { 0 } else { 10 }),
            )
            .show_inside(root, |ui| {
                canvas(ui, textures, &s["rendered_layout"]);
                if !full {
                    let mut overlay =
                        ui.new_child(e::UiBuilder::new().max_rect(ui.max_rect().shrink(10.)));
                    overlay.horizontal(|ui| {
                        let scenes = ["hexrain", "hanami", "horizon"];
                        if let Some(id) = combo(ui, "scene", string(&s["active"]), &scenes) {
                            out.push(json!({
                                "op":"assign", "phase":s["phase"], "type":"shader", "source":id
                            }));
                        }
                        ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                            if ui.button("Fullscreen  F").clicked() {
                                fullscreen(ctx, true);
                            }
                        });
                    });
                }
            });
        if !full && let Some(name) = self.drawer {
            let mut open = true;
            e::Window::new(name)
                .open(&mut open)
                .default_width(600.)
                .max_height(ctx.content_rect().height() * 0.8)
                .show(ctx, |ui| {
                    if name == "Inspector" {
                        self.inspector(ui, s, &mut out);
                    } else {
                        e::ScrollArea::vertical().show(ui, |ui| match name {
                            "Source" => self.files.source(ui, s, &mut out),
                            "Measure" => self.bench.show(ui, s, &mut out),
                            _ => self.files.config(ui, s, &mut out),
                        });
                    }
                });
            if !open {
                self.drawer = None;
            }
        }
        out
    }

    fn keys(&mut self, ctx: &Context, full: bool, s: &Value, out: &mut Vec<Value>) {
        if ctx.egui_wants_keyboard_input() || e::Popup::is_any_open(ctx) {
            return;
        }
        let mut toggle = false;
        ctx.input_mut(|i| {
            if i.key_pressed(Key::Escape) {
                if full {
                    toggle = true;
                } else {
                    self.drawer = None;
                }
            }
            if i.key_pressed(Key::F) || i.key_pressed(Key::F11) {
                toggle = true;
            }
            if !full && i.consume_key(e::Modifiers::NONE, Key::Slash) {
                self.focus_console = true;
                i.events
                    .retain(|event| !matches!(event,e::Event::Text(t) if t=="/"));
            }
            if i.modifiers.command {
                if i.key_pressed(Key::Z) {
                    out.push(op(if i.modifiers.shift { "redo" } else { "undo" }));
                }
                return;
            }
            for (key, event) in [
                (Key::Space, play(s)),
                (Key::J, op("reverse")),
                (Key::K, op("pause")),
                (Key::L, op("play")),
                (Key::ArrowLeft, json!({"op":"step","frames":-1})),
                (Key::ArrowRight, json!({"op":"step","frames":1})),
            ] {
                if i.key_pressed(key) {
                    out.push(event);
                }
            }
        });
        if toggle {
            fullscreen(ctx, !full);
        }
    }

    fn header(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.add_space(10.);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("◈ Halmasuit").color(GOLD).strong().size(22.));
            ui.label(
                RichText::new(if s["dirty"] == true {
                    "Studio *"
                } else {
                    "Studio"
                })
                .size(16.),
            );
            ui.separator();
            if ui.button("Console  /").clicked() {
                self.focus_console = true;
            }
            if ui.button("Source").clicked() {
                self.drawer = Some("Source");
            }
            if ui.button("Open shader").clicked() {
                self.files.kind = "shader".into();
                self.drawer = Some("Open asset");
            }
            if gold(ui, "Config") {
                self.drawer = Some("Config");
            }
            for name in ["undo", "redo"] {
                if ui.button(name).clicked() {
                    out.push(op(name));
                }
            }
            if ui.button("Inspector").clicked() {
                if ui.ctx().content_rect().width() < 850. {
                    self.drawer = Some("Inspector");
                } else {
                    self.inspector_hidden = !self.inspector_hidden;
                }
            }
            if s["busy"] == true && ui.button("Cancel job").clicked() {
                out.push(op("cancel"));
            }
        });
        ui.add_space(10.);
    }

    fn console(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.horizontal(|ui| {
            ui.colored_label(TEAL, ">_");
            let r = ui.add(
                e::TextEdit::singleline(&mut self.line)
                    .desired_width((ui.available_width() - 60.).max(40.))
                    .font(e::TextStyle::Monospace)
                    .hint_text("Command   /   seek 8.5"),
            );
            if std::mem::take(&mut self.focus_console) {
                r.request_focus();
            }
            if (ui.button("Run").clicked()
                || r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                && !self.line.trim().is_empty()
            {
                out.push(json!({"op":"console","line":std::mem::take(&mut self.line)}));
                r.request_focus();
            }
        });
        ui.horizontal(|ui| {
            ui.small(format!(
                "{}   r{}   •   frame {}   r{}   {}",
                display(&s["target"]),
                display(&s["revision"]),
                display(&s["frame"]),
                display(&s["rendered_revision"]),
                display(&s["rendered_source"])
            ));
            let msg = if s["diagnostic"].as_str().is_some_and(|v| !v.is_empty()) {
                &s["diagnostic"]
            } else {
                &s["message"]
            };
            ui.add(e::Label::new(RichText::new(display(msg)).color(GOLD)).truncate())
                .on_hover_text(display(msg));
        });
    }
}

fn fullscreen(ctx: &Context, enabled: bool) {
    ctx.send_viewport_cmd(e::ViewportCommand::Fullscreen(enabled));
}

fn canvas(ui: &e::Ui, textures: &[TextureId], layout: &Value) {
    let bounds = ui.max_rect();
    let ratio = number(&layout["width"], 16.).max(1.) / number(&layout["height"], 9.).max(1.);
    let count = f32::from(u16::try_from(textures.len()).unwrap_or(u16::MAX).max(1));
    let w = (bounds.width() / count).min(bounds.height() * ratio);
    let size = vec2(w, w / ratio);
    let mut corner = bounds.center() - vec2(w * count, size.y) * 0.5;
    for &texture in textures {
        ui.painter().image(
            texture,
            Rect::from_min_size(corner, size),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
            Color::WHITE,
        );
        corner.x += w;
    }
    if textures.is_empty() {
        ui.painter().text(
            bounds.center(),
            e::Align2::CENTER_CENTER,
            "Waiting for preview",
            e::FontId::proportional(16.),
            GOLD,
        );
    }
}

fn transport(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    ui.horizontal_wrapped(|ui| {
        let phase = index(s);
        if ui.button("|<").on_hover_text("Previous cue").clicked() {
            out.push(json!({"op":"cue","phase":PHASES[phase.saturating_sub(1)]}));
        }
        if ui
            .selectable_label(s["reverse"] == true, "Reverse")
            .clicked()
        {
            out.push(op("reverse"));
        }
        if gold(
            ui,
            if s["playing"] == true {
                "Pause"
            } else {
                "Play"
            },
        ) {
            out.push(play(s));
        }
        if ui.button(">|").on_hover_text("Next cue").clicked() {
            out.push(json!({"op":"cue","phase":PHASES[(phase+1).min(6)]}));
        }
        for (frames, label) in [(-1, "−1f"), (1, "+1f")] {
            if ui.button(label).clicked() {
                out.push(json!({"op":"step","frames":frames}));
            }
        }
        let t = s["ms"].as_f64().unwrap_or_default() / 1000.;
        ui.monospace(format!("00:{t:06.3} / 00:24.000"));
        if ui.selectable_label(s["loop"] == true, "Loop").clicked() {
            out.push(json!({"op":"loop","value":s["loop"]!=true}));
        }
        if let Some(rate) = combo(
            ui,
            "speed",
            &format!("{}×", display(&s["speed"])),
            &["0.25×", "0.5×", "1×", "1.5×", "2×"],
        ) {
            out.push(json!({"op":"speed","value":rate.trim_end_matches('×').parse::<f64>().ok()}));
        }
    });
    timeline(ui, s, out);
}

fn timeline(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let (_, r) = ui.allocate_space(vec2(ui.available_width(), 49.));
    let response = ui.interact(r, Id::new("storyboard"), e::Sense::click_and_drag());
    let x = |t: f32| r.left() + r.width() * t / 24000.;
    for second in 0..24_u16 {
        let pos = Pos2::new(x(f32::from(second) * 1000.), r.top());
        if second % 3 == 0 {
            ui.painter().text(
                pos,
                e::Align2::LEFT_TOP,
                format!("{second}s"),
                e::FontId::monospace(11.),
                Color::GRAY,
            );
        }
        ui.painter()
            .vline(pos.x, r.top() + 14.0..=r.top() + 18., (1., Color::GRAY));
    }
    let colors = [
        [46, 78, 118],
        [55, 70, 105],
        [90, 78, 118],
        [42, 103, 108],
        [43, 79, 86],
        [99, 76, 96],
        [120, 74, 51],
    ];
    for (n, span) in START.windows(2).enumerate() {
        let band = Rect::from_min_max(
            Pos2::new(x(span[0].into()), r.top() + 19.),
            Pos2::new(x(span[1].into()) - 2., r.bottom()),
        );
        let active = index(s) == n;
        let [red, green, blue] = colors[n];
        ui.painter()
            .rect_filled(band, 4., Color::from_rgb(red, green, blue));
        if active {
            ui.painter()
                .rect_stroke(band, 4., (1.5, GOLD), e::StrokeKind::Inside);
        }
        ui.painter().with_clip_rect(band).text(
            band.center(),
            e::Align2::CENTER_CENTER,
            CUES[n],
            e::FontId::proportional(12.),
            if active { GOLD } else { INK },
        );
    }
    ui.painter()
        .vline(x(number(&s["ms"], 0.)), r.y_range(), (2., GOLD));
    if (response.clicked() || response.dragged())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let ms = ((pos.x - r.left()) / r.width()).clamp(0., 1.) * 24000.;
        out.push(
            json!({"op":"seek","ms":<u16 as e::emath::Numeric>::from_f64(f64::from(ms.round()))}),
        );
    }
    ui.horizontal_wrapped(|ui| {
        for (n, name) in CUES.iter().enumerate() {
            if ui.selectable_label(n == index(s), *name).clicked() {
                out.push(json!({"op":"cue","phase":PHASES[n]}));
            }
        }
    });
}
