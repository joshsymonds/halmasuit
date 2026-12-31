//! Shared journey transport and scrubber. Both Studio views use the same status.
use super::{
    Art, Color, GOLD, INK, Icon, Id, Kind, MUTED, Pos2, Rect, RichText, TEAL, Value, combo, e,
    json, op, play, string, vec2,
};

mod editing;
mod rail;
#[cfg(test)]
mod tests;

const ERROR: Color = Color::from_rgb(255, 146, 138);
const SINGLE_ROW: f32 = 960.;
const COMPACT: f32 = 520.;

const fn rail_height(expanded: bool) -> f32 {
    if expanded { 92. } else { 16. }
}

pub(super) const fn height(width: f32, expanded: bool) -> f32 {
    let controls = if width >= SINGLE_ROW { 38. } else { 76. };
    controls + rail_height(expanded) + 12.
}

fn playback(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
    if art.button(ui, Icon::Previous, "", "Go to start", Kind::Plain) {
        out.push(json!({"op":"seek","ms":0}));
    }
    if art.button(ui, Icon::Back, "", "Back one frame (←)", Kind::Plain) {
        out.push(json!({"op":"step","frames":-1}));
    }
    if art.play(ui, s["playing"] == true) {
        out.push(play(s));
    }
    if art.button(ui, Icon::Forward, "", "Forward one frame (→)", Kind::Plain) {
        out.push(json!({"op":"step","frames":1}));
    }
    if art.button(ui, Icon::Next, "", "Go to end", Kind::Plain) {
        out.push(json!({"op":"seek","ms":s["end_ms"]}));
    }
}

fn options(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
    let active = |field: &str| {
        if s[field] == true {
            Kind::Active
        } else {
            Kind::Plain
        }
    };
    if art.button(ui, Icon::Reverse, "", "Reverse (J)", active("reverse")) {
        out.push(op("reverse"));
    }
    if art.button(ui, Icon::Loop, "", "Loop playback", active("loop")) {
        out.push(json!({"op":"loop","value":s["loop"]!=true}));
    }
    let speed = s["speed"].as_f64().unwrap_or(1.);
    if let Some(rate) = combo(
        ui,
        "speed",
        &format!("{speed}×"),
        &["0.25×", "0.5×", "1×", "1.5×", "2×"],
    ) {
        out.push(json!({"op":"speed","value":rate.trim_end_matches('×').parse::<f64>().ok()}));
    }
}

fn scenarios(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let current = string(&s["scenario"]);
    e::ComboBox::from_id_salt("journeys")
        .selected_text(RichText::new(current).color(TEAL))
        .width(116.)
        .truncate()
        .show_ui(ui, |ui| {
            ui.set_max_width(220.);
            for name in s["scenarios"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if ui.selectable_label(name == current, name).clicked() {
                    out.push(json!({"op":"scenario","name":name}));
                }
            }
        })
        .response
        .on_hover_text(format!("Journey · {current}"));
    if ui
        .button("+ New")
        .on_hover_text("Start a new recording from Boot")
        .clicked()
    {
        out.push(op("new_scenario"));
    }
}

fn more(ui: &mut e::Ui, art: &Art, s: &Value, out: &mut Vec<Value>) {
    // egui's single popup slot belongs to the scenario and speed combos.
    let button = ui.button("More");
    let id = button.id;
    let mut open = ui
        .data_mut(|d| d.remove_temp::<bool>(id))
        .unwrap_or_default();
    if button.clicked() {
        open = !open;
    }
    let before = out.len();
    e::Popup::from_response(&button)
        .open_bool(&mut open)
        .width(192.)
        .close_behavior(e::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.horizontal(|ui| scenarios(ui, s, out));
            ui.horizontal(|ui| options(ui, art, s, out));
        });
    if open && before == out.len() {
        ui.data_mut(|d| d.insert_temp(id, true));
    }
}

fn line(ui: &mut e::Ui, add: impl FnOnce(&mut e::Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 38.),
        e::Layout::left_to_right(e::Align::Center),
        |ui| {
            ui.set_min_height(38.);
            add(ui);
        },
    );
}

pub(super) fn show(
    ui: &mut e::Ui,
    art: &Art,
    s: &Value,
    out: &mut Vec<Value>,
    expanded: &mut bool,
) {
    let width = ui.available_width();
    let single = width >= SINGLE_ROW;
    let compact = width < COMPACT;
    let open = *expanded;
    e::Frame::NONE
        .fill(super::SURFACE)
        .inner_margin(e::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(if compact { 2. } else { 5. }, 0.);
            ui.spacing_mut().button_padding.x = if compact { 3. } else { 6. };
            line(ui, |ui| {
                if ui
                    .button(if open { "Timeline ▾" } else { "Timeline ▸" })
                    .clicked()
                {
                    *expanded = !open;
                }
                playback(ui, art, s, out);
                if !compact {
                    editing::clock(ui, s, out);
                }
                if single {
                    options(ui, art, s, out);
                    if open && width >= 1080. {
                        let (rect, _) = ui.allocate_exact_size(vec2(19., 14.), e::Sense::hover());
                        ui.painter().rect_filled(rect, 2., super::EDGE);
                        rail::hatch(ui.painter(), rect);
                        ui.colored_label(MUTED, "Transition");
                    }
                    ui.add_space((ui.available_width() - 260.).max(0.));
                    editing::log(ui, s, out);
                    scenarios(ui, s, out);
                }
            });
            if !single {
                line(ui, |ui| {
                    if compact {
                        editing::clock(ui, s, out);
                        editing::log(ui, s, out);
                        more(ui, art, s, out);
                    } else {
                        options(ui, art, s, out);
                        ui.add_space((ui.available_width() - 260.).max(0.));
                        editing::log(ui, s, out);
                        scenarios(ui, s, out);
                    }
                });
            }
            rail::show(ui, art, s, out, open);
        });
}
