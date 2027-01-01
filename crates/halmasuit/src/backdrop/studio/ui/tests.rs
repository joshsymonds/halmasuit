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
fn reopening_a_project_preserves_window_artwork() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui::default();
    let draw = |ui: &mut Ui| {
        ctx.run_ui(RawInput::default(), |root| {
            let _ = ui.show(root, &[], &json!({"phase":"boot","ms":0}));
        })
        .textures_delta
    };
    let art = draw(&mut ui)
        .set
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| *id != TextureId::default())
        .collect::<Vec<_>>();
    assert_eq!(art.len(), 2);
    for _ in 0..3 {
        ui.reset_document();
        let delta = draw(&mut ui);
        assert!(delta.free.iter().all(|id| !art.contains(id)));
        assert!(delta.set.iter().all(|(id, _)| *id == TextureId::default()));
    }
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
    assert_two_heads(1600, 900, 16. / 9.);
}

#[test]
fn pending_widescreen_request_keeps_both_retained_portrait_heads_upright() {
    assert_two_heads(720, 960, 3. / 4.);
}

fn assert_two_heads(width: u16, height: u16, expected_aspect: f32) {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let textures = [TextureId::User(10), TextureId::User(11)];
    let mut ui = Ui {
        drawer: Some("Source"),
        ..Ui::default()
    };
    let status = json!({
        "active":"hanami","file":"main","files":["main"],
        "source_text":"void main() {}","width":1600,"height":900,
        "rendered_layout":{"width":width,"height":height,"heads":2}
    });
    let output = ctx.run_ui(RawInput::default(), |ctx| {
        assert_eq!(ui.show(ctx, &textures, &status), Vec::<Value>::new());
    });
    let heads: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            e::Shape::Mesh(mesh) if textures.contains(&mesh.texture_id) => {
                let bounds = mesh.calc_bounds();
                for uv in [
                    Pos2::ZERO,
                    e::pos2(1., 0.),
                    e::pos2(0., 1.),
                    e::pos2(1., 1.),
                ] {
                    let pos = bounds.lerp_inside(uv.to_vec2());
                    assert!(
                        mesh.vertices.iter().any(|v| v.pos == pos && v.uv == uv),
                        "missing head corner {pos:?} with UV {uv:?}"
                    );
                }
                Some((mesh.texture_id, bounds))
            }
            _ => None,
        })
        .collect();
    assert_eq!(heads.len(), 2);
    assert_eq!([heads[0].0, heads[1].0], textures);
    assert!(heads[0].1.right() <= heads[1].1.left());
    for (_, bounds) in heads {
        assert!((bounds.aspect_ratio() - expected_aspect).abs() < 0.001);
    }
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
        "active":"hexrain","revision":12,"manifest":manifest,"phase":"lock",
        "draft":{"controls":{"hexrain":{"phases":{"lock":{"stage":stage}}}}}
    });
    let paint = |ui: &mut Ui, events| {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 1200.))),
            ..Default::default()
        };
        ctx.run_ui(input, |ctx| {
            assert_eq!(ui.show(ctx, &[], &status), Vec::<Value>::new());
        })
    };
    paint(&mut ui, vec![]);
    let collapsed = paint(&mut ui, vec![]);
    let count = manifest["controls"].as_object().unwrap().len();
    let toggle = text_center(&collapsed, &format!("Shader parameters · {count}"));
    paint(&mut ui, click_at(toggle));
    for scope in [None, Some(4)] {
        ui.scope = scope;
        let painted = paint(&mut ui, vec![]);
        text_center(&painted, "Preset +");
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
    let mut visible = output.shapes.iter().filter_map(|shape| match &shape.shape {
        e::Shape::Text(t) if shape.clip_rect.contains_rect(t.visual_bounding_rect()) => {
            Some(t.galley.text().trim())
        }
        _ => None,
    });
    let value = stage["value"].to_string();
    let preset = manifest["controls"]["stage"]["phaseDefaults"]["lock"].to_string();
    assert!(
        visible.clone().any(|text| text == value),
        "Stage editor lost precision"
    );
    assert!(
        visible.any(|text| {
            let mut tokens = text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '-'));
            tokens.clone().any(|t| t == preset) && tokens.any(|t| t == value)
        }),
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
            "op":"set","revision":12,"key":"stage","phase":"lock","value":1.23456,"easing":"smoothstep"
        })]
    );
}

