//! Existing symbol canvas geometry and viewport regressions.

use super::*;

#[test]
fn preview_viewport_fits_large_symbols_inside_tile_body() {
    let document = SymbolDocument {
        body: vec![SymbolShape::Polyline {
            points: vec![
                Point::new(-300, -220),
                Point::new(300, -220),
                Point::new(300, 220),
                Point::new(-300, 220),
            ],
            closed: true,
            style: Default::default(),
        }],
        ..SymbolDocument::default()
    };
    let body_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(168.0, 102.0));

    let viewport = preview_viewport_for_tile(body_rect, &document);
    let (min, max) = document_bounds(&document);
    let min_screen = viewport.world_to_screen(min);
    let max_screen = viewport.world_to_screen(max);

    assert!(
        body_rect.shrink(10.0).contains(min_screen),
        "min={min_screen:?}"
    );
    assert!(
        body_rect.shrink(10.0).contains(max_screen),
        "max={max_screen:?}"
    );
    assert!(
        viewport.zoom < 0.25,
        "large authored symbols must be scaled down for preview: {}",
        viewport.zoom
    );
}
#[test]
fn preview_viewport_fits_nonzero_origin_as_placed_symbol() {
    let document = SymbolDocument {
        origin: Point::new(200, 100),
        name_anchor: Point::new(200, 70),
        value_anchor: Point::new(200, 130),
        body: vec![SymbolShape::Polyline {
            points: vec![
                Point::new(160, 80),
                Point::new(240, 80),
                Point::new(240, 120),
                Point::new(160, 120),
            ],
            closed: true,
            style: Default::default(),
        }],
        ..SymbolDocument::default()
    };
    let body_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(168.0, 102.0));

    let viewport = preview_viewport_for_tile(body_rect, &document);
    let (min, max) = document_bounds(&document);
    let min_screen = viewport.world_to_screen(min - document.origin);
    let max_screen = viewport.world_to_screen(max - document.origin);

    assert!(
        body_rect.shrink(10.0).contains(min_screen),
        "effective min={min_screen:?}"
    );
    assert!(
        body_rect.shrink(10.0).contains(max_screen),
        "effective max={max_screen:?}"
    );
}
/// The display lattice is body artwork's business. A terminal that landed on
/// a fine grid point is a terminal a parent schematic cannot wire to, so the
/// pin snap is deliberately not the one the toolbar shows.
#[test]
fn terminal_snap_holds_at_the_terminal_pitch_on_a_fine_display_grid() {
    assert_eq!(
        snap_point(Point::new(12, -13), SymbolGridSpacing::Two),
        Point::new(12, -14),
        "body geometry follows the display lattice the author selected"
    );
    assert_eq!(
        snap_to_terminal_grid(Point::new(12, -13)),
        Point::new(10, -10)
    );
    assert_eq!(
        snap_to_terminal_grid(Point::new(16, -16)),
        Point::new(20, -20)
    );
    assert_eq!(
        snap_to_terminal_grid(Point::new(-14, 5)),
        Point::new(-10, 10)
    );
}
#[test]
fn symbol_grid_defaults_to_the_terminal_pitch() {
    let state = SymbolEditorSession::default();

    assert_eq!(state.grid_spacing, SymbolGridSpacing::Ten);
    assert_eq!(
        SymbolGridSpacing::ALL.map(SymbolGridSpacing::label),
        ["grid 10", "grid 5", "grid 2", "grid 1"]
    );
}

/// Coordinates are whole units, so a pitch is offered only if every point
/// snapped to it lands on its lattice: a 2.5 grid put points on 0, 3, 5, 8.
#[test]
fn every_grid_pitch_lands_points_on_its_own_lattice() {
    for spacing in SymbolGridSpacing::ALL {
        let step = spacing.model_step();
        for value in -25..=25 {
            let snapped = snap_point(Point::new(value, -value), spacing);
            assert_eq!(
                snapped.x % step,
                0,
                "{spacing:?} took {value} to {}",
                snapped.x
            );
            assert_eq!(
                snapped.y % step,
                0,
                "{spacing:?} took {value} to {}",
                snapped.y
            );
            assert!((snapped.x - value).abs() * 2 <= step, "{spacing:?} {value}");
        }
    }
}

