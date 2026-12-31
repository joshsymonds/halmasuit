use super::*;
use egui::{Event, Modifiers, PointerButton, RawInput};

fn run(ctx: &Context, ui: &mut Ui, events: Vec<Event>) -> Vec<Value> {
    let mut commands = vec![];
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1180., 730.))),
        events,
        ..Default::default()
    };
    let status = json!({
        "phase":"boot","ms":0,"playing":false,
        "draft":{"phases":[{"cue":"Boot","type":"shader","source":"hexrain","effect":"auto","ms":800}]}
    });
    let _ = ctx.run_ui(input, |ctx| {
        commands = ui.show(ctx, &[], &status);
    });
    commands
}

#[test]
fn scaled_scrubbing_and_shortcuts() {
    for scale in [1., 2.] {
        let ctx = Context::default();
        ctx.set_fonts(super::super::fonts::load().unwrap());
        ctx.set_pixels_per_point(scale);
        let mut ui = Ui::default();
        // Let egui settle the dock sizes and publish the previous frame’s hit regions.
        for _ in 0..3 {
            run(&ctx, &mut ui, vec![]);
        }
        assert!((ctx.pixels_per_point() - scale).abs() < f32::EPSILON);
        let rect = ctx.read_response(Id::new("storyboard")).unwrap().rect;
        let commands = run(&ctx, &mut ui, click_at(rect.center()));
        assert_eq!(commands, [json!({"op":"seek","ms":12000})]);
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(
            run(&ctx, &mut ui, vec![key(Key::Space)]),
            [json!({"op":"play"})]
        );
        run(&ctx, &mut ui, vec![key(Key::Slash)]);
        assert_eq!(
            run(&ctx, &mut ui, vec![key(Key::J), Event::Text("j".into())]),
            Vec::<Value>::new()
        );
        assert_eq!(ui.line, "j");
    }
}

#[test]
fn two_heads_use_distinct_textures() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let textures = [TextureId::User(10), TextureId::User(11)];
    let mut ui = Ui {
        drawer: Some("Source"),
        ..Ui::default()
    };
    let status = json!({
        "active":"hanami","file":"main","files":["main"],
        "source_text":"void main() {}","width":1600,"height":900
    });
    let output = ctx.run_ui(RawInput::default(), |ctx| {
        assert_eq!(ui.show(ctx, &textures, &status), Vec::<Value>::new());
    });
    let heads: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            e::Shape::Mesh(mesh) if textures.contains(&mesh.texture_id) => {
                Some((mesh.texture_id, mesh.calc_bounds()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(heads.len(), 2);
    assert_eq!([heads[0].0, heads[1].0], textures);
    assert!(heads[0].1.right() <= heads[1].1.left());
    assert!((heads[0].1.aspect_ratio() - 16. / 9.).abs() < 0.001);
}

#[test]
fn painting_manifest_never_quantizes_presets() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui::default();
    let manifest: Value =
        serde_json::from_str(include_str!("../../../../../../hexrain/controls.json")).unwrap();
    let stage = json!({
        "value":1.23456,"duration_ms":987,"delay_ms":65,"easing":"linear"
    });
    let status = json!({
        "active":"hexrain","manifest":manifest,"phase":"lock",
        "draft":{"controls":{"hexrain":{"phases":{"lock":{"stage":stage}}}}}
    });
    for scope in [None, Some(4)] {
        ui.scope = scope;
        let _ = ctx.run_ui(RawInput::default(), |ctx| {
            assert_eq!(ui.show(ctx, &[], &status), Vec::<Value>::new());
        });
    }

    ui.query = "stage".into();
    let mut draw = |events| {
        let mut commands = vec![];
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 1000.))),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ctx| {
            commands = ui.show(ctx, &[], &status);
        });
        (output, commands)
    };
    let (output, commands) = draw(vec![]);
    assert_eq!(commands, Vec::<Value>::new());
    let visible = |expected: &str| {
        output.shapes.iter().any(|shape| {
            matches!(&shape.shape, e::Shape::Text(t)
                if t.galley.text().trim() == expected
                    && shape.clip_rect.contains_rect(t.visual_bounding_rect()))
        })
    };
    assert!(visible("1.23456"), "Stage editor lost precision");
    assert!(
        visible("float  ·  default 2  ·  1.23456"),
        "Stage summary lost precision"
    );

    let (_, commands) = draw(click_at(text_center(&output, "linear")));
    assert_eq!(commands, Vec::<Value>::new());
    let (menu, commands) = draw(vec![]);
    assert_eq!(commands, Vec::<Value>::new());
    let (_, commands) = draw(click_at(text_center(&menu, "smoothstep")));
    assert_eq!(
        commands,
        [json!({
            "op":"set","key":"stage","phase":"lock","value":1.23456,"easing":"smoothstep"
        })]
    );
}

fn click_at(pos: Pos2) -> Vec<Event> {
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), button(true), button(false)]
}

fn text_center(output: &e::FullOutput, text: &str) -> Pos2 {
    output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            e::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("Missing {text}"))
}

#[test]
fn pointer_keyboard_transport_parity() {
    for scale in [1., 2.] {
        let ctx = Context::default();
        ctx.set_fonts(super::super::fonts::load().unwrap());
        ctx.set_pixels_per_point(scale);
        let mut ui = Ui::default();
        let mut draw = |events| {
            let mut commands = vec![];
            let input = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ctx| {
                commands = ui.show(ctx, &[], &json!({"phase":"desktop","ms":8500}));
            });
            (output, commands)
        };
        for (icon, key, expected) in [
            (Icon::Play, Key::Space, op("play")),
            (Icon::Reverse, Key::J, op("reverse")),
            (Icon::Back, Key::ArrowLeft, json!({"op":"step","frames":-1})),
            (
                Icon::Forward,
                Key::ArrowRight,
                json!({"op":"step","frames":1}),
            ),
        ] {
            draw(vec![]);
            let (output, _) = draw(vec![]);
            // Click the rendered icon, including the circular play control.
            let target = output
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
                .unwrap_or_else(|| panic!("Missing visible icon for {key:?} at {scale}×"));
            let (_, pointer) = draw(click_at(target));
            let (_, keyboard) = draw(vec![Event::Key {
                key,
                pressed: true,
                repeat: false,
                physical_key: None,
                modifiers: Modifiers::NONE,
            }]);
            assert_eq!(pointer, [expected], "{key:?} at {scale}×");
            assert_eq!(pointer, keyboard);
        }
    }
}

#[test]
fn source_is_local_until_applied() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui {
        drawer: Some("Source"),
        ..Ui::default()
    };
    let status = json!({
        "active":"hanami","file":"main","files":["main"],"source_text":"uniform"
    });
    let mut draw = |events| {
        let mut commands = vec![];
        let output = ctx.run_ui(
            RawInput {
                events,
                time: Some(5.),
                ..Default::default()
            },
            |ctx| {
                commands = ui.show(ctx, &[], &status);
            },
        );
        (output, commands)
    };
    draw(vec![]);
    let (output, _) = draw(vec![]);
    let pos = text_center(&output, "uniform");
    draw(click_at(pos));
    let (output, edits) = draw(vec![Event::Text("X".into())]);
    assert_eq!(edits, Vec::<Value>::new());
    let (_, apply) = draw(click_at(text_center(&output, "Apply source")));
    assert_eq!(apply.len(), 1);
    assert_eq!(apply[0]["op"], "source");
    assert_eq!(apply[0]["file"], "main");
    assert!(string(&apply[0]["text"]).contains('X'));
}
