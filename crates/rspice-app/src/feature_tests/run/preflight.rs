//! What the preflight report is allowed to claim, and where each finding
//! sends the reader.
//!
//! Split from `preflight.rs`: the workflow and the evidence that it holds are
//! separate concerns, and the file was at its line budget.

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::diagnostic_routes::apply_remediation;
use rspice_app_runs::simulation::controller::HeldStage;
use rspice_app_runs::workbench::preflight::{
    collect_report, poll, preparation_remediation, queue_retained_run, start,
    temperature_validity_advisories,
};
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::{
    ModelsPage, PreflightIssue, PreflightRemediation, PreflightReport, PreparedPreflightContract,
    SimulationPage,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;

mod block_cross_probe;
mod connect_rules;
mod directive_note;
mod disk;
mod engine;
mod memory;
mod missing_models;
mod model_files;
mod name_fields;
mod pipeline;
mod renamed_testbench;
mod rule_deck;
mod saved_currents;
mod setup_history;
mod setup_page;
mod specifications;
mod startup;
mod steady_state;
mod stimulus_deck;
mod test_choices_kept;
mod test_stimuli;
mod waivers;

impl RSpiceApp {
    /// Block until the pass in flight has a verdict, and finish it, as the
    /// frame loop would on the frame that finds it.
    /// Wait until the pass's worker has entered `stage`, where a test holds
    /// it.
    pub(crate) fn await_preflight_stage(&self, stage: HeldStage) {
        let name = match stage {
            HeldStage::Checking => "checking",
            HeldStage::Preparing => "preparing",
            HeldStage::EngineChecking => "engine checking",
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while !self
            .simulation_controller
            .preflight_worker_stages()
            .iter()
            .any(|(entered, _)| *entered == name)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker did not reach {name}"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub(crate) fn settle_preflight(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while self.state.runs.preflight.checking.is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the engine pass did not finish"
            );
            poll(&mut self.state, &mut self.simulation_controller);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn prepared_contract() -> PreparedPreflightContract {
    PreparedPreflightContract {
        snapshot_digest: rspice_app_state::product::ContentDigest::from_bytes([1; 32]),
        source_digest: rspice_app_state::product::ContentDigest::from_bytes([2; 32]),
        receipt_digest: rspice_app_state::product::ContentDigest::from_bytes([3; 32]),
        receipt_label: "receipt",
        analysis_ids: vec![rspice_app_state::product::ContentDigest::from_bytes(
            [4; 32],
        )],
        task_count: 1,
        saved_output_contract_count: 0,
        pvt_point_count: 1,
        target: "Up to 4 tasks at once".to_owned(),
        save_policy: "Retain engine-produced results",
        model_identity_count: 1,
        memory_warning: None,
    }
}

/// The plan as a reader who has set it up leaves it: its one-millisecond
/// transient committed as an edit, so a Run press checks the design instead
/// of first choosing the analysis from the drawing's sources.
fn as_the_reader_left_the_plan(state: &mut AppState) {
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let rspice_simulation_contract::analysis_draft::AnalysisDraft::Transient(setup) = draft {
            "1m".clone_into(&mut setup.stop);
        }
    })
    .expect("the transient takes its stop time");
}

fn disable_global_process_axis(state: &mut AppState) {
    for dimension in &mut state.model.sim_setup.run_set.dimensions {
        if dimension.kind()
            == rspice_simulation_contract::run_set::RunSetDimensionKind::ProcessSection
        {
            dimension.enabled = false;
        }
    }
}

#[test]
fn run_command_remains_actionable_and_surfaces_preflight_blockers() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.schematic = rspice_app_state::state::SchematicState::default();
    // A filter left from earlier reading, narrowing the page to nothing the
    // pass will file.
    app.state.workbench.problems_view.text = "no blocker says this".to_owned();
    app.state.workbench.problems_view.producer = Some("rspice.netlist.parser".to_owned());

    assert!(app.command_key_enabled(SimulateCommand::Run.key()));
    app.execute_command_key(SimulateCommand::Run.key());

    // Run records the request rather than calling the workflow, so that
    // the command vocabulary does not have to name a module above it.
    // `frame` serves it in the same pass; this is that hop.
    assert!(
        app.state.runs.preflight.take_run_and_queue_request(),
        "Run must record a preflight-and-queue request for the frame loop"
    );
    start(&mut app.state, &mut app.simulation_controller, true);
    app.settle_preflight();

    assert!(!app.state.model.simulation.execution.trigger_simulation);
    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("Run retains the same blocked report as explicit preflight");
    assert!(!report.blockers.is_empty());
    // The outcome is a Console line from the session, which the notice
    // centre lifts — not a plan receipt, which nothing draws and the notice
    // centre never lifts — and the blockers are on the Problems page rather
    // than in a modal over the design.
    let outcome = app
        .state
        .model
        .log_buffer
        .entries()
        .filter(|entry| entry.message.starts_with("Check found"))
        .last()
        .expect("a blocked pass states its outcome");
    assert_eq!(
        outcome.source,
        rspice_app_state::diagnostics::LogSource::Studio
    );
    assert_eq!(
        outcome.severity,
        rspice_app_state::diagnostics::LogSeverity::Warning
    );
    assert!(
        outcome.message.contains("Nothing was run"),
        "a refused Run press says that nothing ran: {}",
        outcome.message
    );
    assert_eq!(
        app.state.workbench.console_page,
        ConsolePage::Problems,
        "a blocked pass leaves the reader where its findings are listed"
    );
    assert!(app.state.workbench.console_visible);
    assert!(
        !app.state.workbench.problems_view.is_filtered(),
        "a filter from earlier reading must not hide the blockers"
    );
    let blockers: Vec<String> = report
        .blockers
        .iter()
        .map(|issue| issue.observed.clone())
        .collect();
    let listed =
        rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(&app.state);
    let listed_messages: Vec<String> = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.message.to_owned())
        .collect();
    for blocker in &blockers {
        assert!(
            listed_messages.contains(blocker),
            "every blocker stands on the page: {blocker} is missing from {listed_messages:?}"
        );
    }
}

/// A clean pass with the Console collapsed used to show nothing anywhere: its
/// outcome was a plan receipt, which no chrome draws. A check that finds
/// problems says how many, as a session line, and where they are; one that
/// passes says nothing at all.
#[test]
fn a_check_says_what_it_found_and_nothing_when_it_passed() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.console_visible = false;

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    assert!(
        app.state
            .runs
            .preflight
            .report
            .as_ref()
            .is_some_and(|report| !report.blockers.is_empty()),
        "a project with nothing drawn has nothing to run"
    );
    let outcome = app
        .state
        .model
        .log_buffer
        .entries()
        .filter(|entry| entry.message.starts_with("Check found"))
        .last()
        .expect("a check that found problems says so");
    assert_eq!(
        outcome.source,
        rspice_app_state::diagnostics::LogSource::Studio
    );
    assert_eq!(
        outcome.severity,
        rspice_app_state::diagnostics::LogSeverity::Warning
    );
    assert!(
        outcome.message.ends_with("see Problems."),
        "{}",
        outcome.message
    );

    let (mut app, _) = app_with_a_forced_capacitor_island(false);
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    assert!(
        app.state
            .runs
            .preflight
            .report
            .as_ref()
            .is_some_and(|report| report.blockers.is_empty()),
        "{:?}",
        app.state.runs.preflight.report
    );
    assert!(
        !app.state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.starts_with("Check")),
        "a check that passed says nothing"
    );
}

#[test]
fn a_current_retained_report_queues_without_reauthoring_preflight() {
    let mut app = RSpiceApp::test_instance();
    let (topology_root, topology_revision, topology_closure) =
        app.state.model.configured_topology_revision();
    let current_plan = app.state.model.active_plan_revision();
    app.state.runs.preflight.report = Some(PreflightReport {
        project_revision: app.state.model.workspace.content.project.revision().get(),
        topology_root,
        topology_revision,
        topology_closure,
        simulation_plan_id: current_plan.map(|(id, _)| id),
        simulation_plan_revision: current_plan.map(|(_, revision)| revision),
        blockers: Vec::new(),
        advisories: Vec::new(),
        prepared: Some(prepared_contract()),
    });

    let workspace = app.state.workbench.workspace;
    assert!(queue_retained_run(&mut app.state));
    assert!(app.state.model.simulation.execution.trigger_simulation);
    assert_eq!(app.state.workbench.workspace, workspace);
}

