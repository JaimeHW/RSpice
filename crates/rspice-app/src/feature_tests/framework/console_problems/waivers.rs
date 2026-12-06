//! Waiving from the page: where the verbs are offered, how the reason is
//! asked for, what a row's tooltip and a copied row say about a waiver, and
//! what recording or removing one does to a run already checked.

use super::*;
use rspice_app_state::workbench::app_state::waivers::WaiverAction;

const REASON: &str = "the stub is a probe point";

/// The hint the empty reason field shows.
const REASON_HINT: &str = "why this finding is accepted";

/// The current finding's record, as the store holds it.
fn current_record(state: &AppState) -> DiagnosticRecord {
    let current = state
        .model
        .diagnostics
        .current_finding()
        .expect("a finding is current");
    let subject = state.model.workspace.content.active_schematic_reference();
    state
        .model
        .diagnostics
        .batch(&DiagnosticInputs::DesignCheck { subject })
        .expect("the checks published")
        .records
        .iter()
        .find(|record| record.canonical.diagnostic_id == current)
        .cloned()
        .expect("the current finding is a design-rule finding")
}

/// Type `text` into whatever holds the keyboard.
fn typed(text: &str) -> egui::RawInput {
    sized(egui::RawInput {
        events: vec![egui::Event::Text(text.to_owned())],
        ..Default::default()
    })
}

/// Open the dangling wire's menu and choose Waive…, then draw the frame the
/// reason is asked for in.
fn ask_to_waive_the_wire(harness: &Harness, state: &mut AppState) -> Render {
    let menu = harness.open_menu(state, "Wire ends open");
    let _ = harness.frame(state, click_exact(&menu, "Waive\u{2026}"));
    harness.frame(state, sized(egui::RawInput::default()))
}

/// Waive... is offered on a finding whose rule may be waived and on no
/// other: the missing parameter is repaired, never accepted.
#[test]
fn waive_is_offered_only_where_the_rule_may_be_waived() {
    let mut state = state_with_design_findings();
    let harness = Harness::new();
    harness.settle(&mut state);
    let offered = harness.open_menu(&mut state, "Wire ends open");
    assert!(
        offered.exact("Waive\u{2026}").is_some(),
        "{:?}",
        offered.texts
    );
    let _ = harness.frame(&mut state, keyed(egui::Key::Escape));
    harness.settle(&mut state);

    let withheld = harness.open_menu(&mut state, "R1 has no resistance");
    assert!(
        withheld.exact("Copy").is_some(),
        "precondition: the menu is open"
    );
    assert!(
        !withheld.has("Waive"),
        "a rule that may not be waived offers no waiver: {:?}",
        withheld.texts,
    );
}

/// The reason is asked for in a popup under the row, with the keyboard
/// already in it, and Waive stays greyed until a reason is typed: pressed on
/// an empty field it records nothing. Typing and Enter record the waiver. The
/// row's tooltip then states the decision — reason, author, time — and its
/// menu offers to take it away, which Remove waiver does.
#[test]
fn a_waiver_is_recorded_from_the_popup_under_its_row_and_removed_from_its_menu() {
    let mut state = state_with_design_findings();
    let wire = reported(&state)[1];
    let harness = Harness::new();
    harness.settle(&mut state);
    let asked = ask_to_waive_the_wire(&harness, &mut state);
    assert!(
        asked.has(REASON_HINT),
        "the reason is asked for: {:?}",
        asked.texts
    );
    let row = asked.cell("Wire ends open").expect("the row is printed");
    let hint = asked.cell(REASON_HINT).expect("the field is painted");
    assert!(
        hint.top() >= row.bottom() - 0.5 && hint.top() - row.bottom() < 3.0 * row.height(),
        "the popup stands under the row it waives: {row:?} {hint:?}",
    );
    assert_eq!(state.model.diagnostics.current_finding(), Some(wire));

    let _ = harness.frame(&mut state, click_exact(&asked, "Waive"));
    harness.settle(&mut state);
    assert!(
        state.model.schematic.document().waivers.is_empty(),
        "Waive records nothing while the reason is empty",
    );
    assert!(
        state.workbench.problems_view.waiving.is_some(),
        "and the reason is still asked for",
    );

    // The press took the keyboard out of the field, as a press anywhere does:
    // the reader clicks back into it.
    let asked = harness.frame(&mut state, sized(egui::RawInput::default()));
    let _ = harness.frame(&mut state, click_on(&asked, REASON_HINT));
    let _ = harness.frame(&mut state, typed(REASON));
    let _ = harness.frame(&mut state, keyed(egui::Key::Enter));
    harness.settle(&mut state);

    let record = current_record(&state);
    let waiver = record
        .canonical
        .suppression
        .as_ref()
        .expect("Enter records the waiver");
    assert_eq!(waiver.reason, REASON);
    assert_eq!(state.model.schematic.document().waivers.entries().len(), 1);
    assert!(
        state.workbench.problems_view.waiving.is_none(),
        "the draft is closed"
    );
    let closed = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(!closed.has(REASON_HINT), "and the popup with it");

    let line = format!("Waived \u{00b7} {}", waiver_text(waiver));
    let hovered = harness.hover(&mut state, "Wire ends open");
    assert!(
        hovered
            .tooltip()
            .is_some_and(|tooltip| tooltip.contains(&line)),
        "{line:?} in {:?}",
        hovered.tooltip(),
    );

    let menu = harness.open_menu(&mut state, "Wire ends open");
    let _ = harness.frame(&mut state, click_exact(&menu, "Remove waiver"));
    harness.settle(&mut state);
    assert!(state.model.schematic.document().waivers.is_empty());
    assert!(!current_record(&state).waived());
}

