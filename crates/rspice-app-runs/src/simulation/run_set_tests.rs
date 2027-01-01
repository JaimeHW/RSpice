//! Application corner fixtures and run-space executor integration.

use rspice_simulation_contract::corner_config::CornerBaseAnalysis;
use rspice_simulation_contract::run_set::{
    ReferencePoint, RunSetAction, RunSetDimensionKind, RunSetState, compose, dispatch, resolve,
};

fn reference() -> ReferencePoint {
    ReferencePoint {
        temperature_celsius: 27.0,
    }
}

fn bound_default() -> RunSetState {
    let mut state = RunSetState::pvt_fixture();
    state
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        .expect("the default run set declares a supply axis")
        .target = rspice_simulation_contract::run_set::AxisTarget::Supply {
        sources: vec!["VDD".to_owned()],
    };
    state
}

fn set_values(state: &mut RunSetState, kind: RunSetDimensionKind, text: &str) {
    let id = state
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == kind)
        .expect("the default run set declares every kind")
        .id
        .clone();
    let transaction = dispatch(
        state,
        RunSetAction::SetValues {
            id,
            text: text.to_owned(),
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
}

fn key_of(state: &RunSetState, index: usize) -> String {
    compose(state)
        .expect("the space composes")
        .get(index)
        .expect("the composed space reaches this point")
        .point_key()
}

fn exclude(state: &mut RunSetState, key: &str) {
    let transaction = dispatch(
        state,
        RunSetAction::SwitchPoints {
            keys: vec![key.to_owned()],
            on: false,
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
}

#[test]
fn a_filtered_space_reaches_the_executor_as_the_points_it_resolved() {
    let mut state = bound_default();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS");
    set_values(&mut state, RunSetDimensionKind::Supply, "0.9\n1.1");
    set_values(&mut state, RunSetDimensionKind::Temperature, "-40\n125");
    let key = key_of(&state, 5);
    exclude(&mut state, &key);

    let config = state
        .to_corner_config(CornerBaseAnalysis::Op, reference())
        .expect("a filtered space is executable");
    assert_eq!(config.points.len(), 7);
    assert_eq!(config.num_corners(), 7);

    // Same count, same coordinates, same order as the run set resolved.
    let resolved = resolve(&state).expect("the filtered space resolves");
    assert_eq!(config.points.len(), resolved.len());
    for (point, spec) in resolved.iter().zip(&config.points) {
        assert_eq!(
            point.label(),
            format!(
                "{} · {} V · {} °C",
                spec.sections.words(),
                spec.voltage,
                spec.temperature_celsius
            )
        );
    }

    // The expansion the executor and operating-point preparation share must
    // return exactly that list, not the matrix the axes would rebuild.
    let expanded = rspice_simulation::sweeps::expand_corner_pvt_points(
        &rspice_simulation::sweeps::CornerRunConfig {
            section_sets: config.section_sets.clone(),
            voltages: config.voltages.clone(),
            temperatures_c: config.temperatures.clone(),
            full_matrix: true,
            points: config
                .points
                .iter()
                .map(|point| rspice_simulation::sweeps::CornerPoint {
                    sections: point.sections.clone(),
                    voltage: point.voltage,
                    temperature_c: point.temperature_celsius,
                })
                .collect(),
            ..Default::default()
        },
    )
    .expect("an explicit list expands");
    assert_eq!(expanded.len(), 7);
    for (index, (_, voltage, temperature)) in expanded.iter().enumerate() {
        assert_eq!(*voltage, config.points[index].voltage);
        assert_eq!(*temperature, config.points[index].temperature_celsius);
    }
}

/// A point switched off is not run, in the every-combination mode a run set
/// starts in: of two supplies by three temperatures, switching off 1.62 V at
/// 27 °C runs the other five points, each once.
#[test]
fn a_point_switched_off_is_not_run() {
    use crate::simulation::controller::test_execution::{
        pvt::run_set_divider, run_generated_batch,
    };
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};

    let mut state = run_set_divider(
        AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
        &["-40", "27", "125"],
    );
    let switched_off = compose(&state.model.sim_setup.run_set)
        .expect("the space composes")
        .iter()
        .find(|point| {
            let at = |kind, value: &str| {
                point.coordinates.iter().any(|(dimension, coordinate)| {
                    dimension.kind() == kind && coordinate.lexical == value
                })
            };
            at(RunSetDimensionKind::Supply, "1.62") && at(RunSetDimensionKind::Temperature, "27")
        })
        .expect("the space holds 1.62 V at 27 °C")
        .point_key();
    exclude(&mut state.model.sim_setup.run_set, &switched_off);

    let run = run_generated_batch(
        state,
        rspice_results::run::SimulationRunLifecycle::Completed,
    );

    let mut ran = run
        .analyses
        .iter()
        .filter_map(|analysis| analysis.provenance.as_ref()?.pvt_point())
        .map(|point| {
            (
                point
                    .supply_voltage()
                    .map(|volts| (volts * 100.0).round() as i64),
                point.temperature_celsius().round() as i64,
            )
        })
        .collect::<Vec<_>>();
    ran.sort_unstable();
    assert_eq!(
        ran,
        [
            (Some(162), -40),
            (Some(162), 125),
            (Some(180), -40),
            (Some(180), 27),
            (Some(180), 125),
        ],
        "the five points left on run, each once"
    );
}

/// A supply row that lists one voltage runs the 1.8 V source at that
/// voltage, and one that lists two runs it at each.
#[test]
fn a_supply_row_runs_the_circuit_at_the_voltages_it_lists() {
    use crate::simulation::controller::test_execution::{
        pvt::run_set_divider, run_generated_batch,
    };
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};

    for listed in ["3.3", "3.3\n1.8"] {
        let mut state = run_set_divider(
            AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
            &["27"],
        );
        state.model.sim_setup.run_set.dimensions[0]
            .set_values(listed)
            .expect("the voltages read");
        let run = run_generated_batch(
            state,
            rspice_results::run::SimulationRunLifecycle::Completed,
        );
        let solved = run
            .analyses
            .iter()
            .map(|analysis| {
                let point = analysis
                    .provenance
                    .as_ref()
                    .and_then(|provenance| provenance.pvt_point())
                    .expect("a point");
                let out = analysis
                    .waveforms
                    .iter()
                    .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))
                    .and_then(|wave| wave.y.sample(0))
                    .expect("V(out)");
                (point.supply_voltage().expect("a supply"), out)
            })
            .collect::<Vec<_>>();
        let voltages: Vec<f64> = listed.lines().map(|text| text.parse().unwrap()).collect();
        assert_eq!(
            solved.iter().map(|(supply, _)| *supply).collect::<Vec<_>>(),
            voltages
        );
        for (supply, out) in solved {
            assert!((out - supply / 2.0).abs() < 1e-6, "{supply} V: {out}");
        }
    }
}
