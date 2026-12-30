//! The form's question about the part of the axis an export writes: all of
//! it, what the plot shows, or what lies between two values. Under it stands
//! how many samples that is, counted by a job since a stored run is read from
//! disk for them.

use super::{
    DATASET_BUNDLE, DatasetExportChoice, DatasetExportForm, OfferedAnalysis, RESULT_BUNDLE, VCD,
};
use crate::ui::widgets::{FieldLine, FormRows};
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::documents::result_document::{AnalysisPresentationKey, ResultsReads};
use crate::workbench::menu_bar::waveform_export::range::{
    ExportedRange, Kept, event_count, keep_events_within, samples_within,
};
use crate::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_results::number_format::grouped_count;
use rspice_results::number_format::typed::FieldUnit;

/// Why Export is greyed while a field of the range is refused. The field
/// says what is wrong.
pub(super) const RANGE_REFUSED: &str = "The range is not complete.";
const WHOLE_RUN: &str = "An RSpice bundle holds the whole run.";
const NOT_ZOOMED: &str = "The plot shows all of it.";
const NO_SHARED_AXIS: &str = "These analyses have different axes.";
const NOTHING_WITHIN: &str = "Nothing lies in this range.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Asked {
    #[default]
    All,
    Visible,
    Between,
}

/// The reader's answer so far, and how much of the result it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct RangeQuestion {
    asked: Asked,
    /// What was typed for the two ends; an empty one is the axis' own end.
    from: String,
    to: String,
    counted: Option<Counted>,
}

/// How much one choice writes, once its job has counted it.
#[derive(Debug, Clone, PartialEq)]
struct Counted {
    format: usize,
    choice: DatasetExportChoice,
    job: Option<ResultsJob<Kept>>,
    kept: Option<Result<Kept, String>>,
}

impl RangeQuestion {
    /// The answer, to be counted again over what the view shows now.
    pub(super) fn kept(&mut self) -> Self {
        Self {
            counted: None,
            ..std::mem::take(self)
        }
    }
}

/// Which end of the range a typed value is, and why it is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RangeRefusal {
    at_end: bool,
    reason: String,
}

/// The two ends typed as `from` and `to`, in `unit`.
fn between(from: &str, to: &str, unit: &FieldUnit) -> Result<ExportedRange, RangeRefusal> {
    let end = |text: &str, own: f64, at_end: bool| {
        if text.trim().is_empty() {
            return Ok(own);
        }
        unit.read(text)
            .map_err(|reason| RangeRefusal { at_end, reason })
    };
    let start = end(from, f64::NEG_INFINITY, false)?;
    let stop = end(to, f64::INFINITY, true)?;
    if start > stop {
        return Err(RangeRefusal {
            at_end: true,
            reason: "The range ends before it begins.".to_owned(),
        });
    }
    Ok(ExportedRange::Between(start, stop))
}

impl DatasetExportForm {
    /// Whether a part of the axis can be asked for in `format`. A sheet that
    /// owns its table writes it whole; a dump is written of the transient's
    /// events whatever the sheet shows of them.
    fn asks_range(&self, format: usize) -> bool {
        !self.analyses.is_empty() && (!self.owns_table || format == VCD)
    }

    /// The unit every analysis `format` writes has its axis in, `None` when
    /// they differ.
    fn shared_unit(&self, format: usize) -> Option<&FieldUnit> {
        let mut units = self.written(format).map(|offered| &offered.unit);
        let first = units.next()?;
        units.all(|unit| unit == first).then_some(first)
    }

    /// The part of the axis `format` writes, or which end of it is refused.
    pub(super) fn range(&self, format: usize) -> Result<ExportedRange, RangeRefusal> {
        if !self.asks_range(format) || matches!(format, RESULT_BUNDLE | DATASET_BUNDLE) {
            return Ok(ExportedRange::All);
        }
        match (self.range.asked, self.shared_unit(format)) {
            (Asked::Visible, _) if self.written(format).any(|one| one.visible.is_some()) => {
                Ok(ExportedRange::Visible)
            }
            (Asked::Between, Some(unit)) => between(&self.range.from, &self.range.to, unit),
            _ => Ok(ExportedRange::All),
        }
    }

