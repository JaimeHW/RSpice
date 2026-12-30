//! What the app says about the results stores its transients write: a run its volume or its
//! plan's storage budget stopped, and a stored column a waveform could not read.

use rspice_app_state::workbench::app_state::diagnostic_store::run_notices::storage_stop_message;

use super::*;
use crate::state::{AnalysisResult, ResultsStorageBudget, ResultsStorageStop, SimulationRun};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::waveform::{ColumnReadFailure, WaveformValues};

impl SimulationController {
    /// The stop the results store of `analysis`, a transient, names, as the run keeps it.
    pub(super) fn results_storage_stop(
        &self,
        result: &crate::simulation::SimulationResult,
        analysis: &str,
    ) -> Option<ResultsStorageStop> {
        let receipt = result.transient_store()?;
        let stop = receipt.stopped.as_ref()?;
        Some(ResultsStorageStop {
            analysis: analysis.to_owned(),
            at: stop.at,
            rows: receipt.rows,
            bytes: receipt.bytes,
            free: stop.free,
            folder: receipt
                .path
                .parent()
                .unwrap_or(&receipt.path)
                .display()
                .to_string(),
            refused: None,
            budget: stop.budget.map(|reached| ResultsStorageBudget {
                budget: reached.budget,
                written: reached.written,
                point: self.current_run_set_point(),
            }),
        })
    }

    /// The Run Set point the current task solves, as a results table names it: its corner,
    /// supply and temperature, then each value the Run Set swept.
    fn current_run_set_point(&self) -> Option<String> {
        let point = self.current_provenance.as_ref()?.pvt_point()?;
        let mut label = point.label();
        for swept in point.swept_values() {
            label.push_str(&format!(" \u{b7} {} = {}", swept.name, swept.value));
        }
        Some(label)
    }

    /// Say that the volume holding the run's results store filled, or its results reached its
    /// plan's storage budget, and stopped `stop.analysis`: one line in the run's log, one finding
    /// in its batch, and the run marked so the status bar says how it ended. The rows it kept
    /// stand as its result.
    pub(super) fn report_results_storage_stop(
        &self,
        state: &mut impl RunHost,
        stop: &ResultsStorageStop,
        run_sequence: u64,
    ) {
        self.run_line(
            state.model_mut(),
            LogSeverity::Error,
            format!("{}: {}", stop.analysis, storage_stop_message(stop)),
        );
        let facts = state.slot_facts();
        let model = state.model_mut();
        model.publish_results_storage_stop(stop, run_sequence, facts);
        if let Some(run) = model.simulation.retained.run_by_sequence_mut(run_sequence) {
            run.stop_on_results_storage(stop.clone());
        }
    }

    /// Say the stored samples that could not be read since the last frame: in the log and
    /// findings of each kept run they are samples of, and in a notice. A run that can read none
    /// of its samples gets no notice here: opening its project, or the check of its results
    /// store, said so in one that tells what to do.
    pub(super) fn report_unreadable_columns(&self, state: &mut impl RunHost) {
        let failures = rspice_results::waveform::take_column_read_failures();
        Self::report_column_failures(state, &failures);
    }

