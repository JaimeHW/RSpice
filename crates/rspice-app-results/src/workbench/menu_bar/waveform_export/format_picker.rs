//! The form "Export result dataset…" asks before it writes anything.
//!
//! The format used to be a Preferences setting and nothing else, so the only
//! way to export a TSV after a CSV was to leave the export, open Preferences,
//! change a default and come back. The form asks at the point of export,
//! offers the format used last time, and remembers the one chosen.
//!
//! It also asks what to write. A view of several analyses offers each of
//! them and every one at once, which each format writes as it holds a
//! family: one long-form table, a plot, group, structure or dataset per
//! member. A format that holds one analysis (a dump, one array, a network,
//! a PWL source) says so under the question and writes the active strip's
//! until the reader picks another, so it no longer sends the reader off to
//! maximize a strip;
//! the reader chooses between the signals on the plot and every signal the
//! analysis retains; and a PWL source asks which trace it is written from.

use egui::Context;

use crate::ui::widgets::{CommandForm, DialogChoice, FieldLine};
use crate::workbench::ChoicePreference;
use crate::workbench::documents::result_document::ResultsReads;
use crate::workbench::preferences::UserPreferences;

/// The open "Export result dataset…" form: the format chosen so far, by its stored
/// index, and whether the view it exports shows more than one analysis, so
/// that the form asks which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatasetExportPicker {
    pub format: usize,
    pub several_analyses: bool,
}

/// Which of an analysis' signals an export writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportedSignals {
    /// The traces on the plot, and the lanes on it where the format carries
    /// lanes: what the reader is looking at.
    #[default]
    Plotted,
    /// Every signal the analysis retains, on the plot or not.
    All,
}

/// What the form decided beside the format.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatasetExportChoice {
    /// The run-local index of the one analysis to write, or `None` for what
    /// the view shows.
    pub analysis: Option<usize>,
    pub signals: ExportedSignals,
    /// The trace a PWL source is written from, or `None` for the first one
    /// on the plot.
    pub trace: Option<String>,
}

/// One displayed analysis the form offers, with what each signal choice
/// would write of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OfferedAnalysis {
    /// Run-local index.
    index: usize,
    label: String,
    traces: usize,
    plotted_traces: usize,
    /// Event nodes of a transient: its digital and real lanes.
    lanes: usize,
    plotted_lanes: usize,
    /// The traces a PWL source can be written from, the plotted ones first.
    pwl_traces: Vec<String>,
}

/// The form's answers while it is open, and what it offers.
///
/// Built once when the form opens, from the view it exports, so a repaint
/// does not resolve the view again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatasetExportForm {
    /// The displayed analyses, in strip order.
    analyses: Vec<OfferedAnalysis>,
    /// Position in `analyses` of the active strip's analysis.
    active: Option<usize>,
    /// The view is a sheet that owns its own table (an operating point, a
    /// spectrum, a report), which every format writes whole.
    owns_table: bool,
    /// The displayed analyses are members of one `.step` sweep or Monte Carlo study.
    family: bool,
    /// Position in `analyses` of the one chosen; `None` for every one.
    analysis: Option<usize>,
    signals: ExportedSignals,
    /// The PWL trace chosen, by name; `None` for the analysis' first.
    trace: Option<String>,
    /// What the export answered the choice last checked.
    checked: Option<CheckedChoice>,
}

/// The refusal the export answers a choice with, and the choice and the
/// state of the results it was checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckedChoice {
    format: usize,
    choice: DatasetExportChoice,
    generation: (u64, usize),
    busy: bool,
    refusal: Option<String>,
}

/// Why Export waits while an export is still being written.
pub const EXPORT_BUSY_REFUSAL: &str = "An export is being written. Wait for it to finish, or \
     cancel it in the status bar, then export again.";

/// One format the export writes: its name and the extension it writes, as
/// the list shows it.
struct Format {
    label: &'static str,
    /// It can hold only one analysis.
    one_analysis: bool,
    /// What the reader needs to know before choosing it and its name does
    /// not say, stated under the field while it is chosen.
    hint: Option<&'static str>,
}

