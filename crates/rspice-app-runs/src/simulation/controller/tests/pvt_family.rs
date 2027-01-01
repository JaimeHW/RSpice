//! Project persistence for authenticated PVT point families.

use crate::state::{AnalysisResultFamilyMetadata, AnalysisType};

const DERATED_DIVIDER: &str = "temperature family\n\
     VDD vdd 0 DC 1.8 AC 1\n\
     R1 vdd out 1k TC1=0.01\n\
     R2 out 0 1k\n\
     C1 out 0 1p\n\
     .step temp list -40 27 125\n\
     .op\n\
     .end\n";

/// A run's retained results have to be an exact ordered prefix of the task
/// graph its receipt authenticated, and that is checked on project load as a
/// hard error rather than a warning. The family is a result, so it has to be a
/// task: a family assembled outside the task list would leave a saved run
/// carrying one more result than it had authenticated tasks, and the project
/// would refuse to reopen.
#[test]
fn a_temperature_run_is_an_authentic_prefix_of_its_receipt_and_survives_a_project_round_trip() {
    let run = super::super::test_execution::run_manual_batch(DERATED_DIVIDER);
    run.validate_provenance()
        .expect("every retained result answers for an authenticated task");
    assert_eq!(
        run.prepared_receipt()
            .expect("the run is sealed by its dispatch")
            .tasks()
            .len(),
        run.analyses.len(),
        "three points and the family they add up to, against four authenticated tasks"
    );

    let mut surplus = run.clone();
    let duplicate = surplus.analyses[0].clone();
    surplus.analyses.push(duplicate);
    surplus
        .validate_provenance()
        .expect_err("a result with no authenticated task cannot be retained");

    let mut simulation = crate::state::SimulationState::default();
    simulation.retained.next_run_id = run.id;
    simulation.retained.runs = vec![run].into();

    let persisted = crate::io::capture_simulation_results(&simulation);
    persisted
        .validate()
        .expect("a temperature run is persistable");

    let mut reloaded = crate::state::SimulationState::default();
    crate::io::restore_simulation_results(persisted, &mut reloaded)
        .expect("a saved temperature run reopens");

    let restored = reloaded
        .retained
        .runs
        .first()
        .expect("the run survives the reload");
    assert_eq!(
        restored.analyses.len(),
        simulation.retained.runs[0].analyses.len()
    );
    assert!(
        restored.analyses.iter().any(
            |analysis| analysis.analysis_type == AnalysisType::Parametric
                && matches!(
                    analysis.family_metadata,
                    Some(AnalysisResultFamilyMetadata::Parametric { .. })
                )
        ),
        "the parametric plot's axis survives the round trip"
    );
    restored
        .validate_provenance()
        .expect("the reloaded run is still an authentic prefix");
}

#[test]
fn a_changed_pvt_basis_keeps_successful_points_and_the_failed_family_after_reload() {
    const CONDITIONAL: &str = "Conditional family\n\
        VDD vdd 0 DC 1.8 AC 1\n\
        VBIAS bias 0 0\n\
        R1 vdd out 1k\n\
        R2 out 0 1k\n\
        .if (TEMPER < 50)\n\
        R3 vdd extra 1k\n\
        R4 extra 0 1k\n\
        .endif\n";
    for temperatures in ["27 85", "85 27"] {
        for analysis in [
            ".op",
            ".dc VDD 0 1.8 0.9",
            ".dc VDD 0 1.8 0.9 VBIAS 0 0.1 0.1",
            ".tran 1e-8 1e-6",
            ".tran 1e-8 1e-6 0.5e-6 1e-8",
            ".ac dec 2 1e3 1e4",
        ] {
            // An operating point needs a common node basis for its summary.
            // Swept analyses keep independent curves at each temperature.
            let summary = analysis == ".op";
            let source = format!("{CONDITIONAL}.temp {temperatures}\n{analysis}\n.end\n");
            let run = super::super::test_execution::run_manual_batch_with_lifecycle(
                &source,
                if summary {
                    rspice_results::run::SimulationRunLifecycle::Failed
                } else {
                    rspice_results::run::SimulationRunLifecycle::Completed
                },
            );
            let mut state = crate::state::SimulationState::default();
            state.retained.next_run_id = run.id;
            state.retained.runs = vec![run].into();
            let persisted = crate::io::capture_simulation_results(&state);
            persisted
                .validate()
                .expect("the temperature run remains saveable");
            let decoded = serde_json::from_slice(&serde_json::to_vec(&persisted).unwrap()).unwrap();
            let mut restored = crate::state::SimulationState::default();
            crate::io::restore_simulation_results(decoded, &mut restored).unwrap();
            let restored = &restored.retained.runs[0];
            assert_eq!(restored.analyses.len(), if summary { 3 } else { 2 });
            assert!(restored.analyses[..2].iter().all(|point| point.success));
            restored.validate_provenance().unwrap();
            if !summary {
                for (point, temp) in restored
                    .analyses
                    .iter()
                    .zip(temperatures.split_whitespace())
                {
                    assert_eq!(
                        point
                            .waveforms
                            .iter()
                            .any(|wave| wave.name.to_ascii_lowercase().contains("extra")),
                        temp == "27",
                        "{analysis} at {temp}: {:?}",
                        point
                            .waveforms
                            .iter()
                            .map(|wave| wave.name.as_str())
                            .collect::<Vec<_>>()
                    );
                }
                continue;
            }
            let family = &restored.analyses[2];
            assert!(!family.success);
            assert!(family.waveforms.is_empty());
            assert!(
                family
                    .error_message
                    .as_deref()
                    .unwrap()
                    .contains("point 2 changed the solved node basis")
            );
        }
    }
}

