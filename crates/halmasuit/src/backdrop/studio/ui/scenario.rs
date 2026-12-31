//! Build scenarios from the transport snapshot, independent of the inspected target.
use super::{
    EDGE, GOLD, INK, MUTED, RichText, SURFACE, TEAL, Value, e, gold, inspector, json, op, string,
};

fn label(action: &str) -> &str {
    match action {
        "boot" => "Boot",
        "show_luks" => "Show disk prompt",
        "unlock_disk" => "Unlock disk",
        "show_greeter" => "Go to greeter",
        "retry" => "Simulate failure",
        "login" => "Sign in",
        "lock" => "Lock",
        "unlock" => "Unlock",
        "logout" => "Sign out",
        "shutdown" => "Shut down",
        other => other,
    }
}

fn picker(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    inspector::heading(ui, "Scenario", |ui| {
        if ui.button("New").clicked() {
            out.push(op("new_scenario"));
        }
    });
    let current = string(&s["scenario"]);
    e::ComboBox::from_id_salt("scenario")
        .width(ui.available_width())
        .selected_text(current)
        .truncate()
        .show_ui(ui, |ui| {
            for name in s["scenarios"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if ui.selectable_label(current == name, name).clicked() && current != name {
                    out.push(json!({"op":"scenario","name":name}));
                }
            }
        });
}

fn simulation(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let state = match string(&s["state"]) {
        "greeter" => "Greeter",
        "desktop" => "Desktop",
        "locked" => "Locked",
        "shutdown" => "Shutdown",
        other => label(other),
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Simulation").color(MUTED));
        ui.label(RichText::new(state).strong().color(TEAL));
        if matches!(state, "Desktop" | "Locked") {
            ui.small(format!("Session {}", s["session"]));
        }
    });
    if let Some(prompt) = s["prompt"].as_str() {
        let name = if prompt == "luks" {
            "LUKS"
        } else {
            label(prompt)
        };
        ui.colored_label(INK, format!("{name} prompt · Failures {}", s["failures"]));
    }
    if s["ms"]
        .as_f64()
        .zip(s["end_ms"].as_f64())
        .is_some_and(|(ms, end)| ms < end)
    {
        ui.small("Recording here creates a fork.");
    }
    ui.horizontal_wrapped(|ui| {
        for action in s["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if ui.button(label(action)).clicked() {
                out.push(json!({"op":"record","action":action}));
            }
        }
    });
}

fn event(ui: &mut e::Ui, s: &Value, index: usize, item: &Value, out: &mut Vec<Value>) {
    let action = string(&item["action"]);
    let title = if action == "retry" {
        "Retry"
    } else {
        label(action)
    };
    let active = s["event_index"] == index;
    let original = item["ms"].as_f64().unwrap_or_default().to_string();
    let id = ui.make_persistent_id((string(&s["scenario"]), index, action, &original));
    let mut time = ui
        .data_mut(|data| data.remove_temp::<String>(id))
        .unwrap_or_else(|| original.clone());
    ui.horizontal(|ui| {
        let width = (ui.available_width() * 0.42).min(110.);
        if index == 0 {
            ui.add_sized([width, 26.], e::Label::new(&original));
        } else {
            ui.add(
                e::TextEdit::singleline(&mut time)
                    .id(id)
                    .desired_width(width - 10.),
            )
            .on_hover_text("Edit event time in milliseconds");
        }
        let text = RichText::new(title).color(if active { GOLD } else { INK });
        if ui
            .add(e::Button::selectable(active, text).wrap())
            .on_hover_text("Seek to event")
            .clicked()
        {
            out.push(json!({"op":"seek","ms":item["ms"]}));
        }
    });
    if time != original {
        let ms = time
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(ms.is_some(), e::Button::new("Retime"))
                .clicked()
            {
                out.push(json!({"op":"retime_event","index":index,"ms":ms}));
            } else if !ui.button("Cancel").clicked() {
                ui.data_mut(|data| data.insert_temp(id, time));
            }
        });
    }
}