const fn format(label: &'static str, one_analysis: bool, hint: Option<&'static str>) -> Format {
    Format {
        label,
        one_analysis,
        hint,
    }
}

/// Every format the export writes, in the order the stored choice numbers
/// them.
const FORMATS: [Format; 13] = [
    format("CSV (.csv)", false, None),
    format(
        "Touchstone (.sNp)",
        true,
        Some("An S-parameter network: signals named S11, S21 and so on."),
    ),
    format("TSV (.tsv)", false, None),
    format("RSpice result bundle (.rspiceresult)", false, None),
    format("RSpice dataset bundle (.rspicedata)", false, None),
    format(
        "VCD (.vcd)",
        true,
        Some("The transient's event timelines, not its analog traces."),
    ),
    format(
        "NumPy array (.npy)",
        true,
        Some("One array without names: the axis, then each signal."),
    ),
    format("NumPy archive (.npz)", false, None),
    format("HDF5 (.h5)", false, None),
    format("MATLAB (.mat)", false, None),
    format("SPICE raw, binary (.raw)", false, None),
    format("SPICE raw, ASCII (.raw)", false, None),
    format(
        "PWL (.inc)",
        true,
        Some("One trace as a PWL source, for a deck to include."),
    ),
];

/// Stored indices of the formats that have something particular to ask.
const VCD: usize = 5;
const RAW_BINARY: usize = 10;
const RAW_ASCII: usize = 11;
const PWL: usize = 12;

/// The first entry of the analysis list, which a table format writes as one
/// long-form file, every other format each analysis in a part of its own, and
/// a one-analysis format cannot hold.
const EVERY_ANALYSIS: &str = "Every displayed analysis";
/// The same entry over the members of one `.step` sweep or Monte Carlo study,
/// followed by how many there are.
const ALL_MEMBERS: &str = "All members";
const ONE_ANALYSIS_REASON: &str = "This format holds one analysis.";
const ONE_MEMBER_REASON: &str = "This format holds one member.";
const ONE_MEMBER_NOTE: &str = "This format holds one member: it writes the one chosen.";
const ONE_ANALYSIS_NOTE: &str = "This format holds one analysis: it writes the one chosen.";

/// The picker for the view that is showing, open on the format used last.
/// The error says why no view can be exported.
pub fn dataset_export_picker(state: ResultsReads<'_>) -> Result<DatasetExportPicker, String> {
    let displayed =
        crate::workbench::documents::result_document::view_context::resolve_displayed_result_view(
            state,
        )?;
    let format = state
        .model
        .preferences
        .choice(ChoicePreference::EngineeringExport)
        .min(FORMATS.len() - 1);
    Ok(DatasetExportPicker {
        format,
        several_analyses: displayed.analysis_indices.len() > 1,
    })
}

