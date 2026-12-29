//! The displayed analysis's waveform table as CSV or TSV, written on a job as its samples are
//! read.
//!
//! The bytes are [`rspice_formats::waveform_io::result::write_delimited_waveforms`]', the table
//! the dataset writer makes of the same traces, byte for byte, written a chunk of rows at a time,
//! so a run kept in a results store exports whatever its length and no column is read whole. A
//! browser download takes the table the dataset writer makes.

use super::job::ResultExportJob;
use super::members::{ExportFile, OwnedMembers, publish_members};
use super::{ExportedSignals, TabularExportFormat, displayed_member, signals_and_points};
use crate::workbench::documents::result_document::ResultsParts;
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::workflows::export_workflow::ExportWorkflowIo;

use rspice_formats::waveform_io::result::{
    DelimitedExportError, check_delimited_waveforms, write_delimited_waveforms,
};

/// Start writing the displayed analysis's table as `format` says, once the reader picks where
/// it goes: refused, as the dataset export refuses it, before the picker opens when it cannot
/// be written.
pub(super) fn export_delimited_as_read(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    displayed: &ResolvedResultView,
    format: TabularExportFormat,
    signals: ExportedSignals,
) -> Option<ResultExportJob> {
    let (label, extension, title, filter_name, mime_type, delimiter) = match format {
        TabularExportFormat::Csv => (
            "CSV",
            "csv",
            "Export Waveform CSV",
            "CSV Files",
            "text/csv;charset=utf-8",
            ',',
        ),
        TabularExportFormat::Tsv => (
            "TSV",
            "tsv",
            "Export Waveform TSV",
            "TSV Files",
            "text/tab-separated-values;charset=utf-8",
            '\t',
        ),
        TabularExportFormat::TouchstoneWhereCompatible => {
            unreachable!("Touchstone is written from its dataset")
        }
    };
    let member = match displayed_member(state.results_reads(), displayed, signals) {
        Ok(member) => member,
        Err(refusal) => {
            state.prompt_warning(refusal);
            return None;
        }
    };
    match check_delimited_waveforms(member.analysis, &member.waveforms()) {
        Ok(()) => {}
        Err(DelimitedExportError::Projection(error)) => {
            state.prompt_warning(error.to_string());
            return None;
        }
        Err(error) => {
            state.report_failure(format!("{label} export failed"), error.to_string());
            return None;
        }
    }
    let owned = OwnedMembers::of(&member.into());
    publish_members(
        state,
        io,
        ExportFile {
            label,
            title,
            default_name: format!("waveforms.{extension}"),
            filter_name,
            extension,
            mime_type,
            text: true,
        },
        owned,
        move |members, out| {
            write_delimited_waveforms(members[0].analysis, &members[0].waveforms, delimiter, out)
                .map(|table| signals_and_points(table.signals, table.points))
                .map_err(|error| error.to_string())
        },
    )
}
