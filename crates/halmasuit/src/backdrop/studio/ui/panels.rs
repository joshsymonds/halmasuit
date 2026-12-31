use super::inspector::{LINE, MUTED, heading};
use super::{
    Color, GOLD, RichText, TEAL, Value, combo, display, e, gold, json, number, op, string, vec2,
};
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
pub(super) struct Files {
    pub kind: String,
    pub import_phase: Option<&'static str>,
    asset: String,
    path: String,
    export: String,
    confirm: bool,
    buffers: BTreeMap<SourceId, Buffer>,
}

// Opening a document resets Files. Saving under another name must preserve it.
type SourceId = (String, String);

fn builtin(id: &str) -> bool {
    matches!(id, "hexrain" | "hanami" | "horizon")
}

fn source_id(s: &Value) -> Option<SourceId> {
    let active = s.get("asset_id").unwrap_or_else(|| &s["active"]).as_str()?;
    if !builtin(active) && s["draft"]["assets"][active]["type"] != "shader" {
        return None;
    }
    let file = if active == "hexrain" {
        s["file"].as_str()?
    } else {
        "main"
    };
    Some((active.to_owned(), file.to_owned()))
}

struct Buffer {
    base: String,
    path: Value,
    text: String,
}

impl Buffer {
    fn source_path(s: &Value) -> &Value {
        &s["draft"]["assets"][string(&s["active"])]["path"]
    }

    fn new(s: &Value, text: &str) -> Self {
        Self {
            base: text.to_owned(),
            path: Self::source_path(s).clone(),
            text: text.to_owned(),
        }
    }

    fn conflict(&self, s: &Value, text: &str) -> bool {
        self.base != text || &self.path != Self::source_path(s)
    }

    fn command(&self, s: &Value) -> Value {
        let mut cmd = json!({"op":"source","revision":s["revision"],"text":self.text});
        if let Some(file) = s["file"].as_str().filter(|f| !f.is_empty()) {
            cmd["file"] = json!(file);
        }
        cmd
    }
}

impl Files {
    pub(super) fn applied(&mut self, status: &Value) {
        if let Some(id) = source_id(status) {
            self.buffers.remove(&id);
        }
    }