    fn report_column_failures(state: &mut impl RunHost, failures: &[ColumnReadFailure]) {
        if failures.is_empty() {
            return;
        }
        let facts = state.slot_facts();
        let model = state.model_mut();
        // The samples of kept runs that could not be read, by run, and whether Problems says why.
        let mut unread: Vec<(String, Vec<String>)> = Vec::new();
        let mut of_no_run = false;
        let mut listed = true;
        for failure in failures {
            let owners = owners_of(&model.simulation.retained.runs, failure);
            if owners.is_empty() {
                of_no_run = true;
                listed = false;
                model.record(
                    LogSeverity::Error,
                    crate::diagnostics::LogSource::Run,
                    format!("Results: {failure}"),
                );
            }
            for owner in owners {
                let samples = owner.samples();
                write_run_line(
                    model,
                    Some(owner.run_sequence),
                    LogSeverity::Error,
                    format!(
                        "{}: the stored samples of {samples} could not be read: {}",
                        owner.analysis, failure.cause
                    ),
                );
                let in_problems = model.publish_unreadable_samples(
                    &owner.analysis,
                    owner.signal.as_deref(),
                    failure,
                    owner.run_sequence,
                    facts,
                );
                let run = model
                    .simulation
                    .retained
                    .run_by_sequence(owner.run_sequence);
                if run.is_some_and(|run| run.unread_results().as_ref() == Some(&failure.cause)) {
                    continue;
                }
                listed &= in_problems;
                let run = match unread.iter_mut().find(|(run, _)| *run == owner.run) {
                    Some((_, run)) => run,
                    None => {
                        unread.push((owner.run, Vec::new()));
                        &mut unread.last_mut().expect("the run was just listed").1
                    }
                };
                if !run.contains(&samples) {
                    run.push(samples);
                }
            }
        }
        if unread.is_empty() && !of_no_run {
            return;
        }
        let why = if listed {
            "Problems says why."
        } else {
            "The Console says why."
        };
        let what = match unread.as_slice() {
            [] => "Some stored samples".to_owned(),
            [(run, samples)] => match samples.as_slice() {
                [one] => format!("The stored samples of {one} in {run}"),
                [one, other] => format!("The stored samples of {one} and {other} in {run}"),
                several => format!("The stored samples of {} signals in {run}", several.len()),
            },
            runs => format!("Stored samples of {} runs", runs.len()),
        };
        state.prompt_warning(format!("{what} could not be read. {why}"));
    }
}

/// Whose samples a stored column holds: a signal of an analysis of a kept run, or its x axis.
struct ColumnOwner {
    run_sequence: u64,
    /// The run as the history names it.
    run: String,
    analysis: String,
    /// `None` for the analysis' x axis.
    signal: Samples,
}

impl ColumnOwner {
    fn samples(&self) -> String {
        match &self.signal {
            Some(signal) => signal.clone(),
            None => format!("the x axis of {}", self.analysis),
        }
    }
}

/// Which samples of an analysis are looked for: a signal's by name, or `None` for its x axis.
type Samples = Option<String>;

/// The kept runs whose samples `failure` is of, each once for every analysis: the runs whose
/// own read failed so or, where the read was of a part of them, the runs that keep the column.
fn owners_of(runs: &[SimulationRun], failure: &ColumnReadFailure) -> Vec<ColumnOwner> {
    let failed = owners_where(runs, |analysis| {
        waveform_where(analysis, |values| values.read_failure() == Some(failure))
    });
    if !failed.is_empty() {
        return failed;
    }
    owners_where(runs, |analysis| {
        waveform_where(analysis, |values| {
            values.stored_window().is_some_and(|(source, _)| {
                source.name() == failure.column && source.store() == failure.store
            })
        })
        .or_else(|| event_history_of(analysis, failure))
    })
}

fn owners_where(
    runs: &[SimulationRun],
    find: impl Fn(&AnalysisResult) -> Option<Samples>,
) -> Vec<ColumnOwner> {
    runs.iter()
        .flat_map(|run| run.analyses.iter().map(move |analysis| (run, analysis)))
        .filter_map(|(run, analysis)| {
            find(analysis).map(|signal| ColumnOwner {
                run_sequence: run.id,
                run: run.name().to_owned(),
                analysis: analysis.label.clone(),
                signal,
            })
        })
        .collect()
}

fn waveform_where(
    analysis: &AnalysisResult,
    holds: impl Fn(&WaveformValues) -> bool,
) -> Option<Samples> {
    analysis.waveforms.iter().find_map(|waveform| {
        if holds(&waveform.x) {
            return Some(None);
        }
        let complex = waveform
            .complex
            .iter()
            .flat_map(|complex| [&complex.real, &complex.imag]);
        std::iter::once(&waveform.y)
            .chain(complex)
            .any(&holds)
            .then(|| Some(waveform.name.clone()))
    })
}

fn event_history_of(analysis: &AnalysisResult, failure: &ColumnReadFailure) -> Option<Samples> {
    let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        ..
    }) = analysis.result_payload.as_ref()
    else {
        return None;
    };
    let digital = digital_traces
        .iter()
        .map(|trace| (&trace.node_name, trace.points.stored_source()));
    let real = real_traces
        .iter()
        .map(|trace| (&trace.node_name, trace.points.stored_source()));
    digital
        .chain(real)
        .find(|(_, source)| {
            source.is_some_and(|source| {
                source.name() == failure.column && source.store() == failure.store
            })
        })
        .map(|(node, _)| Some(node.clone()))
}

#[cfg(test)]
mod tests;
