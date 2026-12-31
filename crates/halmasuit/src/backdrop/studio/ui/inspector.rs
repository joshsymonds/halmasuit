use super::{
    CUES, GOLD, PHASES, SURFACE, TEAL, Ui, Value, combo, display, e, gold, index, json, op, string,
};

impl Ui {
    pub(super) fn inspector(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        e::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                e::Frame::new()
                    .fill(SURFACE)
                    .inner_margin(12)
                    .corner_radius(9)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.bench.live(ui, s, out);
                        if ui.link("Profiles, sweeps & comparisons →").clicked() {
                            self.drawer = Some("Measure");
                        }
                    });
                e::Frame::new()
                    .fill(SURFACE)
                    .inner_margin(12)
                    .corner_radius(9)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.backdrop(ui, s, out);
                        if s["manifest"]["controls"].is_object() {
                            ui.separator();
                            self.parameters(ui, s, out);
                        }
                    });
            });
    }

    fn backdrop(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let n = index(s);
        let p = &s["draft"]["phases"][n];
        let assign = |key: &str, value: Value| json!({"op":"assign","phase":PHASES[n],(key):value});
        ui.horizontal(|ui| {
            ui.heading("Backdrop");
            if let Some(cue) = combo(ui, "phase", CUES[n], &CUES) {
                out.push(json!({"op":"cue","phase":cue.to_lowercase()}));
            }
        });
        let kind = string(&p["type"]);
        ui.horizontal_wrapped(|ui| {
            if let Some(next) = combo(
                ui,
                "type",
                kind,
                &["shader", "image", "video", "solid", "gradient", "hold"],
            ) {
                if matches!(next.as_str(), "image" | "video" | "shader") {
                    let sources = sources(s, &next);
                    if let Some(id) = sources.first() {
                        out.push(json!({"op":"assign","phase":PHASES[n],"type":next,"source":id}));
                    } else {
                        self.files.kind = next;
                        self.drawer = Some("Open asset");
                    }
                } else {
                    out.push(assign("type", json!(next)));
                }
            }
            if matches!(kind, "solid" | "gradient") {
                for key in ["a", "b"] {
                    if key == "b" && kind == "solid" {
                        break;
                    }
                    if let Some(c) = color(ui, &p[key]) {
                        out.push(assign(key, c));
                    }
                }
            } else if kind != "hold" {
                if let Some(id) = combo(ui, "source", string(&p["source"]), &sources(s, kind)) {
                    out.push(assign("source", json!(id)));
                }
                if ui.button("+").on_hover_text("Import or relink").clicked() {
                    self.files.kind = kind.into();
                    self.drawer = Some("Open asset");
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if let Some(fx) = combo(
                ui,
                "effect",
                string(&p["effect"]),
                &["auto", "cut", "crossfade", "wipe", "dip"],
            ) {
                out.push(assign("effect", json!(fx)));
            }
            let mut ms = p["ms"].as_u64().unwrap_or(800);
            if ui
                .add(e::DragValue::new(&mut ms).range(0..=60000).suffix(" ms"))
                .changed()
            {
                out.push(assign("ms", json!(ms)));
            }
        });
        if kind == "video" {
            video(ui, s, out);
        }
        if s["active"] == "hexrain" {
            let mut turns = s["draft"]["nativeTurns"].as_bool().unwrap_or(true);
            if ui.checkbox(&mut turns, "Native turns").changed() {
                out.push(json!({"op":"nativeTurns","value":turns}));
            }
        }
        ui.horizontal(|ui| {
            if gold(ui, "Preview") {
                out.push(op("audition"));
            }
            if ui.button("Apply to all").clicked() {
                let mut cmd = json!({"op":"assign","phase":"all"});
                for key in ["type", "source", "effect", "ms", "a", "b"] {
                    if !p[key].is_null() {
                        cmd[key] = p[key].clone();
                    }
                }
                out.push(cmd);
            }
        });
        ui.small("Desktop and Unlock share a runtime event.");
        if let Some(errors) = s["export_errors"].as_array() {
            for err in errors {
                ui.colored_label(GOLD, display(err));
            }
        }
    }

    fn parameters(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.heading("Shader parameters");
        ui.add(e::TextEdit::singleline(&mut self.query).hint_text("Search names, groups or keys"));
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.scope, None, "Base");
            for (i, name) in CUES.iter().enumerate() {
                ui.selectable_value(&mut self.scope, Some(i), *name);
            }
        });
        let phase = self.scope.map(|i| PHASES[i]);
        let query = self.query.to_lowercase();
        let Some(controls) = s["manifest"]["controls"].as_object() else {
            return;
        };
        let mut entries: Vec<_> = controls.iter().collect();
        entries.sort_by_key(|(_, v)| string(&v["group"]));
        let mut group = "";
        for (key, spec) in entries {
            let heading = string(&spec["group"]);
            if !format!("{heading} {} {key}", string(&spec["label"]))
                .to_lowercase()
                .contains(&query)
            {
                continue;
            }
            if group != heading {
                ui.separator();
                ui.colored_label(TEAL, heading);
                group = heading;
            }
            ui.push_id((key, phase), |ui| parameter(ui, s, key, spec, phase, out));
        }
    }
}

fn video(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let asset = &s["draft"]["assets"][string(&s["active"])];
    let mut repeat = super::super::project::clip_loop(asset).unwrap_or(true);
    ui.horizontal_wrapped(|ui| {
        if ui.checkbox(&mut repeat, "Loop clip").changed() {
            out.push(json!({"op":"video","loop":repeat}));
        }
        ui.label("Export fallback");
        let mut ids = sources(s, "image");
        ids.insert(0, "None");
        if let Some(id) = combo(
            ui,
            "fallback",
            asset["fallback"].as_str().unwrap_or("None"),
            &ids,
        ) {
            out.push(json!({"op":"video","fallback":(id!="None").then_some(id)}));
        }
    });
}

