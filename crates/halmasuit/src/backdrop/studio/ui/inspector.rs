use super::{
    CUES, Color, GOLD, INK, PHASES, RichText, SURFACE, TEAL, Ui, Value, combo, display, e, index,
    json, op, string,
};

pub(super) const MUTED: Color = Color::from_rgb(160, 172, 191);
pub(super) const LINE: Color = Color::from_rgb(42, 50, 64);
const LABEL: Color = Color::from_rgb(181, 191, 206);

fn card(ui: &mut e::Ui, contents: impl FnOnce(&mut e::Ui)) {
    e::Frame::new()
        .fill(SURFACE)
        .stroke((1., LINE))
        .inner_margin(e::Margin::symmetric(19, 17))
        .corner_radius(14)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            contents(ui);
        });
}

pub(super) fn heading(ui: &mut e::Ui, title: &str, control: impl FnOnce(&mut e::Ui)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong().size(16.).color(INK));
        ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
            ui.spacing_mut().interact_size.y = 30.;
            control(ui);
        });
    });
}

fn field(ui: &mut e::Ui, label: &str) {
    ui.label(RichText::new(label).size(12.5).color(LABEL));
    size_field(ui);
}

fn size_field(ui: &mut e::Ui) {
    ui.spacing_mut().combo_width = ui.available_width();
    ui.spacing_mut().interact_size.y = 34.;
    ui.style_mut().wrap_mode = Some(e::TextWrapMode::Truncate);
}