    /// Why Export waits for the range the form shows.
    pub(super) fn range_refusal(&self, format: usize) -> Option<&'static str> {
        match self.range(format) {
            Err(_) => Some(RANGE_REFUSED),
            Ok(ExportedRange::All) => None,
            Ok(_) => matches!(self.counted(format), Some(Ok(kept)) if kept.written == 0)
                .then_some(NOTHING_WITHIN),
        }
    }

    /// How much of the result the choice in `format` writes, `None` until it
    /// is counted.
    fn counted(&self, format: usize) -> Option<&Result<Kept, String>> {
        self.range
            .counted
            .as_ref()
            .filter(|counted| counted.format == format && counted.choice == self.choice(format))?
            .kept
            .as_ref()
    }

    /// Count what the range the form shows leaves of the result, unless it is
    /// counted or being counted. True while it is.
    pub fn count_range(&mut self, state: ResultsReads<'_>) -> bool {
        let format = self.format;
        let choice = self.choice(format);
        if choice.range == ExportedRange::All {
            self.range.counted = None;
            return false;
        }
        let known = |counted: &Counted| counted.format == format && counted.choice == choice;
        if !self.range.counted.as_ref().is_some_and(known) {
            if let Some(job) = self.range.counted.take().and_then(|counted| counted.job) {
                job.cancel();
            }
            self.range.counted = Some(Counted {
                format,
                job: count(state, self.read_from.view.as_ref(), format, &choice),
                choice,
                kept: None,
            });
        }
        let Some(counted) = &mut self.range.counted else {
            return false;
        };
        if let Some(job) = counted.job.take_if(|job| job.is_finished()) {
            counted.kept = match job.take_outcome() {
                Some(JobOutcome::Done(kept)) => Some(Ok(kept)),
                Some(JobOutcome::Failed(reason)) => Some(Err(reason)),
                Some(JobOutcome::Cancelled) | None => None,
            };
        }
        counted.job.is_some()
    }

    /// The range's rows: which part, its two ends when they are typed, and
    /// how much of the result that is.
    pub(super) fn show_range_rows(&mut self, rows: &mut FormRows<'_>) {
        let format = self.format;
        if !self.asks_range(format) {
            return;
        }
        let whole = matches!(format, RESULT_BUNDLE | DATASET_BUNDLE);
        let visible = self.visible_label(format);
        let unit = self.shared_unit(format).cloned();
        let options = [
            "All".to_owned(),
            visible
                .clone()
                .unwrap_or_else(|| "Visible range".to_owned()),
            "Between two values".to_owned(),
        ];
        let mut disabled: Vec<(usize, &'static str)> = Vec::new();
        if whole {
            disabled.extend([(1, WHOLE_RUN), (2, WHOLE_RUN)]);
        } else {
            disabled.extend(visible.is_none().then_some((1, NOT_ZOOMED)));
            disabled.extend(unit.is_none().then_some((2, NO_SHARED_AXIS)));
        }
        let asked = if disabled
            .iter()
            .any(|(at, _)| *at == self.range.asked as usize)
        {
            Asked::All
        } else {
            self.range.asked
        };
        let range = rows.select_with_disabled(
            "Range",
            "results.export-dataset.range",
            &options[asked as usize],
            &options,
            &disabled,
        );
        let asked = match range.picked {
            Some(0) => Asked::All,
            Some(1) => Asked::Visible,
            Some(_) => Asked::Between,
            None => asked,
        };
        if range.picked.is_some() {
            if asked == Asked::Between && self.range.from.is_empty() && self.range.to.is_empty() {
                self.start_between(format);
            }
            self.range.asked = asked;
        }
        let mut under = range.response.id;
        if let (Asked::Between, Some(unit)) = (asked, unit) {
            let [from, to] =
                ["from", "to"].map(|end| egui::Id::new("results.export-dataset.range").with(end));
            rows.quantity(
                "From",
                from,
                &mut self.range.from,
                "start",
                unit.symbol(),
                "",
            );
            rows.quantity("To", to, &mut self.range.to, "end", unit.symbol(), "");
            under = to;
            if let Err(refusal) = self.range(format) {
                let field = if refusal.at_end { to } else { from };
                rows.field_line(Some(field), FieldLine::Error(&refusal.reason));
                return;
            }
        }
        if asked != Asked::All {
            let line = self.kept_line(format);
            rows.field_line(Some(under), FieldLine::Derived(&line));
        }
    }

    /// The part the plots of the analyses `format` writes are zoomed in on,
    /// as the list names it; `None` when none of them is.
    fn visible_label(&self, format: usize) -> Option<String> {
        fn zoomed(offered: &OfferedAnalysis) -> Option<((f64, f64), &FieldUnit)> {
            offered.visible.map(|range| (range, &offered.unit))
        }
        let mut written = self.written(format).map(zoomed);
        let first = written.next()?;
        if !written.all(|other| other == first) {
            let any = self.written(format).any(|one| one.visible.is_some());
            return any.then(|| "Visible range of each".to_owned());
        }
        let ((start, stop), unit) = first?;
        Some(format!(
            "Visible range ({} to {})",
            unit.print(start),
            unit.print(stop)
        ))
    }

    /// Type the range the plot shows into the two ends, to be changed there.
    fn start_between(&mut self, format: usize) {
        let ends = self.written(format).find_map(|offered| {
            let (start, stop) = offered.visible?;
            Some([start, stop].map(|end| offered.unit.print_list(&[end])))
        });
        if let Some([from, to]) = ends {
            (self.range.from, self.range.to) = (from, to);
        }
    }

    /// How much of the result the range leaves, in words.
    fn kept_line(&self, format: usize) -> String {
        let what = if format == VCD { "events" } else { "samples" };
        match self.counted(format) {
            None => format!("Counting the {what}\u{2026}"),
            Some(Ok(kept)) => format!(
                "{} of {} {what}",
                grouped_count(kept.written),
                grouped_count(kept.all)
            ),
            // The export says it when it is chosen.
            Some(Err(_)) => format!("The {what} could not be counted."),
        }
    }
}