    pub fn pending(&self) -> bool {
        !self.buffers.is_empty()
    }
    pub fn config(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        self.import(ui, s, out);
        self.project(ui, s, out);
    }
    fn import(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.heading("Import trusted media or GLSL");
        if let Some(phase) = self.import_phase {
            ui.label(format!("Assign to {phase}"));
        }
        ui.horizontal_wrapped(|ui| {
            if self.kind.is_empty() {
                self.kind = "shader".into();
            }
            if let Some(kind) = combo(ui, "import", &self.kind, &["shader", "image", "video"]) {
                self.kind = kind;
            }
            ui.add(e::TextEdit::singleline(&mut self.asset).hint_text("Local asset path"));
            if gold(ui, "Import") {
                out.push(json!({
                    "op":"import","path":self.asset,"type":self.kind,
                    "phase":self.import_phase.unwrap_or_else(||string(&s["phase"])),"revision":s["revision"]
                }));
            }
        });
        let active = string(s.get("asset_id").unwrap_or_else(|| &s["active"]));
        if let Some(assets) = s["draft"]["assets"].as_object() {
            for (id, asset) in assets.iter().filter(|(id, _)| !builtin(id)) {
                ui.push_id(id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{id} · {} · {}", display(&asset["name"]), asset["path"].as_str().unwrap_or("No path")));
                        let label = if id == active { "Relink active" } else { "Relink" };
                        if ui.button(label).clicked() {
                            out.push(json!({"op":"relink","id":id,"path":self.asset,"revision":s["revision"]}));
                        }
                    });
                });
            }
        }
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
        if let Some(assets) = s["rendered_assets"].as_object() {
            for (id, asset) in assets {
                if let Some(path) = asset["path"].as_str() {
                    ui.label(format!("{id} · {path}"));
                }
            }
        }
        if !s["diagnostic"].is_null() {
            ui.colored_label(GOLD, display(&s["diagnostic"]));
        }
        let current = source_id(s).filter(|_| s["source_text"].is_string());
        self.other_buffers(ui, s, current.as_ref());
        let Some(id) = current else {
            ui.label("No shader source selected.");
            return;
        };
        if active == "hexrain" {
            let files: Vec<_> = s["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if let Some(name) = combo(ui, "file", &id.1, &files) {
                out.push(json!({"op":"pass","file":name,"revision":s["revision"]}));
            }
        }
        let text = string(&s["source_text"]);
        let pending = self.buffers.remove(&id);
        let mut keep = pending.is_some();
        let mut buffer = pending.unwrap_or_else(|| Buffer::new(s, text));
        e::ScrollArea::both().max_height(420.).show(ui, |ui| {
            ui.add(
                e::TextEdit::multiline(&mut buffer.text)
                    .id_salt(&id)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(20),
            );
        });
        // Even if a disk reload temporarily matches the editor, the next
        // reload can replace it. Only acknowledge our own successful Apply.
        keep |= buffer.text != text;
        let conflict = keep && buffer.conflict(s, text);
        if conflict {
            ui.colored_label(
                GOLD,
                "Source changed since editing began. Compare before overwriting.",
            );
            ui.collapsing("Current draft source", |ui| {
                ui.monospace(text);
            });
        }
        ui.horizontal_wrapped(|ui| {
            let label = if conflict {
                "Overwrite changed source"
            } else {
                "Apply source"
            };
            if gold(ui, label) {
                out.push(buffer.command(s));
            }
            if keep {
                if ui.button("Discard local text").clicked() {
                    keep = false;
                }
            } else if ui.button("Reload from disk").clicked() {
                out.push(json!({"op":"reload","revision":s["revision"]}));
            }
        });
        if keep {
            self.buffers.insert(id, buffer);
        }
    }

    fn other_buffers(&mut self, ui: &mut e::Ui, s: &Value, current: Option<&SourceId>) {
        let destination = current.filter(|id| !self.buffers.contains_key(*id));
        let mut recovered = None;
        self.buffers.retain(|id, buffer| {
            if Some(id) == current {
                return true;
            }
            let missing = !builtin(&id.0) && s["draft"]["assets"][&id.0]["type"] != "shader";
            let mut keep = true;
            ui.push_id(id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Pending {} / {}", id.0, id.1));
                    if missing {
                        ui.colored_label(GOLD, "Asset removed");
                        if destination.is_some()
                            && recovered.is_none()
                            && ui.button("Move text to active shader").clicked()
                        {
                            recovered = Some(std::mem::take(&mut buffer.text));
                            keep = false;
                        }
                    }
                    if ui.button("Copy text").clicked() {
                        ui.ctx().copy_text(buffer.text.clone());
                    }
                    if ui.button("Discard local text").clicked() {
                        keep = false;
                    }
                });
            });
            keep
        });
        if let (Some(id), Some(text)) = (destination, recovered) {
            let mut buffer = Buffer::new(s, string(&s["source_text"]));
            buffer.text = text;
            self.buffers.insert(id.clone(), buffer);
        }
    }
}

pub(super) struct Bench {
    samples: VecDeque<Sample>,
    submissions: VecDeque<Sample>,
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
            submissions: VecDeque::new(),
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

pub(super) fn ms(ns: &Value) -> String {
    ns.as_f64()
        .filter(|t| *t >= 0.)
        .map_or_else(|| "—".into(), |t| format!("{:.3}", t / 1e6))
}

struct Sample {
    frame: u64,
    revision: u64,
    success: bool,
    ns: f32,
    layout: String,
}

impl Sample {
    fn read(m: &Value, gpu: bool) -> Option<Self> {
        let [frame, revision, success, time] = if gpu {
            ["gpu_frame", "gpu_revision", "gpu_success", "gpu_ns"]
        } else {
            ["frame", "revision", "success", "submit_ns"]
        };
        let ns = number(&m[time], -1.);
        if !ns.is_finite() || ns < 0. {
            return None;
        }
        let layout = &m[if gpu { "gpu_layout" } else { "layout" }];
        Some(Self {
            frame: m[frame].as_u64()?,
            revision: m[revision].as_u64()?,
            success: m[success].as_bool()?,
            ns,
            layout: format!(
                "{} × {}×{} · {} Hz",
                layout["heads"], layout["width"], layout["height"], layout["hz"]
            ),
        })
    }

