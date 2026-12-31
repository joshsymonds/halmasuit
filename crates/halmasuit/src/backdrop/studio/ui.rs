//! Studio view. The host applies commands after painting the status snapshot.
use super::PHASES;
use egui::{self as e, Color32 as Color, Context, Id, Key, Pos2, Rect, RichText, TextureId, vec2};
use serde_json::{Value, json};

mod chrome;
mod deck;
mod inspector;
mod mock;
use chrome::{Art, EDGE, FIELD, Icon, Kind, LABEL, MUTED};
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

#[derive(Default)]
pub struct Ui {
    art: Option<Art>,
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
    let title = |value: &str| match (id, value) {
        ("scene" | "source", "hexrain" | "horizon" | "hanami") | ("type" | "effect", _) => {
            let mut name = value.to_owned();
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            name
        }
        _ => value.to_owned(),
    };
    let width = match id {
        "speed" => 72.,
        "scene" => 90.,
        "type" | "source" | "phase" | "effect" => ui.spacing().combo_width,
        _ => 104.,
    };
    e::ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(title(current))
        .show_ui(ui, |ui| {
            for &item in items {
                if ui.selectable_label(current == item, title(item)).clicked() {
                    result = Some(item.to_owned());
                }
            }
        });
    result
}

impl Ui {
    pub fn reset_document(&mut self) {
        // Artwork belongs to the window. Reopening while hidden must not
        // queue new uploads ahead of every deferred paint.
        *self = Self {
            art: self.art.take(),
            ..Self::default()
        };
    }

    pub fn source_applied(&mut self, status: &Value) {
        self.files.applied(status);
    }

