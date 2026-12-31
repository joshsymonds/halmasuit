use super::{GOLD, TEAL, Value, combo, display, e, gold, json, number, op, string, vec2};
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub(super) struct Files {
    pub kind: String,
    asset: String,
    path: String,
    export: String,
    confirm: bool,
    buffers: HashMap<(String, String, String), String>,
    file: Option<String>,
}

impl Files {
    pub fn pending(&self) -> bool {
        !self.buffers.is_empty()
    }
    pub fn config(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        self.import(ui, s, out);
        self.project(ui, s, out);
    }
    fn import(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.heading("Import trusted media or GLSL");
        ui.horizontal_wrapped(|ui| {
            if self.kind.is_empty() {
                self.kind = "shader".into();
            }
            if let Some(kind) = combo(ui, "import", &self.kind, &["shader", "image", "video"]) {
                self.kind = kind;
            }
            ui.add(e::TextEdit::singleline(&mut self.asset).hint_text("Local asset path"));
            if s["draft"]["assets"][string(&s["active"])]["path"].is_string()
                && ui.button("Relink active").clicked()
            {
                out.push(json!({"op":"relink","path":self.asset}));
            }
            if gold(ui, "Import") {
                out.push(json!({"op":"import","path":self.asset,"type":self.kind}));
            }
        });
        ui.separator();
    }
    fn project(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.heading("Project");
        ui.label(format!("Current   {}", display(&s["path"])));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(e::TextEdit::singleline(&mut self.path).hint_text("Draft JSON path"))
                .changed()
            {
                self.confirm = false;
            }
            if ui.button("Open").clicked() {
                if s["dirty"] == true || !self.buffers.is_empty() {
                    self.confirm = true;
                } else {
                    out.push(json!({"op":"open","path":self.path}));
                }
            }
            if ui
                .add_enabled(
                    !self.path.is_empty() || s["path"].is_string(),
                    e::Button::new("Save draft"),
                )
                .clicked()
            {
                let path = if self.path.is_empty() {
                    string(&s["path"])
                } else {
                    &self.path
                };
                out.push(json!({"op":"save","path":path}));
            }
        });
        if !self.buffers.is_empty() {
            ui.colored_label(
                GOLD,
                "Unapplied Source text stays in this editor. Apply it before saving.",
            );
        }
        if self.confirm {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Discard draft changes and open").clicked() {
                    self.confirm = false;
                    out.push(json!({"op":"open","discard":true,"path":self.path}));
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = false;
                }
            });
        }
        ui.separator();
        ui.heading("NixOS export");
        ui.label(
            "Only export files you intend to install. Check early boot assets before sharing.",
        );
        for phase in s["draft"]["phases"].as_array().into_iter().flatten() {
            ui.monospace(format!(
                "{}   {}   {}   {}   {} ms",
                display(&phase["cue"]),
                display(&phase["type"]),
                display(&phase["source"]),
                display(&phase["effect"]),
                display(&phase["ms"])
            ));
        }
        if let Some(assets) = s["initrd_assets"].as_array() {
            ui.label("Files selected for the initrd");
            for file in assets {
                ui.monospace(display(file));
            }
        }
        let errors = &s["export_errors"];
        if let Some(list) = errors.as_array() {
            for err in list {
                ui.colored_label(GOLD, display(err));
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(e::TextEdit::singleline(&mut self.export).hint_text("Export path"));
            if ui
                .add_enabled(
                    errors.as_array().is_some_and(Vec::is_empty),
                    e::Button::new("Export"),
                )
                .clicked()
            {
                out.push(json!({"op":"export","path":self.export}));
            }
        });
    }

    pub fn source(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let active = string(&s["active"]);
        ui.label(format!(
            "Editing {active}   •   Rendered {}   r{}",
            display(&s["rendered_source"]),
            display(&s["rendered_revision"])
        ));
        if !s["diagnostic"].is_null() {
            ui.colored_label(GOLD, display(&s["diagnostic"]));
        }
        let files: Vec<_> = s["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let current = s["file"].as_str().unwrap_or_default();
        let file = self
            .file
            .as_deref()
            .filter(|f| files.contains(f))
            .unwrap_or(current)
            .to_owned();
        if !files.is_empty()
            && let Some(name) = combo(ui, "file", &file, &files)
        {
            out.push(json!({"op":"pass","file":name}));
            self.file = Some(name);
        }
        let id = (display(&s["path"]), active.to_owned(), file.clone());
        let text = s["sources"][&file]
            .as_str()
            .or_else(|| s["source_text"][&file].as_str())
            .or_else(|| s["draft"]["assets"][active]["files"][&file].as_str())
            .or_else(|| s["source_text"].as_str().filter(|_| file == current));
        if text.is_none() && !self.buffers.contains_key(&id) {
            ui.label("No source text available for this file.");
            if ui.button("Reload").clicked() {
                out.push(op("reload"));
            }
            return;
        }
        let mut buffer = self
            .buffers
            .remove(&id)
            .unwrap_or_else(|| text.unwrap_or_default().to_owned());
        e::ScrollArea::both().max_height(420.).show(ui, |ui| {
            ui.add(
                e::TextEdit::multiline(&mut buffer)
                    .id_salt(&id)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(20),
            );
        });
        let mut keep = text != Some(buffer.as_str());
        ui.horizontal_wrapped(|ui| {
            if gold(ui, "Apply source") {
                let mut cmd = json!({"op":"source","text":buffer});
                if !file.is_empty() {
                    cmd["file"] = json!(file);
                }
                // Retain the buffer until the next snapshot acknowledges it.
                out.push(cmd);
            }
            if keep {
                if ui.button("Discard local text").clicked() {
                    keep = false;
                }
            } else if ui.button("Reload from disk").clicked() {
                out.push(op("reload"));
            }
        });
        if keep {
            self.buffers.insert(id, buffer);
        }
    }
}

