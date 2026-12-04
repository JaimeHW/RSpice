//! A QPSP's port noise survives a checked generated run and project reload,
//! read by PSP's names and units.
use super::RunTestHost;
use crate::io::project_io::ProjectSimulationResults;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use crate::state::{AnalysisType, ComponentType, Point, SimulationState};
use rspice_simulation_contract::quasi_periodic_draft::{
    QpspSidebandSelection, QpssDraft, QuasiPeriodicSParameterDraft,
};

/// Two RF ports through 50 ohm, two sine sources at the QPSS tones driving
/// loads of their own, a QPSS and a QPSP on it with port noise between the
/// ports at the sideband `(1,-1)`.
fn network() -> RunTestHost {
    let mut state = RunTestHost::default();
    state.model.sim_setup.run_set =
        rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    for (index, (kind, name, value, params, nodes)) in [
        (
            ComponentType::RfPort,
            "P1",
            "0",
            "port=1 z0=50",
            vec!["p1", "0"],
        ),
        (
            ComponentType::RfPort,
            "P2",
            "0",
            "port=2 z0=50",
            vec!["p2", "0"],
        ),
        (ComponentType::Resistor, "R1", "50", "", vec!["p1", "p2"]),
        (
            ComponentType::VoltageSourceSin,
            "V1",
            "SIN(0 1 1Meg)",
            "",
            vec!["t1", "0"],
        ),
        (ComponentType::Resistor, "R2", "1k", "", vec!["t1", "0"]),
        (
            ComponentType::VoltageSourceSin,
            "V2",
            "SIN(0 1 1.4142135623730951Meg)",
            "",
            vec!["t2", "0"],
        ),
        (ComponentType::Resistor, "R3", "1k", "", vec!["t2", "0"]),
        (ComponentType::Ground, "GND", "", "", vec!["0"]),
    ]
    .into_iter()
    .enumerate()
    {
        let id = state
            .model
            .schematic
            .add_component(kind, Point::new(100 + index as i32 * 200, 100));
        let component = state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .unwrap();
        component.name = name.into();
        component.value = value.into();
        component.params = params.into();
        let terminals = rspice_design::schematic::component_edit::legacy_terminal_points(component);
        assert_eq!(terminals.len(), nodes.len());
        for (terminal, node) in terminals.into_iter().zip(nodes) {
            let end = Point::new(
                terminal.x,
                terminal.y + if terminal.y < 100 { -20 } else { 20 },
            );
            state.model.schematic.add_wire(vec![terminal, end]).unwrap();
            state.model.schematic.add_net_label(end, node.into());
        }
    }
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    for id in plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(id, false).unwrap();
    }
    let (carrier, _) = plan.insert(AnalysisKind::Qpss).unwrap();
    plan.edit(carrier, |draft| {
        *draft = AnalysisDraft::Qpss(QpssDraft {
            tones: "1Meg, 1.4142135623730951Meg".into(),
            harmonics: "1, 1".into(),
            ..QpssDraft::default()
        });
    })
    .unwrap();
    let (consumer, _) = plan.insert(AnalysisKind::Qpsp).unwrap();
    plan.edit(consumer, |draft| {
        let mut network = QuasiPeriodicSParameterDraft {
            explicit_offsets: "10k".into(),
            sideband_selection: QpspSidebandSelection::Listed,
            lattices: "0, 0\n1, -1".into(),
            noise_parameters: true,
            ..QuasiPeriodicSParameterDraft::default()
        };
        network.noise.report_parameters = true;
        network.noise.input_sideband = "1, -1".into();
        network.noise.output_sideband = "1, -1".into();
        network.noise.reference_temperature = "300.15".into();
        network.noise.termination_temperature = "300.15".into();
        *draft = AnalysisDraft::Qpsp(network);
    })
    .unwrap();
    plan.bind_dependency(consumer, AnalysisKind::Qpss, carrier)
        .unwrap();
    state
}

#[test]
fn qpsp_port_noise_reads_three_decibels_and_survives_a_project_round_trip() {
    let run = crate::simulation::controller::test_execution::run_generated_batch(
        network(),
        rspice_results::run::SimulationRunLifecycle::Completed,
    );
    let retained = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::Qpsp)
        .unwrap();
    let original_digest = retained.result_data_digest();
    let mut state = SimulationState::default();
    state.retained.next_run_id = run.id;
    state.retained.runs = vec![run].into();
    let snapshot = crate::io::capture_simulation_results(&state);
    snapshot.validate().unwrap();
    let json = serde_json::to_string(&snapshot).unwrap();
    let restored = crate::io::simulation_state_from_results(
        serde_json::from_str::<ProjectSimulationResults>(&json).unwrap(),
    )
    .unwrap();
    let run = &restored.retained.runs[0];
    run.validate_provenance().unwrap();
    let result = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::Qpsp)
        .unwrap();
    assert_eq!(result.validate_retained_evidence(), Ok(()));
    assert_eq!(result.result_data_digest(), original_digest);
    let temperature = result.scalar_evidence("periodic_noise_reference_temperature_kelvin");
    assert!((temperature[0].value_in_unit("degC").unwrap().unwrap() - 27.0).abs() < 1e-10);
    // A 50 ohm series resistor between 50 ohm ports at its own temperature.
    let real = |name: &str| {
        let wave = result
            .waveforms
            .iter()
            .find(|wave| wave.name == name)
            .unwrap_or_else(|| panic!("{name} is kept"));
        (wave.y.read_whole().unwrap()[0], wave.unit.clone())
    };
    let (figure, unit) = real("PN_NF");
    assert!((figure - 3.010_299_956_639_812).abs() < 1e-7, "{figure}");
    assert_eq!(unit.as_deref(), Some("dB"));
    let (resistance, _) = real("PN_Rn");
    assert!((resistance - 50.0).abs() < 1e-6, "{resistance}");
    let covariance = result
        .waveforms
        .iter()
        .find(|wave| {
            wave.complex
                .as_ref()
                .is_some_and(|complex| complex.source_name == "Cw1_2[k=(1,-1),m=(1,-1)]")
        })
        .unwrap();
    assert_eq!(covariance.unit.as_deref(), Some("W/Hz"));
    let expected_covariance = -4.0 / 9.0 * rspice_core::constants::K_BOLTZMANN * 300.15;
    let value = covariance
        .complex
        .as_ref()
        .unwrap()
        .real
        .read_whole()
        .unwrap()[0];
    assert!((value / expected_covariance - 1.0).abs() < 1e-7, "{value}");
}