pub(super) fn click_at(pos: Pos2) -> Vec<Event> {
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), button(true), button(false)]
}

pub(super) fn text_center(output: &e::FullOutput, text: &str) -> Pos2 {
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

fn editor(
    drawer: Option<&'static str>,
) -> impl FnMut(&Value, Vec<Event>) -> (e::FullOutput, Vec<Value>) {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui {
        drawer,
        ..Ui::default()
    };
    move |status: &Value, events| {
        let mut commands = vec![];
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 1100.))),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |root| {
            commands = ui.show(root, &[], status);
        });
        (output, commands)
    }
}

fn step_with_edit(status: &Value, edit: impl FnOnce(&e::FullOutput) -> Vec<Event>) -> Value {
    step_in_drawer(status, None, edit)
}

fn step_in_drawer(
    status: &Value,
    drawer: Option<&'static str>,
    edit: impl FnOnce(&e::FullOutput) -> Vec<Event>,
) -> Value {
    let mut draw = editor(drawer);
    draw(status, vec![]);
    let (output, idle) = draw(status, vec![]);
    assert_eq!(idle, Vec::<Value>::new());
    if status["manifest"]["controls"].is_object() {
        let toggle = text_center(&output, "Shader parameters · 1");
        assert_eq!(draw(status, click_at(toggle)).1, Vec::<Value>::new());
    }
    let (output, idle) = draw(status, vec![]);
    assert_eq!(idle, Vec::<Value>::new());
    let mut events = edit(&output);
    events.push(Event::Key {
        key: Key::ArrowRight,
        pressed: true,
        repeat: false,
        physical_key: None,
        modifiers: Modifiers::NONE,
    });
    let (_, mut commands) = draw(status, events);
    assert_eq!(commands.len(), 2, "{commands:?}");
    assert_eq!(commands[0], json!({"op":"step","frames":1}));
    let mut clock = super::super::transport::Clock::default();
    clock.seek(status["ms"].as_f64().unwrap());
    assert_eq!(PHASES[clock.index()], "desktop");
    clock.apply(&commands[0], 120).unwrap();
    assert_eq!(PHASES[clock.index()], "lock");

    // A held slider must not continue dragging the same key on the new asset.
    let mut next = status.clone();
    next["phase"] = json!("lock");
    next["active"] = json!("b");
    next["ms"] = json!(clock.ms);
    next["revision"] = json!(18);
    assert_eq!(draw(&next, vec![]).1, Vec::<Value>::new());
    commands.remove(1)
}

#[test]
fn inspector_edits_keep_the_pre_step_revision() {
    // At 120 Hz a single step crosses from Desktop to Lock before dispatching the edit.
    let mut status = boundary_status();
    status["manifest"] = json!({"controls":{"count":{"type":"integer","label":"Count",
            "min":0,"max":10,"step":1,"default":2,"animatable":false,"phaseDefaults":{}}}});
    let set = step_with_edit(&status, |output| {
        let label = text_center(output, "Count");
        let mut style = e::Style::default();
        chrome::style(&mut style);
        let width = style.spacing.slider_width;
        let rail = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                e::Shape::Rect(r)
                    if r.rect.top() > label.y
                        && r.rect.x_range().contains(label.x)
                        && (r.rect.width() - width).abs() < 1. =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("count slider");
        let mut press = click_at(rail.right_center() - vec2(2., 0.));
        press.pop();
        press
    });
    assert_eq!(
        set,
        json!({"op":"set","key":"count","value":10,"revision":17})
    );

    status["draft"]["controls"]["a"]["base"]["count"] = json!(5);
    let reset = step_with_edit(&status, |output| click_at(text_center(output, "Reset")));
    assert_eq!(reset, json!({"op":"reset","key":"count","revision":17}));

    status["manifest"] = Value::Null;
    for (i, id) in [(3, "a"), (4, "b")] {
        status["draft"]["phases"][i]["type"] = json!("video");
        status["draft"]["assets"][id]["type"] = json!("video");
    }
    let clip = step_with_edit(&status, |output| click_at(text_center(output, "Loop clip")));
    assert_eq!(clip, json!({"op":"video","loop":false,"revision":17}));
}

