//! The Checks view over a run with every kind of check: its rows, their
//! order, the filter, and where a row leads.

use super::*;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

/// A run of five SOA rules, an `.ASSERT` broken twice, one that held and an
/// HDL `$warning`, read as the frame reads it.
fn checked_run() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    super::super::raster::seed_soa(&mut harness.model);
    harness
}

/// The shown rows as (target, check, status), in the order the view shows
/// them.
fn shown(harness: &FeatureHarness<SimulateFeature>) -> Vec<(String, String, &'static str)> {
    let checks = harness.model.simulation.verification_checks();
    harness
        .state
        .verification
        .checks_rows
        .rows
        .iter()
        .map(|index| {
            let row = &checks.rows[*index];
            let cells = row_cells(checks, row, false);
            (
                cells[0].text.clone(),
                cells[1].text.clone(),
                status_word(row.status),
            )
        })
        .collect()
}

/// One frame of the Checks view at the review size.
fn draw(harness: &mut FeatureHarness<SimulateFeature>) {
    use super::super::raster::{page_input, page_pass};
    harness
        .wb
        .activate(crate::workbench::state::Workspace::Verify);
    harness.state.verification_page = VerificationPage::Checks;
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let _ = page_pass(&ctx, page_input(Vec::new()), |ui| {
        super::super::show(ui, &mut harness.cx());
    });
}

