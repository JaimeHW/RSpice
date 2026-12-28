//! Waveform export actions.

mod delimited;
mod format_picker;
mod hdf5;
mod job;
mod matlab;
mod members;
mod noise_stack;
mod numpy;
mod pwl;
pub(crate) use pwl::{stimulus_name, stimulus_table, takes_pwl_form};
mod raw;
mod typed_csv;
mod vcd;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::workbench::EngineeringExportFormat;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use crate::workbench::workflows::export_workflow::{ExportWorkflowIo, SaveDialogConfig};
use rspice_formats::table::sectioned_csv_to_tsv;
use rspice_formats::waveform_io::result::project_waveforms as prepare_single_analysis_dataset;
use rspice_results_ui::eye_diagram::EyeTimebaseProvenance;
use typed_csv::prepare_typed_result_csv;

pub use format_picker::{
    DatasetExportChoice, DatasetExportForm, EXPORT_BUSY_REFUSAL, ExportedSignals,
    dataset_export_form, show_dataset_export_picker,
};
pub use job::{ResultExportJob, finish_export_job};

const NO_ACTIVE_ANALYSIS_MESSAGE: &str = "No active result analysis is selected for export.";
const NO_SAMPLES_MESSAGE: &str = "No waveform samples available to export.";

/// An export that silently wrote an empty file would be indistinguishable
/// from one that wrote the dataset, so the hidden traces are named as the
/// reason rather than reported as an absence of samples.
const ALL_TRACES_HIDDEN_MESSAGE: &str = "Every trace in the displayed analysis is hidden, so there is nothing to export. \
     Show at least one trace, or choose All signals in Export result dataset\u{2026}.";

// Touchstone carries an S-parameter network on a frequency axis and nothing
// else, so each table route names what it holds instead of the reader being
// told only that the format did not fit. Every refusal follows the title
// "Touchstone export failed", so none says "Touchstone export" again.
const DERIVED_VIEWER_TOUCHSTONE_REFUSAL: &str = "This view computes its curve from the result and \
     holds no S-parameter matrix; select CSV export.";
const RESULTS_SHEET_TOUCHSTONE_REFUSAL: &str =
    "This Results sheet holds no S-parameter matrix; select CSV export.";
const TYPED_RESULT_TOUCHSTONE_REFUSAL: &str =
    "The active result is a table of values, not an S-parameter matrix; select CSV export.";
const NO_MATRIX_TOUCHSTONE_REFUSAL: &str =
    "The active result holds no S-parameter matrix; select CSV export.";
/// A quasi-periodic run's conversion terms join two sidebands at two frequencies, so only the
/// terms between the zero sidebands, at the offset itself, are a Touchstone network.
const QPSP_TOUCHSTONE_REFUSAL: &str = "Touchstone holds one frequency per point, and this run \
     has no term between the zero sidebands; select CSV export.";
/// A periodic network's Touchstone file is its zero-sideband block, each port at its own
/// harmonic, as Spectre writes one; the completion line says where its other terms are kept.
const OTHER_SIDEBANDS_CLAUSE: &str = "CSV export keeps the terms at other sidebands";
/// A mixed-mode run's waves are differential and common pairs, which a Touchstone file, holding
/// one wave per port, has no place for.
const MIXED_MODE_TOUCHSTONE_REFUSAL: &str = "Touchstone holds one wave per port, and this run \
     reports its ports as differential and common pairs; select CSV export.";
const ANALYSIS_STACK_TOUCHSTONE_REFUSAL: &str = "This view shows several analyses, and a \
     Touchstone file holds one; choose the analysis in Export result dataset\u{2026}, or select \
     CSV export.";
/// The title every Touchstone refusal is said under, as the failed export it is.
const TOUCHSTONE_FAILED: &str = "Touchstone export failed";

/// Why a format that holds one analysis refuses a view of several.
const ONE_ANALYSIS_REFUSAL: &str = "This format holds one analysis, and this view shows several. \
     Choose the analysis in Export result dataset\u{2026}, or choose CSV, TSV, HDF5, MATLAB, \
     NumPy .npz, SPICE raw or an RSpice bundle to export every one.";

/// A finished export. The Console keeps `message`, and the status bar shows
/// it to the reader who just chose the file.
fn note_result_export_success(state: &mut ResultsParts<'_>, message: String) {
    state.record(LogSeverity::Info, LogSource::Studio, message.clone());
    state.prompt(message);
}

/// Canonical export vocabulary from the result-data contract. Availability is
/// explicit: an entry is never implied to have an encoder merely because it
/// is part of the design contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResultExportFormat {
    RSpiceResultBundle,
    RSpiceDatasetBundle,
    CsvRfc4180,
    Tsv,
    TouchstoneV2,
    Hdf5,
    NumpyNpy,
    NumpyNpz,
    MatlabV5,
    Vcd,
    SpiceRawBinary,
    SpiceRawAscii,
    SpicePwl,
}

impl ResultExportFormat {
    const ALL: [Self; 13] = [
        Self::RSpiceResultBundle,
        Self::RSpiceDatasetBundle,
        Self::CsvRfc4180,
        Self::Tsv,
        Self::TouchstoneV2,
        Self::Hdf5,
        Self::NumpyNpy,
        Self::NumpyNpz,
        Self::MatlabV5,
        Self::Vcd,
        Self::SpiceRawBinary,
        Self::SpiceRawAscii,
        Self::SpicePwl,
    ];

    const fn canonical_id(self) -> &'static str {
        match self {
            Self::RSpiceResultBundle => "rspice-result-bundle",
            Self::RSpiceDatasetBundle => "rspice-dataset-bundle",
            Self::CsvRfc4180 => "csv-rfc4180",
            Self::Tsv => "tsv",
            Self::TouchstoneV2 => "touchstone-v2",
            Self::Hdf5 => "hdf5",
            Self::NumpyNpy => "numpy-npy",
            Self::NumpyNpz => "numpy-npz",
            Self::MatlabV5 => "matlab-v5",
            Self::Vcd => "vcd",
            Self::SpiceRawBinary => "spice-raw-binary",
            Self::SpiceRawAscii => "spice-raw-ascii",
            Self::SpicePwl => "spice-pwl",
        }
    }
}

/// Refuse an id this build cannot write.
///
/// Every id in [`ResultExportFormat`] now has an encoder, so the only refusal
/// left is an id that is not in the vocabulary at all. The check stays because
/// the vocabulary is the contract's, not the picker's: a caller may hand over
/// a string that came from a durable preference or an automation script.
fn result_export_format_availability_by_id(canonical_id: &str) -> Result<(), String> {
    ResultExportFormat::ALL
        .into_iter()
        .find(|format| format.canonical_id() == canonical_id)
        .map(|_| ())
        .ok_or_else(|| format!("Unknown result export format '{canonical_id}'."))
}

/// The formats a table of the displayed view can answer.
///
/// Every other offered format publishes something a table is not — a native
/// bundle, a transient's event schedule, a NumPy array — and is routed to its
/// own module before any table is prepared. Narrowing to those three once, at
/// the point the routing is decided, is what keeps the two table routers below
/// from each restating which formats never reach them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabularExportFormat {
    Csv,
    Tsv,
    TouchstoneWhereCompatible,
}

