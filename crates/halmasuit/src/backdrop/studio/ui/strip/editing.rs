//! Keep text private until commit. A partial timestamp must never mutate history.
use super::{GOLD, MUTED, RichText, TEAL, Value, e, json, op, string};

pub(super) fn time(ms: f64) -> String {
    let ms = ms.round();
    format!(
        "{:02.0}:{:06.3}",
        (ms / 60000.).floor(),
        ms % 60000. / 1000.
    )
}

pub(super) fn parse(input: &str) -> Option<u64> {
    fn digits(s: &str) -> Option<u64> {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse().ok())?
    }
    let input = input.trim();
    let (min, sec) = input.split_once(':').unwrap_or(("0", input));
    let (sec, frac) = match sec.split_once('.') {
        Some((s, f)) if (1..=3).contains(&f.len()) => (s, digits(&format!("{f:0<3}"))?),
        Some(_) => return None,
        None => (sec, 0),
    };
    digits(min)?
        .checked_mul(60)?
        .checked_add(digits(sec)?)?
        .checked_mul(1000)?
        .checked_add(frac)
}

pub(super) fn clock(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let id = e::Id::new("journey-time");
    let current = time(s["ms"].as_f64().unwrap_or_default());
    let mut text = ui
        .data_mut(|d| d.remove_temp::<String>(id))
        .unwrap_or_else(|| current.clone());
    let mut edit = e::TextEdit::singleline(&mut text)
        .id(id)
        .desired_width(88.)
        .font(e::TextStyle::Monospace)
        .text_color(GOLD)
        .show(ui);
    let response = edit.response.response;
    if response.gained_focus() {
        if s["playing"] == true {
            out.push(op("pause"));
        }
        let range = e::text::CCursorRange::two(
            e::text::CCursor::new(0),
            e::text::CCursor::new(text.chars().count()),
        );
        edit.state.cursor.set_char_range(Some(range));
        edit.state.store(ui.ctx(), id);
    }
    if response.has_focus() {
        if parse(&text).is_none() {
            ui.painter().hline(
                response.rect.x_range(),
                response.rect.bottom(),
                (2., super::ERROR),
            );
        }
        ui.data_mut(|d| d.insert_temp(id, text));
    } else if response.lost_focus()
        && !ui.input(|i| i.key_pressed(e::Key::Escape))
        && text != current
        && let Some(ms) = parse(&text)
    {
        out.push(json!({"op":"seek","ms":ms}));
    }
    response.on_hover_text("Seek to mm:ss.mmm or seconds · Enter to apply");
    ui.label(
        RichText::new(format!(
            "/ {}",
            time(s["end_ms"].as_f64().unwrap_or_default())
        ))
        .monospace()
        .color(MUTED),
    );
}

fn name(action: &str) -> &str {
    match action {
        "boot" => "Boot",
        "show_luks" => "Show LUKS",
        "unlock_disk" => "Unlock disk",
        "show_greeter" => "Go to greeter",
        "retry" => "Retry",
        "login" => "Sign in",
        "lock" => "Lock",
        "unlock" => "Unlock",
        "logout" => "Sign out",
        "shutdown" => "Shut down",
        other => other,
    }
}

fn row(ui: &mut e::Ui, event: &Value, index: usize, active: bool, out: &mut Vec<Value>) {
    let action = string(&event["action"]);
    let at = event["ms"].as_f64().unwrap_or_default();
    let stamp = if at.fract() == 0. {
        time(at)
    } else {
        format!("{at} ms")
    };
    let label = format!("{stamp}   {}", name(action));
    let color = if action == "retry" {
        super::ERROR
    } else if active {
        GOLD
    } else {
        super::INK
    };
    if ui
        .add_sized(
            [156., 29.],
            e::Button::selectable(active, RichText::new(label).color(color)),
        )
        .clicked()
    {
        out.push(json!({"op":"seek","ms":event["ms"]}));
    }
    if index == 0 {
        return;
    }
    // Index, not action or timestamp, identifies a visit even at coincident cuts.
    let original = at.to_string();
    let id = ui.make_persistent_id((index, action, at.to_bits()));
    let mut text = ui
        .data_mut(|d| d.remove_temp::<String>(id))
        .unwrap_or_else(|| original.clone());
    let edit = ui.add(
        e::TextEdit::singleline(&mut text)
            .id(id)
            .desired_width(62.)
            .font(e::TextStyle::Monospace),
    );
    let ms = text
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0. && v.ne(&at));
    let apply = ui
        .add_enabled(
            ms.is_some(),
            e::Button::new(RichText::new("Retime").color(TEAL)),
        )
        .clicked();
    if edit.lost_focus() && ui.input(|i| i.key_pressed(e::Key::Escape)) {
        return;
    }
    if (apply || edit.lost_focus() && ui.input(|i| i.key_pressed(e::Key::Enter)))
        && let Some(ms) = ms
    {
        // Preserve the integer wire format for whole-millisecond input.
        let ms = text.parse::<u64>().map_or_else(|_| json!(ms), Value::from);
        out.push(json!({"op":"retime_event","index":index,"ms":ms}));
    } else if text != original {
        ui.data_mut(|d| d.insert_temp(id, text));
    }
}

pub(super) fn log(ui: &mut e::Ui, s: &Value, out: &mut Vec<Value>) {
    let events = s["events"].as_array().map_or(&[][..], Vec::as_slice);
    let active = s["event_index"].as_u64().unwrap_or_default();
    let button = ui.button("Events");
    let opening = button.clicked();
    e::Popup::from_toggle_button_response(&button)
        .width(292.)
        .close_behavior(e::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            ui.spacing_mut().button_padding.x = 4.;
            ui.label(RichText::new("Event log   ·   Edit start in milliseconds").color(MUTED));
            let limit = (ui.ctx().content_rect().height() - 170.).clamp(60., 320.);
            e::ScrollArea::vertical().max_height(limit).show(ui, |ui| {
                ui.push_id(string(&s["scenario"]), |ui| {
                    for (i, event) in events.iter().enumerate() {
                        let selected = usize::try_from(active) == Ok(i);
                        let response = ui
                            .horizontal(|ui| row(ui, event, i, selected, out))
                            .response;
                        if opening && selected {
                            response.scroll_to_me(Some(e::Align::Center));
                        }
                    }
                });
            });
        });
}
