//! Studio view. The host applies commands after painting the status snapshot.
use super::PHASES;
use egui::{self as e, Color32 as Color, Context, Id, Key, Pos2, Rect, RichText, TextureId, vec2};
use serde_json::{Value, json};

mod chrome;
mod deck;
mod inspector;
mod lifecycle;
mod mock;
mod scenario;
mod strip;
use chrome::{Art, EDGE, FIELD, Icon, Kind, LABEL, MUTED};
mod panels;
#[cfg(test)]
mod preview_tests;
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

#[derive(Default, PartialEq, Eq)]
enum Deck {
    #[default]
    Timeline,
    SevenCues,
}

#[derive(Default)]
pub struct Ui {
    art: Option<Art>,
    line: String,
    focus_console: bool,
    drawer: Option<&'static str>,
    inspector_hidden: bool,
    deck: Deck,
    lifecycle: lifecycle::Editor,
    editing: bool,
    expanded: Option<bool>,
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
    fn classic(&self, s: &Value) -> bool {
        !s["events"].is_array()
            || (self.deck == Deck::SevenCues && !self.editing && s["draft"]["journeys"].is_null())
    }

    fn fronts<'a>(&mut self, textures: &'a [TextureId], s: &Value) -> &'a [TextureId] {
        self.lifecycle.preview = None;
        // The host registers both fronts before egui handles tab and
        // fullscreen input. Route them after input, by the published layout.
        let main = s["rendered_layout"]["heads"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or_else(|| {
                if s["rendered_revision"] == 0 {
                    0
                } else {
                    textures.len()
                }
            });
        let (textures, preview) = textures.split_at(main.min(textures.len()));
        self.lifecycle.live(textures, preview);
        textures
    }

    pub fn show(&mut self, root: &mut e::Ui, textures: &[TextureId], s: &Value) -> Vec<Value> {
        let textures = self.fronts(textures, s);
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
            if !self.editing && self.classic(s) {
                self.legacy_inspector(root, s, &mut out, pad, side);
            }
            self.timeline(root, &art, s, &mut out, pad);
        }
        e::CentralPanel::default()
            .frame(e::Frame::NONE.fill(BG).inner_margin(if full {
                e::Margin::ZERO
            } else {
                e::Margin {
                    left: pad,
                    right: if side && self.classic(s) && !self.editing {
                        0
                    } else {
                        pad
                    },
                    top: 12,
                    bottom: 12,
                }
            }))
            .show_inside(root, |ui| {
                if full {
                    canvas(ui, &art, textures, s);
                } else if self.editing {
                    self.editor(ui, s, &mut out);
                } else {
                    self.simulator(ui, &art, textures, s, &mut out);
                }
            });

        if self.drawer != Some("Import backdrop") {
            self.files.import_phase = None;
        }
        if !full && let Some(name) = self.drawer {
            let mut open = true;
            e::Window::new(name)
                .open(&mut open)
                .default_width(if name == "Actions" { 320. } else { 600. })
                .max_height(ctx.content_rect().height() * 0.8)
                .show(ctx, |ui| {
                    if name == "Actions" {
                        e::ScrollArea::vertical()
                            .show(ui, |ui| mock::actions(ui, &art, s, &mut out));
                    } else if name == "Inspector" {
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
        self.art = Some(art);
        // A shortcut earlier in this batch may have moved the playhead.
        if let Some(revision) = s.get("revision") {
            for command in out.iter_mut().filter(|c| c["op"] == "record") {
                command["revision"] = revision.clone();
            }
        }
        out
    }

    pub const fn selection(&self) -> Option<super::audition::Selection> {
        self.lifecycle.preview
    }

    pub const fn follow(&mut self) {
        self.lifecycle.follow();
    }

    fn editor(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let wide = ui.available_width() >= 1130.;
        let mut play_here = false;
        let mut body = ui.available_rect_before_wrap();
        if wide {
            self.lifecycle.scenario_open = false;
            let mut panel = body;
            panel.min.x = panel.right() - 270.;
            body.max.x = panel.left() - 12.;
            let mut column = ui.new_child(e::UiBuilder::new().max_rect(panel));
            play_here = scenario::show(&mut column, s, out);
        } else {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(self.lifecycle.scenario_open, "Scenario")
                    .clicked()
                {
                    self.lifecycle.scenario_open = !self.lifecycle.scenario_open;
                }
                ui.colored_label(TEAL, mock::title(s));
                if !self.lifecycle.scenario_open && ui.button("Play in Simulator").clicked() {
                    play_here = true;
                }
            });
            body = ui.available_rect_before_wrap();
        }
        let mut editor = ui.new_child(e::UiBuilder::new().max_rect(body));
        if self.lifecycle.scenario_open {
            play_here = scenario::show(&mut editor, s, out);
        } else {
            self.lifecycle.show(&mut editor, s, out);
            if let Some(row) = self.lifecycle.import.take() {
                self.files.kind = "image".into();
                self.files.import_phase = Some(PHASES[row]);
                self.drawer = Some("Import backdrop");
            }
        }
        if play_here {
            self.editing = false;
            self.lifecycle.scenario_open = false;
            self.follow();
            out.push(op(if s["ms"] == s["end_ms"] {
                "restart"
            } else {
                "play"
            }));
        }
    }

    fn timeline(&mut self, root: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>, pad: i8) {
        let width = root.available_width() - f32::from(pad + pad);
        let native = !self.classic(s);
        let expanded = self
            .expanded
            .get_or_insert_with(|| root.available_height() >= strip::height(width, true) + 320.);
        let height = if native {
            strip::height(width, *expanded)
        } else if width < 555. {
            200.
        } else {
            162.
        };
        e::Panel::bottom("deck")
            .frame(
                e::Frame::NONE
                    .fill(BG)
                    .inner_margin(e::Margin::symmetric(pad, 0)),
            )
            .exact_size(height)
            .show_inside(root, |ui| {
                if native {
                    strip::show(ui, art, s, out, expanded);
                } else {
                    deck::show(ui, art, s, out);
                }
            });
    }

    fn legacy_inspector(
        &mut self,
        root: &mut e::Ui,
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
    }

    fn simulator(
        &mut self,
        ui: &mut e::Ui,
        art: &Art,
        textures: &[TextureId],
        s: &Value,
        out: &mut Vec<Value>,
    ) {
        let mut bounds = ui.max_rect();
        let native = s["events"].is_array();
        let docked = native
            && !self.classic(s)
            && !self.inspector_hidden
            && mock::dock(ui, art, s, out, &mut bounds);
        ui.painter()
            .rect(bounds, 12., SURFACE, (1., EDGE), e::StrokeKind::Inside);
        let mut preview = ui.new_child(e::UiBuilder::new().max_rect(bounds.shrink(1.)));
        let mut bar = bounds.shrink2(vec2(10., 0.));
        bar.set_height(48.);
        let mut toolbar = preview.new_child(e::UiBuilder::new().max_rect(bar));
        toolbar.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            if bar.width() > 495. {
                art.emblem(ui, Icon::Cube);
                if let Some(id) = combo(
                    ui,
                    "scene",
                    string(&s["active"]),
                    &["hexrain", "hanami", "horizon"],
                ) {
                    out.push(json!({"op":"assign","phase":s["phase"],"type":"shader","source":id}));
                }
            }
            if bar.width() > 354. {
                ui.colored_label(MUTED, "/");
                ui.strong(mock::title(s));
            }
            ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                if art.button(ui, Icon::Inspector, "", "Open inspector", Kind::Plain) {
                    self.drawer = Some("Inspector");
                }
                if art.button(ui, Icon::Expand, "", "Fullscreen (F)", Kind::Plain) {
                    fullscreen(ui.ctx(), true);
                }
                if native && !docked && ui.button("Actions").clicked() {
                    self.drawer = Some("Actions");
                }
                if native {
                    chrome_button(ui, s, out);
                }
            });
        });
        let mut stage = bounds.shrink(1.);
        stage.set_top(bar.bottom());
        if stage.is_positive() {
            ui.painter().rect_filled(
                stage,
                e::CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 11,
                    se: 11,
                },
                FIELD,
            );
            let stage = preview.new_child(e::UiBuilder::new().max_rect(stage));
            canvas(&stage, art, textures, s);
        }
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
        let width = ui.available_width();
        let native = s["events"].is_array();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = if width < 850. { 3. } else { 7. };
            if width >= 940. {
                art.logo(ui, 139.);
                ui.label(
                    RichText::new(if s["dirty"] == true {
                        "Studio *"
                    } else {
                        "Studio"
                    })
                    .size(16.)
                    .color(GOLD),
                );
                ui.add_space(width.mul_add(0.5, -350.).clamp(1., 260.));
            }
            if native {
                for (name, editing) in [("Simulator", false), ("Lifecycle", true)] {
                    let selected = self.editing == editing;
                    let text =
                        RichText::new(name)
                            .size(14.)
                            .color(if selected { GOLD } else { MUTED });
                    let r = ui.add(
                        e::Button::new(text)
                            .frame_when_inactive(false)
                            .min_size(vec2(if width < 700. { 76. } else { 110. }, 36.)),
                    );
                    if selected {
                        ui.painter()
                            .hline(r.rect.x_range(), r.rect.bottom() + 2., (2., GOLD));
                    }
                    if r.clicked() {
                        self.editing = editing;
                        self.drawer = None;
                    }
                }
            }
            ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                if width < 830. || s["busy"] == true {
                    ui.menu_button("Tools", |ui| {
                        ui.horizontal(|ui| self.tools(ui, art, s, out, false));
                    });
                } else {
                    self.tools(ui, art, s, out, width > 1190. && !self.editing);
                }
                if self.editing {
                    chrome_button(ui, s, out);
                }
            });
        });
    }

    fn tools(&mut self, ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>, wide: bool) {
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
        if art.button(ui, Icon::Terminal, "", "Focus console (/)", Kind::Plain) {
            self.focus_console = true;
        }
        if !self.editing && art.button(ui, Icon::Inspector, "", "Toggle side panel", Kind::Plain) {
            if ui.ctx().content_rect().width() < 850. && self.classic(s) {
                self.drawer = Some("Inspector");
            } else {
                self.inspector_hidden = !self.inspector_hidden;
            }
        }
        for (name, icon, hint) in [
            ("redo", Icon::Redo, "Redo (Ctrl Shift Z)"),
            ("undo", Icon::Undo, "Undo (Ctrl Z)"),
        ] {
            if art.button(ui, icon, "", hint, Kind::Plain) {
                out.push(op(name));
            }
        }
        if s["busy"] == true && ui.button("Cancel job").clicked() {
            out.push(op("cancel"));
        }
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

fn chrome_button(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    if !mock::supports_chrome(s) {
        return;
    }
    let hidden = s["chrome_visible"] == false;
    if ui.button(RichText::new(if hidden {"Show chrome"} else {"Hide chrome"}).color(TEAL))
        .on_hover_text("Toggle simulated prompts and desktop windows across the journey. Excluded from captures and exports.")
        .clicked(){
        out.push(json!({"op":"toggle_chrome","value":hidden}));
    }
}

fn fullscreen(ctx: &Context, enabled: bool) {
    ctx.send_viewport_cmd(e::ViewportCommand::Fullscreen(enabled));
}

fn canvas(ui: &e::Ui, art: &Art, textures: &[TextureId], s: &Value) {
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
        mock::paint(ui, art, Rect::from_min_size(corner, size), s);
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