#[test]
fn report_collects_all_independent_blocker_classes() {
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    state.model.schematic = rspice_app_state::state::SchematicState::default();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("current project owns a stable plan");
    let transient_id = plan.instances()[0].id();
    plan.set_enabled(transient_id, false)
        .expect("the sole analysis disables");
    rspice_app_runs::workbench::preflight::check_design_and_record(&mut state);

    let report = collect_report(&state);
    let (topology_root, topology_revision, topology_closure) =
        state.model.configured_topology_revision();

    assert!(!report.is_runnable_for(
        state.model.workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        state.model.active_plan_revision(),
    ));
    assert!(report.blockers.iter().any(|issue| issue.check == "Design"));
    assert!(report.blockers.iter().any(|issue| {
        issue.check == "Analyses"
            && issue.observed == "No analysis in this test is switched on."
            && issue.remediation == PreflightRemediation::SimulationPlan { analysis: None }
    }));
    assert!(
        !report
            .blockers
            .iter()
            .any(|issue| issue.check == "Technology"),
        "a typical plan demands no technology: {:?}",
        report.blockers
    );
    assert!(
        !report
            .advisories
            .iter()
            .any(|advisory| advisory.message.starts_with("Technology")),
        "a technology nothing requires is not a finding: {:?}",
        report.advisories
    );
}

#[test]
fn check_names_an_analysis_that_needs_another_and_opens_it() {
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    let (pac, _) = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("current project owns a stable plan")
        .insert(rspice_app_state::simulation::plan::AnalysisKind::Pac)
        .expect("Periodic AC inserts");

    let report = collect_report(&state);
    assert!(
        report.blockers.iter().any(|issue| {
            issue.check == "Analyses"
                && issue.observed == "Periodic AC needs a periodic steady state before it."
                && issue.remediation
                    == PreflightRemediation::AnalysisField {
                        analysis: pac,
                        field: "Uses".to_owned(),
                    }
        }),
        "{:?}",
        report.blockers
    );
    assert!(
        report
            .blockers
            .iter()
            .all(|issue| !issue.observed.contains(&pac.to_string())),
        "{:?}",
        report.blockers
    );
}

/// The run chip heads a missing prerequisite by the analysis and what it
/// needs, and asks for one above it; the finding's sentence stays whole.
#[test]
fn an_analysis_missing_what_it_reads_is_headed_by_what_it_needs() {
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("current project owns a stable plan")
        .insert(rspice_app_state::simulation::plan::AnalysisKind::Pac)
        .expect("Periodic AC inserts");

    let report = collect_report(&state);
    let blocker = report
        .blockers
        .iter()
        .find(|issue| issue.observed == "Periodic AC needs a periodic steady state before it.")
        .expect("the missing steady state blocks the run");
    assert_eq!(
        blocker.headline.as_deref(),
        Some("Periodic AC needs a periodic steady state")
    );
    assert_eq!(blocker.required, "Add one above it");
}

/// The run chip heads a field whose value does not read by the analysis
/// and the field, and says how to write it; the reader's own words stay in
/// the finding's sentence, which Problems shows after the same analysis and
/// field.
#[test]
fn a_field_that_does_not_read_is_headed_by_its_analysis_and_field() {
    let (app, _, _) = app_with_an_unfinished_transient_beside_a_selected_operating_point();

    let report = collect_report(&app.state);
    let blocker = report
        .blockers
        .iter()
        .find(|issue| issue.observed == "Transient stop time: 'unfinished(' is not a number.")
        .expect("the unfinished stop time blocks the run");
    assert_eq!(
        blocker.headline.as_deref(),
        Some("Transient stop time does not read")
    );
    assert_eq!(blocker.required, "Write a number with a unit, like 5m");
}

/// A field left empty is headed as empty by the kind of refusal, not by its
/// words, and its sentence asks for a value.
#[test]
fn an_empty_field_is_headed_as_empty_and_asks_for_a_value() {
    use rspice_app_state::simulation::plan::AnalysisDraft;

    let (mut app, transient, _) =
        app_with_an_unfinished_transient_beside_a_selected_operating_point();
    app.state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan")
        .edit(transient, |draft| {
            if let AnalysisDraft::Transient(setup) = draft {
                setup.stop.clear();
            }
        })
        .expect("the transient analysis takes the edit");

    let report = collect_report(&app.state);
    let blocker = report
        .blockers
        .iter()
        .find(|issue| issue.observed == "Transient stop time: enter a value.")
        .expect("the empty stop time blocks the run");
    assert_eq!(
        blocker.headline.as_deref(),
        Some("Transient stop time is empty")
    );
    assert_eq!(blocker.required, "Write a number with a unit, like 5m");
}

/// The run chip heads an analysis that names no probe or no source by what
/// it has none of, and says what to choose.
#[test]
fn an_analysis_with_no_probe_or_source_is_headed_by_what_it_has_none_of() {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

    let mut state = AppState::default();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("current project owns a stable plan");
    let (stability, _) = plan.insert(AnalysisKind::Stb).expect("Stability inserts");
    let (sweep, _) = plan
        .insert(AnalysisKind::DcSweep)
        .expect("DC sweep inserts");
    plan.edit(stability, |draft| {
        if let AnalysisDraft::Stb(setup) = draft {
            setup.probe_source.clear();
        }
    })
    .expect("the stability analysis takes the edit");
    plan.edit(sweep, |draft| {
        if let AnalysisDraft::DcSweep(setup) = draft {
            setup.source.clear();
        }
    })
    .expect("the DC sweep takes the edit");

    let report = collect_report(&state);
    let change = |headline: &str| {
        report
            .blockers
            .iter()
            .find(|issue| issue.headline.as_deref() == Some(headline))
            .map(|issue| issue.required.as_str())
    };
    assert_eq!(
        change("Stability has no probe"),
        Some("Choose the loop's probe to run"),
        "{:?}",
        report.blockers
    );
    assert_eq!(
        change("DC sweep has no sweep source"),
        Some("Choose the source to sweep"),
        "{:?}",
        report.blockers
    );
}

/// A loop gain around a harmonic balance that names no probe is refused the
/// same way, under its own name.
#[test]
fn a_loop_gain_around_a_harmonic_balance_with_no_probe_says_to_choose_one() {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

    let mut state = AppState::default();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("current project owns a stable plan");
    let (carrier, _) = plan
        .insert(AnalysisKind::HarmonicBalance)
        .expect("a harmonic balance inserts");
    let (loop_gain, _) = plan
        .insert(AnalysisKind::Hbstb)
        .expect("the loop gain inserts");
    plan.bind_dependency(loop_gain, AnalysisKind::HarmonicBalance, carrier)
        .expect("the loop gain reads the harmonic balance");
    plan.edit(loop_gain, |draft| {
        if let AnalysisDraft::Hbstb(setup) = draft {
            setup.probe_source.clear();
        }
    })
    .expect("the loop gain takes the edit");

    let report = collect_report(&state);
    let refusal = report
        .blockers
        .iter()
        .find(|issue| issue.headline.as_deref() == Some("Harmonic-balance loop gain has no probe"))
        .unwrap_or_else(|| panic!("no refusal for the probe: {:?}", report.blockers));
    assert_eq!(refusal.required, "Choose the loop's probe to run");
}

#[test]
fn a_non_typical_reference_process_is_the_only_row_that_owns_the_missing_section() {
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    state
        .model
        .sim_setup
        .set_reference_pvt(rspice_app_state::product::ProcessCorner::SS, 27.0)
        .expect("the reference point is valid");

    let report = collect_report(&state);

    let technology: Vec<&PreflightIssue> = report
        .blockers
        .iter()
        .filter(|issue| issue.check == "Technology")
        .collect();
    assert_eq!(technology.len(), 1, "{technology:?}");
    assert!(technology[0].observed.contains("SS"), "{technology:?}");
    assert_eq!(
        technology[0].remediation,
        PreflightRemediation::ProjectTechnology
    );
    assert!(
        !report.blockers.iter().any(|issue| issue.check == "Models"),
        "the demand row already owns the missing reference section: {:?}",
        report.blockers
    );
}

