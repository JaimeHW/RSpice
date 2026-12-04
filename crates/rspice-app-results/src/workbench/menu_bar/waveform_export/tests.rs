//! The export registry is a closed contract, not a menu that grew.
//!
//! Ten ids, each governing its own availability, so a format cannot ship
//! without a rule for when it is offered. The rest pin what each sheet
//! actually writes: a report or table exports the evidence it rendered, and a
//! saved path stays reopenable. Each binary container's encoder dispatch,
//! round trip and refusals are in `binary_formats`.

use super::*;
use crate::workbench::documents::result_document::test_fixtures::{MockExportWorkflowIo, waveform};
use crate::workbench::documents::result_document::test_host::ResultsTestHost;

mod binary_formats;
mod family;
mod periodic_noise;
mod pwl;
mod spice_raw;
mod streamed;
mod typed_csv;

use std::path::PathBuf;

use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisResultPayload, AnalysisType,
    ComplexResultValue, FloquetOrbitKindEvidence, FloquetSpectrumCertificateEvidence,
    FloquetSpectrumEvidence, FloquetStabilityVerdictEvidence, PssFloquetMultiplierEvidence,
    PstbFloquetModeEvidence, PstbStabilityClassificationEvidence, RetainedTrace,
    SensitivityResultMode, SensitivityResultRow, SimulationRun,
};

fn floquet_certificate(problem_order: u64) -> FloquetSpectrumCertificateEvidence {
    FloquetSpectrumCertificateEvidence {
        problem_order,
        max_backward_error: 0.0,
        qualification_tolerance:
            FloquetSpectrumCertificateEvidence::canonical_qualification_tolerance(problem_order)
                .unwrap(),
    }
}

fn dc_op_with_one_node() -> crate::state::DcOpResult {
    crate::state::DcOpResult {
        node_voltages: vec![crate::state::OperatingPointValue {
            name: "V(out)".to_owned(),
            value: 1.25,
            unit: "V".to_owned(),
        }],
        ..crate::state::DcOpResult::default()
    }
}

#[test]
fn export_registry_matches_the_contract_ids_and_refuses_any_other() {
    assert_eq!(
        ResultExportFormat::ALL.map(ResultExportFormat::canonical_id),
        [
            "rspice-result-bundle",
            "rspice-dataset-bundle",
            "csv-rfc4180",
            "tsv",
            "touchstone-v2",
            "hdf5",
            "numpy-npy",
            "numpy-npz",
            "matlab-v5",
            "vcd",
            "spice-raw-binary",
            "spice-raw-ascii",
            "spice-pwl",
        ]
    );
    // Every id in the vocabulary has an encoder now that MATLAB v5 has one,
    // so the only thing left to refuse is an id that is not in it.
    for format in ResultExportFormat::ALL {
        result_export_format_availability_by_id(format.canonical_id())
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let error = result_export_format_availability_by_id("matlab-v7.3")
        .expect_err("an import-only id is not part of the export vocabulary");
    assert!(error.contains("matlab-v7.3"), "{error}");
}

fn complex_waveform(
    name: &str,
    source_name: &str,
    x: Vec<f64>,
    display_y: Vec<f64>,
    real: Vec<f64>,
    imag: Vec<f64>,
) -> RetainedTrace {
    RetainedTrace::new(name.to_owned(), x, display_y, "#4f81bd").with_complex_components(
        source_name.to_owned(),
        real,
        imag,
    )
}

fn last_log_message(state: &ResultsTestHost) -> String {
    state
        .model
        .log_buffer
        .entries()
        .last()
        .expect("a user-facing log line is emitted")
        .message
        .clone()
}

/// A refused export answers on the status bar.
fn refusal(state: &ResultsTestHost) -> String {
    state
        .prompt_text()
        .expect("the refusal answers on the status bar")
        .to_owned()
}

fn state_with_typed_result(analysis: AnalysisResult) -> ResultsTestHost {
    let viewer = match analysis.analysis_type {
        AnalysisType::DcOp => crate::workbench::ResultViewer::Op,
        AnalysisType::PoleZero => crate::workbench::ResultViewer::PoleZero,
        AnalysisType::Sensitivity => crate::workbench::ResultViewer::Contribution,
        AnalysisType::Tf => crate::workbench::ResultViewer::TransferFunction,
        AnalysisType::Optimization => crate::workbench::ResultViewer::Optimization,
        kind if kind.is_time_domain() => crate::workbench::ResultViewer::Waves,
        kind if kind.is_bode_response() || kind.is_raw_frequency_curve() => {
            crate::workbench::ResultViewer::Bode
        }
        _ => crate::workbench::ResultViewer::Table,
    };
    let mut run = SimulationRun::new(1);
    run.add_analysis(analysis);
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, viewer);
    state
}

fn activate_result_document(state: &mut ResultsTestHost, viewer: crate::workbench::ResultViewer) {
    let dataset_id = state
        .model
        .simulation
        .active_run()
        .expect("test retains an active result run")
        .dataset_id;
    state.workbench.documents.activate(
        crate::workbench::state::WorkspaceDocumentId::ResultDataset(dataset_id),
    );
    state.results.results.session.viewer = viewer;
}

fn bind_active_fft_authority(state: &mut ResultsTestHost) {
    let authority = {
        let run = state
            .model
            .simulation
            .active_run()
            .expect("test retains an active result run");
        let analysis = state
            .model
            .simulation
            .active_analysis()
            .expect("test retains an active result analysis");
        crate::state::SpecializedViewerCacheProvenance::for_analysis(run.dataset_id, analysis)
    };
    state
        .results
        .analysis
        .bind_specialized_viewer_cache(crate::state::ActiveViewer::Fft, authority);
}

#[test]
fn report_and_table_sheets_export_the_evidence_they_render() {
    let mut op = AnalysisResult::new(1, AnalysisType::DcOp, "OP");
    op.dc_op = Some(crate::state::DcOpResult {
        node_voltages: vec![crate::state::OperatingPointValue {
            name: "V(out)".to_owned(),
            value: 1.25,
            unit: "V".to_owned(),
        }],
        ..crate::state::DcOpResult::default()
    });
    let mut op_state = state_with_typed_result(op);
    let op_io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut op_state.results_parts(),
        &op_io,
        &DatasetExportChoice::default(),
    );
    let op_csv = &op_io.text_files.borrow()[0].1;
    assert!(op_csv.contains("node_voltage,V(out),,,value,1.25000000000000000e0,V"));

    let optimization = AnalysisResult::new(1, AnalysisType::Optimization, "Optimization")
        .with_family_metadata(AnalysisResultFamilyMetadata::Optimization {
            best_objectives: Vec::new(),
            best_constraints: Vec::new(),
            iterations: vec![0.0, 1.0],
            best_cost: 0.25,
            best_variables: [("w".to_owned(), 1.5e-6)].into_iter().collect(),
            converged: true,
        })
        .with_waveforms(vec![
            waveform("OPT_COST", vec![0.0, 1.0], vec![1.0, 0.25]),
            waveform("OPT_w", vec![0.0, 1.0], vec![1.0e-6, 1.5e-6]),
        ]);
    let mut optimization_state = state_with_typed_result(optimization);
    let optimization_io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut optimization_state.results_parts(),
        &optimization_io,
        &DatasetExportChoice::default(),
    );
    let optimization = &optimization_io.text_files.borrow()[0].1;
    assert!(optimization.contains("converged,true"));
    assert!(optimization.contains("iteration,cost,w"));
    assert!(optimization.contains("1.00000000000000000e0,2.50000000000000000e-1"));
}

/// Copy values puts on the clipboard what the sheet's TSV data export
/// writes: the same rows, nothing rounded, for a sheet that owns its table
/// (the optimizer's stacked sections and the blank line between them
/// included) and for a plain wave stack alike.
#[test]
fn copied_values_are_what_the_tsv_export_writes() {
    for (analysis, shown) in
        [
            (
                AnalysisResult::new(1, AnalysisType::Optimization, "Optimization")
                    .with_family_metadata(AnalysisResultFamilyMetadata::Optimization {
                        best_objectives: Vec::new(),
                        best_constraints: Vec::new(),
                        iterations: vec![0.0, 1.0],
                        best_cost: 0.25,
                        best_variables: [("w".to_owned(), 1.5e-6)].into_iter().collect(),
                        converged: true,
                    })
                    .with_waveforms(vec![
                        waveform("OPT_COST", vec![0.0, 1.0], vec![1.0, 0.25]),
                        waveform("OPT_w", vec![0.0, 1.0], vec![1.0e-6, 1.5e-6]),
                    ]),
                "\n\niteration\tcost\tw\n",
            ),
            (
                AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
                    .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.0])]),
                "V(out)",
            ),
        ]
    {
        let mut state = state_with_typed_result(analysis);
        let copied = active_sheet_values(state.results_reads()).expect("the sheet copies");
        assert!(copied.contains(shown), "{copied}");
        assert!(copied.lines().next().unwrap().contains('\t'), "{copied}");
        state
            .model
            .preferences
            .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 2)
            .expect("TSV preference");
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        assert_eq!(io.text_files.borrow()[0].1, copied);
    }
}

