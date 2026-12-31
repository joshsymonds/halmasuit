use super::super::{chrome, tests::click_at};
use super::*;
use e::{Context, Id, Pos2, Rect, vec2};

#[test]
fn scrub_both_ways_at_each_density() {
    for width in [300., 320., 520., 850., 960., 1080., 1100., 1600.] {
        for mut expanded in [true, false] {
            let ctx = Context::default();
            ctx.set_fonts(super::super::super::fonts::load().unwrap());
            ctx.global_style_mut(chrome::style);
            let art = Art::load(&ctx);
            let s = json!({"scenario":"Main","scenarios":["Main"],"ms":8500,"end_ms":25500,
                "events":[{"action":"boot","ms":0},{"action":"show_luks","ms":3000},
                {"action":"retry","ms":3750},{"action":"unlock_disk","ms":5000}],
                "event_index":3,"transitions":[[],[[3000,3800]],[],[]],"speed":1.0});
            let size = vec2(width, height(width, expanded));
            let mut run = |events| {
                let mut commands = Vec::new();
                let _ = ctx.run_ui(
                    e::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        commands.clear();
                        show(ui, &art, &s, &mut commands, &mut expanded);
                        let used = ui.min_rect().size();
                        assert!(
                            used.x <= width + 0.1 && (used.y - size.y).abs() < 0.1,
                            "{used:?} expected {size:?}"
                        );
                    },
                );
                commands
            };
            run(vec![]);
            run(vec![]);
            let rail = ctx.read_response(Id::new("storyboard")).unwrap().rect;
            for (fraction, ms) in [(0.75, 19125), (0.25, 6375)] {
                let point = rail.lerp_inside(e::vec2(fraction, 0.5));
                assert_eq!(run(click_at(point)), [json!({"op":"seek","ms":ms})]);
            }
        }
    }
}

#[test]
fn exact_clock() {
    assert_eq!(editing::time(59_999.7), "01:00.000");
    assert_eq!(editing::parse("1:00.001"), Some(60_001));
    assert_eq!(editing::parse(" 62.3 "), Some(62_300));
    for text in ["1:2:3", "-2", "1.2345", "nan", "18446744073709551615:0"] {
        assert_eq!(editing::parse(text), None);
    }
}

fn key(key: e::Key) -> e::Event {
    e::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: e::Modifiers::NONE,
    }
}

struct Window {
    ctx: Context,
    art: Art,
    width: f32,
    expanded: bool,
    status: Value,
}

impl Window {
    fn new(width: f32) -> Self {
        let ctx = Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        ctx.global_style_mut(chrome::style);
        let art = Art::load(&ctx);
        let mut window = Self {
            ctx,
            art,
            width,
            expanded: true,
            status: json!({"scenario":"Main","scenarios":["Main","Other"],"ms":8500,"end_ms":25500,
                "events":[{"action":"boot","ms":0},{"action":"show_luks","ms":3000},
                {"action":"retry","ms":3750},{"action":"retry","ms":3750}],
                "event_index":3,"transitions":[[],[[3000,3800]],[],[]],"speed":1.0}),
        };
        window.run(vec![], &[]);
        window
    }
    fn run(&mut self, events: Vec<e::Event>, expected: &[Value]) -> e::FullOutput {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(self.width, 340.));
        let mut commands = vec![];
        let result = self.ctx.run_ui(
            e::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| {
                commands.clear();
                ui.add_space(
                    340. - height(self.width, self.expanded) - ui.spacing().item_spacing.y,
                );
                show(
                    ui,
                    &self.art,
                    &self.status,
                    &mut commands,
                    &mut self.expanded,
                );
            },
        );
        assert_eq!(commands, expected);
        result
    }
    fn click(&mut self, text: &str, expected: &[Value]) {
        let output = self.run(vec![], &[]);
        let pos = super::super::tests::text_center(&output, text);
        assert!(self.ctx.content_rect().contains(pos), "{text} at {pos:?}");
        self.run(click_at(pos), expected);
    }
}

#[test]
fn seek_by_keyboard_and_start_another_journey() {
    let mut window = Window::new(1100.);
    let clock = window
        .ctx
        .read_response(Id::new("journey-time"))
        .unwrap()
        .rect;
    window.run(click_at(clock.center()), &[]);
    window.run(vec![e::Event::Text("1:25.123".into())], &[]);
    window.run(vec![key(e::Key::Enter)], &[json!({"op":"seek","ms":85123})]);
    window.click("+ New", &[op("new_scenario")]);
    window.click("Main", &[]);
    window.click("Other", &[json!({"op":"scenario","name":"Other"})]);
}

