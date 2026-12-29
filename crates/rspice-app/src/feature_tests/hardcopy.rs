//! The hardcopy feature observed through the session or a whole
//! application: the cases that build the application state, read the
//! product's own commands, or print what the Results workspace shows beside
//! the hardcopy's own state.

#[cfg(not(target_arch = "wasm32"))]
mod authored_sheet_output;
#[cfg(not(target_arch = "wasm32"))]
mod content_options;
#[cfg(not(target_arch = "wasm32"))]
mod export_names;

#[cfg(not(target_arch = "wasm32"))]
mod histogram_publication;
mod publish;
mod render;
mod solved_values;
mod sources;
mod worker;

use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::HardcopyParts;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::{
    SourceReads, prepare_retained_hardcopy_resolution,
};
use rspice_hardcopy::sources::{HardcopySemanticDocument, ResolvedHardcopyDocument, SemanticPlot};
use rspice_hardcopy_contract::HardcopyScope;
use rspice_hardcopy_contract::sources::HardcopySourceError;

/// The source reads `state` holds: its model, its session's open documents
/// and what the results workspace shows.
pub(crate) fn source_reads(state: &AppState) -> SourceReads<'_> {
    SourceReads {
        model: &state.model,
        workbench: &state.workbench,
        results: &*state.results,
        parameter_labels: state.design.schematic_visibility.parameter_labels,
        design: Some(&*state.design),
    }
}

/// Resolve `source_key` the way the hardcopy dialog's worker does: prepare
/// the exact retained owner, then resolve that owned snapshot.
pub(crate) fn resolve_retained_hardcopy_source(
    state: &AppState,
    source_key: &str,
    scope: HardcopyScope,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    prepare_retained_hardcopy_resolution(source_reads(state), source_key, scope)?.resolve_owned()
}

/// The workflow's parts over `app`, for a test that drives the workflow
/// without the feature's context.
pub(crate) fn hardcopy_parts(app: &mut RSpiceApp) -> HardcopyParts<'_> {
    HardcopyParts {
        dialog: &mut app.state.hardcopy.hardcopy,
        model: &mut app.state.model,
        workbench: &mut app.state.workbench,
        results: &*app.state.results,
        design: &*app.state.design,
        export_io: app.export_workflow_io.as_ref(),
    }
}

/// The plot a printed sheet opens with: the page itself, or the first page of
/// a sheet whose tables follow its plot.
pub(crate) fn opening_plot(resolved: &ResolvedHardcopyDocument) -> &SemanticPlot {
    let page = match resolved.semantic_document() {
        HardcopySemanticDocument::Aggregate(pages) => &pages.children[0].document,
        page => page,
    };
    let HardcopySemanticDocument::Plot(plot) = page else {
        panic!("the sheet opens with a plot")
    };
    plot
}
