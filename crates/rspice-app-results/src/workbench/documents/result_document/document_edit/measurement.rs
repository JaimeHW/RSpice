//! Add a scalar measurement to the outputs of the test that made the run
//! the reader is working in, or to the pane they are working in.
//!
//! Over a run of the open test the measurement is the test's: it is added
//! to the test's outputs, the same output the Outputs page lists and Verify
//! gives a limit, and read on this run at once and on every run after.
//! Opened from Simulate's dock it is added for the open test whether or not
//! a run of it is shown. Over any other result (an imported one, a
//! netlist's run, a run of another test) it is kept with the view, as
//! follows.
//!
//! The expression is evaluated on the selected pane's bound analysis and
//! kept with the document as `AddScalarMeasurement`. Like `.MEASURE` and the
//! calculator in ViVA or ADS, it is bound to the result: it names the run's
//! signals, analog or digital `D(name)`, in its expression, and never depends
//! on a trace the pane plots. Over a quick view the run's working view keeps
//! it, on the pane of the analysis shown, so every run of the plan reads it
//! and it is saved with the project, with no detour through Create.
//!
//! When the pane shows a family — a sweep, corners, Monte Carlo trials, or
//! points of one analysis solved one by one — the expression is evaluated
//! once per member instead, as ADE Assembler evaluates an output per point,
//! and the document keeps how to report it (`AddFamilyMeasurement`): the
//! statistic the reader picks, and the limits a yield is judged against.
//! What either reads is read again whenever it is shown, never kept.

use rspice_results::calculator::signal_name::signal_formula;
use rspice_results::family_measurements::{self, FamilyMeasurement};
use rspice_results::number_format::yield_to_digits;
use rspice_results::visualization_document::{
    FamilyMeasure, FamilyMeasurementSummary, FamilyStatistic, MeasurementWindow,
};
use rspice_results_ui::document_dialogs::measurement::{
    FamilyPreview, MeasurementDraft, MeasurementPreview,
};

use super::*;
use crate::analysis::calculator;
use crate::product::SimulationPlanId;
use crate::state::EvidenceDomain;
use crate::state::{AnalysisResultFamilyMetadata, AnalysisResultPayload, RetainedTrace};
use crate::workbench::framework::requests::AddToOutputs;
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_vocabulary::property::deck_number_spelling;

/// What Add measurement says where there is no test to add to.
const NO_TEST: &str = "Add an analysis first: outputs belong to its test.";

/// Open Add measurement on the result the reader is looking at.
pub fn open_measurement(state: &mut ResultsParts<'_>) {
    *state.result_document_dialog = Some(ResultDocumentDialog::Measurement(
        MeasurementDraft::default(),
    ));
}

/// Open Add measurement for the open test, over whatever workspace is in
/// front: what it adds goes to the test's outputs, with or without a run.
pub fn open_measurement_for_test(state: &mut ResultsParts<'_>) {
    *state.result_document_dialog = Some(ResultDocumentDialog::Measurement(MeasurementDraft {
        for_test: true,
        ..MeasurementDraft::default()
    }));
}

/// The open test, by identity and name.
fn open_test(state: ResultsReads<'_>) -> Option<(SimulationPlanId, String)> {
    let plan = state.model.sim_setup.stable_analysis_plan().ok()?.id();
    let name = state.model.sim_setup.active_plan_name().as_str().to_owned();
    Some((plan, name))
}

/// Whether test `plan` made `run`.
fn made_by(run: &SimulationRun, plan: SimulationPlanId) -> bool {
    run.evidence_domain(Some(plan)) == EvidenceDomain::ThisPlan
}

/// Where Add to outputs adds a signal or an expression of the run
/// `dataset`: to the open test, named, where it made the run; else why not.
pub fn outputs_target(
    state: ResultsReads<'_>,
    dataset: crate::product::DatasetId,
) -> Result<String, String> {
    let (plan, test) = open_test(state).ok_or_else(|| NO_TEST.to_owned())?;
    let run = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.dataset_id == dataset)
        .ok_or_else(|| "The run is no longer held.".to_owned())?;
    match run.evidence_domain(Some(plan)) {
        EvidenceDomain::ThisPlan => Ok(test),
        EvidenceDomain::AnotherPlan => {
            Err("Another test made this run; open that test to add outputs to it.".to_owned())
        }
        EvidenceDomain::ManualDeck => {
            Err("A netlist made this run, and a netlist has no outputs.".to_owned())
        }
        EvidenceDomain::Legacy | EvidenceDomain::NoDataset => {
            Err("This run names no test to add outputs to.".to_owned())
        }
    }
}

/// Add `expression` to the open test's outputs straight after this call,
/// as one step of Undo, or select the output that already reads it; the
/// status bar names the test. The test keeps it as a deck spells it.
pub fn send_to_outputs(state: &mut ResultsParts<'_>, expression: &str) {
    let spelled = deck_number_spelling(expression);
    state.workbench.outbox.push(AddToOutputs(spelled));
}