/// Fit frames a symbol whole and centred, but enlarges a small one no
/// further than the cap: a new 60 by 40 body was fitted at over 600%, its
/// lettering a hundred points tall. A large one fits below the cap as
/// before.
#[test]
fn fit_enlarges_a_small_symbol_no_further_than_the_cap() {
    let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
    let body = |half_width: i32, half_height: i32| SymbolDocument {
        body: vec![SymbolShape::Rectangle {
            min: Point::new(-half_width, -half_height),
            max: Point::new(half_width, half_height),
            style: Default::default(),
        }],
        name_anchor: Point::origin(),
        value_anchor: Point::origin(),
        ..SymbolDocument::default()
    };

    let (zoom, pan) = fit_document(rect, &body(30, 20));
    assert_eq!(zoom, SYMBOL_FIT_ZOOM_MAX);
    assert_eq!(pan, (500.0, 350.0), "the body stays centred");

    let (zoom, _) = fit_document(rect, &body(400, 250));
    assert!(zoom < SYMBOL_FIT_ZOOM_MAX, "{zoom}");
    assert!(zoom * 800.0 <= 1000.0 && zoom * 500.0 <= 700.0, "{zoom}");
}

/// The symbol's artwork, its labels included, as the canvas paints it,
/// with its lines in `ink`.
fn paint_body(ui: &egui::Ui, viewport: SymbolViewport, document: &SymbolDocument, ink: Color32) {
    let painter = ui.painter().clone();
    let session = SymbolEditorSession::default();
    let editor = SymbolEditorMetadata::for_document(document);
    let drawn = DrawnSymbol::new(&painter, viewport, document, &editor, &[], &session);
    let t = Tokens::get(ui.ctx());
    draw_body(
        &painter,
        &drawn,
        &Default::default(),
        [ink, Color32::WHITE, t.color.canvas_bg],
    );
    draw_parameter_labels(&painter, &drawn, &Default::default(), &t);
}

/// A run turned to read upward is drawn upward on the canvas and picked
/// where it is drawn: above the anchor it starts at, not to its right.
#[test]
fn the_canvas_draws_and_picks_a_run_read_upward() {
    use rspice_design::symbol::{SymbolTextRotation, SymbolTextSize};

    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    // The anchor lands at (160, 160).
    let document = |rotation| SymbolDocument {
        body: vec![SymbolShape::Text {
            anchor: Point::origin(),
            text: "AMP".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation,
        }],
        ..SymbolDocument::default()
    };
    let canvas = |rotation| {
        let document = document(rotation);
        rspice_ui_kit::raster::render(vec2(320.0, 320.0), |ui, _| {
            paint_body(ui, viewport, &document, Color32::from_rgb(255, 64, 64));
        })
    };
    let painted = |canvas: &rspice_ui_kit::raster::Canvas, rect: Rect| {
        canvas
            .pixels_in(rect)
            .filter(|pixel| *pixel != canvas.background())
            .count()
    };
    let span = |canvas: &rspice_ui_kit::raster::Canvas, rect: Rect| {
        let columns = (rect.left() as i32..rect.right() as i32)
            .filter(|x| {
                let strip = Rect::from_min_max(
                    pos2(*x as f32, rect.top()),
                    pos2(*x as f32 + 1.0, rect.bottom()),
                );
                painted(canvas, strip) > 0
            })
            .count();
        let rows = (rect.top() as i32..rect.bottom() as i32)
            .filter(|y| {
                let strip = Rect::from_min_max(
                    pos2(rect.left(), *y as f32),
                    pos2(rect.right(), *y as f32 + 1.0),
                );
                painted(canvas, strip) > 0
            })
            .count();
        (columns, rows)
    };
    let above = Rect::from_min_max(pos2(120.0, 40.0), pos2(200.0, 158.0));
    let right = Rect::from_min_max(pos2(200.0, 120.0), pos2(320.0, 200.0));

    let across = canvas(SymbolTextRotation::R0);
    assert!(painted(&across, right) > 0);
    let upward = canvas(SymbolTextRotation::R90);
    assert_eq!(painted(&upward, right), 0, "nothing reads rightward");
    let (columns, rows) = span(&upward, above);
    assert!(
        columns > 0 && rows > columns,
        "read upward, the glyphs stack: {columns} columns by {rows} rows"
    );

    // Ten units above the anchor is on the run read upward and off the one
    // read across; ten to its right the other way round.
    let over = pos2(160.0, 120.0);
    let beside = pos2(200.0, 160.0);
    assert_eq!(
        hit_shape(&document(SymbolTextRotation::R90), viewport, over),
        Some(0)
    );
    assert_eq!(
        hit_shape(&document(SymbolTextRotation::R90), viewport, beside),
        None
    );
    assert_eq!(
        hit_shape(&document(SymbolTextRotation::R0), viewport, beside),
        Some(0)
    );
    assert_eq!(
        hit_shape(&document(SymbolTextRotation::R0), viewport, over),
        None
    );
}

