//! The runs a saved result document reads.
//!
//! A document references each run by identity and content digest and reads
//! its samples from the run history, so it is no larger for a larger run.
//! When a run is gone, or its results are no longer the ones the document was
//! bound to, the document says so plainly, keeps every page and pane, and
//! offers the retained runs with the same signals to read instead. It never
//! draws another run's data as the original's.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Sense, Ui, pos2, vec2};
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets;

use crate::product::{
    AnalysisInstanceId, DatasetBinding, DatasetId, ObjectRevision, ResultDocumentId,
};
use crate::results::visualization_document::{
    AnalysisRepoint, DocumentEdit, SourceDataset, VisualizationDocument,
};
use crate::state::{RunHistoryRevision, SimulationRun};

use super::super::create_document::{
    reference_run_label, run_source_analysis, source_analysis_identity,
};
use super::super::{ResultsParts, ResultsReads, retained_dataset_digest};
use super::renderer_supports_analysis;

/// Why the run history cannot give a document one of the runs it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceProblem {
    /// No retained run has the dataset's identity.
    Missing,
    /// The run was deleted since the project opened, and can be restored.
    Deleted,
    /// The retained run with that identity no longer holds the bound results.
    Changed,
}

/// One run a document reads that the run history cannot give it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableSource {
    pub binding: DatasetBinding,
    pub run_label: String,
    pub problem: SourceProblem,
    /// Retained runs with the same signals, as (dataset, label).
    pub candidates: Vec<(DatasetId, String)>,
}

impl UnavailableSource {
    /// What the document says about it.
    #[must_use]
    pub fn reason(&self) -> String {
        match self.problem {
            SourceProblem::Missing => format!(
                "{}, which this document reads, is no longer in the run history.",
                self.run_label
            ),
            SourceProblem::Deleted => format!(
                "{}, which this document reads, was deleted. Restore deleted runs brings it back \
                 until the project closes.",
                self.run_label
            ),
            SourceProblem::Changed => format!(
                "{} no longer holds the results this document was made from.",
                self.run_label
            ),
        }
    }
}

/// Every dataset the document's panes and traces read; a dataset only a
/// comparison receipt names is evidence, not something the document draws.
fn consumed_bindings(document: &VisualizationDocument) -> Vec<DatasetBinding> {
    let mut bindings = Vec::new();
    let panes = document
        .panes()
        .iter()
        .filter_map(|pane| pane.binding.map(|binding| binding.dataset));
    let traces = document.traces().iter().map(|trace| trace.binding);
    for binding in panes.chain(traces) {
        if !bindings.contains(&binding) {
            bindings.push(binding);
        }
    }
    bindings
}

fn dataset(document: &VisualizationDocument, binding: DatasetBinding) -> Option<&SourceDataset> {
    document
        .datasets()
        .iter()
        .find(|dataset| dataset.binding() == binding)
}

fn retained_run(state: ResultsReads<'_>, dataset_id: DatasetId) -> Option<&SimulationRun> {
    state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.dataset_id == dataset_id)
}

fn source_problem(state: ResultsReads<'_>, binding: DatasetBinding) -> Option<SourceProblem> {
    let Some(run) = retained_run(state, binding.dataset_id) else {
        let deleted = state
            .model
            .simulation
            .retained
            .deleted_runs
            .iter()
            .any(|run| run.dataset_id == binding.dataset_id);
        return Some(if deleted {
            SourceProblem::Deleted
        } else {
            SourceProblem::Missing
        });
    };
    (retained_dataset_digest(state, run) != binding.content_digest)
        .then_some(SourceProblem::Changed)
}

fn run_label(document: &VisualizationDocument, binding: DatasetBinding) -> String {
    dataset(document, binding)
        .and_then(SourceDataset::run_source)
        .map_or_else(|| "The run".to_owned(), |run| run.run_label().to_owned())
}

/// What [`unavailable_sources`] found for one document, and what it read:
/// the document's revision, the run history's, the data's version and how
/// many deleted runs can be restored.
#[derive(Debug, Clone)]
pub(in super::super) struct FoundSources {
    document: ResultDocumentId,
    read: (ObjectRevision, RunHistoryRevision, u64, usize),
    sources: Arc<[UnavailableSource]>,
}

