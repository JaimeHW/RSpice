//! Application source resolution and headless renderer integration fixtures.

use rspice_hardcopy::render::{HardcopyRenderError, HardcopySceneMetadata};
#[cfg(test)]
use rspice_hardcopy::render::{ScenePrimitive, scene_from_resolved};

use rspice_hardcopy::sources::ResolvedHardcopyDocument;

pub fn source_metadata(
    source: &ResolvedHardcopyDocument,
    creator: impl Into<String>,
) -> Result<HardcopySceneMetadata, HardcopyRenderError> {
    let mut metadata = HardcopySceneMetadata::try_new(source.authority().display_name(), creator)?;
    metadata.set_provenance_lines(vec![format!(
        "source {} · document {} · revision {} · digest {}",
        source.source_key(),
        source.authority().document_id(),
        source.authority().revision().get(),
        source.authority().content_digest()
    )])?;
    Ok(metadata)
}

#[cfg(test)]
use super::sources::HardcopySemanticDocument;
#[cfg(test)]
use crate::product::ObjectRevision;
#[cfg(test)]
use rspice_hardcopy_contract::sources::HardcopySourceIdentity;
#[cfg(test)]
use rspice_hardcopy_contract::{
    HardcopyDocumentId, HardcopyDocumentKind, HardcopyScope, SchematicHardcopySetup,
};

/// The canvas and the plot letter a sheet's title block alike, whatever
/// script it is written in: the canvas lays its lines out by the width it
/// measures, the plot by the width print measures, and the two must cut
/// every value at the same place and set it against the same edge.
#[test]
fn the_canvas_and_the_plot_letter_a_title_in_any_script_alike() {
    use crate::state::{
        DrawingSheetTitleAlign, DrawingSheetTitleFieldValueAuthority,
        DrawingSheetTitleLetteringRole, SchematicSheetFormat, drawing_sheet_title_layout,
        resolve_drawing_sheet_title_fields,
    };
    use rspice_hardcopy::render::TextAnchor;
    use rspice_hardcopy::sources::{
        SemanticSchematic, authored_sheet_bounds, drawing_sheet_title_values,
        resolve_semantic_source,
    };
    use rspice_schematic_editor::view::drawing_sheet::DrawingSheetTitleWidth;

    // Arabic with its vowel marks, Hebrew with a number, a unit and
    // brackets, Thai with its tone marks, Japanese and Latin, each long
    // enough to be cut.
    let mut values = [
        "\u{645}\u{64e}\u{631}\u{652}\u{62d}\u{64e}\u{628}\u{64b}\u{627} \u{628}\u{650}\u{643}\u{64f}\u{645}\u{652} ",
        "\u{5de}\u{5d2}\u{5d1}\u{5e8} R1 = 10 k\u{3a9} (V+) ",
        "\u{e2a}\u{e27}\u{e31}\u{e2a}\u{e14}\u{e35}\u{e04}\u{e23}\u{e31}\u{e1a} ",
        "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{56de}\u{8def}\u{56f3} ",
        "Whitfield Analog Devices ",
    ]
    .map(|phrase| phrase.repeat(6).trim_end().to_owned())
    .into_iter();
    let format = SchematicSheetFormat::default()
        .try_update(|draft| {
            for (field, state) in &mut draft.title_block.fields {
                if field.policy().value_authority == DrawingSheetTitleFieldValueAuthority::Authored
                    && !field.is_signature_date()
                    && state.visible
                    && let Some(value) = values.next()
                {
                    state.value = value;
                }
            }
        })
        .unwrap();
    assert_eq!(values.next(), None, "every script has a field");

    // The canvas's lines.
    let identity = HardcopySourceIdentity::try_new(
        "title-scripts",
        HardcopyDocumentId::new(),
        ObjectRevision::INITIAL,
        "Title scripts",
    )
    .unwrap();
    let title_values = drawing_sheet_title_values(&identity, &format, None, None);
    let geometry = format.geometry().unwrap();
    let layout = drawing_sheet_title_layout(&format, &geometry).unwrap();
    let canvas = layout.lettering_measured(
        &resolve_drawing_sheet_title_fields(&format, &title_values),
        &DrawingSheetTitleWidth,
    );
    assert!(canvas.iter().any(|line| line.text.ends_with('…')));
    assert!(
        canvas
            .iter()
            .any(|line| line.align == DrawingSheetTitleAlign::Right)
    );

    // The plot's lines.
    let semantic = SemanticSchematic {
        view_path: identity.source_key.clone(),
        drawing_sheet: Some(format.clone()),
        drawing_sheet_title_values: title_values,
        drawing_sheet_owner_logo: None,
        off_sheet_references: Default::default(),
        grid_pitch_units: 10,
        components: Vec::new(),
        wires: Vec::new(),
        buses: Vec::new(),
        bus_taps: Vec::new(),
        junctions: Vec::new(),
        net_labels: Vec::new(),
        design_notes: Vec::new(),
        documentation_shapes: Vec::new(),
        open_terminals: Vec::new(),
        no_connect_terminals: Vec::new(),
        parameter_labels: Default::default(),
    };
    let digest =
        rspice_hardcopy_contract::sources::canonical_digest(b"rspice-title-scripts", &semantic)
            .unwrap();
    let resolved = resolve_semantic_source(
        identity,
        digest,
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::CurrentSheet,
        HardcopySemanticDocument::Schematic(Box::new(semantic)),
        authored_sheet_bounds(&format).unwrap(),
    )
    .unwrap();
    let scene = scene_from_resolved(
        &resolved,
        resolved.default_print_mapping(),
        SchematicHardcopySetup::default(),
        source_metadata(&resolved, "RSpice test").unwrap(),
    )
    .unwrap();
    // The block's outline, from whose left edge each line is placed.
    let block = geometry.title_block.unwrap();
    let block_x_um = scene
        .primitives()
        .iter()
        .find_map(|primitive| match primitive {
            ScenePrimitive::Rect { rect, .. }
                if rect.width.micrometres() == block.width_um
                    && rect.height.micrometres() == block.height_um =>
            {
                Some(rect.x.micrometres())
            }
            _ => None,
        })
        .expect("the plot outlines the title block");
    let plotted = scene
        .primitives()
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Text {
                origin,
                text,
                anchor,
                ..
            } => Some((text.as_str(), origin.x.micrometres(), *anchor)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let first = plotted
        .iter()
        .position(|(text, ..)| *text == canvas[0].text)
        .expect("the plot letters the block");
    let plotted = &plotted[first..first + canvas.len()];

    // The same lines, cut at the same place, each against the same edge.
    for ((text, x_um, anchor), line) in plotted.iter().zip(&canvas) {
        assert_eq!(*text, line.text);
        let (edge_um, expected) = match line.align {
            DrawingSheetTitleAlign::Left => (line.x_um, TextAnchor::Start),
            DrawingSheetTitleAlign::Right => (line.x_um + line.width_um, TextAnchor::End),
        };
        assert_eq!(*anchor, expected, "{text:?}");
        assert!(
            (x_um - block_x_um).abs_diff(edge_um) <= 50,
            "{text:?} is plotted {} um from the block's left edge; the canvas sets it at {edge_um} um",
            x_um - block_x_um
        );
    }
    assert!(
        canvas
            .iter()
            .filter(|line| line.role == DrawingSheetTitleLetteringRole::Value)
            .count()
            >= 5
    );
}
