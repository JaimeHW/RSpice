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

mod range;

use egui::Context;

use self::range::RangeQuestion;
use super::range::{Exported, ExportedRange, visible_range};
use crate::ui::widgets::{CommandForm, DialogChoice, FieldLine};
use crate::workbench::ChoicePreference;
use crate::workbench::documents::result_document::view_context::{
    ResolvedResultView, resolve_displayed_result_view,
};
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultsReads, plotted_expressions,
};
use crate::workbench::preferences::UserPreferences;
use rspice_results::number_format::typed::FieldUnit;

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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DatasetExportChoice {
    /// The run-local index of the one analysis to write, or `None` for what
    /// the view shows.
    pub analysis: Option<usize>,
    pub signals: ExportedSignals,
    pub range: ExportedRange,
    /// The trace a PWL source is written from, or `None` for the first one
    /// on the plot.
    pub trace: Option<String>,
}

impl DatasetExportChoice {
    pub(super) const fn exported(&self) -> Exported {
        Exported {
            signals: self.signals,
            range: self.range,
        }
    }
}

/// One displayed analysis the form offers, with what each signal choice
/// would write of it.
#[derive(Debug, Clone, PartialEq)]
struct OfferedAnalysis {
    /// Run-local index.
    index: usize,
    label: String,
    /// Its signals, and the calculated curves on its plot among both.
    traces: usize,
    plotted_traces: usize,
    /// Event nodes of a transient: its digital and real lanes.
    lanes: usize,
    plotted_lanes: usize,
    /// The traces a PWL source can be written from, the plotted ones first.
    pwl_traces: Vec<String>,
    /// The unit its coordinate is typed in.
    unit: FieldUnit,
    /// The part of its coordinate the plot is zoomed in on.
    visible: Option<(f64, f64)>,
}

/// The open "Export result dataset…" form: its answers so far, and what the
/// view it exports offers.
///
/// Read from the view when the form opens, and again while it is open when
/// what it was read from has changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DatasetExportForm {
    /// The format chosen, by its stored index.
    pub format: usize,
    read_from: ReadFrom,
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
    range: RangeQuestion,
    /// The PWL trace chosen, by name; `None` for the analysis' first.
    trace: Option<String>,
    /// What the export answered the choice last checked.
    checked: Option<CheckedChoice>,
}

/// What a form's offer was read from: the view with the runs as they stood,
/// and the signals ticked onto its plots.
#[derive(Debug, Clone, Default, PartialEq)]
struct ReadFrom {
    /// `None` when no view could be exported.
    view: Option<ResolvedResultView>,
    ticks: rspice_vocabulary::source_revision::SourceRevision,
    /// The calculated curves on its plots.
    curves: Vec<String>,
    /// The part of its coordinate each plot is zoomed in on.
    visible: Vec<Option<(f64, f64)>>,
}

impl ReadFrom {
    fn of(state: ResultsReads<'_>) -> Self {
        let view = resolve_displayed_result_view(state).ok();
        let curves = view.as_ref().map_or_else(Vec::new, |view| {
            view.analyses(state)
                .flat_map(|analysis| {
                    plotted_expressions(
                        state,
                        AnalysisPresentationKey::new(view.dataset_id, analysis),
                    )
                })
                .map(|expression| expression.text.clone())
                .collect()
        });
        let visible = view.as_ref().map_or_else(Vec::new, |view| {
            view.analyses(state)
                .map(|analysis| visible_range(state, view, analysis))
                .collect()
        });
        Self {
            visible,
            view,
            ticks: state.results.session.waveform_visibility.revision(),
            curves,
        }
    }
}