/// A derived sheet must export the curve it drew, not the samples it was
/// derived from.
///
/// The export routed on the retained payload alone, so exporting from the
/// FFT sheet wrote the transient — the input to the spectrum, never the
/// spectrum. The distribution and the eye had the same gap, and none of
/// the three is retained anywhere the payload path can see.
#[test]
fn csv_export_from_a_derived_sheet_publishes_what_that_sheet_draws() {
    use rspice_results_ui::fft::data::SpectrumNormalization;

    let transient = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.0])]);
    let mut state = state_with_typed_result(transient);
    state.results.analysis.fft_state.normalization = SpectrumNormalization::Peak;
    state
        .results
        .analysis
        .fft_state
        .load_data(rspice_results_ui::fft::spectrum_fixture(
            "V(out)",
            &[0.0, 1.0e3, 2.0e3],
            &[1.0, 0.5, 0.25],
            &[0.0, 0.1, 0.2],
            4_000.0,
            SpectrumNormalization::Peak,
        ));
    bind_active_fft_authority(&mut state);
    state.results.results.session.viewer = crate::workbench::ResultViewer::Fft;
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("rspice-spectrum.csv"));
    let spectrum = files[0].1.clone();
    drop(files);
    assert!(
        spectrum.contains("frequency_hz,magnitude,magnitude_db,phase_rad"),
        "{spectrum}"
    );
    assert!(spectrum.contains("2.00000000000000000e3"), "{spectrum}");
    assert!(
        !spectrum.contains("V(out)\ntime"),
        "the transient leaked into a spectrum export: {spectrum}"
    );

    // The distribution exports its bins, not the Monte-Carlo waveform.
    let mut state = state_with_typed_result(
        AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC")
            .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0], vec![0.9, 1.1])])
            .with_family_metadata(crate::state::AnalysisResultFamilyMetadata::MonteCarlo {
                seed: 7,
                runs_requested: 3,
                runs_completed: 3,
                failures: 0,
                all_converged: true,
                member_measurements: Vec::new(),
                variables: vec![crate::state::MonteCarloVariableMetadata {
                    mean_confidence: None,
                    name: "V(out)".to_owned(),
                    samples: vec![1.0, 2.0, 3.0],
                    mean: 2.0,
                    std_dev: 1.0,
                    min: 1.0,
                    max: 3.0,
                }],
            }),
    );
    state.results.analysis.histogram_state.bin_count = 1;
    let run = &mut state.model.simulation.retained.runs[0];
    run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.mark_running().unwrap();
    run.finish_lifecycle(crate::state::SimulationRunLifecycle::Completed)
        .unwrap();
    state.model.simulation.complete_run();
    state.model.simulation = crate::io::simulation_state_from_results(
        crate::io::capture_simulation_results(&state.model.simulation),
    )
    .unwrap();
    state.results.results.session.viewer = crate::workbench::ResultViewer::Hist;
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("rspice-distribution.csv"));
    assert!(files[0].1.contains("data_max,3.00000000000000000e0,"));
    assert!(
        files[0].1.contains("bin_lower,bin_upper,count,weight"),
        "{}",
        files[0].1
    );
    drop(files);
    for mode in rspice_results::histogram::HistogramDisplayMode::ALL {
        state.results.analysis.histogram_state.mode = mode;
        let export = histogram_bins_csv(state.results_reads()).unwrap();
        assert!(
            export
                .contents
                .contains(&format!("display_mode,{},", mode.label()))
        );
        if mode == rspice_results::histogram::HistogramDisplayMode::Cdf {
            assert!(
                export
                    .contents
                    .contains("observation,cumulative_probability")
            );
            assert!(
                export
                    .contents
                    .contains("3.00000000000000000e0,1.00000000000000000e0")
            );
        } else {
            assert!(export.contents.contains("bin_center,display_ordinate"));
        }
    }
}

#[test]
fn unavailable_fft_export_never_falls_through_to_the_source_transient() {
    use rspice_results_ui::fft::data::SpectrumNormalization;

    let transient = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.0])]);
    let mut state = state_with_typed_result(transient);
    // A data-only partial transaction must not count as an exportable FFT.
    state.results.analysis.fft_state.data = Some(rspice_results_ui::fft::spectrum_fixture(
        "partial",
        &[0.0, 1.0e3, 2.0e3],
        &[1.0, 0.5, 0.25],
        &[0.0, 0.1, 0.2],
        4_000.0,
        SpectrumNormalization::Peak,
    ));
    bind_active_fft_authority(&mut state);
    state.results.results.session.viewer = crate::workbench::ResultViewer::Fft;
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.text_files.borrow().is_empty());
    assert!(io.datasets.borrow().is_empty());
    assert!(refusal(&state).contains("derived analysis is incomplete"));
}

#[test]
fn fft_export_rejects_complete_but_unbound_or_stale_cache_evidence() {
    use rspice_results_ui::fft::data::SpectrumNormalization;

    for stale in [false, true] {
        let transient = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.0])]);
        let mut state = state_with_typed_result(transient);
        state
            .results
            .analysis
            .fft_state
            .load_data(rspice_results_ui::fft::spectrum_fixture(
                "V(stale)",
                &[0.0, 1.0e3, 2.0e3],
                &[1.0, 0.5, 0.25],
                &[0.0, 0.1, 0.2],
                4_000.0,
                SpectrumNormalization::Peak,
            ));
        if stale {
            let dataset_id = state.model.simulation.active_run().unwrap().dataset_id;
            let foreign = AnalysisResult::new(999, AnalysisType::Transient, "FOREIGN");
            let authority =
                crate::state::SpecializedViewerCacheProvenance::for_analysis(dataset_id, &foreign);
            state
                .results
                .analysis
                .bind_specialized_viewer_cache(crate::state::ActiveViewer::Fft, authority);
        }
        state.results.results.session.viewer = crate::workbench::ResultViewer::Fft;
        let io = MockExportWorkflowIo::default();

        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );

        assert!(io.text_files.borrow().is_empty());
        assert!(io.datasets.borrow().is_empty());
        assert!(refusal(&state).contains("does not belong to the displayed result"));
    }
}

/// A sheet that plots a retained vector keeps the payload path: its
/// export already is what it shows, and a second writer would be a
/// second answer to the same question.
#[test]
fn csv_export_from_a_retained_sheet_is_unchanged_by_the_derived_route() {
    let mut state = state_with_typed_result(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![waveform(
            "V(out)",
            vec![0.0, 1.0],
            vec![0.0, 2.0],
        )]),
    );
    state.results.results.session.viewer = crate::workbench::ResultViewer::Waves;
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(
        io.text_files.borrow().is_empty(),
        "a waveform sheet must still go through the waveform dataset writer"
    );
    assert_eq!(io.datasets.borrow().len(), 1);
}

#[test]
fn csv_export_publishes_exact_pole_zero_evidence_without_pseudo_waveforms() {
    let analysis = AnalysisResult::new(1, AnalysisType::PoleZero, "PZ")
        .with_result_payload(AnalysisResultPayload::PoleZero {
        poles: vec![ComplexResultValue {
            real: -1.0,
            imaginary: 2.0,
        }],
        zeros: vec![ComplexResultValue {
            real: -3.0,
            imaginary: 0.0,
        }],
        pole_evidence: crate::state::PoleZeroRootSetEvidence::Qualified {
            certificate: crate::state::PoleZeroSpectrumCertificate {
                asymptotically_stable: None,
                problem_order: 1,
                infinite_count: 0,
                max_backward_error: 1.0e-14,
                qualification_tolerance:
                    crate::state::PoleZeroSpectrumCertificate::canonical_qualification_tolerance(1)
                        .unwrap(),
            },
        },
        zero_evidence: crate::state::PoleZeroRootSetEvidence::Qualified {
            certificate: crate::state::PoleZeroSpectrumCertificate {
                asymptotically_stable: None,
                problem_order: 1,
                infinite_count: 0,
                max_backward_error: 2.0e-14,
                qualification_tolerance:
                    crate::state::PoleZeroSpectrumCertificate::canonical_qualification_tolerance(1)
                        .unwrap(),
            },
        },
        gain: Some(4.25),
    });
    let mut state = state_with_typed_result(analysis);
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.datasets.borrow().is_empty());
    assert_eq!(io.dialog_titles.borrow().as_slice(), &["Export Result CSV"]);
    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("pole-zero.csv"));
    assert_eq!(
        files[0].1,
        concat!(
            "record,index,real_rad_per_s,imaginary_rad_per_s,value\n",
            "gain,,,,4.25000000000000000e0\n",
            "pole_evidence,,,,qualified\n",
            "pole_problem_order,,,,1\n",
            "pole_infinite_count,,,,0\n",
            "pole_max_backward_error,,,,9.99999999999999999e-15\n",
            "pole_qualification_tolerance,,,,2.84217094304040074e-14\n",
            "pole_asymptotically_stable,,,,\n",
            "zero_evidence,,,,qualified\n",
            "zero_problem_order,,,,1\n",
            "zero_infinite_count,,,,0\n",
            "zero_max_backward_error,,,,2.00000000000000000e-14\n",
            "zero_qualification_tolerance,,,,2.84217094304040074e-14\n",
            "zero_asymptotically_stable,,,,\n",
            "pole,0,-1.00000000000000000e0,2.00000000000000000e0,\n",
            "zero,0,-3.00000000000000000e0,0.00000000000000000e0,\n",
        )
    );
}

#[test]
fn csv_export_marks_unavailable_pole_zero_gain_explicitly() {
    let analysis = AnalysisResult::new(1, AnalysisType::PoleZero, "PZ")
        .with_result_payload(AnalysisResultPayload::PoleZero {
        poles: vec![ComplexResultValue {
            real: -1.0,
            imaginary: 2.0,
        }],
        zeros: Vec::new(),
        pole_evidence: crate::state::PoleZeroRootSetEvidence::Qualified {
            certificate: crate::state::PoleZeroSpectrumCertificate {
                asymptotically_stable: None,
                problem_order: 1,
                infinite_count: 0,
                max_backward_error: 1.0e-14,
                qualification_tolerance:
                    crate::state::PoleZeroSpectrumCertificate::canonical_qualification_tolerance(1)
                        .unwrap(),
            },
        },
        zero_evidence: crate::state::PoleZeroRootSetEvidence::NotRequested,
        gain: None,
    });
    let mut state = state_with_typed_result(analysis);
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("pole-zero.csv"));
    assert_eq!(
        files[0].1,
        concat!(
            "record,index,real_rad_per_s,imaginary_rad_per_s,value\n",
            "gain,,,,unavailable\n",
            "pole_evidence,,,,qualified\n",
            "pole_problem_order,,,,1\n",
            "pole_infinite_count,,,,0\n",
            "pole_max_backward_error,,,,9.99999999999999999e-15\n",
            "pole_qualification_tolerance,,,,2.84217094304040074e-14\n",
            "pole_asymptotically_stable,,,,\n",
            "zero_evidence,,,,not requested\n",
            "pole,0,-1.00000000000000000e0,2.00000000000000000e0,\n",
        )
    );
}

