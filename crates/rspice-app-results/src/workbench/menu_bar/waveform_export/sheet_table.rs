//! The table a sheet shows in place of a run's signals, and the file it makes.
//!
//! [`shown_table`] names what the displayed sheet exports from the sheet and its analysis alone.
//! Every format, the form's Signals row and every refusal ask it, and it builds nothing. The
//! table is built once, where it is written: from what [`CapturedTable`] took on the frame, on
//! a Results job where this process writes the file, and for the clipboard in place.

use std::io::Write;
use std::sync::Arc;

use rspice_core::analysis::signal_integrity::EyeMeasurements;
use rspice_formats::result_csv::{StackDelimiter, write_table_text, write_typed_result_table};
use rspice_results::fft::data::FftData;
use rspice_results::histogram::Histogram;
use rspice_results_ui::eye_diagram::EyeTimebaseProvenance;
use rspice_results_ui::histogram::display::HistogramDisplay;

use super::job::{ExportWork, ResultExportJob};
use super::members::{ExportFile, publish_export};
use super::report::{event_rows, report_detail, shown_report};
use super::{
    DERIVED_VIEWER_TOUCHSTONE_REFUSAL, ExportedSignals, RESULTS_SHEET_TOUCHSTONE_REFUSAL,
    TOUCHSTONE_FAILED, TYPED_RESULT_TOUCHSTONE_REFUSAL, TabularExportFormat, exported_waveforms,
    noise_stack,
};
use crate::state::{AnalysisResult, AnalysisResultPayload, AnalysisType};
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::documents::result_document::{self, ResultsParts, ResultsReads};
use crate::workbench::workflows::export_workflow::ExportWorkflowIo;
use crate::workbench::{EngineeringExportFormat, ResultViewer};

/// The table a sheet exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SheetTable {
    Spectrum,
    Distribution,
    Eye,
    OperatingPoint,
    Optimization,
    Noise,
    /// Noise analyses with a quasi-periodic one among them, each stating its own columns.
    NoiseStack,
    /// The report or the event list the analysis retains, under its file name.
    Report(&'static str),
}

/// The table the displayed view exports, or `Ok(None)` where it exports the signals of its
/// analyses. The error says why a sheet that owns its export cannot make it: that is a refusal,
/// and no reason to export something else.
///
/// The spectrum, the folded eye and the binned distribution exist only in the sheet that worked
/// them out. A view of several analyses has no table of one of them: the long-form table of
/// their signals answers for it.
pub(super) fn shown_table(
    state: ResultsReads<'_>,
    displayed: &ResolvedResultView,
) -> Result<Option<SheetTable>, String> {
    match displayed.viewer {
        ResultViewer::Fft => return spectrum(state, displayed).map(|_| Some(SheetTable::Spectrum)),
        ResultViewer::Hist => {
            return distribution(state).map(|_| Some(SheetTable::Distribution));
        }
        ResultViewer::Eye if state.analysis.eye_diagram_state.data.traces.is_empty() => {
            return Err(
                "Eye export is unavailable because the active derived eye diagram is incomplete"
                    .to_owned(),
            );
        }
        ResultViewer::Eye => return Ok(Some(SheetTable::Eye)),
        ResultViewer::NoiseContrib => {
            if displayed.analyses(state).any(|analysis| {
                matches!(
                    analysis.result_payload,
                    Some(AnalysisResultPayload::Qpnoise { .. })
                )
            }) {
                return Ok(Some(SheetTable::NoiseStack));
            }
            if displayed.analyses(state).any(|analysis| {
                analysis.noise_summary.is_some()
                    || plotted(state, displayed, analysis).iter().any(|waveform| {
                        !waveform.x.is_empty()
                            && result_document::noise_report_lists(&waveform.name)
                    })
            }) {
                return Ok(Some(SheetTable::Noise));
            }
        }
        ResultViewer::Op if operating_point(state, displayed)? => {
            return Ok(Some(SheetTable::OperatingPoint));
        }
        ResultViewer::Optimization | ResultViewer::Table
            if displayed
                .primary_analysis(state)
                .is_some_and(result_document::optimization_is_exportable) =>
        {
            return Ok(Some(SheetTable::Optimization));
        }
        _ => {}
    }
    if displayed.analysis_indices.len() > 1 {
        return Ok(None);
    }
    Ok(displayed
        .primary_analysis(state)
        .and_then(|analysis| shown_report(displayed.viewer, analysis))
        .map(SheetTable::Report))
}