    fn attribution(&self) -> String {
        let result = if self.success { "OK" } else { "failed" };
        format!(
            "#{} · r{} · {result}\n{}",
            self.frame, self.revision, self.layout
        )
    }

    fn duration(&self) -> String {
        format!("{:.3} ms", self.ns / 1e6)
    }
}

fn metric(ui: &mut e::Ui, label: &str, sample: Option<&Sample>, color: Color) {
    ui.spacing_mut().item_spacing.y = 1.;
    ui.spacing_mut().interact_size.y = 15.;
    ui.horizontal(|ui| {
        let (_, dot) = ui.allocate_space(vec2(7., 7.));
        ui.painter().circle_filled(dot.center(), 3.5, color);
        ui.label(
            RichText::new(label)
                .size(12.5)
                .color(Color::from_rgb(190, 198, 210)),
        );
    });
    let value = sample.map_or_else(|| "—".into(), |s| format!("{:.3}", s.ns / 1e6));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        ui.label(RichText::new(value).size(26.));
        if sample.is_some() {
            ui.label(RichText::new("ms").size(12.).color(MUTED));
        }
    });
    let status = sample.map_or_else(|| "No sample".into(), Sample::attribution);
    let tint = if sample.is_some_and(|s| !s.success) {
        Color::LIGHT_RED
    } else {
        MUTED
    };
    for line in status.lines() {
        ui.add(e::Label::new(RichText::new(line).small().color(tint)).truncate())
            .on_hover_text(&status);
    }
}

const HISTORY: u16 = 96;

fn record(samples: &mut VecDeque<Sample>, current: Option<Sample>) {
    if let Some(sample) = current
        && samples.back().is_none_or(|last| sample.frame > last.frame)
    {
        samples.push_back(sample);
        if samples.len() > usize::from(HISTORY) {
            samples.pop_front();
        }
    }
}

fn chart(ui: &mut e::Ui, samples: &VecDeque<Sample>, label: &str, color: Color) {
    let (response, painter) =
        ui.allocate_painter(vec2(ui.available_width(), 44.), e::Sense::hover());
    let rect = response.rect;
    for y in [rect.top(), rect.center().y, rect.bottom()] {
        painter.hline(rect.x_range(), y, (1., LINE));
    }
    let peak = samples.iter().map(|s| s.ns).fold(1., f32::max);
    let width = rect.width() / f32::from(HISTORY);
    let mut area = e::Mesh::default();
    let mut line = Vec::with_capacity(samples.len());
    for (i, sample) in (0_u16..).zip(samples.iter().rev()) {
        let x = (f32::from(i) + 0.5).mul_add(-width, rect.right());
        let y = (sample.ns / peak).mul_add(6. - rect.height(), rect.bottom() - 2.);
        let pos = e::pos2(x, y);
        line.push(pos);
        area.colored_vertex(pos, color.linear_multiply(0.20));
        area.colored_vertex(e::pos2(x, rect.bottom()), Color::TRANSPARENT);
        let idx = u32::from(i) * 2;
        if i > 0 {
            area.add_triangle(idx - 2, idx - 1, idx);
            area.add_triangle(idx, idx - 1, idx + 1);
        }
        let hover = response
            .hover_pos()
            .is_some_and(|p| (p.x - x).abs() <= width * 0.5);
        if hover {
            painter.vline(x, rect.y_range(), (1., MUTED));
            response.clone().on_hover_text(format!(
                "{label} {} · {}",
                sample.attribution(),
                sample.duration()
            ));
        }
        if hover || i == 0 || !sample.success {
            painter.circle_filled(
                pos,
                2.5,
                if sample.success {
                    color
                } else {
                    Color::LIGHT_RED
                },
            );
        }
    }
    if line.len() > 1 {
        painter.add(area);
        painter.add(e::Shape::line(line, (1.4, color)));
    }
}