#[test]
fn current_impulse_csv_retains_exact_charge_owner_and_zero_event_coverage() {
    let mut history = crate::state::current_impulse_history_fixture();
    let mut zero = history.traces[0].clone();
    zero.owner = rspice_core::CurrentImpulseOwner::DeviceLead {
        device_name: "Q1".into(),
        parameter: "ic".into(),
    };
    zero.points.clear();
    history.traces.push(zero);
    let analysis =
        crate::state::AnalysisResult::new(1, crate::state::AnalysisType::Transient, "TRAN")
            .with_result_payload(crate::state::AnalysisResultPayload::TransientEvents {
                voltage_impulses: None,
                digital_traces: vec![],
                real_traces: vec![],
                digital_buses: vec![],
                current_impulses: Some(history),
                hdl_sources: Vec::new(),
            });
    let csv = prepare_typed_result_csv(&analysis).unwrap();
    let rows: Vec<Vec<_>> = csv
        .contents
        .lines()
        .map(|line| line.split(',').collect())
        .collect();
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|row| row.len() == 16));
    assert_eq!(rows[0][8], "charge_coulombs");
    assert_eq!(rows[1][5], "section");
    assert_eq!(rows[2][5], "coverage");
    assert_eq!(rows[3][0], "V1");
    assert_eq!(rows[3][6], "branch");
    assert_eq!(rows[3][2].parse::<f64>().unwrap(), 0.3);
    assert_eq!(rows[3][8].parse::<f64>().unwrap(), -0.002);
    assert_eq!(&rows[4][5..8], ["coverage", "device_lead", "ic"]);
    assert_eq!(&rows[4][11..13], ["true", "true"]);
    assert_eq!(rows[4][8], "");
}

#[test]
fn csv_export_publishes_canonical_sensitivity_rows_and_basis() {
    let analysis = AnalysisResult::new(1, AnalysisType::Sensitivity, "SENS").with_result_payload(
        AnalysisResultPayload::Sensitivity {
            output: "V(out), differential".to_owned(),
            result_mode: SensitivityResultMode::Ac {
                frequency_hz: 10_000.0,
            },
            rows: vec![SensitivityResultRow {
                parameter: "width".to_owned(),
                raw: (2.0).into(),
                normalized: (0.5).into(),
            }],
        },
    );
    let mut state = state_with_typed_result(analysis);
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("sensitivity.csv"));
    assert_eq!(
        files[0].1,
        concat!(
            "parameter,raw_sensitivity,normalized_sensitivity,output,mode,frequency_hz,raw_status,normalized_status,phase_sensitivity,phase_status\n",
            "width,2.00000000000000000e0,5.00000000000000000e-1,\"V(out), differential\",ac,1.00000000000000000e4,available,available,,\n",
        )
    );
}

/// One row per variable per frequency, under the header the single-point
/// payload writes. A study of a sweep is many answers about each variable,
/// and a wide table keyed by frequency would make the column set depend on
/// the sweep the run happened to ask for.
#[test]
fn a_swept_sensitivity_exports_one_row_per_parameter_per_frequency() {
    use crate::state::{
        ComplexResultValue, SensitivityBasisEvidence, SensitivityStudyEvidence, SensitivityStudyRow,
    };
    use rspice_core::analysis::sensitivity::SensitivityValue;
    let analysis = AnalysisResult::new(1, AnalysisType::Sensitivity, "SENS").with_result_payload(
        AnalysisResultPayload::SensitivityStudy {
            evidence: std::sync::Arc::new(SensitivityStudyEvidence {
                output: "V(OUT)".to_owned(),
                filter: "R1 PARAM:*".to_owned(),
                basis: SensitivityBasisEvidence::Ac {
                    frequencies_hz: vec![10.0, 100.0],
                    output: vec![
                        ComplexResultValue {
                            real: 1.0,
                            imaginary: 0.0,
                        },
                        ComplexResultValue {
                            real: 0.5,
                            imaginary: 0.0,
                        },
                    ],
                },
                rows: vec![SensitivityStudyRow {
                    parameter: "PARAM:GAIN".to_owned(),
                    nominal_value: 2.0,
                    raw: vec![
                        SensitivityValue::Available(1.0),
                        SensitivityValue::Available(2.0),
                    ],
                    normalized: vec![
                        SensitivityValue::Available(0.25),
                        SensitivityValue::Available(0.5),
                    ],
                    phase: vec![
                        SensitivityValue::Available(0.0),
                        SensitivityValue::Available(-1.5),
                    ],
                }],
            }),
        },
    );
    let mut state = state_with_typed_result(analysis);
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("sensitivity.csv"));
    assert_eq!(
        files[0].1,
        concat!(
            "parameter,raw_sensitivity,normalized_sensitivity,output,mode,frequency_hz,raw_status,normalized_status,phase_sensitivity,phase_status\n",
            "PARAM:GAIN,1.00000000000000000e0,2.50000000000000000e-1,V(OUT),ac,1.00000000000000000e1,available,available,0.00000000000000000e0,available\n",
            "PARAM:GAIN,2.00000000000000000e0,5.00000000000000000e-1,V(OUT),ac,1.00000000000000000e2,available,available,-1.50000000000000000e0,available\n",
        )
    );
}

#[test]
fn csv_export_preserves_unavailable_sensitivity_without_fabricating_zero() {
    use rspice_core::analysis::sensitivity::{SensitivityUnavailability, SensitivityValue};
    let analysis = AnalysisResult::new(1, AnalysisType::Sensitivity, "SENS").with_result_payload(
        AnalysisResultPayload::Sensitivity {
            output: "V(out)".to_owned(),
            result_mode: SensitivityResultMode::Dc,
            rows: vec![SensitivityResultRow {
                parameter: "gain".to_owned(),
                raw: 0.0.into(),
                normalized: SensitivityValue::unavailable(SensitivityUnavailability::ZeroOutput),
            }],
        },
    );
    let mut state = state_with_typed_result(analysis);
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    let files = io.text_files.borrow();
    assert_eq!(files.len(), 1);
    assert!(
        files[0]
            .1
            .ends_with("gain,0.00000000000000000e0,,V(out),dc,,available,zero-output,,\n"),
        "{}",
        files[0].1
    );
}

#[test]
fn typed_csv_exports_every_pss_multiplier_and_its_certificate() {
    let payload = AnalysisResultPayload::PssFloquet {
        period_s: 2.0,
        fundamental_frequency_hz: 0.5,
        iterations: 4,
        residual_norm: 1.0e-12,
        multipliers: vec![
            PssFloquetMultiplierEvidence {
                multiplier: ComplexResultValue {
                    real: 0.5,
                    imaginary: 0.0,
                },
            },
            PssFloquetMultiplierEvidence {
                multiplier: ComplexResultValue {
                    real: 0.25,
                    imaginary: 0.0,
                },
            },
        ],
        floquet_evidence: FloquetSpectrumEvidence::Qualified {
            certificate: floquet_certificate(2),
        },
        orbit_kind: FloquetOrbitKindEvidence::Driven,
        trivial_multiplier_index: None,
        stability_verdict: FloquetStabilityVerdictEvidence::Stable,
    };
    let analysis = AnalysisResult::new(1, AnalysisType::Pss, "PSS")
        .with_waveforms(vec![waveform("display-only", vec![0.0], vec![1.0])])
        .with_result_payload(payload);

    let csv = prepare_typed_result_csv(&analysis).unwrap();

    assert_eq!(csv.default_name, "pss-floquet-evidence.csv");
    assert_eq!(
        csv.contents
            .lines()
            .filter(|line| line.starts_with("multiplier,"))
            .count(),
        2
    );
    assert!(
        csv.contents
            .contains("authenticated_complete_multiplier_count,2,count")
    );
    assert!(csv.contents.contains("certificate_problem_order,2,"));
    assert!(csv.contents.contains("floquet_evidence_json"));
    assert!(csv.contents.contains("qualified"));
}

#[test]
fn typed_csv_exports_complete_pstb_modes_and_all_stability_provenance() {
    let first = ComplexResultValue {
        real: 0.5,
        imaginary: 0.0,
    };
    let second = ComplexResultValue {
        real: 0.25,
        imaginary: 0.0,
    };
    let payload = AnalysisResultPayload::Pstb {
        period_s: 2.0,
        fundamental_frequency_hz: 0.5,
        stability_threshold: 1.0 + 1.0e-6,
        probe_instance: "LPROBE".to_owned(),
        detect_subharmonics: false,
        modes: vec![
            PstbFloquetModeEvidence {
                multiplier: first,
                exponent: ComplexResultValue {
                    real: first.real.ln() / 2.0,
                    imaginary: 0.0,
                },
                probe_participation: 0.25,
                is_unstable: false,
                is_trivial: false,
                subharmonic_order: None,
            },
            PstbFloquetModeEvidence {
                multiplier: second,
                exponent: ComplexResultValue {
                    real: second.real.ln() / 2.0,
                    imaginary: 0.0,
                },
                probe_participation: 0.75,
                is_unstable: false,
                is_trivial: false,
                subharmonic_order: None,
            },
        ],
        floquet_evidence: FloquetSpectrumEvidence::Qualified {
            certificate: floquet_certificate(2),
        },
        orbit_kind: FloquetOrbitKindEvidence::Driven,
        trivial_multiplier_index: None,
        stability_verdict: FloquetStabilityVerdictEvidence::Stable,
        stability_classification: PstbStabilityClassificationEvidence::Stable,
        min_stability_margin_db: Some(-20.0 * first.real.log10()),
        max_multiplier_magnitude: first.real,
        num_unstable: 0,
        subharmonics: Vec::new(),
        converged: true,
        iterations: 0,
    };
    let analysis = AnalysisResult::new(1, AnalysisType::Pstb, "PSTB")
        .with_waveforms(vec![waveform("bounded-display", vec![1.0], vec![0.5])])
        .with_result_payload(payload);

    let csv = prepare_typed_result_csv(&analysis).unwrap();

    assert_eq!(csv.default_name, "pstb-floquet-evidence.csv");
    assert_eq!(
        csv.contents
            .lines()
            .filter(|line| line.starts_with("mode,"))
            .count(),
        2,
        "display truncation must not truncate the authoritative mode export"
    );
    for field in [
        "stability_threshold",
        "probe_instance",
        "detect_subharmonics",
        "stability_verdict",
        "stability_classification",
        "min_stability_margin_db",
        "max_multiplier_magnitude",
        "num_unstable",
        "subharmonics",
        "certificate_problem_order",
    ] {
        assert!(csv.contents.contains(field), "missing {field}");
    }
    assert!(csv.contents.contains("LPROBE"));
    assert!(
        csv.contents
            .contains("authenticated_complete_mode_count,2,count")
    );
}