/// Why `format`, one that writes a run's signals, cannot write what the displayed sheet shows.
/// `None` for the other formats, and where the signals are what the sheet shows.
pub(super) fn signals_refusal(
    state: ResultsReads<'_>,
    displayed: &ResolvedResultView,
    format: EngineeringExportFormat,
) -> Option<String> {
    let events_too = match format {
        EngineeringExportFormat::NumpyArray
        | EngineeringExportFormat::NumpyArchive
        | EngineeringExportFormat::Hdf5EngineeringDataset
        | EngineeringExportFormat::MatlabV5File
        | EngineeringExportFormat::SpicePwl => false,
        // A rawfile carries the event nodes after the signals.
        EngineeringExportFormat::SpiceRawBinary | EngineeringExportFormat::SpiceRawAscii => true,
        EngineeringExportFormat::Csv
        | EngineeringExportFormat::Tsv
        | EngineeringExportFormat::TouchstoneWhereCompatible
        | EngineeringExportFormat::RSpiceResultBundle
        | EngineeringExportFormat::RSpiceDatasetBundle
        | EngineeringExportFormat::ValueChangeDump => return None,
    };
    let table = match shown_table(state, displayed) {
        Ok(table) => table?,
        Err(reason) => return Some(reason),
    };
    let shown = match table {
        SheetTable::Spectrum => "the spectrum of one of them",
        SheetTable::Distribution => "a distribution",
        SheetTable::Eye => "the eye of one of them",
        SheetTable::OperatingPoint => "the operating point",
        // Their curves are signals of the run.
        SheetTable::Optimization | SheetTable::Noise | SheetTable::NoiseStack => return None,
        SheetTable::Report(_) => match displayed.viewer {
            ResultViewer::Events if events_too => return None,
            ResultViewer::Events => "its events",
            ResultViewer::Floquet => "its Floquet multipliers",
            ResultViewer::PoleZero => "its poles and zeros",
            ResultViewer::Contribution => "ranked contributions",
            ResultViewer::TransferFunction => "its transfer function",
            _ => return None,
        },
    };
    Some(format!(
        "This format holds the signals of a run, and this sheet shows {shown}. Choose CSV or \
         TSV to export what the sheet shows."
    ))
}

impl SheetTable {
    /// Why Touchstone cannot carry this table.
    pub(super) const fn touchstone_refusal(self) -> &'static str {
        match self {
            Self::Spectrum | Self::Distribution | Self::Eye => DERIVED_VIEWER_TOUCHSTONE_REFUSAL,
            Self::OperatingPoint | Self::Optimization | Self::Noise | Self::NoiseStack => {
                RESULTS_SHEET_TOUCHSTONE_REFUSAL
            }
            Self::Report(_) => TYPED_RESULT_TOUCHSTONE_REFUSAL,
        }
    }

    /// The name the save picker offers for the table as CSV.
    const fn default_name(self) -> &'static str {
        match self {
            Self::Spectrum => "rspice-spectrum.csv",
            Self::Distribution => "rspice-distribution.csv",
            Self::Eye => "rspice-eye.csv",
            Self::OperatingPoint => "rspice-operating-point.csv",
            Self::Optimization => "rspice-optimization.csv",
            Self::Noise => "rspice-noise-contributions.csv",
            Self::NoiseStack => "rspice-noise-results.csv",
            Self::Report(name) => name,
        }
    }
}

