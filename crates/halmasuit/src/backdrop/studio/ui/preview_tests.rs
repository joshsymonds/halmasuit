use super::{
    tests::{click_at, text_center},
    *,
};
use crate::backdrop::studio::{document::Document, transport::Clock};

fn snapshot(doc: &Document) -> Value {
    let mut clock = Clock::default();
    clock.sync(doc.draft());
    let mut s = doc.inspect(clock.index());
    s.as_object_mut()
        .unwrap()
        .extend(clock.status().as_object().unwrap().clone());
    s["revision"] = json!(17);
    s["rendered_layout"] = json!({"heads":1,"width":960,"height":540});
    s
}

fn has_texture(output: &e::FullOutput, id: u64) -> bool {
    output
        .shapes
        .iter()
        .any(|s| matches!(&s.shape, e::Shape::Mesh(mesh) if mesh.texture_id == TextureId::User(id)))
}

#[test]
fn visible_preview_uses_its_own_texture_even_on_switch() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui {
        editing: true,
        ..Ui::default()
    };
    let s = snapshot(&Document::simulator(None).unwrap());
    let draw = |ui: &mut Ui, width, full, events| {
        let mut input = e::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 970.))),
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&e::ViewportId::ROOT)
            .unwrap()
            .fullscreen = Some(full);
        ctx.run_ui(input, |root| {
            ui.show(root, &[TextureId::User(1), TextureId::User(2)], &s);
        })
    };
    draw(&mut ui, 1440., false, vec![]);
    let inspector = draw(&mut ui, 1440., false, vec![]);
    assert!(ui.selection().is_some());
    assert!(has_texture(&inspector, 2) && !has_texture(&inspector, 1));
    let fullscreen = draw(&mut ui, 1440., true, vec![]);
    assert!(ui.selection().is_none());
    assert!(has_texture(&fullscreen, 1) && !has_texture(&fullscreen, 2));
    draw(&mut ui, 640., false, vec![]);
    assert!(ui.selection().is_none());
    let map = draw(&mut ui, 1024., false, vec![]);
    draw(
        &mut ui,
        1024.,
        false,
        click_at(text_center(&map, "Scenario")),
    );
    assert!(ui.lifecycle.scenario_open && ui.selection().is_none());
    let editor = draw(&mut ui, 1440., false, vec![]);
    let simulator = draw(
        &mut ui,
        1440.,
        false,
        click_at(text_center(&editor, "Simulator")),
    );
    assert!(!ui.editing);
    assert!(has_texture(&simulator, 1) && !has_texture(&simulator, 2));
}

#[test]
fn simultaneous_step_does_not_retarget_a_record_click() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let s = snapshot(&Document::simulator(None).unwrap());
    for editing in [false, true] {
        let mut ui = Ui {
            editing,
            ..Ui::default()
        };
        let mut draw = |events| {
            let mut commands = Vec::new();
            let output = ctx.run_ui(
                e::RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1450., 960.))),
                    ..Default::default()
                },
                |root| commands = ui.show(root, &[], &s),
            );
            (output, commands)
        };
        draw(vec![]);
        let (idle, _) = draw(vec![]);
        let mut events = click_at(text_center(&idle, "Simulate failure"));
        events.push(e::Event::Key {
            key: Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: e::Modifiers::NONE,
        });
        let (_, cmds) = draw(events);
        assert_eq!(cmds[0]["op"], "step");
        assert_eq!(cmds[1]["op"], "record");
        assert_eq!(cmds[1]["revision"], 17);
    }
}

#[test]
fn explicit_prompt_ramp_is_editable_and_resettable() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut doc = Document::simulator(None).unwrap();
    doc.edit(
        1,
        &json!({"op":"turn","phase":"luks","ms":490,"easing":"smoothstep"}),
    )
    .unwrap();
    let s = snapshot(&doc);
    let draw = |events| {
        let mut commands = vec![];
        let out = ctx.run_ui(
            e::RawInput {
                events,
                ..Default::default()
            },
            |root| {
                lifecycle::fields::transition(root, &s, 1, &mut commands);
            },
        );
        (out, commands)
    };
    draw(vec![]);
    let (out, _) = draw(vec![]);
    text_center(&out, "Easing");
    let (_, commands) = draw(click_at(text_center(&out, "Remove override")));
    assert_eq!(commands, [json!({"op":"turn","phase":"luks","ms":null})]);
}

impl Ui {
    pub(in super::super) fn open_lifecycle(&mut self, s: &Value) {
        let ctx = Context::default();
        ctx.set_fonts(super::super::fonts::load().unwrap());
        let mut draw = |events| {
            ctx.run_ui(
                e::RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1450., 960.))),
                    ..Default::default()
                },
                |root| assert_eq!(self.show(root, &[], s), Vec::<Value>::new()),
            )
        };
        draw(vec![]);
        let idle = draw(vec![]);
        draw(click_at(text_center(&idle, "Lifecycle")));
    }
}