#[test]
fn bode_export_uses_the_displayed_frequency_analysis_not_the_global_selector() {
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2])]);
    let ac =
        AnalysisResult::new(2, AnalysisType::Ac, "AC Analysis").with_waveforms(vec![waveform(
            "|V(out)|",
            vec![1.0e3, 1.0e4, 1.0e5],
            vec![0.1, 0.2, 0.3],
        )]);

    let mut run = SimulationRun::new(7);
    run.add_analysis(transient.clone());
    run.add_analysis(ac);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    // Deliberately leave the simulation selector on TRAN while the Results
    // document displays Bode. Export authority is the document, not this
    // unrelated ordinal.
    state.model.simulation.view.active_analysis_idx = Some(0);
    state
        .model
        .simulation
        .view
        .replace_waveforms(transient.waveforms.clone());
    activate_result_document(&mut state, crate::workbench::ResultViewer::Bode);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let datasets = io.datasets.borrow();
    assert_eq!(datasets.len(), 1);
    let dataset = &datasets[0];
    assert_eq!(
        dataset.x_signal.as_ref().map(|signal| signal.name.as_str()),
        Some("frequency")
    );
    assert_eq!(dataset.signal_names(), vec!["|V(out)|"]);
    assert_eq!(dataset.point_count(), 3);
    assert_eq!(
        dataset
            .x_signal
            .as_ref()
            .map(|signal| signal.data.as_slice()),
        Some(&[1.0e3, 1.0e4, 1.0e5][..])
    );
    assert!(
        dataset
            .signals
            .iter()
            .find(|signal| signal.name == "V(out)")
            .is_none()
    );
}

#[test]
fn waves_export_preserves_every_displayed_analysis_and_independent_axes() {
    let tran_a = AnalysisResult::new(1, AnalysisType::Transient, "TRAN A")
        .with_waveforms(vec![waveform("V(a)", vec![0.0, 1.0], vec![1.0, 2.0])]);
    let tran_b =
        AnalysisResult::new(2, AnalysisType::Transient, "TRAN B").with_waveforms(vec![waveform(
            "V(b)",
            vec![10.0, 20.0, 30.0],
            vec![3.0, 4.0, 5.0],
        )]);
    let mut run = SimulationRun::new(7);
    run.add_analysis(tran_a);
    run.add_analysis(tran_b);
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);
    let io = MockExportWorkflowIo::default();

    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.datasets.borrow().is_empty());
    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("rspice-displayed-results.csv"));
    let csv = &files[0].1;
    assert!(csv.starts_with("dataset_id,analysis_sequence,analysis_label"));
    assert!(csv.contains(",1,TRAN A,TR,V(a),display,1,1.00000000000000000e0"));
    assert!(csv.contains(",2,TRAN B,TR,V(b),display,2,3.00000000000000000e1"));
}

#[test]
fn csv_export_preserves_single_analysis_axis_shape() {
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2])]);

    let mut run = SimulationRun::new(7);
    run.add_analysis(transient.clone());

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    state
        .model
        .simulation
        .view
        .replace_waveforms(transient.waveforms.clone());
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let datasets = io.datasets.borrow();
    assert_eq!(datasets.len(), 1);
    let dataset = &datasets[0];
    assert_eq!(
        dataset.x_signal.as_ref().map(|signal| signal.name.as_str()),
        Some("time")
    );
    assert_eq!(dataset.signal_names(), vec!["V(out)"]);
    assert_eq!(dataset.point_count(), 2);
}

#[test]
fn dc_export_uses_the_retained_swept_quantity_and_every_nested_curve() {
    use crate::simulation::controller::test_execution::dc_history::{nested_config, retain, solve};
    let nested = retain(solve(nested_config()));
    let current = retain(
        crate::simulation::controller::test_execution::run_manual_deck(
            "Current sweep\nIBIAS 0 out 0\nR1 out 0 1k\n.dc IBIAS 0 1m 0.5m\n.end\n",
        ),
    );
    for (analysis, source, unit, count) in [(nested, "V1", "V", 12), (current, "IBIAS", "A", 1)] {
        assert!(prepare_typed_result_csv(&analysis).is_none());
        let traces = analysis.waveforms.iter().collect::<Vec<_>>();
        let exported = prepare_single_analysis_dataset(&analysis, &traces, false).unwrap();
        let axis = exported.x_signal.as_ref().unwrap();
        assert_eq!(axis.name, source);
        assert_eq!(axis.unit, unit);
        assert_eq!(exported.signal_names().len(), count);
        for trace in &analysis.waveforms {
            assert!(exported.signal_names().contains(&trace.name.as_str()));
        }
    }
}

#[test]
fn csv_export_uses_the_displayed_analysis_without_a_global_analysis_selector() {
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2])]);
    let mut run = SimulationRun::new(7);
    run.add_analysis(transient.clone());

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state
        .model
        .simulation
        .view
        .replace_waveforms(transient.waveforms.clone());
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert_eq!(io.datasets.borrow().len(), 1);
    assert_eq!(io.datasets.borrow()[0].signal_names(), vec!["V(out)"]);
}

#[test]
fn csv_export_fails_closed_when_the_active_analysis_has_no_samples() {
    let mut run = SimulationRun::new(7);
    run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "Transient"));

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.dialog_titles.borrow().is_empty());
    assert!(io.datasets.borrow().is_empty());
    assert_eq!(refusal(&state), NO_SAMPLES_MESSAGE);
}

#[test]
fn csv_export_rejects_single_analysis_divergent_x_axes() {
    let transient =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            waveform("V(out)", vec![0.0, 1.0, 2.0], vec![0.0, 1.0, 2.0]),
            waveform("V(in)", vec![10.0, 20.0], vec![5.0, 6.0]),
        ]);

    let mut run = SimulationRun::new(7);
    run.add_analysis(transient);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.datasets.borrow().is_empty());
    assert!(refusal(&state).contains("different x-axis samples"));
}

#[test]
fn csv_export_ignores_divergent_axes_owned_by_an_inactive_analysis() {
    let transient =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            waveform("V(out)", vec![0.0, 1.0], vec![0.0, 1.0]),
            waveform("V(in)", vec![10.0, 20.0], vec![5.0, 6.0]),
        ]);
    let ac =
        AnalysisResult::new(2, AnalysisType::Ac, "AC Analysis").with_waveforms(vec![waveform(
            "|V(out)|",
            vec![1.0e3, 1.0e4],
            vec![0.1, 0.2],
        )]);

    let mut run = SimulationRun::new(7);
    run.add_analysis(transient);
    run.add_analysis(ac);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(1);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Bode);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let datasets = io.datasets.borrow();
    assert_eq!(datasets.len(), 1);
    let dataset = &datasets[0];
    assert_eq!(
        dataset.x_signal.as_ref().map(|signal| signal.name.as_str()),
        Some("frequency")
    );
    assert_eq!(dataset.signal_names(), vec!["|V(out)|"]);
}

/// A complex signal is written as its exact parts, and the file reads back as the one complex
/// signal it was, not as separate real traces.
#[test]
fn a_complex_ac_run_round_trips_through_csv_as_complex() {
    let current_real = f64::from_bits(1);
    let current_imag = -f64::from_bits(2);
    let ac = AnalysisResult::new(1, AnalysisType::Ac, "AC Analysis").with_waveforms(vec![
        complex_waveform(
            "|V(out)|",
            "V(out)",
            vec![1.0e3, 1.0e4],
            vec![1.0, 2.0],
            vec![0.8, 1.6],
            vec![0.6, 1.2],
        ),
        complex_waveform(
            "|I(V1)[sb=+0]|",
            "I(V1)[sb=+0]",
            vec![1.0e3, 1.0e4],
            vec![5.0e-4, current_real],
            vec![-5.0e-4, current_real],
            vec![0.0, current_imag],
        )
        .with_unit("A"),
    ]);

    let mut run = SimulationRun::new(7);
    run.add_analysis(ac);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Bode);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let datasets = io.datasets.borrow();
    assert_eq!(datasets.len(), 1);
    let dataset = &datasets[0];
    assert_eq!(
        dataset.x_signal.as_ref().map(|signal| signal.name.as_str()),
        Some("frequency")
    );
    assert_eq!(
        dataset.signal_names(),
        vec![
            "Re(V(out))",
            "Im(V(out))",
            "Re(I(V1)[sb=+0])",
            "Im(I(V1)[sb=+0])",
        ]
    );
    assert_eq!(
        dataset
            .signals
            .iter()
            .find(|signal| signal.name == "Re(V(out))")
            .map(|signal| signal.data.as_slice()),
        Some(&[0.8, 1.6][..])
    );
    assert_eq!(
        dataset
            .signals
            .iter()
            .find(|signal| signal.name == "Im(V(out))")
            .map(|signal| signal.data.as_slice()),
        Some(&[0.6, 1.2][..])
    );
    let current_real_signal = dataset
        .signals
        .iter()
        .find(|signal| signal.name == "Re(I(V1)[sb=+0])")
        .expect("exact current real components are exported");
    let current_imag_signal = dataset
        .signals
        .iter()
        .find(|signal| signal.name == "Im(I(V1)[sb=+0])")
        .expect("exact current imaginary components are exported");
    assert_eq!(current_real_signal.unit, "A");
    assert_eq!(current_imag_signal.unit, "A");
    assert_eq!(
        current_real_signal.data[1].to_bits(),
        current_real.to_bits()
    );
    assert_eq!(
        current_imag_signal.data[1].to_bits(),
        current_imag.to_bits()
    );

    for (format, name) in [
        (crate::io::WaveformFormat::Csv, "ac.csv"),
        (crate::io::WaveformFormat::Tsv, "ac.tsv"),
    ] {
        let text = crate::io::WaveformWriter::new(format)
            .write_text(dataset)
            .expect("the dataset writes");
        let parsed = crate::workbench::workflows::result_import_workflow::parse_result_dataset(
            name,
            text.as_bytes(),
        )
        .expect("the export reads back");
        assert_eq!(parsed.analysis_type, AnalysisType::Ac);
        let names: Vec<_> = parsed
            .waveforms
            .iter()
            .map(|waveform| waveform.name.as_str())
            .collect();
        assert_eq!(names, ["|V(out)|", "|I(V1)[sb=+0]|"], "{name}");
        let current = &parsed.waveforms[1];
        let parts = current.complex.as_ref().expect("the current is complex");
        assert_eq!(parts.source_name, "I(V1)[sb=+0]");
        assert_eq!(
            parts.real.sample(1).map(f64::to_bits),
            Some(current_real.to_bits())
        );
        assert_eq!(
            parts.imag.sample(1).map(f64::to_bits),
            Some(current_imag.to_bits())
        );
        assert_eq!(current.unit.as_deref(), Some("A"));
        let voltage = parsed.waveforms[0].complex.as_ref().expect("complex");
        assert_eq!(voltage.real.in_memory(), Some(&[0.8, 1.6][..]));
        assert_eq!(voltage.imag.in_memory(), Some(&[0.6, 1.2][..]));
        assert_eq!(parsed.waveforms[0].y.in_memory(), Some(&[1.0, 2.0][..]));
    }
}