/// Count, by a job, what `choice` leaves of the analyses it writes of `view`
/// in `format`.
fn count(
    state: ResultsReads<'_>,
    view: Option<&ResolvedResultView>,
    format: usize,
    choice: &DatasetExportChoice,
) -> Option<ResultsJob<Kept>> {
    let view = view?;
    let run = view.run(state)?;
    let indices: Vec<usize> = match choice.analysis {
        Some(analysis) => vec![analysis],
        None => view.analysis_indices.clone(),
    };
    let written: Vec<_> = indices
        .iter()
        .filter_map(|index| run.analyses.get(*index))
        .map(|analysis| {
            let key = AnalysisPresentationKey::new(view.dataset_id, analysis);
            (analysis.clone(), choice.range.of(state, key))
        })
        .collect();
    let trace = choice.trace.clone();
    Some(ResultsJob::start("export-range", move |job| {
        let mut total = Kept { written: 0, all: 0 };
        for (mut analysis, range) in written {
            job.check()?;
            let kept = if format == VCD {
                let all = event_count(&analysis);
                if let Some(range) = range {
                    keep_events_within(&mut analysis, range).map_err(JobStop::Failed)?;
                }
                Kept {
                    written: event_count(&analysis),
                    all,
                }
            } else {
                // A calculated curve has its analysis' axis.
                let one = trace
                    .as_deref()
                    .and_then(|name| analysis.waveforms.iter().find(|one| one.name == name));
                let read = match one {
                    Some(one) => samples_within(std::iter::once(one), range),
                    None => samples_within(analysis.waveforms.iter(), range),
                };
                read.map_err(JobStop::Failed)?
            };
            total.written += kept.written;
            total.all += kept.all;
        }
        Ok(total)
    }))
}

