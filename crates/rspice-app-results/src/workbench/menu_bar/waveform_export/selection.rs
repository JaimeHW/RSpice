//! Export of the quantities ticked in the Data browser: signals as a CSV
//! table written on a job as their samples are read, or, when the reader
//! names a text file, each quantity's exact values one after the other. A
//! record that is no signal has text only.

use std::path::Path;

use super::job::ResultExportJob;
use super::members::{ExportFile, Member, Members, OwnedMembers, choose_destination, write_export};
use super::{EXPORT_BUSY_REFUSAL, note_result_export_success, signals_and_points, stacked};
use crate::product::DatasetId;
use crate::workbench::documents::result_document::{
    ResultsParts, ResultsReads, exact_result_browser_selection_bundle,
    result_browser_selection_stable_path,
};
use crate::workbench::workflows::export_workflow::{ExportWorkflowIo, ObservedExportDestination};
use rspice_formats::result_csv::{StackDelimiter, check_analysis_stack, write_analysis_stack};
use rspice_formats::waveform_io::result::{check_delimited_waveforms, write_delimited_waveforms};
use rspice_results_ui::selection::ResultBrowserSelectionKey;

const TEXT: &str = "txt";
const CSV: &str = "csv";

/// Export the exact dataset-bound Data Browser selection, never whatever
/// payload the currently visible sheet happens to choose as its default.
pub fn action_export_result_selection_with_io(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    keys: &[ResultBrowserSelectionKey],
) {
    if keys.is_empty() {
        state.prompt_warning("Select quantities in the Data browser to export.");
        return;
    }
    let table = match SignalTable::of(state.results_reads(), keys) {
        Ok(table) => table,
        Err(message) => {
            state.prompt_warning(message);
            return;
        }
    };
    if table.is_some() && state.dataset_export_job.is_some() {
        state.prompt_warning(EXPORT_BUSY_REFUSAL);
        return;
    }
    let extensions: &[&str] = if table.is_some() {
        &[CSV, TEXT]
    } else {
        &[TEXT]
    };
    let file = ExportFile {
        label: if table.is_some() {
            "CSV"
        } else {
            "Result text"
        },
        title: "Export Result Values",
        default_name: format!("rspice-{}.{}", file_slug(state, keys), extensions[0]),
        filter_name: if table.is_some() {
            "CSV or text"
        } else {
            "Text"
        },
        extension: extensions[0],
        mime_type: "text/csv;charset=utf-8",
        text: true,
    };
    let Some(destination) = choose_destination(state, io, &file, extensions, |path| {
        if !extensions
            .iter()
            .any(|extension| has_extension(path, extension))
        {
            crate::io::file_exchange::ensure_file_extension(path, extensions[0]);
        }
    }) else {
        return;
    };
    match table.filter(|_| !has_extension(destination.path(), TEXT)) {
        Some(table) => {
            *state.dataset_export_job = table.write(state, io, &file, destination);
        }
        None => write_text(state, io, &destination, keys),
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

/// What the file is called before the reader names it: the one quantity, or
/// that it holds several.
fn file_slug(state: &ResultsParts<'_>, keys: &[ResultBrowserSelectionKey]) -> String {
    let [key] = keys else {
        return "selected-result-evidence".to_owned();
    };
    let runs = &state.model.simulation.retained.runs;
    result_browser_selection_stable_path(key, runs)
        .ok()
        .and_then(|path| path.rsplit('/').next().map(str::to_owned))
        .unwrap_or_else(|| "result-evidence".to_owned())
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// Write each of `keys` as its exact values in text.
fn write_text(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    destination: &ObservedExportDestination,
    keys: &[ResultBrowserSelectionKey],
) {
    let written =
        exact_result_browser_selection_bundle(keys, &state.model.simulation.retained.runs)
            .and_then(|contents| io.write_text_file_observed(destination, &contents));
    match written {
        Ok(()) if keys.len() == 1 => {
            note_result_export_success(state, "Exported 1 result quantity.".to_owned());
        }
        Ok(()) => {
            let count = keys.len();
            note_result_export_success(state, format!("Exported {count} result quantities."));
        }
        Err(error) => state.report_failure("Result text export failed", error),
    }
}

/// The ticked signals as a table: those of one analysis beside its axis, a
/// column each; those of several analyses or runs a row for each sample,
/// which names the run and the analysis it is of.
struct SignalTable {
    members: OwnedMembers,
    datasets: Vec<DatasetId>,
    side_by_side: bool,
}

impl SignalTable {
    /// The table of `keys`, or `None` when one of them is no signal.
    fn of(
        reads: ResultsReads<'_>,
        keys: &[ResultBrowserSelectionKey],
    ) -> Result<Option<Self>, String> {
        let runs = &reads.model.simulation.retained.runs;
        let mut members: Vec<(DatasetId, Member<'_>)> = Vec::new();
        for key in keys {
            let ResultBrowserSelectionKey::Waveform(key) = key else {
                return Ok(None);
            };
            let Some((run, analysis, _, waveform)) = key.resolve(runs) else {
                return Err("A signal that was ticked is no longer in its run.".to_owned());
            };
            let (dataset, analysis) = (runs[run].dataset_id, &runs[run].analyses[analysis]);
            let held = members
                .iter_mut()
                .rev()
                .find(|(of, member)| *of == dataset && std::ptr::eq(member.analysis, analysis));
            match held {
                Some((_, member)) => member.signals.push(waveform),
                None => members.push((dataset, Member::chosen(analysis, vec![waveform]))),
            }
        }
        let (datasets, members): (Vec<_>, Vec<_>) = members.into_iter().unzip();
        let side_by_side = matches!(&members[..], [member]
            if check_delimited_waveforms(member.analysis, &member.waveforms()).is_ok());
        let members = Members::from(members);
        if !side_by_side {
            let exported = super::members::export_members(&members);
            check_analysis_stack(&stacked(&exported, |index| datasets[index]))
                .map_err(|error| error.to_string())?;
        }
        Ok(Some(Self {
            members: OwnedMembers::of(&members),
            datasets,
            side_by_side,
        }))
    }

    fn write(
        self,
        state: &mut ResultsParts<'_>,
        io: &(impl ExportWorkflowIo + ?Sized),
        file: &ExportFile,
        destination: ObservedExportDestination,
    ) -> Option<ResultExportJob> {
        let samples = self.members.samples();
        write_export(state, io, file, destination, samples, move |out, stop| {
            let evaluated = self.members.evaluate(stop)?;
            let members = evaluated.members();
            if self.side_by_side {
                let (analysis, waveforms) = (members[0].analysis, &members[0].waveforms);
                return write_delimited_waveforms(analysis, waveforms, ',', out)
                    .map(|table| signals_and_points(table.signals, table.points))
                    .map_err(|error| error.to_string());
            }
            let rows = stacked(&members, |index| self.datasets[index]);
            write_analysis_stack(&rows, StackDelimiter::Comma, out)
                .map(|facts| format!("{} signals, {} samples", facts.traces, facts.rows))
                .map_err(|error| error.to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, SimulationRun};
    use crate::workbench::documents::result_document::test_fixtures::{
        MockExportWorkflowIo, waveform,
    };
    use crate::workbench::documents::result_document::{AnalysisPresentationKey, ResultsTestHost};
    use rspice_results::result_presentation::SourceWaveformPresentationKey;

    fn run(id: u64) -> SimulationRun {
        let trace = |name: &str, y: Vec<f64>| waveform(name, vec![0.0, 1.0e-3], y);
        let mut run = SimulationRun::new(id);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                trace("V(in)", vec![0.0, 1.0]),
                trace("V(mid)", vec![0.0, 0.7]),
                trace("V(out)", vec![0.0, 0.5]),
            ]),
        );
        run
    }

    /// The signals ticked are written as CSV, those of one analysis beside
    /// its time, those of two runs each named by its run; a file named .txt
    /// takes their exact values as text.
    #[test]
    fn ticked_signals_are_exported_as_csv_or_as_text() {
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run(1), run(2)].into();
        assert!(host.model.simulation.select_run(0));
        let key = |run: usize, name: &str| {
            let run = &host.model.simulation.retained.runs[run];
            let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
            ResultBrowserSelectionKey::Waveform(SourceWaveformPresentationKey::new(analysis, name))
        };
        let one = [key(0, "V(out)"), key(0, "V(in)")];
        let two = [key(0, "V(out)"), key(1, "V(out)")];
        let named = two.clone().map(|key| match key {
            ResultBrowserSelectionKey::Waveform(key) => key.analysis().dataset_id().to_string(),
            ResultBrowserSelectionKey::Artifact(_) => unreachable!("both are signals"),
        });

        let io = MockExportWorkflowIo::default();
        action_export_result_selection_with_io(&mut host.results_parts(), &io, &one);
        action_export_result_selection_with_io(&mut host.results_parts(), &io, &two);
        let typed = MockExportWorkflowIo {
            typed_name: Some("values.txt".into()),
            ..MockExportWorkflowIo::default()
        };
        action_export_result_selection_with_io(&mut host.results_parts(), &typed, &one);

        let files = io.text_files.borrow();
        assert_eq!(files[0].0, Path::new("rspice-selected-result-evidence.csv"));
        let header = files[0].1.lines().find(|line| line.contains("V(out)"));
        let header = header.expect("a header");
        assert!(
            header.contains("V(in)") && !header.contains("V(mid)"),
            "{header}"
        );
        for dataset in &named {
            assert!(files[1].1.contains(dataset.as_str()), "{}", files[1].1);
        }
        let texts = typed.text_files.borrow();
        assert_eq!(texts[0].0, Path::new("values.txt"));
        assert!(
            host.prompt_text()
                .is_some_and(|said| said.contains("2 result"))
        );
    }
}