fn owned(rows: &[(&str, &str, &'static str)]) -> Vec<(String, String, &'static str)> {
    rows.iter()
        .map(|(target, check, status)| ((*target).to_owned(), (*check).to_owned(), *status))
        .collect()
}

/// Every check the run evaluated is a row, worst first: the failures, the
/// SOA rule with the least room leading them; then the warnings; then what
/// passed. Each assertion stretch is its own row.
#[test]
fn the_checks_view_lists_every_check_worst_first() {
    let mut harness = checked_run();
    draw(&mut harness);
    assert_eq!(
        shown(&harness),
        owned(&[
            ("M3", "VDS max", "Fail"),
            ("M1", "VDS max", "Fail"),
            ("V(out)", "out_band", "Fail"),
            ("V(out)", "out_band", "Fail"),
            ("M2", "VDS max", "Warning"),
            ("xtb.ubias", "$warning", "Warning"),
            ("M1", "VGS max", "Pass"),
            ("M4", "ID max", "Pass"),
            ("V(out)", "out_floor", "Pass"),
        ])
    );
    let checks = harness.model.simulation.verification_checks();
    assert_eq!(
        checks_summary(checks),
        Summary::failing("4 violations \u{00b7} 2 warnings \u{00b7} 9 checks")
    );
}

/// A row states when the check broke and for how long: an SOA rule's worst
/// time, an assertion stretch's start and length, an HDL record's time. The
/// record's words are the hover hint on its check, and a run of one point
/// names no point.
#[test]
fn each_row_states_its_time_and_duration() {
    let mut harness = checked_run();
    draw(&mut harness);
    let checks = harness.model.simulation.verification_checks();
    assert_eq!(checks.points.len(), 1, "the fixture ran at one point");
    let cells = |target: &str, check: &str| {
        let order = &harness.state.verification.checks_rows;
        order
            .rows
            .iter()
            .map(|index| row_cells(checks, &checks.rows[*index], false))
            .filter(|cells| cells[0].text == target && cells[1].text == check)
            .collect::<Vec<_>>()
    };
    let words = |cells: &[Cell]| {
        cells
            .iter()
            .map(|cell| cell.text.clone())
            .collect::<Vec<_>>()
    };

    let stretches = cells("V(out)", "out_band");
    assert_eq!(stretches.len(), 2);
    assert_eq!(
        words(&stretches[0]),
        [
            "V(out)".to_owned(),
            "out_band".to_owned(),
            format_scalar(1.9),
            "\u{2014}".to_owned(),
            "\u{2014}".to_owned(),
            format_value(1.2e-7, "s"),
            format_value(1.5e-7 - 1.2e-7, "s"),
            "Fail".to_owned(),
        ]
    );
    assert_eq!(stretches[1][5].text, format_value(3.4e-7, "s"));

    let rule = &cells("M3", "VDS max")[0];
    assert_eq!(rule[2].text, format_value(3.61, "V"));
    assert_eq!(rule[3].text, format_value(3.3, "V"));
    assert_eq!(rule[4].text, "-9.4 %");
    assert_eq!(rule[5].text, format_value(63.0e-9, "s"));

    let record = &cells("xtb.ubias", "$warning")[0];
    assert_eq!(record[5].text, format_value(2.5e-7, "s"));
    assert!(
        format!("{:?}", record[1]).contains("hint: Some(\"bias settled late\")"),
        "the record's words are its check's hint: {:?}",
        record[1]
    );
}

/// A run of several points names each row's point in a column of its own.
#[test]
fn a_run_of_several_points_names_each_rows_point() {
    assert_eq!(check_columns(false).len(), 8);
    let columns = check_columns(true);
    assert_eq!(
        columns
            .iter()
            .map(|column| column.head())
            .collect::<Vec<_>>(),
        [
            "Target", "Check", "Observed", "Limit", "Margin", "When", "Duration", "Point", "Status"
        ]
    );
}

/// Violations only shows the checks the summary counts as violated: a warning
/// is not a violation, so it is left out with what passed.
#[test]
fn violations_only_shows_the_violated_checks() {
    let mut harness = checked_run();
    harness.state.verification.checks_violations_only = true;
    draw(&mut harness);
    let rows = shown(&harness);
    let counts = harness.model.simulation.verification_checks().counts();
    assert_eq!(rows.len(), counts.violations);
    assert!(rows.iter().all(|(_, _, status)| *status == "Fail"));
}

/// The view arrives on its worst check, so the detail beside it is never
/// empty; a check the reader chose stays chosen when the view is drawn again
/// and when the filter orders the rows again.
#[test]
fn the_checks_view_arrives_on_its_first_check_and_keeps_the_readers() {
    let mut harness = checked_run();
    let chosen = |harness: &FeatureHarness<SimulateFeature>| {
        let checks = harness.model.simulation.verification_checks();
        selected_check(&harness.model, &harness.state.verification).map(|row| {
            let cells = row_cells(checks, row, false);
            (cells[0].text.clone(), cells[1].text.clone())
        })
    };
    let named = |target: &str, check: &str| Some((target.to_owned(), check.to_owned()));
    assert_eq!(
        chosen(&harness),
        None,
        "nothing is chosen before the view is drawn"
    );
    draw(&mut harness);
    assert_eq!(chosen(&harness), named("M3", "VDS max"));

    let session = &mut harness.state.verification;
    session
        .checks_table
        .select(1, session.checks_rows.keys.get(1).cloned());
    draw(&mut harness);
    assert_eq!(chosen(&harness), named("M1", "VDS max"));
    harness.state.verification.checks_violations_only = true;
    draw(&mut harness);
    draw(&mut harness);
    assert_eq!(chosen(&harness), named("M1", "VDS max"));
}

/// The shown order is built once per revision of the run's checks and filter:
/// a frame that changed neither orders nothing.
#[test]
fn an_idle_frame_orders_nothing() {
    let mut harness = checked_run();
    draw(&mut harness);
    let built = harness.state.verification.checks_rows.clone();
    let checks = harness.model.simulation.verification_checks();
    let revision = harness.model.simulation.verification_revision();
    let mut order = CheckRowOrder {
        rows: vec![usize::MAX],
        ..built.clone()
    };
    order_rows(&mut order, checks, revision, false);
    assert_eq!(order.rows, [usize::MAX], "nothing changed, nothing rebuilt");
    order_rows(&mut order, checks, revision.wrapping_add(1), false);
    assert_eq!(order.rows, built.rows, "a new revision is ordered again");
}

/// A clean run says how many checks it ran, neutral; one whose checks only
/// warned says so too, and how many warned, behind a warning's mark.
#[test]
fn a_clean_run_summary_is_neutral() {
    let mut harness = checked_run();
    draw(&mut harness);
    let mut checks = harness.model.simulation.verification_checks().clone();
    checks.rows.retain(|row| !row.status.is_violation());
    assert_eq!(
        checks_summary(&checks),
        Summary::warning("5 checks, none violated \u{00b7} 2 warnings")
    );
    checks
        .rows
        .retain(|row| matches!(row.status, CheckStatus::Pass));
    assert_eq!(
        checks_summary(&checks),
        Summary::plain("3 checks, none violated")
    );
}

/// An SOA row leads to its device on the schematic, any other to the deck;
/// both lead to Results.
#[test]
fn a_row_menu_leads_to_where_the_check_is() {
    let mut harness = checked_run();
    draw(&mut harness);
    let checks = harness.model.simulation.verification_checks();
    let labels = |kind: fn(&Check) -> bool| {
        let index = checks
            .rows
            .iter()
            .position(|row| kind(&row.check))
            .expect("the fixture holds the kind");
        menu_for(&checks.rows[index], index, None)
    };
    let soa = labels(|check| matches!(check, Check::Soa(_)));
    assert_eq!(
        soa[0],
        ("Show in schematic", Leave::Schematic("M1".into()), None)
    );
    assert_eq!(soa[1].0, "Open in Results");
    let assertion = labels(|check| matches!(check, Check::Assertion(_)));
    assert!(matches!(
        assertion[0],
        ("Show in deck", Leave::Deck(_), None)
    ));
    let record = labels(|check| matches!(check, Check::Hdl { .. }));
    assert!(matches!(record[0], ("Show in deck", Leave::Deck(_), None)));
}

/// Show in deck opens the deck of the corner the check was made at, and is
/// refused, with the reason, only once that deck is not kept.
#[test]
fn show_in_deck_opens_the_deck_the_check_was_made_on() {
    use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use crate::state::{AnalysisResultProvenance, ExecutedDeck, ExecutedDeckPoint};

    let mut harness = checked_run();
    let corners = [(); 3].map(|()| AnalysisInstanceId::new());
    let provenance = AnalysisResultProvenance::new(
        corners[1],
        ObjectRevision::INITIAL,
        ContentDigest::from_bytes([7; 32]),
        Vec::new(),
    )
    .expect("a result's provenance");
    let run = harness
        .model
        .simulation
        .retained
        .runs
        .iter()
        .next()
        .expect("the fixture's run")
        .id;
    harness
        .model
        .simulation
        .retained
        .run_by_sequence_mut(run)
        .expect("the fixture's run")
        .analyses[0]
        .provenance = Some(provenance);

    let refusal = show_in_deck(&mut harness.cx(), 0).expect_err("no deck is kept yet");
    assert!(refusal.contains("cannot be opened"), "{refusal}");

    harness
        .model
        .simulation
        .retained
        .executed_decks
        .retain(ExecutedDeck {
            run_id: run,
            points: corners
                .iter()
                .enumerate()
                .map(|(at, task)| {
                    ExecutedDeckPoint::new(format!("corner {at}"), "deck\n.end\n", Vec::new())
                        .solved_by(Some(*task))
                })
                .collect(),
        });
    show_in_deck(&mut harness.cx(), 0).expect("the corner's deck is kept");
    let request = harness
        .wb
        .outbox
        .take::<RevealExecutedDeck>()
        .expect("the deck is asked for");
    assert_eq!((request.seq, request.point), (run, 1));
}

#[test]
fn soa_cross_probe_selects_the_exact_schematic_device() {
    let mut harness = SimulateTestHost::harness();
    harness
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            crate::state::Component::new(
                42,
                crate::state::ComponentType::Nmos,
                crate::state::Point::new(10, 20),
            )
            .with_name_value("M1", "NMOS"),
        );

    cross_probe_soa_device(&mut harness.cx(), "m1")
        .expect("device identity cross-probes case-insensitively");

    let shown = harness
        .wb
        .outbox
        .take::<crate::workbench::framework::requests::ShowOnSchematic>()
        .expect("the device is asked for on its sheet");
    assert!(shown.selection.has_component(42));
    assert_eq!(
        harness.wb.workspace,
        crate::workbench::state::Workspace::Design
    );
    assert!(cross_probe_soa_device(&mut harness.cx(), "M404").is_err());
}

/// The SOA limits set up on this view are one plan change, which Undo takes
/// back; limits that do not read are refused and change nothing.
#[test]
fn the_soa_limits_set_up_here_are_one_plan_change() {
    let mut harness = SimulateTestHost::harness();
    let revision = |harness: &FeatureHarness<SimulateFeature>| {
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the default plan")
            .revision()
    };
    let before = revision(&harness);
    let mut limits = crate::simulation::dialog::SoaDialogState::default();
    limits.ensure_initialized();

    super::soa_limits::commit(&mut harness.cx(), Some(limits.clone())).expect("the limits read");
    assert_eq!(harness.model.sim_setup.soa_checks, Some(limits.clone()));
    assert_eq!(Some(revision(&harness)), before.next().ok());

    let mut unread = limits.clone();
    unread.max_vgs = "a volt or so".into();
    assert!(super::soa_limits::commit(&mut harness.cx(), Some(unread)).is_err());
    assert_eq!(harness.model.sim_setup.soa_checks, Some(limits));

    assert!(matches!(harness.model.undo_simulation_setup(), Some(Ok(_))));
    assert_eq!(harness.model.sim_setup.soa_checks, None);
}

/// Switching the check off keeps every limit and rule as it was entered, one
/// that does not read among them, and switching it on again checks them.
#[test]
fn switching_the_soa_check_off_keeps_the_limits() {
    use super::soa_limits::{checks_transients, commit, switch};
    let mut harness = SimulateTestHost::harness();
    let mut limits = None;
    switch(&mut limits, true);
    let entered = limits.as_mut().expect("the check starts with limits");
    entered.max_vgs = "3.3".to_owned();
    entered
        .rules
        .push(crate::simulation::dialog::soa::SoaRuleDraft {
            devices: "M1".to_owned(),
            ..Default::default()
        });
    let entered = entered.clone();
    commit(&mut harness.cx(), limits.clone()).expect("the limits read");

    let stored =
        |harness: &FeatureHarness<SimulateFeature>| harness.model.sim_setup.soa_checks.clone();
    switch(&mut limits, false);
    commit(&mut harness.cx(), limits.clone()).expect("the check is switched off");
    assert!(!checks_transients(stored(&harness).as_ref()));
    switch(&mut limits, true);
    commit(&mut harness.cx(), limits.clone()).expect("the check is switched on");
    assert_eq!(stored(&harness), Some(entered));

    limits.as_mut().expect("the limits").max_vgs = "a volt or so".to_owned();
    assert!(commit(&mut harness.cx(), limits.clone()).is_err());
    switch(&mut limits, false);
    commit(&mut harness.cx(), limits.clone()).expect("nothing is checked against it");
    switch(&mut limits, true);
    assert!(commit(&mut harness.cx(), limits).is_err());
    assert!(!checks_transients(stored(&harness).as_ref()));
}

#[test]
fn a_limit_reads_with_its_si_prefix_on_the_unit() {
    use super::soa_limits::limit_parts;
    let parts = |value, unit| {
        let (digits, unit) = limit_parts(value, unit);
        format!("{digits} {unit}")
    };
    assert_eq!(parts("20m", "A"), "20 mA");
    assert_eq!(parts("3.3", "V"), "3.3 V");
    assert_eq!(parts("4.7u", "A"), "4.7 \u{b5}A");
    assert_eq!(parts("1Meg", "W"), "1 MW");
    assert_eq!(parts(" 2 k ", "V"), "2 kV");
    assert_eq!(parts("1e-3", "A"), "1e-3 A", "an exponent stays as typed");
    assert_eq!(parts("150", "\u{b0}C"), "150 \u{b0}C");
    assert_eq!(
        parts("abc", "V"),
        "abc V",
        "text that does not read stays whole"
    );
}