/// Why the test would refuse `expression` as an output, as a sentence.
pub(crate) fn output_check(expression: &str) -> Result<(), String> {
    crate::state::SavedOutput::new(
        "measurement",
        deck_number_spelling(expression),
        crate::state::SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .map(drop)
    .map_err(|reason| as_sentence(&reason))
}

/// The form with nothing to read and nothing it may add, and why.
fn refused(refusal: String) -> MeasurementPreview {
    MeasurementPreview {
        pane: String::new(),
        signals: Vec::new(),
        signal_units: Vec::new(),
        x_unit: String::new(),
        value: Ok(None),
        refusal: Some(refusal),
        family: None,
        adds_to: None,
        unread: None,
    }
}

/// The form opened for `test` with no run of it shown: the design's
/// signals to pick from, and the expression checked as the test would
/// check it, to be read on the test's next run.
fn unread(state: ResultsReads<'_>, draft: &MeasurementDraft, test: String) -> MeasurementPreview {
    let expression = draft.expression.trim();
    let signals = state
        .model
        .design_names()
        .offered(DesignNameKind::Signal)
        .to_vec();
    let signal_units = signals
        .iter()
        .map(|signal| if signal.starts_with("I(") { "A" } else { "V" }.to_owned())
        .collect();
    MeasurementPreview {
        pane: String::new(),
        signals,
        signal_units,
        x_unit: String::new(),
        value: if expression.is_empty() {
            Ok(None)
        } else {
            output_check(expression).map(|()| None)
        },
        refusal: None,
        family: None,
        unread: Some(format!("It is read on the next run of {test}.")),
        adds_to: Some(test),
    }
}

/// The result document a measurement lands in: Results' own while Results
/// is in front. Over the dock under a drawing, a netlist or a plan there is
/// none, and the run's working view keeps it, as over a quick view.
fn measured_document(state: ResultsReads<'_>) -> Option<ResultDocumentId> {
    if state.workbench.dock_reads_plotted_run() {
        None
    } else {
        active_document_id(state)
    }
}

/// What the measurement form's expression last measured, and over what. The
/// form is drawn on every frame, and measuring reads every sample the
/// expression names, so it measures again only when the expression or the
/// retained results change.
#[derive(Debug, Clone, Default)]
pub struct PreviewMemo {
    value: std::cell::RefCell<Option<(PreviewSource, Result<f64, String>)>>,
    family: std::cell::RefCell<Option<(PreviewSource, Result<FamilyMeasurement, String>)>>,
}

/// The retained runs' revision and data version, the analysis measured and
/// the expression.
type PreviewSource = (
    crate::state::RunHistoryRevision,
    u64,
    super::super::AnalysisPresentationKey,
    String,
);

/// The value `slot` holds for `source`, measured by `measure` when it holds
/// one for anything else.
fn remembered<T: Clone>(
    slot: &std::cell::RefCell<Option<(PreviewSource, T)>>,
    source: PreviewSource,
    measure: impl FnOnce() -> T,
) -> T {
    let mut slot = slot.borrow_mut();
    if let Some((held, value)) = slot.as_ref()
        && *held == source
    {
        return value.clone();
    }
    super::super::frame_work::note(super::super::frame_work::DatasetWalk::MeasurementPreview);
    let value = measure();
    *slot = Some((source, value.clone()));
    value
}

fn preview_source(
    state: ResultsReads<'_>,
    run: &SimulationRun,
    analysis: &AnalysisResult,
    expression: &str,
) -> PreviewSource {
    (
        state.model.simulation.retained.runs.revision(),
        state.model.simulation.view.data_version,
        super::super::AnalysisPresentationKey::new(run.dataset_id, analysis),
        expression.to_owned(),
    )
}

/// The preview, Add, and the confirmation reading all evaluate the same
/// whole-record expression. A changed dataset or point invalidates the key.
pub(super) fn whole_reading(
    state: ResultsReads<'_>,
    run: &SimulationRun,
    analysis: &AnalysisResult,
    expression: &str,
) -> Result<f64, String> {
    let key = preview_source(state, run, analysis, expression);
    remembered(&state.results.measurement_preview.value, key, || {
        evaluate(analysis, expression)
    })
}

fn whole_family(
    state: ResultsReads<'_>,
    run: &SimulationRun,
    analysis: &AnalysisResult,
    expression: &str,
) -> Result<FamilyMeasurement, String> {
    let key = preview_source(state, run, analysis, expression);
    remembered(&state.results.measurement_preview.family, key, || {
        measure_family(run, analysis, expression)
    })
}

/// What the form shows for `draft` on this frame.
pub fn preview(state: ResultsReads<'_>, draft: &MeasurementDraft) -> MeasurementPreview {
    let test = open_test(state);
    let reading = reading_analysis(state);
    if draft.for_test {
        let Some((plan, name)) = &test else {
            return refused(NO_TEST.to_owned());
        };
        if !matches!(&reading, Ok((run, _)) if made_by(run, *plan)) {
            return unread(state, draft, name.clone());
        }
    }
    let (run, analysis) = match reading {
        Ok(found) => found,
        Err(refusal) => return refused(refusal),
    };
    let adds_to = test
        .filter(|(plan, _)| made_by(run, *plan))
        .map(|(_, name)| name);
    let pane = measured_document(state).and_then(|document_id| {
        let (_, pane_id) = super::super::persistent_document::reading_position(state, document_id)?;
        let document = state
            .model
            .workspace
            .content
            .visualization_document(document_id)?;
        let pane = document.panes().iter().find(|pane| pane.id == pane_id)?;
        Some(format!("{} · {}", document.title(), pane.title))
    });
    let expression = draft.expression.trim();
    let digits = usize::from(
        state
            .presentation_policy()
            .displayed_significant_digits()
            .get(),
    );
    let family = family_of(run, analysis);
    let x_unit = x_unit(state, run, analysis);
    let source = preview_source(state, run, analysis, expression);
    let memo = &state.results.measurement_preview;
    // The value reads in the expression's unit as the calculator infers it
    // from the waveforms the expression reads, `rms(V(out))` in volts, and a
    // family's statistics in the same; one whose unit cannot be stated is a
    // number.
    let unit = if expression.is_empty() {
        String::new()
    } else {
        super::super::waves::measurement_unit(expression, analysis, &x_unit).unwrap_or_default()
    };
    let format =
        |value: f64| rspice_results::number_format::fmt_si_significant(value, &unit, digits);
    let (value, family) = match family {
        // An output reads every member, and its limit is Verify's: the
        // members' distribution is what the form reads.
        Some(noun) if adds_to.is_some() => {
            let statistics = if expression.is_empty() {
                Ok(None)
            } else {
                output_check(expression).and_then(|()| {
                    remembered(&memo.family, source, || {
                        measure_family(run, analysis, expression)
                    })
                    .map(|measured| Some(statistics_line(&measured, format)))
                })
            };
            let preview = FamilyPreview {
                family: noun,
                statistics: statistics.clone(),
                judged: None,
            };
            (statistics, Some(preview))
        }
        Some(noun) => {
            let measured = (!expression.is_empty())
                .then(|| {
                    remembered(&memo.family, source, || {
                        measure_family(run, analysis, expression)
                    })
                })
                .transpose();
            let summary = measured
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(|measured| summarize(measured, draft));
            let value = match (&measured, summary) {
                (Ok(None), _) => Ok(None),
                (Err(reason), _) => Err(reason.clone()),
                (Ok(Some(_)), Some(Ok(summary))) => Ok(Some(kept_line(&summary, format))),
                (Ok(Some(_)), Some(Err(reason))) => Err(reason),
                (Ok(Some(_)), None) => Ok(None),
            };
            let preview = FamilyPreview {
                family: noun,
                statistics: measured
                    .clone()
                    .map(|measured| measured.map(|measured| statistics_line(&measured, format))),
                judged: match (&measured, limits(draft)) {
                    (_, Ok((None, None))) => None,
                    (_, Err(reason)) => Some(Err(reason)),
                    (Ok(Some(measured)), Ok((lower, upper))) => measured
                        .yield_against(lower, upper)
                        .map(|judged| Ok(judged_line(measured, &judged))),
                    (_, Ok(_)) => None,
                },
            };
            (value, Some(preview))
        }
        None => (
            if expression.is_empty() {
                Ok(None)
            } else if let (Some(_), Err(reason)) = (&adds_to, output_check(expression)) {
                Err(reason)
            } else {
                remembered(&memo.value, source, || evaluate(analysis, expression))
                    .map(|value| Some(format(value)))
            },
            None,
        ),
    };
    // A run's label already names it ("Run 1 (8:31:04 PM)"), as the
    // navigator shows it; a number in front would name it twice.
    let pane = pane.unwrap_or_else(|| format!("{} · {}", run.label, analysis.label));
    let notations = crate::state::bus_notations(&state.model.workspace, &state.model.schematic);
    // A level is typed in its signal's unit, as the strip reads the trace.
    let (signals, signal_units) = analysis_signals(analysis, &notations).into_iter().unzip();
    MeasurementPreview {
        pane,
        signals,
        signal_units,
        x_unit,
        value,
        refusal: None,
        family,
        adds_to,
        unread: None,
    }
}

/// The analog signals an expression over `analysis` can read, each by the
/// formula that reads it and in the unit it reads in. A complex signal
/// stands once: its phase, stored beside it, comes with it.
pub(crate) fn analog_signals(analysis: &AnalysisResult) -> Vec<(String, String)> {
    let default = super::super::analysis_default_unit(analysis.analysis_type);
    analysis
        .waveforms
        .iter()
        .filter(|waveform| !waveform.name.starts_with("phase("))
        .map(|waveform| {
            let unit = super::super::browser_signal_unit(
                &waveform.name,
                waveform.unit.as_deref(),
                default,
            );
            (signal_formula(&waveform.name), unit.to_owned())
        })
        .collect()
}

/// The signals an expression over `analysis` can read, as [`analog_signals`]
/// gives them, then each digital net and bus as `D(name)`, read from its
/// event history as `.MEASURE` reads it and spelled as the drawing spells
/// it (`D(clk)` for the engine's `CLK`). A digital level is a logic value,
/// not a voltage, so it has no unit.
fn analysis_signals(
    analysis: &AnalysisResult,
    notations: &crate::state::BusNotations,
) -> Vec<(String, String)> {
    let mut signals = analog_signals(analysis);
    if let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        digital_buses,
        ..
    }) = analysis.result_payload.as_ref()
    {
        let nets = digital_traces.iter().map(|trace| &trace.node_name);
        for net in nets.chain(digital_buses.iter().map(|bus| &bus.name)) {
            signals.push((format!("D({})", notations.display(net)), String::new()));
        }
    }
    let mut offered = std::collections::HashSet::new();
    signals.retain(|(name, _)| offered.insert(name.clone()));
    signals
}

