use super::{GOLD, MUTED, PHASES, RichText, Value, combo, e, hexrain, json, rgb, string};

pub(super) fn backdrop(ui: &mut e::Ui, s: &Value, row: usize, out: &mut Vec<Value>) {
    let p = &s["draft"]["phases"][row];
    let phase = PHASES[row];
    let kind = string(&p["type"]);
    ui.label("Backdrop");
    let mut sources = vec!["hexrain", "hanami", "horizon"];
    let mut kinds = vec!["shader", "solid", "gradient", "hold"];
    let assets = s["draft"]["assets"].as_object();
    for media in ["image", "video"] {
        if assets.is_some_and(|a| a.values().any(|v| v["type"] == media)) {
            kinds.push(media);
        }
    }
    if let Some(next) = combo(ui, "type", kind, &kinds).filter(|next| next != kind) {
        let mut cmd = json!({"op":"assign","phase":phase,"type":next});
        match next.as_str() {
            "shader" => cmd["source"] = json!("hexrain"),
            "image" | "video" => {
                if let Some((id, _)) =
                    assets.and_then(|a| a.iter().find(|(_, v)| v["type"] == next))
                {
                    cmd["source"] = json!(id);
                }
            }
            "solid" | "gradient" => {
                if p["a"].is_null() {
                    cmd["a"] = json!("#101620");
                }
                if p["b"].is_null() {
                    cmd["b"] = json!("#655680");
                }
            }
            _ => {}
        }
        out.push(cmd);
        return;
    }
    if matches!(kind, "shader" | "image" | "video") {
        if kind != "shader" {
            sources.clear();
        }
        if let Some(assets) = assets {
            for (id, asset) in assets {
                if asset["type"] == kind && !sources.contains(&id.as_str()) {
                    sources.push(id);
                }
            }
        }
        ui.label("Source");
        if let Some(id) = combo(ui, "source", string(&p["source"]), &sources) {
            out.push(json!({"op":"assign","phase":phase,"source":id}));
        }
    }
    if matches!(kind, "solid" | "gradient") {
        for key in if kind == "solid" {
            &["a"][..]
        } else {
            &["a", "b"][..]
        } {
            ui.horizontal(|ui| {
                let mut channels = rgb(&p[*key]);
                if ui.color_edit_button_srgb(&mut channels).changed() {
                    let [red, green, blue] = channels;
                    let value = format!("#{red:02x}{green:02x}{blue:02x}");
                    out.push(json!({"op":"assign","phase":phase,(*key):value}));
                }
                ui.label(string(&p[*key]));
            });
        }
    }
    ui.label(
        RichText::new("Backdrop changes apply across scenarios.")
            .small()
            .color(MUTED),
    );
}

fn duration(ui: &mut e::Ui, mut ms: u64) -> Option<u64> {
    ui.horizontal(|ui| {
        ui.label("Duration");
        ui.add(e::DragValue::new(&mut ms).range(0..=60000).suffix(" ms"))
            .changed()
            .then_some(ms)
    })
    .inner
}

pub(in super::super) fn transition(ui: &mut e::Ui, s: &Value, row: usize, out: &mut Vec<Value>) {
    let p = &s["draft"]["phases"][row];
    let phase = PHASES[row];
    if !hexrain(p) {
        ui.label("Transition effect");
        let effect = string(&p["effect"]);
        if let Some(next) = combo(
            ui,
            "effect",
            effect,
            &["auto", "cut", "crossfade", "wipe", "dip"],
        ) {
            out.push(json!({"op":"assign","phase":phase,"effect":next}));
        }
        if let Some(ms) = duration(ui, p["ms"].as_u64().unwrap_or(800)) {
            out.push(json!({"op":"assign","phase":phase,"ms":ms}));
        }
        return;
    }
    if row == 1 {
        ui.label("The optional LUKS prompt has no native Hexrain stage turn.");
    }
    let stages = &s["draft"]["controls"]["hexrain"]["phases"];
    let target = &stages[phase]["stage"];
    let authored = target["duration_ms"].as_u64();
    let resume = row == 5 && s["imported_resume"] != true;
    let inherited = resume && authored.is_none() && !stages["desktop"]["stage"].is_null();
    let default = if row == 6 { 1800 } else { 3000 };
    let turn = |ms: Option<u64>| json!({"op":"turn","phase":phase,"ms":ms});
    if row == 5 {
        ui.small("Without an override, imported Unlock cues use their own defaults. New Resume events inherit Desktop. A ramp here applies to both.");
    }
    ui.label("Timing");
    ui.horizontal_wrapped(|ui| {
        let reset = if row == 1 {
            "Remove override"
        } else if resume {
            "Inherit Desktop"
        } else {
            "Native turn"
        };
        if ui.selectable_label(authored.is_none(), reset).clicked() && authored.is_some() {
            out.push(turn(None));
        }
        if ui
            .selectable_label(
                authored.is_some(),
                if authored.is_some() {
                    "Stage ramp"
                } else {
                    "Linear ramp"
                },
            )
            .clicked()
            && authored.is_none()
        {
            out.push(turn(Some(default)));
        }
    });
    if let Some(ms) = authored {
        let easing = target["easing"].as_str().unwrap_or("linear");
        let delay = target["delay_ms"].as_u64().unwrap_or_default();
        let update = |ms, easing: &str| json!({"op":"turn","phase":phase,"ms":ms,"easing":easing,"delay_ms":delay});
        if let Some(next) = duration(ui, ms) {
            out.push(update(next, easing));
        }
        ui.label("Easing");
        if let Some(next) = combo(ui, "easing", easing, &["linear", "smoothstep"]) {
            out.push(update(ms, &next));
        }
        if delay > 0 {
            ui.small(format!("Starts after {delay} ms"));
        }
        if row == 6 {
            ui.label(RichText::new("A stage ramp replaces the native close to black.").color(GOLD));
        }
    } else if row == 1 {
        ui.small("A prompt ramp is preview-only and prevents native export.");
    } else if inherited {
        ui.label("Resume follows the Sign in ramp until you set its own duration.");
    } else if row == 6 {
        ui.label("1800 ms · Native close to black");
    } else {
        ui.label("Native timing depends on the current stage. A new ramp starts at 3000 ms.");
    }
}