/// What the form offers over the view that is showing: each displayed
/// analysis with its trace and lane counts, and the active strip's. A view
/// that cannot be resolved offers nothing, and Export reports why.
pub fn dataset_export_form(state: ResultsReads<'_>) -> DatasetExportForm {
    let Ok(displayed) =
        crate::workbench::documents::result_document::view_context::resolve_displayed_result_view(
            state,
        )
    else {
        return DatasetExportForm::default();
    };
    let Some(run) = displayed.run(state) else {
        return DatasetExportForm::default();
    };
    let mut analyses = Vec::with_capacity(displayed.analysis_indices.len());
    for &index in &displayed.analysis_indices {
        let Some(analysis) = run.analyses.get(index) else {
            continue;
        };
        let plotted = super::exported_waveforms(
            state,
            displayed.dataset_id,
            analysis,
            ExportedSignals::Plotted,
        );
        let mut pwl_traces = super::pwl::pwl_traces(analysis)
            .map(|waveform| waveform.name.clone())
            .collect::<Vec<_>>();
        pwl_traces.sort_by_key(|name| !plotted.iter().any(|waveform| &waveform.name == name));
        let nodes = super::event_nodes(analysis);
        let plotted_lanes = nodes
            .iter()
            .filter(|node| {
                super::raw::plotted_event_lane(state, displayed.dataset_id, analysis, node)
            })
            .count();
        let mut label = analysis.label.clone();
        // A member of a `.step` sweep or Monte Carlo study is told apart by
        // its parameter values or trial, as its strip names it.
        if let Some(member) = analysis.family_member()
            && !label.contains(&member.label())
        {
            label = member.titled(&label);
        } else if run
            .analyses
            .iter()
            .filter(|other| other.label == label)
            .count()
            > 1
        {
            label = format!("{label} ({})", index + 1);
        }
        analyses.push(OfferedAnalysis {
            index,
            label,
            traces: analysis.waveforms.len(),
            plotted_traces: plotted.len(),
            lanes: nodes.len(),
            plotted_lanes,
            pwl_traces,
        });
    }
    let active = displayed
        .primary_analysis_index
        .and_then(|primary| analyses.iter().position(|offered| offered.index == primary));
    // Whether the sheet owns its table is a question about one analysis: a
    // view of several always has the long-form stack to offer.
    let mut single = displayed.clone();
    single.analysis_indices = single.primary_analysis_index.into_iter().collect();
    let family = displayed.analysis_indices.len() > 1
        && displayed
            .analyses(state)
            .all(|analysis| analysis.family_member().is_some());
    DatasetExportForm {
        owns_table: super::prepare_displayed_table(state, &single).is_some(),
        family,
        analysis: if analyses.len() > 1 { None } else { active },
        analyses,
        active,
        signals: ExportedSignals::Plotted,
        trace: None,
        checked: None,
    }
}

impl DatasetExportForm {
    /// Ask `check`, the export's own refusals, about the choice the form
    /// shows for `format`, unless it was asked about that choice against
    /// `generation` of the results (their data version and how many runs are
    /// kept) already. While `busy`, an export is still being written, and
    /// Export waits for it whatever the choice.
    pub fn check_choice(
        &mut self,
        format: usize,
        generation: (u64, usize),
        busy: bool,
        check: impl FnOnce(usize, &DatasetExportChoice) -> Result<(), String>,
    ) {
        let choice = self.choice(format);
        let current = self.checked.as_ref().is_some_and(|checked| {
            checked.format == format
                && checked.choice == choice
                && checked.generation == generation
                && checked.busy == busy
        });
        if current {
            return;
        }
        let refusal = if busy {
            Some(EXPORT_BUSY_REFUSAL.to_owned())
        } else {
            check(format, &choice).err()
        };
        self.checked = Some(CheckedChoice {
            format,
            choice,
            generation,
            busy,
            refusal,
        });
    }

    /// Why the export refuses the choice the form shows for `format`, as
    /// it was last checked.
    fn checked_refusal(&self, format: usize) -> Option<String> {
        self.checked
            .as_ref()
            .filter(|checked| checked.format == format && checked.choice == self.choice(format))
            .and_then(|checked| checked.refusal.clone())
    }

    /// The position of the analysis `format` writes: the one chosen, else
    /// the active strip's for a one-analysis format, else every one.
    fn written_position(&self, format: usize) -> Option<usize> {
        self.analysis.or(if FORMATS[format].one_analysis {
            self.active
        } else {
            None
        })
    }

    /// The choice the export reads, for a form showing `format`.
    fn choice(&self, format: usize) -> DatasetExportChoice {
        DatasetExportChoice {
            analysis: self
                .written_position(format)
                .and_then(|position| self.analyses.get(position))
                .map(|offered| offered.index),
            signals: self.signals,
            trace: (format == PWL)
                .then(|| self.pwl_trace(format).map(str::to_owned))
                .flatten(),
        }
    }