/// A run outside a corner's qualified range warns; it does not refuse.
///
/// It is the foundry that declines to vouch for the point, not the tool
/// that can prove it wrong — so the report says so, offers the page where
/// the range is authored, and lets the run proceed.
#[test]
fn a_run_outside_a_corner_s_qualified_range_advises_rather_than_blocks() {
    let mut state = AppState::default();
    state.model.model_library_manager.clear();
    let mut library = rspice_app_state::state::model_library::ModelLibrary::new("pdk");
    let mut corner = rspice_app_state::state::model_library::ProcessCorner::new("hot");
    corner.minimum_temperature_c = Some(-40.0);
    corner.maximum_temperature_c = Some(125.0);
    library.corners.clear();
    library.corners.insert("hot".to_owned(), corner);
    library.selected_corner = Some("hot".to_owned());
    state.model.model_library_manager.add_library(library);

    // The reference point is inside the range, so nothing is said.
    state.model.sim_setup.reference_pvt.temperature_celsius = 27.0;
    assert!(
        temperature_validity_advisories(&state.model).is_empty(),
        "a corner that covers the run set is silent"
    );

    state.model.sim_setup.reference_pvt.temperature_celsius = 150.0;
    let advisories = temperature_validity_advisories(&state.model);
    assert_eq!(advisories.len(), 1);
    assert!(
        advisories[0].message.contains("hot")
            && advisories[0].message.contains("-40.000 to 125.000 °C")
            && advisories[0].message.contains("150 °C"),
        "the advisory names the corner, its range and the request: {}",
        advisories[0].message
    );
    assert_eq!(
        advisories[0].remediation,
        Some(PreflightRemediation::model_corner(
            "pdk",
            Some("hot".to_owned())
        )),
        "and routes to the exact corner it named, in the library that holds it"
    );

    // The endpoint itself is qualified, which is the rule the corner owns.
    state.model.sim_setup.reference_pvt.temperature_celsius = 125.0;
    assert!(temperature_validity_advisories(&state.model).is_empty());

    // And it is an advisory: the report it lands in blocks on nothing.
    state.model.sim_setup.reference_pvt.temperature_celsius = 150.0;
    let report = collect_report(&state);
    assert!(
        report
            .advisories
            .iter()
            .any(|advisory| advisory.message.contains("qualified")),
        "{:?}",
        report.advisories
    );
    assert!(
        !report
            .blockers
            .iter()
            .any(|blocker| blocker.observed.contains("qualified")),
        "temperature validity never blocks a run"
    );
}

/// The sections the run set's process axis will materialize are the plan's
/// demand, and preflight states them.
#[test]
fn the_run_sets_non_typical_sections_demand_a_technology() {
    let mut state = AppState::default();
    state.model.sim_setup.run_set =
        rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    for dimension in &mut state.model.sim_setup.run_set.dimensions {
        match dimension.kind() {
            rspice_simulation_contract::run_set::RunSetDimensionKind::ProcessSection => {
                dimension.enabled = true;
            }
            rspice_simulation_contract::run_set::RunSetDimensionKind::Supply => {
                dimension.target = rspice_simulation_contract::run_set::AxisTarget::Supply {
                    sources: vec!["VDD".to_owned()],
                };
            }
            _ => {}
        }
    }
    let report = collect_report(&state);

    let technology = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Technology")
        .expect("the declared space demands its non-typical sections");
    assert!(technology.observed.contains("SS, FF"), "{technology:?}");
    assert_eq!(
        technology.remediation,
        PreflightRemediation::ProjectTechnology
    );
}

#[test]
fn a_valid_attached_technology_reports_no_technology_row_at_all() {
    let mut state = AppState::default();
    state.provision_test_project_technology_contract();

    let report = collect_report(&state);

    assert!(
        !report.blockers.iter().any(|issue| {
            issue.check == "Technology"
                || issue.check == "Technology models"
                || issue.check == "PDK"
        }),
        "a valid contract is silent: {:?}",
        report.blockers
    );
    assert!(
        !report
            .advisories
            .iter()
            .any(|advisory| advisory.message.starts_with("Technology")),
        "{:?}",
        report.advisories
    );
}

#[test]
fn report_is_bound_to_the_exact_project_topology_and_plan_revision() {
    let mut state = AppState::default();
    rspice_app_runs::workbench::preflight::check_design_and_record(&mut state);

    let report = collect_report(&state);

    assert_eq!(
        report.project_revision,
        state.model.workspace.content.project.revision().get()
    );
    let (plan_id, plan_revision) = state.model.active_plan_revision().expect("active plan");
    let (topology_root, topology_revision, topology_closure) =
        state.model.configured_topology_revision();
    assert_eq!(report.topology_root, topology_root);
    assert_eq!(report.topology_revision, topology_revision);
    assert_eq!(report.topology_closure, topology_closure);
    assert_eq!(report.simulation_plan_id, Some(plan_id));
    assert_eq!(report.simulation_plan_revision, Some(plan_revision));
    assert!(report.is_current_for(
        state.model.workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        Some((plan_id, plan_revision)),
    ));

    let transient_id = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("stable plan")
        .instances()[0]
        .id();
    state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("stable plan")
        .edit(transient_id, |_| ())
        .expect("analysis edit advances the plan revision");
    assert!(!report.is_current_for(
        state.model.workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        state.model.active_plan_revision(),
    ));
}

#[test]
fn report_currentness_tracks_the_configured_root_not_an_unrelated_active_editor() {
    let mut state = AppState::default();
    let configured_root = state.model.workspace.content.simulation_root_reference();
    let configured_root_key = configured_root.key();
    let mut stored_configured_schematic = state
        .model
        .workspace
        .schematic_editor_mut(&configured_root_key)
        .expect("default configured root buffer");
    let configured_schematic = &mut stored_configured_schematic.editor;
    configured_schematic.add_component(
        rspice_app_state::state::ComponentType::Ground,
        rspice_app_state::state::Point::new(40, 40),
    );
    let configured_revision = configured_schematic.topology_version();
    drop(stored_configured_schematic);

    state.model.workspace.content.active_view =
        rspice_app_state::state::CellViewRef::new("user", "unrelated_editor", "schematic");
    state.model.schematic = rspice_app_state::state::SchematicState::default();
    state.model.schematic.add_component(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(80, 80),
    );

    let report = collect_report(&state);
    assert_eq!(report.topology_root, configured_root_key);
    assert_eq!(report.topology_revision, configured_revision);

    state.model.schematic.add_component(
        rspice_app_state::state::ComponentType::Capacitor,
        rspice_app_state::state::Point::new(120, 80),
    );
    let (live_root, live_revision, live_closure) = state.model.configured_topology_revision();
    assert!(report.is_current_for(
        state.model.workspace.content.project.revision().get(),
        &live_root,
        live_revision,
        &live_closure,
        state.model.active_plan_revision(),
    ));
}

#[test]
fn report_currentness_expires_when_a_referenced_child_topology_changes() {
    let mut state = AppState::default();
    let child = rspice_app_state::state::CellViewRef::new("user", "child", "schematic");
    state.model.schematic.add_library_cell_component(
        rspice_app_state::state::Point::new(40, 40),
        rspice_app_state::state::LibraryCellInstance::new("user", "child", "schematic"),
    );
    let mut child_schematic = rspice_app_state::state::SchematicState::default();
    child_schematic.add_component(
        rspice_app_state::state::ComponentType::Ground,
        rspice_app_state::state::Point::new(20, 20),
    );
    state
        .model
        .workspace
        .insert_schematic_editor(child.key(), child_schematic.clone());

    let report = collect_report(&state);
    let root_revision = report.topology_revision;
    assert!(
        report
            .topology_closure
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case(&child.key()))
    );

    // A real editor transition persists the departing active schematic
    // before activating the child view. Mirror that contract explicitly;
    // otherwise this synthetic state would replace the edited root with
    // the stale default buffer and test a transition the UI cannot make.
    state.model.workspace.insert_schematic_editor(
        rspice_app_state::state::CellViewRef::default_top().key(),
        state.model.schematic.clone(),
    );
    state.model.workspace.content.active_view = child;
    state.model.schematic = child_schematic;
    state.model.schematic.add_component(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(80, 20),
    );
    let (live_root, live_revision, live_closure) = state.model.configured_topology_revision();
    assert_eq!(live_revision, root_revision);
    assert!(!report.is_current_for(
        state.model.workspace.content.project.revision().get(),
        &live_root,
        live_revision,
        &live_closure,
        state.model.active_plan_revision(),
    ));
}

#[test]
fn unresolved_hierarchy_is_an_ordered_preflight_blocker() {
    let mut state = AppState::default();
    state.model.schematic.add_library_cell_component(
        rspice_app_state::state::Point::new(20, 20),
        rspice_app_state::state::LibraryCellInstance::new(
            "missing_library",
            "missing_master",
            "schematic",
        ),
    );
    assert!(
        state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&rspice_app_state::state::CellViewRef::default_top().key())
            .expect("persisted root schematic")
            .document()
            .components
            .is_empty(),
        "fixture must remain unsynchronized to exercise the live overlay"
    );
    rspice_app_runs::workbench::preflight::check_design_and_record(&mut state);

    let report = collect_report(&state);

    let hierarchy = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Hierarchy")
        .expect("unbound master blocks preflight");
    assert!(
        hierarchy
            .observed
            .contains("missing_library/missing_master")
    );
    assert_eq!(hierarchy.remediation, PreflightRemediation::DesignChecks);
}