impl Ui {
    pub(super) fn inspector(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        e::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if s["events"].is_array() && s["draft"]["journeys"].is_null() {
                    let mut classic = self.deck == super::Deck::SevenCues;
                    if ui.checkbox(&mut classic, "Seven-cue layout").changed() {
                        self.deck = if classic {
                            super::Deck::SevenCues
                        } else {
                            super::Deck::Timeline
                        };
                    }
                }
                self.performance(ui, s, out);
                ui.add_space(10.);
                card(ui, |ui| self.backdrop(ui, s, out));
            });
    }

    fn performance(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        card(ui, |ui| {
            self.bench.live(ui, s, out);
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 18.;
                if s["monitor"] == true {
                    let m = &s["metrics"];
                    ui.label(
                        RichText::new(format!(
                            "Draw {}  ·  Swap {} ms",
                            super::panels::ms(&m["cadence_ns"]),
                            super::panels::ms(&m["swap_ns"])
                        ))
                        .small()
                        .color(MUTED),
                    )
                    .on_hover_text("Draw interval and buffer swap time");
                }
                ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                    if ui
                        .link(RichText::new("Profiles ↗").small().color(GOLD))
                        .on_hover_text("Profiles, sweeps & comparisons")
                        .clicked()
                    {
                        self.drawer = Some("Measure");
                    }
                });
            });
        });
    }

    pub(super) fn lower_inspector(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.spacing_mut().item_spacing.x = 14.;
        ui.columns_const(|[perf, backdrop]| {
            perf.spacing_mut().item_spacing.x = 7.;
            backdrop.spacing_mut().item_spacing.x = 7.;
            e::ScrollArea::vertical()
                .id_salt("performance")
                .show(perf, |ui| self.performance(ui, s, out));
            e::ScrollArea::vertical()
                .id_salt("backdrop")
                .show(backdrop, |ui| card(ui, |ui| self.backdrop(ui, s, out)));
        });
    }

    fn backdrop(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        let n = index(s);
        let p = &s["draft"]["phases"][n];
        let assign = |key: &str, value: Value| json!({"op":"assign","phase":PHASES[n],(key):value});
        heading(ui, "Backdrop", |ui| {
            ui.spacing_mut().combo_width = 100.;
            let cue = &mut ui.visuals_mut().widgets.inactive;
            cue.fg_stroke.color = GOLD;
            cue.weak_bg_fill = Color::from_rgb(29, 32, 37);
            cue.bg_stroke = e::Stroke::new(1_f32, Color::from_rgb(77, 69, 58));
            if let Some(cue) = combo(ui, "phase", CUES[n], &CUES) {
                out.push(json!({"op":"cue","phase":cue.to_lowercase()}));
            }
        });
        ui.add_space(9.);
        ui.columns_const(|[ty, source]| {
            field(ty, "Type");
            if let Some(next) = combo(
                ty,
                "type",
                string(&p["type"]),
                &["shader", "image", "video", "solid", "gradient", "hold"],
            ) {
                if matches!(next.as_str(), "image" | "video" | "shader") {
                    if let Some(id) = sources(s, &next).first() {
                        out.push(json!({"op":"assign","phase":PHASES[n],"type":next,"source":id}));
                    } else {
                        self.files.kind = next;
                        self.drawer = Some("Open asset");
                    }
                } else {
                    out.push(assign("type", json!(next)));
                }
            }
            self.source_field(source, s, p, out);
        });
        ui.add_space(9.);
        ui.columns_const(|[transition, duration]| {
            field(transition, "Transition");
            if let Some(fx) = combo(
                transition,
                "effect",
                string(&p["effect"]),
                &["auto", "cut", "crossfade", "wipe", "dip"],
            ) {
                out.push(assign("effect", json!(fx)));
            }
            // A held drag must stop when playback enters a different cue.
            duration.push_id(("duration", n), |ui| {
                field(ui, "Duration");
                let mut ms = p["ms"].as_u64().unwrap_or(800);
                if ui
                    .add(e::DragValue::new(&mut ms).range(0..=60000).suffix(" ms"))
                    .changed()
                {
                    out.push(assign("ms", json!(ms)));
                }
            });
        });
        super::mock::controls(ui, s, out);
        if p["type"] == "video" {
            ui.push_id(string(&s["active"]), |ui| video(ui, s, out));
        }
        let parameters = s["manifest"]["controls"]
            .as_object()
            .is_some_and(|controls| {
                ui.add_space(9.);
                self.parameter_toggle(ui, controls.len())
            });
        ui.add_space(19.);
        ui.label(
            RichText::new("Desktop and Unlock share a runtime event.")
                .small()
                .color(MUTED),
        );
        ui.add_space(19.);
        actions(ui, p, out);
        if s["active"] == "hexrain" {
            ui.add_space(6.);
            ui.separator();
            let mut turns = s["draft"]["nativeTurns"].as_bool().unwrap_or(true);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Preview controls").small().color(MUTED));
                ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                    if ui.checkbox(&mut turns, "Native turns").changed() {
                        out.push(json!({"op":"nativeTurns","value":turns}));
                    }
                });
            });
        }
        if let Some(errors) = s["export_errors"].as_array() {
            for err in errors {
                ui.colored_label(GOLD, display(err));
            }
        }
        if parameters {
            self.parameters(ui, s, out);
        }
    }

    fn source_field(&mut self, ui: &mut e::Ui, s: &Value, p: &Value, out: &mut Vec<Value>) {
        let kind = string(&p["type"]);
        let phase = PHASES[index(s)];
        match kind {
            "solid" | "gradient" => {
                field(
                    ui,
                    if kind == "solid" {
                        "Color"
                    } else {
                        "Start / end"
                    },
                );
                ui.horizontal(|ui| {
                    for key in ["a", "b"] {
                        if key == "b" && kind == "solid" {
                            break;
                        }
                        if let Some(c) = color(ui, &p[key]) {
                            out.push(json!({"op":"assign","phase":phase,(key):c}));
                        }
                    }
                });
            }
            "hold" => {
                field(ui, "Source");
                ui.label(RichText::new("Previous cue").color(MUTED));
            }
            _ => {
                ui.spacing_mut().interact_size.y = 15.;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Source").size(12.5).color(LABEL));
                    ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
                        if ui
                            .link(RichText::new("+ Import").small().color(GOLD))
                            .on_hover_text("Import or relink")
                            .clicked()
                        {
                            self.files.kind = kind.into();
                            self.drawer = Some("Open asset");
                        }
                    });
                });
                size_field(ui);
                if let Some(id) = combo(ui, "source", string(&p["source"]), &sources(s, kind)) {
                    out.push(json!({"op":"assign","phase":phase,"source":id}));
                }
            }
        }
    }

    fn parameter_toggle(&self, ui: &mut e::Ui, count: usize) -> bool {
        let id = ui.make_persistent_id("shader-parameters");
        let mut open = ui
            .data(|d| d.get_temp::<bool>(id))
            .unwrap_or_else(|| self.scope.is_some() || !self.query.is_empty());
        let button =
            e::Button::new(RichText::new(format!("Shader parameters · {count}")).color(GOLD))
                .fill(if open {
                    Color::from_rgb(45, 39, 34)
                } else {
                    Color::from_rgb(29, 32, 37)
                })
                .stroke((1., Color::from_rgb(77, 69, 58)))
                .corner_radius(7);
        if ui.add_sized([ui.available_width(), 35.], button).clicked() {
            open = !open;
            ui.data_mut(|d| d.insert_temp(id, open));
        }
        open
    }

    fn parameters(&mut self, ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
        ui.separator();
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
            ui.push_id((string(&s["active"]), key, phase), |ui| {
                parameter(ui, s, key, spec, phase, out);
            });
        }
    }
}