/// The unit the strip reads the analysis's x-axis in, which a point on it is
/// typed in; before the strip has drawn it, the analysis's own.
fn x_unit(state: ResultsReads<'_>, run: &SimulationRun, analysis: &AnalysisResult) -> String {
    let key = super::super::AnalysisPresentationKey::new(run.dataset_id, analysis);
    state
        .results
        .models
        .last_built()
        .and_then(|models| models.iter().find(|model| model.analysis_key == key))
        .map_or_else(
            || {
                analysis
                    .waveform_coordinate_unit()
                    .unwrap_or_default()
                    .to_owned()
            },
            |model| model.x_unit.clone(),
        )
}

/// Keep the draft's measurement on the selected pane: over a quick view, the
/// pane of the run's working view that reads the analysis shown. The form
/// closes once it lands.
pub(super) fn commit(
    state: &mut ResultsParts<'_>,
    draft: &MeasurementDraft,
) -> Result<Option<ResultDocumentDialog>, String> {
    let expression = draft.expression.trim().to_owned();
    if expression.is_empty() {
        return Err("Enter an expression to measure.".to_owned());
    }
    if adds_to_test(state.results_reads(), draft, &expression)? {
        // The test takes it straight after this call, as one step of Undo,
        // and the status bar names the test.
        send_to_outputs(state, &expression);
        return Ok(None);
    }
    let (run, analysis) = reading_analysis(state.results_reads())?;
    let (run_id, dataset) = (run.id, run.dataset_id);
    // What could not be read now is refused, as the preview says why; what
    // is kept is the definition alone.
    let family = match family_of(run, analysis) {
        Some(_) => {
            let summary = whole_family(state.results_reads(), run, analysis, &expression)
                .and_then(|measured| summarize(&measured, draft))?;
            summary
                .statistic_value()
                .ok_or_else(|| "The family has no value for that statistic.".to_owned())?;
            Some(FamilyMeasure {
                statistic: summary.statistic,
                lower: summary.lower,
                upper: summary.upper,
            })
        }
        None => {
            whole_reading(state.results_reads(), run, analysis, &expression)?;
            None
        }
    };
    // Over a quick view the run's working view keeps it, on the pane of the
    // analysis shown, so it is read on every run of the plan.
    let in_front = measured_document(state.results_reads());
    let (document_id, pane_id) = match in_front {
        Some(document_id) => {
            let (_, pane_id) = super::super::persistent_document::reading_position(
                state.results_reads(),
                document_id,
            )
            .ok_or_else(|| "The result document has no pane.".to_owned())?;
            (document_id, pane_id)
        }
        None => {
            let identity = super::super::create_document::source_analysis_identity(run, analysis);
            let dataset_id = run.dataset_id;
            // The window draws the run through its view before Add can be
            // pressed; asked from anywhere else, the view is made first.
            if super::super::working_view::view_of_run(state.results_reads(), dataset_id).is_none()
            {
                super::super::working_view::sync(state);
            }
            let view = super::super::working_view::view_of_run(state.results_reads(), dataset_id)
                .ok_or_else(|| "The shown result has no view to keep it.".to_owned())?;
            let pane_id = project_document(state.results_reads(), view)?
                .pane_of_analysis(identity)
                .map(|pane| pane.id)
                .ok_or_else(|| "The view draws no pane of this analysis.".to_owned())?;
            (view, pane_id)
        }
    };
    let window = MeasurementWindow::WholeRecord;
    // Outside Results nothing else shows it, so the status bar says what it
    // reads, as the Measurements page prints it, and where it is listed.
    let kept = match in_front {
        Some(_) => format!("Kept {expression} with this view."),
        None => format!("Kept {expression} with Run {run_id}'s view."),
    };
    let edit = match family {
        Some(family) => DocumentEdit::AddFamilyMeasurement {
            pane_id,
            expression,
            window,
            family,
        },
        None => DocumentEdit::AddScalarMeasurement {
            pane_id,
            expression,
            window,
        },
    };
    let receipt = transact(state, document_id, vec![edit])?;
    let reading = kept_reading(state.results_reads(), &receipt, dataset);
    state.prompt(kept_message(kept, reading, in_front.is_none()));
    Ok(None)
}

/// What the measurement `receipt` made reads on the run `dataset`, as the
/// Measurements page prints it ("577.4 mV"), or why it reads nothing there.
fn kept_reading(
    state: ResultsReads<'_>,
    receipt: &VisualizationTransactionReceipt,
    dataset: crate::product::DatasetId,
) -> Option<Result<String, String>> {
    let document = project_document(state, receipt.document_id).ok()?;
    let measurement = receipt.created.iter().find_map(|created| match created {
        EntityRef::Measurement(id) => document
            .measurements()
            .iter()
            .find(|measurement| measurement.id == *id),
        _ => None,
    })?;
    let run = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.dataset_id == dataset)?;
    let digits = super::measurement_table::digits(state);
    Some(
        super::measurement_reading::read_kept(state, document, measurement, run).map(|read| {
            let text =
                rspice_results::number_format::fmt_column_reading(read.value, &read.unit, digits);
            read.marked(text)
        }),
    )
}