/// The popup's Waive records the reason typed, as Enter does.
#[test]
fn the_popups_waive_records_the_reason_typed() {
    let mut state = state_with_design_findings();
    let harness = Harness::new();
    harness.settle(&mut state);
    let _ = ask_to_waive_the_wire(&harness, &mut state);
    let _ = harness.frame(&mut state, typed(REASON));
    let typed = harness.frame(&mut state, sized(egui::RawInput::default()));
    let _ = harness.frame(&mut state, click_exact(&typed, "Waive"));
    harness.settle(&mut state);
    assert_eq!(
        current_record(&state)
            .canonical
            .suppression
            .map(|waiver| waiver.reason),
        Some(REASON.to_owned()),
    );
}

/// Escape and Cancel abandon the reason without recording anything, and so
/// does a press outside the popup. A reason being written also goes when the
/// reader stands on another finding: it is never recorded against a finding
/// it was not written for.
#[test]
fn a_reason_is_abandoned_by_escape_cancel_a_press_outside_and_standing_elsewhere() {
    let mut state = state_with_design_findings();
    let harness = Harness::new();
    harness.settle(&mut state);
    let abandoned = |state: &AppState, how: &str| {
        assert!(
            state.workbench.problems_view.waiving.is_none(),
            "{how} abandons it"
        );
        assert!(state.model.schematic.document().waivers.is_empty());
    };

    let _ = ask_to_waive_the_wire(&harness, &mut state);
    let _ = harness.frame(&mut state, typed(REASON));
    let _ = harness.frame(&mut state, keyed(egui::Key::Escape));
    harness.settle(&mut state);
    abandoned(&state, "Escape");
    let closed = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(!closed.has(REASON_HINT), "{:?}", closed.texts);

    let asked = ask_to_waive_the_wire(&harness, &mut state);
    let _ = harness.frame(&mut state, click_exact(&asked, "Cancel"));
    harness.settle(&mut state);
    abandoned(&state, "Cancel");

    let _ = ask_to_waive_the_wire(&harness, &mut state);
    let _ = harness.frame(&mut state, clicked(egui::pos2(WIDTH - 8.0, HEIGHT - 8.0)));
    harness.settle(&mut state);
    abandoned(&state, "a press outside the popup");

    let _ = ask_to_waive_the_wire(&harness, &mut state);
    assert!(
        state.workbench.problems_view.waiving.is_some(),
        "precondition: asked"
    );
    let missing = reported(&state)[0];
    state.model.diagnostics.set_current_finding(Some(missing));
    harness.settle(&mut state);
    abandoned(&state, "standing on another finding");
}