/// What a table is made of, taken on the frame that exports or copies it, one
/// at a time.
#[allow(clippy::large_enum_variant)]
pub(super) enum CapturedTable {
    Spectrum {
        source: String,
        data: FftData,
    },
    Distribution {
        histogram: Arc<Histogram>,
        display: Arc<HistogramDisplay>,
    },
    Eye {
        signal: rspice_results_ui::eye_diagram::state::EyeSignal,
        acquisitions: usize,
        unit_intervals: u32,
        timebase: String,
        measurements: EyeMeasurements,
        opening_ber: f64,
    },
    OperatingPoint(Box<AnalysisResult>),
    Optimization(Box<AnalysisResult>),
    Noise(Vec<AnalysisResult>),
    NoiseStack(Vec<AnalysisResult>),
    Report(Box<AnalysisResult>),
}

impl CapturedTable {
    /// Take what `table`, which [`shown_table`] named for the displayed view, is made of.
    pub(super) fn of(
        state: ResultsReads<'_>,
        displayed: &ResolvedResultView,
        table: SheetTable,
    ) -> Result<Self, String> {
        let analysis = || {
            displayed
                .primary_analysis(state)
                .cloned()
                .map(Box::new)
                .ok_or_else(|| super::NO_ACTIVE_ANALYSIS_MESSAGE.to_owned())
        };
        // The noise report writes the spectra on the plot.
        let analyses = || {
            displayed
                .analyses(state)
                .map(|analysis| {
                    let drawn = plotted(state, displayed, analysis)
                        .iter()
                        .map(|waveform| waveform.name.clone())
                        .collect::<std::collections::HashSet<_>>();
                    let mut analysis = analysis.clone();
                    for waveform in &mut analysis.waveforms {
                        waveform.visible = drawn.contains(&waveform.name);
                    }
                    analysis
                })
                .collect()
        };
        Ok(match table {
            SheetTable::Spectrum => {
                let (source, data) = spectrum(state, displayed)?;
                Self::Spectrum {
                    source: source.to_owned(),
                    data: data.clone(),
                }
            }
            SheetTable::Distribution => {
                let (histogram, display) = distribution(state)?;
                Self::Distribution { histogram, display }
            }
            SheetTable::Eye => {
                let eye = &state.analysis.eye_diagram_state;
                Self::Eye {
                    signal: result_document::folded_eye_signal(state),
                    acquisitions: eye.data.traces.len(),
                    unit_intervals: eye.data.ui_count,
                    timebase: eye_timebase(eye.timebase_provenance()),
                    measurements: eye.measurements.clone(),
                    opening_ber: eye.settings().opening_ber,
                }
            }
            SheetTable::OperatingPoint => Self::OperatingPoint(analysis()?),
            SheetTable::Optimization => Self::Optimization(analysis()?),
            SheetTable::Noise => Self::Noise(analyses()),
            SheetTable::NoiseStack => Self::NoiseStack(analyses()),
            SheetTable::Report(_) => Self::Report(analysis()?),
        })
    }

    /// Write the table to `out`, its cells separated by `delimiter`, and return what it holds
    /// in the words the completion line quotes.
    pub(super) fn write(
        &self,
        delimiter: StackDelimiter,
        out: &mut dyn Write,
    ) -> Result<String, String> {
        const GONE: &str = "the result no longer holds what this table lists";
        let (contents, detail) = match self {
            Self::Spectrum { source, data } => (
                rspice_formats::result_csv::encode_spectrum_csv(source, data),
                format!("{} spectrum points", data.points.len()),
            ),
            Self::Distribution { histogram, display } => (
                rspice_formats::result_csv::encode_histogram_csv(histogram, display),
                format!("{} distribution ({})", histogram.name, display.mode.label()),
            ),
            Self::Eye {
                signal,
                acquisitions,
                unit_intervals,
                timebase,
                measurements,
                opening_ber,
            } => (
                rspice_formats::result_csv::encode_eye_measurements_csv(
                    (&signal.name, &signal.unit),
                    *acquisitions,
                    *unit_intervals,
                    timebase,
                    measurements,
                    *opening_ber,
                ),
                format!("{acquisitions} eye acquisitions"),
            ),
            Self::OperatingPoint(analysis) => {
                sheet(result_document::export_operating_point_csv(analysis).ok_or(GONE)?)
            }
            Self::Optimization(analysis) => {
                sheet(result_document::export_optimization_csv(analysis).ok_or(GONE)?)
            }
            Self::Noise(analyses) => {
                sheet(result_document::export_noise_contribution_csv(analyses).ok_or(GONE)?)
            }
            Self::NoiseStack(analyses) => sheet(noise_stack::prepare(analyses)?),
            Self::Report(analysis) => {
                return write_typed_result_table(&analysis.data, delimiter, out)
                    .map_err(|error| error.to_string())?
                    .map(report_detail)
                    .ok_or_else(|| GONE.to_owned());
            }
        };
        write_table_text(&contents, delimiter, out).map_err(|error| error.to_string())?;
        Ok(detail)
    }
}

