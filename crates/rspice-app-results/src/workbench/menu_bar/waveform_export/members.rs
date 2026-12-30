//! The analyses an export writes, fixed for the job that writes them, and where it writes them.
//!
//! An export of the displayed result writes the one analysis the form chose, or every displayed
//! one: each member of a `.step` sweep or Monte Carlo study, in strip order. What it writes is
//! decided on the frame the reader chooses Export, checked there without reading a sample, and
//! handed to the job as each analysis, its traces by their place in it and what its calculated
//! curves are evaluated from.

use std::io::Write;
use std::sync::atomic::AtomicBool;

use super::job::{ExportWork, ResultExportJob, start_export_job};
use super::{
    ALL_TRACES_HIDDEN_MESSAGE, Exported, NO_ACTIVE_ANALYSIS_MESSAGE, NO_SAMPLES_MESSAGE,
    exported_waveforms, note_result_export_success,
};
use crate::product::DatasetId;
use crate::state::{AnalysisResult, RetainedTrace};
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, CalculatedCurve, ResultsParts, ResultsReads, expression_outline,
    plotted_expressions,
};
use crate::workbench::workflows::export_workflow::{
    ExportWorkflowIo, ObservedExportDestination, SaveDialogConfig, export_completion_message,
};
use rspice_formats::waveform_io::result::ExportMember;

/// One analysis an export writes: the signals of it, and the calculated curves on its plot
/// after them.
pub(super) struct Member<'a> {
    pub analysis: &'a AnalysisResult,
    pub signals: Vec<&'a RetainedTrace>,
    /// Each calculated curve by name, unit and axis, its samples not yet evaluated, with the
    /// curve itself.
    calculated: Vec<(RetainedTrace, CalculatedCurve)>,
    /// The part of its coordinate the export writes; `None` for all of it.
    range: Option<(f64, f64)>,
}

impl<'a> Member<'a> {
    /// What the export writes of `analysis`: the signals `signals` says, and the calculated
    /// curves plotted whichever it says, since a curve on the plot is not among those retained.
    pub(super) fn of(
        reads: ResultsReads<'_>,
        dataset: DatasetId,
        analysis: &'a AnalysisResult,
        exported: Exported,
    ) -> Result<Self, String> {
        let key = AnalysisPresentationKey::new(dataset, analysis);
        Ok(Self {
            analysis,
            signals: exported_waveforms(reads, dataset, analysis, exported),
            calculated: plotted_expressions(reads, key)
                .map(|expression| {
                    Ok((
                        expression_outline(reads, dataset, analysis, expression),
                        CalculatedCurve::of(reads, analysis, expression)?,
                    ))
                })
                .collect::<Result<_, String>>()?,
            range: exported.range.of(reads, key),
        })
    }

    /// `signals` of `analysis`, and nothing beside them.
    pub(super) const fn chosen(
        analysis: &'a AnalysisResult,
        signals: Vec<&'a RetainedTrace>,
    ) -> Self {
        Self {
            analysis,
            signals,
            calculated: Vec::new(),
            range: None,
        }
    }

    /// Every curve the export writes of the analysis.
    pub(super) fn waveforms(&self) -> Vec<&RetainedTrace> {
        self.signals
            .iter()
            .copied()
            .chain(self.calculated.iter().map(|(outline, _)| outline))
            .collect()
    }

    /// The same analysis without its calculated curves, for a file with no place for them, and
    /// whether it has any.
    pub(super) fn signals_alone(self) -> (Self, bool) {
        let left_out = !self.calculated.is_empty();
        let signals = Self {
            calculated: Vec::new(),
            ..self
        };
        (signals, left_out)
    }

    fn is_empty(&self) -> bool {
        self.signals.is_empty() && self.calculated.is_empty()
    }
}

/// The analyses an export writes, and the labels of the displayed ones it leaves out because
/// nothing of them is to be written.
pub(super) struct Members<'a> {
    list: Vec<Member<'a>>,
    left_out: Vec<String>,
}

impl<'a> From<Member<'a>> for Members<'a> {
    fn from(member: Member<'a>) -> Self {
        vec![member].into()
    }
}

impl<'a> From<Vec<Member<'a>>> for Members<'a> {
    fn from(list: Vec<Member<'a>>) -> Self {
        Self {
            list,
            left_out: Vec::new(),
        }
    }
}