fn actions(ui: &mut e::Ui, p: &Value, out: &mut Vec<Value>) {
    ui.horizontal(|ui| {
        if ui
            .add_sized([97., 31.], e::Button::new("▶   Preview").corner_radius(7))
            .clicked()
        {
            out.push(op("audition"));
        }
        ui.with_layout(e::Layout::right_to_left(e::Align::Center), |ui| {
            if ui
                .link(RichText::new("Apply to all").small().color(GOLD))
                .clicked()
            {
                let mut cmd = json!({"op":"assign","phase":"all"});
                for key in ["type", "source", "effect", "ms", "a", "b"] {
                    if !p[key].is_null() {
                        cmd[key] = p[key].clone();
                    }
                }
                out.push(cmd);
            }
        });
    });
}

fn video(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let asset = &s["draft"]["assets"][string(&s["active"])];
    let mut repeat = super::super::project::clip_loop(asset).unwrap_or(true);
    ui.horizontal_wrapped(|ui| {
        if ui.checkbox(&mut repeat, "Loop clip").changed() {
            out.push(json!({"op":"video","revision":s["revision"],"loop":repeat}));
        }
        ui.label("Export fallback");
        let current = asset["fallback"].as_str();
        let label = |id: Option<&str>| {
            id.map_or_else(|| "No fallback".to_owned(), |id| format!("Image {id}"))
        };
        e::ComboBox::from_id_salt("fallback")
            .width(104.)
            .selected_text(label(current))
            .show_ui(ui, |ui| {
                let images = sources(s, "image").into_iter().map(Some);
                for choice in std::iter::once(None).chain(images) {
                    if ui
                        .selectable_label(current == choice, label(choice))
                        .clicked()
                    {
                        out.push(json!({"op":"video","revision":s["revision"],"fallback":choice}));
                    }
                }
            });
    });
}