pub(super) struct Bench {
    samples: VecDeque<f32>,
    frame: Option<u64>,
    frames: u32,
    warmup: u32,
    key: String,
    min: f64,
    max: f64,
    step: f64,
    before: String,
    after: String,
}

impl Default for Bench {
    fn default() -> Self {
        Self {
            samples: VecDeque::new(),
            frame: None,
            frames: 360,
            warmup: 30,
            key: String::new(),
            min: 0.,
            max: 5.,
            step: 1.,
            before: "before.png".into(),
            after: "after.png".into(),
        }
    }
}

fn ms(ns: &Value) -> String {
    ns.as_f64()
        .filter(|t| *t >= 0.)
        .map_or_else(|| "—".into(), |t| format!("{:.3}", t / 1e6))
}

impl Bench {
    pub fn live(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let m = &s["metrics"];
        let mut enabled = s["monitor"] == true;
        ui.horizontal_wrapped(|ui| {
            ui.heading("Performance");
            if ui.checkbox(&mut enabled, "Live").changed() {
                out.push(json!({"op":"monitor","value":enabled}));
            }
        });
        ui.small(display(&m["renderer"]));
        ui.small(format!(
            "{} {}  ·  {} × {}  ·  {} Hz",
            display(&s["heads"]),
            if s["heads"] == 1 { "head" } else { "heads" },
            display(&s["width"]),
            display(&s["height"]),
            display(&s["hz"])
        ));
        if !enabled {
            self.samples.clear();
            return;
        }
        ui.columns(2, |cols| {
            for (col, (label, key, c)) in cols.iter_mut().zip([
                ("GPU async", "gpu_ns", GOLD),
                ("CPU submit", "submit_ns", TEAL),
            ]) {
                col.small(label);
                col.label(
                    e::RichText::new(format!("{} ms", ms(&m[key])))
                        .size(18.)
                        .color(c),
                );
            }
        });
        if self.frame != s["frame"].as_u64() {
            self.frame = s["frame"].as_u64();
            self.samples.push_back(number(&m["gpu_ns"], -1.));
            if self.samples.len() > 96 {
                self.samples.pop_front();
            }
        }
        let (chart, painter) =
            ui.allocate_painter(vec2(ui.available_width(), 46.), e::Sense::hover());
        let peak = self.samples.iter().copied().fold(1., f32::max);
        for (i, n) in (1_u16..).zip(self.samples.iter().rev()) {
            if *n < 0. {
                continue;
            }
            let x = chart.rect.right() - f32::from(i) * chart.rect.width() / 96.;
            painter.vline(
                x,
                (n / peak).mul_add(-chart.rect.height(), chart.rect.bottom())..=chart.rect.bottom(),
                (2., GOLD),
            );
        }
        ui.small(format!(
            "GPU #{}   ·   Draw {} ms   ·   Swap {} ms",
            display(&m["gpu_frame"]),
            ms(&m["cadence_ns"]),
            ms(&m["swap_ns"])
        ));
        if let Some(reason) = m["gpu_reason"].as_str() {
            ui.small(reason);
        }
        if m["load_pct"].is_number() {
            ui.label(format!("GPU load {}%   ·   whole device", m["load_pct"]))
                .on_hover_text(display(&m["load_source"]));
        } else {
            ui.small(format!(
                "GPU load unavailable   {}",
                display(&m["load_reason"])
            ));
        }
    }