/// The status bar's words once a view keeps a measurement: `kept`, which
/// says what and where, then what it reads or why it reads nothing, and,
/// where only Results `lists` it, that it does.
fn kept_message(kept: String, reading: Option<Result<String, String>>, lists: bool) -> String {
    const LISTED: &str = "Results lists it on its Measurements page.";
    match (reading, lists) {
        (Some(Ok(reading)), true) => {
            format!("{kept} It reads {reading}, and Results lists it on its Measurements page.")
        }
        (Some(Ok(reading)), false) => format!("{kept} It reads {reading}."),
        (Some(Err(why)), true) => format!("{kept} {} {LISTED}", as_sentence(&why)),
        (Some(Err(why)), false) => format!("{kept} {}", as_sentence(&why)),
        (None, true) => format!("{kept} {LISTED}"),
        (None, false) => kept,
    }
}

/// `reason` as a sentence: a capital first letter and a full stop.
fn as_sentence(reason: &str) -> String {
    let reason = reason.trim().trim_end_matches('.');
    let mut characters = reason.chars();
    characters.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), characters.as_str())
    })
}

/// Whether Add sends `expression` to the open test's outputs: over a run
/// the test made, or opened for the test. What the test would refuse, or
/// what does not read on the run shown, is refused here, as the preview
/// says why, before anything is written.
fn adds_to_test(
    state: ResultsReads<'_>,
    draft: &MeasurementDraft,
    expression: &str,
) -> Result<bool, String> {
    let test = open_test(state).map(|(plan, _)| plan);
    let shown = reading_analysis(state)
        .ok()
        .filter(|(run, _)| test.is_some_and(|plan| made_by(run, plan)));
    if !draft.for_test && shown.is_none() {
        return Ok(false);
    }
    if test.is_none() {
        return Err(NO_TEST.to_owned());
    }
    output_check(expression)?;
    if let Some((run, analysis)) = shown {
        if family_of(run, analysis).is_some() {
            whole_family(state, run, analysis, expression)?;
        } else {
            whole_reading(state, run, analysis, expression)?;
        }
    }
    Ok(true)
}

/// Keep `expression` as a measurement of the view that keeps the strip of
/// `analysis`, read over `window`: what Keep on the details pane's readings
/// does.
pub(crate) fn keep(
    state: &mut ResultsParts<'_>,
    analysis: rspice_results::result_presentation::AnalysisPresentationKey,
    expression: String,
    window: MeasurementWindow,
) -> Result<(), String> {
    let context = state
        .results
        .session
        .pane_for(analysis)
        .ok_or_else(|| "no view keeps this strip".to_owned())?;
    transact(
        state,
        context.document_id,
        vec![DocumentEdit::AddScalarMeasurement {
            pane_id: context.pane_id,
            expression,
            window,
        }],
    )?;
    Ok(())
}

/// What family `analysis` belongs to, named with its member count, or
/// `None` when it belongs to none.
fn family_of(run: &SimulationRun, analysis: &AnalysisResult) -> Option<String> {
    let members = family_members(run, analysis)?.len();
    let noun = match analysis.family_metadata.as_ref() {
        Some(AnalysisResultFamilyMetadata::MonteCarlo { .. }) => "Monte Carlo trials",
        Some(AnalysisResultFamilyMetadata::Parametric { .. }) => "sweep points",
        Some(AnalysisResultFamilyMetadata::Corner { .. }) => "corners",
        _ if run.analyses.iter().any(|solved| solved.trial().is_some()) => "Monte Carlo trials",
        _ => "solved points",
    };
    Some(format!("{members} {noun}, each measured on its own"))
}

fn family_members<'a>(
    run: &'a SimulationRun,
    analysis: &'a AnalysisResult,
) -> Option<Vec<family_measurements::FamilyMember<'a, RetainedTrace>>> {
    family_measurements::family_members(
        analysis,
        run.analyses.iter().map(
            |sibling| -> &rspice_results::analysis_result::AnalysisResult<RetainedTrace> {
                sibling
            },
        ),
    )
}

/// `expression` evaluated once on every member of the family `analysis`
/// belongs to.
fn measure_family(
    run: &SimulationRun,
    analysis: &AnalysisResult,
    expression: &str,
) -> Result<FamilyMeasurement, String> {
    let parsed = calculator::parser::try_parse(expression)
        .map_err(|error| format!("Parse error: {error}"))?;
    let members = family_members(run, analysis)
        .ok_or_else(|| "The pane no longer shows a family.".to_owned())?;
    let measured = family_measurements::evaluate_members(&parsed, &members);
    if measured.values().is_empty() {
        // Every member failed the same way more often than not; say why
        // the first one did.
        let reason = measured
            .members
            .iter()
            .find_map(|member| member.value.as_ref().err())
            .cloned()
            .unwrap_or_else(|| "The family has no members.".to_owned());
        return Err(format!("No member could be measured: {reason}"));
    }
    Ok(measured)
}

/// The lower and upper limit as typed; an empty field is no limit.
fn limits(draft: &MeasurementDraft) -> Result<(Option<f64>, Option<f64>), String> {
    let parse = |label: &str, text: &str| {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        crate::quantity::parse_typed_value(text)
            .ok()
            .filter(|value| value.is_finite())
            .map(Some)
            .ok_or_else(|| format!("The {label} limit is not a number."))
    };
    let lower = parse("lower", &draft.lower)?;
    let upper = parse("upper", &draft.upper)?;
    if let (Some(lower), Some(upper)) = (lower, upper)
        && lower > upper
    {
        return Err("The lower limit is above the upper limit.".to_owned());
    }
    Ok((lower, upper))
}

/// What `measured` reads under the draft's statistic and limits.
fn summarize(
    measured: &FamilyMeasurement,
    draft: &MeasurementDraft,
) -> Result<FamilyMeasurementSummary, String> {
    let (lower, upper) = limits(draft)?;
    summarize_as(
        measured,
        FamilyMeasure {
            statistic: draft.statistic,
            lower,
            upper,
        },
    )
}

/// What a kept family measurement reads on the family `analysis` of `run`
/// belongs to.
pub(super) fn family_reading(
    run: &SimulationRun,
    analysis: &AnalysisResult,
    expression: &str,
    family: FamilyMeasure,
) -> Result<FamilyMeasurementSummary, String> {
    summarize_as(&measure_family(run, analysis, expression)?, family)
}