fn sources<'a>(s: &'a Value, kind: &str) -> Vec<&'a str> {
    let mut ids = vec![];
    if kind == "shader" {
        ids.extend(["hexrain", "hanami", "horizon"]);
    }
    if let Some(assets) = s["draft"]["assets"].as_object() {
        ids.extend(
            assets
                .iter()
                .filter(|(_, a)| a["type"] == kind)
                .map(|(k, _)| k.as_str()),
        );
    }
    ids
}

fn color(ui: &mut e::Ui, v: &Value) -> Option<Value> {
    let rgb = u32::from_str_radix(string(v).trim_start_matches('#'), 16).unwrap_or_default();
    let [_, r, g, b] = rgb.to_be_bytes();
    let mut channels = [r, g, b];
    ui.color_edit_button_srgb(&mut channels).changed().then(|| {
        json!(format!(
            "#{:02x}{:02x}{:02x}",
            channels[0], channels[1], channels[2]
        ))
    })
}

fn parameter(
    ui: &mut e::Ui,
    s: &Value,
    key: &str,
    spec: &Value,
    phase: Option<&str>,
    out: &mut Vec<Value>,
) {
    let edits = &s["draft"]["controls"][string(&s["active"])];
    let base = &edits["base"][key];
    let target = &edits["phases"][phase.unwrap_or_default()][key];
    let preset = &spec["phaseDefaults"][phase.unwrap_or_default()];
    let value = [&target["value"], preset, base, &spec["default"]]
        .into_iter()
        .find(|v| !v.is_null())
        .unwrap_or(&Value::Null);
    let mut event = json!({"op":"set","key":key,"value":value});
    if let Some(p) = phase {
        event["phase"] = json!(p);
    }
    ui.label(string(&spec["label"]))
        .on_hover_text(format!("{key} · {}", string(&spec["description"])));
    if phase.is_some() && spec["animatable"] != true {
        ui.small("Base only");
        return;
    }
    if phase.is_none() && spec["phaseDefaults"].is_object() {
        ui.small("Choose a phase");
        return;
    }
    let overridden = if phase.is_some() {
        !target.is_null()
    } else {
        !base.is_null()
    };
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        if let Some(new) = edit_value(ui, spec, value) {
            event["value"] = new;
            changed = true;
        }
        if overridden {
            if ui.button("Reset").clicked() {
                let mut reset = json!({"op":"reset","key":key});
                if let Some(p) = phase {
                    reset["phase"] = json!(p);
                }
                out.push(reset);
            }
        } else if ui
            .button(if base.is_null() || !preset.is_null() {
                "Preset +"
            } else {
                "Inherited +"
            })
            .clicked()
        {
            changed = true;
        }
    });
    let default = if preset.is_null() {
        &spec["default"]
    } else {
        preset
    };
    ui.small(format!(
        "{}  ·  default {}  ·  {} {}",
        string(&spec["type"]),
        display(default),
        display(value),
        spec["unit"].as_str().unwrap_or_default()
    ));
    if phase.is_some() {
        let timing = if overridden {
            target
        } else {
            &s["manifest"]["transition"]["default"]
        };
        ui.horizontal_wrapped(|ui| {
            for (name, label) in [("duration_ms", "Ramp "), ("delay_ms", "Delay ")] {
                let mut t = timing[name].as_u64().unwrap_or_default();
                if ui
                    .add(
                        e::DragValue::new(&mut t)
                            .prefix(label)
                            .suffix(" ms")
                            .range(0..=60000),
                    )
                    .changed()
                {
                    event[name] = json!(t);
                    changed = true;
                }
            }
            if let Some(ease) = combo(
                ui,
                "ease",
                string(&timing["easing"]),
                &["linear", "smoothstep"],
            ) {
                event["easing"] = json!(ease);
                changed = true;
            }
        });
    }
    if changed {
        out.push(event);
    }
}

fn edit_value(ui: &mut e::Ui, spec: &Value, value: &Value) -> Option<Value> {
    if spec["type"] == "color" {
        let result = color(ui, value);
        ui.monospace(display(value));
        return result;
    }
    if spec["type"] == "integer" {
        let mut n = value.as_i64()?;
        let range = spec["min"].as_i64()?..=spec["max"].as_i64()?;
        return ui
            .add(
                e::Slider::new(&mut n, range)
                    .clamping(e::SliderClamping::Edits)
                    .step_by(spec["step"].as_f64().unwrap_or(1.)),
            )
            .changed()
            .then(|| json!(n));
    }
    let mut n = value.as_f64()?;
    let range = spec["min"].as_f64()?..=spec["max"].as_f64()?;
    let scale = if spec["unit"] == "rad" {
        180. / std::f64::consts::PI
    } else {
        1.
    };
    let mut shown = n * scale;
    let suffix = if spec["unit"] == "rad" {
        "°"
    } else {
        spec["unit"].as_str().unwrap_or_default()
    };
    let bounds = *range.start() * scale..=*range.end() * scale;
    let step = spec["step"].as_f64().unwrap_or(0.01) * scale;
    if ui
        .add(
            e::Slider::new(&mut shown, bounds.clone())
                .show_value(false)
                .clamping(e::SliderClamping::Edits)
                .step_by(step),
        )
        .changed()
        || ui
            .add(
                e::DragValue::new(&mut shown)
                    .range(bounds)
                    .speed(step)
                    .suffix(suffix)
                    .max_decimals(12),
            )
            .changed()
    {
        n = shown / scale;
        return Some(json!(n.clamp(*range.start(), *range.end())));
    }
    None
}