/// The menu waives the row it was opened on, whichever row is current: the
/// row becomes current and the reason is asked for under it.
#[test]
fn the_row_menu_waives_the_row_it_was_opened_on() {
    let mut state = state_with_design_findings();
    let [missing, wire] = reported(&state)[..] else {
        panic!("two findings");
    };
    state.model.diagnostics.set_current_finding(Some(missing));
    let harness = Harness::new();
    harness.settle(&mut state);
    let asked = ask_to_waive_the_wire(&harness, &mut state);
    assert_eq!(state.model.diagnostics.current_finding(), Some(wire));
    assert_eq!(
        state
            .workbench
            .problems_view
            .waiving
            .as_ref()
            .map(|draft| draft.finding),
        Some(wire),
        "the menu opens the reason for the row it was opened on",
    );
    assert!(asked.has(REASON_HINT), "{:?}", asked.texts);
}

/// A finding whose waiver is stored in a document the workbench does not edit
/// here — a symbol's pin finding, still current while a schematic is in
/// front — offers its verb greyed and says why, and pressing it asks for no
/// reason that could not be recorded.
#[test]
fn a_waiver_that_cannot_be_recorded_here_is_greyed_with_its_reason() {
    use rspice_app_state::workbench::app_state::waivers::WaiverTarget;

    let mut state = open_state();
    let symbol = rspice_app_state::state::CellViewRef::new("work", "amp", "symbol");
    let finding = record(
        &state,
        "SYMBOL-PIN-OFF-GRID",
        DiagnosticLevel::Warning,
        "Pin off grid: OUT",
    )
    .with_waiver_action(Some(WaiverAction::Waive(WaiverTarget {
        cell_view: symbol.clone(),
        rule: Arc::from("SYMBOL-PIN-OFF-GRID"),
        object: "symbol-pin:OUT".to_owned(),
    })));
    publish(&mut state, vec![finding]);

    let harness = Harness::new();
    harness.settle(&mut state);
    let menu = harness.open_menu(&mut state, "Pin off grid: OUT");
    let reason = format!("Open {} to change its waivers", symbol.display_path());
    let verb = menu
        .exact_cell("Waive\u{2026}")
        .unwrap_or_else(|| panic!("the verb is drawn: {:?}", menu.texts));
    // Pressed and let go over two frames, as a hand does: the reason is said
    // from the press until the pointer leaves the row.
    let button = |pressed| {
        sized(egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(verb.center()),
                egui::Event::PointerButton {
                    pos: verb.center(),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        })
    };
    let _ = harness.frame(&mut state, button(true));
    let _ = harness.frame(&mut state, button(false));
    let pressed = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        pressed.has(&reason),
        "the menu says why beside the row: {:?}",
        pressed.texts
    );
    harness.settle(&mut state);
    assert!(
        state.workbench.problems_view.waiving.is_none(),
        "no reason is asked for a waiver that cannot be recorded"
    );
}

/// A copied row carries the waiver as its last column, and the copied heading
/// names it: a waived finding pasted into a review says who accepted it, why
/// and when.
#[test]
fn a_copied_row_carries_its_waiver() {
    let mut state = open_state();
    let mut waived = record(&state, "T-1", DiagnosticLevel::Error, "a waived error");
    waived.canonical.suppression = Some(waiver("T-1"));
    let open = record(&state, "T-2", DiagnosticLevel::Error, "an open error");
    publish(&mut state, vec![waived, open]);
    let listed = listing(&state);

    let stamp = rspice_app_state::time_compat::utc_stamp(1_760_000_000_000);
    assert!(copy_of(&listed.row(0).expect("listed")).ends_with(&format!(
        "\taccepted at review \u{00b7} ana \u{00b7} {stamp}"
    )),);
    assert!(
        copy_of(&listed.row(1).expect("listed")).ends_with("\tan open error\t"),
        "an unwaived row leaves the column empty",
    );
    let arrangement = Arrangement::build(&listed, &state.workbench.problems_view);
    let copied = copy_of_listed(&listed, &arrangement);
    assert_eq!(
        copied.lines().next(),
        Some("Severity\tRule\tSubject\tProducer\tLocation\tMessage\tWaiver"),
    );
}