/// Export the exact dataset-bound Data Browser selection, never whatever
/// payload the currently visible sheet happens to choose as its default.
pub fn action_export_result_selection_with_io(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    keys: &[rspice_results_ui::selection::ResultBrowserSelectionKey],
) {
    if keys.is_empty() {
        state.prompt_warning("Select quantities in the Data browser to export.");
        return;
    }
    let contents =
        match crate::workbench::documents::result_document::exact_result_browser_selection_bundle(
            keys,
            &state.model.simulation.retained.runs,
        ) {
            Ok(contents) => contents,
            Err(message) => {
                state.prompt_warning(message);
                return;
            }
        };
    let name_source = if keys.len() == 1 {
        crate::workbench::documents::result_document::result_browser_selection_stable_path(
            &keys[0],
            &state.model.simulation.retained.runs,
        )
        .ok()
        .and_then(|path| path.rsplit('/').next().map(str::to_owned))
        .unwrap_or_else(|| "result-evidence".to_owned())
    } else {
        "selected-result-evidence".to_owned()
    };
    let slug = name_source
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    let default_name = format!("rspice-{slug}.txt");
    let export = match io.show_save_dialog(SaveDialogConfig {
        title: "Export Result Values",
        default_name: &default_name,
        filter_name: "Text",
        filter_extensions: &["txt"],
    }) {
        Ok(Some(mut path)) => {
            crate::io::file_exchange::ensure_file_extension(&mut path, "txt");
            io.observe_destination(&path)
                .and_then(|destination| io.write_text_file_observed(&destination, &contents))
        }
        Ok(None) => return,
        Err(error) => Err(error),
    };
    match export {
        Ok(()) => {
            let count = keys.len();
            note_result_export_success(
                state,
                if count == 1 {
                    "Exported 1 result quantity.".to_owned()
                } else {
                    format!("Exported {count} result quantities.")
                },
            );
        }
        Err(error) => {
            state.report_failure("Result text export failed", error.to_string());
        }
    }
}

/// The view an export of `choice` writes: the displayed one, narrowed to the
/// analysis the form chose.
fn chosen_view(
    state: ResultsReads<'_>,
    choice: &DatasetExportChoice,
) -> Result<crate::workbench::documents::result_document::view_context::ResolvedResultView, String>
{
    let mut displayed =
        crate::workbench::documents::result_document::view_context::resolve_displayed_result_view(
            state,
        )?;
    // The analysis the form chose stands in for the view's own, so every
    // route below writes it exactly as it writes a maximized strip.
    if let Some(index) = choice.analysis {
        if !displayed.analysis_indices.contains(&index) {
            return Err(
                "The analysis chosen for export is no longer displayed. Export again.".to_owned(),
            );
        }
        displayed.analysis_indices = vec![index];
        displayed.primary_analysis_index = Some(index);
    }
    Ok(displayed)
}

/// Whether `format` holds one analysis: a dump, one array and one PWL source.
const fn holds_one_analysis(format: EngineeringExportFormat) -> bool {
    match format {
        EngineeringExportFormat::ValueChangeDump
        | EngineeringExportFormat::NumpyArray
        | EngineeringExportFormat::SpicePwl => true,
        EngineeringExportFormat::Csv
        | EngineeringExportFormat::Tsv
        | EngineeringExportFormat::TouchstoneWhereCompatible
        | EngineeringExportFormat::RSpiceResultBundle
        | EngineeringExportFormat::RSpiceDatasetBundle
        | EngineeringExportFormat::NumpyArchive
        | EngineeringExportFormat::Hdf5EngineeringDataset
        | EngineeringExportFormat::MatlabV5File
        | EngineeringExportFormat::SpiceRawBinary
        | EngineeringExportFormat::SpiceRawAscii => false,
    }
}

/// Why a native bundle refuses a view that owns a table of its own.
const NATIVE_BUNDLE_TABLE_REFUSAL: &str = "RSpice bundles export one waveform analysis with a \
     shared x-axis. Select a waveform sheet, or choose CSV/TSV for this derived or tabular view.";

/// The first error the stored analyses of `displayed` verify with, if any.
fn stored_result_error(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
) -> Option<String> {
    displayed.run(state).and_then(|run| {
        run.analyses
            .iter()
            .find_map(|analysis| analysis.validate_retained_evidence().err())
    })
}

/// Why the displayed result cannot be written in the format stored at
/// `format` (the form's index) as `choice` says: each refusal the export
/// makes before it asks where to write. The form greys Export with it, so
/// no save dialog opens for a file that cannot be written; only a failure to
/// write or encode is left for the export to report.
pub(crate) fn dataset_export_refusal(
    state: ResultsReads<'_>,
    format: usize,
    choice: &DatasetExportChoice,
) -> Result<(), String> {
    let Ok(format) = EngineeringExportFormat::from_runtime_index(format) else {
        return Ok(());
    };
    let displayed = chosen_view(state, choice)?;
    // A trace still being read from its store has not failed: the export
    // answers for it when it is chosen.
    if let Some(error) = stored_result_error(state, &displayed)
        && !rspice_results::waveform::is_pending_read(&error)
    {
        return Err(format!("The stored result did not verify: {error}"));
    }
    if holds_one_analysis(format) && displayed.analysis_indices.len() > 1 {
        return Err(ONE_ANALYSIS_REFUSAL.to_owned());
    }
    let signals = choice.signals;
    let drop_members = |members: Vec<members::Member<'_>>| drop(members);
    match format {
        EngineeringExportFormat::RSpiceResultBundle
        | EngineeringExportFormat::RSpiceDatasetBundle => {
            let kind = if format == EngineeringExportFormat::RSpiceResultBundle {
                rspice_formats::native_bundle::NativeBundleKind::Result
            } else {
                rspice_formats::native_bundle::NativeBundleKind::Dataset
            };
            if prepare_displayed_table(state, &displayed).is_some() {
                return Err(NATIVE_BUNDLE_TABLE_REFUSAL.to_owned());
            }
            if let Some(refusal) = native_domain_refusal(state, &displayed, kind) {
                return Err(refusal);
            }
            let members = members::exported_members(state, &displayed, signals)?;
            rspice_formats::native_bundle::result::check_native_bundle(&members::export_members(
                &members,
            ))
            .map(|_| ())
            .map_err(|error| error.to_string())
        }
        EngineeringExportFormat::ValueChangeDump => {
            vcd::dumped_analysis(state, &displayed).map(|_| ())
        }
        EngineeringExportFormat::NumpyArray => {
            numpy::numpy_members(state, &displayed, numpy::NumpyKind::Array, signals)
                .map(drop_members)
        }
        EngineeringExportFormat::NumpyArchive => {
            numpy::numpy_members(state, &displayed, numpy::NumpyKind::Archive, signals)
                .map(drop_members)
        }
        EngineeringExportFormat::Hdf5EngineeringDataset => {
            hdf5::hdf5_members(state, &displayed, signals).map(drop_members)
        }
        EngineeringExportFormat::MatlabV5File => {
            matlab::matlab_members(state, &displayed, signals).map(drop_members)
        }
        EngineeringExportFormat::SpiceRawBinary | EngineeringExportFormat::SpiceRawAscii => {
            raw::raw_members(state, &displayed, signals).map(drop_members)
        }
        EngineeringExportFormat::SpicePwl => {
            pwl::pwl_source(state, &displayed, choice.trace.as_deref()).map(|_| ())
        }
        EngineeringExportFormat::Csv => {
            table_refusal(state, &displayed, TabularExportFormat::Csv, signals)
        }
        EngineeringExportFormat::Tsv => {
            table_refusal(state, &displayed, TabularExportFormat::Tsv, signals)
        }
        EngineeringExportFormat::TouchstoneWhereCompatible => table_refusal(
            state,
            &displayed,
            TabularExportFormat::TouchstoneWhereCompatible,
            signals,
        ),
    }
}

