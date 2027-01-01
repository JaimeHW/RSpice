//! When live checking runs, what it states, and how it composes with the
//! explicit checks on the one list.

use crate::workbench::app_state::AppState;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::time_compat::Instant;
use rspice_app_state::workbench::app_state::design_checks::DiagnosticInputs;
use rspice_app_state::workbench::app_state::diagnostic_store::listing;
use rspice_app_state::workbench::app_state::waivers::WaiverAction;
use rspice_app_state::workbench::preferences::TogglePreference;

fn open_state() -> AppState {
    let mut state = AppState::default();
    state.open_project_session();
    state
}

/// The design-rule rows the page lists, as (identity, rule, object, current,
/// waived).
fn rows(state: &AppState) -> Vec<(uuid::Uuid, String, String, bool, bool)> {
    let listed = listing::listing(state);
    (0..listed.len())
        .filter_map(|index| listed.row(index))
        .filter(|row| row.producer == "rspice.design.rules")
        .map(|row| {
            (
                row.id,
                row.code.to_owned(),
                row.subject.clone(),
                row.current(),
                row.waived(),
            )
        })
        .collect()
}

/// The rows about what is called `name`: a wire, or a part's pins, each by
/// itself or the part where one row states several.
fn rows_about(state: &AppState, name: &str) -> Vec<(uuid::Uuid, String, String, bool, bool)> {
    rows(state)
        .into_iter()
        .filter(|(_, _, object, _, _)| {
            object == name
                || *object == format!("Component {name}")
                || object.contains(&format!(" {name}."))
        })
        .collect()
}

/// Draw a wire nothing touches, which the live rules report, and let the edit
/// settle. Returns what a finding calls it.
fn draw_loose_wire(state: &mut AppState, at: Instant, x: i32) -> String {
    let _ = state.refresh_live_checks(at);
    let points = vec![Point::new(x, 800), Point::new(x + 40, 800)];
    let wire = state.model.schematic.add_wire(points).expect("drawn");
    settle(state, at);
    format!("Wire #{wire}")
}

/// Place a resistor nothing is wired to and let the edit settle. Returns its
/// reference designator.
fn place_open_resistor(state: &mut AppState, at: Instant, x: i32) -> String {
    let _ = state.refresh_live_checks(at);
    let id = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(x, 400));
    settle(state, at);
    state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| component.name.clone())
        .expect("the resistor is placed")
}

fn settle(state: &mut AppState, at: Instant) {
    let wait = state
        .refresh_live_checks(at)
        .expect("an edit waits for the drawing to settle");
    assert_eq!(state.refresh_live_checks(at + wait), None);
}

#[test]
fn an_edit_is_checked_once_it_settles_and_a_frame_without_one_checks_nothing() {
    let mut state = open_state();
    let start = Instant::now();
    assert_eq!(state.refresh_live_checks(start), None);

    let points = vec![Point::new(400, 400), Point::new(440, 400)];
    state.model.schematic.add_wire(points).expect("drawn");
    let wait = state
        .refresh_live_checks(start)
        .expect("the edit waits for the drawing to settle");
    assert!(rows(&state).is_empty(), "nothing is checked while it moves");
    assert_eq!(state.refresh_live_checks(start + wait), None);
    let found = rows(&state);
    assert!(
        !found.is_empty() && found.iter().all(|(_, _, _, current, _)| *current),
        "{found:?}"
    );
    assert!(found.iter().all(|(_, code, _, _, _)| {
        rspice_design::drc::LIVE_RULES
            .iter()
            .any(|rule| rule.rule_code() == code)
    }));

    let published = state.model.design_checks.published;
    for frame in 2..8 {
        assert_eq!(state.refresh_live_checks(start + wait * frame), None);
    }
    assert_eq!(
        state.model.design_checks.published, published,
        "a frame with no edit checks nothing"
    );
}