#[test]
fn sp_noise_csv_keeps_signed_complex_components_and_export_metadata() {
    let analysis = AnalysisResult::new(1, AnalysisType::SParameter, "SP noise")
        .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
            reference_impedances_ohm: vec![50.0, 75.0],
            noise_reference_temperature_kelvin: Some(450.0),
        })
        .with_waveforms(vec![
            RetainedTrace::new("|CY(1,2)|", vec![1e6], vec![5e-20], "#fff")
                .with_unit("A²/Hz")
                .with_complex_components("CY(1,2)", vec![-3e-20], vec![4e-20]),
            RetainedTrace::new("F", vec![1e6], vec![3.0], "#fff").with_unit("1"),
        ]);
    let prepared = prepare_single_analysis_dataset(
        &analysis,
        &analysis.waveforms.iter().collect::<Vec<_>>(),
        false,
    )
    .unwrap();
    assert_eq!(
        prepared.metadata["noise_reference_temperature_kelvin"],
        "450"
    );
    assert_eq!(prepared.metadata["noise_covariance_unit"], "A²/Hz");
    let csv = crate::io::WaveformWriter::new(crate::io::WaveformFormat::Csv)
        .write_text(&prepared)
        .unwrap();
    assert!(csv.contains("CY(1,2)"), "{csv}");
    let real = prepared
        .signals
        .iter()
        .find(|signal| signal.data == [-3e-20])
        .expect("signed real covariance exports");
    assert!(real.name.contains("CY(1,2)"));
    assert_eq!(real.unit, "A²/Hz");
    assert!(prepared.signals.iter().any(|signal| signal.data == [4e-20]));
    assert!(
        csv.contains("-0.00000000000000000003") || csv.contains("-3e-20"),
        "{csv}"
    );
}

#[test]
fn touchstone_noise_retained_export_preserves_independent_grid() {
    let mut analysis = AnalysisResult::new(1, AnalysisType::SParameter, "SP noise")
        .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
            reference_impedances_ohm: vec![75.0, 100.0],
            noise_reference_temperature_kelvin: Some(290.0),
        });
    for name in ["S11", "S12", "S21", "S22"] {
        analysis.waveforms.push(
            RetainedTrace::new(format!("|{name}|"), vec![1e6, 3e6], vec![0.5; 2], "#fff")
                .with_complex_components(name, vec![0.5; 2], vec![0.0; 2]),
        );
    }
    analysis.waveforms.extend([
        RetainedTrace::new("Fmin", vec![2e6], vec![2.0], "#fff").with_unit("1"),
        RetainedTrace::new("Rn", vec![2e6], vec![15.0], "#fff").with_unit("Ω"),
        RetainedTrace::new("|Sopt|", vec![2e6], vec![0.5], "#fff")
            .with_complex_components("Sopt", vec![0.0], vec![-0.5])
            .with_unit("1"),
    ]);
    let waveforms = analysis.waveforms.iter().collect::<Vec<_>>();
    let dataset = prepare_single_analysis_dataset(&analysis, &waveforms, true).unwrap();
    let text = crate::io::WaveformWriter::new(crate::io::WaveformFormat::Touchstone)
        .write_text(&dataset)
        .unwrap();
    let restored = rspice_formats::read_touchstone_bytes("noise.ts", text.as_bytes()).unwrap();
    assert_eq!(
        restored
            .signals
            .iter()
            .find(|signal| signal.name == "Rn")
            .unwrap()
            .x_values
            .as_deref(),
        Some([2e6].as_slice())
    );
    assert!(
        (restored
            .signals
            .iter()
            .find(|signal| signal.name == "Sopt_IM")
            .unwrap()
            .data[0]
            + 0.5)
            .abs()
            < 1e-14
    );
    assert!(prepare_single_analysis_dataset(&analysis, &waveforms, false).is_err());
    let network_only = analysis.waveforms[..4].iter().collect::<Vec<_>>();
    let dataset = prepare_single_analysis_dataset(&analysis, &network_only, true).unwrap();
    let text = crate::io::WaveformWriter::new(crate::io::WaveformFormat::Touchstone)
        .write_text(&dataset)
        .unwrap();
    assert!(!text.contains("[Noise Data]"));
}

#[test]
fn engineering_export_preference_dispatches_compatible_touchstone() {
    let frequency = vec![1.0e6, 2.0e6];
    let waveforms = ["S11", "S12", "S21", "S22"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            complex_waveform(
                &format!("|{name}|"),
                name,
                frequency.clone(),
                vec![0.1 + index as f64 * 0.1, 0.2 + index as f64 * 0.1],
                vec![0.01 + index as f64 * 0.1, 0.02 + index as f64 * 0.1],
                vec![0.001 + index as f64 * 0.01, 0.002 + index as f64 * 0.01],
            )
        })
        .collect::<Vec<_>>();
    let ac = AnalysisResult::new(1, AnalysisType::SParameter, "S-parameters")
        .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
            noise_reference_temperature_kelvin: None,
            reference_impedances_ohm: vec![50.0, 75.0],
        })
        .with_waveforms(waveforms);
    let mut run = SimulationRun::new(7);
    run.add_analysis(ac);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Smith);
    state
        .model
        .preferences
        .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 1)
        .unwrap();

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.datasets.borrow().is_empty());
    assert_eq!(io.dialog_titles.borrow().as_slice(), &["Export Touchstone"]);
    let text_files = io.text_files.borrow();
    assert_eq!(text_files.len(), 1);
    // Ports of different references need version 2, which a `.s2p` may hold.
    assert_eq!(text_files[0].0, PathBuf::from("waveforms.s2p"));
    assert!(text_files[0].1.contains("[Version] 2.0"));
    assert!(text_files[0].1.contains("[Reference] 5e1 7.5e1"));
    assert!(text_files[0].1.contains("# Hz S RI R 50"));
    assert!(text_files[0].1.contains("1e6"));
}

/// A Touchstone export keeps the name the reader typed: `amp.s2p` stays `amp.s2p` and holds
/// version 1, which every reader of that name expects, and `amp.ts` holds version 2. A name of
/// neither kind gains the network's own extension.
#[test]
fn a_touchstone_export_keeps_the_name_the_reader_typed() {
    let frequency = vec![1.0e6, 2.0e6];
    let waveforms = ["S11", "S12", "S21", "S22"]
        .into_iter()
        .map(|name| {
            complex_waveform(
                &format!("|{name}|"),
                name,
                frequency.clone(),
                vec![0.5, 0.5],
                vec![0.3, 0.4],
                vec![0.4, 0.3],
            )
        })
        .collect::<Vec<_>>();
    let network = AnalysisResult::new(1, AnalysisType::SParameter, "S-parameters")
        .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
            noise_reference_temperature_kelvin: None,
            reference_impedances_ohm: vec![50.0, 50.0],
        })
        .with_waveforms(waveforms);
    for (typed, written, version_two) in [
        ("amp.s2p", "amp.s2p", false),
        ("AMP.S2P", "AMP.S2P", false),
        ("amp.ts", "amp.ts", true),
        ("amp", "amp.s2p", false),
        ("amp.s4p", "amp.s2p", false),
    ] {
        let mut run = SimulationRun::new(7);
        run.add_analysis(network.clone());
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        state.model.simulation.view.active_run_idx = Some(0);
        state.model.simulation.view.active_analysis_idx = Some(0);
        activate_result_document(&mut state, crate::workbench::ResultViewer::Smith);
        state
            .model
            .preferences
            .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 1)
            .unwrap();
        let io = MockExportWorkflowIo {
            typed_name: Some(PathBuf::from(typed)),
            ..MockExportWorkflowIo::default()
        };
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        let text_files = io.text_files.borrow();
        assert_eq!(text_files.len(), 1, "{typed}");
        let (path, text) = &text_files[0];
        assert_eq!(path, &PathBuf::from(written), "{typed}");
        assert_eq!(
            text.contains("[Version] 2.0"),
            version_two,
            "{typed}: {text}"
        );
        let reopened = crate::workbench::workflows::result_import_workflow::parse_result_dataset(
            written,
            text.as_bytes(),
        )
        .unwrap_or_else(|error| panic!("{typed}: the export reads back: {error}"));
        assert_eq!(reopened.analysis_type, AnalysisType::SParameter);
    }
}

