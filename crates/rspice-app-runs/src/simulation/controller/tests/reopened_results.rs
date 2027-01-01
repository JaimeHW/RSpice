//! A project opened again before its results files are checked keeps every
//! kind of result: one whose evidence repeats its curves is not judged by
//! curves that cannot be read yet.

use std::time::Duration;

use super::*;
use crate::io::project_io::{ProjectSnapshot, load_project_text, serialize_project_file};
use crate::simulation::controller::test_execution::run_manual_deck_in;
use crate::simulation::controller::test_host::RunTestHost;
use crate::state::{SimulationRun, SimulationState};
use rspice_results::noise::{NoiseFigureEvidence, NoiseSummary, PeriodicNoiseConversionEvidence};

const LOOP: &str = "* single-pole loop
e1 eo 0 ctrl 0 -1000
vprobe eo x 0
r1 x ctrl 1k
c1 ctrl 0 159.154943091895n
.stb dec 20 10 10meg probe=vprobe
.end
";
const PERIODIC: &str = "* driven filter
V1 in 0 SIN(0 1 1Meg)
R1 in out 1k
C1 out 0 1n
.pss fund=1Meg points=128 harms=8
.pnoise dec 10 1 1Meg out=out
.end
";
const TWO_TONES: &str = "* driven divider
V1 in 0 SIN(1 .1 1k)
R1 in out 1k
R2 out 0 1k
C1 out 0 100n
.QPSS 1k 1.4142135623730951k HARMS=1
.QPAC LIN 2 10 100 SOURCE=V1 OUT=V(out) INLATTICE=(0,0) OUTLATTICE=(0,0)
.QPXF LIN 2 10 100 SOURCES=(V1) OUT=V(out) INLATTICES=((0,0)) OUTLATTICE=(0,0)
.QPNOISE LIN 2 10 100 OUT=V(out) OUTLATTICE=(0,0)
.end
";
/// A squarer, whose output has no response at the tone itself, beside an
/// amplifier, which has one.
const DISTORTION: &str = "* squarer beside an amplifier
V1 in 0 DC 0 DISTOF1 1
B1 square 0 V=V(in)*V(in)
R1 square 0 1k
B2 out 0 V=10*V(in)+0.1*V(in)^2+0.05*V(in)^3
R2 out 0 1k
.disto dec 2 1k 10k
.end
";
const LISTED_SWEEP: &str = "* divider
V1 in 0 1
R1 in out 1k
R2 out 0 1k
.dc V1 LIST 1 3 2
.end
";

/// Harmonic-balance noise with its noise figure, which no deck's card asks
/// for, in a run of its own.
fn noise_figure_run(id: u64) -> SimulationRun {
    let figure = std::sync::Arc::new(NoiseFigureEvidence {
        input_source: "V1".into(),
        source_resistor: "Rs".into(),
        source_resistance_ohm: 50.0,
        source_temperature_kelvin: 300.15,
        reference_temperature_kelvin: 290.0,
        frequencies: vec![1e3, 1e4],
        decibels: vec![2.0, 3.0],
    });
    let result = SimulationController::new().convert_to_analysis_result_with_metadata_owned(
        crate::simulation::SimulationResult::Noise {
            output_unit: None,
            frequencies: figure.frequencies.clone(),
            output_noise: vec![1e-18, 2e-18],
            phase_noise: None,
            input_noise: Some(vec![3e-18, 4e-18]),
            contributors: Default::default(),
            summary: Some(NoiseSummary {
                conversion: Some(PeriodicNoiseConversionEvidence {
                    sampling: None,
                    input_source: "V1".into(),
                    carrier_hz: 1e6,
                    input_sideband: -1,
                    output_sideband: 1,
                    max_sideband: 4,
                }),
                noise_figure: Some(figure),
                band: (1e3, 1e4),
                ..Default::default()
            }),
            measurements: vec![],
        },
        AnalysisType::Hbnoise,
        "HBNOISE",
    );
    let mut run = SimulationRun::new(id);
    run.keep_analysis(result);
    run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.mark_running().unwrap();
    run.finish_lifecycle(SimulationRunLifecycle::Completed)
        .unwrap();
    run
}