    /// The trace a PWL source in `format` is written from: the one chosen
    /// when the written analysis has it, else that analysis' first, plotted
    /// ones leading. `None` when the analysis has no waveform in time.
    fn pwl_trace(&self, format: usize) -> Option<&str> {
        let traces = &self
            .analyses
            .get(self.written_position(format)?)?
            .pwl_traces;
        self.trace
            .as_deref()
            .filter(|chosen| traces.iter().any(|trace| trace == chosen))
            .or(traces.first().map(String::as_str))
    }

    /// How many signals each choice writes in `format`, plotted and all:
    /// traces, and lanes where the format carries them. Every member of a
    /// family holds the same signals, so all of them count those once: the
    /// number of members is the analysis choice's to state.
    fn signal_counts(&self, format: usize) -> (usize, usize) {
        let lanes = usize::from(matches!(format, RAW_BINARY | RAW_ASCII));
        let position = self.written_position(format);
        let counted = self
            .analyses
            .iter()
            .enumerate()
            .filter(|(at, _)| position.is_none_or(|chosen| chosen == *at))
            .map(|(_, offered)| {
                (
                    offered.plotted_traces + lanes * offered.plotted_lanes,
                    offered.traces + lanes * offered.lanes,
                )
            });
        if self.family {
            counted.fold((0, 0), |(plotted, all), (one_plotted, one_all)| {
                (plotted.max(one_plotted), all.max(one_all))
            })
        } else {
            counted.fold((0, 0), |(plotted, all), (one_plotted, one_all)| {
                (plotted + one_plotted, all + one_all)
            })
        }
    }
}

/// Show the form while it is open. Returns the choice on the frame the reader
/// chooses Export, with the chosen format already stored as the one the
/// export writes and the one the form offers next time.
pub fn show_dataset_export_picker(
    ctx: &Context,
    dataset_export: &mut Option<DatasetExportPicker>,
    form: &mut Option<Box<DatasetExportForm>>,
    preferences: &mut UserPreferences,
) -> Option<DatasetExportChoice> {
    let mut picker = (*dataset_export)?;
    let draft = form.get_or_insert_with(Box::default);
    let labels = FORMATS
        .iter()
        .map(|format| format.label.to_owned())
        .collect::<Vec<_>>();
    let several = picker.several_analyses && draft.analyses.len() > 1;
    let (owns_table, offers_analyses) = (draft.owns_table, !draft.analyses.is_empty());
    // A sheet that owns its table writes it whole, and a dump is the whole
    // event schedule: neither has a choice of signals to make.
    // A PWL source asks for its one trace instead.
    let asks_signals =
        move |format: usize| !owns_table && !matches!(format, VCD | PWL) && offers_analyses;
    let (plotted, all) = draft.signal_counts(picker.format);
    // What the export would refuse the choice with, so Export is greyed
    // with it before any save dialog opens.
    let checked = draft.checked_refusal(picker.format);
    let refusal = if asks_signals(picker.format)
        && draft.signals == ExportedSignals::Plotted
        && plotted == 0
        && all > 0
    {
        Some("Nothing in this analysis is plotted. Choose All to export its signals.")
    } else if picker.format == PWL && offers_analyses && draft.pwl_trace(PWL).is_none() {
        Some("A PWL source is a waveform in time. Choose a transient analysis.")
    } else {
        checked.as_deref()
    };
    // Each question stands on the label/value grid every form uses, its
    // control across the control column.
    let choice = CommandForm::new("Export result dataset", "Export\u{2026}")
        .wide()
        .describe("Choose the file format for the displayed result.")
        .primary_enabled(refusal.is_none())
        .status(refusal.map_or(Ok(None), Err))
        .show(ctx, |rows| {
            let format = rows.select_with_disabled(
                "Format",
                "results.export-dataset.format",
                FORMATS[picker.format].label,
                &labels,
                &[],
            );
            if let Some(index) = format.picked {
                picker.format = index;
            }
            if let Some(hint) = FORMATS[picker.format].hint {
                rows.field_line(Some(format.response.id), FieldLine::Derived(hint));
            }
            if several {
                show_analysis_row(rows, draft, FORMATS[picker.format].one_analysis);
            }
            if asks_signals(picker.format) {
                let (plotted, all) = draft.signal_counts(picker.format);
                let plotted = format!("Plotted ({plotted})");
                let all = format!("All ({all})");
                let mut selected = usize::from(draft.signals == ExportedSignals::All);
                if rows.segmented_columns(
                    "Signals",
                    "results.export-dataset.signals",
                    &[plotted.as_str(), all.as_str()],
                    &mut selected,
                ) {
                    draft.signals = if selected == 1 {
                        ExportedSignals::All
                    } else {
                        ExportedSignals::Plotted
                    };
                }
            }
            if picker.format == PWL {
                show_trace_row(rows, draft);
            }
            // Nothing here is typed into, so no field takes the focus when
            // the form opens: a choice focused at open wore the focus ring
            // before the reader had touched the keyboard. Tab reaches the
            // first field, ring and all.
            None
        });
    match choice {
        DialogChoice::Primary => {
            *dataset_export = None;
            let choice = form
                .take()
                .map(|draft| draft.choice(picker.format))
                .unwrap_or_default();
            preferences
                .set_choice(ChoicePreference::EngineeringExport, picker.format)
                .expect("the picker offers only formats the export writes");
            Some(choice)
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            *dataset_export = None;
            *form = None;
            None
        }
        DialogChoice::Secondary | DialogChoice::None => {
            *dataset_export = Some(picker);
            None
        }
    }
}