#[test]
fn engineering_export_preference_dispatches_exact_tsv() {
    let transient =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            waveform(
                "V(out)",
                vec![0.0, 1.0e-6],
                vec![0.0, 1.234_567_890_123_456],
            ),
        ]);
    let mut state = state_with_typed_result(transient);
    state
        .model
        .preferences
        .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 2)
        .expect("TSV preference");
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert_eq!(
        io.dialog_titles.borrow().as_slice(),
        &["Export Waveform TSV"]
    );
    let files = io.text_files.borrow();
    assert_eq!(files[0].0, PathBuf::from("waveforms.tsv"));
    assert!(files[0].1.starts_with("time\tV(out)\n"));
    assert!(files[0].1.contains("1.234567890123456"));
}

#[test]
fn flat_export_refuses_mismatched_sample_lengths_without_opening_a_picker() {
    let transient =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            waveform("V(out)", vec![0.0, 1.0, 2.0], vec![0.0, 1.0]),
        ]);
    let mut state = state_with_typed_result(transient);
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    assert!(io.dialog_titles.borrow().is_empty());
    let message = last_log_message(&state);
    assert!(message.contains("did not verify"), "{message}");
    assert!(message.contains("coordinates"), "{message}");
}

#[test]
fn incompatible_touchstone_result_is_rejected_before_save_picker() {
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2])]);
    let mut run = SimulationRun::new(7);
    run.add_analysis(transient);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);
    state
        .model
        .preferences
        .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 1)
        .unwrap();

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.dialog_titles.borrow().is_empty());
    assert!(io.text_files.borrow().is_empty());
    // The refusal is the failed export's, said alone, as every Touchstone refusal is.
    assert_eq!(
        last_log_message(&state),
        "Touchstone export failed: The active result holds no S-parameter matrix; select CSV \
         export."
    );
    assert_eq!(state.prompt_text(), None);
}

/// A view that owns its export, or shows several analyses, refuses Touchstone as the failed
/// export it is, before any destination is asked for, in a sentence that reads under the
/// "Touchstone export failed" title and names what the view holds.
#[test]
fn a_touchstone_export_a_view_refuses_fails_the_export() {
    use rspice_results_ui::fft::data::SpectrumNormalization;

    let refused = |mut state: ResultsTestHost, reason: &str| {
        state
            .model
            .preferences
            .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 1)
            .unwrap();
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        assert!(
            io.dialog_titles.borrow().is_empty(),
            "{:?}",
            io.dialog_titles.borrow()
        );
        assert!(io.text_files.borrow().is_empty());
        assert_eq!(
            last_log_message(&state),
            format!("Touchstone export failed: {reason}")
        );
        assert_eq!(state.prompt_text(), None);
    };

    // A spectrum the FFT sheet computes from a transient.
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.0])]);
    let mut state = state_with_typed_result(transient);
    state
        .results
        .analysis
        .fft_state
        .load_data(rspice_results_ui::fft::spectrum_fixture(
            "V(out)",
            &[0.0, 1.0e3, 2.0e3],
            &[1.0, 0.5, 0.25],
            &[0.0, 0.1, 0.2],
            4_000.0,
            SpectrumNormalization::Peak,
        ));
    bind_active_fft_authority(&mut state);
    state.results.results.session.viewer = crate::workbench::ResultViewer::Fft;
    refused(
        state,
        "This view computes its curve from the result and holds no S-parameter matrix; select \
         CSV export.",
    );

    // The operating-point sheet's own table.
    let mut op = AnalysisResult::new(1, AnalysisType::DcOp, "OP");
    op.dc_op = Some(dc_op_with_one_node());
    refused(
        state_with_typed_result(op),
        "This Results sheet holds no S-parameter matrix; select CSV export.",
    );

    // A periodic steady state's Floquet evidence, a table of values.
    let pss = AnalysisResult::new(1, AnalysisType::Pss, "PSS")
        .with_waveforms(vec![waveform("display-only", vec![0.0], vec![1.0])])
        .with_result_payload(AnalysisResultPayload::PssFloquet {
            period_s: 2.0,
            fundamental_frequency_hz: 0.5,
            iterations: 4,
            residual_norm: 1.0e-12,
            multipliers: vec![PssFloquetMultiplierEvidence {
                multiplier: ComplexResultValue {
                    real: 0.5,
                    imaginary: 0.0,
                },
            }],
            floquet_evidence: FloquetSpectrumEvidence::Qualified {
                certificate: floquet_certificate(1),
            },
            orbit_kind: FloquetOrbitKindEvidence::Driven,
            trivial_multiplier_index: None,
            stability_verdict: FloquetStabilityVerdictEvidence::Stable,
        });
    refused(
        state_with_typed_result(pss),
        "The active result is a table of values, not an S-parameter matrix; select CSV export.",
    );

    // Two transients on one sheet.
    refused(
        stacked_export_state(1),
        "This view shows several analyses, and a Touchstone file holds one; choose the analysis \
         in Export result dataset\u{2026}, or select CSV export.",
    );
}

#[test]
fn a_quasi_periodic_network_exports_its_zero_sideband_block_to_touchstone_alone() {
    // Every port and listed sideband to every other, named as a run names them.
    let export = |modes: &str, sidebands: &[&str]| {
        let offsets = vec![1.0e5, 2.1e5];
        let mut names = Vec::new();
        for (output, input) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            for k in sidebands {
                for m in sidebands {
                    names.push(if (*k, *m) == ("(0,0)", "(0,0)") {
                        format!("S{modes}{output}{input}")
                    } else {
                        format!("S{modes}{output}{input}[k={k},m={m}]")
                    });
                }
            }
        }
        let waveforms = names
            .iter()
            .map(|name| {
                complex_waveform(
                    &format!("|{name}|"),
                    name,
                    offsets.clone(),
                    vec![0.1, 0.2],
                    vec![0.1, 0.2],
                    vec![0.0, 0.0],
                )
            })
            .collect::<Vec<_>>();
        let qpsp = AnalysisResult::new(1, AnalysisType::Qpsp, "QPSP")
            .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
                noise_reference_temperature_kelvin: None,
                reference_impedances_ohm: vec![50.0, 50.0],
            })
            .with_waveforms(waveforms);
        let mut run = SimulationRun::new(7);
        run.add_analysis(qpsp);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        state.model.simulation.view.active_run_idx = Some(0);
        state.model.simulation.view.active_analysis_idx = Some(0);
        activate_result_document(&mut state, crate::workbench::ResultViewer::Smith);
        state
            .model
            .preferences
            .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 1)
            .unwrap();
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        (state, io)
    };
    // Conversion terms join two frequencies, so a run without the zero pair
    // is refused before any destination is asked for.
    let (state, io) = export("", &["(1,1)"]);
    assert!(io.dialog_titles.borrow().is_empty());
    assert_eq!(
        last_log_message(&state),
        "Touchstone export failed: Touchstone holds one frequency per point, and this run has \
         no term between the zero sidebands; select CSV export."
    );
    assert_eq!(state.prompt_text(), None);
    // A mixed-mode run's waves are pairs, which no Touchstone port holds.
    let (state, io) = export("dd", &["(0,0)"]);
    assert!(io.dialog_titles.borrow().is_empty());
    assert_eq!(
        last_log_message(&state),
        "Touchstone export failed: Touchstone holds one wave per port, and this run reports its \
         ports as differential and common pairs; select CSV export."
    );
    assert_eq!(state.prompt_text(), None);
    // With the zero pair, the file holds that two-port network alone, and
    // its completion line says where the conversion terms are kept.
    let (state, io) = export("", &["(0,0)", "(1,1)"]);
    assert_eq!(io.dialog_titles.borrow().as_slice(), &["Export Touchstone"]);
    let text_files = io.text_files.borrow();
    assert_eq!(text_files[0].0, PathBuf::from("waveforms.s2p"));
    let rows = text_files[0]
        .1
        .lines()
        .filter(|line| !line.starts_with(['!', '#', '[']) && !line.trim().is_empty())
        .count();
    assert_eq!(rows, 2, "{}", text_files[0].1);
    assert!(
        refusal(&state).ends_with("; CSV export keeps the terms at other sidebands)"),
        "{}",
        refusal(&state)
    );
}

/// A periodic network's Touchstone file is its zero-sideband block, each port at its own
/// harmonic, as Spectre writes one: one matrix per offset. The terms at other sidebands sit at
/// other frequencies, so the completion line says CSV export keeps them, and CSV does.
#[test]
fn a_periodic_network_exports_its_zero_sideband_block_to_touchstone() {
    let export = |kind: AnalysisType, window: i32, format: usize| {
        let offsets = vec![1.0e4, 2.0e4];
        let mut names = Vec::new();
        for (output, input) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            names.push(format!("S{output}{input}"));
            for k in -window..=window {
                for m in -window..=window {
                    names.push(format!("S{output}{input}[k={k:+},m={m:+}]"));
                }
            }
        }
        let waveforms = names
            .iter()
            .map(|name| {
                complex_waveform(
                    &format!("|{name}|"),
                    name,
                    offsets.clone(),
                    vec![0.1, 0.2],
                    vec![0.1, 0.2],
                    vec![0.0, 0.0],
                )
            })
            .collect::<Vec<_>>();
        let network = AnalysisResult::new(1, kind, "periodic network")
            .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
                noise_reference_temperature_kelvin: None,
                reference_impedances_ohm: vec![50.0, 50.0],
            })
            .with_waveforms(waveforms);
        let mut run = SimulationRun::new(7);
        run.add_analysis(network);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        state.model.simulation.view.active_run_idx = Some(0);
        state.model.simulation.view.active_analysis_idx = Some(0);
        activate_result_document(&mut state, crate::workbench::ResultViewer::SParameters);
        state
            .model
            .preferences
            .set_choice(
                crate::workbench::ChoicePreference::EngineeringExport,
                format,
            )
            .unwrap();
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        (state, io)
    };
    let rows = |text: &str| {
        text.lines()
            .filter(|line| !line.starts_with(['!', '#', '[']) && !line.trim().is_empty())
            .count()
    };
    for kind in [AnalysisType::Psp, AnalysisType::Hbsp] {
        let (state, io) = export(kind, 1, 1);
        assert_eq!(
            io.dialog_titles.borrow().as_slice(),
            &["Export Touchstone"],
            "{kind:?}"
        );
        let text_files = io.text_files.borrow();
        assert_eq!(text_files[0].0, PathBuf::from("waveforms.s2p"), "{kind:?}");
        assert_eq!(rows(&text_files[0].1), 2, "{kind:?}: {}", text_files[0].1);
        assert!(
            refusal(&state).ends_with("; CSV export keeps the terms at other sidebands)"),
            "{kind:?}: {}",
            refusal(&state)
        );
        // CSV, the export the completion line names, writes every term.
        let (_, io) = export(kind, 1, 0);
        let datasets = io.datasets.borrow();
        assert_eq!(datasets.len(), 1, "{kind:?}");
        let names = datasets[0].signal_names();
        assert!(
            names.iter().any(|name| name.contains("S21[k=+1,m=-1]")),
            "{kind:?}: {names:?}"
        );
    }
    // A window of the zero sideband alone holds nothing the file leaves out.
    let (state, io) = export(AnalysisType::Psp, 0, 1);
    assert_eq!(io.dialog_titles.borrow().as_slice(), &["Export Touchstone"]);
    assert_eq!(io.text_files.borrow()[0].0, PathBuf::from("waveforms.s2p"));
    assert!(
        !refusal(&state).contains("other sidebands"),
        "{}",
        refusal(&state)
    );
}