fn boundary_status() -> Value {
    json!({
        "revision":17,"phase":"desktop","ms":12999,"hz":120,"playing":false,"active":"a",
        "source_text":"float old;","file":"main","files":["main"],
        "draft":{"phases":[null,null,null,
            {"type":"shader","source":"a","ms":800},{"type":"shader","source":"b","ms":900}],
            "assets":{"a":{"type":"shader"},"b":{"type":"shader"}}}
    })
}

#[test]
fn import_stays_on_the_displayed_cue_when_stepping() {
    let command = step_in_drawer(&boundary_status(), Some("Open asset"), |frame| {
        click_at(text_center(frame, "Import"))
    });
    assert_eq!(command["op"], "import");
    assert_eq!(command["phase"], "desktop");
    assert_eq!(command["revision"], 17);
}

#[test]
fn reload_checks_the_source_drawer_revision_when_stepping() {
    let command = step_in_drawer(&boundary_status(), Some("Source"), |frame| {
        click_at(text_center(frame, "Reload from disk"))
    });
    assert_eq!(command, json!({"op":"reload","revision":17}));
}

#[test]
fn held_duration_drag_cannot_move_into_the_next_cue() {
    let mut draw = editor(None);
    let mut status = boundary_status();
    draw(&status, vec![]);
    let pos = text_center(&draw(&status, vec![]).0, "800");
    let mut down = click_at(pos);
    down.pop();
    draw(&status, down);
    let moved = |dx| vec![Event::PointerMoved(pos + vec2(dx, 0.))];
    let (_, edit) = draw(&status, moved(18.));
    assert_eq!(edit.len(), 1);
    assert_eq!(edit[0]["phase"], "desktop");
    assert_eq!(edit[0]["op"], "assign");
    assert!(edit[0]["ms"].as_u64().unwrap() > 800);
    status["phase"] = json!("lock");
    status["active"] = json!("b");
    status["ms"] = json!(13001);
    status["revision"] = json!(18);
    assert_eq!(draw(&status, moved(35.)).1, Vec::<Value>::new());
}

#[test]
fn retimed_bars_follow_cue_positions_and_drag_once() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui::default();
    for _ in 0..3 {
        run(&ctx, &mut ui, vec![]);
    }
    let ruler = ctx.read_response(Id::new("storyboard")).unwrap().rect;
    let bar = |i: usize| ctx.read_response(Id::new(("cue-bar", i))).unwrap().rect;
    for (i, seconds) in [0., 3., 5., 8., 13., 16., 19.5].into_iter().enumerate() {
        assert!((bar(i).left() - ruler.left() - ruler.width() * seconds / 24.).abs() < 3.);
        assert_eq!(
            run(&ctx, &mut ui, click_at(bar(i).center())),
            [json!({"op":"cue","phase":PHASES[i]})]
        );
    }
    let pos = ctx
        .read_response(Id::new(("cue-edge", 2_usize)))
        .unwrap()
        .rect
        .center();
    let dest = pos + vec2(ruler.width() / 24., 0.);
    let mut press = click_at(pos);
    press.pop();
    run(&ctx, &mut ui, press);
    assert_eq!(
        run(&ctx, &mut ui, vec![Event::PointerMoved(dest)]),
        Vec::<Value>::new()
    );
    let release = click_at(dest).pop().unwrap();
    assert_eq!(
        run(&ctx, &mut ui, vec![release]),
        [json!({"op":"retime","phase":"greeter","ms":6000})]
    );
}

#[test]
fn simulated_retry_is_reversible_and_never_requests_text_input() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui::default();
    let mut s = json!({"phase":"luks","rendered_layout":{"width":800,"height":450},
        "draft":{"phases":[{},{"start_ms":3500,"chrome":"failure"}]}});
    for (ms, failed) in [(4249, false), (4250, true), (4600, true), (3900, false)] {
        s["ms"] = json!(ms);
        let output = ctx.run_ui(RawInput::default(), |root| {
            ui.show(root, &[TextureId::User(1)], &s);
        });
        assert!(output.shapes.iter().any(
            |shape| matches!(&shape.shape,e::Shape::Text(t) if t.galley.text()=="Unlock disk")
        ));
        assert_eq!(output.shapes.iter().any(|shape|matches!(&shape.shape,e::Shape::Text(t) if t.galley.text()=="Unlock failed. Try again.")),failed);
        assert!(!ctx.egui_wants_keyboard_input());
    }
}

