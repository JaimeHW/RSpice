//! A part left out of simulation never reaches the netlist a run reads, and
//! the nets it touched stay.

use super::*;
use crate::state::NetLabel;
use rspice_simulation::netlist_gen::{NetlistResult, NetlistSourceData};

/// `user/top` with no configuration: V1 drives `in`, R1 joins `in` to
/// `out`, R2 joins `out` to ground, and X1, an instance of `work/amp`,
/// stands across `in` and `out`. Every pin meets its net through a label at
/// its end, so no wire geometry is involved.
fn divider() -> (
    ProjectWorkspace,
    LibraryManager,
    CellViewRef,
    SchematicState,
) {
    let mut libraries = LibraryManager::new();
    let mut user = Library::new("user");
    let mut top_cell = Cell::new("top");
    top_cell.add_view(View::new("schematic", ViewType::Schematic));
    user.add_cell(top_cell);
    libraries.add_library(user);
    let mut work = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    work.add_cell(amp);
    libraries.add_library(work);

    let mut workspace = ProjectWorkspace::default();
    workspace.insert_schematic_editor(child_key(), amp_master());

    let mut top = SchematicState::default();
    let mut nets = Vec::new();
    for (kind, position, name, pins) in [
        (
            ComponentType::VoltageSource,
            Point::new(0, 0),
            "V1",
            ["in", "0"],
        ),
        (
            ComponentType::Resistor,
            Point::new(200, 0),
            "R1",
            ["in", "out"],
        ),
        (
            ComponentType::Resistor,
            Point::new(400, 0),
            "R2",
            ["out", "0"],
        ),
    ] {
        let id = top.add_component(kind, position);
        set_name(&mut top, id, name);
        nets.push((id, pins));
    }
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.terminal_order = vec!["a".to_owned(), "b".to_owned()];
    let instance = top.add_library_cell_component(Point::new(600, 0), binding);
    set_name(&mut top, instance, INSTANCE_NAME);
    nets.push((instance, ["in", "out"]));

    let resolver =
        crate::state::SymbolResolver::new(&libraries, &workspace.content.schematic_buffers);
    let document = top.document_mut_for_test();
    for (id, pins) in nets {
        let component = document
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("the placed part is retained");
        let symbol = component
            .library_cell
            .as_ref()
            .and_then(|binding| resolver.resolve_binding(binding));
        let ends = component.terminal_positions_resolved(symbol.as_ref());
        assert_eq!(ends.len(), pins.len(), "{} has two pins", component.name);
        for ((_, end), net) in ends.into_iter().zip(pins) {
            let label = 1000 + document.net_labels.len() as u64;
            document.net_labels.push(NetLabel::new(label, end, net));
        }
    }

    let reference = workspace.content.active_view.clone();
    workspace.insert_schematic_editor(reference.key(), top.clone());
    (workspace, libraries, reference, top)
}

/// The deck a run of `top` reads, through the projection every run takes.
fn netlist(
    workspace: &ProjectWorkspace,
    libraries: &LibraryManager,
    reference: &CellViewRef,
    top: &SchematicState,
) -> NetlistResult {
    let projection = workspace
        .design_projection(libraries, reference, top)
        .expect("the fixture resolves");
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_design_projection(
        libraries.catalog(),
        &projection,
    );
    let result = rspice_simulation::netlist_gen::generate_netlist_hierarchical(
        projection.root_schematic().expect("the root is drawn"),
        &[],
        &hierarchy,
        &NetlistSourceData::new(&crate::simulation::table_route::SourceFiles),
    );
    assert!(
        result.errors.is_empty(),
        "{:?}\n{}",
        result.errors,
        result.netlist
    );
    result
}

/// The deck's card for `name`, outside every `.subckt` body.
fn card<'a>(netlist: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{} ", name.to_ascii_lowercase());
    let mut depth = 0_usize;
    netlist.lines().find(|line| {
        let folded = line.trim_start().to_ascii_lowercase();
        if folded.starts_with(".subckt ") {
            depth += 1;
        } else if folded.starts_with(".ends") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && folded.starts_with(&needle) {
            return true;
        }
        false
    })
}

fn part(top: &SchematicState, name: &str) -> u64 {
    top.document()
        .components
        .iter()
        .find(|component| component.name == name)
        .expect("the fixture places the part")
        .id
}