/// Why a table of `displayed` cannot be written in `format`, routed as the
/// export routes it: the table the view owns, the long-form table of several
/// analyses, a network, or the analysis' traces.
fn table_refusal(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
    format: TabularExportFormat,
    signals: ExportedSignals,
) -> Result<(), String> {
    if let Some(table) = prepare_displayed_table(state, displayed) {
        let (_, touchstone_refusal) = table?;
        return match format {
            TabularExportFormat::TouchstoneWhereCompatible => Err(touchstone_refusal.to_owned()),
            TabularExportFormat::Csv | TabularExportFormat::Tsv => Ok(()),
        };
    }
    if displayed.analysis_indices.len() > 1 {
        return match format {
            TabularExportFormat::Csv | TabularExportFormat::Tsv => {
                stack_members(state, displayed, signals).map(drop)
            }
            TabularExportFormat::TouchstoneWhereCompatible => {
                Err(ANALYSIS_STACK_TOUCHSTONE_REFUSAL.to_owned())
            }
        };
    }
    let member = displayed_member(state, displayed, signals)?;
    match format {
        TabularExportFormat::TouchstoneWhereCompatible => touchstone_ports(&member).map(|_| ()),
        TabularExportFormat::Csv | TabularExportFormat::Tsv => {
            rspice_formats::waveform_io::result::check_delimited_waveforms(member.0, &member.1)
                .map_err(|error| error.to_string())
        }
    }
}

/// Export the displayed result in the stored format, narrowed to what the
/// export form chose: one of the displayed analyses, and the plotted signals
/// or every one the analysis retains. An export written as it is read
/// returns its job, which the caller keeps until [`finish_export_job`] says
/// how it ended.
pub fn action_export_dataset_with_io(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    choice: &DatasetExportChoice,
) -> Option<ResultExportJob> {
    // The export takes the verdicts it needs, rather than finding an analysis still validated.
    let _waited = state.results.verdicts_waited_for();
    let displayed = match chosen_view(state.results_reads(), choice) {
        Ok(displayed) => displayed,
        Err(message) => {
            state.prompt_warning(message);
            return None;
        }
    };
    let signals = choice.signals;
    // Viewer compatibility intentionally excludes quarantined analyses. Check
    // the retained dataset itself here so that filtering cannot turn corrupt
    // evidence into an apparently empty, exportable presentation.
    if let Some(error) = stored_result_error(state.results_reads(), &displayed) {
        state.report_failure(
            "Result export failed",
            format!("the stored result did not verify: {error}"),
        );
        return None;
    }
    let export_format = state
        .model
        .preferences
        .result_presentation_policy()
        .engineering_export();
    let contract_format = match export_format {
        EngineeringExportFormat::Csv => ResultExportFormat::CsvRfc4180,
        EngineeringExportFormat::Tsv => ResultExportFormat::Tsv,
        EngineeringExportFormat::TouchstoneWhereCompatible => ResultExportFormat::TouchstoneV2,
        EngineeringExportFormat::RSpiceResultBundle => ResultExportFormat::RSpiceResultBundle,
        EngineeringExportFormat::RSpiceDatasetBundle => ResultExportFormat::RSpiceDatasetBundle,
        EngineeringExportFormat::ValueChangeDump => ResultExportFormat::Vcd,
        EngineeringExportFormat::NumpyArray => ResultExportFormat::NumpyNpy,
        EngineeringExportFormat::NumpyArchive => ResultExportFormat::NumpyNpz,
        EngineeringExportFormat::Hdf5EngineeringDataset => ResultExportFormat::Hdf5,
        EngineeringExportFormat::MatlabV5File => ResultExportFormat::MatlabV5,
        EngineeringExportFormat::SpiceRawBinary => ResultExportFormat::SpiceRawBinary,
        EngineeringExportFormat::SpiceRawAscii => ResultExportFormat::SpiceRawAscii,
        EngineeringExportFormat::SpicePwl => ResultExportFormat::SpicePwl,
    };
    if let Err(error) = result_export_format_availability_by_id(contract_format.canonical_id()) {
        state.prompt_warning(error);
        return None;
    }
    // A dump, one array and one PWL source each hold one analysis: the member the form chose.
    // Every other format writes every displayed analysis, each member of a family its own
    // plot, group, structure or dataset. Enforce that before any route selects the primary
    // analysis and discards other strips.
    if holds_one_analysis(export_format) && displayed.analysis_indices.len() > 1 {
        state.prompt_warning(ONE_ANALYSIS_REFUSAL);
        return None;
    }
    if let Some(kind) = match export_format {
        EngineeringExportFormat::RSpiceResultBundle => {
            Some(rspice_formats::native_bundle::NativeBundleKind::Result)
        }
        EngineeringExportFormat::RSpiceDatasetBundle => {
            Some(rspice_formats::native_bundle::NativeBundleKind::Dataset)
        }
        _ => None,
    } {
        // A native bundle carries the exact retained waveform analysis. It
        // must not quietly substitute that source for a derived or tabular
        // sheet that the reader is currently looking at.
        let owns_non_waveform_view =
            prepare_displayed_table(state.results_reads(), &displayed).is_some();
        if owns_non_waveform_view {
            state.prompt_warning(NATIVE_BUNDLE_TABLE_REFUSAL);
            return None;
        }
        return export_native_result_bundle(state, io, &displayed, kind, signals);
    }
    // Binary payloads of the retained analysis, each publishing its own bytes
    // and returning here. A dump is the transient's event schedule, which no
    // Results sheet renders and no viewer derives; a NumPy export keeps the
    // complex signals complex, which the flat dataset below has already split
    // into magnitude and re/im columns. Routing either through the table
    // routers below would hand it whatever table those happened to find. A
    // format that falls through is narrowed to a table immediately after, and
    // that narrowing is exhaustive, so a new variant cannot be lost here.
    match export_format {
        EngineeringExportFormat::ValueChangeDump => {
            return vcd::export_vcd(state, io, &displayed);
        }
        EngineeringExportFormat::NumpyArray => {
            return numpy::export_numpy(state, io, &displayed, numpy::NumpyKind::Array, signals);
        }
        EngineeringExportFormat::NumpyArchive => {
            return numpy::export_numpy(state, io, &displayed, numpy::NumpyKind::Archive, signals);
        }
        EngineeringExportFormat::Hdf5EngineeringDataset => {
            return hdf5::export_hdf5(state, io, &displayed, signals);
        }
        EngineeringExportFormat::MatlabV5File => {
            return matlab::export_matlab(state, io, &displayed, signals);
        }
        EngineeringExportFormat::SpiceRawBinary => {
            return raw::export_raw(
                state,
                io,
                &displayed,
                rspice_core::io::RawFormat::Binary,
                signals,
            );
        }
        EngineeringExportFormat::SpicePwl => {
            return pwl::export_pwl(state, io, &displayed, choice.trace.as_deref());
        }
        EngineeringExportFormat::SpiceRawAscii => {
            return raw::export_raw(
                state,
                io,
                &displayed,
                rspice_core::io::RawFormat::Ascii,
                signals,
            );
        }
        _ => {}
    }
    // Everything past this point publishes a table of the displayed view, so
    // the format is narrowed once here rather than re-examined by each router.
    let export_format = match export_format {
        EngineeringExportFormat::Csv => TabularExportFormat::Csv,
        EngineeringExportFormat::Tsv => TabularExportFormat::Tsv,
        EngineeringExportFormat::TouchstoneWhereCompatible => {
            TabularExportFormat::TouchstoneWhereCompatible
        }
        EngineeringExportFormat::RSpiceResultBundle
        | EngineeringExportFormat::RSpiceDatasetBundle
        | EngineeringExportFormat::ValueChangeDump
        | EngineeringExportFormat::NumpyArray
        | EngineeringExportFormat::NumpyArchive
        | EngineeringExportFormat::Hdf5EngineeringDataset
        | EngineeringExportFormat::MatlabV5File
        | EngineeringExportFormat::SpiceRawBinary
        | EngineeringExportFormat::SpiceRawAscii
        | EngineeringExportFormat::SpicePwl => {
            unreachable!(
                "native bundle, dump, NumPy, HDF5, MATLAB, rawfile and PWL formats dispatch above"
            )
        }
    };
    // What the reader is looking at comes first, and exactly one view owns
    // that table. Three sheets derive their curve in the viewer rather than
    // reading a retained vector, so routing on the payload alone handed back
    // the transient samples the spectrum was computed from and called it the
    // result.
    if let Some(table) = prepare_displayed_table(state.results_reads(), &displayed) {
        match table {
            Ok((prepared, touchstone_refusal)) => {
                export_prepared_table(state, io, export_format, &prepared, touchstone_refusal);
            }
            // The view owns this export and cannot produce it. Falling through
            // to the waveform router below is how an operating-point export
            // came back holding a transient's event history.
            Err(reason) => state.prompt_warning(reason),
        }
        return None;
    }
    // A view of several analyses is one long-form table of them, every member of a family
    // stating its parameter values, written as its samples are read.
    if displayed.analysis_indices.len() > 1 {
        return match export_format {
            TabularExportFormat::Csv => export_displayed_stack(
                state,
                io,
                &displayed,
                rspice_formats::result_csv::StackDelimiter::Comma,
                signals,
            ),
            TabularExportFormat::Tsv => export_displayed_stack(
                state,
                io,
                &displayed,
                rspice_formats::result_csv::StackDelimiter::Tab,
                signals,
            ),
            TabularExportFormat::TouchstoneWhereCompatible => {
                state.report_failure(TOUCHSTONE_FAILED, ANALYSIS_STACK_TOUCHSTONE_REFUSAL);
                None
            }
        };
    }

    if export_format == TabularExportFormat::TouchstoneWhereCompatible {
        return export_touchstone(state, io, &displayed, signals);
    }
    // Where this process writes the file, a table of the traces is written
    // on a job as its samples are read, so a stored run of any length
    // exports without a column read whole.
    if io.writes_as_it_reads()
        && matches!(
            export_format,
            TabularExportFormat::Csv | TabularExportFormat::Tsv
        )
    {
        return delimited::export_delimited_as_read(state, io, &displayed, export_format, signals);
    }
    let prepared = match prepare_waveform_dataset(state.results_reads(), &displayed, signals) {
        Ok(prepared) => prepared,
        Err(message) => {
            state.prompt_warning(message);
            return None;
        }
    };

    match export_format {
        TabularExportFormat::Csv => export_csv(state, io, &prepared),
        TabularExportFormat::Tsv => export_tsv(state, io, &prepared),
        TabularExportFormat::TouchstoneWhereCompatible => {
            unreachable!("Touchstone dispatches above")
        }
    }
    None
}