/// The configured root, open in the editor, drawn from `components` and
/// `wires`, with `OUT` labelling the net at (0, -10). The plan keeps its
/// transient, and an enabled operating point joins it when asked for.
fn app_with_an_open_root(
    components: &[(
        rspice_app_state::state::ComponentType,
        rspice_app_state::state::Point,
    )],
    wires: &[(
        rspice_app_state::state::Point,
        rspice_app_state::state::Point,
    )],
    operating_point: bool,
) -> (RSpiceApp, rspice_app_state::state::CellViewRef) {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_app_state::state::{NetLabel, Point, Wire};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    disable_global_process_axis(&mut app.state);
    as_the_reader_left_the_plan(&mut app.state);
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        root,
        "the fixture draws in the open root"
    );
    for &(kind, at) in components {
        app.state.model.schematic.add_component(kind, at);
    }
    let document = app.state.model.schematic.document_mut_for_test();
    for (id, &(from, to)) in (1001..).zip(wires) {
        document.wires.push(Wire::segment(id, from, to));
    }
    document
        .net_labels
        .push(NetLabel::new(2001, Point::new(0, -10), "OUT"));
    if operating_point {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("a default state owns a stable plan");
        let position = plan.instances().len();
        plan.insert_draft_with_id(
            rspice_app_state::product::AnalysisInstanceId::new(),
            AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
            true,
            position,
        )
        .expect("an operating point has no prerequisites");
    }
    (app, root)
}

/// A current source driving `OUT` through a capacitor to ground: nothing
/// conducts from `OUT` to ground at DC, and the source forces current in.
fn app_with_a_forced_capacitor_island(
    operating_point: bool,
) -> (RSpiceApp, rspice_app_state::state::CellViewRef) {
    use rspice_app_state::state::{ComponentType, Point};
    app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::CurrentSource, Point::new(0, 10)),
            (ComponentType::Capacitor, Point::new(100, -10)),
        ],
        &[
            (Point::new(0, -10), Point::new(80, -10)),
            (Point::new(120, -10), Point::new(120, 30)),
            (Point::new(120, 30), Point::new(0, 30)),
        ],
        operating_point,
    )
}

fn preflight_blockers(app: &RSpiceApp) -> &[PreflightIssue] {
    &app.state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report")
        .blockers
}

/// A node the operating point refuses to bias is refused before the run,
/// as the engine refuses it: by the operating point that solves it, named as
/// the net was drawn, and located on the wire that draws it in the root.
#[test]
fn a_forced_node_without_a_dc_path_is_the_engines_refusal_on_the_drawn_net() {
    let (mut app, root) = app_with_a_forced_capacitor_island(true);

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let island = blockers
        .iter()
        .find(|issue| issue.check == "Nodes without a DC path")
        .unwrap_or_else(|| panic!("the operating point refuses OUT: {blockers:?}"));
    assert!(island.observed.contains("'OUT'"), "{island:?}");
    assert!(island.observed.contains("Operating point"), "{island:?}");
    assert!(
        !island.observed.contains("Transient"),
        "the transient is not claimed: {island:?}"
    );
    let remediation = island.remediation.clone();
    let PreflightRemediation::Drawing { cell_view, object } = &remediation else {
        panic!("the finding is located on the drawing: {island:?}");
    };
    assert_eq!(cell_view, &root);
    let rspice_app_state::state::DrawnObject::Net { name, wire, .. } = object else {
        panic!("the finding names a net: {island:?}");
    };
    assert_eq!(name, "OUT");
    let wire = wire.expect("OUT is drawn on a wire");
    assert!(
        app.state
            .runs
            .preflight
            .report
            .as_ref()
            .is_some_and(|report| report.prepared.is_none()),
        "a refused run is not authorized"
    );

    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, remediation);

    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        root
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_wire(wire),
        "following the finding selects the wire that draws OUT"
    );
}

/// The finding names the setting that clears it as the Solver page labels it,
/// and setting it there gives every node the DC path the engine checks for:
/// the same drawing is then authorized.
#[test]
fn a_node_shunt_set_where_the_solver_options_are_clears_the_refusal() {
    let (mut app, _) = app_with_a_forced_capacitor_island(true);
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let island = preflight_blockers(&app)
        .iter()
        .find(|issue| issue.check == "Nodes without a DC path")
        .expect("unshunted, the operating point refuses OUT")
        .clone();
    assert!(
        island.required.contains("Node shunt to ground · RSHUNT")
            && island.required.contains("Options"),
        "{island:?}"
    );

    let options = rspice_simulation_contract::options::SimulationOptions {
        rshunt: Some(1.0e9),
        ..app.state.model.sim_setup.options.clone()
    };
    app.state.model.sim_setup.commit_options(&options);
    app.state
        .model
        .sim_setup
        .commit_active_plan_configuration_change("Updated simulation solver options.")
        .expect("the plan takes the shunt");
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    assert!(report.blockers.is_empty(), "{:?}", report.blockers);
    assert!(report.prepared.is_some(), "the shunted run is authorized");
}

/// The same drawing run only by the transient is not refused at preflight:
/// a transient refuses the node from its startup waveform, which a build does
/// not know, so it is left to the engine.
#[test]
fn a_transient_only_plan_is_not_refused_for_a_forced_island() {
    let (mut app, _) = app_with_a_forced_capacitor_island(false);

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    assert!(
        blockers
            .iter()
            .all(|issue| issue.check != "Nodes without a DC path"),
        "{blockers:?}"
    );
}

/// Stop while the engine builds a Run press's decks ends the pass on the next
/// frame: nothing it found is published, the run it checked is not
/// authorized, and nothing is queued.
#[test]
fn stop_during_the_engine_pass_authorizes_and_queues_nothing() {
    let (mut app, _) = app_with_a_forced_capacitor_island(false);
    let release = app
        .simulation_controller
        .hold_next_preflight_worker(HeldStage::EngineChecking);

    start(&mut app.state, &mut app.simulation_controller, true);
    app.await_preflight_stage(HeldStage::EngineChecking);
    assert!(
        app.state.runs.preflight.run_awaits_check(),
        "the press waits on the engine's pass over its decks"
    );
    assert!(app.command_key_enabled(SimulateCommand::Stop.key()));
    app.execute_command_key(SimulateCommand::Stop.key());
    app.settle_preflight();
    release
        .send(())
        .expect("the worker waits for the engine's pass");

    assert!(app.state.runs.preflight.checking.is_none());
    assert!(app.state.runs.preflight.report.is_none());
    assert!(!app.state.model.simulation.execution.trigger_simulation);
    assert!(
        app.state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.starts_with("Check stopped: you stopped it")),
        "the stop is stated"
    );
}

/// A coupling capacitor's node has no DC path either, but nothing forces
/// current into it and the engine solves it. The old drawing-level check
/// refused it; the run is now authorized.
#[test]
fn an_unforced_coupling_node_is_not_refused() {
    use rspice_app_state::state::{ComponentType, Point};

    let (mut app, _) = app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::VoltageSource, Point::new(0, 10)),
            (ComponentType::Capacitor, Point::new(100, -10)),
            (ComponentType::Capacitor, Point::new(160, -10)),
        ],
        &[
            (Point::new(0, -10), Point::new(80, -10)),
            (Point::new(120, -10), Point::new(140, -10)),
            (Point::new(180, -10), Point::new(180, 30)),
            (Point::new(180, 30), Point::new(0, 30)),
        ],
        true,
    );

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    assert!(report.blockers.is_empty(), "{:?}", report.blockers);
    assert!(report.prepared.is_some(), "the run is authorized");
}

/// A voltage source driven straight across a winding, with an operating
/// point, in the open root.
fn app_with_a_source_across_a_winding() -> (RSpiceApp, rspice_app_state::state::CellViewRef) {
    use rspice_app_state::state::{ComponentType, Point};

    app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::VoltageSource, Point::new(0, 10)),
            (ComponentType::Inductor, Point::new(100, -10)),
        ],
        &[
            (Point::new(0, -10), Point::new(80, -10)),
            (Point::new(120, -10), Point::new(120, 30)),
            (Point::new(120, 30), Point::new(0, 30)),
        ],
        true,
    )
}

/// The one warning the finished run raised about windings that close a loop
/// of fixed DC voltages.
fn winding_loop_warning(
    app: &RSpiceApp,
) -> &rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRecord {
    let warnings: Vec<_> = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .filter(|record| record.canonical.code.as_ref() == "RUN-DC-INDUCTOR-LOOP")
        .collect();
    let [warning] = warnings.as_slice() else {
        panic!("the run raises one warning for the loop: {warnings:#?}");
    };
    assert_eq!(
        warning.level,
        rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticLevel::Warning,
        "{warning:#?}"
    );
    warning
}