    pub fn show(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        Self::layout(ui, s, out);
        self.benchmark(ui, s, out);
    }
    fn layout(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.heading("Preview outputs");
        ui.horizontal_wrapped(|ui| {
            let mut layout = op("layout");
            let mut changed = false;
            for key in ["width", "height", "heads", "hz"] {
                let mut v = s[key].as_u64().unwrap_or(1);
                changed |= ui
                    .add(e::DragValue::new(&mut v).prefix(format!("{key} ")).range(
                        1..=match key {
                            "heads" => 4,
                            "hz" => u64::from(u16::MAX),
                            _ => 8192,
                        },
                    ))
                    .changed();
                layout[key] = json!(v);
            }
            if changed {
                out.push(layout);
            }
        });
    }
    fn benchmark(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.heading("Synchronized offscreen benchmark");
        ui.horizontal_wrapped(|ui| {
            ui.add(
                e::DragValue::new(&mut self.frames)
                    .range(1..=u32::from(u16::MAX))
                    .prefix("Frames "),
            );
            ui.add(
                e::DragValue::new(&mut self.warmup)
                    .range(0..=u32::from(u16::MAX))
                    .prefix("Warmup "),
            );
            if s["busy"] == true {
                if ui.button("Cancel").clicked() {
                    out.push(op("cancel"));
                }
            } else if gold(ui, "Profile") {
                out.push(json!({"op":"profile","frames":self.frames,"warmup":self.warmup}));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                e::TextEdit::singleline(&mut self.key)
                    .desired_width(125.)
                    .hint_text("Control key"),
            );
            for (label, value) in [
                ("Min ", &mut self.min),
                ("Max ", &mut self.max),
                ("Step ", &mut self.step),
            ] {
                ui.add(e::DragValue::new(value).prefix(label).speed(0.01));
            }
            if ui
                .add_enabled(s["busy"] != true, e::Button::new("Sweep"))
                .clicked()
            {
                out.push(json!({
                    "op":"sweep", "key":self.key, "min":self.min, "max":self.max,
                    "step":self.step, "frames":self.frames, "warmup":self.warmup
                }));
            }
        });
        for (i, point) in s["job"]["points"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let (label, stats) = if point["gpu"].is_object() {
                ("GPU", &point["gpu"])
            } else {
                ("Wall", &point["wall"])
            };
            ui.horizontal_wrapped(|ui| {
                ui.monospace(format!(
                    "#{i}  {}   {label} p50 {}   p95 {}   p99 {} ms",
                    display(&point["value"]),
                    ms(&stats["p50_ns"]),
                    ms(&stats["p95_ns"]),
                    ms(&stats["p99_ns"])
                ));
                if let Some(index) = stats["slowest_index"].as_u64()
                    && ui.button(format!("Replay peak {index}")).clicked()
                {
                    out.push(json!({"op":"replay","point":i,"index":index}));
                }
            });
        }
        ui.collapsing("Report", |ui| {
            ui.monospace(format!("{:#}", s["job"]));
        });
        ui.heading("Compare PNGs");
        for (label, path) in [("Before", &mut self.before), ("After", &mut self.after)] {
            ui.horizontal_wrapped(|ui| {
                ui.label(label);
                ui.text_edit_singleline(path);
                for operation in ["capture", "viewport"] {
                    if ui.button(operation).clicked() {
                        out.push(json!({"op":operation,"path":path}));
                    }
                }
            });
        }
        if gold(ui, "Compare") {
            out.push(json!({"op":"compare","before":self.before,"after":self.after}));
        }
        ui.label(display(&s["message"]));
    }
}