fn load(ui: &mut e::Ui, m: &Value) {
    let pct = m["load_pct"]
        .as_u64()
        .and_then(|v| u8::try_from(v).ok())
        .filter(|&v| v <= 100);
    if let Some(value) = pct {
        let (_, track) = ui.allocate_space(vec2(ui.available_width(), 4.));
        ui.painter()
            .rect_filled(track, 2., Color::from_rgb(50, 62, 76));
        let mut fill = track;
        fill.set_width(track.width() * f32::from(value) / 100.);
        ui.painter().rect_filled(fill, 2., TEAL);
    }
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 16.;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("GPU load · whole device")
                    .small()
                    .color(MUTED),
            );
            ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                ui.small(pct.map_or_else(|| "Unavailable".into(), |v| format!("{v}%")));
            });
        })
        .response
        .on_hover_text(display(if pct.is_some() {
            &m["load_source"]
        } else {
            &m["load_reason"]
        }));
    });
}

fn renderer_label(metrics: &Value, device: &Value) -> String {
    let mut label = display(&metrics["renderer"]);
    if let Some(live) = metrics["render_node"].as_str() {
        label = format!("{live} · {label}");
        if let Some(offline) = device["render_node"].as_str()
            && live != offline
        {
            return format!("Different GPU · live {label} · job {offline}");
        }
    }
    label
}