struct PreparedTypedResultCsv {
    default_name: &'static str,
    contents: String,
    detail: String,
}

/// The values the displayed sheet shows, as the clipboard takes them: what
/// its TSV data export writes, with the plotted signals. The network matrix
/// copies the one matrix on screen, as its frequency sample shows it.
pub(crate) fn active_sheet_values(state: ResultsReads<'_>) -> Result<String, String> {
    let _waited = state.results.verdicts_waited_for();
    let displayed =
        crate::workbench::documents::result_document::view_context::resolve_displayed_result_view(
            state,
        )?;
    if displayed.viewer == crate::workbench::ResultViewer::NetworkMatrix {
        return crate::workbench::documents::result_document::network_matrix_exact_values(state)
            .ok_or_else(|| "The network matrix has no complete sample to copy yet".to_owned());
    }
    if let Some(table) = prepare_displayed_table(state, &displayed) {
        return sectioned_csv_to_tsv(&table?.0.contents).map_err(|error| error.to_string());
    }
    if displayed.analysis_indices.len() > 1 {
        let members = members::exported_members(state, &displayed, ExportedSignals::Plotted)?;
        let mut bytes = Vec::new();
        rspice_formats::result_csv::write_analysis_stack(
            displayed.dataset_id,
            &stacked(&members),
            rspice_formats::result_csv::StackDelimiter::Tab,
            &mut bytes,
        )
        .map_err(|error| error.to_string())?;
        return String::from_utf8(bytes).map_err(|error| error.to_string());
    }
    let dataset = prepare_waveform_dataset(state, &displayed, ExportedSignals::Plotted)?;
    crate::io::WaveformWriter::new(crate::io::WaveformFormat::Tsv)
        .write_text(&dataset)
        .map_err(|error| error.to_string())
}

/// The one table the displayed view publishes, and the sentence Touchstone
/// refuses that table with.
///
/// `None` means no view owns the export and the waveform payload below
/// answers for it. `Some(Err)` means a view owns it and cannot produce it,
/// which is a refusal rather than a reason to keep looking down the list.
///
/// A view of several analyses owns no sheet table: its long-form stack is
/// written as its samples are read, by [`export_displayed_stack`].
fn prepare_displayed_table(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
) -> Option<Result<(PreparedTypedResultCsv, &'static str), String>> {
    if let Some(derived) = prepare_active_derived_view_csv(state, displayed) {
        return Some(derived.map(|derived| (derived, DERIVED_VIEWER_TOUCHSTONE_REFUSAL)));
    }
    if let Some(sheet) = prepare_active_sheet_csv(state, displayed) {
        return Some(sheet.map(|sheet| (sheet, RESULTS_SHEET_TOUCHSTONE_REFUSAL)));
    }
    if displayed.analysis_indices.len() > 1 {
        return None;
    }
    if let Some(typed) = displayed
        .primary_analysis(state)
        .and_then(prepare_typed_result_csv)
    {
        return Some(Ok((typed, TYPED_RESULT_TOUCHSTONE_REFUSAL)));
    }
    None
}

