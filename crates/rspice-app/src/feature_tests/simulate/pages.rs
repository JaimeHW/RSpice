//! One Check: one command with a key, offered by the run chip and the menus.
//! No toolbar, page or analysis offers a validate of its own, a check that
//! passed states nothing, and Check finds what those buttons found.

use crate::workbench::RSpiceApp;
use rspice_app_runs::workbench::app_state::run_preflight::PreflightCurrency;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_simulate::workbench::surfaces::simulate::pages::preflight_currency;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::state::{
    PreflightIssue, PreflightRemediation, PreflightReport, PreparedPreflightContract,
};
use rspice_ui_kit::raster::HeadlessContext as _;

fn current_report(
    state: &crate::workbench::AppState,
    blockers: Vec<PreflightIssue>,
    prepared: Option<PreparedPreflightContract>,
) -> PreflightReport {
    let (topology_root, topology_revision, topology_closure) =
        state.model.configured_topology_revision();
    let plan = state.model.active_plan_revision();
    PreflightReport {
        project_revision: state.model.workspace.content.project.revision().get(),
        topology_root,
        topology_revision,
        topology_closure,
        simulation_plan_id: plan.map(|(id, _)| id),
        simulation_plan_revision: plan.map(|(_, revision)| revision),
        blockers,
        advisories: Vec::new(),
        prepared,
    }
}

fn prepared_contract(task_count: usize) -> PreparedPreflightContract {
    PreparedPreflightContract {
        snapshot_digest: rspice_app_state::product::ContentDigest::from_bytes([1; 32]),
        source_digest: rspice_app_state::product::ContentDigest::from_bytes([2; 32]),
        receipt_digest: rspice_app_state::product::ContentDigest::from_bytes([3; 32]),
        receipt_label: "receipt",
        analysis_ids: vec![rspice_app_state::product::ContentDigest::from_bytes(
            [4; 32],
        )],
        task_count,
        saved_output_contract_count: 0,
        pvt_point_count: 1,
        target: "Up to 4 tasks at once".to_owned(),
        save_policy: "Retain engine-produced results",
        model_identity_count: 1,
        memory_warning: None,
    }
}

fn blocker() -> PreflightIssue {
    PreflightIssue {
        check: "Run set".to_owned(),
        headline: None,
        observed: "No analysis is enabled".to_owned(),
        required: Some("One enabled analysis".to_owned()),
        remediation: PreflightRemediation::SimulationPlan { analysis: None },
    }
}

#[test]
fn a_check_report_stands_until_what_it_checked_moves() {
    let mut app = RSpiceApp::test_instance();
    assert_eq!(
        preflight_currency(&app.state.model, &app.state.runs),
        PreflightCurrency::Absent
    );

    app.state.runs.preflight.report = Some(current_report(
        &app.state,
        Vec::new(),
        Some(prepared_contract(3)),
    ));
    assert_eq!(
        preflight_currency(&app.state.model, &app.state.runs),
        PreflightCurrency::Authorized { tasks: 3 }
    );

    app.state.runs.preflight.report = Some(current_report(
        &app.state,
        vec![blocker()],
        Some(prepared_contract(3)),
    ));
    assert_eq!(
        preflight_currency(&app.state.model, &app.state.runs),
        PreflightCurrency::Blocked { blockers: 1 }
    );

    // Anything the report was frozen against moving expires it, and the
    // routes that are not Analyses are exactly where that editing happens.
    let mut stale = current_report(&app.state, Vec::new(), Some(prepared_contract(3)));
    stale.project_revision += 1;
    app.state.runs.preflight.report = Some(stale);
    assert_eq!(
        preflight_currency(&app.state.model, &app.state.runs),
        PreflightCurrency::Expired
    );
}

/// Every word a whole application frame shows: what it announces, by name
/// and by value, and every string it paints.
fn frame_words(app: &mut RSpiceApp) -> String {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut words = String::new();
    // A window is laid out on the frame it opens and painted on the next.
    for _ in 0..2 {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 900.0),
                )),
                ..Default::default()
            },
            |ui| {
                let ctx = ui.ctx().clone();
                app.prepare_frame(&ctx);
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(&ctx);
            },
        );
        words.clear();
        if let Some(update) = &output.platform_output.accesskit_update {
            for (_, node) in &update.nodes {
                for text in [node.label(), node.value()].into_iter().flatten() {
                    words.push_str(text);
                    words.push('\n');
                }
            }
        }
        for clipped in &output.shapes {
            if let egui::epaint::Shape::Text(text) = &clipped.shape {
                words.push_str(text.galley.text());
                words.push('\n');
            }
        }
    }
    words
}

/// Check is one command, named Check, with a key. No Simulate page, the
/// toolbar or an analysis's form offers a check of its own under another
/// name, whatever the last check found, and a check that passed states
/// nothing at all.
#[test]
fn check_is_one_command_and_nothing_else_offers_a_validate() {
    let spec = SimulateCommand::Check.declared_spec();
    assert_eq!(spec.label, "Check");
    assert!(!spec.bindings.is_empty(), "Check has a key");

    type Seed = fn(&mut crate::workbench::AppState);
    let seeds: [(&str, Seed); 3] = [
        ("no check", |_| {}),
        ("a check that passed", |state| {
            state.runs.preflight.report = Some(current_report(
                state,
                Vec::new(),
                Some(prepared_contract(3)),
            ));
        }),
        ("a check that found a problem", |state| {
            state.runs.preflight.report = Some(current_report(
                state,
                vec![blocker()],
                Some(prepared_contract(3)),
            ));
        }),
    ];
    for (standing, seed) in seeds {
        for page in SimulationPage::NAVIGATION {
            let mut app = RSpiceApp::test_instance();
            app.state.open_project_session();
            app.state
                .workbench
                .activate(rspice_app_state::workbench::workspace::Workspace::Simulate);
            app.state.simulate.simulation_page = page;
            seed(&mut app.state);
            let words = frame_words(&mut app);
            for retired in [
                "Validate plan",
                "Run preflight",
                "Rerun preflight",
                "Preflight expired",
                "Preflight blocked",
                "preflight blocked",
                "Check and netlist",
                "Authorized for dispatch",
                "Analysis identities",
            ] {
                assert!(
                    !words.contains(retired),
                    "{page:?} after {standing} shows {retired:?}:\n{words}"
                );
            }
            assert!(
                !words.lines().any(|line| line == "Validate"),
                "{page:?} after {standing} offers an analysis's own Validate"
            );
        }
    }
}

/// An analysis whose stop time does not read is what the analysis's own
/// Validate button refused. Check finds it, against that analysis's Stop time
/// field.
#[test]
fn check_finds_what_an_analysis_validate_found() {
    use rspice_app_state::simulation::plan::AnalysisDraft;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let AnalysisDraft::Transient(setup) = draft {
            setup.stop = "unfinished(".to_owned();
        }
    })
    .expect("the transient analysis takes the edit");

    app.execute_command_key(SimulateCommand::Check.key());
    app.settle_preflight();

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("Check keeps what it found");
    assert!(
        report.blockers.iter().any(|issue| issue.remediation
            == PreflightRemediation::AnalysisField {
                analysis: transient,
                field: "Stop time".to_owned(),
            }),
        "{:?}",
        report.blockers
    );
}