impl Bench {
    pub fn live(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let m = &s["metrics"];
        let mut enabled = s["monitor"] == true;
        heading(ui, "Performance", |ui| {
            if ui.checkbox(&mut enabled, "Live").changed() {
                out.push(json!({"op":"monitor","value":enabled}));
            }
        });
        let renderer = renderer_label(m, &s["job"]["device"]);
        ui.add(e::Label::new(RichText::new(&renderer).small().color(MUTED)).truncate())
            .on_hover_text(renderer);
        ui.label(
            RichText::new(format!(
                "Requested {} {}  ·  {} × {}  ·  {} Hz",
                display(&s["heads"]),
                if s["heads"] == 1 { "head" } else { "heads" },
                display(&s["width"]),
                display(&s["height"]),
                display(&s["hz"])
            ))
            .small()
            .color(MUTED),
        );
        if !enabled {
            self.samples.clear();
            self.submissions.clear();
            return;
        }
        let gpu = Sample::read(m, true);
        let cpu = Sample::read(m, false);
        ui.add_space(9.);
        ui.columns_const(|[left, right]| {
            metric(left, "GPU async", gpu.as_ref(), GOLD);
            metric(right, "CPU submit", cpu.as_ref(), TEAL);
        });
        let has_gpu = gpu.is_some();
        record(&mut self.samples, gpu);
        record(&mut self.submissions, cpu);
        ui.add_space(5.);
        if has_gpu {
            chart(ui, &self.samples, "GPU async", GOLD);
        } else {
            chart(ui, &self.submissions, "CPU submit", TEAL);
            if let Some(reason) = m["gpu_reason"].as_str() {
                ui.label(
                    RichText::new(format!("GPU · {reason}"))
                        .small()
                        .color(MUTED),
                );
            }
        }
        ui.add_space(3.);
        load(ui, m);
        ui.separator();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_as_and_pass_changes_preserve_pending_text() {
        let mut s = json!({"active":"hanami","file":"main","source_text":"old","revision":1});
        let id = source_id(&s).unwrap();
        let mut buf = Buffer::new(&s, "old");
        buf.text = "local".into();
        s["path"] = json!("saved.json");
        s["file"] = json!("chrome_hexrain_light.frag");
        assert_eq!(source_id(&s), Some(id));
        assert!(!buf.conflict(&s, "old"));
        s["active"] = json!("hexrain");
        let light = source_id(&s);
        s["file"] = json!("chrome_hexrain.frag");
        assert_ne!(light, source_id(&s));
        s["active"] = json!("hanami");
        s["file"] = json!("main");
        s["revision"] = json!(4);
        assert!(buf.conflict(&s, "remote"));
        assert_eq!(
            buf.command(&s),
            json!({"op":"source","revision":4,"file":"main","text":"local"})
        );
    }

    fn click(output: &e::FullOutput, label: &str) -> Vec<e::Event> {
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                e::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        let button = |pressed| e::Event::PointerButton {
            pos,
            button: e::PointerButton::Primary,
            pressed,
            modifiers: e::Modifiers::NONE,
        };
        vec![e::Event::PointerMoved(pos), button(true), button(false)]
    }

    #[test]
    fn concurrent_source_change_requires_explicit_overwrite_and_acknowledgement()
    -> std::io::Result<()> {
        use super::super::super::document::Document;
        let temp = tempfile::tempdir()?;
        let mut doc = Document::open(None)?;
        doc.edit(3, &json!({"op":"assign","source":"hanami"}))?;
        doc.edit(3, &json!({"op":"source","text":"old"}))?;
        let status = |doc: &Document, revision: u64| {
            let mut status = doc.inspect(3);
            status["revision"] = json!(revision);
            status
        };
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let mut files = Files::default();
        let s = status(&doc, 2);
        let mut buf = Buffer::new(&s, "old");
        buf.text = "local".into();
        files.buffers.insert(source_id(&s).unwrap(), buf);
        let path = temp.path().join("another.json");
        doc.save(path.to_str())?;
        let saved = status(&doc, 2);
        assert!(files.buffers.contains_key(&source_id(&saved).unwrap()));
        assert_eq!(
            Document::open(Some(&path))?.inspect(3)["source_text"],
            "old"
        );
        doc.edit(3, &json!({"op":"source","text":"remote"}))?;
        let s = status(&doc, 3);
        let draw = |files: &mut Files, status: &Value, events| {
            let mut commands = vec![];
            let output = ctx.run_ui(
                e::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    files.source(ui, status, &mut commands);
                },
            );
            (output, commands)
        };
        draw(&mut files, &s, vec![]);
        let (output, commands) = draw(&mut files, &s, vec![]);
        assert_eq!(commands, Vec::<Value>::new());
        assert!(!output.shapes.iter().any(
            |shape| matches!(&shape.shape,e::Shape::Text(t) if t.galley.text()=="Apply source")
        ));
        let (_, apply) = draw(&mut files, &s, click(&output, "Overwrite changed source"));
        assert_eq!(
            apply,
            [json!({"op":"source","revision":3,"file":"main","text":"local"})]
        );
        assert!(files.pending());
        doc.edit(3, &apply[0])?;
        files.applied(&s);
        draw(&mut files, &status(&doc, 4), vec![]);
        assert!(!files.pending());
        assert!(doc.dirty());
        doc.save(None)?;
        assert_eq!(
            Document::open(Some(&path))?.inspect(3)["source_text"],
            "local"
        );
        Ok(())
    }

    #[test]
    fn matching_disk_reload_does_not_acknowledge_pending_source() {
        let mut s = json!({"active":"hanami","file":"main","source_text":"old"});
        let id = source_id(&s).unwrap();
        let mut buffer = Buffer::new(&s, "old");
        buffer.text = "local".into();
        let mut files = Files::default();
        files.buffers.insert(id.clone(), buffer);
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        for text in ["remote", "local", "new remote"] {
            s["source_text"] = json!(text);
            let _ = ctx.run_ui(e::RawInput::default(), |ui| {
                files.source(ui, &s, &mut vec![]);
            });
            assert_eq!(files.buffers[&id].text, "local");
        }
    }

    #[test]
    fn identical_renderer_models_can_still_be_different_devices() {
        let device = |node| json!({"renderer":"model","render_node":node});
        let live = device("/dev/dri/renderD128");
        let job = device("/dev/dri/renderD129");
        let label = renderer_label(&live, &job);
        assert!(label.contains("renderD128") && label.contains("renderD129"));
        assert_eq!(
            renderer_label(&live, &live),
            renderer_label(&live, &Value::Null)
        );
    }