/// The runs `document_id` reads that the run history cannot give it, each
/// with the retained runs that could stand in for it. Searched again only
/// when the document or a run changed.
pub fn unavailable_sources(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
) -> Arc<[UnavailableSource]> {
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
    else {
        return Arc::default();
    };
    let simulation = &state.model.simulation;
    let read = (
        document.revision(),
        simulation.retained.runs.revision(),
        simulation.view.data_version,
        simulation.retained.deleted_runs.len(),
    );
    let held = &state.results.found_sources;
    if let Some(found) = &*held.borrow()
        && found.document == document_id
        && found.read == read
    {
        return Arc::clone(&found.sources);
    }
    let sources: Arc<[UnavailableSource]> = search_sources(state, document).into();
    *held.borrow_mut() = Some(FoundSources {
        document: document_id,
        read,
        sources: Arc::clone(&sources),
    });
    sources
}

fn search_sources(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
) -> Vec<UnavailableSource> {
    consumed_bindings(document)
        .into_iter()
        .filter_map(|binding| {
            let problem = source_problem(state, binding)?;
            let candidates = state
                .model
                .simulation
                .retained
                .runs
                .iter()
                .filter(|run| run.dataset_id != binding.dataset_id)
                .filter(|run| repoint_analyses(document, binding, run).is_some())
                .map(|run| (run.dataset_id, reference_run_label(run)))
                .collect();
            Some(UnavailableSource {
                binding,
                run_label: run_label(document, binding),
                problem,
                candidates,
            })
        })
        .collect()
}

/// For each analysis the document reads from `previous`, the analysis of
/// `run` that stands in for it: the same authored analysis when the run is a
/// rerun of it, otherwise the one analysis of the same kind. Every pane must
/// be able to show it and every trace must find its signal there by name.
fn repoint_analyses(
    document: &VisualizationDocument,
    previous: DatasetBinding,
    run: &SimulationRun,
) -> Option<Vec<AnalysisRepoint>> {
    let source = dataset(document, previous)?;
    let mut read = Vec::<AnalysisInstanceId>::new();
    let pane_analyses = document
        .panes()
        .iter()
        .filter_map(|pane| pane.binding)
        .filter(|binding| binding.dataset == previous)
        .map(|binding| binding.analysis_id);
    let trace_analyses = document
        .traces()
        .iter()
        .filter(|trace| trace.binding == previous)
        .filter_map(|trace| trace.source_analysis());
    for analysis in pane_analyses.chain(trace_analyses) {
        if !read.contains(&analysis) {
            read.push(analysis);
        }
    }
    let mut mappings = Vec::with_capacity(read.len());
    for previous_analysis in read {
        let same_authored = run
            .analyses
            .iter()
            .find(|analysis| source_analysis_identity(run, analysis) == previous_analysis);
        let candidate = same_authored.or_else(|| {
            let kind = source
                .run_source()?
                .analysis(previous_analysis)?
                .analysis_type();
            let mut same_kind = run
                .analyses
                .iter()
                .filter(|analysis| analysis.analysis_type == kind);
            let only = same_kind.next()?;
            same_kind.next().is_none().then_some(only)
        })?;
        let panes_show_it = document
            .panes()
            .iter()
            .filter(|pane| {
                pane.binding.is_some_and(|binding| {
                    binding.dataset == previous && binding.analysis_id == previous_analysis
                })
            })
            .all(|pane| renderer_supports_analysis(&pane.viewer_id, candidate));
        if !panes_show_it {
            return None;
        }
        // How often the analysis holds each signal the traces read, counted
        // in one walk of its signals.
        let mut found: HashMap<&str, usize> = document
            .traces()
            .iter()
            .filter(|trace| {
                trace.binding == previous
                    && trace
                        .source_analysis()
                        .is_none_or(|analysis| analysis == previous_analysis)
            })
            .map(|trace| (trace.signal(), 0))
            .collect();
        for waveform in &candidate.waveforms {
            if let Some(count) = found.get_mut(waveform.name.as_str()) {
                *count += 1;
            }
        }
        if found.values().any(|count| *count != 1) {
            return None;
        }
        mappings.push(AnalysisRepoint {
            previous: previous_analysis,
            next: source_analysis_identity(run, candidate),
        });
    }
    (!mappings.is_empty()).then_some(mappings)
}