/// Publish one prepared table, or say why Touchstone cannot carry this one.
fn export_prepared_table(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    format: TabularExportFormat,
    prepared: &PreparedTypedResultCsv,
    touchstone_refusal: &'static str,
) {
    match format {
        TabularExportFormat::Csv => export_typed_result_csv(state, io, prepared),
        TabularExportFormat::Tsv => export_typed_result_tsv(state, io, prepared),
        TabularExportFormat::TouchstoneWhereCompatible => {
            state.report_failure(TOUCHSTONE_FAILED, touchstone_refusal);
        }
    }
}

/// The export a Results sheet owns, if this viewer has one.
///
/// `None` means the viewer has no sheet export and the payload router below
/// it should answer. `Some(Err)` means the sheet owns the export and cannot
/// produce it: the reader is told why rather than handed whatever the router
/// finds attached to the same analysis.
fn prepare_active_sheet_csv(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
) -> Option<Result<PreparedTypedResultCsv, String>> {
    use crate::workbench::ResultViewer;
    use crate::workbench::documents::result_document;

    if displayed.viewer == ResultViewer::NoiseContrib
        && displayed.analyses(state).any(|analysis| {
            matches!(
                analysis.result_payload,
                Some(crate::state::AnalysisResultPayload::Qpnoise { .. })
            )
        })
    {
        return Some(noise_stack::prepare(
            displayed.run(state)?,
            &displayed.analysis_indices,
        ));
    }
    let sheet = match displayed.viewer {
        // The operating point is the one sheet whose refusal has to be
        // stated. Its export needs a successful DC solve, and the payload
        // router underneath it answers for an `OperatingPoint` payload with
        // the execution *contract* rather than the solved point, and for a
        // transient carrying `dc_op` with that transient's event history —
        // both under a menu item the reader pressed on the OP sheet.
        ResultViewer::Op => {
            let Some(analysis) = displayed.primary_analysis(state) else {
                // Nothing is bound to the sheet. A failed solve keeps the
                // payload router's answer, which names the run and carries
                // the engine's own reason. A *successful* result that simply
                // is not an operating point is the case the sheet has to
                // speak for: the router underneath would report on waveform
                // samples, which is not what the reader pressed.
                let selected = state.model.simulation.active_analysis()?;
                if !selected.success || selected.analysis_type == crate::state::AnalysisType::DcOp {
                    return None;
                }
                return Some(Err(format!(
                    "The operating point cannot be exported: analysis '{}' is a {} result, not \
                     a DC operating point.",
                    selected.label,
                    selected.analysis_type.short_label()
                )));
            };
            if !analysis.success {
                return Some(Err(format!(
                    "The operating point cannot be exported: analysis '{}' did not complete \
                     successfully.{}",
                    analysis.label,
                    analysis
                        .error_message
                        .as_deref()
                        .map_or_else(String::new, |error| format!(" {error}"))
                )));
            }
            let Some(sheet) = result_document::export_operating_point_csv(analysis) else {
                // Two refusals, because the export refuses for two reasons and
                // only one of them is about missing evidence. A transient that
                // retained its bias solution has a node DC solution; it is
                // simply not an operating-point result, and saying otherwise
                // sent the reader looking for evidence that was already there.
                return Some(Err(
                    if analysis.analysis_type != crate::state::AnalysisType::DcOp {
                        format!(
                            "The operating point cannot be exported: analysis '{}' is a {} \
                             result, not a DC operating point.",
                            analysis.label,
                            analysis.analysis_type.short_label()
                        )
                    } else {
                        format!(
                            "The operating point cannot be exported: analysis '{}' retains no \
                             node DC solution and no device operating-point report.",
                            analysis.label
                        )
                    },
                ));
            };
            Some(sheet)
        }
        ResultViewer::Optimization => {
            result_document::export_optimization_csv(displayed.primary_analysis(state)?)
        }
        ResultViewer::NoiseContrib => result_document::export_noise_contribution_csv(
            displayed.run(state)?,
            &displayed.analysis_indices,
        ),
        _ => None,
    }?;
    Some(Ok(PreparedTypedResultCsv {
        default_name: sheet.default_name,
        contents: sheet.contents,
        detail: sheet.detail,
    }))
}

/// The exact numbers behind a sheet that derives its own curve.
///
/// The spectrum, the folded eye and the binned distribution exist only in the
/// viewer: nothing retains them, so the payload-driven export below cannot
/// see them and wrote out the source samples instead. A reader who exports
/// from the FFT sheet wants the spectrum, and every value here is the one
/// that was drawn — full `f64`, never the displayed rounding.
///
/// Sheets that plot a retained vector are deliberately absent. Their export
/// already is what they show.
fn prepare_active_derived_view_csv(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
) -> Option<Result<PreparedTypedResultCsv, String>> {
    match displayed.viewer {
        crate::workbench::ResultViewer::Fft => Some(fft_spectrum_csv(state, displayed)),
        crate::workbench::ResultViewer::Hist => Some(histogram_bins_csv(state).ok_or_else(|| {
            "Distribution export is unavailable because the active derived histogram is incomplete"
                .to_owned()
        })),
        crate::workbench::ResultViewer::Eye => Some(eye_measurements_csv(state).ok_or_else(|| {
            "Eye export is unavailable because the active derived eye diagram is incomplete"
                .to_owned()
        })),
        _ => None,
    }
}

fn fft_spectrum_csv(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
) -> Result<PreparedTypedResultCsv, String> {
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
    let contents = rspice_formats::result_csv::encode_spectrum_csv(source, data);
    Ok(PreparedTypedResultCsv {
        default_name: "rspice-spectrum.csv",
        detail: format!("{} spectrum points", data.points.len()),
        contents,
    })
}

fn histogram_bins_csv(state: ResultsReads<'_>) -> Option<PreparedTypedResultCsv> {
    let histogram = crate::workbench::documents::result_document::active_histogram(state)?;
    let display = crate::workbench::documents::result_document::active_histogram_display(state)?;
    if histogram.bins.is_empty() {
        return None;
    }
    let contents = rspice_formats::result_csv::encode_histogram_csv(&histogram, &display);
    Some(PreparedTypedResultCsv {
        default_name: "rspice-distribution.csv",
        detail: format!("{} distribution ({})", histogram.name, display.mode.label()),
        contents,
    })
}

fn eye_measurements_csv(state: ResultsReads<'_>) -> Option<PreparedTypedResultCsv> {
    let eye = &state.analysis.eye_diagram_state;
    if eye.data.traces.is_empty() {
        return None;
    }
    let m = &eye.measurements;
    // An exported eye measurement is quoted against a bit period, and where
    // that period came from is part of the measurement: a rate the reader
    // stated and one recovered from six edges are different claims.
    let unit_interval_source = match eye.timebase_provenance() {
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
    };
    let signal = crate::workbench::documents::result_document::folded_eye_signal(state);
    let contents = rspice_formats::result_csv::encode_eye_measurements_csv(
        (&signal.name, &signal.unit),
        eye.data.traces.len(),
        eye.data.ui_count,
        &unit_interval_source,
        m,
        eye.settings().opening_ber,
    );
    Some(PreparedTypedResultCsv {
        default_name: "rspice-eye.csv",
        detail: format!("{} eye acquisitions", eye.data.traces.len()),
        contents,
    })
}

