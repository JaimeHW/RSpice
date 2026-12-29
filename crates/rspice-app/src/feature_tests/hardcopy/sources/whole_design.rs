//! Every cell of a design printed as one document.

use super::*;
use crate::workbench::app::RSpiceApp;
use rspice_app_state::state::{
    CellViewRef, LibraryCellInstance, NetLabel, SchematicState, ViewType,
};
use rspice_design::schematic::port::{PortDirection, PortSpec};
use rspice_design_model::design_management::CrossSheetPortDirection;

fn design_key(state: &AppState) -> String {
    let content = &state.model.workspace.content;
    format!(
        "project:{}:cell-view:{}",
        content.project.id().as_uuid(),
        content.active_key()
    )
}

fn design_choice(state: &AppState) -> RetainedHardcopySourceDescriptor {
    let key = design_key(state);
    enumerate_retained_hardcopy_sources(source_reads(state))
        .into_iter()
        .find(|descriptor| descriptor.source_key == key)
        .expect("the open drawing is a choice")
}

/// A top cell that places `amp`, drawn on two sheets, twice, and `bias`,
/// which is written in Verilog-A and has no drawing.
fn design_of_three_cells() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let state = &mut app.state;
    let top = state.model.workspace.content.active_view.clone();
    {
        let libraries = &mut state.model.library_manager;
        let mut library = libraries
            .edit_library(&top.library)
            .expect("the project's library");
        library.ensure_cell_view("amp", "schematic", ViewType::Schematic, "");
        library.ensure_cell_view("bias", "veriloga", ViewType::VerilogA, "");
    }

    let amp = CellViewRef::new(&top.library, "amp", "schematic").key();
    let mut master = SchematicState::default();
    master.document_mut_for_test().net_labels = vec![
        NetLabel::off_sheet(
            1,
            Point::new(40, 40),
            "BIAS",
            CrossSheetPortDirection::Output,
        ),
        NetLabel::off_sheet(
            2,
            Point::new(80, 40),
            "BIAS",
            CrossSheetPortDirection::Input,
        ),
    ];
    master.init_undo_history();
    state
        .model
        .workspace
        .insert_schematic_editor(amp.clone(), master);
    let sheets = &mut state.model.workspace.content.design_management;
    let first = sheets
        .bootstrap_for_cell_view(&amp, "Input", [1])
        .expect("the first sheet");
    let catalog = sheets.sheet_catalog_mut(&amp).expect("the sheets of amp");
    let second = catalog
        .create_sheet(sheet_definition("Output"), Some(first))
        .expect("the second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [2])
        .expect("a connector on the second sheet");

    let drawing = state.model.schematic.document_mut_for_test();
    drawing.components.clear();
    drawing.wires.clear();
    for (y, cell, view) in [
        (0, "amp", "schematic"),
        (200, "bias", "veriloga"),
        (400, "amp", "schematic"),
    ] {
        let mut placed = LibraryCellInstance::new(&top.library, cell, view);
        placed.bind_interface(&[PortSpec {
            name: "BIAS".to_owned(),
            direction: PortDirection::Out,
        }]);
        state
            .model
            .schematic
            .add_library_cell_component(Point::new(0, y), placed);
    }
    state.model.schematic.init_undo_history();
    state.sync_active_schematic_to_workspace();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(top));
    app
}

/// Each cell the design uses prints once, after the cell that uses it, with
/// its pages numbered through the whole document; a cell without a drawing is
/// named and left out.
#[test]
fn all_the_cells_of_a_design_print_once_and_are_numbered_through() {
    let app = design_of_three_cells();
    let choice = design_choice(&app.state);
    assert!(choice.supports_scope(&HardcopyScope::WholeHierarchy));
    let library = &app.state.model.workspace.content.active_view.library;
    assert_eq!(
        choice.cells_without_drawing,
        [format!("{library}/bias/veriloga")]
    );

    let printed = resolve_retained_hardcopy_source(
        &app.state,
        &choice.source_key,
        HardcopyScope::WholeHierarchy,
    )
    .expect("the design prints");
    assert_eq!(
        printed.authority().display_name(),
        format!("{} · All cells", choice.display_name)
    );
    let HardcopySemanticDocument::Aggregate(pages) = printed.semantic_document() else {
        panic!("each sheet is a page of its own")
    };
    let pages: Vec<_> = pages
        .children
        .iter()
        .map(|page| {
            let HardcopySemanticDocument::Schematic(sheet) = page.document.as_ref() else {
                panic!("a page of a design is a drawing")
            };
            let partners = sheet.off_sheet_references.values();
            let partners: Vec<_> = partners
                .map(|partner| partner.text.split(' ').next().unwrap_or_default())
                .collect();
            (
                page.publication_page_label.as_deref().unwrap_or_default(),
                sheet.components.len(),
                partners,
            )
        })
        .collect();
    assert_eq!(
        pages,
        [
            ("1 of 3", 3, vec![]),
            ("2 of 3", 0, vec!["p3"]),
            ("3 of 3", 0, vec!["p2"]),
        ]
    );
}

/// A design of one cell has nothing more to print than its own sheets.
#[test]
fn a_design_of_one_cell_offers_no_print_of_all_its_cells() {
    let mut app = RSpiceApp::test_instance();
    let state = &mut app.state;
    let top = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(top));
    let choice = design_choice(state);
    assert!(!choice.supports_scope(&HardcopyScope::WholeHierarchy));
    assert!(choice.cells_without_drawing.is_empty());
}