fn sheet(sheet: result_document::ResultSheetCsv) -> (String, String) {
    (sheet.contents, sheet.detail)
}

/// Write the table the displayed sheet shows as `format` says, once the reader picks where it
/// goes, or say why Touchstone cannot carry it.
pub(super) fn export_table(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &ResolvedResultView,
    table: SheetTable,
    format: TabularExportFormat,
) -> Option<ResultExportJob> {
    let (label, title, filter_name, extension, mime_type, delimiter) = match format {
        TabularExportFormat::Csv => (
            "CSV",
            "Export Result CSV",
            "CSV Files",
            "csv",
            "text/csv;charset=utf-8",
            StackDelimiter::Comma,
        ),
        TabularExportFormat::Tsv => (
            "TSV",
            "Export Result TSV",
            "TSV Files",
            "tsv",
            "text/tab-separated-values;charset=utf-8",
            StackDelimiter::Tab,
        ),
        TabularExportFormat::TouchstoneWhereCompatible => {
            state.report_failure(TOUCHSTONE_FAILED, table.touchstone_refusal());
            return None;
        }
    };
    let captured = match CapturedTable::of(state.results_reads(), displayed, table) {
        Ok(captured) => captured,
        Err(refusal) => {
            state.prompt_warning(refusal);
            return None;
        }
    };
    let rows = match &captured {
        CapturedTable::Report(analysis) => event_rows(analysis).unwrap_or(0),
        _ => 0,
    };
    let name = table.default_name();
    let stem = name.strip_suffix(".csv").unwrap_or(name);
    publish_export(
        state,
        io,
        ExportFile {
            label,
            title,
            default_name: format!("{stem}.{extension}"),
            filter_name,
            extension,
            mime_type,
            text: true,
        },
        ExportWork::Rows(rows),
        move |out, _| captured.write(delimiter, out),
    )
}

/// The signals of `analysis` on the plot.
fn plotted<'a>(
    state: ResultsReads<'_>,
    displayed: &ResolvedResultView,
    analysis: &'a AnalysisResult,
) -> Vec<&'a crate::state::RetainedTrace> {
    exported_waveforms(
        state,
        displayed.dataset_id,
        analysis,
        ExportedSignals::Plotted,
    )
}

/// Whether the operating-point sheet has its table: `false` where nothing is bound to the sheet
/// and the run answers for it.
///
/// The operating point is the one sheet whose refusal has to be stated. Its export needs a
/// successful DC solve, and an analysis' report answers for an `OperatingPoint` payload with
/// the execution *contract* rather than the solved point, and for a transient carrying `dc_op`
/// with that transient's event history: both under a menu item the reader pressed on this
/// sheet.
fn operating_point(
    state: ResultsReads<'_>,
    displayed: &ResolvedResultView,
) -> Result<bool, String> {
    let Some(analysis) = displayed.primary_analysis(state) else {
        // A failed solve keeps the run's own answer, which names the run and carries the
        // engine's reason. A *successful* result that simply is not an operating point is the
        // case the sheet has to speak for.
        let selected = state.model.simulation.active_analysis();
        return match selected {
            Some(selected) if selected.success && selected.analysis_type != AnalysisType::DcOp => {
                Err(not_an_operating_point(selected))
            }
            _ => Ok(false),
        };
    };
    if !analysis.success {
        return Err(format!(
            "The operating point cannot be exported: analysis '{}' did not complete \
             successfully.{}",
            analysis.label,
            analysis
                .error_message
                .as_deref()
                .map_or_else(String::new, |error| format!(" {error}"))
        ));
    }
    // Two refusals, because only one of them is about missing evidence. A transient that
    // retained its bias solution has a node DC solution; it is simply not an operating-point
    // result, and saying otherwise sent the reader looking for evidence that was already there.
    if analysis.analysis_type != AnalysisType::DcOp {
        return Err(not_an_operating_point(analysis));
    }
    if !result_document::operating_point_is_exportable(analysis) {
        return Err(format!(
            "The operating point cannot be exported: analysis '{}' retains no node DC solution \
             and no device operating-point report.",
            analysis.label
        ));
    }
    Ok(true)
}