/// Read the retained run `dataset_id` in place of the run behind `previous`,
/// keeping every page, pane and trace of the document.
pub fn repoint(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    previous: DatasetBinding,
    dataset_id: DatasetId,
) -> Result<(), String> {
    let reads = state.results_reads();
    let document = reads
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .ok_or_else(|| "The result document is no longer in the project.".to_owned())?;
    let run = retained_run(reads, dataset_id)
        .ok_or_else(|| "The chosen run is no longer in the run history.".to_owned())?;
    let analyses = repoint_analyses(document, previous, run).ok_or_else(|| {
        format!(
            "{} does not hold the signals this document reads.",
            reference_run_label(run)
        )
    })?;
    let catalogs = analyses
        .iter()
        .map(|mapping| {
            run.analyses
                .iter()
                .find(|analysis| source_analysis_identity(run, analysis) == mapping.next)
                .map(|analysis| run_source_analysis(run, analysis))
                .ok_or_else(|| "The chosen run no longer holds the analysis.".to_owned())
        })
        .collect::<Result<Vec<_>, String>>()?;
    let next = SourceDataset::run_reference(
        DatasetBinding::new(run.dataset_id, retained_dataset_digest(reads, run)),
        reference_run_label(run),
        catalogs,
    )
    .map_err(|error| error.to_string())?;
    let revision = document.revision();
    let label = reference_run_label(run);
    crate::workbench::documents::result_document::view_edits::apply(
        state,
        document_id,
        revision,
        vec![DocumentEdit::RepointDataset {
            previous,
            next,
            analyses,
        }],
    )
    .map_err(|error| error.to_string())?;
    state
        .workbench
        .prompt(format!("The result document now reads {label}."));
    Ok(())
}

/// Say which runs the document cannot read, and offer the runs that could
/// stand in for each.
pub(super) fn show_banner(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
) {
    let sources = unavailable_sources(state.results_reads(), document_id);
    // The runs come back only while no run is going: Restore greys, and
    // says why, while one is.
    let restore_refusal =
        crate::workbench::docks::navigator::results_runs::restore_refusal(&state.model.simulation)
            .map(rspice_app_workbench::workbench::chrome::title_bar::menu_entries::reason_sentence);
    let mut chosen = None;
    let mut restore = false;
    for source in sources.iter() {
        let restorable = source.problem == SourceProblem::Deleted;
        let restorable = restorable.then_some(restore_refusal.as_deref());
        match banner_row(ui, &source.reason(), restorable, &source.candidates) {
            Some(BannerChoice::Read(dataset_id)) => chosen = Some((source.binding, dataset_id)),
            Some(BannerChoice::Restore) => restore = true,
            None => {}
        }
    }
    if restore {
        match crate::workbench::docks::navigator::results_runs::restore_deleted_runs(state) {
            Ok(said) => state.workbench.prompt(said),
            Err(error) => state.report_failure("Deleted runs not restored", error),
        }
    }
    if let Some((previous, dataset_id)) = chosen
        && let Err(error) = repoint(state, document_id, previous, dataset_id)
    {
        state.report_failure_with_cause(
            "Run not read",
            "Results could not read the chosen run in this document, so it still reads the run \
             it read.",
            &error,
        );
    }
}

/// What the reader chose on a line of the banner.
enum BannerChoice {
    /// Read this run instead.
    Read(DatasetId),
    /// Bring the deleted runs back.
    Restore,
}

/// One line of the banner: the reason, then a choice of run to read instead,
/// and Restore for a run deleted since the project opened.
/// `restorable` holds, when the source's runs were deleted, why they cannot
/// be restored now, if they cannot.
fn banner_row(
    ui: &mut Ui,
    reason: &str,
    restorable: Option<Option<&str>>,
    candidates: &[(DatasetId, String)],
) -> Option<BannerChoice> {
    let t = Tokens::get(ui.ctx());
    let height = ui.text_style_height(&egui::TextStyle::Body) + 10.0;
    let mut chosen = None;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t.color.bg_inset);
    widgets::paint_problem_mark(
        ui.painter(),
        egui::Rect::from_center_size(pos2(rect.left() + 13.5, rect.center().y), vec2(11.0, 11.0)),
        widgets::Problem::Warning,
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(0.0, 2.0)).with_min_x(rect.left() + 25.0))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.label(
                egui::RichText::new(reason)
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_dim),
            )
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, reason));
            if let Some(refusal) = restorable {
                let restore =
                    ui.add_enabled(refusal.is_none(), egui::Button::new("Restore deleted runs"));
                match refusal {
                    Some(refusal) => {
                        let _ = restore.on_disabled_hover_text(refusal);
                    }
                    None if restore.clicked() => chosen = Some(BannerChoice::Restore),
                    None => {}
                }
            }
            match candidates {
                [] => {}
                [(dataset_id, label)] => {
                    if ui.button(format!("Read {label} instead")).clicked() {
                        chosen = Some(BannerChoice::Read(*dataset_id));
                    }
                }
                _ => {
                    rspice_ui_kit::widgets::menu_button(ui, "Read another run instead", |ui| {
                        for (dataset_id, label) in candidates {
                            if ui.button(label).clicked() {
                                chosen = Some(BannerChoice::Read(*dataset_id));
                                ui.close();
                            }
                        }
                    });
                }
            }
        },
    );
    chosen
}

#[cfg(test)]
mod tests;