/// A drawing states its findings in the frame that opens or restores it,
/// with no edit made. They stand while something it does not use is made or
/// drawn elsewhere, and it is looked at again when a cell it places changes.
#[test]
fn an_opened_drawing_states_its_findings_and_keeps_them_while_nothing_it_uses_changes() {
    use rspice_app_state::state::{
        Cell, CellViewRef, Component, LibraryCellInstance, View, ViewType,
    };

    let mut state = open_state();
    let front = state.model.workspace.content.active_schematic_reference();
    let library = front.library.clone();
    let cell_of = |name: &str| {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        cell
    };
    let add = |state: &mut AppState, name: &str| {
        let buffer = CellViewRef::new(&library, name, "schematic").key();
        let drawings = &mut state.model.workspace.content.schematic_buffers;
        drawings.insert(buffer, Default::default());
        let libraries = &mut state.model.library_manager;
        let mut edit = libraries.edit_library(&library).expect("its library");
        edit.add_cell(cell_of(name));
    };
    add(&mut state, "used");
    let binding = LibraryCellInstance::new(&library, "used", "schematic");
    let placed = Component::new(8, ComponentType::CellInstance, Point::new(200, 0))
        .with_library_cell(binding);
    let drawing = state.model.schematic.document_mut_for_test();
    drawing.components = vec![placed];
    let points = vec![Point::new(0, 800), Point::new(40, 800)];
    drawing.wires = vec![rspice_app_state::state::Wire::new(7, points)];

    let start = Instant::now();
    assert_eq!(state.refresh_live_checks(start), None);
    let found = rows(&state);
    assert!(!found.is_empty(), "the loose wire is stated");
    assert!(found.iter().all(|(_, _, _, current, _)| *current));
    let checks = state.model.design_checks.published;

    add(&mut state, "another");
    assert_eq!(rows(&state), found, "a cell it does not place");
    assert_eq!(state.refresh_live_checks(start), None);
    assert_eq!(state.model.design_checks.published, checks);

    let libraries = &mut state.model.library_manager;
    let mut edit = libraries.edit_library(&library).expect("its library");
    edit.add_view("used", View::new("symbol", ViewType::Symbol))
        .expect("the placed cell");
    assert_eq!(state.refresh_live_checks(start), None);
    assert_eq!(state.model.design_checks.published, checks + 1);
    assert!(rows(&state).iter().all(|(_, _, _, current, _)| *current));
    for _ in 0..3 {
        assert_eq!(state.refresh_live_checks(start), None);
    }
    assert_eq!(state.model.design_checks.published, checks + 1);
}

#[test]
fn a_finding_fixed_while_drawing_leaves_at_once_and_check_design_lists_it_nowhere() {
    let mut state = open_state();
    let start = Instant::now();
    let name = draw_loose_wire(&mut state, start, 400);
    assert!(!rows_about(&state, &name).is_empty());

    select_the_loose_wire(&mut state);
    assert!(state.model.schematic.delete_selection());
    settle(&mut state, start);
    assert!(rows_about(&state, &name).is_empty(), "{:?}", rows(&state));

    state.check_design().expect("the design checks");
    assert!(rows_about(&state, &name).is_empty(), "{:?}", rows(&state));
}

