//! Selection belongs to this view. Editing never seeks or records a simulator action.
use super::super::audition::Selection;
use super::{
    Art, Color, EDGE, GOLD, INK, MUTED, PHASES, Rect, RichText, SURFACE, TEAL, Value, combo, e,
    json, string, vec2,
};
use crate::wallpaper::Phase;

pub(super) mod fields;
mod graph;
#[cfg(test)]
mod tests;

pub(super) struct Editor {
    row: usize,
    from: Option<usize>,
    open: bool,
    pub(super) preview: Option<Selection>,
    icons: Option<Art>,
    following: bool,
    pub(super) scenario_open: bool,
    pub(super) import: Option<usize>,
    live: Vec<e::TextureId>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            row: 3,
            from: None,
            open: false,
            preview: None,
            icons: None,
            following: false,
            scenario_open: false,
            import: None,
            live: Vec::new(),
        }
    }
}

const fn name(row: usize) -> &'static str {
    [
        "Boot", "LUKS", "Greeter", "Desktop", "Locked", "Desktop", "Shutdown",
    ][row]
}

const fn binding(row: usize) -> &'static str {
    match row {
        0 => Phase::Boot.name(),
        1 => {
            halmasuit_events::canonical_name(&halmasuit_introspect::Event::LuksPromptShown).unwrap()
        }
        2 => Phase::Greeter.name(),
        3 | 5 => Phase::Desktop.name(),
        4 => Phase::Locked.name(),
        _ => Phase::Shutdown.name(),
    }
}

impl Editor {
    pub(super) const fn follow(&mut self) {
        self.following = true;
        self.preview = None;
    }
    pub(super) fn live(&mut self, main: &[e::TextureId], preview: &[e::TextureId]) {
        let textures = if self.following { main } else { preview };
        self.live.clear();
        self.live.extend_from_slice(textures);
    }
    fn select(&mut self, from: Option<usize>, row: usize, narrow: bool) {
        if self.following || self.row != row || self.from != from {
            self.live.clear();
        }
        self.following = false;
        self.row = row;
        self.from = from;
        self.open = narrow;
    }

    pub(super) fn show(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let area = ui.available_rect_before_wrap();
        let narrow = area.width() < 850.;
        let mut graph = area;
        let mut inspector = area;
        if !narrow {
            self.open = false;
            inspector.min.x = area.right() - (area.width() * 0.265).clamp(288., 360.);
            graph.max.x = inspector.left() - 14.;
        }
        if !self.open {
            let mut map = ui.new_child(e::UiBuilder::new().max_rect(graph));
            map.painter()
                .rect_filled(graph, 12, Color::from_rgb(10, 14, 22));
            e::ScrollArea::both()
                .id_salt("lifecycle-map")
                .auto_shrink([false, false])
                .show(&mut map, |ui| self.graph(ui, s, narrow));
            if narrow {
                return;
            }
        }
        let mut panel = ui.new_child(e::UiBuilder::new().max_rect(inspector));
        panel.painter().rect_filled(inspector, 12, SURFACE);
        panel
            .painter()
            .rect_stroke(inspector, 12, (1., EDGE), e::StrokeKind::Inside);
        panel.set_clip_rect(inspector.intersect(ui.clip_rect()));
        e::Frame::NONE.inner_margin(15).show(&mut panel, |ui| {
            if narrow
                && (ui.button("←  Close").clicked() || ui.input(|i| i.key_pressed(e::Key::Escape)))
            {
                self.open = false;
                return;
            }
            e::ScrollArea::vertical()
                .id_salt(("properties", self.row, self.from))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.push_id((self.row, self.from), |ui| self.properties(ui, s, out));
                });
        });
    }

    fn video(&self, ui: &e::Ui, image: Rect, s: &Value) {
        ui.painter().rect_filled(image, 8, super::BG);
        if self.live.is_empty() {
            ui.painter().text(
                image.center(),
                e::Align2::CENTER_CENTER,
                "Waiting for preview",
                e::FontId::proportional(13.),
                MUTED,
            );
            return;
        }
        let ratio = super::number(&s["width"], 16.) / super::number(&s["height"], 9.).max(1.);
        let count = f32::from(u16::try_from(self.live.len()).unwrap_or(u16::MAX));
        let width = (image.width() / count).min(image.height() * ratio);
        let mut corner = image.center() - vec2(width * count, width / ratio) * 0.5;
        for &texture in &self.live {
            ui.painter().image(
                texture,
                Rect::from_min_size(corner, vec2(width, width / ratio)),
                Rect::from_min_max(e::Pos2::ZERO, e::pos2(1., 1.)),
                Color::WHITE,
            );
            corner.x += width;
        }
    }

    fn properties(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let to = name(self.row);
        let (kind, title) = self.from.map_or_else(
            || ("State backdrop", to.into()),
            |from| ("Transition", format!("{} → {to}", name(from))),
        );
        ui.label(RichText::new(kind).color(GOLD).small());
        ui.label(RichText::new(title).color(INK).strong().size(19.));
        ui.add_space(5.);
        let width = ui.available_width().min(340.);
        let (image, _) = ui.allocate_exact_size(vec2(width, width * 9. / 16.), e::Sense::hover());
        if !self.following && ui.is_rect_visible(image) {
            self.preview = Some(Selection {
                row: self.row,
                from: self.from,
                imported_resume: s["imported_resume"] == true,
            });
        }
        self.video(ui, image, s);
        if s["events"].is_array() {
            let label = if self.following {
                "Journey preview · select a card or arrow to audition"
            } else if self.from.is_some() {
                "Looping transition · scrub for journey"
            } else {
                "Live state · scrub for journey"
            };
            ui.colored_label(TEAL, label);
        }
        ui.add_space(7.);
        ui.spacing_mut().interact_size.y = 28.;
        ui.spacing_mut().combo_width = ui.available_width().min(300.);
        if self.from.is_some() {
            fields::transition(ui, s, self.row, out);
        } else {
            fields::backdrop(ui, s, self.row, out);
            if ui.button("+ Import image or video").clicked() {
                self.import = Some(self.row);
            }
        }
        ui.add_space(8.);
        ui.separator();
        ui.label(RichText::new("Runtime binding").color(GOLD).small());
        ui.label(RichText::new(binding(self.row)).color(TEAL).monospace());
        let explanation = match self.row {
            1 => "Optional disk prompt over Boot. Retrying keeps the same prompt.",
            2 => "Skip disk, Decrypt and Sign out share this Greeter transition.",
            3 | 5 => {
                "Sign in starts a desktop. Resume returns to it. Both share one runtime event. Match backdrop and timing for export."
            }
            4 => "Lock covers the current desktop. Retrying keeps it locked.",
            6 => "Power off and Shut down share this transition.",
            _ => "Boot sets the initial backdrop across scenarios.",
        };
        ui.label(RichText::new(explanation).color(MUTED));
        if self.row == 5 {
            ui.small("Imported Unlock cues use their own defaults. New Resume events inherit Desktop. An explicit ramp applies to both.");
        }
        if let Some(errors) = s["export_errors"].as_array().filter(|a| !a.is_empty()) {
            ui.separator();
            ui.label(RichText::new("Export unavailable").color(GOLD));
            for error in errors {
                ui.label(super::display(error));
            }
        }
    }
}

