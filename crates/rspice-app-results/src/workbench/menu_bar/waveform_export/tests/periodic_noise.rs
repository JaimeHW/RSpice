//! Export periodic spectra without discarding their reference channels.
use super::*;

#[test]
fn periodic_port_noise_export_preserves_spectra_and_reference_context() {
    let mut analysis = AnalysisResult::new(1, AnalysisType::Psp, "periodic noise")
        .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
            reference_impedances_ohm: vec![50.0, 50.0],
            noise_reference_temperature_kelvin: None,
        })
        .with_measurements(vec![
            rspice_core::MeasureResult::success(
                "periodic_noise_reference_temperature_kelvin",
                325.0,
            ),
            rspice_core::MeasureResult::success("periodic_noise_input_sideband", -1.0),
        ]);
    for name in ["S11", "S12", "S21", "S22"] {
        analysis.waveforms.push(
            RetainedTrace::new(format!("|{name}|"), vec![1e4], vec![0.5], "#fff")
                .with_complex_components(name, vec![0.5], vec![0.0]),
        );
    }
    analysis.waveforms.push(
        RetainedTrace::new("|Cw1_2[k=+1,m=-1]|", vec![1e4], vec![5e-20], "#fff")
            .with_complex_components("Cw1_2[k=+1,m=-1]", vec![-3e-20], vec![4e-20])
            .with_unit("W/Hz"),
    );
    analysis
        .waveforms
        .push(RetainedTrace::new("PN_F", vec![1e4], vec![2.0], "#fff").with_unit("1"));
    let waves = analysis.waveforms.iter().collect::<Vec<_>>();
    let dataset = prepare_single_analysis_dataset(&analysis, &waves, false).unwrap();
    let real = dataset
        .signals
        .iter()
        .find(|s| s.name.starts_with("Re(Cw"))
        .unwrap();
    assert_eq!(real.unit, "W/Hz");
    assert_eq!(real.data, [-3e-20]);
    let csv = crate::io::WaveformWriter::new(crate::io::WaveformFormat::Csv)
        .write_text(&dataset)
        .unwrap();
    assert!(csv.contains("Re(Cw1_2[k=+1,m=-1])"), "{csv}");
    assert!(csv.contains("periodic_noise_reference_temperature_kelvin"));
    assert!(csv.contains("325"));
    let dataset = prepare_single_analysis_dataset(&analysis, &waves, true).unwrap();
    let error = crate::io::WaveformWriter::new(crate::io::WaveformFormat::Touchstone)
        .write_text(&dataset)
        .unwrap_err();
    // The refusal names the export that keeps the noise: CSV, which wrote it above.
    assert!(
        error.to_string().contains(
            "Touchstone holds noise only as a two-port's Fmin, Rn and Sopt, so it cannot hold \
             this periodic result's noise; select CSV export to keep it."
        ),
        "{error}"
    );
}

/// A Touchstone export the exported signals refuse, here a periodic result's port noise, says
/// so before the reader is asked where to write, in the refusal's own words. With the noise
/// off the plot, an export of every signal still writes it and is refused, and an export of the
/// plot, deciding from the signals it writes, writes the network.
#[test]
fn a_touchstone_export_its_signals_refuse_never_asks_where_to_write() {
    let export = |signals: ExportedSignals| {
        let mut analysis = AnalysisResult::new(1, AnalysisType::Psp, "periodic noise")
            .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
                reference_impedances_ohm: vec![50.0, 50.0],
                noise_reference_temperature_kelvin: None,
            })
            .with_measurements(vec![rspice_core::MeasureResult::success(
                "periodic_noise_reference_temperature_kelvin",
                290.0,
            )]);
        for name in ["S11", "S12", "S21", "S22"] {
            analysis.waveforms.push(
                RetainedTrace::new(format!("|{name}|"), vec![1e4, 2e4], vec![0.5; 2], "#fff")
                    .with_complex_components(name, vec![0.5; 2], vec![0.0; 2]),
            );
        }
        let mut noise =
            RetainedTrace::new("|Cw1_2[k=+1,m=-1]|", vec![1e4, 2e4], vec![5e-20; 2], "#fff")
                .with_complex_components("Cw1_2[k=+1,m=-1]", vec![-3e-20; 2], vec![4e-20; 2])
                .with_unit("W/Hz");
        noise.visible = false;
        analysis.waveforms.push(noise);
        let mut run = SimulationRun::new(7);
        run.add_analysis(analysis);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        state.model.simulation.view.active_run_idx = Some(0);
        state.model.simulation.view.active_analysis_idx = Some(0);
        activate_result_document(&mut state, crate::workbench::ResultViewer::SParameters);
        state
            .model
            .preferences
            .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 1)
            .unwrap();
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(
            &mut state.results_parts(),
            &io,
            &DatasetExportChoice {
                signals,
                ..DatasetExportChoice::default()
            },
        );
        (state, io)
    };
    let (state, io) = export(ExportedSignals::All);
    assert!(
        io.dialog_titles.borrow().is_empty(),
        "{:?}",
        io.dialog_titles.borrow()
    );
    assert!(io.text_files.borrow().is_empty());
    assert_eq!(
        last_log_message(&state),
        "Touchstone export failed: Touchstone holds noise only as a two-port's Fmin, Rn and \
         Sopt, so it cannot hold this periodic result's noise; select CSV export to keep it."
    );
    let (_, io) = export(ExportedSignals::Plotted);
    assert_eq!(io.dialog_titles.borrow().as_slice(), &["Export Touchstone"]);
    assert_eq!(io.text_files.borrow().len(), 1);
}