fn simulated_status() -> Value {
    json!({"state":"locked","phase":"lock","prompt":"unlock","session":2,
        "failures":2,"actions":["retry","unlock","logout","shutdown"],
        "chrome_visible":true,"ms":17500,"end_ms":25500,"event_index":1,
        "events":[{"action":"lock","phase":"lock","ms":14000},{"action":"retry","phase":"lock","ms":17250}],
        "transitions":[[[14000,15000]],[]],"scenario":"Main","scenarios":["Main"]})
}

fn visible(output: &e::FullOutput, label: &str) -> bool {
    output.shapes.iter().any(|shape| {
        matches!(&shape.shape, e::Shape::Text(t)
        if t.galley.text()==label && shape.clip_rect.contains_rect(t.visual_bounding_rect()))
    })
}

#[test]
fn simulator_clicks_and_chrome() {
    for size in [
        vec2(1280., 800.),
        vec2(960., 1420.),
        vec2(640., 480.),
        vec2(420., 480.),
    ] {
        let ctx = Context::default();
        ctx.set_fonts(super::super::fonts::load().unwrap());
        let mut ui = Ui::default();
        let mut draw = |s: &Value, events| {
            let mut commands = vec![];
            let output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |root| {
                    commands = ui.show(root, &[TextureId::User(1)], s);
                },
            );
            (output, commands)
        };
        let mut s = simulated_status();
        draw(&s, vec![]);
        let (mut output, _) = draw(&s, vec![]);
        for label in [
            "Hide chrome",
            "Session locked",
            "Attempt 2 failed · Try again",
            "Lifecycle",
        ] {
            assert!(visible(&output, label), "{size:?} missing {label}");
        }
        for label in ["Files", "Notes"] {
            assert!(
                !visible(&output, label),
                "{size:?} leaked {label} under lock"
            );
        }
        assert!(!ctx.egui_wants_keyboard_input());
        assert_eq!(
            draw(&s, click_at(text_center(&output, "Hide chrome"))).1,
            [json!({"op":"toggle_chrome","value":false})]
        );
        s["chrome_visible"] = json!(false);
        output = draw(&s, vec![]).0;
        assert!(visible(&output, "Show chrome"));
        for label in ["Session locked", "Files", "Notes"] {
            assert!(!visible(&output, label));
        }
        assert_eq!(
            draw(&s, click_at(text_center(&output, "Show chrome"))).1,
            [json!({"op":"toggle_chrome","value":true})]
        );
        if size.x < 850. {
            draw(&s, click_at(text_center(&output, "Actions")));
            draw(&s, vec![]);
            output = draw(&s, vec![]).0;
        }
        assert!(!visible(&output, "Sign in"));
        for label in ["Unlock", "Simulate failure", "Sign out", "Shut down"] {
            assert!(visible(&output, label), "{size:?} missing {label}");
        }
        for (button, action) in [
            ("Simulate failure", "retry"),
            ("Unlock", "unlock"),
            ("Sign out", "logout"),
            ("Shut down", "shutdown"),
        ] {
            assert_eq!(
                draw(&s, click_at(text_center(&output, button))).1,
                [json!({"op":"record","action":action})]
            );
        }
    }
}