#[cfg(test)]
mod tests {
    use super::super::tests::two_strip_state;
    use super::super::{CSV, dataset_export_form};
    use super::*;
    use crate::workbench::ChoicePreference;
    use crate::workbench::documents::result_document::test_fixtures::{
        MockExportWorkflowIo, waveform,
    };
    use crate::workbench::documents::result_document::test_host::ResultsTestHost;
    use crate::workbench::menu_bar::waveform_export::{
        action_export_dataset_with_io, dataset_export_refusal,
    };

    /// Count what `form` leaves, as the window does while it draws.
    fn settled(form: &mut DatasetExportForm, state: &ResultsTestHost) {
        if form.count_range(state.results_reads()) {
            let counted = form.range.counted.as_ref().expect("a count under way");
            let job = counted.job.as_ref().expect("its job");
            assert!(job.wait(std::time::Duration::from_secs(30)));
            assert!(!form.count_range(state.results_reads()));
        }
    }

    /// The values of the one signal in the CSV that `form` writes.
    fn exported_values(form: &DatasetExportForm, state: &mut ResultsTestHost) -> Vec<f64> {
        state
            .model
            .preferences
            .set_choice(ChoicePreference::EngineeringExport, form.format)
            .expect("a format the export writes");
        let choice = form.choice(form.format);
        dataset_export_refusal(state.results_reads(), form.format, &choice)
            .expect("nothing is refused");
        let io = MockExportWorkflowIo::default();
        action_export_dataset_with_io(&mut state.results_parts(), &io, &choice);
        let written = io.datasets.borrow();
        let [dataset] = written.as_slice() else {
            panic!("one file is written: {:?}", state.prompt_text());
        };
        let [signal] = dataset.signals.as_slice() else {
            panic!("of one signal, not {}", dataset.signals.len());
        };
        signal.data.clone()
    }

    /// The range a plot is zoomed in on, and one typed, are what the file
    /// holds; the form says how many samples that is before it is written.
    #[test]
    fn a_range_of_the_axis_is_counted_in_the_form_and_is_what_the_file_holds() {
        let mut state = two_strip_state();
        let run = &mut state.model.simulation.retained.runs[0];
        let times: Vec<f64> = (0..10).map(|step| f64::from(step) * 1.0e-6).collect();
        let values: Vec<f64> = (0..10).map(f64::from).collect();
        for analysis in &mut run.analyses {
            analysis.waveforms = vec![waveform("V(out)", times.clone(), values.clone())];
        }
        let key = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[1]);

        let mut form = dataset_export_form(state.results_reads()).expect("a displayed view");
        form.format = CSV;
        form.analysis = Some(1);
        assert_eq!(form.visible_label(CSV), None, "the plot is not zoomed in");

        rspice_results_ui::waves::stack::set_shared_x_view(
            &mut state.results.results.session,
            key,
            Some((1.5e-6, 4.0e-6)),
        );
        form.follow(state.results_reads());
        form.range.asked = Asked::Visible;
        settled(&mut form, &state);
        assert_eq!(
            form.visible_label(CSV).as_deref(),
            Some("Visible range (1.5 \u{b5}s to 4 \u{b5}s)")
        );
        assert_eq!(form.kept_line(CSV), "3 of 10 samples");
        assert_eq!(exported_values(&form, &mut state), [2.0, 3.0, 4.0]);

        form.range.asked = Asked::Between;
        (form.range.from, form.range.to) = ("7u".to_owned(), String::new());
        settled(&mut form, &state);
        assert_eq!(form.kept_line(CSV), "3 of 10 samples");
        assert_eq!(exported_values(&form, &mut state), [7.0, 8.0, 9.0]);

        form.range.to = "2u".to_owned();
        assert_eq!(form.range_refusal(CSV), Some(RANGE_REFUSED));
        (form.range.from, form.range.to) = ("20u".to_owned(), "30u".to_owned());
        settled(&mut form, &state);
        assert_eq!(form.range_refusal(CSV), Some(NOTHING_WITHIN));
    }
}
