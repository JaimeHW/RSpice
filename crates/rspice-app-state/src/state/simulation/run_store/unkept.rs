//! What a browser's results store did not take: the runs of the history whose results only the
//! page holds, and what a save says of them.

use std::collections::HashSet;

use crate::state::{AnalysisResult, SimulationRun, SimulationState};

/// Every segment `run` reads, by digest.
pub(super) fn segments_of(run: &SimulationRun) -> HashSet<[u8; 32]> {
    let mut read = HashSet::new();
    for analysis in &run.data.analyses {
        segments_of_analysis(analysis, &mut read);
    }
    read
}

/// Add every segment `analysis` reads to `read`, by digest.
pub(super) fn segments_of_analysis(analysis: &AnalysisResult, read: &mut HashSet<[u8; 32]>) {
    use rspice_results::analysis_payload::AnalysisResultPayload;
    for waveform in &analysis.data.waveforms {
        let waveform = &waveform.data;
        let complex = waveform
            .complex
            .iter()
            .flat_map(|complex| [&complex.real, &complex.imag]);
        for values in [&waveform.x, &waveform.y].into_iter().chain(complex) {
            if let Some((source, _)) = values.stored_window()
                && let Some((digest, _)) = source.identity()
            {
                read.insert(digest);
            }
        }
    }
    if let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        ..
    }) = analysis.data.result_payload.as_ref()
    {
        let digital = digital_traces
            .iter()
            .map(|trace| trace.points.stored_source());
        let real = real_traces.iter().map(|trace| trace.points.stored_source());
        for source in digital.chain(real).flatten() {
            if let Some((digest, _)) = source.identity() {
                read.insert(digest);
            }
        }
    }
}

/// The names of the runs that read their samples here and that a store keeping the segments
/// `kept` answers for could not give back: what a save cannot include. A run whose samples are
/// gone already says so itself.
pub(super) fn runs_not_kept(
    simulation: &SimulationState,
    kept: impl Fn(&[u8; 32]) -> bool,
) -> Vec<String> {
    (simulation.retained.runs.iter())
        .filter(|run| run.unread_results().is_none())
        .filter(|run| !segments_of(run).iter().all(&kept))
        .map(|run| run.name().to_owned())
        .collect()
}

/// What a save says of the runs `names` it could not include, and `why` the store did not keep
/// them.
pub(super) fn saved_without(names: &[String], why: &str) -> String {
    /// The runs named before the rest are counted.
    const NAMED: usize = 3;
    let (named, rest) = names.split_at(names.len().min(NAMED));
    let mut listed: Vec<String> = named
        .iter()
        .map(|name| format!("\u{201c}{name}\u{201d}"))
        .collect();
    if !rest.is_empty() {
        listed.push(format!("{} more", rest.len()));
    }
    let last = listed.pop().unwrap_or_default();
    let runs = if listed.is_empty() {
        last
    } else {
        format!("{} and {last}", listed.join(", "))
    };
    format!(
        "The saved project does not include the results of {runs}, because {why}. Only this page \
         holds them: keep it open and save again, or export them."
    )
}
