//! Exact, semantic hardcopy source resolution.
//!
//! Hardcopy starts here rather than at a viewport or GPU surface.  Every
//! adapter freezes one durable document revision, resolves authored symbol
//! artwork and retained result samples, computes deterministic physical
//! bounds, and authenticates the semantic snapshot before rendering begins.
//! No type in this module contains pixels, an egui paint command, or a screen
//! rectangle.

mod quick_view_overlay;

pub use rspice_hardcopy::sources::*;
// Module-private: `noise` and `quick_view_overlay`
// expose only `pub(super)` items, and the siblings reach them through
// `use super::*`.
use quick_view_overlay::*;

#[cfg(test)]
use crate::state::{SchematicSheetFormat, SchematicState, Selection, SymbolDocument, Wire};

use uuid::Uuid;

use crate::product::DatasetId;
#[cfg(test)]
use crate::product::ObjectRevision;
use crate::results::visualization_document::{Page, Pane, VisualizationDocument};
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisResultPayload, AnalysisType, CellViewRef,
    SheetCatalog, SheetId, SimulationRun, ViewType,
};

use crate::workbench::SurfaceId;
use rspice_hardcopy_contract::{HardcopyDocumentId, HardcopyDocumentKind, HardcopyScope};
use rspice_results::drawn_strip::DrawnStrip;
use rspice_results::fft::settings::SpectrumSettings;
use rspice_results::fft::source::named_signal;
use rspice_results::renderability::{
    analysis_supports_viewer, bode_analysis_is_renderable, harmonic_spectrum_is_renderable,
    ordinary_noise_spectrum_is_renderable, phase_noise_is_renderable,
    qpnoise_spectrum_is_renderable, smith_analysis_is_renderable,
};
// The persisted source-set records and the validation they share with these
// adapters are owned one layer down, where `state` can reach them.
use crate::state::result_presentation::{
    AnalysisPresentationKey, ResultViewer, viewer_prints_its_strips, viewer_uses_wave_stack,
};
use crate::workbench::framework::feature::DesignPort;
use crate::workbench::framework::ports::{DisplayedDatasetView, ResultsPort};
use crate::workbench::state::{WorkbenchSession, Workspace, WorkspaceDocumentId};
use rspice_app_state::workbench::app_state::model::Model;
#[cfg(test)]
use rspice_hardcopy_contract::sources::canonical_digest;
use rspice_hardcopy_contract::sources::{
    HardcopyPublicationIdentity, HardcopySourceError, HardcopySourceIdentity, HardcopySourceSet,
};

/// What a retained hardcopy source is enumerated and resolved from: the
/// model, the session's open documents, what the results workspace shows,
/// and which part labels the canvas letters.
#[derive(Clone, Copy)]
pub struct SourceReads<'a> {
    pub model: &'a Model,
    pub workbench: &'a WorkbenchSession,
    pub results: &'a dyn ResultsPort,
    pub parameter_labels:
        rspice_design::schematic::component_display::SchematicParameterLabelVisibility,
    /// What reads the values a run solved for the open drawing; none for a
    /// page that letters none.
    pub design: Option<&'a dyn DesignPort>,
}

/// Cheap, semantic-free descriptor used by command enablement and the
/// hardcopy dialog's document/scope selectors. Building this value never
/// clones an engineering document, resolves a plot scene, or hashes samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedHardcopySourceDescriptor {
    pub source_key: String,
    pub display_name: String,
    pub document_kind: HardcopyDocumentKind,
    pub allowed_scopes: Vec<HardcopyScope>,
    pub availability: RetainedHardcopySourceAvailability,
    /// The cells a drawing uses whose view has no drawing, which
    /// [`HardcopyScope::WholeHierarchy`] leaves out.
    pub cells_without_drawing: Vec<String>,
}

impl RetainedHardcopySourceDescriptor {
    #[must_use]
    pub fn supports_scope(&self, scope: &HardcopyScope) -> bool {
        self.allowed_scopes.contains(scope)
    }
}

/// The retained run a quick-view capture is taken from.
///
/// The active Results document is the authority, exactly as it is for the
/// descriptor that offers the page. The simulation's own selection stands in
/// only when no result document is open — a capture reached from the command
/// palette rather than from the workspace.
fn captured_results_run(reads: SourceReads<'_>) -> Option<&SimulationRun> {
    match reads.workbench.documents.active(Workspace::Results) {
        Some(WorkspaceDocumentId::ResultDataset(dataset_id)) => reads
            .model
            .simulation
            .retained
            .run_by_dataset_id(*dataset_id),
        _ => reads.model.simulation.active_run(),
    }
}

fn capture_results_quick_view_presentation(
    reads: SourceReads<'_>,
) -> Result<ResultsQuickViewPresentation, HardcopySourceError> {
    let fft = reads.results.fft_settings();
    let histogram = reads.results.histogram_settings();
    let quantities = reads.model.preferences.quantity_presentation_policy();
    let view = reads.results.plot_view(ResultViewer::Hist, 0);
    // A sheet of curves hands over its strips, and what the reader placed on them with them.
    let overlay = captured_results_run(reads)
        .filter(|_| !viewer_prints_its_strips(reads.results.result_viewer()))
        .map(|run| capture_quick_view_overlays(reads, run))
        .transpose()?
        .unwrap_or_default();
    ResultsQuickViewPresentation::try_new(
        reads.results.result_viewer(),
        overlay,
        QuickHistogramSettings {
            x: view.x,
            y: view.y,
            selected: 0,
            measurement: histogram.selected.clone(),
            bin_count: histogram.bin_count,
            custom_range: histogram.custom_range,
            custom_min: histogram.custom_min,
            custom_max: histogram.custom_max,
            mode: histogram.mode,
        },
    )?
    .read_in(ReaderUnits {
        frequency: quantities.frequency_display,
        angle: quantities.angle_display,
    })
    .with_spectrum(QuickSpectrum {
        settings: SpectrumSettings {
            source: reads.results.viewer_reading(reads.model).fft_source,
            ..fft.settings()
        },
        window: sheet_window(reads.results, ResultViewer::Fft),
    })?
    .with_eye(
        shown_eye_fold(reads.model, reads.results),
        sheet_window(reads.results, ResultViewer::Eye),
    )?
    .with_smith(
        reads
            .results
            .smith_sheet()
            .map(|sheet| QuickSmithSettings {
                grid: sheet.grid,
                reading: sheet.reading,
                reference_ohm: sheet.reference_ohm,
                responses: sheet.responses.clone(),
                toggled: sheet.toggled.iter().cloned().collect(),
            })
            .unwrap_or_default(),
    )?
    .with_sheet_reading(captured_sheet_reading(reads))
}

