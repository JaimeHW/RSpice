//! The panes of a result document as pages: each pane as its sheet draws it,
//! with what the bar above it states listed under its plot.

use super::result_documents::{join_pages, resolve_results_sheet};
use super::result_summary::lay_out_tables;
use super::result_view::{LINE_DROP_UM, foot_of, page_bounds};
use super::*;
use rspice_design_model::design_management::wrapped_lines;
use rspice_results::drawn_strip::DrawnStrip;
use rspice_vocabulary::product::ProjectId;

/// A pane of a result document as the sheet that draws it has it.
pub struct HardcopyPane {
    pub source_key: String,
    /// What its page is called.
    pub title: String,
    /// The run it draws, with the one analysis its sheet reads, or none where
    /// `strips` name their samples themselves.
    pub run: HardcopyRun,
    pub presentation: ResultsQuickViewPresentation,
    pub strips: Vec<DrawnStrip>,
    /// What the bar above it states: the plotted signals its run does not
    /// have, and what its measurements read.
    pub statements: Vec<String>,
}

/// The most statements listed under a plot. More of them would shrink it, so
/// they take a page of their own after it.
const STATEMENTS_UNDER_A_PLOT: usize = 8;
/// A statement is lettered as a plot's captions are.
const STATEMENT_TEXT_UM: u64 = 2_300;

/// Every pane on pages of its own, in the order handed over.
pub fn resolve_result_panes(
    identity: HardcopySourceIdentity,
    project_id: ProjectId,
    panes: Vec<HardcopyPane>,
    scope: HardcopyScope,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    let mut pages = Vec::with_capacity(panes.len());
    for pane in panes {
        pages.extend(pages_of_a_pane(project_id, pane)?);
    }
    if pages.len() == 1
        && let Some(page) = pages.pop()
    {
        return page.identified(identity, scope);
    }
    let document = (identity.document_id, identity.revision);
    join_pages(identity, &document, scope, pages)
}

fn pages_of_a_pane(
    project_id: ProjectId,
    pane: HardcopyPane,
) -> Result<Vec<ResolvedHardcopyDocument>, HardcopySourceError> {
    let sheet = resolve_results_sheet(
        pane.source_key.clone(),
        project_id,
        HardcopyScope::ActivePlotDocument,
        &pane.run,
        &pane.presentation,
        &pane.strips,
    )?;
    let mut pages = sheet.into_pages(&HardcopyScope::ActivePlotDocument)?;
    if !pane.statements.is_empty() {
        let under_a_plot = pane.statements.len() <= STATEMENTS_UNDER_A_PLOT;
        match pages.first_mut() {
            Some(first) if under_a_plot && first.is_a_plot() => {
                *first = stated(first.clone(), &pane.statements)?;
            }
            _ => pages.extend(statement_pages(&pane, project_id)?),
        }
    }
    let count = pages.len();
    let pages = pages.into_iter().enumerate().map(|(index, page)| {
        let place = if count > 1 {
            format!(" ({} of {count})", index + 1)
        } else {
            String::new()
        };
        let identity = page.identity_called(format!("{}{place}", pane.title))?;
        page.identified(identity, HardcopyScope::ActivePlotDocument)
    });
    pages.collect()
}

/// `page` with the statements listed under its plot, a line each and as many
/// more as a long one takes.
fn stated(
    page: ResolvedHardcopyDocument,
    statements: &[String],
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    let identity = page.identity_called(page.authority.display_name().to_owned())?;
    let (digest, kind) = (
        page.authority.content_digest(),
        page.authority.document_kind(),
    );
    let mut document = page.semantic_document;
    if let HardcopySemanticDocument::Plot(plot) = &mut document {
        let measure = (PLOT_WIDTH_UM - 2 * PLOT_INSET_UM).unsigned_abs();
        let holds =
            |line: &str| set_width(rspice_fonts::Role::Sans, line, STATEMENT_TEXT_UM) <= measure;
        let mut y = foot_of(plot);
        for line in statements
            .iter()
            .flat_map(|text| wrapped_lines(text, holds))
        {
            y += LINE_DROP_UM;
            plot.captions.push(SemanticPlotCaption::new(
                line.to_owned(),
                SemanticPoint::new(PLOT_INSET_UM, y),
            ));
        }
    }
    let bounds = page_bounds(&document)?;
    let digest = canonical_digest(b"rspice-hardcopy-result-pane-v1", &(digest, &document))?;
    resolve_semantic_source(
        identity,
        digest,
        kind,
        HardcopyScope::ActivePlotDocument,
        document,
        bounds,
    )
}

/// The statements as a table on pages of their own, after what the pane shows.
fn statement_pages(
    pane: &HardcopyPane,
    project_id: ProjectId,
) -> Result<Vec<ResolvedHardcopyDocument>, HardcopySourceError> {
    let table = SemanticTable {
        title: String::new(),
        columns: vec!["Measurements".to_owned()],
        rows: pane
            .statements
            .iter()
            .map(|text| vec![text.clone()])
            .collect(),
    };
    let pages = lay_out_tables(&pane.title, &[table]);
    let pages = pages.into_iter().enumerate().map(|(index, items)| {
        let source_key = format!("{}:statements:{index}", pane.source_key);
        let document_id = uuid::Uuid::new_v5(&project_id.as_uuid(), source_key.as_bytes());
        let page = HardcopySemanticDocument::ResultSummary(Box::new(SemanticResultSummary {
            viewer: pane.presentation.viewer(),
            items,
        }));
        let digest = canonical_digest(b"rspice-hardcopy-result-pane-statements-v1", &page)?;
        let bounds = page_bounds(&page)?;
        resolve_semantic_source(
            HardcopySourceIdentity::try_new(
                source_key,
                HardcopyDocumentId::try_from_uuid(document_id)
                    .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
                rspice_vocabulary::product::ObjectRevision::INITIAL,
                pane.title.clone(),
            )?,
            digest,
            HardcopyDocumentKind::PlotOrWorksheet,
            HardcopyScope::ActivePlotDocument,
            page,
            bounds,
        )
    });
    pages.collect()
}