    #[test]
    fn equal_text_at_relinked_path_preserves_pending_edit_through_undo() -> std::io::Result<()> {
        use super::super::super::document::Document;
        let dir = tempfile::tempdir()?;
        let original = dir.path().join("A.glsl");
        let replacement = dir.path().join("B.glsl");
        std::fs::write(&original, "X")?;
        std::fs::write(&replacement, "Y")?;
        let mut doc = Document::open(Some(&original))?;
        let initial = doc.inspect(1);
        let id = source_id(&initial).unwrap();
        let mut buffer = Buffer::new(&initial, "X");
        buffer.text = "Y".into();
        let mut files = Files::default();
        files.buffers.insert(id.clone(), buffer);
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let draw = |files: &mut Files, status: &Value| {
            let mut commands = vec![];
            let _ = ctx.run_ui(e::RawInput::default(), |ui| {
                files.source(ui, status, &mut commands);
            });
            assert_eq!(commands, Vec::<Value>::new());
        };
        doc.edit(1, &json!({"op":"relink","path":replacement}))?;
        let linked = doc.inspect(1);
        assert_eq!(linked["source_text"], "Y");
        draw(&mut files, &linked);
        assert!(files.pending());
        assert!(files.buffers[&id].conflict(&linked, "Y"));
        doc.edit(1, &json!({"op":"undo"}))?;
        let restored = doc.inspect(1);
        assert_eq!(restored["source_text"], "X");
        draw(&mut files, &restored);
        assert!(files.pending());
        assert_eq!(files.buffers[&id].text, "Y");
        assert!(!files.buffers[&id].conflict(&restored, "X"));
        Ok(())
    }

    #[test]
    fn pathless_asset_can_be_relinked_and_missing_buffer_discarded() {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let mut files = Files {
            asset: "replacement.glsl".into(),
            ..Files::default()
        };
        let s = json!({"active":"file-2","revision":8,"draft":{"assets":{
            "file-2":{"type":"shader","name":"local"}, "hanami":{"type":"shader"}
        }}});
        let mut buf = Buffer::new(&s, "old");
        buf.text = "pending".into();
        files.buffers.insert(("file-1".into(), "main".into()), buf);
        let mut draw = |events| {
            let mut commands = vec![];
            let output = ctx.run_ui(
                e::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    files.import(ui, &s, &mut commands);
                    files.source(ui, &s, &mut commands);
                },
            );
            (output, commands)
        };
        draw(vec![]);
        let (output, _) = draw(vec![]);
        assert_eq!(
            draw(click(&output, "Relink active")).1,
            [json!({"op":"relink","id":"file-2","revision":8,"path":"replacement.glsl"})]
        );
        assert_eq!(
            draw(click(&output, "Discard local text")).1,
            Vec::<Value>::new()
        );
        assert!(!files.pending());
    }

    #[test]
    fn failed_cpu_attempt_is_distinct_from_delayed_gpu_result() {
        let m = json!({"frame":42,"revision":12,"submit_ns":500,"success":false,
            "layout":{"width":320,"height":320,"heads":2,"hz":60},
            "gpu_layout":{"width":320,"height":180,"heads":1,"hz":120},
            "gpu_frame":40,"gpu_revision":11,"gpu_success":true,"gpu_ns":900});
        assert_eq!(
            Sample::read(&m, false).unwrap().attribution(),
            "#42 · r12 · failed\n2 × 320×320 · 60 Hz"
        );
        assert_eq!(
            Sample::read(&m, true).unwrap().attribution(),
            "#40 · r11 · OK\n1 × 320×180 · 120 Hz"
        );
        assert!(Sample::read(&json!({"gpu_frame":40}), true).is_none());
    }

    #[test]
    fn repeated_gpu_result_counts_once_even_across_rendered_frames() {
        let mut bench = Bench::default();
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        for frame in [8, 9, 10] {
            let s = json!({"monitor":true,"frame":frame,"metrics":{
                "frame":frame,"revision":4,"success":true,
                "gpu_frame":7,"gpu_ns":200,"gpu_revision":3,"gpu_success":false
            }});
            let _ = ctx.run_ui(e::RawInput::default(), |ui| {
                bench.live(ui, &s, &mut vec![]);
            });
        }
        assert_eq!(bench.samples.len(), 1);
    }
}
