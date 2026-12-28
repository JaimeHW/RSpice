//! A printed schematic draws its documentation shapes in the stroke, dash
//! and fill the canvas draws them in, and letters its notes at the size and
//! alignment the canvas letters them at.

use super::schematic_labels::{compile, sheet};
use super::*;
use rspice_design::schematic::design_note::{DesignNote, DesignNoteKind, SymbolTextAlign};
use rspice_design::schematic::documentation_shape::{
    DocumentationShape, DocumentationShapeGeometry, SymbolDash, SymbolFill, SymbolStroke,
    SymbolStyle,
};

/// The documentation layer's nominal pen, in micrometres.
const DOCUMENTATION_PEN_UM: u64 = 220;

fn styled(id: u64, geometry: DocumentationShapeGeometry, style: SymbolStyle) -> DocumentationShape {
    DocumentationShape::new(id, geometry)
        .unwrap()
        .with_style(style)
}

/// A heavy dashed rectangle shaded inside, and a thin dotted polygon filled
/// solid, print in those strokes, patterns and fills; each fill prints before
/// every outline, so it lies under what the shape encloses.
#[test]
fn a_shapes_stroke_dash_and_fill_print_as_the_canvas_draws_them() {
    let mut printed = sheet(Vec::new());
    printed.documentation_shapes = vec![
        styled(
            1,
            DocumentationShapeGeometry::Rectangle {
                first: rspice_design_model::Point::new(0, 0),
                opposite: rspice_design_model::Point::new(200, 100),
            },
            SymbolStyle {
                stroke: SymbolStroke::Heavy,
                dash: SymbolDash::Dashed,
                fill: SymbolFill::Background,
            },
        ),
        styled(
            2,
            DocumentationShapeGeometry::Polygon {
                points: vec![
                    rspice_design_model::Point::new(300, 0),
                    rspice_design_model::Point::new(400, 0),
                    rspice_design_model::Point::new(350, 80),
                ],
            },
            SymbolStyle {
                stroke: SymbolStroke::Thin,
                dash: SymbolDash::Dotted,
                fill: SymbolFill::Solid,
            },
        ),
        DocumentationShape::new(
            3,
            DocumentationShapeGeometry::Line {
                start: rspice_design_model::Point::new(0, 200),
                end: rspice_design_model::Point::new(200, 200),
            },
        )
        .unwrap(),
    ];
    let compiled = compile(&printed);

    let outline = |wanted: &dyn Fn(&ScenePrimitive) -> bool| {
        compiled
            .primitives
            .iter()
            .rposition(wanted)
            .expect("the outline prints")
    };
    let rectangle = outline(&|primitive| {
        matches!(
            primitive,
            ScenePrimitive::Rect {
                stroke: Some(_),
                ..
            }
        )
    });
    let ScenePrimitive::Rect {
        stroke: Some(stroke),
        fill: None,
        ..
    } = &compiled.primitives[rectangle]
    else {
        panic!("the rectangle prints as an outline");
    };
    assert_eq!(stroke.width.micrometres(), DOCUMENTATION_PEN_UM * 2);
    assert_eq!(stroke.pattern, StrokePattern::Dashed);

    let polygon =
        outline(&|primitive| matches!(primitive, ScenePrimitive::Polyline { closed: true, .. }));
    let ScenePrimitive::Polyline { stroke, .. } = &compiled.primitives[polygon] else {
        unreachable!();
    };
    assert_eq!(stroke.width.micrometres(), DOCUMENTATION_PEN_UM / 2);
    assert_eq!(stroke.pattern, StrokePattern::Dotted);

    let line = outline(&|primitive| matches!(primitive, ScenePrimitive::Line { .. }));
    let ScenePrimitive::Line { stroke, .. } = &compiled.primitives[line] else {
        unreachable!();
    };
    assert_eq!(stroke.width.micrometres(), DOCUMENTATION_PEN_UM);
    assert_eq!(stroke.pattern, StrokePattern::Solid);

    let fills = compiled
        .primitives
        .iter()
        .enumerate()
        .filter_map(|(index, primitive)| match primitive {
            ScenePrimitive::Rect {
                stroke: None,
                fill: Some(fill),
                ..
            }
            | ScenePrimitive::Polyline {
                fill: Some(fill), ..
            } => Some((index, *fill)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(fills.len(), 2, "{fills:?}");
    assert!(matches!(fills[0].1, SceneFill::Tint { .. }), "{fills:?}");
    assert!(matches!(fills[1].1, SceneFill::Solid { .. }), "{fills:?}");
    assert!(
        fills.iter().all(|(index, _)| *index < rectangle.min(line)),
        "a fill prints under the outlines"
    );
}

/// A note prints where, in the face and at the size the canvas letters it:
/// hung below its point and started clear of it by the edge it is aligned by,
/// or centred on it; a note at twice the size prints twice the type the
/// standard one does. SVG export writes the same anchors.
#[test]
fn a_notes_size_and_alignment_print_as_the_canvas_letters_them() {
    let note = |id, text: &str, size, align| {
        DesignNote::new(
            id,
            rspice_design_model::Point::new(100, 40 * id as i32),
            DesignNoteKind::PlainText,
            text,
        )
        .unwrap()
        .with_text_size_percent(size)
        .with_alignment(align)
    };
    let mut printed = sheet(Vec::new());
    printed.design_notes = vec![
        note(1, "Standard", 100, SymbolTextAlign::Left),
        note(2, "Heading", 200, SymbolTextAlign::Right),
        note(3, "Centred one\nCentred two", 150, SymbolTextAlign::Center),
    ];
    let compiled = compile(&printed);
    let printed = |wanted: &str| {
        compiled
            .texts()
            .into_iter()
            .find(|(text, ..)| *text == wanted)
            .map(|(_, x, y, anchor, size)| ((x, y), anchor, size))
            .unwrap_or_else(|| panic!("{wanted:?} prints: {:?}", compiled.texts()))
    };
    // The canvas hangs each line below the point, its top 3 units down and
    // its baseline Plex's ascent further, and starts it 6 units clear of the
    // point by the edge the note is aligned by, in the mono face.
    let stands_at = |line: &str, (x, y): (i64, i64), wanted: (f64, f64)| {
        let wanted = compiled.at(wanted.0, wanted.1);
        assert!(
            (x - wanted.0).abs() <= 1 && (y - wanted.1).abs() <= 1,
            "{line:?} prints at {:?}, the canvas letters it at {wanted:?}",
            (x, y)
        );
    };
    let ascent = f64::from(rspice_design::schematic::label_layout::TEXT_ASCENT_EM);
    let (origin, anchor, standard) = printed("Standard");
    assert_eq!(anchor, TextAnchor::Start);
    stands_at("Standard", origin, (106.0, 40.0 + 3.0 + ascent * 12.0));
    let (origin, anchor, heading) = printed("Heading");
    assert_eq!(anchor, TextAnchor::End);
    assert_eq!(heading, standard * 2);
    stands_at("Heading", origin, (94.0, 80.0 + 3.0 + ascent * 24.0));
    for (index, line) in ["Centred one", "Centred two"].into_iter().enumerate() {
        let (origin, anchor, size) = printed(line);
        assert_eq!(anchor, TextAnchor::Middle, "{line}");
        assert_eq!(size * 2, standard * 3);
        let top = 120.0 + 3.0 + index as f64 * 15.0 * 1.5;
        stands_at(line, origin, (100.0, top + ascent * 18.0));
    }
    let fonts = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Text { text, font, .. }
                if ["Standard", "Heading", "Centred one", "Centred two"]
                    .contains(&text.as_str()) =>
            {
                Some(*font)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        !fonts.is_empty() && fonts.iter().all(|font| *font == SceneFont::Monospace),
        "every note line prints in the canvas's mono face: {fonts:?}"
    );
}

/// A note prints the spaces it was typed with: the indent of a line, a space
/// at a line's end and a run between two columns. A tab is four spaces wide,
/// as on the canvas.
#[test]
fn a_notes_indents_and_columns_print_as_they_were_typed() {
    let mut printed = sheet(Vec::new());
    printed.design_notes = vec![
        DesignNote::new(
            1,
            rspice_design_model::Point::new(100, 40),
            DesignNoteKind::SpiceDirective,
            ".subckt amp in out \n  R1 in out 1k\n\tC1 out 0    1p\n.ends",
        )
        .unwrap(),
    ];
    let compiled = compile(&printed);
    let texts = compiled.texts();
    for line in [
        ".subckt amp in out ",
        "  R1 in out 1k",
        "    C1 out 0    1p",
        ".ends",
    ] {
        assert!(
            texts.iter().any(|(text, ..)| *text == line),
            "{line:?} prints: {texts:?}"
        );
    }

    let rightmost_ink = |text: &str| {
        let content = extent(100_000, 60_000);
        let metadata = HardcopySceneMetadata::try_new("Columns", "RSpice").unwrap();
        let line = ScenePrimitive::Text {
            origin: ScenePoint::new(
                Length::from_micrometres(10_000),
                Length::from_micrometres(20_000),
            ),
            text: text.to_owned(),
            font: SceneFont::Monospace,
            size: Length::from_micrometres(4_000),
            color: SemanticColor::Foreground,
            anchor: TextAnchor::Start,
            rotation: SceneTextRotation::Upright,
        };
        let scene = HardcopyScene::try_new(content, metadata, vec![line], Vec::new()).unwrap();
        let plan = plan_from_setup(
            HardcopySetup::try_new(
                setup(OutputFormat::Png { dpi: 96 }, true)
                    .physical_page()
                    .clone(),
                ScaleMode::EngineeringOneToOne,
                setup(OutputFormat::Png { dpi: 96 }, true).render().clone(),
                DecorationSetup::new(false, false, false),
                PrintMappingTable::default(),
            )
            .unwrap(),
            content,
        );
        let rendered = HardcopyRenderer::render(&plan, &scene).unwrap();
        let png = Cursor::new(rendered.single_part().unwrap().bytes());
        let mut reader = png::Decoder::new(png).read_info().unwrap();
        let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
        let page = reader.next_frame(&mut rgba).unwrap();
        rgba.chunks_exact(4)
            .enumerate()
            .filter(|(_, pixel)| pixel[0] < 128)
            .map(|(index, _)| index % page.width as usize)
            .max()
            .expect("the line prints")
    };
    assert_eq!(rightmost_ink("in     1"), rightmost_ink("output 1"));
    assert_eq!(rightmost_ink("    1"), rightmost_ink("gnd 1"));
}

/// A Property display note prints the field it names as the sheet letters
/// it, as the canvas shows it, not the field's name.
#[test]
fn a_property_display_note_prints_its_sheets_title() {
    let mut printed = sheet(Vec::new());
    printed.drawing_sheet_title_values = BTreeMap::from([(
        rspice_design_model::design_management::DrawingSheetTitleFieldId::SheetTitle,
        "Power stage".to_owned(),
    )]);
    printed.design_notes = vec![
        DesignNote::new(
            1,
            rspice_design_model::Point::new(100, 40),
            DesignNoteKind::PropertyDisplay,
            "Title: ${TITLE}",
        )
        .unwrap(),
    ];
    let compiled = compile(&printed);
    let texts = compiled.texts();
    assert!(
        texts.iter().any(|(text, ..)| *text == "Title: Power stage"),
        "the note prints the title: {texts:?}"
    );
}