pub(super) fn show(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) -> bool {
    e::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            e::Frame::new()
                .fill(SURFACE)
                .stroke((1., EDGE))
                .corner_radius(14)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    picker(ui, s, out);
                    let play = gold(ui, "Play in Simulator");
                    ui.separator();
                    simulation(ui, s, out);
                    ui.separator();
                    ui.label(RichText::new("Events · ms").strong().color(MUTED));
                    for (index, item) in s["events"].as_array().into_iter().flatten().enumerate() {
                        event(ui, s, index, item, out);
                    }
                    play
                })
                .inner
        })
        .inner
}
#[cfg(test)]
mod tests {
    use super::super::tests::{click_at, text_center};
    use super::*;

    fn frame(ctx: &e::Context, events: Vec<e::Event>) -> (e::FullOutput, Vec<Value>, bool) {
        let status = json!({
            "scenario":"Main","scenarios":["Main","Alt"],"phase":"desktop",
            "state":"locked","prompt":"unlock","actions":["unlock","retry","shutdown"],
            "session":1,"failures":1,"event_index":2,"ms":90002.0,
            "events":[{"ms":0,"action":"boot"},{"ms":90001.75,"action":"lock"},
                      {"ms":90001.75,"action":"retry"}]
        });
        let mut out = Vec::new();
        let mut play = false;
        let input = e::RawInput {
            screen_rect: Some(e::Rect::from_min_size(e::Pos2::ZERO, e::vec2(260., 650.))),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            out.clear();
            play = show(ui, &status, &mut out);
        });
        (output, out, play)
    }

    fn context() -> e::Context {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        ctx.global_style_mut(super::super::chrome::style);
        for _ in 0..3 {
            frame(&ctx, vec![]);
        }
        ctx
    }

    #[test]
    fn only_play_requests_a_view_change() {
        let ctx = context();
        for (label, expected) in [
            ("New", json!({"op":"new_scenario"})),
            ("Lock", json!({"op":"seek","ms":90001.75})),
            ("Simulate failure", json!({"op":"record","action":"retry"})),
        ] {
            let output = frame(&ctx, vec![]).0;
            text_center(&output, "Locked");
            let (_, commands, play) = frame(&ctx, click_at(text_center(&output, label)));
            assert_eq!(commands, [expected]);
            assert!(!play);
        }
        let output = frame(&ctx, vec![]).0;
        let (_, commands, play) = frame(&ctx, click_at(text_center(&output, "Play in Simulator")));
        assert!(commands.is_empty() && play);
    }

    #[test]
    fn picker_changes_scenario_in_place() {
        let ctx = context();
        let output = frame(&ctx, vec![]).0;
        let (_, commands, play) = frame(&ctx, click_at(text_center(&output, "Main")));
        assert!(commands.is_empty() && !play);
        let output = frame(&ctx, vec![]).0;
        let (_, commands, play) = frame(&ctx, click_at(text_center(&output, "Alt")));
        assert_eq!(commands, [json!({"op":"scenario","name":"Alt"})]);
        assert!(!play);
    }

    #[test]
    fn retime_first_of_two_tied_events() {
        let ctx = context();
        let output = frame(&ctx, vec![]).0;
        let pos = text_center(&output, "90001.75");
        frame(&ctx, click_at(pos));
        let select = e::Event::Key {
            key: e::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: e::Modifiers::COMMAND,
        };
        frame(&ctx, vec![select, e::Event::Text("89999.125".into())]);
        let output = frame(&ctx, vec![]).0;
        let (_, commands, play) = frame(&ctx, click_at(text_center(&output, "Retime")));
        assert_eq!(
            commands,
            [json!({"op":"retime_event","index":1,"ms":89999.125})]
        );
        assert!(!play);
    }
}
