//! A calculated curve on the plot is a column of every file that holds signals.

use super::*;
use crate::workbench::ChoicePreference;
use rspice_results::result_presentation::{
    AnalysisPresentationKey, ExprTrace, SourceWaveformPresentationKey,
};

/// The container formats that hold several signals: npz, HDF5, MATLAB and both rawfiles.
const CONTAINERS: [usize; 5] = [7, 8, 9, 10, 11];
const TSV: usize = 2;
const PWL: usize = 12;

/// `V(in)` at 2 V and `V(out)` falling from 1 V to 0.5 V: their ratio is 0.5, then 0.25.
fn divider() -> ResultsTestHost {
    state_with_typed_result(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            waveform("V(in)", vec![0.0, 1.0e-6], vec![2.0, 2.0]),
            waveform("V(out)", vec![0.0, 1.0e-6], vec![1.0, 0.5]),
        ]),
    )
}

fn plot(state: &mut ResultsTestHost, analysis: usize, expressions: &[(&str, bool)]) {
    let run = state.model.simulation.active_run().unwrap();
    let key = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[analysis]);
    let expressions = expressions
        .iter()
        .map(|(text, visible)| ExprTrace {
            text: (*text).to_owned(),
            complex_policy: crate::state::ComplexExpressionPolicy::Rectangular,
            visible: *visible,
        })
        .collect();
    let session = &mut state.results.results.session;
    session.analysis_exprs.insert(key, expressions);
}

fn hide(state: &mut ResultsTestHost, analysis: usize, signal: &str) {
    let run = state.model.simulation.active_run().unwrap();
    let key = SourceWaveformPresentationKey::new(
        AnalysisPresentationKey::new(run.dataset_id, &run.analyses[analysis]),
        signal,
    );
    let session = &mut state.results.results.session;
    session.waveform_visibility.insert(key, false);
}

fn export(state: &mut ResultsTestHost, format: usize) -> MockExportWorkflowIo {
    state
        .model
        .preferences
        .set_choice(ChoicePreference::EngineeringExport, format)
        .expect("a stored format");
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice::default(),
    );
    io
}

/// The rows of a TSV table by column name, without the line of its layout at the end.
fn columns(tsv: &str) -> std::collections::BTreeMap<String, Vec<f64>> {
    let mut lines = tsv.lines().filter(|line| !line.starts_with('#'));
    let names = lines
        .next()
        .expect("a header")
        .split('\t')
        .map(str::to_owned);
    let rows = lines
        .map(|line| {
            line.split('\t')
                .map(|cell| cell.parse::<f64>().expect("a number"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    names
        .enumerate()
        .map(|(at, name)| (name, rows.iter().map(|row| row[at]).collect()))
        .collect()
}

/// The ratio on the plot, and an average that is one level the whole way, are columns of the
/// copied table, of the file and of every container; a curve taken off the plot is in none.
#[test]
fn a_calculated_curve_on_the_plot_is_in_every_export() {
    const RATIO: &str = "V(out)/V(in)";
    let mut state = divider();
    plot(
        &mut state,
        0,
        &[(RATIO, true), ("avg(V(out))", true), ("V(in)*3", false)],
    );
    hide(&mut state, 0, "V(in)");

    let copied = active_sheet_values(state.results_reads()).expect("the sheet copies");
    let written = export(&mut state, TSV).text_files.take().remove(0).1;
    for table in [copied, written] {
        let columns = columns(&table);
        assert_eq!(columns.len(), 4, "{table}");
        assert_eq!(columns["V(out)"], [1.0, 0.5]);
        assert_eq!(columns[RATIO], [0.5, 0.25]);
        assert_eq!(columns["avg(V(out))"], [0.75, 0.75]);
    }

    for format in CONTAINERS {
        let io = export(&mut state, format);
        let files = io.byte_files.borrow();
        assert_eq!(files.len(), 1, "{format}: {}", last_log_message(&state));
        let reopened = crate::workbench::workflows::result_import_workflow::parse_result_dataset(
            files[0].0.to_str().unwrap(),
            &files[0].1,
        )
        .unwrap_or_else(|error| panic!("{format}: {error}"));
        let curves = reopened
            .waveforms
            .iter()
            .map(|waveform| waveform.y.read_whole().unwrap().to_vec())
            .collect::<Vec<_>>();
        assert_eq!(
            curves,
            [vec![1.0, 0.5], vec![0.5, 0.25], vec![0.75, 0.75]],
            "{format}"
        );
    }
}

/// A plot of nothing but a calculated curve exports it, and one that has no samples to write
/// stops the export under its own name.
#[test]
fn a_plot_of_calculated_curves_alone_exports_them_or_names_the_one_it_cannot() {
    let mut state = divider();
    hide(&mut state, 0, "V(in)");
    hide(&mut state, 0, "V(out)");
    plot(&mut state, 0, &[("V(out)*2", true)]);
    let written = export(&mut state, TSV).text_files.take().remove(0).1;
    assert_eq!(columns(&written)["V(out)*2"], [2.0, 1.0]);

    plot(&mut state, 0, &[("V(gone)*2", true)]);
    for format in [TSV, CONTAINERS[0]] {
        let io = export(&mut state, format);
        assert!(io.text_files.borrow().is_empty() && io.byte_files.borrow().is_empty());
    }
    assert!(
        last_log_message(&state).contains("V(gone)*2"),
        "{}",
        last_log_message(&state)
    );
}

/// A PWL source is written from the calculated curve the form names.
#[test]
fn a_calculated_voltage_is_a_pwl_source() {
    let mut state = divider();
    plot(&mut state, 0, &[("V(out)*2", true), ("V(out)/V(in)", true)]);
    let run = state.model.simulation.active_run().unwrap();
    let offered =
        super::super::pwl::pwl_expressions(state.results_reads(), run.dataset_id, &run.analyses[0])
            .map(|(expression, _)| expression.text.clone())
            .collect::<Vec<_>>();
    assert_eq!(offered, ["V(out)*2"], "a ratio is no source");
    state
        .model
        .preferences
        .set_choice(ChoicePreference::EngineeringExport, PWL)
        .unwrap();
    let io = MockExportWorkflowIo::default();
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &io,
        &DatasetExportChoice {
            trace: Some("V(out)*2".to_owned()),
            ..DatasetExportChoice::default()
        },
    );
    let source = String::from_utf8(io.byte_files.take().remove(0).1).unwrap();
    assert!(source.contains("+ 0e0 2e0\n+ 1e-6 1e0\n"), "{source}");
    assert!(source.contains("V1 p n PWL("), "{source}");
}

/// Of two analyses on view, the one with nothing plotted is left out and named, and the other
/// is written.
#[test]
fn an_analysis_with_nothing_plotted_is_left_out_by_name() {
    for format in [TSV, CONTAINERS[1]] {
        let mut state = stacked_export_state(format);
        hide(&mut state, 0, "out");
        let io = export(&mut state, format);
        assert_eq!(
            io.text_files.borrow().len() + io.byte_files.borrow().len(),
            1,
            "{format}: {}",
            last_log_message(&state)
        );
        assert!(
            last_log_message(&state)
                .contains("'Transient 1' is not in it, since nothing of it is plotted"),
            "{}",
            last_log_message(&state)
        );
        if format == TSV {
            let table = &io.text_files.borrow()[0].1;
            assert!(!table.contains("Transient 1"), "{table}");
            assert!(table.contains("Transient 2"), "{table}");
        }
    }
}