/// Two runs of one test: each corner of the later one answers to the same
/// corner of the earlier, wherever the set puts it, and a corner the earlier
/// run did not have answers to none.
#[test]
fn each_corner_of_a_run_answers_to_the_same_corner_of_an_earlier_run() {
    use super::super::test_execution::{pvt::run_set_divider, run_generated_batches};
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_results::counterpart::{NoCounterpart, counterpart};
    use rspice_simulation_contract::run_set::RunSetDimensionKind;

    let point = |analysis: &crate::state::AnalysisResult| {
        let point = analysis
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.pvt_point())
            .expect("a corner states its conditions");
        (point.temperature_celsius(), point.supply_voltage())
    };
    let mut state = run_generated_batches(
        run_set_divider(
            AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
            &["-40", "27", "125"],
        ),
        1,
    );
    // A colder corner put before the others moves each of them one place on.
    let temperature = state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
        .expect("the set sweeps temperature");
    *temperature = rspice_simulation_contract::run_set::RunSetDimension::new(
        "fixture-temperature",
        RunSetDimensionKind::Temperature,
        &["-55", "-40", "125"],
    );
    let state = run_generated_batches(state, 1);
    let mut runs = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .collect::<Vec<_>>();
    runs.sort_by_key(|run| run.id);
    let [first, second] = runs[..] else {
        panic!("two runs are kept");
    };
    let corners = second
        .analyses
        .iter()
        .filter(|analysis| analysis.dc_op.is_some())
        .collect::<Vec<_>>();
    assert_eq!(corners.len(), 6);
    for corner in corners {
        let own = point(corner);
        match counterpart(second, corner, first) {
            Ok(found) => {
                assert_eq!(point(found), own);
                assert_ne!(own.0, -55.0);
            }
            Err(absent) => {
                assert_eq!(absent, NoCounterpart::Point);
                assert_eq!(own.0, -55.0);
            }
        }
    }
}

/// Each corner's result leads to the deck that corner was solved from.
#[test]
fn a_corners_result_names_the_deck_it_was_solved_from() {
    use super::super::test_execution::{pvt::run_set_divider, run_generated_batches};
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};

    let state = run_generated_batches(
        run_set_divider(
            AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
            &["-40", "27", "125"],
        ),
        1,
    );
    let simulation = &state.model.simulation;
    let run = simulation.active_run().expect("the run is kept");
    let deck = simulation
        .retained
        .executed_decks
        .get(run.id)
        .expect("and its decks");
    let corners = run
        .analyses
        .iter()
        .filter(|analysis| analysis.dc_op.is_some())
        .filter_map(|analysis| analysis.provenance.as_ref())
        .collect::<Vec<_>>();
    assert_eq!(corners.len(), 6);
    let mut found = std::collections::BTreeSet::new();
    for corner in corners {
        let at = deck
            .point_solved_by(Some(corner.source_instance_id()))
            .expect("the corner's own deck");
        found.insert(at);
        let point = corner.pvt_point().expect("a corner states its conditions");
        let conditions = format!(
            "{} V \u{b7} {} \u{b0}C",
            point.supply_voltage().expect("its supply"),
            point.temperature_celsius()
        );
        let label = &deck.points[at].label;
        assert!(label.ends_with(&conditions), "{conditions}: {label}");
    }
    assert_eq!(found.len(), 6, "no two corners share a place");
}