fn export_typed_result_csv(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    prepared: &PreparedTypedResultCsv,
) {
    publish_result_text(
        state,
        io,
        "CSV",
        "csv",
        prepared.default_name,
        &prepared.contents,
        &prepared.detail,
    );
}

fn export_typed_result_tsv(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    prepared: &PreparedTypedResultCsv,
) {
    let contents = match sectioned_csv_to_tsv(&prepared.contents) {
        Ok(contents) => contents,
        Err(error) => {
            state.report_failure("TSV export failed", error.to_string());
            return;
        }
    };
    let stem = prepared
        .default_name
        .strip_suffix(".csv")
        .unwrap_or(prepared.default_name);
    publish_result_text(
        state,
        io,
        "TSV",
        "tsv",
        &format!("{stem}.tsv"),
        &contents,
        &prepared.detail,
    );
}

/// Ask for a destination, write the text there, and tell the reader what they
/// now have.
///
/// CSV and TSV differ in the delimiter, the extension and the label they are
/// reported under. Nothing else about publishing a table of text differs, so
/// the dialog, the observed compare-and-exchange write and both completion
/// messages are stated once here.
pub(crate) fn publish_result_text(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    label: &str,
    extension: &str,
    default_name: &str,
    contents: &str,
    detail: &str,
) {
    let title = format!("Export Result {label}");
    let filter_name = format!("{label} Files");
    let (path, export) = match io.show_save_dialog(SaveDialogConfig {
        title: &title,
        default_name,
        filter_name: &filter_name,
        filter_extensions: &[extension],
    }) {
        Ok(Some(mut path)) => {
            crate::io::file_exchange::ensure_file_extension(&mut path, extension);
            let export = io
                .observe_destination(&path)
                .and_then(|destination| io.write_text_file_observed(&destination, contents));
            (path, export)
        }
        Ok(None) => return,
        Err(error) => (std::path::PathBuf::new(), Err(error)),
    };
    match export {
        Ok(()) => {
            note_result_export_success(
                state,
                crate::workbench::workflows::export_workflow::export_completion_message(
                    label,
                    &path,
                    Some(detail.to_owned()),
                    io,
                ),
            );
        }
        Err(error) => {
            state.report_failure(format!("{label} export failed"), error.to_string());
        }
    }
}

/// Why a native bundle cannot carry an analysis of `displayed`, if one is of
/// a kind it does not hold.
fn native_domain_refusal(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
    kind: rspice_formats::native_bundle::NativeBundleKind,
) -> Option<String> {
    displayed
        .analyses(state)
        .find(|analysis| {
            rspice_formats::native_bundle::result::native_domain(analysis.analysis_type).is_none()
        })
        .map(|other| {
            format!(
                "{} export carries transient, AC and DC sweep results; it cannot carry the \
                 active {} analysis.",
                kind.display_name(),
                other.analysis_type.short_label(),
            )
        })
}

fn export_native_result_bundle(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
    kind: rspice_formats::native_bundle::NativeBundleKind,
    signals: ExportedSignals,
) -> Option<ResultExportJob> {
    use rspice_formats::native_bundle::result::{check_native_bundle, write_native_bundle};

    if let Some(refusal) = native_domain_refusal(state.results_reads(), displayed, kind) {
        state.prompt_warning(refusal);
        return None;
    }
    let members = match members::exported_members(state.results_reads(), displayed, signals) {
        Ok(members) => members,
        Err(message) => {
            state.prompt_warning(message);
            return None;
        }
    };
    // A refused export never asks the reader for a destination it cannot fill.
    if let Err(error) = check_native_bundle(&members::export_members(&members)) {
        state.report_failure(
            format!("{} export failed", kind.display_name()),
            error.to_string(),
        );
        return None;
    }
    let samples = members::read_samples(&members);
    let owned = members::OwnedMembers::of(&members);
    let extension = kind.extension();
    members::publish_export(
        state,
        io,
        members::ExportFile {
            label: kind.display_name(),
            title: match kind {
                rspice_formats::native_bundle::NativeBundleKind::Result => {
                    "Export RSpice Result Bundle"
                }
                rspice_formats::native_bundle::NativeBundleKind::Dataset => {
                    "Export RSpice Dataset Bundle"
                }
            },
            default_name: format!("waveforms.{extension}"),
            filter_name: kind.display_name(),
            extension,
            mime_type: kind.media_type(),
            text: false,
        },
        samples,
        move |out| {
            write_native_bundle(kind, &owned.members(), out)
                .map(|facts| {
                    if facts.members > 1 {
                        format!(
                            "{} members, each a dataset naming its parameter values; the first \
                             {} signals, {} points",
                            facts.members, facts.signals, facts.points
                        )
                    } else {
                        format!("{} signals, {} points", facts.signals, facts.points)
                    }
                })
                .map_err(|error| error.to_string())
        },
    )
}

fn export_csv(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    dataset: &crate::io::WaveformDataset,
) {
    match io.show_save_dialog(SaveDialogConfig {
        title: "Export Waveform CSV",
        default_name: "waveforms.csv",
        filter_name: "CSV Files",
        filter_extensions: &["csv"],
    }) {
        Ok(Some(mut path)) => {
            crate::io::file_exchange::ensure_file_extension(&mut path, "csv");

            let export = io
                .observe_destination(&path)
                .and_then(|destination| io.write_waveform_csv_observed(dataset, &destination));
            match export {
                Ok(()) => {
                    let detail = format!(
                        "{} signals, {} points",
                        dataset.signal_count(),
                        dataset.point_count()
                    );
                    note_result_export_success(
                        state,
                        crate::workbench::workflows::export_workflow::export_completion_message(
                            "CSV",
                            &path,
                            Some(detail),
                            io,
                        ),
                    );
                }
                Err(e) => {
                    state.report_failure("CSV export failed", e.to_string());
                }
            }
        }
        Ok(None) => {
            // User cancelled - no message needed
        }
        Err(e) => {
            state.report_failure("CSV export failed", e.to_string());
        }
    }
}

fn export_tsv(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    dataset: &crate::io::WaveformDataset,
) {
    let contents =
        match crate::io::WaveformWriter::new(crate::io::WaveformFormat::Tsv).write_text(dataset) {
            Ok(contents) => contents,
            Err(error) => {
                state.report_failure("TSV export failed", error.to_string());
                return;
            }
        };
    match io.show_save_dialog(SaveDialogConfig {
        title: "Export Waveform TSV",
        default_name: "waveforms.tsv",
        filter_name: "TSV Files",
        filter_extensions: &["tsv"],
    }) {
        Ok(Some(mut path)) => {
            crate::io::file_exchange::ensure_file_extension(&mut path, "tsv");
            let export = io
                .observe_destination(&path)
                .and_then(|destination| io.write_text_file_observed(&destination, &contents));
            match export {
                Ok(()) => {
                    let detail = format!(
                        "{} signals, {} points",
                        dataset.signal_count(),
                        dataset.point_count()
                    );
                    note_result_export_success(
                        state,
                        crate::workbench::workflows::export_workflow::export_completion_message(
                            "TSV",
                            &path,
                            Some(detail),
                            io,
                        ),
                    );
                }
                Err(error) => {
                    state.report_failure("TSV export failed", error.to_string());
                }
            }
        }
        Ok(None) => {}
        Err(error) => {
            state.report_failure("TSV export failed", error.to_string());
        }
    }
}