/// Whether `route` leads to component `id` drawn in `cell_view`.
fn routes_to_component(
    route: Option<&rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute>,
    cell_view: &rspice_app_state::state::CellViewRef,
    id: u64,
) -> bool {
    matches!(
        route,
        Some(rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute::Anchor(
            rspice_app_state::diagnostics::LogAnchor::Schematic {
                cell_view: drawn,
                component: Some(component),
                ..
            }
        )) if drawn.key() == cell_view.key() && *component == id
    )
}

/// A source across a winding has no DC solution as ngspice and Xyce read it.
/// The best available reading solves it as QSPICE does, with the winding at a
/// picoohm: the run is authorized and finishes, and its warning names the
/// winding and is shown on it.
#[test]
fn a_source_across_a_winding_runs_and_is_warned_of_on_the_winding() {
    let (mut app, root) = app_with_a_source_across_a_winding();
    let winding = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == rspice_app_state::state::ComponentType::Inductor)
        .map(|component| (component.id, component.name.clone()))
        .expect("the fixture draws the winding");

    app.queued_by_its_check();
    let blockers = preflight_blockers(&app);
    assert!(blockers.is_empty(), "{blockers:?}");
    assert!(app.dispatch_frame().is_empty());
    app.finish_the_run();
    let run = app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("the run is retained");
    assert!(run.success, "{:?}", run.analyses);

    let warning = winding_loop_warning(&app);
    assert!(winding.1.starts_with('L'), "{winding:?}");
    assert!(
        warning.subject.object.eq_ignore_ascii_case(&winding.1)
            && warning.message.contains(&warning.subject.object),
        "the warning names {}: {warning:#?}",
        winding.1
    );
    assert_eq!(warning.subject.cell_view.as_ref(), Some(&root));
    assert!(
        routes_to_component(warning.route.as_ref(), &root, winding.0),
        "the warning is shown on the winding: {warning:#?}"
    );
}

/// Read as ngspice reads it, a source across a winding is singular in every
/// DC solve. The operating point refuses it, and the finding is shown on the
/// winding that closed the loop.
#[test]
fn under_ngspice_a_source_across_a_winding_is_refused_on_the_winding() {
    let (mut app, root) = app_with_a_source_across_a_winding();
    app.state.model.sim_setup.options.compatibility =
        rspice_app_simulate::simulation::dialog::SimulationCompatibility::Ngspice;

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let closed = blockers
        .iter()
        .find(|issue| issue.check == "Voltage-source loops")
        .unwrap_or_else(|| panic!("the operating point refuses the loop: {blockers:?}"));
    assert!(closed.observed.contains("inductor"), "{closed:?}");
    let PreflightRemediation::Drawing { cell_view, object } = &closed.remediation else {
        panic!("the finding is located on the drawing: {closed:?}");
    };
    assert_eq!(cell_view, &root);
    let rspice_app_state::state::DrawnObject::Component { name, .. } = object else {
        panic!("the finding names the winding: {closed:?}");
    };
    assert!(name.starts_with('L'), "{closed:?}");
}

/// A loop of voltage sources is one fact with one owner: the design rule that
/// finds it across the hierarchy, without a deck. Preflight states it through
/// the blocker that stands for the rule errors and files no row of its own,
/// which it used to, so the page listed the loop twice.
#[test]
fn a_voltage_source_loop_is_stated_once_by_the_rule_that_owns_it() {
    use rspice_app_state::state::{ComponentType, Point};

    let (mut app, _) = app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::VoltageSource, Point::new(0, 10)),
            (ComponentType::VoltageSource, Point::new(60, 10)),
        ],
        &[
            (Point::new(0, -10), Point::new(60, -10)),
            (Point::new(0, 30), Point::new(60, 30)),
        ],
        true,
    );

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    assert_eq!(
        report
            .blockers
            .iter()
            .filter(|issue| issue.check == "Design checks")
            .count(),
        1,
        "{:?}",
        report.blockers
    );
    let loop_rows =
        rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(&app.state);
    let loop_rows: Vec<String> = (0..loop_rows.len())
        .filter_map(|index| loop_rows.row(index))
        .map(|row| row.message.to_owned())
        .filter(|message| message.contains("closed loop"))
        .collect();
    assert_eq!(loop_rows.len(), 1, "the loop is listed once: {loop_rows:?}");
}

/// A loop probe placed across a voltage source closes a loop of two voltage
/// sources in the deck, the probe's own 0 V card among them, which every DC
/// solve refuses. The design rule counts the drawing's independent sources,
/// and a probe is not one, so the rule does not see the loop: the engine's
/// refusal is the one row that states it, and the run is not authorized.
#[test]
fn a_source_loop_the_design_rule_does_not_see_is_the_engines_refusal() {
    use rspice_app_state::state::{ComponentType, Point};

    let (mut app, root) = app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::VoltageSource, Point::new(0, 10)),
            (ComponentType::LoopProbe, Point::new(100, -10)),
        ],
        &[
            (Point::new(0, -10), Point::new(80, -10)),
            (Point::new(120, -10), Point::new(120, 30)),
            (Point::new(120, 30), Point::new(0, 30)),
        ],
        true,
    );

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    assert!(
        report.prepared.is_none(),
        "a run the engine refuses is not authorized: {:?}",
        report.blockers
    );
    let loops: Vec<&PreflightIssue> = report
        .blockers
        .iter()
        .filter(|issue| issue.check == "Voltage-source loops")
        .collect();
    assert_eq!(loops.len(), 1, "{:?}", report.blockers);
    assert!(
        loops[0].observed.starts_with("Voltage sources ")
            && !loops[0].observed.contains("inductor")
            && loops[0].observed.contains("Operating point"),
        "{:?}",
        loops[0]
    );
    let PreflightRemediation::Drawing { cell_view, .. } = &loops[0].remediation else {
        panic!("the finding is located on the drawing: {:?}", loops[0]);
    };
    assert_eq!(cell_view, &root);
    let rows =
        rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(&app.state);
    let loop_rows: Vec<String> = (0..rows.len())
        .filter_map(|index| rows.row(index))
        .map(|row| row.message.to_owned())
        .filter(|message| message.contains("closed loop"))
        .collect();
    assert_eq!(loop_rows.len(), 1, "the loop is listed once: {loop_rows:?}");
}

/// Every preparation stage is repaired where the thing it failed on lives.
#[test]
fn a_preparation_failure_names_the_destination_that_repairs_it() {
    use rspice_simulation::execution::PreparationStage;
    for stage in [
        PreparationStage::DesignChecks,
        PreparationStage::SourceChecks,
    ] {
        assert_eq!(
            preparation_remediation(stage, None),
            PreflightRemediation::DesignChecks
        );
    }
    // A model binding is repaired where the test binds its libraries, not
    // by the source checks.
    assert_eq!(
        preparation_remediation(PreparationStage::ModelBindings, None),
        PreflightRemediation::PlanModels { library: None }
    );
    // And a netlist-stage failure is repaired in the deck.
    assert_eq!(
        preparation_remediation(PreparationStage::Netlist, None),
        PreflightRemediation::NetlistSource { line: None }
    );
    for stage in [
        PreparationStage::AnalysisPlan,
        PreparationStage::Authorization,
    ] {
        assert_eq!(
            preparation_remediation(stage, None),
            PreflightRemediation::SimulationPlan { analysis: None }
        );
    }
}

/// A configuration whose stop view names a schematic.
///
/// A schematic is not a terminal implementation, so the resolver descends
/// into it and records a warning on the otherwise resolved binding: the
/// configuration is honoured differently than it reads.
fn state_with_a_stop_view_warning() -> AppState {
    let mut state = AppState::default();
    let mut work = rspice_app_state::state::Library::new("work");
    let mut amp = rspice_app_state::state::Cell::new("amp");
    amp.add_view(rspice_app_state::state::View::new(
        "schematic",
        rspice_app_state::state::ViewType::Schematic,
    ));
    work.add_cell(amp);
    state.model.library_manager.add_library(work);

    let mut master = rspice_app_state::state::SchematicState::default();
    master.add_component(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(30, 0),
    );
    state
        .model
        .workspace
        .insert_schematic_editor("work/amp/schematic".to_owned(), master);

    let binding = rspice_app_state::state::LibraryCellInstance::new("work", "amp", "schematic");
    let instance = state
        .model
        .schematic
        .add_library_cell_component(rspice_app_state::state::Point::new(100, 0), binding);
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == instance)
        .expect("the placed instance is retained")
        .name = "X1".to_owned();
    state.sync_active_schematic_to_workspace();

    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(rspice_app_state::state::ConfigurationSetDefinition {
            name: "Stop at a schematic".to_owned(),
            root,
            dut_path: "/X1".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: vec!["schematic".to_owned()],
            unresolved_policy: rspice_app_state::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                rspice_app_state::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: rspice_app_state::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "projection consumer test".to_owned(),
        })
        .expect("the fixture configuration is well formed");
    state
}