#[test]
fn an_excluded_resistor_leaves_the_netlist_and_its_nets_stay() {
    let (workspace, libraries, reference, mut top) = divider();
    let before = netlist(&workspace, &libraries, &reference, &top);
    assert!(card(&before.netlist, "R2").is_some(), "{}", before.netlist);

    let r2 = part(&top, "R2");
    assert_eq!(top.set_excluded_from_simulation(&[r2], true), 1);
    let after = netlist(&workspace, &libraries, &reference, &top);

    assert_eq!(card(&after.netlist, "R2"), None, "{}", after.netlist);
    assert!(
        !after.netlist.to_ascii_lowercase().contains("r2"),
        "the deck states nothing for an excluded part, not even a comment:\n{}",
        after.netlist
    );
    assert_eq!(
        card(&after.netlist, "R1"),
        card(&before.netlist, "R1"),
        "the part beside it keeps its card and its nets"
    );
    let mut nets_before = before.nets.keys().collect::<Vec<_>>();
    let mut nets_after = after.nets.keys().collect::<Vec<_>>();
    nets_before.sort();
    nets_after.sort();
    assert_eq!(nets_after, nets_before, "every net the part touched stays");
    assert!(
        top.document()
            .components
            .iter()
            .any(|component| component.id == r2),
        "the part stays on the sheet"
    );
}

#[test]
fn excluding_a_subcircuit_instance_drops_its_call_and_its_definition() {
    let (workspace, libraries, reference, mut top) = divider();
    let before = netlist(&workspace, &libraries, &reference, &top);
    assert!(
        card(&before.netlist, INSTANCE_NAME).is_some(),
        "{}",
        before.netlist
    );
    assert!(before.netlist.to_ascii_lowercase().contains(".subckt amp"));

    let instance = part(&top, INSTANCE_NAME);
    top.set_excluded_from_simulation(&[instance], true);
    let after = netlist(&workspace, &libraries, &reference, &top);

    assert_eq!(
        card(&after.netlist, INSTANCE_NAME),
        None,
        "{}",
        after.netlist
    );
    assert!(
        !after.netlist.to_ascii_lowercase().contains(".subckt amp"),
        "a master nothing in the run places is not defined:\n{}",
        after.netlist
    );
    assert!(card(&after.netlist, "R1").is_some());
}

#[test]
fn undo_puts_an_excluded_part_back_in_the_netlist() {
    let (workspace, libraries, reference, mut top) = divider();
    top.init_undo_history();
    let r2 = part(&top, "R2");
    top.set_excluded_from_simulation(&[r2], true);
    assert_eq!(
        card(
            &netlist(&workspace, &libraries, &reference, &top).netlist,
            "R2"
        ),
        None
    );

    assert!(top.undo());
    let restored = netlist(&workspace, &libraries, &reference, &top);
    assert!(
        card(&restored.netlist, "R2").is_some(),
        "{}",
        restored.netlist
    );
    assert!(
        top.document()
            .components
            .iter()
            .all(|component| !component.is_excluded_from_simulation())
    );
}

#[test]
fn an_output_naming_an_excluded_part_or_instance_says_it_is_excluded() {
    use rspice_simulation::output_contract::selection::{
        projection_occurrence_nets, unknown_signal,
    };
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};
    let (workspace, libraries, reference, mut top) = divider();
    let left_out = [part(&top, "R2"), part(&top, INSTANCE_NAME)];
    top.set_excluded_from_simulation(&left_out, true);
    let projection = workspace
        .design_projection(&libraries, &reference, &top)
        .expect("the fixture resolves");
    let occurrences =
        projection_occurrence_nets(libraries.catalog(), &projection, std::sync::Arc::default());
    let reason = |expression: &str| {
        let output = SavedOutput::new(
            "probe",
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("a valid output");
        unknown_signal(&output, &occurrences, "top")
    };

    assert_eq!(
        reason("I(R2)").as_deref(),
        Some("Part R2 is excluded from simulation")
    );
    assert_eq!(
        reason("V(x1.a)").as_deref(),
        Some("Instance /x1 is excluded from simulation")
    );
    assert_eq!(reason("I(R1)"), None, "the part beside it is the run's");
}