/// A part just placed is not wired yet, which is no finding: its pins are
/// marked and nothing lists or counts them. A check asks for them, and then
/// the part is one row that names them, counts once and is waived as one,
/// and that stands as the drawing goes on. The next part is quiet again.
#[test]
fn the_pins_of_a_part_not_wired_yet_are_no_findings_until_a_check_asks() {
    let mut state = open_state();
    let start = Instant::now();
    let name = place_open_resistor(&mut state, start, 400);
    let quiet = |state: &AppState| {
        let pins = state.model.design_checks.unwired.iter();
        pins.map(|pin| pin.location.display()).collect::<Vec<_>>()
    };
    assert!(rows_about(&state, &name).is_empty(), "{:?}", rows(&state));
    assert_eq!(marked_about(&state, &name), Some(Vec::new()));
    let pins = quiet(&state);
    assert_eq!(pins.len(), 2, "{pins:?}");
    assert!(pins.iter().all(|pin| pin.contains(&format!(" {name}."))));

    state
        .check_active_cellview()
        .expect("the open cellview checks");
    assert!(quiet(&state).is_empty());
    let row = rows_about(&state, &name);
    assert_eq!(row.len(), 1, "{row:?}");
    let checked = state.model.design_checks.drc_results.as_ref();
    let checked = checked.expect("the drawing is checked");
    let counted = checked.summary().total;
    assert_eq!(counted + 1, checked.total_count(), "its pins count once");

    let next = place_open_resistor(&mut state, start, 900);
    assert_eq!(rows_about(&state, &name), row, "asked about already");
    assert!(rows_about(&state, &next).is_empty(), "{:?}", rows(&state));
    assert_eq!(quiet(&state).len(), 2);

    let subject = state.model.workspace.content.active_schematic_reference();
    let batch = (state.model.diagnostics).batch(&DiagnosticInputs::LiveCheck { subject });
    let records = batch.expect("the live pass is published").records.iter();
    let target = records
        .filter(|record| record.canonical.diagnostic_id == row[0].0)
        .find_map(|record| match &record.waiver_action {
            Some(WaiverAction::Waive(target)) => Some(target.clone()),
            _ => None,
        })
        .expect("the row may be waived");
    state
        .waive_finding(&target, "left open by design")
        .expect("the waiver is recorded");
    let waived = rows_about(&state, &name);
    assert_eq!(waived.len(), 2, "each pin has its own waiver: {waived:?}");
    assert!(waived.iter().all(|row| row.4), "{waived:?}");
    assert_eq!(quiet(&state).len(), 2, "the next part's");
}

/// A bus is tapped before a wire is drawn from the tap, so a tap just placed
/// is as quiet as an open pin: marked, and neither listed nor counted until a
/// check asks. The next tap is quiet again.
#[test]
fn a_bus_tap_not_wired_yet_is_no_finding_until_a_check_asks() {
    use rspice_app_state::state::{BusDeclaration, BusSlice, BusTapOrientation};
    let mut state = open_state();
    let start = Instant::now();
    let _ = state.refresh_live_checks(start);
    let bus = (state.model.schematic)
        .add_bus(
            vec![Point::new(400, 400), Point::new(600, 400)],
            Some(BusDeclaration::parse("DATA[3:0]").expect("the bus's name")),
        )
        .expect("the bus is drawn");
    let tap = |state: &mut AppState, bit: &str, x: i32| {
        let slice = BusSlice::parse(bit).expect("the bit");
        let (from, to) = (Point::new(x, 400), Point::new(x, 420));
        let id = (state.model.schematic)
            .place_bus_tap(bus, from, to, slice, BusTapOrientation::Down)
            .expect("the bus is tapped");
        settle(state, start);
        format!("Bus tap #{id}")
    };
    let quiet = |state: &AppState| state.model.design_checks.unwired.len();

    let first = tap(&mut state, "DATA[3]", 440);
    assert!(rows_about(&state, &first).is_empty(), "{:?}", rows(&state));
    assert_eq!(quiet(&state), 1);
    state
        .check_active_cellview()
        .expect("the open cellview checks");
    assert_eq!(rows_about(&state, &first).len(), 1, "{:?}", rows(&state));
    assert_eq!(quiet(&state), 0);

    let second = tap(&mut state, "DATA[2]", 480);
    assert_eq!(rows_about(&state, &first).len(), 1, "asked about already");
    assert!(rows_about(&state, &second).is_empty(), "{:?}", rows(&state));
    assert_eq!(quiet(&state), 1);
}

/// A live finding and a check of the cellview's finding of the same rule and
/// object are one finding under one identity, whichever stated it last.
#[test]
fn a_live_finding_and_the_cellview_check_of_it_are_one_row() {
    let mut state = open_state();
    let start = Instant::now();
    let name = draw_loose_wire(&mut state, start, 400);
    let live = rows_about(&state, &name);
    assert!(!live.is_empty());
    let identities = |rows: &[(uuid::Uuid, String, String, bool, bool)]| {
        let mut identities = rows.iter().map(|row| row.0).collect::<Vec<_>>();
        identities.sort();
        identities
    };

    state
        .check_active_cellview()
        .expect("the open cellview checks");
    let checked = rows_about(&state, &name);
    assert_eq!(identities(&checked), identities(&live), "{checked:?}");

    // Another edit: the live pass takes the findings back, still once each.
    let _ = draw_loose_wire(&mut state, start, 900);
    let again = rows_about(&state, &name);
    assert_eq!(identities(&again), identities(&live), "{again:?}");
    assert!(again.iter().all(|(_, _, _, current, _)| *current));
}