#[test]
fn displayed_digits_never_reduce_csv_source_precision() {
    let exact = 1.234_567_890_123_456_f64;
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0], vec![exact])]);
    let mut run = SimulationRun::new(7);
    run.add_analysis(transient);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);
    state
        .model
        .preferences
        .set_scalar(
            crate::workbench::ScalarPreference::DisplayedSignificantDigits,
            3,
        )
        .unwrap();

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let datasets = io.datasets.borrow();
    assert_eq!(
        datasets[0]
            .signals
            .iter()
            .find(|signal| signal.name == "V(out)")
            .unwrap()
            .data,
        vec![exact]
    );
}

#[test]
fn csv_export_reports_browser_download_start_without_claiming_file_written() {
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2])]);
    let mut run = SimulationRun::new(7);
    run.add_analysis(transient.clone());

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    state
        .model
        .simulation
        .view
        .replace_waveforms(transient.waveforms.clone());
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);

    let io = MockExportWorkflowIo {
        saved_paths_are_reopenable: false,
        ..Default::default()
    };
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert_eq!(
        last_log_message(&state),
        "CSV download started: waveforms.csv (1 signals, 2 points; confirm the browser accepted the download)"
    );
}

/// A run with two traces, one of them hidden by the reader, exported from a
/// view showing `analyses` analyses.
fn hidden_trace_state(analyses: usize) -> ResultsTestHost {
    let mut run = SimulationRun::new(7);
    for index in 0..analyses {
        run.add_analysis(
            AnalysisResult::new(
                index as u64 + 1,
                AnalysisType::Transient,
                format!("Transient {index}"),
            )
            .with_waveforms(vec![
                waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2]),
                waveform("V(mid)", vec![0.0, 1.0e-6], vec![0.0, 0.6]),
            ]),
        );
    }
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    let waveforms = state.model.simulation.retained.runs[0].analyses[0]
        .waveforms
        .clone();
    state.model.simulation.view.replace_waveforms(waveforms);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);
    // Hide the second trace of every displayed analysis, exactly as a legend
    // chip or a navigator check-mark does.
    for index in 0..analyses {
        crate::workbench::documents::result_document::toggle_visibility(
            &mut state.results_parts(),
            index,
            1,
        );
    }
    state
}

/// Hiding a trace changes the export, whatever the view is showing.
///
/// The two routes disagreed. The long-form route read the dataset's own
/// `visible` flag and never saw the reader's override; the single-analysis
/// route read no visibility at all and wrote every retained trace. So hiding
/// a trace altered the file only when the viewer happened to be displaying
/// two analyses or more — and even then only if the flag had been written
/// into the dataset rather than into the session.
#[test]
fn a_hidden_trace_stays_out_of_the_export_for_one_analysis_and_for_many() {
    let mut single = hidden_trace_state(1);
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut single.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    assert_eq!(io.datasets.borrow().len(), 1);
    assert_eq!(io.datasets.borrow()[0].signal_names(), vec!["V(out)"]);

    let mut stacked = hidden_trace_state(2);
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut stacked.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    let written = io.text_files.borrow();
    let contents = &written.last().expect("long-form CSV is written").1;
    assert!(contents.contains(",V(out),display,"), "{contents}");
    assert!(!contents.contains(",V(mid),"), "{contents}");
}

fn stacked_export_state(preference: usize) -> ResultsTestHost {
    let mut run = SimulationRun::new(7);
    for id in 1..=2 {
        let mut analysis =
            AnalysisResult::new(id, AnalysisType::Transient, format!("Transient {id}"))
                .with_waveforms(vec![waveform("out", vec![0.0, 1e-8], vec![0.0, id as f64])]);
        // Native waveform bundles do not support event evidence. Other routes
        // must handle a waveform analysis that also retains an event schedule.
        if !matches!(preference, 3 | 4) {
            analysis.result_payload = Some(AnalysisResultPayload::TransientEvents {
                voltage_impulses: None,
                current_impulses: None,
                digital_traces: vec![crate::state::DigitalEventTraceEvidence {
                    node_name: format!("d{id}"),
                    points: vec![crate::state::DigitalEventPointEvidence {
                        time_s: 0.0,
                        value_code: 1,
                    }]
                    .into(),
                }],
                real_traces: Vec::new(),
                digital_buses: Vec::new(),
                hdl_sources: Vec::new(),
            });
        }
        run.add_analysis(analysis);
    }
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Waves);
    state
        .model
        .preferences
        .set_choice(
            crate::workbench::ChoicePreference::EngineeringExport,
            preference,
        )
        .unwrap();
    state
}

fn assert_stacked_binary_export_is_not_silently_truncated(preferences: &[usize]) {
    for &preference in preferences {
        let mut state = stacked_export_state(preference);
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        assert!(
            io.dialog_titles.borrow().is_empty(),
            "preference {preference}: a partial export opened a picker"
        );
        assert!(io.byte_files.borrow().is_empty());
        let message = refusal(&state);
        assert!(
            message.contains("holds one analysis") && message.contains("export every one"),
            "{message}"
        );
        let run = state.model.simulation.active_run().unwrap();
        state.results.results.session.maximized_strip = Some(
            crate::workbench::documents::result_document::AnalysisPresentationKey::new(
                run.dataset_id,
                &run.analyses[1],
            ),
        );
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        let files = io.byte_files.borrow();
        assert_eq!(files.len(), 1, "{}", last_log_message(&state));
        if preference == 5 {
            let dump = String::from_utf8(files[0].1.clone()).unwrap();
            assert!(dump.contains(" d2 $end"), "{dump}");
            assert!(!dump.contains(" d1 $end"), "{dump}");
        } else {
            let reopened =
                crate::workbench::workflows::result_import_workflow::parse_result_dataset(
                    files[0].0.to_str().unwrap(),
                    &files[0].1,
                )
                .unwrap();
            assert_eq!(reopened.waveforms.len(), 1);
            assert_eq!(
                reopened.waveforms[0].y.read_whole().unwrap().as_ref(),
                &[0.0, 2.0]
            );
        }
    }
}

/// One NumPy array (6) and a dump (5) hold one analysis: each refuses a
/// stacked export rather than omit the other analyses, and offers the one
/// displayed analysis instead.
#[test]
fn stacked_binary_export_is_never_silently_truncated() {
    assert_stacked_binary_export_is_not_silently_truncated(&[6, 5]);
}

#[test]
fn delimited_stacked_export_with_events_keeps_both_displayed_waveforms() {
    for preference in [0, 2] {
        let mut state = stacked_export_state(preference);
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice::default(),
        );
        let files = io.text_files.borrow();
        assert_eq!(files.len(), 1, "{}", last_log_message(&state));
        let contents = &files[0].1;
        assert!(contents.contains("Transient 1"), "{contents}");
        assert!(contents.contains("Transient 2"), "{contents}");
        let delimiter = if preference == 0 { ',' } else { '\t' };
        assert!(
            contents.contains(&format!("{delimiter}out{delimiter}display{delimiter}")),
            "{contents}"
        );
    }
}

/// Hiding every trace refuses the export and says so.
#[test]
fn an_export_with_every_trace_hidden_names_the_hidden_traces() {
    let mut state = hidden_trace_state(1);
    crate::workbench::documents::result_document::toggle_visibility(
        &mut state.results_parts(),
        0,
        0,
    );

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    assert!(io.dialog_titles.borrow().is_empty());
    assert!(io.datasets.borrow().is_empty());
    assert_eq!(refusal(&state), ALL_TRACES_HIDDEN_MESSAGE);
}

/// The operating-point export refuses, rather than handing back whatever the
/// payload router finds on the same analysis.
///
/// The OP sheet renders for any analysis retaining a DC solution, so a
/// transient carrying `dc_op` shows it. Its export returned `None` and the
/// chain below wrote that transient's *event history* under the menu item
/// the reader pressed on the operating-point sheet.
#[test]
fn an_operating_point_export_that_cannot_be_produced_states_why() {
    fn op_state(analysis: AnalysisResult) -> ResultsTestHost {
        let mut run = SimulationRun::new(7);
        run.add_analysis(analysis);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        state.model.simulation.view.active_run_idx = Some(0);
        state.model.simulation.view.active_analysis_idx = Some(0);
        activate_result_document(&mut state, crate::workbench::ResultViewer::Op);
        state
    }

    let mut failed = AnalysisResult::new(1, AnalysisType::DcOp, "Operating point");
    failed.dc_op = Some(dc_op_with_one_node());
    failed.success = false;
    failed.error_message = Some("gmin stepping did not converge".to_owned());
    let mut state = op_state(failed);
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    assert!(io.dialog_titles.borrow().is_empty());
    assert!(io.text_files.borrow().is_empty());
    let message = refusal(&state);
    assert!(
        message.contains("no analysis in 'Run 7") && message.contains("completed successfully"),
        "{message}"
    );
    assert!(
        message.contains("gmin stepping did not converge"),
        "{message}"
    );

    // A successful transient whose DC solution the OP sheet renders: the
    // sheet's export does not apply, and the event history must not stand in
    // for it.
    let mut transient = AnalysisResult::new(2, AnalysisType::Transient, "Transient")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.2])]);
    transient.dc_op = Some(dc_op_with_one_node());
    let mut state = op_state(transient);
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    assert!(io.dialog_titles.borrow().is_empty());
    assert!(io.text_files.borrow().is_empty());
    let message = refusal(&state);
    assert!(
        message.contains("operating point cannot be exported"),
        "{message}"
    );
}

