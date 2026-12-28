//! Every format writes what the shown sheet shows, or says why it cannot.

use super::*;
use crate::workbench::ResultViewer;
use crate::workbench::documents::result_document::view_context::resolve_displayed_result_view;

/// The export formats of signals, by their index in the form.
const SIGNAL_FORMATS: [usize; 7] = [6, 7, 8, 9, 10, 11, 12];
const TSV: usize = 2;
/// Those of them that write a rawfile.
const RAW: [usize; 2] = [10, 11];

/// A transient of one voltage and one event node: a run with a digital block in it.
fn mixed_signal_run() -> AnalysisResult {
    AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
        .with_waveforms(vec![waveform("V(out)", vec![0.0, 1.0e-6], vec![0.0, 1.5])])
        .with_result_payload(AnalysisResultPayload::TransientEvents {
            voltage_impulses: None,
            current_impulses: None,
            digital_traces: vec![crate::state::DigitalEventTraceEvidence {
                node_name: "clk".to_owned(),
                points: vec![crate::state::DigitalEventPointEvidence {
                    time_s: 2.5e-7,
                    value_code: 1,
                }]
                .into(),
            }],
            real_traces: Vec::new(),
            digital_buses: Vec::new(),
            hdl_sources: Vec::new(),
        })
}

fn exported(state: &mut ResultsTestHost, format: usize) -> (Vec<(PathBuf, String)>, usize) {
    state
        .model
        .preferences
        .set_choice(
            crate::workbench::ChoicePreference::EngineeringExport,
            format,
        )
        .expect("a stored format");
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    let binary = io.byte_files.borrow().len();
    (io.text_files.take(), binary)
}

/// The sheets that draw or list the voltage export and copy the voltage, and the form asks
/// which signals; the Events sheet exports and copies the event list.
#[test]
fn a_mixed_signal_run_exports_what_its_sheet_shows() {
    let event = format!("clk\tdigital\t{:.17e}\t1\t", 2.5e-7);
    let mut state = state_with_typed_result(mixed_signal_run());
    for viewer in [ResultViewer::Waves, ResultViewer::Table] {
        state.results.results.session.viewer = viewer;
        let view = resolve_displayed_result_view(state.results_reads()).unwrap();
        assert_eq!(
            shown_table(state.results_reads(), &view),
            Ok(None),
            "{viewer:?}"
        );
        let (files, _) = exported(&mut state, TSV);
        assert_eq!(files[0].0, PathBuf::from("waveforms.tsv"));
        assert!(files[0].1.contains("V(out)"), "{}", files[0].1);
        assert!(!files[0].1.contains("clk"), "{}", files[0].1);
        let copied = active_sheet_values(state.results_reads()).expect("the sheet copies");
        assert!(copied.contains("V(out)"), "{copied}");
    }

    state.results.results.session.viewer = ResultViewer::Events;
    let (files, _) = exported(&mut state, TSV);
    assert_eq!(files[0].0, PathBuf::from("event-history.tsv"));
    assert_eq!(
        files[0].1.lines().collect::<Vec<_>>(),
        ["node\tdomain\ttime_s\tvalue_code\tvalue", event.as_str()]
    );
    let copied = active_sheet_values(state.results_reads()).expect("the sheet copies");
    assert_eq!(copied, files[0].1);
}

/// A format of signals opens no file from a sheet that shows something else, in the form and on
/// the export alike, and writes the signals where the sheet draws them.
#[test]
fn a_format_of_signals_says_what_it_cannot_write_of_the_sheet() {
    let mut state = state_with_typed_result(mixed_signal_run());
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
            rspice_results_ui::fft::data::SpectrumNormalization::Peak,
        ));
    bind_active_fft_authority(&mut state);
    for (viewer, shown) in [
        (
            ResultViewer::Fft,
            Some("this sheet shows the spectrum of one of them"),
        ),
        (ResultViewer::Events, Some("this sheet shows its events")),
        (ResultViewer::Waves, None),
    ] {
        state.results.results.session.viewer = viewer;
        for format in SIGNAL_FORMATS {
            let refused = dataset_export_refusal(
                state.results_reads(),
                format,
                &DatasetExportChoice::default(),
            );
            let (text, binary) = exported(&mut state, format);
            // A rawfile holds the event nodes too.
            let shown = shown.filter(|_| viewer != ResultViewer::Events || !RAW.contains(&format));
            match shown {
                Some(shown) => {
                    let refusal = refused.expect_err("the form holds Export back");
                    assert!(refusal.contains(shown), "{viewer:?} {format}: {refusal}");
                    assert_eq!((text.len(), binary), (0, 0), "{viewer:?} {format}");
                    assert_eq!(super::refusal(&state), refusal);
                }
                None => {
                    assert_eq!(refused, Ok(()), "{viewer:?} {format}");
                    assert_eq!(text.len() + binary, 1, "{viewer:?} {format}");
                }
            }
        }
    }
}

/// The noise report lists the spectra on the plot, and not one the reader took off it.
#[test]
fn a_noise_report_lists_the_spectra_on_the_plot() {
    let density = |name: &str, visible: bool| {
        let mut signal = RetainedTrace::new(name, vec![1.0e3, 1.0e4], vec![1.0e-18; 2], "#fff")
            .with_unit("V²/Hz");
        signal.visible = visible;
        signal
    };
    let mut state = state_with_typed_result(
        AnalysisResult::new(1, AnalysisType::Noise, "NOISE")
            .with_waveforms(vec![density("onoise", false), density("inoise", true)]),
    );
    state.results.results.session.viewer = ResultViewer::NoiseContrib;
    let run = state.model.simulation.active_run().unwrap();
    let analysis = rspice_results::result_presentation::AnalysisPresentationKey::new(
        run.dataset_id,
        &run.analyses[0],
    );
    for (name, plotted) in [("onoise", true), ("inoise", false)] {
        let key =
            rspice_results::result_presentation::SourceWaveformPresentationKey::new(analysis, name);
        state
            .results
            .results
            .session
            .waveform_visibility
            .insert(key, plotted);
    }
    let report = sheet_csv(&state);
    assert_eq!(report.matches(",onoise,").count(), 2, "{report}");
    assert!(!report.contains("inoise"), "{report}");
}
