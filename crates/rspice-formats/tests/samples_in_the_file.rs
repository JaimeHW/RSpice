//! A project for another person holds the samples of its results.
#![cfg(feature = "project-results")]

use std::sync::Arc;

use rspice_formats::project_results::{
    ProjectSimulationResults, ProjectSimulationResultsData, ProjectSimulationRun,
    ProjectWaveformData, TextWithSamples, saving_file,
};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::result_import::{ResultImportFormat, ResultImportSource};
use rspice_results::run::{ExecutionTarget, SimulationRun, SimulationRunLifecycle};
use rspice_results::run_receipt::SimulationRunProvenance;
use rspice_results::waveform::RetainedWaveform;

fn run(id: u64, axis: Vec<f64>) -> ProjectSimulationRun {
    let mut run = SimulationRun::new(id, 0.0, ExecutionTarget::LocalDesktop);
    let axis = Arc::new(axis);
    let signal = |name: &str, samples: Vec<f64>| {
        RetainedWaveform::new(name, Arc::clone(&axis), samples).with_unit("V")
    };
    let mut analysis =
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN", 0.0).with_waveforms(vec![
            signal("V(in)", vec![1.0, 0.1 + 0.2, -0.0]),
            signal("V(out)", vec![2.5e-300, f64::NAN, 1.0 / 3.0]),
        ]);
    // A gap is a sample that an imported file did not have.
    analysis.import_source = Some(ResultImportSource {
        source_name: "gaps.raw".into(),
        format: ResultImportFormat::SpiceRaw,
        coordinate: None,
        family_member: None,
        event_dump: None,
    });
    run.add_analysis(analysis);
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.lifecycle = SimulationRunLifecycle::Completed;
    ProjectSimulationRun::from_run(&run, |waveform| {
        ProjectWaveformData::from_waveform(waveform, "#ff0000".into(), true)
    })
}

#[test]
fn a_file_with_its_samples_reads_back_the_same_and_holds_each_axis_once() {
    let results = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![
            run(1, vec![0.0, 1.25e-9, 7.0]),
            run(2, vec![0.0, 3.5e-9, 7.0]),
        ]
        .into(),
        next_run_id: 3,
        ..Default::default()
    });
    let written = TextWithSamples::of(|text| {
        saving_file(|| serde_json::to_writer_pretty(text, &results)).map_err(Into::into)
    })
    .expect("it is written");
    // Three samples for each of the two signals and their axis, in each run.
    assert_eq!(written.sample_count(), 18);
    let pieces = written
        .pieces()
        .map(|piece| piece.text().expect("it is read"));
    let written =
        String::from_utf8(pieces.flat_map(|text| text.into_owned()).collect()).expect("it is text");
    assert_eq!(written.matches("1.25e-9").count(), 1);
    assert_eq!(written.matches("3.5e-9").count(), 1);

    let read: ProjectSimulationResults = serde_json::from_str(&written).expect("it opens");
    read.validate().expect("its digests stand");
    assert_eq!(read, results);
    let samples = |run: usize, signal: usize| {
        let waveform = &read.runs[run].analyses[0].waveforms[signal];
        let y = waveform.y.in_memory().expect("the samples are here");
        (
            waveform.x.in_memory().expect("the axis is here").to_vec(),
            y.iter().map(|sample| sample.to_bits()).collect::<Vec<_>>(),
        )
    };
    assert_eq!(samples(1, 1).0, [0.0, 3.5e-9, 7.0]);
    assert_eq!(samples(0, 0).1[1], (0.1_f64 + 0.2).to_bits());
    assert!(f64::from_bits(samples(0, 1).1[1]).is_nan());
}