/// Touchstone of the displayed network, written on a job once the reader chooses where: its port
/// count is read from the signals' names on the frame, and the network itself off it.
///
/// The file keeps the name the reader typed: a `.ts` file holds version 2, which states each
/// port's reference; an `.sNp` file for this many ports holds version 1, which every reader of
/// that name expects, when the network fits it (one reference for every port), and version 2
/// otherwise, which that name may also hold. A name with neither gains the `.sNp` of the network.
fn export_touchstone(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
    signals: ExportedSignals,
) -> Option<ResultExportJob> {
    let member = match displayed_member(state.results_reads(), displayed, signals) {
        Ok(member) => member,
        Err(message) => {
            state.prompt_warning(message);
            return None;
        }
    };
    // An incompatible result never asks the reader for a destination it cannot publish, and its
    // refusal is the failed export's, as the writer's own refusals are.
    let ports = match touchstone_ports(&member) {
        Ok(ports) => ports,
        Err(reason) => {
            state.report_failure(TOUCHSTONE_FAILED, reason);
            return None;
        }
    };
    // A term at another sideband has no row in the file, which holds one frequency per point.
    let other_sidebands = member.1.iter().any(|waveform| {
        rspice_results::network_matrix::reads_another_sideband(
            waveform
                .complex
                .as_ref()
                .map_or(waveform.name.as_str(), |complex| {
                    complex.source_name.as_str()
                }),
        )
    });
    let chosen = [member];
    let samples = members::read_samples(&chosen);
    let owned = members::OwnedMembers::of(&chosen);
    let network_extension = format!("s{ports}p");
    let file = members::ExportFile {
        label: "Touchstone",
        title: "Export Touchstone",
        default_name: format!("waveforms.{network_extension}"),
        filter_name: "Touchstone Files",
        extension: "ts",
        mime_type: "text/plain",
        text: true,
    };
    let mut version_two = false;
    let destination = members::choose_destination(
        state,
        io,
        &file,
        &[network_extension.as_str(), "ts"],
        |path| {
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase);
            match extension.as_deref() {
                Some("ts") => version_two = true,
                Some(extension) if extension == network_extension => {}
                _ => {
                    crate::io::file_exchange::ensure_file_extension(path, &network_extension);
                }
            }
        },
    )?;
    members::write_export(state, io, &file, destination, samples, move |out| {
        let members = owned.members();
        let member = &members[0];
        let text = touchstone_text(member.analysis, &member.waveforms, version_two)?;
        std::io::Write::write_all(out, text.as_bytes()).map_err(|error| error.to_string())?;
        let detail = text_detail(ports, &text);
        Ok(if other_sidebands {
            format!("{detail}; {OTHER_SIDEBANDS_CLAUSE}")
        } else {
            detail
        })
    })
}

/// The port count of the network `member` holds, read off its signals' names, or why a
/// Touchstone file cannot hold it: every reason, the noise it would carry among them, is the
/// signals' own, so it is known before the reader is asked where to write.
fn touchstone_ports(member: &members::Member<'_>) -> Result<usize, String> {
    let names = member
        .1
        .iter()
        .flat_map(|waveform| match &waveform.complex {
            Some(complex) => vec![
                format!("Re({})", complex.source_name),
                format!("Im({})", complex.source_name),
            ],
            None => vec![waveform.name.clone()],
        })
        .collect::<Vec<_>>();
    let quasi_periodic = member.0.analysis_type == crate::state::AnalysisType::Qpsp;
    let mixed_mode = member.1.iter().any(|waveform| {
        waveform
            .complex
            .as_ref()
            .and_then(|complex| {
                rspice_results::network_matrix::trace_identity(&complex.source_name)
            })
            .is_some_and(|identity| !identity.physical_ports)
    });
    let Some(ports) =
        crate::io::WaveformWriter::touchstone_ports_named(names.iter().map(String::as_str))
    else {
        let reason = if quasi_periodic && mixed_mode {
            MIXED_MODE_TOUCHSTONE_REFUSAL
        } else if quasi_periodic {
            QPSP_TOUCHSTONE_REFUSAL
        } else {
            NO_MATRIX_TOUCHSTONE_REFUSAL
        };
        return Err(reason.to_owned());
    };
    touchstone_text(member.0, &member.1, true)?;
    Ok(ports)
}

/// The Touchstone text of `waveforms`: version 2 when `version_two` or when the network does not
/// fit version 1, version 1 otherwise.
fn touchstone_text(
    analysis: &rspice_results::analysis_result::AnalysisResult<crate::state::RetainedTrace>,
    waveforms: &[&crate::state::RetainedTrace],
    version_two: bool,
) -> Result<TouchstoneText, String> {
    // A reason that already names Touchstone is said alone; any other says what did not fit.
    let incompatible = |error: &dyn std::fmt::Display| {
        let error = error.to_string();
        if error.starts_with("Touchstone") {
            error
        } else {
            format!("The active result does not fit a Touchstone file: {error}")
        }
    };
    let mut dataset = prepare_single_analysis_dataset(analysis, waveforms, true)
        .map_err(|error| incompatible(&error))?;
    let write = |dataset: &crate::io::WaveformDataset| {
        crate::io::WaveformWriter::new(crate::io::WaveformFormat::Touchstone).write_text(dataset)
    };
    dataset
        .metadata
        .insert("touchstone_version".to_owned(), "2".to_owned());
    let mut contents = write(&dataset).map_err(|error| incompatible(&error))?;
    if !version_two {
        dataset
            .metadata
            .insert("touchstone_version".to_owned(), "1".to_owned());
        if let Ok(version_one) = write(&dataset) {
            contents = version_one;
        }
    }
    Ok(TouchstoneText {
        contents,
        signals: dataset.signal_count(),
        points: dataset.point_count(),
    })
}

/// A Touchstone file's text, and what its completion line says it holds.
struct TouchstoneText {
    contents: String,
    signals: usize,
    points: usize,
}

impl std::ops::Deref for TouchstoneText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.contents
    }
}

fn text_detail(ports: usize, text: &TouchstoneText) -> String {
    format!(
        "{ports}-port matrix, {} signals, {} points",
        text.signals, text.points
    )
}