#[test]
fn every_kind_of_result_opens_before_its_file_is_checked() {
    let root = std::env::temp_dir().join(format!("rspice-reopened-results-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let saved = root.join("kinds.rspiceproj");
    // Opened from another name, so no file of the folder is one this process has checked.
    let file = root.join("moved.rspiceproj");

    let mut host = RunTestHost::default();
    for deck in [LOOP, PERIODIC, TWO_TONES, LISTED_SWEEP, DISTORTION] {
        let run = run_manual_deck_in(&mut host, deck);
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed, "{deck}");
    }
    let simulation = &mut host.model.simulation;
    simulation.retained.next_run_id += 1;
    let mut runs: Vec<_> = simulation.retained.runs.iter().cloned().collect();
    runs.push(noise_figure_run(simulation.retained.next_run_id));
    simulation.retained.runs = runs.into();
    let kinds = |simulation: &SimulationState| -> Vec<(AnalysisType, String)> {
        simulation
            .retained
            .runs
            .iter()
            .flat_map(|run| &run.analyses)
            .map(|analysis| {
                (
                    analysis.analysis_type,
                    analysis.result_data_digest().to_string(),
                )
            })
            .collect()
    };
    let kept = kinds(simulation);
    for kind in [
        AnalysisType::Stb,
        AnalysisType::Pnoise,
        AnalysisType::Qpss,
        AnalysisType::Qpac,
        AnalysisType::Qpxf,
        AnalysisType::Qpnoise,
        AnalysisType::DcSweep,
        AnalysisType::Disto,
        AnalysisType::Hbnoise,
    ] {
        assert!(kept.iter().any(|(kept, _)| *kept == kind), "{kind:?} ran");
    }

    let results = crate::io::capture_simulation_results(simulation);
    crate::io::result_segments::keep_segments_now(results.stored_segments(), &saved)
        .expect("the results are kept beside the project");
    let mut libraries = crate::state::LibraryManager::with_primitives();
    let workspace = crate::state::ProjectWorkspace::new_bootstrapped(&mut libraries);
    let project = ProjectSnapshot::new_with_simulation_results(workspace, libraries, results);
    let text = serialize_project_file(&project).expect("the project serializes");
    drop((project, host));
    std::fs::rename(
        root.join("results").join("kinds"),
        root.join("results").join("moved"),
    )
    .unwrap();

    let loaded =
        rspice_results::store_reader::opening_unchecked(|| load_project_text(&text, Some(&file)))
            .expect("the project opens");
    assert_eq!(loaded.file.simulation_results_warning, None);
    let mut opened = crate::io::simulation_state_from_results(loaded.file.simulation_results)
        .expect("the history opens");
    assert_eq!(opened.retained.runs.len(), 6);
    assert!(
        opened
            .retained
            .runs
            .iter()
            .all(|run| run.checking_results().is_some()),
        "every run is being checked"
    );

    let mut checks = Vec::new();
    crate::io::result_segments::start_segment_checks(&mut checks);
    for check in &checks {
        assert!(check.wait(Duration::from_secs(60)));
    }
    assert!(!crate::io::result_segments::poll_segment_checks(&mut opened, &mut checks).running);
    for analysis in opened.retained.runs.iter().flat_map(|run| &run.analyses) {
        assert_eq!(
            analysis.validate_retained_evidence(),
            Ok(()),
            "{:?} checks once its curves read",
            analysis.analysis_type
        );
    }
    assert_eq!(kinds(&opened), kept);
    drop(opened);
    let _ = std::fs::remove_dir_all(&root);
}

/// A distortion run of a squarer ends in a whole result: its ratio to a
/// response it does not have is a gap the curves kept beside it prove, and no
/// other gap is taken for one.
#[test]
fn a_squarers_distortion_run_is_a_whole_result() {
    let mut host = RunTestHost::default();
    let run = run_manual_deck_in(&mut host, DISTORTION);
    assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
    let mut kept = run.analyses[0].data.clone();
    // As a small result is held: every sample in memory.
    for trace in &mut kept.waveforms {
        let wave = &mut trace.data;
        wave.x = wave.x.samples(..).collect::<Vec<_>>().into();
        wave.y = wave.y.samples(..).collect::<Vec<_>>().into();
        if let Some(complex) = &mut wave.complex {
            complex.real = complex.real.samples(..).collect::<Vec<_>>().into();
            complex.imag = complex.imag.samples(..).collect::<Vec<_>>().into();
        }
    }
    let place = |name: &str| {
        kept.waveforms
            .iter()
            .position(|trace| trace.data.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} is kept"))
    };
    for name in [
        "|V(square) 2f1/F1|",
        "phase(V(square) 2f1/F1)",
        "V(square) THD",
    ] {
        assert!(
            kept.waveforms[place(name)].data.has_missing_samples(),
            "{name}"
        );
    }
    assert_eq!(kept.validate_retained_evidence(), Ok(()));

    let mut unproved = kept.clone();
    unproved.waveforms.remove(place("|V(square) 2f1|"));
    let refused = unproved.validate_retained_evidence().unwrap_err();
    assert!(refused.contains("has a missing sample"), "{refused}");

    let mut invented = kept.clone();
    let wave = &mut invented.waveforms[place("V(out) THD")].data;
    wave.y = vec![f64::NAN; wave.y.len()].into();
    let refused = invented.validate_retained_evidence().unwrap_err();
    assert!(
        refused
            .to_ascii_lowercase()
            .contains("'v(out) thd' has a missing sample"),
        "{refused}"
    );
}