/// A label is lettered on the canvas with its default at its true size,
/// faint while hidden on instances, and picked anywhere on that text.
#[test]
fn the_canvas_letters_a_label_with_its_default() {
    use rspice_design::symbol::{SymbolTextRotation, SymbolTextSize};

    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    // "W=1u" from the anchor at (160, 160): four glyphs, 20 units, 80 px.
    let document = |shown| SymbolDocument {
        body: vec![SymbolShape::Label {
            anchor: Point::origin(),
            parameter: "W".to_owned(),
            default: "1u".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation: SymbolTextRotation::R0,
            shown,
        }],
        ..SymbolDocument::default()
    };
    let weight = |shown| {
        let document = document(shown);
        let canvas = rspice_ui_kit::raster::render(vec2(320.0, 320.0), |ui, _| {
            paint_body(ui, viewport, &document, Color32::from_rgb(255, 64, 64));
        });
        let background = canvas.background();
        canvas
            .pixels_in(Rect::from_min_max(pos2(160.0, 140.0), pos2(250.0, 180.0)))
            .map(|pixel| {
                u64::from(pixel.r().abs_diff(background.r()))
                    + u64::from(pixel.g().abs_diff(background.g()))
                    + u64::from(pixel.b().abs_diff(background.b()))
            })
            .sum::<u64>()
    };
    let (shown, hidden) = (weight(true), weight(false));
    assert!(hidden > 0, "a hidden label is still drawn");
    assert!(
        hidden < shown,
        "faint while hidden: {hidden} against {shown}"
    );

    assert_eq!(
        hit_shape(&document(true), viewport, pos2(230.0, 160.0)),
        Some(0),
        "the end of the lettering picks it"
    );
    assert_eq!(
        hit_shape(&document(true), viewport, pos2(270.0, 160.0)),
        None
    );
}