#[test]
fn narrow_popup_retimes_only_the_second_coincident_retry() {
    let mut window = Window::new(320.);
    window.click("Events", &[]);
    let output = window.run(vec![], &[]);
    let mut fields = output.shapes.iter().filter_map(|shape| match &shape.shape {
        e::Shape::Text(t) if t.galley.text() == "3750" => Some(t.visual_bounding_rect()),
        _ => None,
    });
    let first = fields.next().unwrap();
    let second = fields.next().unwrap();
    assert!(second.top() > first.bottom());
    window.run(click_at(second.center()), &[]);
    window.run(
        vec![
            key(e::Key::End),
            key(e::Key::Backspace),
            e::Event::Text("2".into()),
        ],
        &[],
    );
    window.run(
        vec![key(e::Key::Enter)],
        &[json!({"op":"retime_event","index":3,"ms":3752})],
    );
}

#[test]
fn narrow_controls_and_retry_marker() {
    let mut window = Window::new(320.);
    let marker = window
        .ctx
        .read_response(Id::new(("retry", 3_usize)))
        .unwrap()
        .rect;
    window.run(click_at(marker.center()), &[json!({"op":"seek","ms":3750})]);
    window.click("Timeline ▾", &[]);
    assert!(!window.expanded);
    window.click("More", &[]);
    window.click("+ New", &[op("new_scenario")]);
}

#[test]
fn narrow_scenario_and_speed_menus() {
    for (button, choice, cmd) in [
        ("Main", "Other", json!({"op":"scenario","name":"Other"})),
        ("1×", "0.5×", json!({"op":"speed","value":0.5})),
    ] {
        let mut window = Window::new(320.);
        window.click("More", &[]);
        window.click(button, &[]);
        window.click(choice, &[cmd]);
    }
}

#[test]
fn transport_uses_journey_end_and_individual_frames() {
    let mut window = Window::new(960.);
    for (icon, cmd) in [
        (Icon::Previous, op("restart")),
        (Icon::Next, json!({"op":"seek","ms":25500})),
        (Icon::Back, json!({"op":"step","frames":-1})),
        (Icon::Forward, json!({"op":"step","frames":1})),
        (Icon::Reverse, op("reverse")),
        (Icon::Loop, json!({"op":"loop","value":true})),
        (Icon::Play, op("play")),
    ] {
        let output = window.run(vec![], &[]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| {
                let e::Shape::Rect(rect) = &shape.shape else {
                    return None;
                };
                let center = rect.rect.center();
                (rect.brush.as_ref()?.uv == icon.uv() && shape.clip_rect.contains(center))
                    .then_some(center)
            })
            .unwrap();
        window.run(click_at(pos), &[cmd]);
    }
}

#[test]
fn fractional_event_commits_preserve_ties_and_seek_boundaries() -> std::io::Result<()> {
    use crate::backdrop::studio::{document::Document, transport::Clock};
    let mut doc = Document::simulator(None)?;
    doc.edit(0, &json!({"op":"new_scenario","name":"Fractional"}))?;
    for (action, ms) in [
        ("show_greeter", 1000.25),
        ("retry", 14000.75),
        ("retry", 14000.75),
    ] {
        doc.edit(0, &json!({"op":"record","action":action,"ms":ms}))?;
    }
    let mut window = Window::new(320.);
    window.status["events"] = doc.inspect(0)["events"].clone();
    window.click("Events", &[]);
    window.click("14000.75 ms   Retry", &[json!({"op":"seek","ms":14000.75})]);
    window.click("Retime", &[]);
    for field in ["14000.75", "1000.25"] {
        window.click(field, &[]);
        window.run(vec![key(e::Key::Enter)], &[]);
    }
    let mut clock = Clock::default();
    clock.sync(doc.draft());
    clock.seek(1000.1);
    assert_eq!(clock.status()["state"], "boot");
    clock.seek(1000.5);
    assert_eq!(clock.status()["state"], "greeter");

    window.click("1000.25", &[]);
    window.run(
        vec![
            key(e::Key::End),
            key(e::Key::Backspace),
            key(e::Key::Backspace),
            e::Event::Text("75".into()),
        ],
        &[],
    );
    let command = json!({"op":"retime_event","index":1,"ms":1000.75});
    window.click("Retime", std::slice::from_ref(&command));
    doc.edit(0, &command)?;
    clock.sync(doc.draft());
    clock.seek(1000.5);
    assert_eq!(clock.status()["state"], "boot");
    clock.seek(14000.75);
    assert_eq!(clock.status()["failures"], 2);
    Ok(())
}