fn hexrain(p: &Value) -> bool {
    p["type"] == "shader" && p["source"] == "hexrain"
}

fn rgb(value: &Value) -> [u8; 3] {
    let [_, r, g, b] = u32::from_str_radix(string(value).trim_start_matches('#'), 16)
        .unwrap_or_default()
        .to_be_bytes();
    [r, g, b]
}

fn preview(ui: &e::Ui, rect: Rect, p: &Value, row: usize, from: Option<usize>) {
    if hexrain(p) {
        // Atlas of approved 320×180 stills, in row order with Unlock replaced by
        // Shutdown, followed by decrypt, login, locking and unlock.
        let texture = ui
            .ctx()
            .data_mut(|data| data.get_temp::<e::TextureHandle>(e::Id::new("journey-stills")));
        let texture = texture.unwrap_or_else(|| {
            let rgba = image::load_from_memory(include_bytes!("lifecycle/frames.png"))
                .expect("bundled Hexrain stills")
                .into_rgba8();
            let handle = ui.ctx().load_texture(
                "Hexrain lifecycle",
                e::ColorImage::from_rgba_unmultiplied([640, 900], rgba.as_raw()),
                e::TextureOptions::LINEAR,
            );
            ui.ctx()
                .data_mut(|data| data.insert_temp(e::Id::new("journey-stills"), handle.clone()));
            handle
        });
        let cell: u8 = match (from, row) {
            (Some(1), 2) => 6,
            (Some(_), 3) => 7,
            (Some(_), 4) => 8,
            (_, 5) => 9,
            (_, 6) => 5,
            _ => u8::try_from(row).expect("cue index"),
        };
        let origin = e::pos2(f32::from(cell % 2) * 0.5, f32::from(cell / 2) * 0.2);
        let aspect = rect.aspect_ratio() * 9. / 16.;
        let uv = Rect::from_center_size(
            origin + vec2(0.25, 0.1),
            vec2(0.499 * aspect.min(1.), 0.199 / aspect.max(1.)),
        );
        e::Image::new((texture.id(), rect.size()))
            .uv(uv)
            .corner_radius(8)
            .paint_at(ui, rect);
    } else if p["type"] == "solid" || p["type"] == "gradient" {
        let color = |v: &Value| {
            let [r, g, b] = rgb(v);
            Color::from_rgb(r, g, b)
        };
        let a = color(&p["a"]);
        let b = if p["type"] == "gradient" {
            color(&p["b"])
        } else {
            a
        };
        let mut mesh = e::Mesh::default();
        mesh.colored_vertex(rect.left_top(), a);
        mesh.colored_vertex(rect.right_top(), a);
        mesh.colored_vertex(rect.right_bottom(), b);
        mesh.colored_vertex(rect.left_bottom(), b);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(2, 3, 0);
        ui.painter().add(mesh);
    } else {
        ui.painter().rect_filled(rect, 8, EDGE);
        let tag = if p["type"] == "hold" {
            "Hold"
        } else {
            string(&p["source"])
        };
        ui.painter()
            .with_clip_rect(rect.intersect(ui.clip_rect()))
            .text(
                rect.center_top() + vec2(0., 5.),
                e::Align2::CENTER_TOP,
                tag,
                e::FontId::proportional(12.),
                INK,
            );
    }
}