/// An edit gives every analysis of a deck another identity; the edited deck
/// still answers to its earlier run, point by point.
#[test]
fn each_point_of_an_edited_deck_answers_to_its_earlier_run() {
    use super::super::test_execution::run_manual_deck_in;
    use super::super::test_host::RunTestHost;
    use rspice_results::counterpart::counterpart;

    let mut state = RunTestHost::default();
    let before = run_manual_deck_in(&mut state, DERATED_DIVIDER);
    let after = run_manual_deck_in(
        &mut state,
        &DERATED_DIVIDER.replace("R2 out 0 1k", "R2 out 0 2k"),
    );
    let points = |run: &crate::state::SimulationRun| {
        run.analyses
            .iter()
            .filter(|analysis| analysis.dc_op.is_some())
            .cloned()
            .collect::<Vec<_>>()
    };
    let (earlier, later) = (points(&before), points(&after));
    assert_eq!((earlier.len(), later.len()), (3, 3));
    for (earlier, later) in earlier.iter().zip(&later) {
        let identity = |analysis: &crate::state::AnalysisResult| {
            analysis
                .provenance
                .as_ref()
                .expect("a deck run keeps where each result came from")
                .source_instance_id()
        };
        assert_ne!(identity(earlier), identity(later));
        let found = counterpart(&after, later, &before).expect("the same point ran before");
        assert_eq!(identity(found), identity(earlier));
    }
}

/// Exactly one point of a run is the nominal one: the point that holds the
/// value the test uses of each thing its rows vary, wherever that value stands
/// in its row. The setup marks the same point before the run, and the run is
/// shown at it, though it is not the first one solved.
#[test]
fn one_point_of_a_run_is_nominal_and_it_is_the_one_the_setup_marks() {
    use super::super::test_execution::{pvt::run_set_divider, run_generated_batches};
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_simulation_contract::design_variable::DesignVariable;
    use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
    use rspice_simulation_contract::run_set::{
        AxisTarget, RunSetDimension, RunSetDimensionKind, resolve,
    };

    // VDD is 1.8 V and R2 is {RB}, 2 kohm: neither is first in its row, and
    // the reference temperature of 27 is not listed.
    let mut state = run_set_divider(
        AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
        &["85", "-40"],
    );
    for component in &mut state.model.schematic.document_mut_for_test().components {
        if component.name == "R2" {
            "{RB}".clone_into(&mut component.value);
        }
    }
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a plan")
        .id();
    state
        .model
        .workspace
        .content
        .add_design_variable(
            plan,
            DesignVariable::new(
                "RB",
                "2k",
                DesignVariableQuantity::Resistance,
                "",
                None,
                true,
            )
            .expect("a well-formed variable"),
        )
        .expect("the store takes the variable");
    let mut load = RunSetDimension::new(
        "fixture-load",
        RunSetDimensionKind::Parameter,
        &["1k", "2000", "3k"],
    );
    load.target = AxisTarget::Variable {
        name: Some("RB".to_owned()),
    };
    state.model.sim_setup.run_set.dimensions.push(load);

    let state = run_generated_batches(state, 1);
    let run = &state.model.simulation.retained.runs[0];
    let nominal = run
        .analyses
        .iter()
        .filter_map(|analysis| analysis.provenance.as_ref()?.pvt_point())
        .filter(|point| point.is_nominal())
        .collect::<Vec<_>>();
    let [nominal] = nominal[..] else {
        panic!("{} of the run's points are nominal", nominal.len());
    };
    assert_eq!(nominal.supply_voltage(), Some(1.8));
    assert_eq!(nominal.temperature_celsius(), 85.0);
    assert_eq!(nominal.swept_values()[0].value, "2000");
    let shown = state.model.simulation.active_analysis();
    let shown = shown.and_then(|analysis| analysis.provenance.as_ref()?.pvt_point());
    assert_eq!(shown, Some(nominal));
    assert_ne!(state.model.simulation.view.active_analysis_idx, Some(0));

    let marked = state.model.nominal();
    let points = resolve(&state.model.sim_setup.run_set).expect("the rows make points");
    let marked = points
        .iter()
        .filter(|point| marked.point.is(point))
        .map(|point| {
            point
                .coordinates
                .iter()
                .map(|(_, value)| value.lexical.as_str())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(marked, [["1.8", "85", "2000"]]);
}