/// What folds the eye the sheet shows, its signal named.
fn shown_eye_fold(
    model: &Model,
    results: &dyn ResultsPort,
) -> rspice_results_ui::eye_diagram::EyeFold {
    let fold = model
        .active_specialized_viewer_cache_provenance()
        .map(|owner| results.eye_fold_for(owner))
        .unwrap_or_default();
    rspice_results_ui::eye_diagram::EyeFold {
        source: fold
            .source
            .clone()
            .or_else(|| results.viewer_reading(model).fft_source),
        ..fold
    }
}

/// The part of `viewer`'s plot the reader zoomed to.
fn sheet_window(results: &dyn ResultsPort, viewer: ResultViewer) -> RetainedQuickViewport {
    let view = results.plot_view(viewer, 0);
    RetainedQuickViewport {
        x: view.x,
        y: view.y,
    }
}

/// The sheet's tables and card figures, in the words it shows them in.
fn captured_sheet_reading(reads: SourceReads<'_>) -> QuickSheetReading {
    let sheet = reads.results.sheet_print(reads.model, reads.workbench);
    QuickSheetReading {
        analysis_id: sheet.analysis,
        tables: sheet
            .tables
            .into_iter()
            .map(|(title, (columns, rows))| SemanticTable {
                title,
                columns,
                rows,
            })
            .collect(),
        figures: sheet.figures,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetainedHardcopySourceAvailability {
    Available,
    Unavailable { reason: String },
}

impl RetainedHardcopySourceAvailability {
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

/// Enumerate retained application-owned hardcopy choices without materializing
/// their semantic content. A descriptor can be unavailable when its retained
/// owner exists but lacks the exact evidence needed by the selected viewer.
#[must_use]
pub fn enumerate_retained_hardcopy_sources(
    reads: SourceReads<'_>,
) -> Vec<RetainedHardcopySourceDescriptor> {
    sources_above(reads, &cells_below(reads.model))
}

/// The choices, with `below` the cells the open drawing uses.
fn sources_above(
    reads: SourceReads<'_>,
    below: &CellsBelow,
) -> Vec<RetainedHardcopySourceDescriptor> {
    let project_id = reads.model.workspace.content.project.id();
    let mut descriptors = Vec::new();

    if matches!(
        reads.workbench.documents.active(Workspace::Design),
        Some(WorkspaceDocumentId::CellView(reference)) if reference == &reads.model.workspace.content.active_view
    ) && let Some(view_type) = reads.model.workspace.content.active_view_type()
    {
        let active_key = reads.model.workspace.content.active_key();
        let design_source_key = format!("project:{}:cell-view:{active_key}", project_id.as_uuid());
        let supported = matches!(
            view_type,
            ViewType::Schematic | ViewType::Testbench | ViewType::Symbol
        );
        let schematic = matches!(view_type, ViewType::Schematic | ViewType::Testbench);
        // Every sheet of a cell view shares one coordinate space, so a page
        // that ignored the catalog would draw the sheets on top of each other.
        // Where there are sheets to name, "All sheets" prints each on its own
        // page, and an "Active document" scope would only repeat it under a
        // second name.
        let has_sheets = schematic
            && reads
                .model
                .workspace
                .content
                .design_management
                .sheet_catalog(&active_key)
                .is_some_and(|catalog| !catalog.sheets().is_empty());
        let mut allowed_scopes = match (schematic, has_sheets) {
            (true, true) => vec![
                HardcopyScope::Selection,
                HardcopyScope::CurrentSheet,
                HardcopyScope::AllSheetsOrPanes,
            ],
            (true, false) => vec![
                HardcopyScope::Selection,
                HardcopyScope::CurrentSheet,
                HardcopyScope::ActiveDocument,
            ],
            (false, _) => vec![HardcopyScope::ActiveDocument],
        };
        if schematic && !below.drawn.is_empty() {
            allowed_scopes.push(HardcopyScope::WholeHierarchy);
        }
        descriptors.push(RetainedHardcopySourceDescriptor {
            source_key: design_source_key.clone(),
            display_name: reads.model.workspace.content.active_display_path(),
            document_kind: HardcopyDocumentKind::SchematicOrSymbol,
            allowed_scopes,
            availability: if supported {
                RetainedHardcopySourceAvailability::Available
            } else {
                RetainedHardcopySourceAvailability::Unavailable {
                    reason: format!(
                        "the active {} view cannot be printed",
                        view_type.display_name()
                    ),
                }
            },
            cells_without_drawing: below.without_drawing.clone(),
        });
        if matches!(view_type, ViewType::Schematic | ViewType::Testbench)
            && let Some(catalog) = reads
                .model
                .workspace
                .content
                .design_management
                .sheet_catalog(&active_key)
        {
            for sheet in catalog.sheets() {
                descriptors.push(RetainedHardcopySourceDescriptor {
                    source_key: format!("{design_source_key}:sheet:{}", sheet.id()),
                    display_name: compact_display(
                        &format!(
                            "{} · {}",
                            reads.model.workspace.content.active_display_path(),
                            sheet.name()
                        ),
                        "Schematic sheet",
                    ),
                    document_kind: HardcopyDocumentKind::SchematicOrSymbol,
                    allowed_scopes: vec![HardcopyScope::CurrentSheet],
                    availability: RetainedHardcopySourceAvailability::Available,
                    cells_without_drawing: Vec::new(),
                });
            }
        }
    }

    if let Some(WorkspaceDocumentId::ResultDataset(dataset_id)) =
        reads.workbench.documents.active(Workspace::Results)
        && let Some(run) = reads
            .model
            .simulation
            .retained
            .run_by_dataset_id(*dataset_id)
    {
        let availability = quick_result_availability(reads.model, reads.results, run);
        descriptors.push(RetainedHardcopySourceDescriptor {
            source_key: format!(
                "project:{}:result-dataset:{}",
                project_id.as_uuid(),
                run.dataset_id
            ),
            display_name: format!("{} · {}", run.label, reads.results.result_viewer().label()),
            document_kind: HardcopyDocumentKind::PlotOrWorksheet,
            allowed_scopes: vec![
                HardcopyScope::ActivePlotDocument,
                HardcopyScope::ActiveDocument,
            ],
            availability,
            cells_without_drawing: Vec::new(),
        });
    }

    if let Some(WorkspaceDocumentId::VisualizationDocument(document_id)) =
        reads.workbench.documents.active(Workspace::Results)
        && let Some((document, page, pane)) =
            active_visualization_document_pane(reads.model, reads.results, *document_id)
    {
        descriptors.push(RetainedHardcopySourceDescriptor {
            source_key: visualization_document_pane_source_key(project_id, document.id(), pane.id),
            display_name: visualization_pane_title(document, page, pane),
            document_kind: HardcopyDocumentKind::PlotOrWorksheet,
            allowed_scopes: vec![
                HardcopyScope::ActivePlotDocument,
                HardcopyScope::ActiveDocument,
                HardcopyScope::AllSheetsOrPanes,
            ],
            availability: visualization_document_pane_availability(reads.model, document, pane),
            cells_without_drawing: Vec::new(),
        });
    }

    let source_set_descriptors = reads
        .model
        .workspace
        .content
        .hardcopy_source_sets()
        .iter()
        .map(|source_set| source_set_descriptor(source_set, &descriptors))
        .collect::<Vec<_>>();
    descriptors.extend(source_set_descriptors);
    descriptors
}

fn source_set_descriptor(
    source_set: &HardcopySourceSet,
    retained: &[RetainedHardcopySourceDescriptor],
) -> RetainedHardcopySourceDescriptor {
    let availability = source_set
        .validate()
        .and_then(|()| {
            for member in source_set.members() {
                let mut matching = retained
                    .iter()
                    .filter(|descriptor| descriptor.source_key == member.source_key());
                let descriptor = matching.next().ok_or_else(|| {
                    HardcopySourceError::SourceNotRetained(member.source_key().to_owned())
                })?;
                if matching.next().is_some() {
                    return Err(HardcopySourceError::AmbiguousActiveSource(
                        member.source_key().to_owned(),
                    ));
                }
                if let RetainedHardcopySourceAvailability::Unavailable { reason } =
                    &descriptor.availability
                {
                    return Err(HardcopySourceError::UnavailableRetainedSource {
                        source_key: member.source_key().to_owned(),
                        reason: reason.clone(),
                    });
                }
                if !descriptor.supports_scope(member.scope()) {
                    return Err(HardcopySourceError::UnsupportedScope(
                        member.scope().clone(),
                    ));
                }
            }
            Ok(())
        })
        .map_or_else(
            |error| RetainedHardcopySourceAvailability::Unavailable {
                reason: error.to_string(),
            },
            |()| RetainedHardcopySourceAvailability::Available,
        );
    RetainedHardcopySourceDescriptor {
        source_key: source_set.source_key(),
        display_name: source_set.name().to_owned(),
        document_kind: source_set.document_kind(),
        allowed_scopes: vec![source_set.scope().clone()],
        availability,
        cells_without_drawing: Vec::new(),
    }
}

/// Capture only the exact retained owner needed by one dialog selection.
/// This performs bounded identity/shape checks and cloning, but deliberately
/// defers sample validation, digesting, symbol resolution, and semantic scene
/// construction to [`PreparedRetainedHardcopyResolution::resolve_owned`].
pub fn prepare_retained_hardcopy_resolution(
    reads: SourceReads<'_>,
    source_key: &str,
    scope: HardcopyScope,
) -> Result<PreparedRetainedHardcopyResolution, HardcopySourceError> {
    // Only a print of all the cells asks which they are.
    let below = if matches!(scope, HardcopyScope::WholeHierarchy) {
        cells_below(reads.model)
    } else {
        CellsBelow::default()
    };
    let descriptors = sources_above(reads, &below);
    let mut matching = descriptors
        .iter()
        .filter(|descriptor| descriptor.source_key == source_key);
    let descriptor = matching
        .next()
        .ok_or_else(|| HardcopySourceError::SourceNotRetained(source_key.to_owned()))?;
    if matching.next().is_some() {
        return Err(HardcopySourceError::AmbiguousActiveSource(
            source_key.to_owned(),
        ));
    }
    if let RetainedHardcopySourceAvailability::Unavailable { reason } = &descriptor.availability {
        return Err(HardcopySourceError::UnavailableRetainedSource {
            source_key: source_key.to_owned(),
            reason: reason.clone(),
        });
    }
    if !descriptor.supports_scope(&scope) {
        return Err(HardcopySourceError::UnsupportedScope(scope));
    }

    if let Some(source_set) = reads
        .model
        .workspace
        .content
        .hardcopy_source_set(source_key)
    {
        let members = source_set
            .members()
            .iter()
            .map(|member| {
                prepare_retained_hardcopy_resolution(
                    reads,
                    member.source_key(),
                    member.scope().clone(),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        return PreparedRetainedHardcopyResolution::try_capture(
            RetainedHardcopySourceInput::SourceSet {
                source_set: source_set.clone(),
                members,
            },
        );
    }

    let project_id = reads.model.workspace.content.project.id();
    let design_key = format!(
        "project:{}:cell-view:{}",
        project_id.as_uuid(),
        reads.model.workspace.content.active_key()
    );
    if matches!(
        reads.model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) {
        let active_key = reads.model.workspace.content.active_key();
        let catalog = reads
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&active_key);
        if let Some(sheet) = catalog.and_then(|catalog| {
            catalog
                .sheets()
                .iter()
                .find(|sheet| format!("{design_key}:sheet:{}", sheet.id()) == source_key)
        }) {
            return prepare_schematic_resolution(
                reads,
                schematic_sheet_identity(&active_cell_view_identity(reads)?, sheet)?,
                (catalog.cloned(), Some(sheet.id())),
                false,
                scope,
                Vec::new(),
            );
        }
    }
    if source_key == design_key {
        let identity = active_cell_view_identity(reads)?;
        let Some(view_type) = reads.model.workspace.content.active_view_type() else {
            return Err(HardcopySourceError::UnsupportedDocument(format!(
                "{} is not an open document",
                reads.model.workspace.content.active_display_path()
            )));
        };
        return match view_type {
            ViewType::Schematic | ViewType::Testbench => {
                let active_key = reads.model.workspace.content.active_key();
                let catalog = reads
                    .model
                    .workspace
                    .content
                    .design_management
                    .sheet_catalog(&active_key);
                if matches!(scope, HardcopyScope::AllSheetsOrPanes) {
                    let catalog = catalog.cloned().ok_or_else(|| {
                        HardcopySourceError::InvalidSheetPartition(
                            "all-sheets scope has no governed sheet catalog".to_owned(),
                        )
                    })?;
                    return prepare_schematic_resolution(
                        reads,
                        identity,
                        (Some(catalog), None),
                        true,
                        scope,
                        Vec::new(),
                    );
                }
                if matches!(scope, HardcopyScope::WholeHierarchy) {
                    let catalog =
                        sheets_of(reads.model, &reads.model.workspace.content.active_view);
                    let all_sheets = catalog.is_some();
                    let cells = below.drawn.iter().map(|cell| cell_drawing(reads, cell));
                    return prepare_schematic_resolution(
                        reads,
                        identity,
                        (catalog, None),
                        all_sheets,
                        scope,
                        cells.collect::<Result<_, _>>()?,
                    );
                }
                let active_sheet = catalog.and_then(|catalog| {
                    catalog
                        .active_sheet_id()
                        .map(|sheet_id| (catalog, sheet_id))
                });
                let (identity, sheet_catalog, sheet_id) = match (&scope, active_sheet) {
                    (HardcopyScope::CurrentSheet, Some((catalog, sheet_id))) => {
                        let sheet = catalog.find(sheet_id).ok_or_else(|| {
                            HardcopySourceError::InvalidSheetPartition(format!(
                                "active sheet {sheet_id} is not retained"
                            ))
                        })?;
                        (
                            schematic_sheet_identity(&identity, sheet)?,
                            Some(catalog.clone()),
                            Some(sheet_id),
                        )
                    }
                    // A selection can still hold objects of a sheet that is
                    // not in view; the catalog holds it to the active sheet.
                    (HardcopyScope::Selection, _) => (identity, catalog.cloned(), None),
                    _ => (identity, None, None),
                };
                let sheet = (sheet_catalog, sheet_id);
                prepare_schematic_resolution(reads, identity, sheet, false, scope, Vec::new())
            }
            ViewType::Symbol => {
                let document = reads
                    .model
                    .load_active_symbol_document()
                    .map_err(HardcopySourceError::StaleActiveDocumentAuthority)?;
                PreparedRetainedHardcopyResolution::try_capture(
                    RetainedHardcopySourceInput::Symbol {
                        project_id,
                        identity,
                        document,
                        scope,
                    },
                )
            }
            view_type => Err(HardcopySourceError::UnsupportedDocument(format!(
                "the active {} view cannot be printed",
                view_type.display_name()
            ))),
        };
    }

    if let Some(WorkspaceDocumentId::VisualizationDocument(document_id)) =
        reads.workbench.documents.active(Workspace::Results)
        && let Some((document, page, pane)) =
            active_visualization_document_pane(reads.model, reads.results, *document_id)
        && source_key == visualization_document_pane_source_key(project_id, document.id(), pane.id)
    {
        return prepare_pane_resolution(reads, source_key, document, page, pane, scope);
    }

    if let Some(displayed) = reads
        .results
        .displayed_dataset_view(reads.model, reads.workbench)
        && let Some(run) = reads
            .model
            .simulation
            .retained
            .runs
            .get(displayed.run_index)
    {
        let result_key = format!(
            "project:{}:result-dataset:{}",
            project_id.as_uuid(),
            run.dataset_id
        );
        if source_key == result_key {
            require_active_result_document(reads, run.dataset_id)?;
            let sheet = capture_sheet(reads, run, &displayed)?;
            return PreparedRetainedHardcopyResolution::try_capture(
                RetainedHardcopySourceInput::Results {
                    source_key: source_key.to_owned(),
                    project_id,
                    run: sheet.run,
                    presentation: sheet.presentation,
                    strips: sheet.strips,
                    scope,
                },
            );
        }
    }

    Err(HardcopySourceError::SourceNotRetained(
        source_key.to_owned(),
    ))
}

/// What a results sheet prints from.
struct CapturedSheet {
    run: HardcopyRun,
    presentation: ResultsQuickViewPresentation,
    strips: Vec<DrawnStrip>,
}

/// The sheet `reads` shows of `run`: the strips a sheet of curves draws, or
/// the one analysis another reads.
fn capture_sheet(
    reads: SourceReads<'_>,
    run: &SimulationRun,
    displayed: &DisplayedDatasetView,
) -> Result<CapturedSheet, HardcopySourceError> {
    let viewer = displayed.viewer;
    let curves = viewer_prints_its_strips(viewer);
    let strips = if curves || viewer == ResultViewer::Sweep {
        // The strips are of the run shown, which has to be the open document's.
        let shown = reads.model.simulation.active_run();
        if shown.is_none_or(|shown| shown.dataset_id != run.dataset_id) {
            return Err(HardcopySourceError::StaleActiveDocumentAuthority(format!(
                "Results shows a different run than dataset {}",
                run.dataset_id
            )));
        }
        let strips = reads
            .results
            .drawn_strips(reads.model, reads.workbench)
            .map_err(HardcopySourceError::InvalidVisualizationSource)?;
        if curves && strips.is_empty() {
            return Err(HardcopySourceError::InvalidVisualizationSource(
                "no signal is plotted".to_owned(),
            ));
        }
        strips
    } else {
        Vec::new()
    };
    let mut prepared_run = run.clone();
    prepared_run.analyses = if strips.is_empty() {
        let analysis_index = displayed.primary_analysis_index.ok_or_else(|| {
            HardcopySourceError::UnretainedResult(format!(
                "no saved analysis has results for {}",
                viewer.label()
            ))
        })?;
        let analysis = run.analyses.get(analysis_index).ok_or_else(|| {
            HardcopySourceError::UnretainedResult(format!(
                "active analysis index {analysis_index} is not retained"
            ))
        })?;
        vec![analysis.clone()]
    } else {
        Vec::new()
    };
    Ok(CapturedSheet {
        run: capture_hardcopy_run(reads.results, prepared_run),
        presentation: capture_results_quick_view_presentation(reads)?,
        strips,
    })
}

/// `pane`, or with the scope of all panes every pane of `document` in page
/// order, each captured as the sheet of its run is.
fn prepare_pane_resolution(
    reads: SourceReads<'_>,
    source_key: &str,
    document: &VisualizationDocument,
    page: &Page,
    pane: &Pane,
    scope: HardcopyScope,
) -> Result<PreparedRetainedHardcopyResolution, HardcopySourceError> {
    let project_id = reads.model.workspace.content.project.id();
    let refused = |pane: &Pane, reason: String| HardcopySourceError::PaneNotPrintable {
        pane: pane.title.clone(),
        reason: reason.trim_end_matches('.').to_owned(),
    };
    let all = matches!(scope, HardcopyScope::AllSheetsOrPanes);
    let chosen: Vec<(&Page, &Pane)> = if all {
        document
            .pages()
            .iter()
            .flat_map(|page| {
                let mut panes: Vec<_> = document
                    .panes()
                    .iter()
                    .filter(|pane| pane.page_id == page.id)
                    .collect();
                panes.sort_by_key(|pane| (pane.order, pane.id.get()));
                panes.into_iter().map(move |pane| (page, pane))
            })
            .collect()
    } else {
        vec![(page, pane)]
    };
    let mut sheets = reads
        .results
        .pane_sheets(reads.model, reads.workbench)
        .ok_or_else(|| HardcopySourceError::SourceNotRetained(source_key.to_owned()))?;
    let mut panes = Vec::with_capacity(chosen.len());
    for (page, pane) in chosen {
        let displayed = sheets
            .show(document.id(), pane.id)
            .map_err(|reason| refused(pane, reason))?;
        let shown = SourceReads {
            model: sheets.model(),
            workbench: sheets.workbench(),
            results: sheets.results(),
            parameter_labels: reads.parameter_labels,
            design: reads.design,
        };
        let run = shown
            .model
            .simulation
            .retained
            .runs
            .get(displayed.run_index)
            .ok_or_else(|| refused(pane, RUN_GONE.to_owned()))?;
        if let RetainedHardcopySourceAvailability::Unavailable { reason } =
            quick_result_availability(shown.model, shown.results, run)
        {
            return Err(refused(pane, reason));
        }
        let sheet = capture_sheet(shown, run, &displayed)?;
        panes.push(HardcopyPane {
            source_key: visualization_document_pane_source_key(project_id, document.id(), pane.id),
            title: visualization_pane_title(document, page, pane),
            run: sheet.run,
            presentation: sheet.presentation,
            strips: sheet.strips,
            statements: sheets.statements(),
        });
    }
    let title = match panes.first() {
        Some(pane) if !all => pane.title.clone(),
        _ => compact_display(document.title(), "Result document"),
    };
    let identity = HardcopySourceIdentity::try_new(
        source_key,
        HardcopyDocumentId::try_from_uuid(document.id().as_uuid())
            .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        document.revision(),
        title,
    )?;
    PreparedRetainedHardcopyResolution::try_capture(RetainedHardcopySourceInput::ResultPanes {
        project_id,
        identity,
        panes,
        scope,
    })
}

const RUN_GONE: &str = "its run is no longer in the run history";

fn prepare_schematic_resolution(
    reads: SourceReads<'_>,
    identity: HardcopySourceIdentity,
    (sheet_catalog, sheet_id): (Option<SheetCatalog>, Option<SheetId>),
    all_sheets: bool,
    scope: HardcopyScope,
    cells_below: Vec<HardcopyCellDrawing>,
) -> Result<PreparedRetainedHardcopyResolution, HardcopySourceError> {
    let drawn = reads.model.schematic.editor_ref().design;
    let stimuli = &reads.model.workspace.content.stimulus_library;
    let solved_values = reads.design.map_or_else(Vec::new, |design| {
        let sheets: Vec<Option<SheetId>> = match &sheet_catalog {
            Some(catalog) if all_sheets => {
                let sheets = catalog.sheets().iter();
                sheets.map(|sheet| Some(sheet.id())).collect()
            }
            Some(catalog) => vec![sheet_id.or(catalog.active_sheet_id())],
            None => vec![None],
        };
        design.sheet_values(reads.model, reads.results.cursors().a, &sheets)
    });
    PreparedRetainedHardcopyResolution::try_capture(RetainedHardcopySourceInput::Schematic {
        project_id: reads.model.workspace.content.project.id(),
        identity,
        schematic: stimuli.lettered(drawn).into_owned(),
        selection: reads.model.schematic.session.editor.selection.clone(),
        library_manager: reads.model.library_manager.clone(),
        schematic_buffers: reads.model.workspace.content.schematic_buffers.clone(),
        sheet_catalog,
        sheet_id,
        project_default_drawing_sheet: reads
            .model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .default_format
            .clone(),
        project_title_block_field_values: reads
            .model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .title_block_field_values
            .clone(),
        project_owner_logo: reads
            .model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .owner_logo
            .clone(),
        all_sheets,
        scope,
        parameter_labels: reads.parameter_labels,
        stimulus_marks: stimuli.marks(drawn.document()),
        cells_below,
        solved_values,
    })
}

/// The cells the design uses below the open drawing.
#[derive(Default)]
struct CellsBelow {
    /// Those with a drawing, each once, in the order the design reaches them.
    drawn: Vec<CellViewRef>,
    /// Those whose view the design uses has none, a model's or a missing
    /// cell's, by name.
    without_drawing: Vec<String>,
}

fn cells_below(model: &Model) -> CellsBelow {
    let content = &model.workspace.content;
    let open = &content.active_view;
    let libraries = &model.library_manager;
    let mut below = CellsBelow::default();
    if !matches!(
        content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) {
        return below;
    }
    let Ok(design) = model
        .workspace
        .resolve_hierarchy_below(libraries, open, &model.schematic)
    else {
        return below;
    };
    let mut met = std::collections::HashSet::from([open.key().to_ascii_lowercase()]);
    for binding in design.bindings {
        let cell = binding.reference;
        if !met.insert(cell.key().to_ascii_lowercase()) {
            continue;
        }
        // A part that ends at the engine or in a model file is no cell of a
        // library, and nobody looks for its drawing.
        let is_a_cell = libraries
            .get_library(&cell.library)
            .is_some_and(|library| library.get_cell(&cell.cell).is_some());
        if content.schematic_buffers.contains_key(&cell.key()) {
            below.drawn.push(cell);
        } else if is_a_cell || !binding.status.is_resolved() {
            below.without_drawing.push(cell.display_path());
        }
    }
    below
}

/// A cell below the open one as its pages read it.
fn cell_drawing(
    reads: SourceReads<'_>,
    cell: &CellViewRef,
) -> Result<HardcopyCellDrawing, HardcopySourceError> {
    let content = &reads.model.workspace.content;
    let drawn = content
        .schematic_buffers
        .get(&cell.key())
        .ok_or_else(|| HardcopySourceError::SourceNotRetained(cell.display_path()))?;
    Ok(HardcopyCellDrawing {
        identity: cell_view_identity(reads, cell)?,
        schematic: content.stimulus_library.lettered(drawn).into_owned(),
        sheet_catalog: sheets_of(reads.model, cell),
        stimulus_marks: content.stimulus_library.marks(drawn.document()),
        // A run answers for the occurrence the canvas shows, and a cell the
        // design uses in several places has as many values.
        solved_values: Vec::new(),
    })
}

/// The sheets of `cell`, or none where it has no sheet of its own.
fn sheets_of(model: &Model, cell: &CellViewRef) -> Option<SheetCatalog> {
    let design = &model.workspace.content.design_management;
    let catalog = design.sheet_catalog(&cell.key())?;
    (!catalog.sheets().is_empty()).then(|| catalog.clone())
}

/// `run` as its page reads it, each signal marked by whether the sheet draws
/// it.
fn capture_hardcopy_run(results: &dyn ResultsPort, run: SimulationRun) -> HardcopyRun {
    let dataset = run.dataset_id;
    run.data.map_analyses(|analysis| {
        let mut drawn = vec![false; analysis.waveforms.len()];
        for (at, _) in results.drawn_signals(dataset, &analysis) {
            drawn[at] = true;
        }
        let mut drawn = drawn.into_iter();
        analysis.data.map_waveforms(|waveform| HardcopyWaveform {
            data: waveform.data,
            color: waveform.color,
            visible: drawn.next().unwrap_or(false),
        })
    })
}

/// Per-frame command predicate. This deliberately performs identity and
/// evidence-shape checks only; full digesting and semantic resolution occur
/// when the dialog opens or commits.
#[must_use]
pub fn active_app_hardcopy_source_available(
    model: &Model,
    workbench: &WorkbenchSession,
    results: &dyn ResultsPort,
) -> bool {
    match workbench.current_route().surface_id() {
        SurfaceId::Design => {
            matches!(
                workbench.documents.active(Workspace::Design),
                Some(WorkspaceDocumentId::CellView(reference))
                    if reference == &model.workspace.content.active_view
            ) && matches!(
                model.workspace.content.active_view_type(),
                Some(ViewType::Schematic | ViewType::Testbench | ViewType::Symbol)
            )
        }
        SurfaceId::Results => match workbench.documents.active(Workspace::Results) {
            Some(WorkspaceDocumentId::ResultDataset(dataset)) => model
                .simulation
                .retained
                .run_by_dataset_id(*dataset)
                .is_some_and(|run| quick_result_availability(model, results, run).is_available()),
            Some(WorkspaceDocumentId::VisualizationDocument(document_id)) => {
                active_visualization_document_pane(model, results, *document_id).is_some_and(
                    |(document, _, pane)| {
                        visualization_document_pane_availability(model, document, pane)
                            .is_available()
                    },
                )
            }
            _ => false,
        },
        _ => false,
    }
}

pub fn quick_result_availability(
    model: &Model,
    results: &dyn ResultsPort,
    run: &SimulationRun,
) -> RetainedHardcopySourceAvailability {
    let unavailable = |reason: String| RetainedHardcopySourceAvailability::Unavailable { reason };
    if !run.lifecycle.is_terminal() {
        return unavailable(format!(
            "dataset {} belongs to a non-terminal run",
            run.dataset_id
        ));
    }
    let viewer = results.result_viewer();
    if let Some(of_strips) = strips_of(viewer) {
        let mut offered = false;
        for analysis in &run.analyses {
            if !analysis.success || !of_strips(analysis) {
                continue;
            }
            offered = true;
            let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
            if draws_a_curve(results, run, analysis) || results.plots_an_expression(key) {
                return RetainedHardcopySourceAvailability::Available;
            }
        }
        return unavailable(if offered {
            "no signal is plotted".to_owned()
        } else {
            format!("no saved analysis has results for {}", viewer.label())
        });
    }
    let Some(index) = quick_result_analysis_index(model, run, viewer) else {
        return unavailable(format!(
            "no saved analysis has results for {}",
            viewer.label()
        ));
    };
    let Some(analysis) = run.analyses.get(index) else {
        return unavailable(format!("active analysis index {index} is not retained"));
    };
    if !analysis.success {
        return unavailable(format!(
            "active analysis {} was not successful",
            analysis.id
        ));
    }
    // A spectrum and an eye are made of one record of so many samples.
    let one_record = |least: usize, named: Option<String>| {
        named_signal(&analysis.waveforms, named.as_deref())
            .is_some_and(|signal| signal.x.len() >= least && signal.x.len() == signal.y.len())
    };
    let drawn_signals = || results.drawn_signals(run.dataset_id, analysis);
    let available = match viewer {
        // Answered above, strip by strip.
        ResultViewer::Waves
        | ResultViewer::DcSweep
        | ResultViewer::Bode
        | ResultViewer::NoiseContrib => false,
        ResultViewer::Fft => one_record(
            rspice_results_ui::fft::MIN_FFT_SAMPLES,
            results.viewer_reading(model).fft_source,
        ),
        ResultViewer::HarmonicBalance => {
            drawn_signals().next().is_some() && harmonic_spectrum_is_renderable(analysis, |_| {})
        }
        ResultViewer::PhaseNoise => phase_noise_is_renderable(analysis, |_| {}),
        ResultViewer::Eye => one_record(8, shown_eye_fold(model, results).source),
        ResultViewer::Hist => matches!(
            analysis.family_metadata.as_ref(),
            Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, .. })
                if rspice_results_ui::histogram::state::measurement_index(
                    results.histogram_selection(), 0,
                    &variables.iter().map(|variable| variable.name.as_str()).collect::<Vec<_>>(),
                ).and_then(|index| variables.get(index))
                    .is_some_and(|variable| !variable.samples.is_empty())
        ),
        // The sheet's own rule: a stability run's loop gain, kept as two
        // real traces, or a retained complex response.
        ResultViewer::Nyquist => analysis_supports_viewer(viewer, analysis, |_| {}),
        ResultViewer::Smith => smith_analysis_is_renderable(analysis, |_| {}),
        ResultViewer::SParameters => analysis_supports_viewer(viewer, analysis, |_| {}),
        // A table sheet prints the table it shows, so it offers Print only
        // while it shows one.
        ResultViewer::NetworkMatrix => {
            analysis_supports_viewer(viewer, analysis, |_| {})
                && results.sheet_table_is_printable(model)
        }
        ResultViewer::Polar => drawn_signals().any(|(_, waveform)| {
            waveform.complex.as_ref().is_some_and(|complex| {
                !complex.real.is_empty() && complex.real.len() == complex.imag.len()
            })
        }),
        // The population itself is the printable evidence, so either half of
        // it — the sampled variables or what the trials measured — is enough.
        ResultViewer::Scatter | ResultViewer::BoxViolin => matches!(
            analysis.family_metadata.as_ref(),
            Some(AnalysisResultFamilyMetadata::MonteCarlo { variables, member_measurements, .. })
                if member_measurements.len() >= 2
                    || variables.iter().any(|variable| variable.samples.len() >= 2)
        ),
        ResultViewer::Op => {
            analysis.dc_op.is_some()
                || analysis
                    .device_op
                    .as_ref()
                    .is_some_and(|report| !report.is_empty())
                || matches!(
                    analysis.result_payload.as_ref(),
                    Some(AnalysisResultPayload::OperatingPoint { .. })
                )
        }
        // Two families rank contributions to one number, and both have an
        // exact semantic table to print.
        ResultViewer::Contribution => matches!(
            analysis.result_payload.as_ref(),
            Some(
                AnalysisResultPayload::Sensitivity { .. }
                    | AnalysisResultPayload::SensitivityStudy { .. }
                    | AnalysisResultPayload::DcMismatch { .. }
            )
        ),
        ResultViewer::TransferFunction => matches!(
            analysis.result_payload.as_ref(),
            Some(AnalysisResultPayload::TransferFunction { .. })
        ),
        ResultViewer::PoleZero => matches!(
            analysis.result_payload.as_ref(),
            Some(AnalysisResultPayload::PoleZero { .. })
        ),
        ResultViewer::Floquet => matches!(
            analysis.result_payload.as_ref(),
            Some(AnalysisResultPayload::PssFloquet { .. })
        ),
        ResultViewer::Table => results.sheet_table_is_printable(model),
        // The sheet lists the events the run kept, or what its checks said.
        ResultViewer::Events => {
            analysis.data.checks.has_messages()
                || matches!(
                    analysis.result_payload.as_ref(),
                    Some(AnalysisResultPayload::TransientEvents {
                        digital_traces,
                        real_traces,
                        ..
                    }) if !digital_traces.is_empty() || !real_traces.is_empty()
                )
        }
        ResultViewer::Optimization => matches!(
            analysis.family_metadata.as_ref(),
            Some(AnalysisResultFamilyMetadata::Optimization { iterations, .. })
                if !iterations.is_empty()
        ),
        ResultViewer::Sweep => rspice_results::sweep_table::is_sweep_point(analysis),
    };
    if available {
        RetainedHardcopySourceAvailability::Available
    } else {
        unavailable(format!("{} shows nothing to draw", viewer.label()))
    }
}

/// Which analyses the strips of `viewer` stand for, on a sheet of strips that
/// draw the signals plotted; `None` for any other sheet.
fn strips_of(viewer: ResultViewer) -> Option<fn(&AnalysisResult) -> bool> {
    match viewer {
        ResultViewer::Waves => Some(|analysis| analysis.analysis_type.is_time_domain()),
        ResultViewer::DcSweep => Some(|analysis| analysis.analysis_type == AnalysisType::DcSweep),
        ResultViewer::Bode => Some(|analysis| bode_analysis_is_renderable(analysis, |_| {})),
        ResultViewer::NoiseContrib => Some(|analysis| {
            ordinary_noise_spectrum_is_renderable(analysis, |_| {})
                || qpnoise_spectrum_is_renderable(analysis)
        }),
        _ => None,
    }
}

/// Whether the sheet draws a curve of `analysis`.
fn draws_a_curve(
    results: &dyn ResultsPort,
    run: &SimulationRun,
    analysis: &AnalysisResult,
) -> bool {
    analysis.success
        && results
            .drawn_signals(run.dataset_id, analysis)
            .any(|(_, signal)| !signal.x.is_empty() && signal.x.len() == signal.y.len())
}

fn quick_result_analysis_index(
    model: &Model,
    run: &SimulationRun,
    viewer: ResultViewer,
) -> Option<usize> {
    let globally_selected = (model.simulation.active_run_index()
        == model
            .simulation
            .retained
            .runs
            .iter()
            .position(|candidate| candidate.dataset_id == run.dataset_id))
    .then_some(model.simulation.view.active_analysis_idx)
    .flatten();
    match viewer {
        // The sheet's binding: the selected analysis when it measured a loop
        // gain, else the run's first that did. A run that measured none
        // prints the selected complex response.
        ResultViewer::Nyquist => {
            let loop_gain = |analysis: &AnalysisResult| {
                analysis.success
                    && rspice_results::nyquist::loop_gain_traces(
                        analysis.analysis_type,
                        &analysis.waveforms,
                    )
                    .is_some()
            };
            globally_selected
                .filter(|&index| run.analyses.get(index).is_some_and(loop_gain))
                .or_else(|| run.analyses.iter().position(loop_gain))
                .or_else(|| {
                    globally_selected
                        .filter(|&index| {
                            run.analyses.get(index).is_some_and(|analysis| {
                                analysis_supports_viewer(viewer, analysis, |_| {})
                            })
                        })
                        .or_else(|| {
                            run.analyses.iter().position(|analysis| {
                                analysis_supports_viewer(viewer, analysis, |_| {})
                            })
                        })
                })
        }
        ResultViewer::PhaseNoise => globally_selected
            .filter(|&index| {
                run.analyses
                    .get(index)
                    .is_some_and(|analysis| phase_noise_is_renderable(analysis, |_| {}))
            })
            .or_else(|| {
                run.analyses
                    .iter()
                    .position(|analysis| phase_noise_is_renderable(analysis, |_| {}))
            }),
        ResultViewer::HarmonicBalance => globally_selected
            .filter(|&index| {
                run.analyses
                    .get(index)
                    .is_some_and(|analysis| harmonic_spectrum_is_renderable(analysis, |_| {}))
            })
            .or_else(|| {
                run.analyses
                    .iter()
                    .position(|analysis| harmonic_spectrum_is_renderable(analysis, |_| {}))
            }),
        _ => globally_selected
            .filter(|&index| {
                run.analyses
                    .get(index)
                    .is_some_and(|analysis| analysis_supports_viewer(viewer, analysis, |_| {}))
            })
            .or_else(|| {
                run.analyses
                    .iter()
                    .position(|analysis| analysis_supports_viewer(viewer, analysis, |_| {}))
            }),
    }
}

pub fn active_visualization_document_pane<'m>(
    model: &'m Model,
    results: &dyn ResultsPort,
    document_id: crate::product::ResultDocumentId,
) -> Option<(&'m VisualizationDocument, &'m Page, &'m Pane)> {
    let document = model
        .workspace
        .content
        .visualization_document(document_id)?;
    if let Some(pane) = results
        .persistent_document_pane(document_id)
        .and_then(|pane_id| document.panes().iter().find(|pane| pane.id == pane_id))
        && let Some(page) = document.pages().iter().find(|page| page.id == pane.page_id)
    {
        return Some((document, page, pane));
    }
    let selected_page_id = results
        .persistent_document_page(document_id)
        .filter(|selected| document.pages().iter().any(|page| page.id == *selected))
        .or_else(|| document.pages().first().map(|page| page.id))?;
    let page = document
        .pages()
        .iter()
        .find(|page| page.id == selected_page_id)?;
    let pane = document
        .panes()
        .iter()
        .filter(|pane| pane.page_id == page.id)
        .min_by_key(|pane| (pane.order, pane.id.get()))?;
    Some((document, page, pane))
}

/// Whether the pane has a result to print. What its sheet makes of the result
/// is read when the page is taken.
fn visualization_document_pane_availability(
    model: &Model,
    document: &VisualizationDocument,
    pane: &Pane,
) -> RetainedHardcopySourceAvailability {
    let unavailable = |reason: &str| RetainedHardcopySourceAvailability::Unavailable {
        reason: reason.to_owned(),
    };
    let Some(binding) = pane.binding else {
        return unavailable("the pane shows no result yet");
    };
    let retained = &model.simulation.retained;
    let Some(run) = retained.run_by_dataset_id(binding.dataset.dataset_id) else {
        return unavailable(RUN_GONE);
    };
    let bound = run.analyses.iter().find(|analysis| {
        AnalysisPresentationKey::new(run.dataset_id, analysis).retained_instance_id()
            == binding.analysis_id
    });
    if bound.is_none_or(|analysis| !analysis.success) {
        return unavailable("its run kept no result of the analysis it shows");
    }
    let Some(viewer) = ResultViewer::from_viewer_document_id(&pane.viewer_id) else {
        return unavailable("the pane needs a sheet this version of RSpice does not have");
    };
    // The sheets that draw the signals a pane lists, and no other.
    let draws_its_list = viewer_uses_wave_stack(viewer) || viewer == ResultViewer::SParameters;
    let mut traces = document.traces().iter();
    if draws_its_list && !traces.any(|trace| trace.pane_id == pane.id && trace.visible) {
        return unavailable("no signal is plotted");
    }
    RetainedHardcopySourceAvailability::Available
}

fn active_cell_view_identity(
    reads: SourceReads<'_>,
) -> Result<HardcopySourceIdentity, HardcopySourceError> {
    cell_view_identity(reads, &reads.model.workspace.content.active_view)
}

fn cell_view_identity(
    reads: SourceReads<'_>,
    cell: &CellViewRef,
) -> Result<HardcopySourceIdentity, HardcopySourceError> {
    let project_id = reads.model.workspace.content.project.id();
    let view_key = cell.key();
    let mut identity_material = b"rspice-cell-view-hardcopy-v1:".to_vec();
    identity_material.extend_from_slice(view_key.as_bytes());
    let document_control = &reads
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .document_control;
    let revision = document_control.revision_index();
    let date = &document_control.revision_date_utc;
    HardcopySourceIdentity::try_new(
        format!("project:{}:cell-view:{view_key}", project_id.as_uuid()),
        HardcopyDocumentId::try_from_uuid(Uuid::new_v5(&project_id.as_uuid(), &identity_material))
            .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        reads.model.workspace.content.project.revision(),
        cell.display_path(),
    )?
    .with_publication(HardcopyPublicationIdentity::try_new(
        reads.model.workspace.content.project.name(),
        cell.display_path(),
        (!revision.is_empty()).then(|| revision.to_owned()),
        (!date.is_empty()).then(|| date.clone()),
    )?)
}

fn require_active_result_document(
    reads: SourceReads<'_>,
    expected_dataset: DatasetId,
) -> Result<(), HardcopySourceError> {
    match reads.workbench.documents.active(Workspace::Results) {
        Some(WorkspaceDocumentId::ResultDataset(dataset)) if *dataset == expected_dataset => Ok(()),
        Some(_) => Err(HardcopySourceError::StaleActiveDocumentAuthority(format!(
            "the Results workspace shows a different document than dataset {expected_dataset}"
        ))),
        None => Err(HardcopySourceError::NoActiveDocumentAuthority(
            "result dataset",
        )),
    }
}

#[cfg(test)]
mod test_support;
#[cfg(test)]
pub(crate) use test_support::{
    resolve_blank_schematic_sheet, resolve_blank_schematic_sheet_with_format,
};
#[cfg(test)]
mod tests;

#[cfg(test)]
use crate::state::{Point, SymbolShape};