#[test]
fn simulator_shows_only_the_current_phase_chrome_when_scrubbing() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui::default();
    let mut draw = |s: &Value| {
        ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                ..Default::default()
            },
            |root| {
                assert_eq!(ui.show(root, &[TextureId::User(1)], s), Vec::<Value>::new());
            },
        )
    };
    let mut doc = super::super::document::Document::simulator(None).unwrap();
    for (ms, action) in [(20000, "logout"), (21000, "login"), (23000, "shutdown")] {
        doc.edit(0, &json!({"op":"record","ms":ms,"action":action}))
            .unwrap();
    }
    let mut clock = super::super::transport::Clock::default();
    clock.sync(doc.draft());
    for (ms, phase) in [
        (0., "boot"),
        (2999., "boot"),
        (3000., "luks"),
        (5000., "greeter"),
        (9000., "desktop"),
        (14000., "lock"),
        (18500., "unlock"),
        (20000., "greeter"),
        (21000., "desktop"),
        (23000., "shutdown"),
        (24799., "shutdown"),
        (24800., "shutdown"),
        (22999., "desktop"),
        (18500., "unlock"),
        (14000., "lock"),
        (13999., "desktop"),
    ] {
        clock.seek(ms);
        let mut status = clock.status();
        super::super::journey::describe(doc.draft(), &mut status);
        assert_eq!(status["phase"], phase, "{ms}");
        let output = draw(&status);
        let prompt = matches!(phase, "luks" | "greeter" | "lock");
        let desktop = phase == "desktop";
        for (label, expected) in [
            ("Hide chrome", prompt || desktop),
            ("SIMULATED PROMPT", prompt),
            ("Studio guest", phase == "greeter"),
            ("Session locked", phase == "lock"),
            ("Files", desktop),
            ("Notes", desktop),
            ("Simulation · Starting", false),
            ("Simulation · Shutting down", false),
        ] {
            assert_eq!(
                visible(&output, label),
                expected,
                "{phase} at {ms}: {label}"
            );
        }
        if matches!(phase, "desktop" | "lock" | "unlock") {
            let session = if ms < 21000. { 1 } else { 2 };
            let label = format!("Desktop {session}");
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, e::Shape::Text(t)
                if t.galley.text().contains(&label) && shape.clip_rect.contains_rect(t.visual_bounding_rect()))));
        }
    }
}

#[test]
fn simulator_respects_imported_chrome_per_visit() {
    use super::super::{document::Document, transport::Clock};
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut ui = Ui::default();
    let mut draw = |s: &Value| {
        ctx.run_ui(RawInput::default(), |root| {
            ui.show(root, &[TextureId::User(1)], s);
        })
    };
    let mut doc = Document::open(None).unwrap();
    let snapshot = |doc: &Document, ms| {
        let mut clock = Clock::default();
        clock.sync(doc.draft());
        clock.seek(ms);
        let mut s = doc.inspect(clock.index());
        s.as_object_mut()
            .unwrap()
            .extend(clock.status().as_object().unwrap().clone());
        s
    };
    for phase in ["boot", "desktop", "unlock", "shutdown"] {
        doc.edit(0, &json!({"op":"chrome","phase":phase,"mode":"on"}))
            .unwrap();
    }
    assert!(visible(&draw(&snapshot(&doc, 10000.)), "Files"));
    for ms in [0., 16000., 19500.] {
        let output = draw(&snapshot(&doc, ms));
        for label in [
            "Files",
            "Simulation · Starting",
            "Simulation · Shutting down",
        ] {
            assert!(!visible(&output, label), "{ms}: {label}");
        }
    }
    for (phase, mode) in [("greeter", "on"), ("lock", "on"), ("greeter", "off")] {
        doc.edit(2, &json!({"op":"chrome","phase":phase,"mode":mode}))
            .unwrap();
    }
    assert!(!visible(&draw(&snapshot(&doc, 7000.)), "Studio guest"));
    assert!(visible(&draw(&snapshot(&doc, 14500.)), "Session locked"));
    doc.edit(
        2,
        &json!({"op":"chrome","phase":"greeter","mode":"failure"}),
    )
    .unwrap();
    assert!(visible(
        &draw(&snapshot(&doc, 7000.)),
        "Sign-in failed. Try again."
    ));
    doc.edit(2, &json!({"op":"new_scenario"})).unwrap();
    doc.edit(0, &json!({"op":"scenario","name":"Main"}))
        .unwrap();
    assert!(visible(
        &draw(&snapshot(&doc, 7000.)),
        "Sign-in failed. Try again."
    ));
    let chrome = |mode| json!({"op":"chrome","phase":"lock","mode":mode});
    doc.edit(4, &chrome("off")).unwrap();
    assert!(!visible(&draw(&snapshot(&doc, 14500.)), "Session locked"));
    doc.edit(4, &chrome("failure")).unwrap();
    let failed = "Unlock failed. Try again.";
    assert!(visible(&draw(&snapshot(&doc, 14500.)), failed));
    doc.edit(3, &json!({"op":"record","ms":12000,"action":"lock"}))
        .unwrap();
    let native = draw(&snapshot(&doc, 14500.));
    assert!(visible(&native, "Session locked"));
    assert!(!visible(&native, failed));
    doc.edit(4, &json!({"op":"scenario","name":"Main"}))
        .unwrap();
    assert!(visible(&draw(&snapshot(&doc, 14500.)), failed));
    doc.edit(4, &json!({"op":"retime_event","index":5,"ms":18000}))
        .unwrap();
    for (ms, expected) in [(15499., false), (15500., true), (15499., false)] {
        let output = draw(&snapshot(&doc, ms));
        assert!(visible(&output, "Session locked"));
        assert_eq!(visible(&output, failed), expected);
    }
    let mut s = snapshot(&doc, 15500.);
    s["chrome_visible"] = json!(false);
    assert!(!visible(&draw(&s), "Session locked"));
}