#[test]
fn a_configuration_honoured_differently_than_it_reads_is_a_preflight_advisory() {
    let state = state_with_a_stop_view_warning();

    let report = collect_report(&state);

    assert!(
        report
            .advisories
            .iter()
            .any(|advisory| advisory.message.contains("stop view")),
        "preflight states the configuration warning before the run: {:?}",
        report.advisories
    );
}

#[test]
fn a_model_binding_blocker_opens_the_tests_models_page() {
    use rspice_simulation::execution::PreparationStage;

    // Re-running the checks that reported the failure cannot repair a
    // binding, and neither can the library's own pages: the test picks the
    // section each library resolves to on its Models page.
    let expected = PreflightRemediation::PlanModels { library: None };
    assert_eq!(
        preparation_remediation(PreparationStage::ModelBindings, None),
        expected
    );

    // A library whose selected corner it does not define fails to
    // materialize the reference process, which is the row the other site
    // files.
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    let name = state
        .model
        .model_library_manager
        .load_library_bytes(
            "reference-binding.lib",
            b".lib TT\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl TT\n".to_vec(),
            None,
        )
        .expect("the fixture source parses");
    state
        .model
        .model_library_manager
        .get_library_mut(&name)
        .expect("the fixture library is retained")
        .selected_corner = Some("zz".to_owned());
    // A second declarer, authored rather than assumed: a library declares TT
    // only by carrying a TT section, so the ambiguity this case is about has to
    // be built from a source that has one. Both are the plan's, since the check
    // judges what the run will read.
    let second = state
        .model
        .model_library_manager
        .load_library_bytes(
            "second-declarer.lib",
            b".lib TT\n.model pch PMOS (LEVEL=1 KP=1e-3)\n.endl TT\n".to_vec(),
            None,
        )
        .expect("the second fixture source parses");
    for library in [&name, &second] {
        let binding = state
            .model
            .model_library_manager
            .simulation_plan_binding(library)
            .expect("the fixture library is bindable");
        state.model.sim_setup.model_bindings.push(binding);
    }
    let report = collect_report(&state);
    let binding = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Models")
        .unwrap_or_else(|| panic!("an unresolvable reference section is a blocker: {report:?}"));
    // Several libraries in this project declare TT, so the failure — whose
    // sentence names only the process — names no single library. The page
    // is still where a binding is repaired, and the requirement line says
    // what the reader has to pick.
    assert_eq!(binding.remediation, expected, "{binding:?}");
    assert!(
        binding
            .required
            .contains("Bind a library that declares a TT section"),
        "the requirement must name what the route could not choose: {binding:?}"
    );
    assert!(
        state
            .model
            .model_library_manager
            .libraries_declaring_process(rspice_app_state::product::ProcessCorner::TT)
            .len()
            > 1,
        "the ambiguity is what this case is about; the fixture library is {name}"
    );

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, binding.remediation.clone());
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(app.state.simulate.simulation_page, SimulationPage::Models);
}

/// One library declaring the reference process is named.
///
/// The blocker's own sentence names only the process; the library is resolved
/// from it rather than parsed back out of it, so the finding names the row of
/// the test's Models page the reader has to change.
#[test]
fn a_model_binding_blocker_names_the_only_library_that_declares_the_process() {
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    state.model.model_library_manager.clear();
    let name = state
        .model
        .model_library_manager
        .load_library_bytes(
            "sole-tt.lib",
            b".lib TT\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl TT\n".to_vec(),
            None,
        )
        .expect("the fixture source parses");
    state
        .model
        .model_library_manager
        .get_library_mut(&name)
        .expect("the fixture library is retained")
        .selected_corner = Some("zz".to_owned());
    let bound = state
        .model
        .model_library_manager
        .simulation_plan_binding(&name)
        .expect("the fixture library is bindable");
    state.model.sim_setup.model_bindings.push(bound);

    let report = collect_report(&state);
    let binding = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Models")
        .unwrap_or_else(|| panic!("an unresolvable reference section is a blocker: {report:?}"));
    assert_eq!(
        binding.remediation,
        PreflightRemediation::PlanModels {
            library: Some(name.clone())
        },
        "{binding:?}"
    );
    assert!(binding.required.contains(&name), "{binding:?}");

    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager = state.model.model_library_manager.clone();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, binding.remediation.clone());
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(app.state.simulate.simulation_page, SimulationPage::Models);
}

/// With several candidates and no single library to land on, the blocker says
/// which one to pick.
///
/// The destination is the page either way. Where the finding cannot choose,
/// the requirement line says what the reader has to choose — naming the
/// process, which is the only identity the failure itself carries.
#[test]
fn a_model_binding_blocker_with_no_single_library_names_what_to_select() {
    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    state.model.model_library_manager.clear();
    for source in ["first-tt.lib", "second-tt.lib"] {
        let name = state
            .model
            .model_library_manager
            .load_library_bytes(
                source,
                b".lib TT\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl TT\n".to_vec(),
                None,
            )
            .expect("the fixture source parses");
        state
            .model
            .model_library_manager
            .get_library_mut(&name)
            .expect("the fixture library is retained")
            .selected_corner = Some("zz".to_owned());
        let binding = state
            .model
            .model_library_manager
            .simulation_plan_binding(&name)
            .expect("the fixture library is bindable");
        state.model.sim_setup.model_bindings.push(binding);
    }

    let report = collect_report(&state);
    let binding = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Models")
        .unwrap_or_else(|| panic!("an unresolvable reference section is a blocker: {report:?}"));

    assert_eq!(
        binding.remediation,
        PreflightRemediation::PlanModels { library: None },
        "two candidates is not a library"
    );
    assert!(
        binding.required.contains("Bind a library that declares"),
        "the requirement must name what the route could not choose: {binding:?}"
    );
}

/// A route to a library that has since gone says so rather than landing on
/// whatever was already selected.
#[test]
fn a_models_route_to_a_departed_library_states_its_refusal() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    app.state.model.model_library_manager.add_library(
        rspice_app_state::state::model_library::ModelLibrary::new("still here"),
    );
    app.state
        .select_model_library("still here")
        .then_some(())
        .expect("the loaded library selects");

    apply_remediation(
        &mut app,
        PreflightRemediation::model_corner("removed since the report", Some("tt".to_owned())),
    );

    assert_eq!(
        app.state
            .model
            .model_library_manager
            .selected_library
            .as_deref(),
        Some("still here"),
        "a refused selection leaves the previous one alone"
    );
    assert!(
        app.state.models.models_view.selected_corner.is_none(),
        "and never pins a corner against a library the selection did not move to"
    );
    assert!(
        app.state.workbench.prompt.as_ref().is_some_and(|prompt| {
            prompt
                .text
                .contains("'removed since the report' is not loaded in this project")
        }),
        "the refusal has to be stated, on the bar, as the answer to the gesture"
    );
}

/// A finding that names a library and a corner has to land on them.
///
/// Opening Corners & sections without adopting the selection left the
/// reader to find, in a page that shows one library's matrix at a time,
/// the exact object the sentence they had just read named.
#[test]
fn a_corner_finding_opens_corners_and_sections_on_the_object_it_named() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    let mut library = rspice_app_state::state::model_library::ModelLibrary::new("pdk");
    let mut corner = rspice_app_state::state::model_library::ProcessCorner::new("hot");
    corner.minimum_temperature_c = Some(-40.0);
    corner.maximum_temperature_c = Some(125.0);
    library.corners.clear();
    library.corners.insert("hot".to_owned(), corner);
    library.selected_corner = Some("hot".to_owned());
    app.state.model.model_library_manager.add_library(library);
    app.state.model.model_library_manager.add_library(
        rspice_app_state::state::model_library::ModelLibrary::new("other"),
    );
    app.state
        .model
        .model_library_manager
        .select_library("other")
        .expect("the fixture library is loaded");
    app.state.model.sim_setup.reference_pvt.temperature_celsius = 150.0;

    let advisories = temperature_validity_advisories(&app.state.model);
    let remediation = advisories[0]
        .remediation
        .clone()
        .expect("a corner advisory names where its range is authored");
    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, remediation);

    assert_eq!(app.state.workbench.workspace, Workspace::Models);
    assert_eq!(app.state.models.models_page, ModelsPage::Corners);
    assert_eq!(
        app.state
            .model
            .model_library_manager
            .selected_library
            .as_deref(),
        Some("pdk"),
        "the page must arrive on the library the advisory named"
    );
    assert_eq!(
        app.state.models.models_view.selected_corner.as_deref(),
        Some("pdk\u{1f}hot"),
        "and with the corner it named inspected"
    );
}