/// A persisted export coordinate id is not a display label.
///
/// The first column of an exported table is an identifier a reader keys on,
/// and its `SignalType` is what restores the coordinate's unit. `.PXF`'s
/// Studio axis is titled "Offset Frequency" and its exported coordinate is
/// still `frequency`, typed as a frequency, because the exported quantity is
/// a frequency in hertz either way.
///
/// Deriving the id from the title is what moved it once: `6dc39920d`
/// retitled that axis -- a display-only change by intent -- and thereby
/// republished every `.PXF` coordinate as `offset_frequency` carrying
/// `SignalType::Unknown`, which has no unit at all.
#[test]
fn a_display_label_change_does_not_move_an_exported_coordinate_id() {
    let pxf =
        AnalysisResult::new(1, AnalysisType::Pxf, "PXF").with_waveforms(vec![complex_waveform(
            "|V(out)|",
            "V(out)",
            vec![1.0e3, 1.0e4],
            vec![1.0, 2.0],
            vec![0.8, 1.6],
            vec![0.6, 1.2],
        )]);
    let mut run = SimulationRun::new(7);
    run.add_analysis(pxf);

    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    activate_result_document(&mut state, crate::workbench::ResultViewer::Bode);

    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );

    let datasets = io.datasets.borrow();
    assert_eq!(datasets.len(), 1);
    let coordinate = datasets[0]
        .x_signal
        .as_ref()
        .expect("a CSV export publishes its coordinate");
    // The unit is pinned with the id because losing it is what the regression
    // actually cost a reader: `SignalType::Unknown` has no unit at all.
    assert_eq!(
        (
            coordinate.name.as_str(),
            coordinate.signal_type,
            coordinate.signal_type.default_unit(),
        ),
        ("frequency", rspice_formats::SignalType::Frequency, "Hz"),
        "a periodic transfer sweep exports a typed frequency coordinate, in hertz",
    );
    assert_ne!(
        AnalysisType::Pxf.axis_info().0,
        coordinate.name,
        "this fixture only means anything while the label and the id differ",
    );
}

/// One exact row per retained contributor, with the run's facts repeated.
///
/// The trailing columns are not redundancy: a contributor table taken out of
/// the studio and read without the spread it divides, or without the limits
/// that trimmed it, cannot be interpreted at all. Signs are kept, because a
/// negative share is a variable that reduces the variance.
#[test]
fn a_dc_mismatch_result_exports_one_exact_row_per_contributor() {
    use crate::state::{
        DcMismatchContributorEvidence, DcMismatchEvidence, DcMismatchScopeEvidence,
    };

    let evidence = DcMismatchEvidence {
        output: "V(OUT)".to_owned(),
        output_unit: "V".to_owned(),
        nominal_value: 0.5,
        sigma_multiplier: 3.0,
        sigma_total: 2.0e-3,
        sigma_mismatch: 2.0e-3,
        sigma_process: 0.0,
        include_mismatch: true,
        include_process: false,
        contributor_limit: 2,
        threshold: 0.0,
        normalized_contributions: true,
        applied_correlations_mismatch: 1,
        applied_correlations_process: 0,
        evaluated_contributors: 6,
        contributors: vec![
            DcMismatchContributorEvidence {
                instance: "R1".to_owned(),
                parameter: "R1V".to_owned(),
                scope: DcMismatchScopeEvidence::Mismatch,
                sigma_parameter: 10.0,
                sensitivity: 2.0e-4,
                contribution: 2.0e-3,
                share: 0.75,
            },
            DcMismatchContributorEvidence {
                instance: "R2".to_owned(),
                parameter: "R2V".to_owned(),
                scope: DcMismatchScopeEvidence::Mismatch,
                sigma_parameter: 10.0,
                sensitivity: -1.0e-4,
                contribution: -1.0e-3,
                share: -0.25,
            },
        ],
    };
    let analysis = AnalysisResult::new(1, AnalysisType::DcMismatch, "DCMATCH").with_result_payload(
        AnalysisResultPayload::DcMismatch {
            evidence: std::sync::Arc::new(evidence),
        },
    );
    let csv = prepare_typed_result_csv(&analysis).expect("a DC mismatch result exports a table");
    assert_eq!(csv.default_name, "dc-mismatch.csv");
    assert_eq!(csv.detail, "2 of 6 DC mismatch contributors");

    let rows: Vec<Vec<&str>> = csv
        .contents
        .lines()
        .map(|line| line.split(',').collect())
        .collect();
    assert_eq!(rows.len(), 3, "a header and one row per contributor");
    assert_eq!(rows[0][0], "rank");
    assert_eq!(rows[0][8], "cumulative_share");
    assert_eq!(rows[0][19], "applied_correlations_process");
    assert!(rows.iter().all(|row| row.len() == 20), "{rows:?}");

    assert_eq!(&rows[1][0..4], ["1", "R1", "R1V", "mismatch"]);
    assert_eq!(rows[1][7].parse::<f64>().unwrap(), 0.75);
    assert_eq!(rows[1][8].parse::<f64>().unwrap(), 0.75);
    assert_eq!(rows[1][16].parse::<f64>().unwrap(), 6.0e-3);
    assert_eq!(rows[1][17], "6");
    assert_eq!(rows[1][18], "1");

    // The sign survives, and the cumulative column is the signed running sum.
    assert_eq!(rows[2][7].parse::<f64>().unwrap(), -0.25);
    assert_eq!(rows[2][6].parse::<f64>().unwrap(), -1.0e-3);
    assert!((rows[2][8].parse::<f64>().unwrap() - 0.5).abs() < 1.0e-12);

    // A differential probe carries a comma, which CSV has to quote or the
    // row it sits in stops being one row. Asserted on the text rather than
    // on split fields, because splitting is exactly what the quoting exists
    // to survive.
    let AnalysisResultPayload::DcMismatch { evidence } = analysis
        .result_payload
        .as_ref()
        .expect("the fixture carries its payload")
    else {
        unreachable!("the fixture is a DC mismatch payload");
    };
    let mut differential = (**evidence).clone();
    differential.output = "V(OUT,IN)".to_owned();
    let analysis = AnalysisResult::new(2, AnalysisType::DcMismatch, "DCMATCH").with_result_payload(
        AnalysisResultPayload::DcMismatch {
            evidence: std::sync::Arc::new(differential),
        },
    );
    let csv = prepare_typed_result_csv(&analysis).expect("a differential probe exports too");
    assert!(csv.contents.contains("\"V(OUT,IN)\""), "{}", csv.contents);
}

/// An AC mismatch study exports a row for every contributor at every
/// frequency, each with that frequency's response and spreads beside it, at
/// full precision; a spread the analysis did not state is an empty field.
#[test]
fn an_ac_mismatch_result_exports_every_contributor_at_every_frequency() {
    let mut evidence = rspice_results_ui::sensitivity::ac_mismatch::evidence_fixture();
    evidence.sigma_magnitude[2] = None;
    evidence.sigma_phase_degrees[2] = None;
    evidence.contributors[1].contribution_imaginary[1] = -3.0e-3;
    let analysis = AnalysisResult::new(1, AnalysisType::AcMismatch, "ACMATCH").with_result_payload(
        AnalysisResultPayload::AcMismatch {
            evidence: std::sync::Arc::new(evidence),
        },
    );
    let export =
        prepare_typed_result_csv(&analysis).expect("an AC mismatch result exports a table");
    assert_eq!(export.default_name, "ac-mismatch.csv");
    assert_eq!(
        export.detail,
        "2 of 2 AC mismatch contributors at 3 frequencies"
    );

    let mut reader = csv::Reader::from_reader(export.contents.as_bytes());
    let headers = reader.headers().unwrap().clone();
    let rows = reader.records().collect::<Result<Vec<_>, _>>().unwrap();
    let field = |name| headers.iter().position(|head| head == name).unwrap();
    let number = |row: &csv::StringRecord, name| row[field(name)].parse::<f64>().unwrap();
    assert_eq!(rows.len(), 3 * 2, "a row per contributor per frequency");

    // R1 leads at the first frequency and R2 at the second, where R2's
    // displacement is complex: each frequency is ranked by its own shares.
    assert_eq!(&rows[0][field("instance")], "R1");
    let row = &rows[2];
    assert_eq!(number(row, "frequency_hz"), 1.0e4);
    assert_eq!(&row[field("rank")], "1");
    assert_eq!(&row[field("instance")], "R2");
    assert_eq!(number(row, "contribution_real"), 4.0e-3);
    assert_eq!(number(row, "contribution_imaginary"), -3.0e-3);
    assert!((number(row, "contribution_magnitude") - 5.0e-3).abs() < 1.0e-18);
    assert_eq!(number(row, "share"), 0.64);
    assert!((number(row, "cumulative_share") - 0.64).abs() < 1.0e-12);
    assert!((number(&rows[3], "cumulative_share") - 1.0).abs() < 1.0e-12);
    assert_eq!(number(row, "sigma_deviation"), 5.0e-3);
    assert!((number(row, "quoted_sigma") - 15.0e-3).abs() < 1.0e-15);

    // At the third frequency the magnitude and phase spreads are unstated.
    let row = &rows[4];
    assert_eq!(number(row, "frequency_hz"), 1.0e5);
    assert_eq!(&row[field("sigma_magnitude")], "");
    assert_eq!(&row[field("sigma_phase_degrees")], "");
    assert_eq!(number(row, "sigma_deviation"), 4.0e-3);
}
