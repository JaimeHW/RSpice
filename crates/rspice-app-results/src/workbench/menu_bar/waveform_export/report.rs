//! What a retained report is called as a file, and what its completion line says it holds.

use rspice_formats::result_csv::TypedCsvSummary;

use crate::state::{AnalysisResult, AnalysisResultPayload};
use crate::workbench::ResultViewer;

/// The file name of the table `viewer`'s sheet of `analysis` exports in place of its signals:
/// the report or the event list the analysis retains. `None` where the sheet exports the
/// signals.
pub(super) fn shown_report(
    viewer: ResultViewer,
    analysis: &AnalysisResult,
) -> Option<&'static str> {
    let payload = analysis.result_payload.as_ref()?;
    let name = report_name(payload)?;
    if !analysis.success || analysis.validate_retained_evidence().is_err() {
        return None;
    }
    // Neither of these says anything of the signals the run recorded beside it: it is what its
    // own sheet exports, and what a run that recorded nothing else has to export.
    let own_sheet = match payload {
        AnalysisResultPayload::TransientEvents { .. } => Some(ResultViewer::Events),
        AnalysisResultPayload::PssFloquet { .. } => Some(ResultViewer::Floquet),
        _ => None,
    };
    let beside_signals = own_sheet.is_some_and(|sheet| sheet != viewer);
    (!beside_signals || analysis.waveforms.is_empty()).then_some(name)
}

/// The file name of a report's table; `None` for evidence whose signals are its export.
pub(super) const fn report_name(payload: &AnalysisResultPayload) -> Option<&'static str> {
    Some(match payload {
        AnalysisResultPayload::Stb { .. } => "stb-results.csv",
        AnalysisResultPayload::Qpss { .. } => "qpss-spectrum.csv",
        AnalysisResultPayload::DcMismatch { .. } => "dc-mismatch.csv",
        AnalysisResultPayload::AcMismatch { .. } => "ac-mismatch.csv",
        AnalysisResultPayload::OperatingPoint { .. } => "operating-point-contract.csv",
        AnalysisResultPayload::PoleZero { .. } => "pole-zero.csv",
        AnalysisResultPayload::PssFloquet { .. } => "pss-floquet-evidence.csv",
        AnalysisResultPayload::Sensitivity { .. }
        | AnalysisResultPayload::SensitivityStudy { .. } => "sensitivity.csv",
        AnalysisResultPayload::ScalarMeasurements { .. } => "scalar-results.csv",
        AnalysisResultPayload::TransferFunction { .. } => "transfer-function.csv",
        AnalysisResultPayload::TransientEvents { .. } => "event-history.csv",
        AnalysisResultPayload::Qpac { .. } => "qpac-response.csv",
        AnalysisResultPayload::Qpnoise { .. } => "qpnoise-results.csv",
        AnalysisResultPayload::Qpxf { .. } => "qpxf-transfers.csv",
        AnalysisResultPayload::Hbxf { .. } => "hbxf-transfers.csv",
        AnalysisResultPayload::DcSweep { .. }
        | AnalysisResultPayload::FftSpectrum { .. }
        | AnalysisResultPayload::SweptVariable { .. } => return None,
    })
}

/// How many rows an event list has, its header among them. `None` for any other report, whose
/// length is known once it is made.
pub(super) fn event_rows(analysis: &AnalysisResult) -> Option<u64> {
    let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        ..
    }) = analysis.result_payload.as_ref()
    else {
        return None;
    };
    let events = digital_traces
        .iter()
        .map(|trace| trace.points.len())
        .chain(real_traces.iter().map(|trace| trace.points.len()))
        .fold(1_u64, |rows, events| rows.saturating_add(events as u64));
    Some(events)
}

/// What a written report holds.
pub(super) fn report_detail(summary: TypedCsvSummary) -> String {
    match summary {
        TypedCsvSummary::Stb { frequency_count } => {
            format!("{frequency_count} loop-gain samples, measured margins and diagnostics")
        }
        TypedCsvSummary::Qpss {
            coordinate_count,
            tuple_count,
        } => format!(
            "{} MNA coordinates, {} signed tone tuples; complex Fourier coefficients",
            coordinate_count, tuple_count
        ),
        TypedCsvSummary::DcMismatch {
            retained_contributors,
            evaluated_contributors,
        } => format!(
            "{} of {} DC mismatch contributors",
            retained_contributors, evaluated_contributors
        ),
        TypedCsvSummary::AcMismatch {
            frequency_count,
            retained_contributors,
            evaluated_contributors,
        } => format!(
            "{retained_contributors} of {evaluated_contributors} AC mismatch contributors at \
             {frequency_count} frequencies"
        ),
        TypedCsvSummary::OperatingPoint => {
            "operating-point solve settings and saved quantities".to_owned()
        }
        TypedCsvSummary::PoleZero {
            pole_count,
            pole_status,
            zero_count,
            zero_status,
            gain_retained,
        } => format!(
            "{} poles ({}), {} zeros ({}), DC gain {}",
            pole_count,
            pole_status,
            zero_count,
            zero_status,
            if gain_retained {
                "available"
            } else {
                "unavailable"
            }
        ),
        TypedCsvSummary::PssFloquet {
            multiplier_count,
            complete,
        } => format!(
            "{} with qualification results",
            floquet_export_count_label(multiplier_count, complete)
        ),
        TypedCsvSummary::Sensitivity { row_count } => format!("{row_count} sensitivity rows"),
        TypedCsvSummary::Scalars { value_count } => format!("{} scalar values", value_count),
        TypedCsvSummary::TransferFunction { value_count } => {
            format!("{value_count} transfer-function values")
        }
        TypedCsvSummary::Events {
            node_count,
            event_count,
        } => format!("{} event nodes, {event_count} committed events", node_count),
        TypedCsvSummary::ImpulseEvents {
            node_count,
            current_history_count,
            voltage_history_count,
            impulse_count,
        } => format!(
            "{} event nodes, {} current histories, {voltage_history_count} voltage histories, {impulse_count} impulses",
            node_count, current_history_count
        ),
        TypedCsvSummary::Qpac {
            probe_offset_count,
            tuple_count,
        } => format!(
            "{} probe offsets × {} signed tuples; full complex MNA response and selected differential transfer",
            probe_offset_count, tuple_count
        ),
        TypedCsvSummary::Qpnoise {
            output_count,
            frequency_count,
            mechanism_count,
        } => format!(
            "{} outputs; {} frequencies; {} noise mechanisms; PSD, referral, integration, ranking, covariance and complete adjoints",
            output_count, frequency_count, mechanism_count
        ),
        TypedCsvSummary::Qpxf {
            source_count,
            input_tuple_count,
            output_frequency_count,
        } => format!(
            "{} sources × {} input tuples × {} output frequencies; unit transfers, sampled delay statuses and complete complex adjoints",
            source_count, input_tuple_count, output_frequency_count
        ),
        TypedCsvSummary::Hbxf {
            source_count,
            sideband_count,
            frequency_count,
        } => format!(
            "{source_count} sources × {sideband_count} input sidebands × {frequency_count} output frequencies; complex transfers with every frequency they relate"
        ),
    }
}

fn floquet_export_count_label(count: usize, complete: bool) -> String {
    let noun = if count == 1 {
        "PSS Floquet multiplier"
    } else {
        "PSS Floquet multipliers"
    };
    if complete {
        format!("{count} complete {noun}")
    } else {
        format!("{count} {noun}; completeness unavailable")
    }
}