#[test]
fn simulator_exposes_phase_controls_only_for_imported_cues() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    ctx.global_style_mut(chrome::style);
    let draw = |s: &Value, events| {
        let mut out = vec![];
        let output = ctx.run_ui(
            RawInput {
                events,
                ..Default::default()
            },
            |root| {
                mock::controls(root, s, &mut out);
            },
        );
        (output, out)
    };
    let mut s = simulated_status();
    s["legacy_cue"] = json!(true);
    draw(&s, vec![]);
    let output = draw(&s, vec![]).0;
    assert_eq!(
        draw(&s, click_at(text_center(&output, "+ Add chrome"))).1,
        [json!({"op":"chrome","phase":"lock","mode":"on"})]
    );
    assert_eq!(
        draw(&s, click_at(text_center(&output, "Simulate failure"))).1,
        [
            json!({"op":"chrome","phase":"lock","mode":"failure"}),
            json!({"op":"audition","retry":true})
        ]
    );
    for phase in ["boot", "unlock", "shutdown"] {
        s["phase"] = json!(phase);
        assert!(!visible(&draw(&s, vec![]).0, "+ Add chrome"), "{phase}");
    }
    s["phase"] = json!("lock");
    s["legacy_cue"] = json!(false);
    assert!(!visible(&draw(&s, vec![]).0, "+ Add chrome"));
}

#[test]
fn simulator_prompt_fields_and_arrows_never_accept_input() {
    let ctx = Context::default();
    ctx.set_fonts(super::super::fonts::load().unwrap());
    let mut legacy = super::super::document::Document::open(None).unwrap();
    legacy
        .edit(2, &json!({"op":"chrome","phase":"greeter","mode":"on"}))
        .unwrap();
    let native = super::super::document::Document::simulator(None).unwrap();
    for (doc, ms, subtitle, size) in [
        (&native, 3100., "Encrypted volume", vec2(1280., 800.)),
        (&native, 3900., "Encrypted volume", vec2(960., 1420.)),
        (&native, 8500., "Studio guest", vec2(640., 480.)),
        (&native, 15000., "Session locked", vec2(420., 480.)),
        (&native, 17500., "Session locked", vec2(1280., 800.)),
        (&legacy, 7000., "Studio guest", vec2(1280., 800.)),
    ] {
        let mut ui = Ui::default();
        let mut clock = super::super::transport::Clock::default();
        clock.sync(doc.draft());
        clock.seek(ms);
        let mut s = doc.inspect(clock.index());
        s.as_object_mut()
            .unwrap()
            .extend(clock.status().as_object().unwrap().clone());
        let mut draw = |events| {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |root| {
                    assert_eq!(
                        ui.show(root, &[TextureId::User(1)], &s),
                        Vec::<Value>::new()
                    );
                },
            )
        };
        draw(vec![]);
        let output = draw(vec![]);
        assert!(visible(&output, subtitle));
        let dots: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                e::Shape::Circle(c) if c.fill == INK => Some(c.center),
                _ => None,
            })
            .collect();
        assert_eq!(dots.len(), 8);
        let arrow = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                e::Shape::Circle(c)
                    if matches!(c.fill, GOLD | mock::ERROR)
                        && (c.center.y - dots[0].y).abs() < 0.1 =>
                {
                    Some(c.center)
                }
                _ => None,
            })
            .expect("simulated submit button");
        for pos in [dots[3], arrow] {
            draw(click_at(pos));
            assert!(!ctx.egui_wants_keyboard_input());
            let typed = draw(vec![Event::Text("test input".into())]);
            assert!(!visible(&typed, "test input"));
            assert!(!ctx.egui_wants_keyboard_input());
        }
    }
}