    pub fn pending(&self) -> bool {
        self.files.pending()
    }
    pub fn show(&mut self, root: &mut e::Ui, textures: &[TextureId], s: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        let ctx = &root.ctx().clone();
        ctx.global_style_mut(chrome::style);
        let art = self.art.take().unwrap_or_else(|| Art::load(ctx));
        let pad = if ctx.content_rect().width() >= 1100. {
            20
        } else {
            10
        };
        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        // Put the inspector below the preview when a full-width 16:9 frame
        // and both cards fit vertically, as in a half-monitor Niri tile.
        let screen = ctx.content_rect();
        let side = !self.inspector_hidden
            && screen.width() >= 850.
            && screen.height() - screen.width() * 9. / 16. < 660.;
        self.keys(ctx, full, s, &mut out);
        if !full {
            e::Panel::top("brand")
                .frame(
                    e::Frame::NONE
                        .fill(FIELD)
                        .inner_margin(e::Margin::symmetric(pad, 10)),
                )
                .exact_size(60.)
                .show_inside(root, |ui| self.header(ui, &art, s, &mut out));
            e::Panel::bottom("terminal")
                .frame(
                    e::Frame::NONE
                        .fill(BG)
                        .inner_margin(e::Margin::symmetric(pad, 9)),
                )
                .exact_size(88.)
                .show_inside(root, |ui| self.console(ui, &art, s, &mut out));
            self.workspace_panels(root, &art, s, &mut out, pad, side);
        }
        e::CentralPanel::default()
            .frame(e::Frame::NONE.fill(BG))
            .show_inside(root, |ui| {
                let mut rect = ui.max_rect();
                if !full {
                    rect.min += vec2(f32::from(pad), 14.);
                    if !side {
                        rect.max.x -= f32::from(pad);
                    }
                    ui.painter()
                        .rect_filled(rect, 12., e::Color32::from_rgb(5, 8, 13));
                }
                let stage = ui.new_child(e::UiBuilder::new().max_rect(rect));
                canvas(&stage, textures, s);
                if !full {
                    overlay(ui, rect, &art, s, &mut out);
                }
            });
        self.art = Some(art);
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

    fn workspace_panels(
        &mut self,
        root: &mut e::Ui,
        art: &Art,
        s: &Value,
        out: &mut Vec<Value>,
        pad: i8,
        side: bool,
    ) {
        let screen = root.ctx().content_rect();
        if !side && !self.inspector_hidden && screen.width() >= 850. {
            let height =
                (screen.height() - 324. - (screen.width() - f32::from(pad + pad)) * 9. / 16.)
                    .clamp(350., 510.);
            e::Panel::bottom("lower-inspector")
                .frame(e::Frame::NONE.fill(BG).inner_margin(e::Margin {
                    left: pad,
                    right: pad,
                    top: 14,
                    bottom: 0,
                }))
                .exact_size(height)
                .show_inside(root, |ui| self.lower_inspector(ui, s, out));
        }
        if side {
            e::Panel::right("settings")
                .frame(e::Frame::NONE.fill(BG).inner_margin(e::Margin {
                    left: 14,
                    right: pad,
                    top: 14,
                    bottom: 0,
                }))
                .default_size(364.)
                .size_range(340.0..=468.)
                .show_inside(root, |ui| self.inspector(ui, s, out));
        }
        let margin = e::Margin {
            left: pad,
            right: if side { 0 } else { pad },
            top: 0,
            bottom: 0,
        };
        e::Panel::bottom("deck")
            .frame(e::Frame::NONE.fill(BG).inner_margin(margin))
            .exact_size(if root.available_width() < 555. {
                200.
            } else {
                162.
            })
            .show_inside(root, |ui| deck::show(ui, art, s, out));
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

    fn header(&mut self, ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
        let wide = ui.available_width() > 855.;
        let compact = ui.available_width() < 625.;
        ui.horizontal_centered(|ui| {
            ui.set_height(36.);
            ui.spacing_mut().item_spacing.x = if compact { 2. } else { 8. };
            if !compact {
                art.logo(ui, 139.);
                ui.add_space(4.);
                ui.separator();
            }
            ui.label(
                RichText::new(if s["dirty"] == true {
                    "Studio *"
                } else {
                    "Studio"
                })
                .size(15.)
                .color(LABEL),
            );
            ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                let label = |v: &'static str| if wide { v } else { "" };
                if art.button(
                    ui,
                    Icon::Config,
                    label("Config"),
                    "Project configuration and export",
                    Kind::Primary,
                ) {
                    self.drawer = Some("Config");
                }
                if art.button(
                    ui,
                    Icon::Folder,
                    label("Open shader"),
                    "Open shader",
                    Kind::Plain,
                ) {
                    self.files.kind = "shader".into();
                    self.drawer = Some("Open asset");
                }
                if art.button(
                    ui,
                    Icon::Code,
                    label("Source"),
                    "Edit shader source",
                    Kind::Outline,
                ) {
                    self.drawer = Some("Source");
                }
                if art.button(
                    ui,
                    Icon::Terminal,
                    label("Console"),
                    "Focus console (/)",
                    Kind::Plain,
                ) {
                    self.focus_console = true;
                }
                if art.button(ui, Icon::Inspector, "", "Toggle inspector", Kind::Plain) {
                    if ui.ctx().content_rect().width() < 850. {
                        self.drawer = Some("Inspector");
                    } else {
                        self.inspector_hidden = !self.inspector_hidden;
                    }
                }
                if !compact {
                    ui.separator();
                    for (name, icon, hint) in [
                        ("redo", Icon::Redo, "Redo (Ctrl Shift Z)"),
                        ("undo", Icon::Undo, "Undo (Ctrl Z)"),
                    ] {
                        if art.button(ui, icon, "", hint, Kind::Plain) {
                            out.push(op(name));
                        }
                    }
                }
                if s["busy"] == true && ui.button("Cancel job").clicked() {
                    out.push(op("cancel"));
                }
            });
        });
    }
    fn console(&mut self, ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
        e::Frame::NONE
            .fill(FIELD)
            .stroke((1., EDGE))
            .corner_radius(9)
            .inner_margin(e::Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    art.emblem(ui, Icon::Terminal);
                    ui.colored_label(GOLD, "studio");
                    let r = ui.add(
                        e::TextEdit::singleline(&mut self.line)
                            .frame(e::Frame::NONE)
                            .desired_width((ui.available_width() - 54.).max(40.))
                            .font(e::TextStyle::Monospace)
                            .hint_text("Try   seek lock   or   status"),
                    );
                    if std::mem::take(&mut self.focus_console) {
                        r.request_focus();
                    }
                    if (art.button(ui, Icon::Enter, "", "Run command (Enter)", Kind::Plain)
                        || r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                        && !self.line.trim().is_empty()
                    {
                        out.push(json!({"op":"console","line":std::mem::take(&mut self.line)}));
                        r.request_focus();
                    }
                });
            });
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = 15.;
            let d = &s["diagnostic"];
            let failed = d.as_str().is_some_and(|v| !v.is_empty());
            let (rect, _) = ui.allocate_exact_size(vec2(8., 12.), e::Sense::hover());
            ui.painter()
                .circle_filled(rect.center(), 3., if failed { GOLD } else { TEAL });
            let info = format!(
                "{}  ·  {}  ·  frame {}  ·  r{} / r{}",
                CUES[index(s)],
                display(&s["rendered_source"]),
                display(&s["frame"]),
                display(&s["rendered_revision"]),
                display(&s["revision"])
            );
            ui.label(RichText::new(info).small().color(MUTED))
                .on_hover_text(format!("Target  {}", display(&s["target"])));
            let msg = if failed { d } else { &s["message"] };
            if msg.as_str().is_some_and(|v| !v.is_empty()) {
                ui.add(e::Label::new(RichText::new(display(msg)).small().color(GOLD)).truncate())
                    .on_hover_text(display(msg));
            } else {
                ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} × {}    /    {}",
                            display(&s["width"]),
                            display(&s["height"]),
                            display(&s["target"])
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
            }
        });
    }
}