/// A sweep of a variable the test does not have is refused as the run is
/// prepared, and the finding opens Corners & sweeps on that sweep's row.
#[test]
fn a_corners_and_sweeps_finding_opens_the_sweep_it_names() {
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

    let (mut app, _) = app_with_a_forced_capacitor_island(false);
    let mut sweep =
        RunSetDimension::new("sweep-rload", RunSetDimensionKind::Parameter, &["1k", "2k"]);
    sweep.target = AxisTarget::Variable {
        name: Some("rload".to_owned()),
    };
    app.state.model.sim_setup.run_set.dimensions.push(sweep);

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let finding = preflight_blockers(&app)
        .iter()
        .find(|issue| issue.check == "Corners & sweeps")
        .cloned()
        .unwrap_or_else(|| panic!("the sweep is refused: {:?}", preflight_blockers(&app)));
    assert_eq!(
        finding.remediation,
        PreflightRemediation::RunSet {
            dimension: Some("sweep-rload".to_owned()),
            mode: rspice_simulation_contract::run_set::RunMode::SweepsAndCorners,
        },
        "{finding:?}"
    );

    app.state.workbench.activate(Workspace::Design);
    apply_remediation(&mut app, finding.remediation);
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(app.state.simulate.simulation_page, SimulationPage::RunSet);
    assert_eq!(
        app.state.simulate.selected_run_set_dimension.as_deref(),
        Some("sweep-rload")
    );
}

/// A sweep whose variable is gone carries its reason on its own row of
/// Corners & sweeps, and the run is refused in the same words.
#[test]
fn a_sweep_whose_target_is_gone_is_marked_and_refused_with_one_reason() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_runset::RunSetFrame;
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

    let (mut app, _) = app_with_a_forced_capacitor_island(false);
    let mut sweep =
        RunSetDimension::new("sweep-rload", RunSetDimensionKind::Parameter, &["1k", "2k"]);
    sweep.name = "RLOAD".to_owned();
    sweep.target = AxisTarget::Variable {
        name: Some("rload".to_owned()),
    };
    app.state.model.sim_setup.run_set.dimensions.push(sweep);

    let validation = RunSetFrame::resolve(&app.state.model).validation;
    let reason = validation
        .errors
        .iter()
        .find(|error| error.dimension_id.as_deref() == Some("sweep-rload"))
        .map(|error| error.message.clone())
        .expect("the row carries the reason");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let finding = preflight_blockers(&app)
        .iter()
        .find(|issue| issue.check == "Corners & sweeps")
        .cloned()
        .unwrap_or_else(|| panic!("the sweep is refused: {:?}", preflight_blockers(&app)));
    let said = [
        finding.headline.clone().unwrap_or_default(),
        finding.observed.clone(),
        finding.required.clone(),
    ]
    .join(" ");
    assert!(
        said.contains(&reason),
        "the run is refused in the row's words: {reason:?} in {said:?}"
    );
}

/// A netlist-stage preparation failure is a defect in the deck.
///
/// It used to file `DesignChecks`, whose button said "Run source checks"
/// and whose destination was the Verify workspace's Yield page — the
/// checks had already passed, which is how preparation reached the
/// netlist stage at all, and Yield names nothing about the deck.
#[test]
fn a_netlist_stage_failure_opens_the_deck_rather_than_re_running_design_checks() {
    use rspice_simulation::execution::PreparationStage;

    let remediation = preparation_remediation(PreparationStage::Netlist, Some(42));
    assert_eq!(
        remediation,
        PreflightRemediation::NetlistSource { line: Some(42) }
    );

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, remediation);

    assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
    assert_eq!(
        app.state.code.netlist.requested_line,
        Some(42),
        "a finding that named a line must land on it, not merely open the deck"
    );
}

/// The parser numbers a deck from 1; the buffer indexes it from 0. A
/// conversion missed here puts the cursor one line off the defect, which is
/// the kind of wrong that reads as right.
#[test]
fn a_named_line_survives_the_parser_to_buffer_conversion() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();

    apply_remediation(
        &mut app,
        PreflightRemediation::NetlistSource { line: Some(1) },
    );

    assert_eq!(app.state.code.netlist.cursor_line, 0);
    assert_eq!(app.state.code.netlist.requested_line, Some(1));
}

/// A plan of two analyses, the first of which will not run, with the other
/// one selected: the failing one and the one in front of the reader.
fn app_with_an_unfinished_transient_beside_a_selected_operating_point() -> (
    RSpiceApp,
    rspice_app_state::product::AnalysisInstanceId,
    rspice_app_state::product::AnalysisInstanceId,
) {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let transient = plan.instances()[0].id();
    let position = plan.instances().len();
    let (operating_point, _) = plan
        .insert_draft_with_id(
            rspice_app_state::product::AnalysisInstanceId::new(),
            AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
            true,
            position,
        )
        .expect("an operating point has no prerequisites");
    plan.edit(transient, |draft| {
        if let AnalysisDraft::Transient(setup) = draft {
            setup.stop = "unfinished(".to_owned();
        }
    })
    .expect("the transient analysis takes the edit");
    app.state.simulate.active_analysis_instance = Some(operating_point);
    (app, transient, operating_point)
}

/// A finding about one analysis's configuration opens the Analyses page on
/// that analysis, at the field it is about. It used to open the page on
/// whichever analysis was already selected, and the reader had to find the
/// failing one in the list.
#[test]
fn an_analysis_configuration_finding_opens_the_analysis_it_is_about() {
    let (mut app, transient, _) =
        app_with_an_unfinished_transient_beside_a_selected_operating_point();

    let report = collect_report(&app.state);
    let blocker = report
        .blockers
        .iter()
        .find(|issue| {
            issue.check == "Analyses" && issue.observed.starts_with("Transient stop time: ")
        })
        .expect("the unfinished stop time blocks the run");
    assert_eq!(
        blocker.remediation,
        PreflightRemediation::AnalysisField {
            analysis: transient,
            field: "Stop time".to_owned(),
        }
    );

    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, blocker.remediation.clone());

    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        app.state.simulate.simulation_page,
        rspice_app_state::state::SimulationPage::Analyses
    );
    assert_eq!(
        app.state.simulate.active_analysis_instance,
        Some(transient),
        "the page must arrive on the analysis that failed, not the one that was selected"
    );
}

/// An analysis removed since the pass is said to be gone. The page would
/// otherwise settle on its first analysis, which the finding is not about.
#[test]
fn a_plan_route_to_a_departed_analysis_states_its_refusal() {
    let (mut app, _, operating_point) =
        app_with_an_unfinished_transient_beside_a_selected_operating_point();

    apply_remediation(
        &mut app,
        PreflightRemediation::SimulationPlan {
            analysis: Some(rspice_app_state::product::AnalysisInstanceId::new()),
        },
    );

    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        app.state.simulate.active_analysis_instance,
        Some(operating_point),
        "a departed analysis leaves the selection where it was"
    );
    let refusal = app.state.prompt_text().expect("the refusal is stated");
    assert!(refusal.contains("no longer in the test"), "{refusal}");
}

/// A configured root that breaks the design rules, beside an open view the
/// run does not execute.
///
/// The root holds a resistor and no ground, so its checks find an error and
/// warnings. The reader is looking at another schematic.
fn app_with_a_failing_root_and_an_unrelated_open_view()
-> (RSpiceApp, rspice_app_state::state::CellViewRef) {
    use rspice_app_state::state::{CellViewRef, ComponentType, Point, SchematicState};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    app.state
        .model
        .workspace
        .schematic_editor_mut(&root.key())
        .expect("default configured root buffer")
        .editor
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    app.state.model.workspace.content.active_view =
        CellViewRef::new("user", "unrelated_editor", "schematic");
    app.state.model.schematic = SchematicState::default();
    app.state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(80, 80));
    (app, root)
}