fn not_an_operating_point(analysis: &AnalysisResult) -> String {
    format!(
        "The operating point cannot be exported: analysis '{}' is a {} result, not a DC \
         operating point.",
        analysis.label,
        analysis.analysis_type.short_label()
    )
}

/// The spectrum on the sheet and the signal it is of, where it belongs to the displayed
/// analysis.
fn spectrum<'a>(
    state: ResultsReads<'a>,
    displayed: &ResolvedResultView,
) -> Result<(&'a str, &'a FftData), String> {
    let displayed_analysis = displayed.primary_analysis(state).ok_or_else(|| {
        "FFT spectrum export is unavailable because the displayed analysis identity is no longer retained"
            .to_owned()
    })?;
    let expected_authority = crate::state::SpecializedViewerCacheProvenance::for_analysis(
        displayed.dataset_id,
        displayed_analysis,
    );
    if state.analysis.cache_authority.fft != Some(expected_authority) {
        return Err(
            "FFT spectrum export is unavailable because the derived spectrum does not belong to the displayed result"
                .to_owned(),
        );
    }
    let fft = &state.analysis.fft_state;
    if !fft.has_data() {
        return Err(fft.last_error.as_ref().map_or_else(
            || {
                "FFT spectrum export is unavailable because the derived analysis is incomplete"
                    .to_owned()
            },
            |error| format!("FFT spectrum export is unavailable — {error}"),
        ));
    }
    let data = fft.data.as_ref().ok_or_else(|| {
        "FFT spectrum export is unavailable because the transformed curve is missing".to_owned()
    })?;
    if data.points.is_empty() {
        return Err("FFT spectrum export is unavailable because it has no points".to_owned());
    }
    let source = fft
        .source_cache
        .as_ref()
        .map_or(data.name.as_str(), |cache| cache.name.as_str());
    Ok((source, data))
}

/// The distribution on the sheet, as it is drawn.
fn distribution(
    state: ResultsReads<'_>,
) -> Result<(Arc<Histogram>, Arc<HistogramDisplay>), String> {
    result_document::active_histogram(state)
        .zip(result_document::active_histogram_display(state))
        .filter(|(histogram, _)| !histogram.bins.is_empty())
        .ok_or_else(|| {
            "Distribution export is unavailable because the active derived histogram is incomplete"
                .to_owned()
        })
}

/// Where the eye's unit interval came from, which is part of what it measured: a rate the
/// reader stated and one recovered from six edges are different claims.
fn eye_timebase(provenance: Option<&EyeTimebaseProvenance>) -> String {
    match provenance {
        Some(EyeTimebaseProvenance::Auto {
            edge_count,
            low_confidence,
            ..
        }) => {
            let confidence = if *low_confidence {
                " (low confidence)"
            } else {
                ""
            };
            format!("auto from {edge_count} edges{confidence}")
        }
        Some(EyeTimebaseProvenance::Explicit { .. }) => "explicit".to_owned(),
        Some(EyeTimebaseProvenance::Triggered { edge_count, .. }) => {
            format!("clock signal, {edge_count} edges")
        }
        Some(
            EyeTimebaseProvenance::AutoRejected(_)
            | EyeTimebaseProvenance::ClockRejected(_)
            | EyeTimebaseProvenance::Unreadable(_),
        )
        | None => "unknown".to_owned(),
    }
}