/// The traces an export of this analysis carries.
///
/// One population for every export route. The dataset's own `visible` flag is
/// the default, and the reader's per-trace override for this analysis wins
/// over it — that override is what the legend chips and the navigator's
/// check-marks write, so an export that ignores it does not export what is on
/// the sheet. It was ignored twice over: the long-form route read the raw
/// dataset flag, and the single-analysis route read neither, so hiding a
/// trace changed the file only when the viewer happened to be showing two
/// analyses or more.
///
/// Every signal the analysis retains, when the export form says so: a trace
/// off the plot is still a retained result.
fn exported_waveforms<'a>(
    state: ResultsReads<'_>,
    dataset_id: crate::product::DatasetId,
    analysis: &'a crate::state::AnalysisResult,
    signals: ExportedSignals,
) -> Vec<&'a crate::state::RetainedTrace> {
    use crate::workbench::documents::result_document::AnalysisPresentationKey;
    use rspice_results::result_presentation::SourceWaveformPresentationKey;

    let analysis_key = AnalysisPresentationKey::new(dataset_id, analysis);
    analysis
        .waveforms
        .iter()
        .filter(|waveform| {
            signals == ExportedSignals::All
                || state.results.session.waveform_visibility(
                    &SourceWaveformPresentationKey::new(analysis_key, &waveform.name),
                    waveform.visible,
                )
        })
        .collect()
}

/// The event nodes a transient retains, digital then real: the nets its
/// lanes draw.
fn event_nodes(analysis: &crate::state::AnalysisResult) -> Vec<&str> {
    match analysis.result_payload.as_ref() {
        Some(crate::state::AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            ..
        }) => digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .chain(real_traces.iter().map(|trace| trace.node_name.as_str()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Why a dataset offers the displayed view no analysis at all.
///
/// Viewer compatibility excludes an unsuccessful solve, so a run that failed
/// resolves to an empty view — and every route above this one then declines
/// in turn until the last of them reports "no waveform samples", which is
/// true and says nothing. A reader who pressed Export on the operating-point
/// sheet of a run that did not converge is told that, and told the engine's
/// own reason with it.
fn failed_run_refusal(run: &crate::state::SimulationRun) -> Option<String> {
    if run.analyses.is_empty() || run.analyses.iter().any(|analysis| analysis.success) {
        return None;
    }
    let detail = run
        .analyses
        .iter()
        .find_map(|analysis| analysis.error_message.as_deref());
    Some(format!(
        "The displayed result cannot be exported: no analysis in '{}' completed successfully.{}",
        run.label,
        detail.map_or_else(String::new, |error| format!(" {error}"))
    ))
}

fn prepare_waveform_dataset(
    state: ResultsReads<'_>,
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
    signals: ExportedSignals,
) -> Result<crate::io::WaveformDataset, String> {
    let (analysis, waveforms) = displayed_member(state, displayed, signals)?;
    prepare_single_analysis_dataset(analysis, &waveforms, false).map_err(|error| error.to_string())
}

/// The displayed view's one analysis and the traces of it an export writes, or why there is
/// nothing to write.
fn displayed_member<'a>(
    state: ResultsReads<'a>,
    displayed: &'a crate::workbench::documents::result_document::view_context::ResolvedResultView,
    signals: ExportedSignals,
) -> Result<members::Member<'a>, String> {
    if displayed.analysis_indices.is_empty() {
        return Err(displayed
            .run(state)
            .and_then(failed_run_refusal)
            .unwrap_or_else(|| NO_SAMPLES_MESSAGE.to_owned()));
    }
    let analysis = displayed
        .primary_analysis(state)
        .ok_or_else(|| NO_ACTIVE_ANALYSIS_MESSAGE.to_string())?;
    let waveforms = exported_waveforms(state, displayed.dataset_id, analysis, signals);
    if waveforms.is_empty() && !analysis.waveforms.is_empty() {
        return Err(ALL_TRACES_HIDDEN_MESSAGE.to_owned());
    }
    Ok((analysis, waveforms))
}

/// The displayed analyses as the long-form table takes them.
fn stacked<'a>(
    members: &'a [members::Member<'a>],
) -> Vec<rspice_formats::result_csv::StackAnalysis<'a, crate::state::RetainedTrace>> {
    members
        .iter()
        .map(
            |(analysis, waveforms)| rspice_formats::result_csv::StackAnalysis {
                analysis,
                waveforms: waveforms.clone(),
            },
        )
        .collect()
}

/// The analyses the long-form table of `displayed` writes, each with its
/// exported traces, or why the table cannot be written.
fn stack_members<'a>(
    state: ResultsReads<'a>,
    displayed: &'a crate::workbench::documents::result_document::view_context::ResolvedResultView,
    signals: ExportedSignals,
) -> Result<Vec<members::Member<'a>>, String> {
    let members = members::exported_members(state, displayed, signals)?;
    rspice_formats::result_csv::check_analysis_stack(&stacked(&members))
        .map_err(|error| error.to_string())?;
    Ok(members)
}

/// Long-form export for a viewer that is displaying more than one analysis.
/// Each row carries its immutable dataset and run-local analysis identity, and
/// a member of a family its parameter values, so different coordinate grids
/// and trace counts remain exact without padding, truncation, or an invented
/// shared axis. Written as its samples are read, on a job where this process
/// writes the file.
fn export_displayed_stack(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &crate::workbench::documents::result_document::view_context::ResolvedResultView,
    delimiter: rspice_formats::result_csv::StackDelimiter,
    signals: ExportedSignals,
) -> Option<ResultExportJob> {
    use rspice_formats::result_csv::{StackDelimiter, write_analysis_stack};

    // A refused export never asks the reader for a destination it cannot fill.
    let members = match stack_members(state.results_reads(), displayed, signals) {
        Ok(members) => members,
        Err(refusal) => {
            state.prompt_warning(refusal);
            return None;
        }
    };
    let samples = members::read_samples(&members);
    let owned = members::OwnedMembers::of(&members);
    let dataset_id = displayed.dataset_id;
    let (label, extension, title, filter_name, mime_type) = match delimiter {
        StackDelimiter::Comma => (
            "CSV",
            "csv",
            "Export Waveform CSV",
            "CSV Files",
            "text/csv;charset=utf-8",
        ),
        StackDelimiter::Tab => (
            "TSV",
            "tsv",
            "Export Waveform TSV",
            "TSV Files",
            "text/tab-separated-values;charset=utf-8",
        ),
    };
    members::publish_export(
        state,
        io,
        members::ExportFile {
            label,
            title,
            default_name: format!("rspice-displayed-results.{extension}"),
            filter_name,
            extension,
            mime_type,
            text: true,
        },
        samples,
        move |out| {
            let members = owned.members();
            let stacked = members
                .iter()
                .map(|member| rspice_formats::result_csv::StackAnalysis {
                    analysis: member.analysis,
                    waveforms: member.waveforms.clone(),
                })
                .collect::<Vec<_>>();
            write_analysis_stack(dataset_id, &stacked, delimiter, out)
                .map(|facts| {
                    let mut detail = format!(
                        "{} visible traces, {} exported samples",
                        facts.traces, facts.rows
                    );
                    if !facts.parameters.is_empty() {
                        detail.push_str(&format!(
                            "; each member's {} in a column of its own",
                            facts.parameters.join(", ")
                        ));
                    }
                    detail
                })
                .map_err(|error| error.to_string())
        },
    )
}

#[cfg(test)]
mod tests;