fn sources<'a>(s: &'a Value, kind: &str) -> Vec<&'a str> {
    let builtins: &[&str] = if kind == "shader" {
        &["hexrain", "hanami", "horizon"]
    } else {
        &[]
    };
    let mut ids = builtins.to_vec();
    if let Some(assets) = s["draft"]["assets"].as_object() {
        ids.extend(
            assets
                .iter()
                .filter(|(_, a)| a["type"] == kind)
                .map(|(k, _)| k.as_str())
                .filter(|id| !builtins.contains(id)),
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
    // Scope is independent of the playhead. Read native Resume from Desktop
    // per key, but always write and reset the selected Unlock override.
    let scope = phase.unwrap_or_default();
    let authored = &edits["phases"][scope][key];
    let inherit_desktop = scope == "unlock" && s["imported_resume"] == false && authored.is_null();
    let source = if inherit_desktop { "desktop" } else { scope };
    let target = &edits["phases"][source][key];
    let preset = &spec["phaseDefaults"][source];
    let value = [&target["value"], preset, base, &spec["default"]]
        .into_iter()
        .find(|v| !v.is_null())
        .unwrap_or(&Value::Null);
    let mut event = json!({"op":"set","revision":s["revision"],"key":key,"value":value});
    if let Some(p) = phase {
        event["phase"] = json!(p);
    }
    ui.label(string(&spec["label"]))
        .on_hover_text(format!("{key} · {}", string(&spec["description"])));
    if phase.is_some() && spec["animatable"] != true {
        ui.small("Base only");
        return;
    }
    if phase.is_none()
        && spec["phaseDefaults"]
            .as_object()
            .is_some_and(|map| !map.is_empty())
    {
        ui.small("Choose a phase");
        return;
    }
    let overridden = if phase.is_some() {
        !authored.is_null()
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
                let mut reset = json!({"op":"reset","revision":s["revision"],"key":key});
                if let Some(p) = phase {
                    reset["phase"] = json!(p);
                }
                out.push(reset);
            }
        } else if ui
            .button(
                if inherit_desktop || (!base.is_null() && preset.is_null()) {
                    "Inherited +"
                } else {
                    "Preset +"
                },
            )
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
    if let Some(cue) = phase {
        let transition = &s["manifest"]["transition"];
        let timing = if !target.is_null() {
            // A first partial edit creates a new target. Seed its other
            // fields before edit_timing replaces the one that changed.
            if inherit_desktop {
                for field in ["duration_ms", "delay_ms", "easing"] {
                    event[field] = target[field].clone();
                }
            }
            target
        } else if spec["binding"] == "track.stage" {
            let Some(duration) = native_turn_ms(s, edits, cue, value) else {
                ui.small("Native timing unavailable");
                return;
            };
            // A new target would otherwise inherit the manifest's override defaults.
            event["duration_ms"] = json!(duration);
            event["delay_ms"] = json!(0);
            event["easing"] = json!("linear");
            &event.clone()
        } else {
            ui.small("Instant now · Timing for new override");
            &transition["default"]
        };
        changed |= edit_timing(ui, transition, timing, &mut event);
    }
    if changed {
        out.push(event);
    }
}

// Match story::Track::replay. Sample at the cue boundary so an interrupted
// earlier ramp contributes its in-flight value, not its eventual destination.
fn native_turn_ms(s: &Value, edits: &Value, cue: &str, value: &Value) -> Option<u64> {
    use super::super::story;
    let schedule = story::Schedule::read(&s["draft"]["phases"]);
    let start = schedule.start(PHASES.iter().position(|&p| p == cue)?);
    let manifest = serde_json::from_value(s["manifest"].clone()).ok()?;
    let edits = serde_json::from_value(edits.clone()).ok()?;
    let from = story::sample_at(&manifest, &edits, start, schedule).ok()?["stage"].as_f64()?;
    let duration = story::turn_ms(from, value.as_f64()?, cue == "shutdown").ok()?;
    Some(<u64 as e::emath::Numeric>::from_f64(duration.round()))
}

fn edit_timing(ui: &mut e::Ui, transition: &Value, timing: &Value, event: &mut Value) -> bool {
    let (max_ms, easings) = timing_options(transition);
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        for (name, label) in [("duration_ms", "Ramp "), ("delay_ms", "Delay ")] {
            let mut t = timing[name].as_u64().unwrap_or_default();
            if ui
                .add(
                    e::DragValue::new(&mut t)
                        .prefix(label)
                        .suffix(" ms")
                        .range(0..=max_ms),
                )
                .changed()
            {
                event[name] = json!(t.min(max_ms));
                changed = true;
            }
        }
        if let Some(ease) = combo(ui, "ease", string(&timing["easing"]), &easings) {
            event["easing"] = json!(ease);
            changed = true;
        }
    });

    changed
}

fn timing_options(transition: &Value) -> (u64, Vec<&str>) {
    let max_ms = transition["max_ms"].as_u64().unwrap_or_default();
    let easings = transition["easings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    (max_ms, easings)
}

// Manifest validation accepts integral JSON numbers regardless of spelling.
fn integer(value: &Value) -> Option<i32> {
    let n = value.as_f64()?;
    (n.fract() == 0. && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&n))
        .then(|| <i32 as e::emath::Numeric>::from_f64(n))
}