/// Preflight checks the configured root once and publishes what the rules
/// found through the design-rule producer, under the identities the Check
/// command gives them. The report carries one blocker that stands for the
/// errors and re-files none of the findings, and the open view — which the
/// run does not execute — is not checked as a side effect.
#[test]
fn preflight_lists_each_design_rule_finding_once_under_the_configured_root() {
    use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticInputs;

    let (mut app, root) = app_with_a_failing_root_and_an_unrelated_open_view();
    let open_view = app.state.model.workspace.content.active_view.clone();

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let rules = app
        .state
        .model
        .diagnostics
        .batches()
        .find(|batch| {
            batch.inputs
                == DiagnosticInputs::DesignCheck {
                    subject: root.clone(),
                }
        })
        .expect("the configured root's findings are published by the design-rule producer")
        .clone();
    let errors = rules
        .records
        .iter()
        .filter(|record| record.level.is_error())
        .count();
    assert!(errors > 0, "an ungrounded root is an error: {rules:?}");
    assert!(
        !app.state.model.diagnostics.batches().any(|batch| {
            batch.inputs
                == DiagnosticInputs::DesignCheck {
                    subject: open_view.clone(),
                }
        }),
        "preflight does not check the view that happens to be open"
    );

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    let validation: Vec<&PreflightIssue> = report
        .blockers
        .iter()
        .filter(|issue| issue.check == "Design checks")
        .collect();
    assert_eq!(
        validation.len(),
        1,
        "one blocker stands for the rule errors"
    );
    assert_eq!(
        validation[0].remediation,
        PreflightRemediation::DesignChecks
    );
    assert!(
        validation[0]
            .observed
            .starts_with(&format!("{errors} design-rule error")),
        "{:?}",
        validation[0]
    );
    for record in &rules.records {
        assert!(
            !report
                .advisories
                .iter()
                .any(|advisory| advisory.message.contains(&record.message)),
            "a rule warning is not re-filed as an advisory: {}",
            record.message
        );
    }

    let listed =
        rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(&app.state);
    let rows: Vec<_> = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .collect();
    for record in &rules.records {
        assert_eq!(
            rows.iter()
                .filter(|row| row.id == record.canonical.diagnostic_id)
                .count(),
            1,
            "{} is listed once, as the rule finding it is",
            record.message
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.producer != record.canonical.source.as_ref()
                    && row.message.contains(&record.message)),
            "{} is not listed a second time by another producer",
            record.message
        );
    }
}

/// A dispatch finding stands as long as the report it came from. Dropping the
/// report used to leave its findings current, describing a pass nobody could
/// act on any more.
#[test]
fn invalidating_the_report_stales_the_findings_it_published() {
    use rspice_app_state::workbench::app_state::diagnostic_store::{
        BatchStanding, DiagnosticOwner,
    };

    let (mut app, _) = app_with_a_failing_root_and_an_unrelated_open_view();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let dispatch = app
        .state
        .model
        .diagnostics
        .batches()
        .find(|batch| batch.inputs.owner() == DiagnosticOwner::Dispatch)
        .expect("the pass publishes its findings")
        .clone();
    assert_eq!(
        app.state.diagnostic_batch_standing(&dispatch),
        BatchStanding::Current,
        "a pass's findings are current while its report stands"
    );

    app.invalidate_simulation_preflight();

    assert_eq!(
        app.state.diagnostic_batch_standing(&dispatch),
        BatchStanding::Stale,
        "an invalidated report's findings read stale, not deleted and not current"
    );
}

/// Following the blocker that stands for the rule errors leads to them: the
/// configured root opens, the page lists them, and the worst is current.
/// Nothing is re-run on the way.
#[test]
fn the_design_rule_blocker_opens_the_findings_without_re_running_them() {
    let (mut app, root) = app_with_a_failing_root_and_an_unrelated_open_view();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let worst = app
        .state
        .model
        .worst_design_rule_finding(&root)
        .expect("the root's findings are published");
    let published = app.state.model.design_rule_finding_identities(&root);
    let entries_before = app.state.model.log_buffer.entries().count();

    apply_remediation(&mut app, PreflightRemediation::DesignChecks);

    assert_eq!(app.state.model.workspace.content.active_view, root);
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert!(app.state.workbench.console_visible);
    assert_eq!(app.state.workbench.console_page, ConsolePage::Problems);
    assert_eq!(app.state.model.diagnostics.current_finding(), Some(worst));
    assert_eq!(
        app.state.model.design_rule_finding_identities(&root),
        published,
        "following a finding leaves the evidence it was following in place"
    );
    assert!(
        !app.state
            .model
            .log_buffer
            .entries()
            .skip(entries_before)
            .any(|entry| {
                entry.message.starts_with("Design checks: ")
                    || entry.message.starts_with("Cellview checks: ")
            }),
        "following a finding does not run the checks"
    );
}

/// A multi-tone sine with an added tone that is no harmonic of the harmonic
/// balance's fundamental is refused before the run, on the source, in the
/// engine's words: the source, the tone and the fundamental, and what to do.
#[test]
fn an_hb_test_refuses_a_multi_tone_with_a_tone_off_its_basis_before_it_runs() {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_app_state::state::{ComponentType, Point};

    let (mut app, root) = app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::VoltageSourceMultiTone, Point::new(0, 10)),
            (ComponentType::Resistor, Point::new(100, -10)),
        ],
        &[
            (Point::new(0, -10), Point::new(80, -10)),
            (Point::new(120, -10), Point::new(120, 30)),
            (Point::new(120, 30), Point::new(0, 30)),
        ],
        false,
    );
    let source = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.kind == ComponentType::VoltageSourceMultiTone)
        .expect("the multi-tone source is placed");
    source.value = "0".to_owned();
    source.params = "va=1 freq=1Meg tones=\"500m 1.5Meg 0\"".to_owned();
    let name = source.name.clone();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let (hb, _) = plan
        .insert(AnalysisKind::HarmonicBalance)
        .expect("a harmonic balance inserts");
    plan.edit(hb, |draft| {
        if let AnalysisDraft::HarmonicBalance(setup) = draft {
            setup.fundamental = "1Meg".to_owned();
            setup.harmonics = "4".to_owned();
        }
    })
    .expect("the harmonic balance takes the edit");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let tones: Vec<&PreflightIssue> = blockers
        .iter()
        .filter(|issue| issue.check == "Harmonic-balance tones")
        .collect();
    assert_eq!(tones.len(), 1, "{blockers:?}");
    let sentence = format!(
        "{name}'s tone at 1.5 MHz is neither a fundamental of the harmonic balance (1 MHz) nor \
         a mixing product it keeps; add the tone to the analysis or remove it from {name}"
    );
    assert!(
        tones[0]
            .observed
            .to_ascii_lowercase()
            .starts_with(&sentence.to_ascii_lowercase()),
        "{:?}",
        tones[0]
    );
    let PreflightRemediation::Drawing { cell_view, .. } = &tones[0].remediation else {
        panic!("the refusal is located on the source: {:?}", tones[0]);
    };
    assert_eq!(cell_view, &root);
}

/// A quasi-periodic steady state refuses, before it runs, a multi-tone sine
/// with an added tone its tone lattice does not hold, on the source, in the
/// engine's words.
#[test]
fn a_qpss_test_refuses_a_multi_tone_with_a_tone_off_its_lattice_before_it_runs() {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_app_state::state::{ComponentType, Point};

    let (mut app, root) = app_with_an_open_root(
        &[
            (ComponentType::Ground, Point::new(0, 40)),
            (ComponentType::VoltageSourceMultiTone, Point::new(0, 10)),
            (ComponentType::Resistor, Point::new(100, -10)),
        ],
        &[
            (Point::new(0, -10), Point::new(80, -10)),
            (Point::new(120, -10), Point::new(120, 30)),
            (Point::new(120, 30), Point::new(0, 30)),
        ],
        false,
    );
    let source = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.kind == ComponentType::VoltageSourceMultiTone)
        .expect("the multi-tone source is placed");
    source.value = "0".to_owned();
    source.params = "va=1 freq=1Meg tones=\"500m 1.2Meg 0; 250m 1.5Meg 0\"".to_owned();
    let name = source.name.clone();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let (qpss, _) = plan.insert(AnalysisKind::Qpss).expect("a QPSS inserts");
    plan.edit(qpss, |draft| {
        if let AnalysisDraft::Qpss(setup) = draft {
            setup.tones = "1Meg, 1.2Meg".to_owned();
            setup.harmonics = "2, 2".to_owned();
        }
    })
    .expect("the QPSS takes the edit");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let tones: Vec<&PreflightIssue> = blockers
        .iter()
        .filter(|issue| issue.check == "Quasi-periodic tones")
        .collect();
    assert_eq!(tones.len(), 1, "{blockers:?}");
    let sentence = format!(
        "{name}'s tone at 1.5 MHz is neither a fundamental of the quasi-periodic steady state"
    );
    assert!(
        tones[0]
            .observed
            .to_ascii_lowercase()
            .starts_with(&sentence.to_ascii_lowercase()),
        "{:?}",
        tones[0]
    );
    let PreflightRemediation::Drawing { cell_view, .. } = &tones[0].remediation else {
        panic!("the refusal is located on the source: {:?}", tones[0]);
    };
    assert_eq!(cell_view, &root);
}
