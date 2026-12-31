use super::super::tests::{click_at, text_center};
use super::*;

fn frame(
    ctx: &e::Context,
    editor: &mut Editor,
    size: e::Vec2,
    events: Vec<e::Event>,
) -> (e::FullOutput, Vec<Value>) {
    let input = e::RawInput {
        screen_rect: Some(e::Rect::from_min_size(e::Pos2::ZERO, size)),
        events,
        ..Default::default()
    };
    let mut out = vec![];
    let status = json!({"draft":{"phases":vec![json!({"type":"shader","source":"hexrain"});7],"journeys":{}},"export_errors":["Shared timing mismatch"]});
    let output = ctx.run_ui(input, |ui| editor.show(ui, &status, &mut out));
    (output, out)
}

#[test]
fn resume_opens_transition_without_seeking() {
    let ctx = e::Context::default();
    ctx.set_fonts(super::super::super::fonts::load().unwrap());
    let mut editor = Editor::default();
    let size = e::vec2(600., 400.);
    frame(&ctx, &mut editor, size, vec![]);
    let (_, out) = frame(&ctx, &mut editor, size, click_at(e::pos2(408., 316.)));
    assert_eq!(out, [] as [Value; 0]);
    assert_eq!(editor.row, 5);
    let (panel, _) = frame(&ctx, &mut editor, size, vec![]);
    text_center(&panel, "Locked → Desktop");
    text_center(&panel, "halmasuit.visual.desktop");
    let (_, out) = frame(
        &ctx,
        &mut editor,
        size,
        click_at(text_center(&panel, "Linear ramp")),
    );
    assert_eq!(out, [json!({"op":"turn","phase":"unlock","ms":3000})]);
    let (_, out) = frame(
        &ctx,
        &mut editor,
        size,
        click_at(text_center(&panel, "←  Close")),
    );
    assert_eq!(out, [] as [Value; 0]);
    assert!(!editor.open);
}

#[test]
fn all_routes_and_cards_are_reachable() {
    for size in [vec2(390., 280.), vec2(1220., 300.), vec2(1250., 650.)] {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let mut editor = Editor::default();
        for (label, from, row) in [
            ("Boot", None, 0),
            ("LUKS", None, 1),
            ("Greeter", None, 2),
            ("Desktop", None, 3),
            ("Locked", None, 4),
            ("Shutdown", None, 6),
            ("Skip disk", Some(0), 2),
            ("Prompt", Some(0), 1),
            ("Decrypt", Some(1), 2),
            ("Sign in", Some(2), 3),
            ("Sign out", Some(3), 2),
            ("Lock", Some(3), 4),
            ("Resume", Some(4), 5),
            ("Power off", Some(4), 6),
            ("Shut down", Some(3), 6),
        ] {
            editor.open = false;
            let (map, _) = frame(&ctx, &mut editor, size, vec![]);
            let pos = text_center(&map, label);
            assert!(Rect::from_min_size(e::Pos2::ZERO, size).contains(pos));
            let (_, out) = frame(&ctx, &mut editor, size, click_at(pos));
            assert_eq!(out, [] as [Value; 0]);
            assert_eq!(
                (editor.from, editor.row),
                (from, row),
                "{label} at {size:?}"
            );
        }
    }
}

#[test]
fn desktop_entry_and_resume_have_distinct_edit_keys() {
    let ctx = e::Context::default();
    ctx.set_fonts(super::super::super::fonts::load().unwrap());
    let mut editor = Editor::default();
    let size = vec2(1200., 700.);
    let (map, _) = frame(&ctx, &mut editor, size, vec![]);
    text_center(&map, "State backdrop");
    text_center(&map, "Shared timing mismatch");
    frame(
        &ctx,
        &mut editor,
        size,
        click_at(text_center(&map, "Sign in")),
    );
    let (panel, _) = frame(&ctx, &mut editor, size, vec![]);
    text_center(&panel, "Greeter → Desktop");
    text_center(&panel, "halmasuit.visual.desktop");
    let (_, out) = frame(
        &ctx,
        &mut editor,
        size,
        click_at(text_center(&panel, "Linear ramp")),
    );
    assert_eq!(out, [json!({"op":"turn","phase":"desktop","ms":3000})]);
}

#[test]
fn shutdown_backdrop_picker_assigns_only_the_selected_card() {
    let ctx = e::Context::default();
    ctx.set_fonts(super::super::super::fonts::load().unwrap());
    let mut editor = Editor::default();
    let size = vec2(1200., 700.);
    let mut draw = |events| frame(&ctx, &mut editor, size, events);
    let (map, _) = draw(vec![]);
    draw(click_at(text_center(&map, "Shutdown")));
    let (panel, _) = draw(vec![]);
    draw(click_at(text_center(&panel, "Shader")));
    let (options, _) = draw(vec![]);
    let (_, commands) = draw(click_at(text_center(&options, "Solid")));
    assert_eq!(
        commands,
        [json!({"op":"assign","phase":"shutdown","type":"solid","a":"#101620","b":"#655680"})]
    );
}

#[test]
fn all_shutdown_routes_reset_the_same_authored_turn() {
    let ctx = e::Context::default();
    ctx.set_fonts(super::super::super::fonts::load().unwrap());
    let s = json!({"draft":{"phases":vec![json!({"type":"shader","source":"hexrain"});7],"controls":{"hexrain":{"phases":{"shutdown":{"stage":{"duration_ms":700}}}}}}});
    for from in 0..=4 {
        let mut editor = Editor::default();
        editor.select(Some(from), 6, false);
        let mut commands = vec![];
        let mut draw = |events| {
            ctx.run_ui(
                e::RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(e::Pos2::ZERO, vec2(1200., 700.))),
                    ..Default::default()
                },
                |ui| editor.show(ui, &s, &mut commands),
            )
        };
        let panel = draw(vec![]);
        draw(click_at(text_center(&panel, "Native turn")));
        assert_eq!(
            commands,
            [json!({"op":"turn","phase":"shutdown","ms":null})]
        );
    }
}

#[test]
fn early_shutdown_and_locked_logout_audition_the_actual_source() {
    for size in [vec2(390., 280.), vec2(1250., 650.)] {
        let ctx = e::Context::default();
        ctx.set_fonts(super::super::super::fonts::load().unwrap());
        let mut editor = Editor::default();
        for (from, row, label) in [
            (0, 6, "Shut down"),
            (1, 6, "Shut down"),
            (2, 6, "Shut down"),
            (4, 2, "Sign out"),
        ] {
            editor.open = false;
            let (map, _) = frame(&ctx, &mut editor, size, vec![]);
            // Choose the action nearest its source card in the middle band.
            let source = text_center(&map, name(from));
            let pos = map
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    e::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .min_by(|a, b| a.distance_sq(source).total_cmp(&b.distance_sq(source)))
                .unwrap();
            assert!(Rect::from_min_size(e::Pos2::ZERO, size).contains(pos));
            let (_, out) = frame(&ctx, &mut editor, size, click_at(pos));
            assert_eq!(out, [] as [Value; 0]);
            let (panel, _) = frame(&ctx, &mut editor, size, vec![]);
            let selection = editor.preview.expect("visible audition after selection");
            assert_eq!(
                (selection.from, selection.row),
                (Some(from), row),
                "{label} at {size:?}"
            );
            text_center(&panel, &format!("{} → {}", name(from), name(row)));
        }
    }
}
