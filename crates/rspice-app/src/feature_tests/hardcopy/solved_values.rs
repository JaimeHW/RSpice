//! The values a run solved, on a print of the drawing the canvas letters
//! them on.

use super::{resolve_retained_hardcopy_source, source_reads};
use crate::feature_tests::design::app_state_of;
use crate::workbench::app_state::AppState;
use rspice_app_design::schematic::view::scene::operating_point_annotations;
use rspice_app_design::schematic::view::scene::tests::{state_with_operating_point, text};
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::{
    HardcopyDialogState, HardcopyWorkflow,
};
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::enumerate_retained_hardcopy_sources;
use rspice_app_state::state::SchematicAnnotationVisibility;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
use rspice_design::schematic::sheet_values::SheetValues;
use rspice_design_model::Point;
use rspice_hardcopy::sources::HardcopySemanticDocument;
use rspice_hardcopy_contract::{HardcopyScope, LengthUnit, OutputFormat};

/// The Print dialog opened on the drawing: whether its pages letter solved
/// values, and those they can letter.
fn print(state: &AppState, scope: HardcopyScope) -> (bool, Option<SheetValues>) {
    let key = enumerate_retained_hardcopy_sources(source_reads(state))
        .into_iter()
        .find(|source| source.supports_scope(&HardcopyScope::Selection))
        .expect("the open drawing is a choice")
        .source_key;
    let document = resolve_retained_hardcopy_source(state, &key, scope).expect("the drawing");
    let HardcopySemanticDocument::Schematic(page) = document.semantic_document() else {
        panic!("a drawing prints as one");
    };
    let values = page.solved_values.clone();
    let mut dialog = HardcopyDialogState::default();
    dialog
        .open_resolved(
            HardcopyWorkflow::Print,
            document,
            None,
            LengthUnit::Millimetres,
        )
        .expect("the dialog opens");
    // A file needs no printer to be found first.
    dialog.format = OutputFormat::PdfVector;
    let setup = dialog.build_setup().expect("the setup");
    (setup.schematic().includes_solved_values(), values)
}

/// A print starts with the canvas's values as the canvas shows them, starts
/// without them where they are hidden or no longer the design's, and a print
/// of the selection takes the values of what it draws.
#[test]
fn a_print_starts_with_the_values_the_canvas_shows() {
    let mut state = app_state_of(state_with_operating_point());
    let open = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(open));
    let shown: Vec<String> = operating_point_annotations(&state.canvas_facts())
        .iter()
        .map(text)
        .collect();
    let texts = |values: &SheetValues| -> Vec<String> {
        values
            .values
            .iter()
            .map(|value| value.text.clone())
            .collect()
    };
    let sorted = |mut texts: Vec<String>| {
        texts.sort();
        texts
    };

    let (lettered, values) = print(&state, HardcopyScope::CurrentSheet);
    let values = values.expect("the values of the run");
    assert!(lettered);
    assert!(values.on_canvas && !values.out_of_date);
    assert_eq!(sorted(texts(&values)), sorted(shown));
    assert_eq!(values.values.len(), 2, "the net's and the source's");

    let (_, of_selection) = print(&state, HardcopyScope::Selection);
    assert_eq!(
        texts(&of_selection.expect("the selected source's")),
        ["I(vbias) = 2 mA"]
    );

    state.design.schematic_visibility.annotations = SchematicAnnotationVisibility::Hidden;
    let (lettered, values) = print(&state, HardcopyScope::CurrentSheet);
    assert!(!lettered, "the canvas shows none");
    assert_eq!(values.expect("they can still be asked for").values.len(), 2);

    state.design.schematic_visibility.annotations = SchematicAnnotationVisibility::OperatingPoint;
    state
        .model
        .schematic
        .add_wire(vec![Point::new(200, 200), Point::new(260, 200)])
        .expect("an edit");
    let (lettered, values) = print(&state, HardcopyScope::CurrentSheet);
    assert!(!lettered, "the design has changed since the run");
    assert!(values.expect("the values it had").out_of_date);
}