fn overlay(ui: &mut e::Ui, rect: Rect, art: &Art, s: &Value, out: &mut Vec<Value>) {
    let mut layer = ui.new_child(e::UiBuilder::new().max_rect(rect.shrink(14.)));
    let glass = e::Frame::NONE
        .fill(FIELD.gamma_multiply(0.94))
        .stroke((1., EDGE))
        .corner_radius(8)
        .inner_margin(e::Margin::symmetric(8, 3));
    layer.horizontal(|ui| {
        glass.show(ui, |ui| {
            ui.horizontal(|ui| {
                art.emblem(ui, Icon::Cube);
                ui.visuals_mut().widgets.inactive.weak_bg_fill = Color::TRANSPARENT;
                ui.visuals_mut().widgets.inactive.bg_stroke = e::Stroke::NONE;
                let scenes = ["hexrain", "hanami", "horizon"];
                if let Some(id) = combo(ui, "scene", string(&s["active"]), &scenes) {
                    out.push(
                        json!({"op":"assign", "phase":s["phase"],"type":"shader","source":id}),
                    );
                }
            });
        });
    });
    layer.with_layout(e::Layout::bottom_up(e::Align::Min), |ui| {
        ui.horizontal(|ui| {
            let status = if s["playing"] == true {
                "Playing"
            } else {
                "Paused"
            };
            glass.show(ui, |ui| {
                ui.label(
                    RichText::new(format!("{}   /   {status}", CUES[index(s)]))
                        .size(12.)
                        .color(INK),
                );
            });
            ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                if art.button(ui, Icon::Expand, "", "Fullscreen (F)", Kind::Outline) {
                    fullscreen(ui.ctx(), true);
                }
            });
        });
    });
}

fn fullscreen(ctx: &Context, enabled: bool) {
    ctx.send_viewport_cmd(e::ViewportCommand::Fullscreen(enabled));
}

fn canvas(ui: &e::Ui, textures: &[TextureId], s: &Value) {
    let layout = &s["rendered_layout"];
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
        mock::paint(ui, Rect::from_min_size(corner, size), s);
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