impl<'a> std::ops::Deref for Members<'a> {
    type Target = [Member<'a>];

    fn deref(&self) -> &Self::Target {
        &self.list
    }
}

/// The displayed analyses the export writes. One with nothing to write is left out and named
/// when the file is written; a view of nothing but those is refused, saying why.
pub(super) fn exported_members<'a>(
    reads: ResultsReads<'a>,
    displayed: &'a ResolvedResultView,
    exported: Exported,
) -> Result<Members<'a>, String> {
    let mut list = Vec::with_capacity(displayed.analysis_indices.len());
    let mut left_out = Vec::new();
    let mut hidden = false;
    for analysis in displayed.analyses(reads) {
        let member = Member::of(reads, displayed.dataset_id, analysis, exported)?;
        if member.is_empty() {
            hidden |= !analysis.waveforms.is_empty();
            left_out.push(analysis.label.clone());
        } else {
            list.push(member);
        }
    }
    if list.is_empty() {
        return Err(if hidden {
            ALL_TRACES_HIDDEN_MESSAGE
        } else if left_out.is_empty() {
            NO_ACTIVE_ANALYSIS_MESSAGE
        } else {
            NO_SAMPLES_MESSAGE
        }
        .to_owned());
    }
    Ok(Members { list, left_out })
}

/// The members as the writers take them.
pub(super) fn export_members<'a>(
    members: &'a [Member<'a>],
) -> Vec<ExportMember<'a, RetainedTrace>> {
    members
        .iter()
        .map(|member| ExportMember::new(member.analysis, member.waveforms()))
        .collect()
}

/// What an export writes, fixed for its job: each analysis, its traces by their place in it,
/// and what its calculated curves are evaluated from.
#[derive(Debug, Clone)]
pub(super) struct OwnedMembers {
    members: Vec<OwnedMember<CalculatedCurve>>,
    left_out: Vec<String>,
    samples: u64,
}

#[derive(Debug, Clone)]
struct OwnedMember<C> {
    analysis: AnalysisResult,
    signals: Vec<usize>,
    calculated: Vec<C>,
    range: Option<(f64, f64)>,
}

impl OwnedMembers {
    pub(super) fn of(members: &Members<'_>) -> Self {
        Self {
            members: members
                .iter()
                .map(|member| OwnedMember {
                    analysis: member.analysis.clone(),
                    signals: member
                        .analysis
                        .waveforms
                        .iter()
                        .enumerate()
                        .filter(|(_, waveform)| {
                            member
                                .signals
                                .iter()
                                .any(|chosen| std::ptr::eq(*chosen, *waveform))
                        })
                        .map(|(index, _)| index)
                        .collect(),
                    calculated: member
                        .calculated
                        .iter()
                        .map(|(_, curve)| curve.clone())
                        .collect(),
                    range: member.range,
                })
                .collect(),
            left_out: members.left_out.clone(),
            samples: read_samples(members),
        }
    }

    /// The samples the export reads, which its progress is the share of.
    pub(super) const fn samples(&self) -> u64 {
        self.samples
    }

