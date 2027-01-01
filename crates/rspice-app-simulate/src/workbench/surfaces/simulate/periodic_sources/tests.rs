//! When the circuit's sources are listed, and what is shown and waited for
//! while they are.

use super::*;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;
use rspice_app_state::workbench::examples::load_example;
use rspice_ui_kit::raster::HeadlessContext as _;

fn names(sources: &EnvelopeSourceCatalog) -> Vec<&str> {
    sources.names.iter().map(String::as_str).collect()
}

/// Draw the analysis editor once.
fn draw(ctx: &egui::Context, harness: &mut FeatureHarness<SimulateFeature>) {
    let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let mut cx = harness.cx();
            let participation = cx.state.run_set.participation(cx.model);
            analysis_editor(ui, &mut cx, 0.0, &participation);
        });
    });
}

/// A transient's form lists no sources, whatever is edited in it. A periodic
/// steady state's lists them once, and again when the design changes, not
/// when an analysis does.
#[test]
fn the_circuits_sources_are_listed_for_what_reads_them_and_once_for_each_design() {
    let mut harness = SimulateTestHost::harness();
    load_example("CMOS Inverter", &mut harness.model.schematic);
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let of_kind = |harness: &FeatureHarness<SimulateFeature>, kind| {
        harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the test has a plan")
            .instances()
            .iter()
            .find(|instance| instance.kind() == kind)
            .map(|instance| instance.id())
    };
    harness.state.active_analysis_instance = of_kind(&harness, AnalysisKind::Transient);
    assert!(harness.state.active_analysis_instance.is_some());
    draw(&ctx, &mut harness);
    insert_analysis_instance(&mut harness.cx(), AnalysisKind::Ac).expect("an AC is added");
    draw(&ctx, &mut harness);
    assert!(
        harness.state.periodic_sources.listed.is_none(),
        "neither form, nor adding an AC, reads the sources"
    );

    insert_analysis_instance(&mut harness.cx(), AnalysisKind::Pss).expect("a PSS is added");
    draw(&ctx, &mut harness);
    let listed = |harness: &FeatureHarness<SimulateFeature>| {
        let (_, listed) = harness
            .state
            .periodic_sources
            .listed
            .as_ref()
            .expect("a list");
        Arc::clone(listed)
    };
    let first = listed(&harness);
    assert_eq!(names(&first), ["VIN"]);

    // An edit of an analysis, and one more analysis, read nothing again.
    insert_analysis_instance(&mut harness.cx(), AnalysisKind::Transient).expect("one is added");
    harness.state.active_analysis_instance = of_kind(&harness, AnalysisKind::Pss);
    draw(&ctx, &mut harness);
    assert!(Arc::ptr_eq(&first, &listed(&harness)));

    load_example("Differential Pair", &mut harness.model.schematic);
    draw(&ctx, &mut harness);
    assert_eq!(names(&listed(&harness)), ["VIN1", "VIN2"]);
}

/// A form shows the last list while the design is read and says that it is;
/// what checks an edit gets the list of the design as it stands.
#[test]
fn a_form_shows_the_last_list_while_the_next_is_read_and_a_check_waits_for_it() {
    let mut harness = SimulateTestHost::harness();
    load_example("CMOS Inverter", &mut harness.model.schematic);
    let ctx = egui::Context::default();
    let mut sources = PeriodicSources {
        inline: false,
        ..PeriodicSources::default()
    };
    // Nothing is listed yet, and nothing is said against a source an
    // analysis names.
    let before = sources.shown(&ctx, &harness.model);
    if before.reading {
        assert!(!before.sources.is_read());
        let pss = PssDialogState {
            tone_sources: "VIN".to_owned(),
            ..PssDialogState::default()
        };
        assert_eq!(
            before
                .sources
                .dependency_repair_context()
                .validate_pss_sources(&pss),
            Ok(())
        );
    }
    assert_eq!(names(&sources.settled(&harness.model)), ["VIN"]);
    let first = sources.shown(&ctx, &harness.model);
    assert!(!first.reading);

    load_example("Differential Pair", &mut harness.model.schematic);
    let next = sources.shown(&ctx, &harness.model);
    if next.reading {
        assert!(Arc::ptr_eq(&next.sources, &first.sources));
    }
    let settled = sources.settled(&harness.model);
    assert_eq!(names(&settled), ["VIN1", "VIN2"]);
    assert!(settled.selection_error(&["VIN".to_owned()]).is_some());

    // Another test's list is never shown as the last one of this.
    let plan = crate::simulation::plan::SimulationPlan::new();
    harness.model.sim_setup.analysis_plan = Some(plan);
    load_example("CMOS Inverter", &mut harness.model.schematic);
    let other = sources.shown(&ctx, &harness.model);
    assert_ne!(names(&other.sources), ["VIN1", "VIN2"]);
}