/// What the canvas marks, as (rule, object, location), or `None` while it
/// marks nothing because the drawing has moved since its findings were found.
type Marker = (String, String, String);

fn marked(state: &AppState) -> Option<Vec<Marker>> {
    let result = state.model.design_checks.drc_results.as_ref()?;
    (state.model.design_checks.drc_checked_version == state.model.schematic.topology_version())
        .then(|| {
            result
                .violations()
                .iter()
                .map(|violation| {
                    (
                        violation.violation_type.rule_code().to_owned(),
                        violation.location.display(),
                        format!("{:?}", violation.location),
                    )
                })
                .collect()
        })
}

/// The markers about the component named `name`.
fn marked_about(state: &AppState, name: &str) -> Option<Vec<Marker>> {
    marked(state).map(|markers| {
        markers
            .into_iter()
            .filter(|(_, object, _)| object == name || object.contains(&format!(" {name}.")))
            .collect()
    })
}

fn select_the_loose_wire(state: &mut AppState) {
    let schematic = &mut state.model.schematic;
    let wire = schematic.document().wires.last().expect("drawn").id;
    schematic.session.editor.selection.select_only_wire(wire);
}

fn select_component_named(state: &mut AppState, name: &str) {
    let id = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == name)
        .map(|component| component.id)
        .expect("the component is placed");
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
}

/// The canvas marks what the page lists: a finding fixed while drawing loses
/// its marker with its row, though the check of the cellview that found it
/// had marked it.
#[test]
fn a_finding_fixed_while_drawing_loses_its_marker_at_once() {
    let mut state = open_state();
    let start = Instant::now();
    let name = draw_loose_wire(&mut state, start, 400);
    let sorted = |mut markers: Vec<Marker>| {
        markers.sort();
        markers
    };
    let live = sorted(marked_about(&state, &name).expect("the live pass is marked"));
    assert!(!live.is_empty());
    state
        .check_active_cellview()
        .expect("the open cellview checks");
    assert_eq!(marked_about(&state, &name).map(sorted), Some(live));

    select_the_loose_wire(&mut state);
    assert!(state.model.schematic.delete_selection());
    assert_eq!(marked(&state), None, "a drawing that moved marks nothing");
    settle(&mut state, start);
    assert_eq!(marked_about(&state, &name), Some(Vec::new()));
    assert!(rows_about(&state, &name).is_empty());
}

/// A finding both passes state is marked once, by the newer; and once the
/// drawing moves, the older pass's marker is not left where the finding was.
#[test]
fn a_finding_a_live_pass_restated_is_marked_once_where_it_now_is() {
    let mut state = open_state();
    let start = Instant::now();
    let name = place_open_resistor(&mut state, start, 400);
    state
        .check_active_cellview()
        .expect("the open cellview checks");
    let subject = state.model.workspace.content.active_schematic_reference();
    // Both passes describe the drawing; the live one is the newer.
    state
        .run_live_check(subject.clone())
        .expect("the drawing checks live");
    let both = marked_about(&state, &name).expect("both passes are current");
    let distinct = both
        .iter()
        .map(|(code, object, _)| (code.clone(), object.clone()))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(distinct.len(), both.len(), "marked twice: {both:?}");
    assert!(!both.is_empty());

    // Turned, its pins are open where they now are.
    select_component_named(&mut state, &name);
    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&state);
    assert!(
        rspice_app_design::schematic::view::selection_transform::transform_selection_on_active_sheet(
            &mut state.model,
            &mut state.workbench,
            &symbols,
            rspice_app_design::schematic::view::selection_transform::SelectionTransform::RotateClockwise,
        )
    );
    settle(&mut state, start);
    let turned = marked_about(&state, &name).expect("the live pass is current");
    let live_now = state
        .current_live_receipt(&subject)
        .expect("the live pass describes the drawing")
        .result
        .violations()
        .iter()
        .filter(|violation| violation.location.display().contains(&format!(" {name}.")))
        .map(|violation| format!("{:?}", violation.location))
        .collect::<Vec<_>>();
    assert_eq!(
        turned
            .iter()
            .map(|(_, _, location)| location.clone())
            .collect::<Vec<_>>(),
        live_now,
        "every marker is the live pass's"
    );
    assert!(
        both.iter().any(|old| !turned.contains(old)),
        "turning it moved a finding: {both:?} {turned:?}"
    );
}