/// The refusal the export answers a choice with, and the choice it was
/// asked about.
#[derive(Debug, Clone, PartialEq)]
struct CheckedChoice {
    format: usize,
    choice: DatasetExportChoice,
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
const CSV: usize = 0;
const RESULT_BUNDLE: usize = 3;
const DATASET_BUNDLE: usize = 4;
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

/// The form over the view that is showing, open on the format used last. The
/// error says why no view can be exported.
pub fn dataset_export_form(state: ResultsReads<'_>) -> Result<DatasetExportForm, String> {
    resolve_displayed_result_view(state)?;
    Ok(DatasetExportForm {
        format: state
            .model
            .preferences
            .choice(ChoicePreference::EngineeringExport)
            .min(FORMATS.len() - 1),
        ..offered(state, ReadFrom::of(state))
    })
}

/// The form over the view that is showing, open on a CSV of every signal the
/// analysis at run-local index `analysis` retains. `None` when that view
/// writes no table of the analysis's signals.
pub fn dataset_export_form_of(
    state: ResultsReads<'_>,
    analysis: usize,
) -> Result<Option<DatasetExportForm>, String> {
    let form = dataset_export_form(state)?;
    let chosen = form
        .analyses
        .iter()
        .position(|offered| offered.index == analysis);
    Ok(chosen
        .filter(|_| !form.owns_table)
        .map(|position| DatasetExportForm {
            format: CSV,
            analysis: Some(position),
            signals: ExportedSignals::All,
            ..form
        }))
}

/// What the form offers over the view it is `read_from`: each displayed
/// analysis with its trace and lane counts, and the active strip's. A view
/// that cannot be resolved offers nothing, and Export reports why.
fn offered(state: ResultsReads<'_>, read_from: ReadFrom) -> DatasetExportForm {
    let nothing = |read_from| DatasetExportForm {
        read_from,
        ..DatasetExportForm::default()
    };
    let Some(displayed) = read_from.view.clone() else {
        return nothing(read_from);
    };
    let Some(run) = displayed.run(state) else {
        return nothing(read_from);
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
            super::Exported::plotted(),
        );
        let mut pwl_traces = super::pwl::pwl_traces(analysis)
            .map(|waveform| waveform.name.clone())
            .collect::<Vec<_>>();
        pwl_traces.sort_by_key(|name| !plotted.iter().any(|waveform| &waveform.name == name));
        // The calculated curves on the plot stand after the signals on it.
        let after = pwl_traces
            .iter()
            .take_while(|name| plotted.iter().any(|waveform| &waveform.name == *name))
            .count();
        let calculated = super::pwl::pwl_expressions(state, displayed.dataset_id, analysis)
            .map(|(expression, _)| expression.text.clone())
            .filter(|name| !pwl_traces.contains(name))
            .collect::<Vec<_>>();
        pwl_traces.splice(after..after, calculated);
        let curves = plotted_expressions(
            state,
            AnalysisPresentationKey::new(displayed.dataset_id, analysis),
        )
        .count();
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
            traces: analysis.waveforms.len() + curves,
            plotted_traces: plotted.len() + curves,
            lanes: nodes.len(),
            plotted_lanes,
            pwl_traces,
            unit: FieldUnit::shown(
                analysis.waveform_coordinate_unit().unwrap_or_default(),
                state.model.preferences.quantity_presentation_policy(),
            ),
            visible: visible_range(state, &displayed, analysis),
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
        format: 0,
        read_from,
        owns_table: !matches!(super::shown_table(state, &single), Ok(None)),
        family,
        analysis: if analyses.len() > 1 { None } else { active },
        analyses,
        active,
        signals: ExportedSignals::Plotted,
        range: RangeQuestion::default(),
        trace: None,
        checked: None,
    }
}

impl DatasetExportForm {
    /// Read what the form offers again when the view, its run or the signals
    /// ticked onto its plots have changed since. The answers stay, the
    /// analysis chosen as long as the view still shows it.
    pub fn follow(&mut self, state: ResultsReads<'_>) {
        let read_from = ReadFrom::of(state);
        if read_from == self.read_from {
            return;
        }
        let fresh = offered(state, read_from);
        let chosen = self
            .analysis
            .and_then(|position| self.analyses.get(position))
            .and_then(|chosen| {
                fresh.analyses.iter().position(|offered| {
                    offered.index == chosen.index && offered.label == chosen.label
                })
            });
        *self = Self {
            format: self.format,
            signals: self.signals,
            range: self.range.kept(),
            trace: self.trace.take(),
            analysis: chosen.or(fresh.analysis),
            ..fresh
        };
    }