/// What `measured` reads reported as `family` says: the statistic it names,
/// the distribution, and the yield against its limits.
fn summarize_as(
    measured: &FamilyMeasurement,
    family: FamilyMeasure,
) -> Result<FamilyMeasurementSummary, String> {
    let statistics = measured
        .statistics()
        .ok_or_else(|| "No member could be measured.".to_owned())?;
    let FamilyMeasure {
        statistic,
        lower,
        upper,
    } = family;
    let judged = measured.yield_against(lower, upper);
    if statistic == FamilyStatistic::Yield && judged.is_none() {
        return Err("A yield needs a lower limit, an upper limit or both.".to_owned());
    }
    if statistic == FamilyStatistic::StdDev && statistics.std_dev.is_none() {
        return Err("A standard deviation needs two measured members.".to_owned());
    }
    let count = |count: usize| u32::try_from(count).map_err(|_| "The family is too large.");
    Ok(FamilyMeasurementSummary {
        statistic,
        members: count(measured.members.len())?,
        measured: count(statistics.count)?,
        mean: statistics.mean,
        std_dev: statistics.std_dev,
        min: statistics.min,
        max: statistics.max,
        lower,
        upper,
        passed: judged
            .as_ref()
            .map(|judged| count(judged.passed))
            .transpose()?,
        failing: judged
            .map(|judged| {
                judged
                    .failing
                    .iter()
                    .map(|position| measured.members[*position].label.clone())
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// The members' distribution in one line.
fn statistics_line(measured: &FamilyMeasurement, format: impl Fn(f64) -> String) -> String {
    let Some(statistics) = measured.statistics() else {
        return "No member could be measured.".to_owned();
    };
    let count = if statistics.unmeasured == 0 {
        format!("n {}", statistics.count)
    } else {
        format!(
            "n {} of {} ({} not measured)",
            statistics.count,
            measured.members.len(),
            statistics.unmeasured
        )
    };
    // Two rows: where the members sit, then how far they reach.
    format!(
        "{count} \u{b7} mean {} \u{b7} \u{3c3} {}\nmin {} \u{b7} max {}",
        format(statistics.mean),
        statistics
            .std_dev
            .map_or_else(|| "\u{2014}".to_owned(), &format),
        format(statistics.min),
        format(statistics.max),
    )
}

/// The yield against the limits, and on a second row the members that fail
/// it: the first two by name, then how many more.
fn judged_line(
    measured: &FamilyMeasurement,
    judged: &rspice_results::family_measurements::FamilyYield,
) -> String {
    let share = judged.percent();
    let share = if share.fract() == 0.0 {
        format!("{share:.0} %")
    } else {
        format!("{:.1} %", yield_to_digits(share, 3))
    };
    let mut line = format!("{} of {} pass ({share})", judged.passed, judged.total);
    if !judged.failing.is_empty() {
        const NAMED: usize = 2;
        let names: Vec<&str> = judged
            .failing
            .iter()
            .take(NAMED)
            .map(|position| measured.members[*position].label.as_str())
            .collect();
        line.push_str(&format!("\nfails {}", names.join(", ")));
        if judged.failing.len() > NAMED {
            line.push_str(&format!(" +{}", judged.failing.len() - NAMED));
        }
    }
    line
}

/// What Add keeps, in words.
fn kept_line(summary: &FamilyMeasurementSummary, format: impl Fn(f64) -> String) -> String {
    let value = summary.statistic_value().map_or_else(
        || "\u{2014}".to_owned(),
        |value| match summary.statistic {
            FamilyStatistic::Yield if value.fract() == 0.0 => format!("{value:.0} %"),
            FamilyStatistic::Yield => format!("{:.1} %", yield_to_digits(value, 3)),
            _ => format(value),
        },
    );
    let name = match summary.statistic {
        FamilyStatistic::Mean => "the mean",
        FamilyStatistic::StdDev => "the standard deviation",
        FamilyStatistic::Min => "the minimum",
        FamilyStatistic::Max => "the maximum",
        FamilyStatistic::Yield => "the yield",
    };
    format!("Keeps {name}: {value}")
}

/// Reduce `expression` to one finite number over the analysis's waveforms.
pub(super) fn evaluate(analysis: &AnalysisResult, expression: &str) -> Result<f64, String> {
    evaluate_over(analysis, expression, None)
}

/// Reduce `expression` to one finite number over the analysis's waveforms,
/// each read only between the two X of `window` when there is one, as
/// `clip` reads a trace: every waveform the expression names, so `max`,
/// `avg` or `cross` see only that part of the record.
pub(super) fn evaluate_over(
    analysis: &AnalysisResult,
    expression: &str,
    window: Option<(f64, f64)>,
) -> Result<f64, String> {
    let parsed = calculator::parser::try_parse(expression)
        .map_err(|error| format!("Parse error: {error}"))?;
    let context = MeasuredOperands {
        values: calculator::WaveformsContext::new(&analysis.waveforms),
        analysis,
        window,
    };
    match calculator::evaluator::evaluate(&parsed, &context)
        .and_then(calculator::CalcValue::into_real)
        .map_err(|error| error.to_string())?
    {
        calculator::RealValue::Scalar(value) if value.is_finite() => Ok(value),
        calculator::RealValue::Scalar(_) => Err("The expression has no finite value.".to_owned()),
        calculator::RealValue::Waveform(..) => Err(
            "The expression is a trace; reduce it with avg(), rms() or another scalar function."
                .to_owned(),
        ),
    }
}

/// An analysis' waveforms, with a digital net or bus `D(name)` read from its
/// event history the way `.MEASURE` and the CLI read it: a step function
/// dated at the instants the run accepted its events, never resampled onto
/// the analog grid.
struct MeasuredOperands<'a> {
    values: calculator::WaveformsContext<'a>,
    analysis: &'a AnalysisResult,
    /// The part of the x-axis every waveform is read over; all of it when
    /// `None`.
    window: Option<(f64, f64)>,
}

impl calculator::evaluator::EvaluationContext for MeasuredOperands<'_> {
    fn get_waveform(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<calculator::evaluator::CalcValue, calculator::evaluator::EvaluationError> {
        let read = match self.values.get_waveform(signal, dataset) {
            Err(calculator::evaluator::EvaluationError::IdentifierNotFound(_))
                if signal.starts_with("D(") =>
            {
                rspice_results::calculator::retained::require_local_event(signal, dataset)?;
                let word = super::super::waves::expression_evaluation::event_word(
                    self.analysis,
                    None,
                    signal,
                )?;
                calculator::functions::measured_steps(&word)
                    .map(calculator::evaluator::CalcValue::Real)
            }
            read => read,
        }?;
        clipped(read, self.window)
    }

    fn get_magnitude(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<calculator::evaluator::CalcValue, calculator::evaluator::EvaluationError> {
        clipped(self.values.get_magnitude(signal, dataset)?, self.window)
    }

    /// A stored trace read over the whole record is reduced a block at a time,
    /// as the calculator reads one. A window is read as values, clipped. The
    /// form measures on the frame as the draft changes, so a trace longer than
    /// the loaded-results budget is refused as a whole read refuses it, never
    /// passed over there.
    fn stored_columns(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Option<(
        &rspice_results::waveform::WaveformValues,
        &rspice_results::waveform::WaveformValues,
    )> {
        if self.window.is_some() {
            return None;
        }
        self.values
            .stored_columns(signal, dataset)
            .filter(|(x, y)| x.fits_whole_read() && y.fits_whole_read())
    }

    fn get_event_word(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<calculator::functions::EventWord, calculator::evaluator::EvaluationError> {
        rspice_results::calculator::retained::require_local_event(signal, dataset)?;
        // A window reads a net's steps, clipped like any other trace.
        if self.window.is_some() {
            return Err(calculator::evaluator::EvaluationError::IdentifierNotFound(
                signal.to_owned(),
            ));
        }
        super::super::waves::expression_evaluation::event_word(self.analysis, None, signal)
    }
}

/// `value` read only between the two X of `window`, its ends interpolated
/// where they fall between samples; a scalar is the same everywhere.
fn clipped(
    value: calculator::evaluator::CalcValue,
    window: Option<(f64, f64)>,
) -> Result<calculator::evaluator::CalcValue, calculator::evaluator::EvaluationError> {
    use calculator::evaluator::CalcValue;
    use calculator::{ComplexValue, RealValue};
    let Some(window) = window else {
        return Ok(value);
    };
    Ok(match value {
        CalcValue::Real(RealValue::Waveform(x, y)) => {
            let (x, y) = clip_samples(&x, &y, window, |a, b, t| a + (b - a) * t)?;
            CalcValue::Real(RealValue::Waveform(x, y))
        }
        CalcValue::Complex(ComplexValue::Waveform(x, y)) => {
            let (x, y) = clip_samples(&x, &y, window, |a, b, t| a + (b - a) * t)?;
            CalcValue::Complex(ComplexValue::Waveform(x, y))
        }
        scalar => scalar,
    })
}

/// The samples of `(x, y)` from `from` to `to`, with each end interpolated
/// by `lerp`. Refused on an x-axis that does not run forward, and for a
/// window that misses the trace.
fn clip_samples<T: Copy>(
    x: &[f64],
    y: &[T],
    (from, to): (f64, f64),
    lerp: impl Fn(T, T, f64) -> T,
) -> Result<(Vec<f64>, Vec<T>), calculator::evaluator::EvaluationError> {
    use calculator::evaluator::EvaluationError;
    let (Some(&first), Some(&last)) = (x.first(), x.last()) else {
        return Err(EvaluationError::MathError(
            "The trace has no samples to read.".to_owned(),
        ));
    };
    if x.len() != y.len() || x.windows(2).any(|pair| pair[1] < pair[0]) {
        return Err(EvaluationError::MathError(
            "A window reads an x-axis that runs forward.".to_owned(),
        ));
    }
    let (low, high) = (from.min(to).max(first), from.max(to).min(last));
    if low.is_nan() || high.is_nan() || low > high {
        return Err(EvaluationError::MathError(
            "The window lies outside the trace.".to_owned(),
        ));
    }
    let at = |position: f64| {
        let after = x.partition_point(|&sample| sample < position);
        if after == 0 {
            return y[0];
        }
        if after == x.len() {
            return y[x.len() - 1];
        }
        let (x0, x1) = (x[after - 1], x[after]);
        let t = if x1 > x0 {
            (position - x0) / (x1 - x0)
        } else {
            1.0
        };
        lerp(y[after - 1], y[after], t)
    };
    let mut xs = vec![low];
    let mut ys = vec![at(low)];
    for (&sample, &value) in x.iter().zip(y) {
        if sample > low && sample < high {
            xs.push(sample);
            ys.push(value);
        }
    }
    if high > low {
        xs.push(high);
        ys.push(at(high));
    }
    Ok((xs, ys))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        AnalysisType, FamilyMeasurementEvidence, FamilyMemberId, FamilyMemberMeasurements,
    };
    use crate::workbench::documents::result_document::test_host::ResultsTestHost;
    use crate::workbench::state::Workspace;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// The form measures a stored trace a block at a time, as the calculator
    /// reads one: adding `max(V(out))` over a stored run read both of its
    /// columns whole on the frame.
    #[test]
    fn a_measurement_of_a_stored_trace_reads_no_column_whole() {
        use rspice_results::waveform::column_work::ColumnWork;
        let time: Vec<f64> = (0..=1_000).map(|row| f64::from(row) * 1.0e-5).collect();
        let ramp: Vec<f64> = (0..=1_000).map(|row| f64::from(row) / 100.0).collect();
        let (analysis, _columns) =
            crate::workbench::documents::result_document::test_fixtures::stored_transient(
                time,
                vec![("V(out)".to_owned(), ramp)],
                Some([7; 32]),
            );
        let before = ColumnWork::read();
        assert_eq!(evaluate(&analysis, "max(V(out))"), Ok(10.0));
        let work = before.since();
        assert_eq!(work.stored_reads, 0, "a stored column was read whole");
        assert!(
            work.stored_views > 0,
            "the trace was not read a block at a time"
        );
    }

    /// A digital net is measured from its event history, as `.MEASURE` reads
    /// `D(name)`: each crossing is dated at the step that makes it, and an
    /// unknown stretch is looked through, so q's 0→X→1 rises where X becomes
    /// one. The name matches in any case, as `.MEASURE` matches it: the
    /// engine keeps the net as `CLK` where the drawing labels it `clk`, and
    /// the form refused `D(clk)` with "Identifier not found: D(clk)".
    #[test]
    fn a_measurement_reads_a_digital_net_as_measure_does() {
        use crate::state::{DigitalEventPointEvidence, DigitalEventTraceEvidence, RetainedTrace};

        let trace = |name: &str, points: &[(f64, u8)]| DigitalEventTraceEvidence {
            node_name: name.to_owned(),
            points: points
                .iter()
                .map(|&(time_s, value_code)| DigitalEventPointEvidence { time_s, value_code })
                .collect(),
        };
        let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "Transient")
            .with_waveforms(vec![RetainedTrace::new(
                "V(a)".to_owned(),
                vec![0.0, 40e-9],
                vec![0.0, 1.0],
                "#4f81bd",
            )]);
        analysis.result_payload = Some(crate::state::AnalysisResultPayload::TransientEvents {
            voltage_impulses: None,
            current_impulses: None,
            digital_traces: vec![
                // The engine keeps a logic net's name in upper case.
                trace("CLK", &[(0.0, 0), (10e-9, 1), (20e-9, 0), (30e-9, 1)]),
                // 2 is X.
                trace("Q", &[(0.0, 2), (5e-9, 0), (12e-9, 2), (14e-9, 1)]),
            ],
            real_traces: Vec::new(),
            digital_buses: Vec::new(),
            hdl_sources: Vec::new(),
        });
        for (expression, expected) in [
            (
                r#"delay(D(clk), D(q), 0.5, "rising", 1, 0.5, "rising", 1)"#,
                4e-9,
            ),
            (r#"cross(D(clk), 0.5, 1, "falling")"#, 20e-9),
            (r#"cross(D(q), 0.5, 1, "rising")"#, 14e-9),
        ] {
            let value = evaluate(&analysis, expression).expect(expression);
            assert!((value - expected).abs() <= 1e-21, "{expression}: {value:e}");
        }
        assert!(
            evaluate(&analysis, r#"cross(D(q), 0.5, 1, "falling")"#).is_err(),
            "0→X→1 has no fall"
        );
    }

    /// Five Monte Carlo trials whose `gain_dc` is 1..5 dB, the third with no
    /// value.
    fn host() -> ResultsTestHost {
        let members = [Some(1.0), Some(2.0), None, Some(4.0), Some(5.0)]
            .into_iter()
            .enumerate()
            .map(|(index, gain)| {
                FamilyMemberMeasurements::new(
                    FamilyMemberId::MonteCarloTrial {
                        index,
                        seed: 40 + index as u64,
                    },
                    vec![FamilyMeasurementEvidence {
                        unit: None,
                        name: "gain_dc".to_owned(),
                        value: gain,
                        passed: gain.is_some(),
                        error: gain.is_none().then(|| "no crossing".to_owned()),
                    }],
                )
            })
            .collect();
        let analysis = AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC").with_family_metadata(
            AnalysisResultFamilyMetadata::MonteCarlo {
                seed: 40,
                runs_requested: 5,
                runs_completed: 5,
                failures: 0,
                all_converged: true,
                variables: Vec::new(),
                member_measurements: members,
            },
        );
        let mut run = SimulationRun::new(1);
        run.add_analysis(analysis);
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        assert!(host.model.simulation.select_analysis(0));
        host.workbench.workspace = Workspace::Results;
        host
    }

    /// Over a Monte Carlo population the form measures every trial on its own
    /// and states the distribution, the yield and who fails it; the trial the
    /// expression could not measure is counted, named and failed.
    #[test]
    fn a_monte_carlo_pane_measures_each_trial_and_judges_the_yield() {
        let host = host();
        let mut draft = MeasurementDraft {
            expression: "gain_dc".to_owned(),
            statistic: FamilyStatistic::Yield,
            lower: "1.5".to_owned(),
            ..MeasurementDraft::default()
        };
        let preview = preview(host.results_reads(), &draft);
        let family = preview.family.expect("a Monte Carlo pane is a family");
        assert_eq!(
            family.family,
            "5 Monte Carlo trials, each measured on its own"
        );
        // {1, 2, 4, 5}: mean 3, sample sigma sqrt(10 / 3) = 1.826.
        let statistics = family.statistics.unwrap().unwrap();
        assert!(
            statistics.starts_with("n 4 of 5 (1 not measured) · mean 3 · σ 1.826"),
            "{statistics}"
        );
        assert_eq!(
            family.judged.unwrap().unwrap(),
            "3 of 5 pass (60 %)\nfails Trial 1 · seed 40, Trial 3 · seed 42"
        );
        assert_eq!(preview.value.unwrap().unwrap(), "Keeps the yield: 60 %");
        // Over a quick view Add is offered: it creates the document.
        assert_eq!(preview.refusal, None);

        // A yield with no limit keeps nothing; a mean needs none.
        draft.lower.clear();
        let preview = super::preview(host.results_reads(), &draft);
        assert!(preview.value.is_err());
        assert!(preview.family.unwrap().judged.is_none());
        draft.statistic = FamilyStatistic::Mean;
        let preview = super::preview(host.results_reads(), &draft);
        assert_eq!(preview.value.unwrap().unwrap(), "Keeps the mean: 3");

        draft.upper = "lots".to_owned();
        let judged = super::preview(host.results_reads(), &draft)
            .family
            .unwrap()
            .judged;
        assert_eq!(
            judged,
            Some(Err("The upper limit is not a number.".to_owned()))
        );
    }

    /// The summary the document keeps is the one the form showed.
    #[test]
    fn the_kept_summary_is_the_statistic_the_reader_picked() {
        let host = host();
        let reads = host.results_reads();
        let (run, analysis) = reading_analysis(reads).unwrap();
        let measured = measure_family(run, analysis, "gain_dc").unwrap();
        let draft = MeasurementDraft {
            statistic: FamilyStatistic::StdDev,
            lower: "1.5".to_owned(),
            upper: "4.5".to_owned(),
            ..MeasurementDraft::default()
        };
        let summary = summarize(&measured, &draft).unwrap();
        assert_eq!((summary.members, summary.measured), (5, 4));
        assert_eq!(summary.passed, Some(2));
        assert_eq!(
            summary.failing,
            [
                "Trial 1 · seed 40",
                "Trial 3 · seed 42",
                "Trial 5 · seed 44"
            ]
        );
        let sigma = summary.statistic_value().unwrap();
        assert!((sigma - (10.0_f64 / 3.0).sqrt()).abs() < 1e-12);
    }

    /// Three hundred Monte Carlo trials of an amplifier's `gain_dc`, drawn
    /// normally about 40 dB with sigma 0.6 dB and retained as the trials'
    /// sampled variable, in a completed run.
    fn population_host() -> ResultsTestHost {
        use crate::state::{MonteCarloVariableMetadata, SimulationRunLifecycle};
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut uniform = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1_u64 << 53) as f64
        };
        let samples: Vec<f64> = (0..300)
            .map(|_| {
                let (u, v) = (uniform().max(f64::MIN_POSITIVE), uniform());
                40.0 + 0.6 * (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
            })
            .collect();
        let n = samples.len() as f64;
        let mean = samples.iter().sum::<f64>() / n;
        let spread = samples.iter().map(|s| (s - mean).powi(2)).sum::<f64>();
        let variable = MonteCarloVariableMetadata {
            mean_confidence: None,
            name: "gain_dc".to_owned(),
            min: samples.iter().copied().fold(f64::INFINITY, f64::min),
            max: samples.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            std_dev: (spread / (n - 1.0)).sqrt(),
            mean,
            samples,
        };
        let analysis = AnalysisResult::new(1, AnalysisType::MonteCarlo, "MC").with_family_metadata(
            AnalysisResultFamilyMetadata::MonteCarlo {
                seed: 40,
                runs_requested: 300,
                runs_completed: 300,
                failures: 0,
                all_converged: true,
                variables: vec![variable],
                member_measurements: Vec::new(),
            },
        );
        let mut host = ResultsTestHost::default();
        let run = host.model.simulation.start_run();
        run.add_analysis(analysis);
        run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
            .unwrap();
        run.mark_running().unwrap();
        run.finish_lifecycle(SimulationRunLifecycle::Completed)
            .unwrap();
        host.model.simulation.complete_run();
        host.workbench.workspace = Workspace::Results;
        host
    }

    /// One frame of the result document, rasterized at twice its size.
    fn picture(
        host: &mut ResultsTestHost,
        document: crate::product::ResultDocumentId,
        mode: crate::ui::Mode,
    ) -> (rspice_ui_kit::raster::Canvas, String) {
        let size = egui::vec2(1100.0, 620.0);
        let ctx = egui::Context::default();
        crate::ui::Theme {
            mode,
            ..crate::ui::Theme::default()
        }
        .apply(&ctx);
        let mut controller = crate::simulation::SimulationController::new();
        let mut output = None;
        for _ in 0..4 {
            let input = rspice_ui_kit::raster::display_input(size, 2.0);
            output = Some(ctx.run_headless(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::super::super::persistent_document::show(
                        ui,
                        &mut host.results_parts(),
                        &mut controller,
                        document,
                    );
                });
            }));
        }
        let output = output.expect("a frame");
        let mut text = String::new();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut text);
        }
        (rspice_ui_kit::raster::rasterize(&ctx, size, &output), text)
    }

    fn collect_text(shape: &egui::Shape, text: &mut String) {
        match shape {
            egui::Shape::Text(value) => {
                text.push_str(value.galley.text());
                text.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect_text(shape, text)),
            _ => {}
        }
    }

    /// Off Results the dock's Plot page shows the run it plots. Add
    /// measurement there keeps the measurement with that run's working view,
    /// the one Results' Measurements page reads while it shows the run; it
    /// was refused with "Open a result in Results".
    #[test]
    fn over_the_drawing_the_dock_keeps_a_measurement_with_the_runs_view() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
                RetainedTrace::new("V(out)", vec![0.0, 1.0e-3, 2.0e-3], vec![1.5; 3], "#fff"),
            ]),
        );
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        assert!(host.model.simulation.select_analysis(0));
        host.workbench.activate(Workspace::Design);
        let draft = MeasurementDraft {
            expression: "rms(V(out))".to_owned(),
            ..MeasurementDraft::default()
        };
        let closed = commit(&mut host.results_parts(), &draft);
        assert!(matches!(closed, Ok(None)), "{:?}", closed.err());
        let view = shown_view(host.results_reads()).expect("the run's working view");
        let document = host
            .model
            .workspace
            .content
            .visualization_document(view)
            .expect("the view is the project's");
        assert!(
            document
                .measurements()
                .iter()
                .any(|kept| kept.expression.as_deref() == Some("rms(V(out))")),
            "the Measurements page reads the view that keeps it"
        );
    }

    /// Add measurement's result line reads in the expression's unit, as the
    /// calculator infers it from what the expression reads: `rms(V(out))` of
    /// a node held at 1.5 V is 1.5 V, where the line used to read a bare
    /// number.
    #[test]
    fn the_result_line_reads_in_the_expressions_unit() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
                RetainedTrace::new("V(out)", vec![0.0, 1.0e-3, 2.0e-3], vec![1.5; 3], "#fff"),
            ]),
        );
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        assert!(host.model.simulation.select_analysis(0));
        host.workbench.workspace = Workspace::Results;
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        // The node by its accessor and by its bare name, as rms(VOUT) is typed.
        for expression in ["rms(V(out))", "rms(out)"] {
            *host.results_parts().result_document_dialog =
                Some(ResultDocumentDialog::Measurement(MeasurementDraft {
                    expression: expression.to_owned(),
                    ..MeasurementDraft::default()
                }));
            let mut text = String::new();
            for _ in 0..3 {
                let input = rspice_ui_kit::raster::display_input(egui::vec2(1100.0, 620.0), 1.0);
                let output = ctx.run_headless(input, |ctx| {
                    crate::workbench::documents::result_document::show_document_dialog(
                        ctx,
                        &mut host.results_parts(),
                    );
                });
                text.clear();
                for clipped in &output.shapes {
                    collect_text(&clipped.shape, &mut text);
                }
            }
            assert!(
                text.lines().any(|line| line == "1.5 V"),
                "{expression} reads in volts: {text}"
            );
        }
    }

    /// The population's result document, one histogram pane of `gain_dc`,
    /// with the yield against [39, 41.2] dB kept on it through the form.
    fn kept_yield() -> (ResultsTestHost, crate::product::ResultDocumentId) {
        use rspice_results::document_creation::ResultDocumentLayout;
        let mut host = population_host();
        host.results.analysis.histogram_state.selected = Some("gain_dc".to_owned());
        host.results.analysis.histogram_state.bin_count = 24;
        let document = {
            let mut parts = host.results_parts();
            super::super::super::create_document::open(&mut parts);
            let draft = &mut *parts.create_result_document;
            draft.viewer_id = "viewer-histogram".to_owned();
            draft.layout = ResultDocumentLayout::SinglePane;
            super::super::super::create_document::commit(&mut parts).expect("a document")
        };
        let draft = MeasurementDraft {
            expression: "gain_dc".to_owned(),
            statistic: FamilyStatistic::Yield,
            lower: "39".to_owned(),
            upper: "41.2".to_owned(),
            ..MeasurementDraft::default()
        };
        let closed = commit(&mut host.results_parts(), &draft);
        assert!(matches!(closed, Ok(None)), "{:?}", closed.err());
        (host, document)
    }

    /// A Monte Carlo pane draws no trace of a trial's variable, and the form
    /// still keeps the yield it previewed: the document holds the family
    /// measurement, naming no trace, with the pass count over the trials'
    /// own samples, and the pane's evidence bar states it.
    #[test]
    fn a_monte_carlo_pane_keeps_the_yield_the_form_previewed() {
        let (mut host, document) = kept_yield();
        let samples = match &host
            .model
            .simulation
            .active_analysis()
            .unwrap()
            .family_metadata
        {
            Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. }) => {
                variables[0].samples.clone()
            }
            _ => unreachable!("a Monte Carlo analysis"),
        };
        let passed = samples
            .iter()
            .filter(|gain| (39.0..=41.2).contains(*gain))
            .count() as u32;
        let held = host
            .model
            .workspace
            .content
            .visualization_document(document)
            .unwrap();
        let kept = held.measurements()[0].clone();
        assert!(kept.trace_ids.is_empty());
        assert_eq!(
            kept.family,
            Some(FamilyMeasure {
                statistic: FamilyStatistic::Yield,
                lower: Some(39.0),
                upper: Some(41.2),
            }),
            "the document keeps how to report the trials, not what they read"
        );
        let run = host.model.simulation.active_run().unwrap();
        let read =
            super::super::measurement_reading::read_kept(host.results_reads(), held, &kept, run)
                .expect("the yield reads on the trials");
        let family = read.family.expect("a family reading");
        assert_eq!((family.members, family.measured), (300, 300));
        assert_eq!(family.passed, Some(passed));
        let share = 100.0 * f64::from(passed) / 300.0;
        assert!((read.value - share).abs() < 1e-12);
        assert_eq!(read.unit, "%");

        let text = picture(&mut host, document, crate::ui::Mode::Dark).1;
        let line = format!("yield {passed}/300");
        assert!(text.contains("gain_dc yield ="), "{text}");
        assert!(text.contains(&line), "{text}");
    }

    /// The histogram of the variable a yield was kept on draws that yield's
    /// limits, as it draws an engine yield's; the run here judged none.
    #[test]
    fn the_histogram_draws_the_limits_of_the_yield_kept_on_its_pane() {
        let (mut host, document) = kept_yield();
        let text = picture(&mut host, document, crate::ui::Mode::Dark).1;
        for expected in ["LSL 39", "USL 41.2", "spec limit"] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }
}