#[test]
fn a_waiver_applies_to_a_live_finding_as_to_any_other() {
    let mut state = open_state();
    let start = Instant::now();
    let name = draw_loose_wire(&mut state, start, 400);
    let subject = state.model.workspace.content.active_schematic_reference();
    let (id, target) = state
        .model
        .diagnostics
        .batch(&DiagnosticInputs::LiveCheck { subject })
        .expect("the live pass is published")
        .records
        .iter()
        .find_map(|record| match &record.waiver_action {
            Some(WaiverAction::Waive(target)) => {
                Some((record.canonical.diagnostic_id, target.clone()))
            }
            _ => None,
        })
        .expect("a loose wire may be waived");

    state
        .waive_finding(&target, "left open by design")
        .expect("the waiver is recorded");

    let waived = rows_about(&state, &name)
        .into_iter()
        .find(|row| row.0 == id)
        .expect("the waived finding is still listed");
    assert!(waived.4, "{waived:?}");
}

/// Turning live checking off withdraws what the live passes stated, and
/// gives back what they had taken over: a check of the cellview that still
/// describes the drawing states its findings again, so a finding the run
/// gate still counts never leaves the list.
#[test]
fn turning_live_checking_off_withdraws_its_findings() {
    let mut state = open_state();
    let start = Instant::now();
    let name = draw_loose_wire(&mut state, start, 400);
    assert!(!rows_about(&state, &name).is_empty());
    let live_only = rows_about(&state, &name).len();

    // An explicit check, then a live pass of the same unedited drawing — an
    // edit and its undo — which takes the live rules' findings over.
    state
        .check_active_cellview()
        .expect("the open cellview checks");
    let subject = state.model.workspace.content.active_schematic_reference();
    state
        .run_live_check(subject)
        .expect("the live rules check the drawing");
    let explicit = rows_about(&state, &name).len();
    assert!(explicit >= live_only);

    state
        .model
        .preferences
        .set_toggle(TogglePreference::IncrementalConnectivityChecks, false);
    assert_eq!(state.refresh_live_checks(start), None);
    assert_eq!(
        rows_about(&state, &name).len(),
        explicit,
        "the check of the cellview states its findings again: {:?}",
        rows(&state)
    );
    assert!(
        state.model.design_checks.live.is_empty(),
        "no live pass is left standing"
    );

    // Without an explicit check, nothing is left.
    let mut state = open_state();
    place_open_resistor(&mut state, start, 400);
    state
        .model
        .preferences
        .set_toggle(TogglePreference::IncrementalConnectivityChecks, false);
    assert_eq!(state.refresh_live_checks(start), None);
    assert!(rows(&state).is_empty());
}

/// A drawing under a configuration that does not resolve cannot be checked
/// at any edit. That is said once, as the failed job it is, not at every
/// edit after.
#[test]
fn a_drawing_that_cannot_be_checked_says_so_once() {
    let mut state = open_state();
    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(rspice_app_state::state::ConfigurationSetDefinition {
            name: "Unresolvable DUT".to_owned(),
            root,
            dut_path: "/XABSENT".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: rspice_app_state::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                rspice_app_state::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: rspice_app_state::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "live check test".to_owned(),
        })
        .expect("the fixture configuration is well formed");
    let start = Instant::now();
    let _ = state.refresh_live_checks(start);
    for x in [400, 600] {
        state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::new(x, 400));
        settle(&mut state, start);
    }

    let said = state
        .model
        .log_buffer
        .entries()
        .filter(|entry| entry.message.starts_with("Live checks could not run: "))
        .collect::<Vec<_>>();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(
        said[0].severity,
        rspice_app_state::diagnostics::LogSeverity::Error
    );
    assert!(said[0].message.contains("XABSENT"), "{}", said[0].message);
}