    /// Ask `check`, the export's own refusals, about the choice the form
    /// shows, unless it was asked about that choice since the form was last
    /// read from the view. While `busy`, an export is still being written,
    /// and Export waits for it whatever the choice.
    pub fn check_choice(
        &mut self,
        busy: bool,
        check: impl FnOnce(usize, &DatasetExportChoice) -> Result<(), String>,
    ) {
        let format = self.format;
        let choice = self.choice(format);
        let current = self.checked.as_ref().is_some_and(|checked| {
            checked.format == format && checked.choice == choice && checked.busy == busy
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

    /// The analyses `format` writes.
    fn written(&self, format: usize) -> impl Iterator<Item = &OfferedAnalysis> {
        let position = self.written_position(format);
        self.analyses
            .iter()
            .enumerate()
            .filter(move |(at, _)| position.is_none_or(|chosen| chosen == *at))
            .map(|(_, offered)| offered)
    }

    /// The choice the export reads, for a form showing `format`.
    fn choice(&self, format: usize) -> DatasetExportChoice {
        DatasetExportChoice {
            analysis: self
                .written_position(format)
                .and_then(|position| self.analyses.get(position))
                .map(|offered| offered.index),
            signals: self.signals,
            range: self.range(format).unwrap_or_default(),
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
        let counted = self.written(format).map(|offered| {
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
    dataset_export: &mut Option<Box<DatasetExportForm>>,
    preferences: &mut UserPreferences,
) -> Option<DatasetExportChoice> {
    let draft = dataset_export.as_deref_mut()?;
    let labels = FORMATS
        .iter()
        .map(|format| format.label.to_owned())
        .collect::<Vec<_>>();
    let several = draft.analyses.len() > 1;
    let (owns_table, offers_analyses) = (draft.owns_table, !draft.analyses.is_empty());
    // A sheet that owns its table writes it whole, and a dump is the whole
    // event schedule: neither has a choice of signals to make.
    // A PWL source asks for its one trace instead.
    let asks_signals =
        move |format: usize| !owns_table && !matches!(format, VCD | PWL) && offers_analyses;
    let (plotted, all) = draft.signal_counts(draft.format);
    // What the export would refuse the choice with, so Export is greyed
    // with it before any save dialog opens.
    let checked = draft.checked_refusal(draft.format);
    let refusal = if asks_signals(draft.format)
        && draft.signals == ExportedSignals::Plotted
        && plotted == 0
        && all > 0
    {
        Some("Nothing in this analysis is plotted. Choose All to export its signals.")
    } else if draft.format == PWL && offers_analyses && draft.pwl_trace(PWL).is_none() {
        Some("A PWL source is a waveform in time. Choose a transient analysis.")
    } else {
        draft.range_refusal(draft.format).or(checked.as_deref())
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
                FORMATS[draft.format].label,
                &labels,
                &[],
            );
            if let Some(index) = format.picked {
                draft.format = index;
            }
            if let Some(hint) = FORMATS[draft.format].hint {
                rows.field_line(Some(format.response.id), FieldLine::Derived(hint));
            }
            if several {
                show_analysis_row(rows, draft, FORMATS[draft.format].one_analysis);
            }
            if asks_signals(draft.format) {
                let (plotted, all) = draft.signal_counts(draft.format);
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
            if draft.format == PWL {
                show_trace_row(rows, draft);
            }
            draft.show_range_rows(rows);
            // Nothing here is typed into, so no field takes the focus when
            // the form opens: a choice focused at open wore the focus ring
            // before the reader had touched the keyboard. Tab reaches the
            // first field, ring and all.
            None
        });
    match choice {
        DialogChoice::Primary => {
            let form = dataset_export.take()?;
            preferences
                .set_choice(ChoicePreference::EngineeringExport, form.format)
                .expect("the form offers only formats the export writes");
            Some(form.choice(form.format))
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            *dataset_export = None;
            None
        }
        DialogChoice::Secondary | DialogChoice::None => None,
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