    /// Evaluate the calculated curves, reading what they read, or say which has no samples.
    pub(super) fn evaluate(self, stop: &AtomicBool) -> Result<EvaluatedMembers, String> {
        let members = self
            .members
            .into_iter()
            .map(|member| {
                let mut calculated = member
                    .calculated
                    .iter()
                    .map(|curve| curve.evaluate(stop))
                    .collect::<Result<Vec<_>, String>>()?;
                let mut analysis = member.analysis;
                if let Some(range) = member.range {
                    super::range::keep_within(&mut analysis, &mut calculated, range)?;
                }
                Ok(OwnedMember {
                    calculated,
                    analysis,
                    signals: member.signals,
                    range: None,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(EvaluatedMembers {
            members,
            left_out: self.left_out,
        })
    }
}

/// What an export writes, every calculated curve of it evaluated.
#[derive(Debug)]
pub(super) struct EvaluatedMembers {
    members: Vec<OwnedMember<RetainedTrace>>,
    left_out: Vec<String>,
}

impl EvaluatedMembers {
    /// The members as the writers take them.
    pub(super) fn members(&self) -> Vec<ExportMember<'_, RetainedTrace>> {
        self.members
            .iter()
            .map(|member| {
                ExportMember::new(
                    &member.analysis,
                    member
                        .signals
                        .iter()
                        .map(|&index| &member.analysis.waveforms[index])
                        .chain(&member.calculated)
                        .collect(),
                )
            })
            .collect()
    }

    /// `detail`, what the written file holds, and which displayed analyses it does not.
    pub(super) fn completion(&self, detail: String) -> String {
        match self.left_out.as_slice() {
            [] => detail,
            [one] => format!("{detail}; '{one}' is not in it, since nothing of it is plotted"),
            several => format!(
                "{detail}; '{}' are not in it, since nothing of them is plotted",
                several.join("', '")
            ),
        }
    }
}

/// The samples an export of `members` reads, which its progress is the share of: each member's
/// coordinate once and each curve once, a complex one as its two components.
fn read_samples(members: &[Member<'_>]) -> u64 {
    members
        .iter()
        .map(|member| {
            let waveforms = member.waveforms();
            let rows = waveforms.first().map_or(0, |waveform| waveform.x.len()) as u64;
            let values = waveforms.iter().fold(1_u64, |values, waveform| {
                values + if waveform.complex.is_some() { 2 } else { 1 }
            });
            rows.saturating_mul(values)
        })
        .fold(0_u64, u64::saturating_add)
}

/// What the save picker asks for an export's file, and what the file is.
pub(super) struct ExportFile {
    /// The format, as the completion line and a failure name it.
    pub label: &'static str,
    pub title: &'static str,
    pub default_name: String,
    pub filter_name: &'static str,
    /// The extension [`publish_export`]'s picker offers and the chosen path is given.
    pub extension: &'static str,
    pub mime_type: &'static str,
    /// The file is text: a browser download takes it as such.
    pub text: bool,
}

/// Ask where `file` goes, then write `members` to it with `write`, their calculated curves
/// evaluated first, as [`publish_export`] does.
pub(super) fn publish_members(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    file: ExportFile,
    members: OwnedMembers,
    write: impl FnOnce(&[ExportMember<'_, RetainedTrace>], &mut dyn Write) -> Result<String, String>
    + Send
    + 'static,
) -> Option<ResultExportJob> {
    publish_export(state, io, file, members.samples(), move |out, stop| {
        let members = members.evaluate(stop)?;
        write(&members.members(), out).map(|detail| members.completion(detail))
    })
}

/// Ask where `file` goes, then write it with `write`, which returns what it holds in the words
/// the completion line quotes: on a Results job as its samples are read where this process
/// writes the file, the job returned; into the bytes a browser downloads otherwise.
pub(super) fn publish_export(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    file: ExportFile,
    work: impl Into<ExportWork>,
    write: impl FnOnce(&mut dyn Write, &AtomicBool) -> Result<String, String> + Send + 'static,
) -> Option<ResultExportJob> {
    let destination = choose_destination(
        state,
        io,
        &file,
        &[file.extension],
        |path: &mut std::path::PathBuf| {
            crate::io::file_exchange::ensure_file_extension(path, file.extension);
        },
    )?;
    write_export(state, io, &file, destination, work, write)
}

/// Ask where `file` goes, offering `extensions`, with `settle` giving the chosen path the name
/// the file is written under. `None` when the reader cancels, or the destination cannot be
/// written, which is said.
pub(super) fn choose_destination(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    file: &ExportFile,
    extensions: &[&str],
    settle: impl FnOnce(&mut std::path::PathBuf),
) -> Option<ObservedExportDestination> {
    let destination = match io.show_save_dialog(SaveDialogConfig {
        title: file.title,
        default_name: &file.default_name,
        filter_name: file.filter_name,
        filter_extensions: extensions,
    }) {
        Ok(Some(mut path)) => {
            settle(&mut path);
            io.observe_destination(&path)
        }
        Ok(None) => return None,
        Err(error) => Err(error),
    };
    destination
        .map_err(|error| state.report_failure(format!("{} export failed", file.label), error))
        .ok()
}

/// Write `file` to `destination` with `write`, as [`publish_export`] does once it is chosen.
pub(super) fn write_export(
    state: &mut ResultsParts<'_>,
    io: &(impl ExportWorkflowIo + ?Sized),
    file: &ExportFile,
    destination: ObservedExportDestination,
    work: impl Into<ExportWork>,
    write: impl FnOnce(&mut dyn Write, &AtomicBool) -> Result<String, String> + Send + 'static,
) -> Option<ResultExportJob> {
    let failed = format!("{} export failed", file.label);
    if io.writes_as_it_reads() {
        return Some(start_export_job(
            file.label,
            destination,
            work.into(),
            write,
        ));
    }
    let mut written = Vec::new();
    let published = write(&mut written, &AtomicBool::new(false)).and_then(|detail| {
        if file.text {
            let text = String::from_utf8(written).map_err(|error| error.to_string())?;
            io.write_text_file_observed(&destination, &text)
        } else {
            io.write_bytes_file_observed(&destination, &written, file.mime_type)
        }
        .map(|()| detail)
    });
    match published {
        Ok(detail) => note_result_export_success(
            state,
            export_completion_message(file.label, destination.path(), Some(detail), io),
        ),
        Err(error) => state.report_failure(failed, error),
    }
    None
}