/// The voltage divider, runnable as it stands, with two labels the deck
/// folds into one node: an error the run is refused on, and one a waiver may
/// accept. The Console is open on the Problems page.
fn runnable_colliding_app() -> crate::workbench::RSpiceApp {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
        if dimension.kind()
            == rspice_simulation_contract::run_set::RunSetDimensionKind::ProcessSection
        {
            dimension.enabled = false;
        }
    }
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut app.state.model.schematic,
    );
    app.state.provision_test_project_technology_contract();
    app.state
        .model
        .schematic
        .add_net_label(Point::new(600, 600), "sense".to_owned());
    app.state
        .model
        .schematic
        .add_net_label(Point::new(600, 700), "SENSE".to_owned());
    app.state.sync_active_schematic_to_workspace();
    app.state
        .run_active_design_checks()
        .expect("the checks run");
    app.state.workbench.console_visible = true;
    app.state.workbench.console_page =
        rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Problems;
    app
}

/// Make the case collision current.
fn collision_current(state: &mut AppState) {
    let subject = state.model.workspace.content.active_schematic_reference();
    let collision = state
        .model
        .diagnostics
        .batch(&DiagnosticInputs::DesignCheck { subject })
        .expect("the checks published")
        .records
        .iter()
        .find(|record| &*record.key.code == "DRC-CASE-COLLIDING-NET-NAMES")
        .map(|record| record.canonical.diagnostic_id)
        .expect("the collision is found");
    state.model.diagnostics.set_current_finding(Some(collision));
}

/// One frame of the Console dock, as the workbench draws it.
fn console_frame(
    harness: &Harness,
    app: &mut crate::workbench::RSpiceApp,
    input: egui::RawInput,
) -> Render {
    collect(harness.ctx.run_ui(input, |ui| {
        let layout = rspice_app_workbench::workbench::layout::LayoutSpec::resolve(
            1_280.0,
            760.0,
            &app.state.workbench,
        );
        rspice_app_workbench::workbench::docks::console::show(ui, app, layout);
    }))
}

/// Right-click the row printing `text` in the Console dock, and return the
/// frame that draws its menu.
fn console_menu(harness: &Harness, app: &mut crate::workbench::RSpiceApp, text: &str) -> Render {
    let _ = console_frame(harness, app, sized(egui::RawInput::default()));
    let render = console_frame(harness, app, sized(egui::RawInput::default()));
    let _ = console_frame(harness, app, right_click_on(&render, text));
    let _ = console_frame(harness, app, sized(egui::RawInput::default()));
    console_frame(harness, app, sized(egui::RawInput::default()))
}

/// A waiver taken away on the page changes what refuses a run, as applying
/// the rule deck does: the preflight report that let the run through and the
/// run it prepared are both dropped, and the run is refused again.
#[test]
fn a_waiver_removed_on_the_page_drops_preflight_and_the_prepared_run() {
    let mut app = runnable_colliding_app();
    collision_current(&mut app.state);
    let target = match current_record(&app.state).waiver_action {
        Some(WaiverAction::Waive(target)) => target,
        other => panic!("the collision may be waived: {other:?}"),
    };
    app.state
        .waive_finding(&target, REASON)
        .expect("a case collision may be waived");
    assert!(
        app.simulation_controller
            .preflight_run_set(&app.state)
            .is_ok(),
        "precondition: the waived error passes the run gate",
    );
    assert!(app.simulation_controller.retained_run_deck().is_some());
    retain_report(&mut app.state, Vec::new());
    collision_current(&mut app.state);

    let harness = Harness::new();
    let menu = console_menu(&harness, &mut app, "and 'SENSE' differ only");
    let _ = console_frame(&harness, &mut app, click_exact(&menu, "Remove waiver"));

    assert!(app.state.model.schematic.document().waivers.is_empty());
    assert!(
        app.state.runs.preflight.report.is_none(),
        "the report that let the run through no longer stands",
    );
    assert!(
        app.simulation_controller.retained_run_deck().is_none(),
        "nor does the run it prepared",
    );
    assert!(
        app.simulation_controller
            .preflight_run_set(&app.state)
            .is_err(),
        "the error refuses the run again",
    );
}