/// An attribute is lettered as a new part letters it, in the size the sheet
/// gives it at the canvas's zoom, and picked anywhere on that text: the
/// reference as placement names the part from the symbol's prefix, the value
/// as the cell's name, the end of a long value as surely as its start, and
/// nothing past it.
#[test]
fn an_attribute_is_lettered_as_placed_and_picked_on_its_text() {
    use rspice_design::schematic::label_layout::{INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD};

    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(480.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    let document = SymbolDocument {
        name_anchor: Point::new(0, -30),
        value_anchor: Point::new(0, 30),
        ..SymbolDocument::default()
    };
    let mut metadata = SymbolEditorMetadata::for_document(&document);
    metadata.reference_prefix = "u".to_owned();
    let session = SymbolEditorSession {
        canvas_source: Some(interaction::SymbolRequestSource {
            project: rspice_vocabulary::product::ProjectId::new(),
            document: CellViewRef::new("work", "OPA_LONG_VALUE", "symbol"),
            occurrence: None,
            design_epoch: 0,
            document_epoch: 0,
            library_revision: 0,
            window: 0,
        }),
        ..SymbolEditorSession::default()
    };
    let instance = drawn_instance(&session, &metadata);
    let lettering = |kind| {
        let attribute = metadata
            .attributes
            .iter()
            .find(|attribute| attribute.kind == kind)
            .unwrap();
        attribute_lettering(
            &document,
            attribute,
            &instance,
            viewport.world_to_screen(document.origin),
            viewport.zoom,
            PICK_PIXELS_PER_POINT,
        )
        .unwrap()
        .0
    };

    let reference = lettering(SymbolAttributeKind::Reference);
    assert_eq!(reference.text, "U1");
    assert_eq!(reference.font.size, INSTANCE_NAME_WORLD * 4.0);
    let value = lettering(SymbolAttributeKind::Value);
    assert_eq!(value.text, "OPA_LONG_VALUE");
    assert_eq!(value.font.size, INSTANCE_VALUE_WORLD * 4.0);

    let rect = value.rect();
    assert!(rect.width() > 200.0, "{rect:?}");
    let hit = |pos| hit_label(&document, &metadata, &session, viewport, pos);
    assert_eq!(
        hit(pos2(rect.right() - 3.0, rect.center().y)),
        Some(SymbolAttributeKind::Value)
    );
    assert_eq!(
        hit(pos2(rect.left() + 3.0, rect.center().y)),
        Some(SymbolAttributeKind::Value)
    );
    assert_eq!(hit(pos2(rect.right() + 30.0, rect.center().y)), None);
    assert_eq!(
        hit(reference.rect().center()),
        Some(SymbolAttributeKind::Reference)
    );
}

/// In its own view a symbol is lettered with the name and value placing its
/// cell gives a new part: named with the prefix the symbol sets, as
/// placement names it, and with the subcircuit's own X while it sets that.
#[test]
fn the_canvas_letters_the_name_and_value_a_new_part_takes() {
    let symbol = CellViewRef::new("work", "amp", "symbol");
    let mut metadata = SymbolEditorMetadata::default();
    let instance = new_instance(Some(&symbol), &metadata);
    assert_eq!(instance.name, "X1");
    assert_eq!(instance.value, "amp");
    metadata.reference_prefix = "u".to_owned();
    assert_eq!(new_instance(Some(&symbol), &metadata).name, "U1");
}

/// A pin whose name the symbol hides: a placed part letters no name there,
/// and the editor letters it, faint, where the part would, only while the
/// pin is selected.
#[test]
fn a_hidden_pin_name_is_lettered_only_while_its_pin_is_selected() {
    use rspice_design_model::symbol_pin::SymbolPinSide;

    let document = |hidden| SymbolDocument {
        pins: vec![
            SymbolPin::new("INPUT", PortDirection::In, Some(Point::new(-40, 0)))
                .with_side(SymbolPinSide::Left)
                .with_length(10)
                .with_name_hidden(hidden),
        ],
        body: vec![SymbolShape::Rectangle {
            min: Point::new(-30, -20),
            max: Point::new(30, 20),
            style: Default::default(),
        }],
        name_hidden: true,
        value_hidden: true,
        ..SymbolDocument::default()
    };
    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    // The name stands inside the body, right of the lead's inner end at
    // x = -30: screen x 40 to 160 holds it.
    let name_box = Rect::from_min_max(pos2(45.0, 140.0), pos2(150.0, 180.0));
    let weight = |canvas: &rspice_ui_kit::raster::Canvas| {
        let background = canvas.background();
        canvas
            .pixels_in(name_box)
            .map(|pixel| {
                u64::from(pixel.r().abs_diff(background.r()))
                    + u64::from(pixel.g().abs_diff(background.g()))
                    + u64::from(pixel.b().abs_diff(background.b()))
            })
            .sum::<u64>()
    };
    let editor = |hidden, selected: bool| {
        let document = document(hidden);
        let metadata = SymbolEditorMetadata::for_document(&document);
        let mut session = SymbolEditorSession {
            show_grid: false,
            ..SymbolEditorSession::default()
        };
        if selected {
            session.selection.pins.insert("INPUT".to_owned());
        }
        weight(&rspice_ui_kit::raster::render(
            vec2(320.0, 320.0),
            |ui, _| {
                draw_in_place(
                    &ui.painter().clone(),
                    viewport,
                    &document,
                    &metadata,
                    &[],
                    &session,
                );
            },
        ))
    };
    let placed = |hidden| {
        let resolved = ResolvedCellSymbol::from_authored_document(document(hidden), &[]);
        weight(&rspice_ui_kit::raster::render(
            vec2(320.0, 320.0),
            |ui, _| {
                draw_resolved_symbol(
                    &ui.painter().clone(),
                    viewport.world_to_screen(Point::origin()),
                    viewport.zoom,
                    &new_instance(None, &SymbolEditorMetadata::default()),
                    &resolved,
                    Stroke::new(1.0, Color32::WHITE),
                );
            },
        ))
    };
    assert!(placed(false) > 0, "a shown name is lettered on the part");
    assert_eq!(placed(true), 0, "a hidden name is not");
    assert!(editor(false, false) > 0, "a shown name is lettered");
    assert_eq!(editor(true, false), 0, "a hidden name is left out");
    let (shown, hidden) = (editor(false, true), editor(true, true));
    assert!(hidden > 0, "selected, a hidden name is lettered");
    assert!(hidden < shown, "faint: {hidden} against {shown}");
}

/// An attribute the symbol shows but the part letters nothing for, the
/// model of a part bound to none, is left off the canvas as the part leaves
/// it out, and cannot be picked where it is not drawn; selected, as from
/// the navigator, it is lettered by its name and picked on it.
#[test]
fn an_attribute_with_nothing_to_letter_is_drawn_and_picked_only_while_selected() {
    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    let document = SymbolDocument {
        model_anchor: Some(Point::new(0, 20)),
        name_hidden: true,
        value_hidden: true,
        ..SymbolDocument::default()
    };
    let metadata = SymbolEditorMetadata::for_document(&document);
    let model = metadata
        .attributes
        .iter()
        .find(|attribute| attribute.kind == SymbolAttributeKind::Model)
        .unwrap();
    let (lettering, standing_in) = attribute_lettering(
        &document,
        model,
        &new_instance(None, &metadata),
        viewport.world_to_screen(document.origin),
        viewport.zoom,
        PICK_PIXELS_PER_POINT,
    )
    .unwrap();
    assert!(standing_in);
    let rect = lettering.rect();
    let mut session = SymbolEditorSession {
        show_grid: false,
        ..SymbolEditorSession::default()
    };
    let drawn = |session: &SymbolEditorSession| {
        let canvas = rspice_ui_kit::raster::render(vec2(320.0, 320.0), |ui, _| {
            draw_in_place(
                &ui.painter().clone(),
                viewport,
                &document,
                &metadata,
                &[],
                session,
            );
        });
        let background = canvas.background();
        canvas
            .pixels_in(rect)
            .filter(|pixel| *pixel != background)
            .count()
    };
    let hit = |session: &SymbolEditorSession| {
        hit_label(&document, &metadata, session, viewport, rect.center())
    };

    assert_eq!(drawn(&session), 0, "unselected it is not lettered");
    assert_eq!(hit(&session), None, "nor picked");
    session.select_attribute(SymbolAttributeKind::Model);
    assert!(drawn(&session) > 0, "selected it is lettered");
    assert_eq!(hit(&session), Some(SymbolAttributeKind::Model));
}

/// Rotating a selection turns a text run in it with the drawing, standing a
/// run read across up to read upward.
#[test]
fn rotating_a_selection_turns_the_text_in_it() {
    use super::commands::{SymbolEditAction, SymbolTransform, apply_edit};
    use super::interaction::SymbolEditCapabilities;
    use rspice_design::symbol::{SymbolTextRotation, SymbolTextSize};

    let mut document = SymbolDocument {
        body: vec![SymbolShape::Text {
            anchor: Point::new(20, 0),
            text: "OTA".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation: SymbolTextRotation::R0,
        }],
        ..SymbolDocument::default()
    };
    let mut metadata = SymbolEditorMetadata::for_document(&document);
    let mut session = SymbolEditorSession::default();
    session.select_shape(0);

    let outcome = apply_edit(
        &mut session,
        &mut document,
        Some(&mut metadata),
        SymbolEditAction::Transform(SymbolTransform::Rotate),
        SymbolEditCapabilities { edit: true },
    );

    assert!(outcome.changed);
    assert!(
        matches!(
            &document.body[0],
            SymbolShape::Text {
                rotation: SymbolTextRotation::R90,
                ..
            }
        ),
        "{:?}",
        document.body[0]
    );
}

/// The canvas inks a shape in its style, as a placed instance does: a filled
/// outline paints its inside, a dashed one leaves gaps along its length, a
/// heavy one weighs more than a thin one. A filled shape is picked anywhere
/// inside it; an unfilled one only on its edge.
#[test]
fn the_canvas_draws_and_picks_a_shape_in_its_style() {
    use rspice_design::symbol::{SymbolDash, SymbolFill, SymbolStroke, SymbolStyle};

    let ink_color = Color32::from_rgb(255, 64, 64);
    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    let document = |shape: SymbolShape| SymbolDocument {
        body: vec![shape],
        ..SymbolDocument::default()
    };
    let canvas = |shape: SymbolShape| {
        let document = document(shape);
        rspice_ui_kit::raster::render(vec2(320.0, 320.0), |ui, _| {
            paint_body(ui, viewport, &document, ink_color);
        })
    };
    let ink = |canvas: &rspice_ui_kit::raster::Canvas, rect: Rect| -> (usize, u64) {
        let background = canvas.background();
        canvas
            .pixels_in(rect)
            .fold((0, 0), |(count, weight), pixel| {
                let distance = [
                    (pixel.r(), background.r()),
                    (pixel.g(), background.g()),
                    (pixel.b(), background.b()),
                ]
                .into_iter()
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
                (count + usize::from(distance > 0), weight + distance)
            })
    };

    // The triangle's corners land at (80, 100), (240, 160) and (80, 220).
    let triangle = |style| SymbolShape::Polyline {
        points: vec![Point::new(-20, -15), Point::new(20, 0), Point::new(-20, 15)],
        closed: true,
        style,
    };
    let filled = SymbolStyle {
        fill: SymbolFill::Solid,
        ..SymbolStyle::default()
    };
    let inside = Rect::from_center_size(pos2(140.0, 160.0), vec2(16.0, 16.0));
    assert_eq!(ink(&canvas(triangle(SymbolStyle::default())), inside).0, 0);
    let painted = canvas(triangle(filled));
    assert!(painted.pixels_in(inside).all(|pixel| pixel == ink_color));
    assert_eq!(
        hit_shape(&document(triangle(filled)), viewport, pos2(140.0, 160.0)),
        Some(0)
    );
    assert_eq!(
        hit_shape(
            &document(triangle(SymbolStyle::default())),
            viewport,
            pos2(140.0, 160.0)
        ),
        None
    );

    // The line runs from x 40 to x 280 along y 160.
    let line = |style| SymbolShape::Polyline {
        points: vec![Point::new(-30, 0), Point::new(30, 0)],
        closed: false,
        style,
    };
    let along = Rect::from_min_max(pos2(60.0, 150.0), pos2(260.0, 170.0));
    let columns = |style| {
        let drawn = canvas(line(style));
        (60..260)
            .filter(|x| {
                let column =
                    Rect::from_min_max(pos2(*x as f32, 150.0), pos2(*x as f32 + 1.0, 170.0));
                ink(&drawn, column).0 > 0
            })
            .count()
    };
    assert_eq!(columns(SymbolStyle::default()), 200);
    for dash in [SymbolDash::Dashed, SymbolDash::Dotted] {
        let broken = columns(SymbolStyle {
            dash,
            ..SymbolStyle::default()
        });
        assert!(broken > 0 && broken < 160, "{dash:?}: {broken}");
    }
    let weight = |stroke| {
        ink(
            &canvas(line(SymbolStyle {
                stroke,
                ..SymbolStyle::default()
            })),
            along,
        )
        .1
    };
    let (thin, normal, heavy) = (
        weight(SymbolStroke::Thin),
        weight(SymbolStroke::Normal),
        weight(SymbolStroke::Heavy),
    );
    assert!(thin < normal && normal < heavy, "{thin} {normal} {heavy}");
}

/// A background tints its inside under every other shape, as a placed part
/// and the page lay it, so a line kept before the shaded box still shows
/// and a click on it picks the line, not the box over it in the list. A
/// click anywhere else inside picks the box.
#[test]
fn a_background_lies_under_the_shapes_the_editor_draws_and_picks() {
    use rspice_design::symbol::{SymbolFill, SymbolStyle};

    let ink_color = Color32::from_rgb(255, 64, 64);
    let viewport = SymbolViewport::new(
        Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0)),
        4.0,
        Vec2::ZERO,
    );
    // The inner box's top edge runs along y 140; the shaded box spans x 80
    // to 240 and y 100 to 220.
    let document = SymbolDocument {
        body: vec![
            SymbolShape::Rectangle {
                min: Point::new(-10, -5),
                max: Point::new(10, 5),
                style: SymbolStyle::default(),
            },
            SymbolShape::Rectangle {
                min: Point::new(-20, -15),
                max: Point::new(20, 15),
                style: SymbolStyle {
                    fill: SymbolFill::Background,
                    ..SymbolStyle::default()
                },
            },
        ],
        ..SymbolDocument::default()
    };
    let mut ground = Color32::TRANSPARENT;
    let canvas = rspice_ui_kit::raster::render(vec2(320.0, 320.0), |ui, _| {
        ground = Tokens::get(ui.ctx()).color.canvas_bg;
        paint_body(ui, viewport, &document, ink_color);
    });
    let tint = rspice_ui_kit::theme::mix(
        ground,
        ink_color,
        rspice_design::schematic::drawing_metrics::SYMBOL_BACKGROUND_TINT,
    );
    let inside = Rect::from_center_size(pos2(100.0, 200.0), vec2(8.0, 8.0));
    assert!(canvas.pixels_in(inside).count() > 0);
    assert!(canvas.pixels_in(inside).all(|pixel| pixel == tint));
    let deepest = canvas
        .pixels_in(Rect::from_min_max(pos2(150.0, 136.0), pos2(170.0, 144.0)))
        .map(|pixel| pixel.g())
        .min()
        .expect("the probe fell off the canvas");
    assert!(deepest < 160, "the shaded box covered the line: {deepest}");

    assert_eq!(hit_shape(&document, viewport, pos2(160.0, 140.0)), Some(0));
    assert_eq!(hit_shape(&document, viewport, pos2(100.0, 200.0)), Some(1));
}
