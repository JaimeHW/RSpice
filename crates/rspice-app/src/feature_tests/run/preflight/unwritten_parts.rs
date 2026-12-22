//! A part the netlist generator cannot write a card for is a finding of its
//! own, on that part: Problems lists it under the part's name and sheet, and
//! following it selects the part there.

use super::*;
use rspice_app_state::state::{CellViewRef, Point, SchematicState};
use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

/// Give the project a folder to read a block's file from, with nothing in it.
pub(in crate::feature_tests) fn in_an_empty_folder(app: &mut RSpiceApp) {
    app.state.model.workspace.content.project.path = Some(
        std::env::temp_dir()
            .join("rspice-no-such-folder")
            .join("receiver.rspiceproj"),
    );
}

/// An S-parameter block `name` at `at`, whose file is nowhere.
pub(in crate::feature_tests) fn place_block_without_its_file(
    schematic: &mut SchematicState,
    name: &str,
    at: Point,
) -> u64 {
    let id = schematic.add_library_cell_component(
        at,
        rspice_design::schematic::nport_catalog::nport_library_binding(),
    );
    let block = schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the block is placed");
    block.name = name.to_owned();
    block.params = "file=\"filters/bpf_2g4.s2p\"".to_owned();
    rspice_design::schematic::redrawn_pins::conform(block).expect("a 2-port");
    id
}

/// What the row of a block with no file says.
pub(in crate::feature_tests) fn no_file(name: &str) -> String {
    format!(
        "{name}: No file 'filters/bpf_2g4.s2p' next to the schematic or among the project's \
         model files."
    )
}

/// The rows the netlist generator reported: what each is about, where, what
/// it says and what following it goes to.
fn generator_rows(app: &RSpiceApp) -> Vec<(String, String, String, Option<DiagnosticRoute>)> {
    let listed = listing(&app.state);
    (0..listed.len())
        .filter_map(|index| listed.row(index))
        .filter(|row| row.producer == "rspice.netlist.generator")
        .map(|row| {
            assert_eq!(row.code, "NETLIST-NETLIST");
            assert_eq!(row.details, "", "the message says all there is to say");
            (
                row.subject.clone(),
                row.location.clone(),
                row.message.to_owned(),
                row.route.clone(),
            )
        })
        .collect()
}

/// One run refused on two blocks, one of them in a placed cell, is two rows
/// of the Netlist generator: each on its block, on the sheet that draws it.
/// Following each opens that sheet with the block selected.
#[test]
fn each_part_the_netlist_cannot_carry_is_a_row_that_opens_its_own_sheet() {
    let mut inner = 0;
    let (mut app, amp) = super::engine::app_with_an_amp_instance(|schematic| {
        inner = place_block_without_its_file(schematic, "S7", Point::new(200, 200));
    });
    in_an_empty_folder(&mut app);
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    let outer =
        place_block_without_its_file(&mut app.state.model.schematic, "S1", Point::new(600, 300));
    app.state.sync_active_schematic_to_workspace();

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let rows = generator_rows(&app);
    let stated = rows
        .iter()
        .map(|(subject, location, message, _)| {
            (subject.as_str(), location.as_str(), message.as_str())
        })
        .collect::<Vec<_>>();
    let sheet = |cell_view: &CellViewRef| cell_view.display_path();
    assert_eq!(
        stated,
        [
            ("S7", sheet(&amp).as_str(), no_file("S7").as_str()),
            ("S1", sheet(&root).as_str(), no_file("S1").as_str()),
        ],
        "{:?}",
        preflight_blockers(&app)
    );

    for ((.., route), (cell_view, component)) in rows.into_iter().zip([(amp, inner), (root, outer)])
    {
        let Some(DiagnosticRoute::Repair(remediation)) = route else {
            panic!("the row can be followed: {route:?}");
        };
        app.state.workbench.activate(Workspace::Verify);
        apply_remediation(&mut app, remediation);
        assert_eq!(app.state.workbench.workspace, Workspace::Design);
        assert_eq!(
            app.state
                .model
                .workspace
                .content
                .active_schematic_reference(),
            cell_view
        );
        assert_eq!(
            app.state
                .model
                .schematic
                .session
                .editor
                .selection
                .components
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            [component],
            "the block, and nothing else, is selected"
        );
    }
}