fn edit_value(ui: &mut e::Ui, spec: &Value, value: &Value) -> Option<Value> {
    if spec["type"] == "color" {
        let result = color(ui, value);
        ui.monospace(display(value));
        return result;
    }
    if spec["type"] == "integer" {
        let mut n = integer(value)?;
        let min = integer(&spec["min"])?;
        let max = integer(&spec["max"])?;
        return ui
            .add(
                e::Slider::new(&mut n, min..=max)
                    .clamping(e::SliderClamping::Edits)
                    .step_by(spec["step"].as_f64().unwrap_or(1.)),
            )
            .changed()
            // egui snaps to the step after clamping to the range.
            .then(|| json!(n.clamp(min, max)));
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

#[cfg(test)]
mod tests {
    use super::super::tests::{click_at, text_center};
    use super::*;

    #[test]
    fn narrow_inspector_keeps_parameters_reachable_without_editing() -> std::io::Result<()> {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let doc = super::super::super::document::Document::open(None)?;
        let mut status = doc.inspect(3);
        status["phase"] = json!("desktop");
        status["monitor"] = json!(true);
        let mut inspector = Ui::default();
        let mut draw = |events| {
            ctx.run_ui(
                e::RawInput {
                    events,
                    screen_rect: Some(e::Rect::from_min_size(e::Pos2::ZERO, e::vec2(324., 1300.))),
                    ..Default::default()
                },
                |ui| {
                    let mut commands = vec![];
                    inspector.inspector(ui, &status, &mut commands);
                    assert_eq!(commands, Vec::<Value>::new());
                },
            )
        };
        let text = |output: &e::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                e::Shape::Text(t)
                    if t.galley.text().starts_with(label)
                        && shape.clip_rect.contains_rect(t.visual_bounding_rect()) =>
                {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        draw(vec![]);
        let output = draw(vec![]);
        for label in ["Type", "Source", "Transition", "Duration", "Apply to all"] {
            assert!(text(&output, label).is_some(), "{label}");
        }
        assert!(text(&output, "Base").is_none());
        let pos = text(&output, "Shader parameters").unwrap();
        let mut events = press_at(pos);
        events.push(e::Event::PointerButton {
            pos,
            button: e::PointerButton::Primary,
            pressed: false,
            modifiers: e::Modifiers::NONE,
        });
        draw(events);
        assert!(text(&draw(vec![]), "Base").is_some());
        Ok(())
    }

    fn press_at(pos: e::Pos2) -> Vec<e::Event> {
        let press = e::Event::PointerButton {
            pos,
            button: e::PointerButton::Primary,
            pressed: true,
            modifiers: e::Modifiers::NONE,
        };
        vec![e::Event::PointerMoved(pos), press]
    }

    #[test]
    fn native_duration_uses_remaining_distance_and_shutdown_rate() -> std::io::Result<()> {
        let status = super::super::super::document::Document::open(None)?.inspect(4);
        let mut edits = status["draft"]["controls"]["hexrain"].clone();
        assert_eq!(
            native_turn_ms(&status, &edits, "shutdown", &json!(0)),
            Some(1800)
        );
        // Desktop starts at stage 2 and is halfway to 3 when Lock interrupts.
        edits["phases"]["desktop"]["stage"] = json!({
            "value":3,"duration_ms":10000,"delay_ms":0,"easing":"linear"
        });
        assert_eq!(
            native_turn_ms(&status, &edits, "lock", &json!(2)),
            Some(1500)
        );
        Ok(())
    }

    fn stage_editor<'a>(
        status: &'a Value,
        phase: &'a str,
    ) -> impl Fn(Vec<e::Event>) -> (e::FullOutput, Vec<Value>) + 'a {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        move |events| {
            let mut commands = vec![];
            let output = ctx.run_ui(
                e::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    parameter(
                        ui,
                        status,
                        "stage",
                        &status["manifest"]["controls"]["stage"],
                        Some(phase),
                        &mut commands,
                    );
                },
            );
            (output, commands)
        }
    }

    #[test]
    fn unlock_editor_inherits_desktop_until_overridden() -> std::io::Result<()> {
        use super::super::super::{document::Document, transport::Clock};
        let mut doc = Document::simulator(None)?;
        doc.edit(
            3,
            &json!({"op":"set","phase":"desktop","key":"stage","value":2.5,
            "duration_ms":0,"delay_ms":0,"easing":"linear"}),
        )?;
        let mut clock = Clock::default();
        clock.sync(doc.draft());
        clock.seek(22_000.);
        doc.follow(&clock);
        let status = doc.inspect(clock.index());
        assert_eq!(status["values"]["stage"], 2.5);
        let draw = stage_editor(&status, "unlock");
        let (frame, idle) = draw(vec![]);
        assert!(idle.is_empty());
        text_center(&frame, "float  ·  default 3  ·  2.5 ");
        let (_, commands) = draw(click_at(text_center(&frame, "Inherited +")));
        assert_eq!(commands.len(), 1);
        doc.edit(5, &commands[0])?;
        let phases = &doc.draft()["controls"]["hexrain"]["phases"];
        assert_eq!(phases["unlock"]["stage"], phases["desktop"]["stage"]);
        Ok(())
    }

    #[test]
    fn unlock_ramp_edit_preserves_inherited_value_delay_and_easing() -> std::io::Result<()> {
        use super::super::super::document::Document;
        let mut doc = Document::simulator(None)?;
        let desktop = json!({"op":"set","phase":"desktop","key":"stage","value":2.5,
            "duration_ms":700,"delay_ms":125,"easing":"smoothstep"});
        doc.edit(3, &desktop)?;
        // The parameter scope can differ from the current playback cue.
        let mut status = doc.inspect(2);
        status["revision"] = json!(8);
        let draw = stage_editor(&status, "unlock");
        let (frame, _) = draw(vec![]);
        assert!(draw(click_at(text_center(&frame, "Ramp "))).1.is_empty());
        let (_, commands) = draw(vec![e::Event::Text("900".into())]);
        assert_eq!(
            commands,
            [
                json!({"op":"set","revision":8,"phase":"unlock","key":"stage",
            "value":2.5,"duration_ms":900,"delay_ms":125,"easing":"smoothstep"})
            ]
        );
        doc.edit(2, &commands[0])?;
        doc.edit(
            3,
            &json!({"op":"set","phase":"desktop","key":"stage","value":1.5}),
        )?;
        let explicit = doc.inspect(5);
        let draw = stage_editor(&explicit, "unlock");
        let (frame, _) = draw(vec![]);
        text_center(&frame, "900");
        text_center(&frame, "float  ·  default 3  ·  2.5 ");
        let (_, reset) = draw(click_at(text_center(&frame, "Reset")));
        assert_eq!(reset.len(), 1);
        doc.edit(5, &reset[0])?;
        let reset = doc.inspect(5);
        let (frame, _) = stage_editor(&reset, "unlock")(vec![]);
        text_center(&frame, "float  ·  default 3  ·  1.5 ");
        text_center(&frame, "Inherited +");

        let mut imported = Document::open(None)?;
        imported.edit(3, &desktop)?;
        let legacy = imported.inspect(5);
        let (frame, _) = stage_editor(&legacy, "unlock")(vec![]);
        text_center(&frame, "float  ·  default 3  ·  3 ");
        text_center(&frame, "Preset +");
        text_center(&frame, "linear");
        Ok(())
    }

    #[test]
    fn lock_preset_preserves_the_native_turn() -> std::io::Result<()> {
        use super::super::super::{document::Document, project, story};
        let mut status = Document::open(None)?.inspect(4);
        let draw = stage_editor(&status, "lock");
        let (frame, idle) = draw(vec![]);
        assert_eq!(idle, Vec::<Value>::new());
        text_center(&frame, "Ramp ");
        text_center(&frame, "3000");
        text_center(&frame, "linear");
        let (_, commands) = draw(click_at(text_center(&frame, "Preset +")));
        drop(draw);
        assert_eq!(commands.len(), 1);
        let manifest = serde_json::from_value(status["manifest"].clone())?;
        let sample = |status: &Value| {
            let edits = serde_json::from_value(status["draft"]["controls"]["hexrain"].clone())?;
            story::sample(&manifest, &edits, 13_800.)
        };
        let before = sample(&status)?;
        project::edit(&mut status["draft"], "hexrain", &commands[0])?;
        assert_eq!(sample(&status)?["stage"], before["stage"]);
        Ok(())
    }

    #[test]
    fn timing_edits_respect_manifest_and_preserve_radians() {
        check_timing("Ramp", "duration_ms");
        check_timing("Delay", "delay_ms");
    }

    fn check_timing(label: &str, field: &str) {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let radians = 0.123_456_789_012_345;
        let spec = json!({"type":"float","unit":"rad","animatable":true,
            "min":0,"max":1,"step":0.01,"default":radians});
        let status = json!({"active":"local","revision":8,"manifest":{"transition":{
            "default":{"duration_ms":400,"delay_ms":0,"easing":"linear"},
            "max_ms":5000,"easings":["linear"]
        }}});
        let draw = |events| {
            let mut commands = vec![];
            let input = e::RawInput {
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                parameter(ui, &status, "tilt", &spec, Some("lock"), &mut commands);
            });
            (output, commands)
        };
        let (output, commands) = draw(vec![]);
        assert_eq!(commands, Vec::<Value>::new());
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                e::Shape::Text(t) if t.galley.text().starts_with(label) => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(draw(press_at(pos)).1, Vec::<Value>::new());
        let release = e::Event::PointerButton {
            pos,
            button: e::PointerButton::Primary,
            pressed: false,
            modifiers: e::Modifiers::NONE,
        };
        assert_eq!(draw(vec![release]).1, Vec::<Value>::new());
        let (_, commands) = draw(vec![e::Event::Text("5001".into())]);
        assert_eq!(
            commands,
            [json!({"op":"set","revision":8,"key":"tilt","phase":"lock",
            "value":radians,(field):5000})]
        );
    }

    #[test]
    fn timing_uses_only_declared_easings_and_maximum() {
        let transition = json!({"max_ms":5000,"easings":["linear"]});
        assert_eq!(timing_options(&transition), (5000, vec!["linear"]));
        let instant = json!({"max_ms":0,"easings":["smoothstep"]});
        assert_eq!(timing_options(&instant), (0, vec!["smoothstep"]));
    }

    #[test]
    fn integer_slider_accepts_decimal_json_and_clamps_after_stepping() {
        check_slider(
            &json!({"type":"integer","min":0.0,"max":10,"step":1}),
            &json!(4),
        );
        check_slider(
            &json!({"type":"integer","min":0,"max":10,"step":1}),
            &json!(2.0),
        );
        check_slider(
            &json!({"type":"integer","min":0,"max":10.0,"step":6.0}),
            &json!(2),
        );
    }

    fn check_slider(spec: &Value, value: &Value) {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let mut pos = e::Pos2::ZERO;
        let mut edit = None;
        let mut frame = |events| {
            let input = e::RawInput {
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                pos = ui.cursor().min + e::vec2(ui.spacing().slider_width - 2., 8.);
                edit = edit_value(ui, spec, value);
            });
            (pos, edit.take())
        };
        let (pos, idle) = frame(vec![]);
        assert_eq!(idle, None);
        assert_eq!(frame(press_at(pos)).1, Some(json!(10)));
    }

    #[test]
    fn shader_sources_list_builtin_overrides_once() {
        let status = json!({"draft":{"assets":{
            "hexrain":{"type":"shader"},"hanami":{"type":"shader"},
            "horizon":{"type":"shader"},"custom":{"type":"shader"},
            "still":{"type":"image"}
        }}});
        assert_eq!(
            sources(&status, "shader"),
            ["hexrain", "hanami", "horizon", "custom"]
        );
    }

    #[test]
    fn fallback_distinguishes_image_ids_from_clearing() {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let draw = |fallback: Option<&str>, events| {
            let status = json!({"active":"clip","revision":7,"draft":{"assets":{
                "clip":{"type":"video","fallback":fallback},
                "None":{"type":"image"},"still":{"type":"image"}
            }}});
            let mut commands = vec![];
            let output = ctx.run_ui(
                e::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    video(ui, &status, &mut commands);
                },
            );
            (output, commands)
        };
        for (current, selected, expected) in [
            ("still", "Image None", Some("None")),
            ("None", "No fallback", None),
        ] {
            let idle = |events| {
                let (frame, commands) = draw(Some(current), events);
                assert_eq!(commands, Vec::<Value>::new());
                frame
            };
            let frame = idle(vec![]);
            idle(click_at(text_center(&frame, &format!("Image {current}"))));
            let menu = idle(vec![]);
            let (_, commands) = draw(Some(current), click_at(text_center(&menu, selected)));
            assert_eq!(
                commands,
                [json!({"op":"video","revision":7,"fallback":expected})]
            );
        }
    }
}