/// The analysis question of a view of several. A table format can write
/// every displayed strip as one long-form file; a one-analysis format lists
/// that entry too, unavailable and saying why, and writes the active strip's
/// analysis until the reader picks another.
fn show_analysis_row(
    rows: &mut crate::ui::widgets::FormRows<'_>,
    draft: &mut DatasetExportForm,
    one_analysis: bool,
) {
    if one_analysis && draft.analysis.is_none() {
        draft.analysis = draft.active;
    }
    let every = if draft.family {
        format!("{ALL_MEMBERS} ({})", draft.analyses.len())
    } else {
        EVERY_ANALYSIS.to_owned()
    };
    let selected = draft
        .analysis
        .map_or(every.as_str(), |position| &draft.analyses[position].label)
        .to_owned();
    let options = std::iter::once(every)
        .chain(draft.analyses.iter().map(|offered| offered.label.clone()))
        .collect::<Vec<_>>();
    let (reason, note) = if draft.family {
        (ONE_MEMBER_REASON, ONE_MEMBER_NOTE)
    } else {
        (ONE_ANALYSIS_REASON, ONE_ANALYSIS_NOTE)
    };
    let disabled: &[(usize, &'static str)] = if one_analysis { &[(0, reason)] } else { &[] };
    let analysis = rows.select_with_disabled(
        "Analysis",
        "results.export-dataset.analysis",
        &selected,
        &options,
        disabled,
    );
    if let Some(index) = analysis.picked {
        draft.analysis = index.checked_sub(1);
    }
    if one_analysis {
        rows.field_line(Some(analysis.response.id), FieldLine::Derived(note));
    }
}

/// The trace a PWL source is written from, out of the written analysis'
/// waveforms in time, the plotted ones first.
fn show_trace_row(rows: &mut crate::ui::widgets::FormRows<'_>, draft: &mut DatasetExportForm) {
    let Some(selected) = draft.pwl_trace(PWL).map(str::to_owned) else {
        return;
    };
    let Some(offered) = draft
        .written_position(PWL)
        .and_then(|position| draft.analyses.get(position))
    else {
        return;
    };
    let picked = rows
        .select(
            "Trace",
            "results.export-dataset.trace",
            &selected,
            &offered.pwl_traces,
        )
        .and_then(|index| offered.pwl_traces.get(index).cloned());
    if picked.is_some() {
        draft.trace = picked;
    }
}

#[cfg(test)]
mod tests;