/// A waiver recorded on the page drops a report that refused the run on the
/// finding it waives, so the next pass judges the design as it now stands.
#[test]
fn a_waiver_recorded_on_the_page_drops_the_report_that_refused_the_run() {
    let mut app = runnable_colliding_app();
    assert!(
        app.simulation_controller
            .preflight_run_set(&app.state)
            .is_err(),
        "precondition: the error refuses the run",
    );
    retain_report(
        &mut app.state,
        vec![rspice_app_state::state::PreflightIssue {
            check: "Schematic validation".to_owned(),
            headline: None,
            observed: "1 design-rule error".to_owned(),
            required: "No error-level design-rule findings".to_owned(),
            remediation: rspice_app_state::state::PreflightRemediation::DesignChecks,
        }],
    );
    collision_current(&mut app.state);

    let harness = Harness::new();
    let menu = console_menu(&harness, &mut app, "and 'SENSE' differ only");
    let _ = console_frame(&harness, &mut app, click_exact(&menu, "Waive\u{2026}"));
    let _ = console_frame(&harness, &mut app, sized(egui::RawInput::default()));
    let _ = console_frame(&harness, &mut app, typed(REASON));
    let asked = console_frame(&harness, &mut app, sized(egui::RawInput::default()));
    let record = asked
        .exact("Waive")
        .expect("the verb that records the reason is drawn");
    let _ = console_frame(&harness, &mut app, clicked(record + egui::vec2(4.0, 4.0)));

    assert_eq!(
        app.state.model.schematic.document().waivers.entries().len(),
        1
    );
    assert!(
        app.state.runs.preflight.report.is_none(),
        "the report that refused the run no longer stands",
    );
    assert!(
        app.simulation_controller
            .preflight_run_set(&app.state)
            .is_ok(),
        "the next pass lets the waived error through",
    );
}

/// Retain a preflight report over the design as it stands, as a pass does,
/// with `blockers` against it.
fn retain_report(state: &mut AppState, blockers: Vec<rspice_app_state::state::PreflightIssue>) {
    let (topology_root, topology_revision, topology_closure) =
        state.model.configured_topology_revision();
    let plan = state.model.active_plan_revision();
    state.runs.preflight.report = Some(rspice_app_state::state::PreflightReport {
        project_revision: state.model.workspace.content.project.revision().get(),
        topology_root,
        topology_revision,
        topology_closure,
        simulation_plan_id: plan.map(|(id, _)| id),
        simulation_plan_revision: plan.map(|(_, revision)| revision),
        blockers,
        advisories: Vec::new(),
        prepared: None,
    });
}

/// The Undo command takes a waiver away and Redo puts it back, and each
/// re-states the finding and drops the preflight checked under the waivers
/// as they stood, as the page does when it records or removes one.
#[test]
fn undo_and_redo_of_a_waiver_re_state_the_finding_and_drop_preflight() {
    // Only the two labels, drawn as one edit: undo then steps back over the
    // waiver and nothing else.
    let mut app = design_app();
    app.state
        .model
        .schematic
        .with_undo("Label the collision", |schematic| {
            schematic.add_net_label(Point::new(600, 600), "sense".to_owned());
            schematic.add_net_label(Point::new(600, 700), "SENSE".to_owned());
        });
    app.state.sync_active_schematic_to_workspace();
    app.state
        .run_active_design_checks()
        .expect("the checks run");
    collision_current(&mut app.state);
    let target = match current_record(&app.state).waiver_action {
        Some(WaiverAction::Waive(target)) => target,
        other => panic!("the collision may be waived: {other:?}"),
    };
    app.state
        .waive_finding(&target, REASON)
        .expect("a case collision may be waived");
    collision_current(&mut app.state);
    assert!(current_record(&app.state).waived());

    retain_report(&mut app.state, Vec::new());
    app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );
    assert!(app.state.model.schematic.document().waivers.is_empty());
    collision_current(&mut app.state);
    assert!(
        !current_record(&app.state).waived(),
        "the finding is stated unwaived without a re-check",
    );
    assert!(
        app.state.runs.preflight.report.is_none(),
        "the report checked under the waiver is dropped",
    );

    retain_report(&mut app.state, Vec::new());
    app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::REDO,
    );
    assert_eq!(
        app.state.model.schematic.document().waivers.entries().len(),
        1
    );
    collision_current(&mut app.state);
    assert!(current_record(&app.state).waived(), "redo puts it back");
    assert!(app.state.runs.preflight.report.is_none());
}
