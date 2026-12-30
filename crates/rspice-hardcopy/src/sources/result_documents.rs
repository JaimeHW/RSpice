//! The pages of a results sheet, one by one and joined.

use super::result_view::{page_bounds, strip_plots, table_pages, with_fact_row};
use super::*;
use rspice_results::{drawn_strip::DrawnStrip, run::SimulationRun};
use rspice_vocabulary::product::{ObjectRevision, ProjectId};
use uuid::Uuid;

fn require_terminal_run<A>(run: &SimulationRun<A>) -> Result<(), HardcopySourceError> {
    if !run.lifecycle.is_terminal() {
        return Err(HardcopySourceError::UnretainedResult(format!(
            "dataset {} belongs to a non-terminal run",
            run.dataset_id,
        )));
    }
    Ok(())
}

/// A page of a strip: what is on it and, where the strip takes several, its place among them.
struct StripPage<'a> {
    strip: &'a DrawnStrip,
    page: HardcopySemanticDocument,
    place: Option<(usize, usize)>,
}

/// Resolve a results sheet: the strips it draws, or the one analysis it reads.
pub fn resolve_results_sheet(
    source_key: String,
    project_id: ProjectId,
    scope: HardcopyScope,
    run: &HardcopyRun,
    presentation: &ResultsQuickViewPresentation,
    strips: &[DrawnStrip],
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    if !strips.is_empty() {
        let run = run.as_ref();
        return resolve_results_strips(source_key, project_id, scope, run, presentation, strips);
    }
    let analysis = run.analyses.first().ok_or_else(|| {
        HardcopySourceError::UnretainedResult("prepared result lost its exact analysis".to_owned())
    })?;
    if !run.lifecycle.is_terminal() || !analysis.success {
        return Err(HardcopySourceError::UnretainedResult(
            "prepared result is not terminal and successful".to_owned(),
        ));
    }
    let visible = |waveform: &HardcopyWaveform| waveform.visible;
    resolve_results_quick_view_parts(
        source_key,
        project_id,
        scope,
        &RetainedQuickViewSource::try_new(run.as_ref(), analysis.id, visible)?,
        presentation,
    )
}

/// Resolve the strips a sheet of curves draws, each on a page of its own as the sheet draws it: a
/// family of any size is one strip. One with more lanes and panes than a page can show legibly
/// runs over as many as it takes, and the tables the sheet shows beside it follow it.
pub fn resolve_results_strips<A>(
    source_key: String,
    project_id: ProjectId,
    scope: HardcopyScope,
    run: &SimulationRun<A>,
    presentation: &ResultsQuickViewPresentation,
    strips: &[DrawnStrip],
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    if !matches!(
        &scope,
        HardcopyScope::ActivePlotDocument | HardcopyScope::ActiveDocument
    ) {
        return Err(HardcopySourceError::UnsupportedScope(scope));
    }
    require_terminal_run(run)?;
    presentation.validate()?;
    let mut pages = Vec::with_capacity(strips.len());
    for strip in strips {
        pages.extend(pages_of(strip, presentation)?);
    }
    if pages.is_empty() {
        return Err(HardcopySourceError::MissingViewerEvidence(
            "visible plot series",
        ));
    }
    let viewer = presentation.viewer();
    let count = pages.len();
    if count == 1
        && let Some(page) = pages.pop()
    {
        return resolve_strip_page(source_key, project_id, scope, run, viewer, page);
    }
    let pages = pages
        .into_iter()
        .enumerate()
        .map(|(index, page)| {
            let source_key = format!("{source_key}:strip:{index}");
            let scope = HardcopyScope::ActivePlotDocument;
            resolve_strip_page(source_key, project_id, scope, run, viewer, page)
        })
        .collect::<Result<Vec<_>, _>>()?;
    join_pages(
        results_strips_identity(&source_key, project_id, run, viewer, strips)?,
        &(run.dataset_id, run.run_id, viewer),
        scope,
        pages,
    )
}

/// The `pages` as one document, each printing on a sheet of its own. `of`
/// names what they are the pages of.
pub(super) fn join_pages(
    identity: HardcopySourceIdentity,
    of: &impl serde::Serialize,
    scope: HardcopyScope,
    pages: Vec<ResolvedHardcopyDocument>,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    let count = pages.len();
    let kind = pages
        .first()
        .map_or(HardcopyDocumentKind::PlotOrWorksheet, |page| {
            page.authority().document_kind()
        });
    let mut children = Vec::with_capacity(count);
    let mut next_y_um = 0_i64;
    let mut maximum_width_um = 0_i64;
    for (index, resolved) in pages.into_iter().enumerate() {
        let bounds = resolved.bounds();
        let span = |low: i64, high: i64| {
            high.checked_sub(low)
                .ok_or(HardcopySourceError::CoordinateOverflow)
        };
        let height = span(bounds.minimum.y_um, bounds.maximum.y_um)?;
        maximum_width_um = maximum_width_um.max(span(bounds.minimum.x_um, bounds.maximum.x_um)?);
        if index > 0 {
            next_y_um = next_y_um
                .checked_add(PAGE_GAP_UM)
                .ok_or(HardcopySourceError::CoordinateOverflow)?;
        }
        children.push(resolved.into_aggregate_child(
            u32::try_from(index).map_err(|_| HardcopySourceError::CoordinateOverflow)?,
            SemanticPoint::new(0, next_y_um),
            Some(format!("{} of {count}", index + 1)),
        ));
        next_y_um = next_y_um
            .checked_add(height)
            .ok_or(HardcopySourceError::CoordinateOverflow)?;
    }
    let source_set_digest = canonical_digest(
        b"rspice-hardcopy-joined-page-set-v1",
        &(
            of,
            children
                .iter()
                .map(|child| child.content_digest)
                .collect::<Vec<_>>(),
        ),
    )?;
    let semantic_document = HardcopySemanticDocument::Aggregate(SemanticAggregate {
        source_set_digest,
        children,
    });
    let content_digest = canonical_digest(
        b"rspice-hardcopy-joined-pages-v1",
        &(of, &semantic_document),
    )?;
    resolve_semantic_source(
        identity,
        content_digest,
        kind,
        scope,
        semantic_document,
        SemanticBounds::try_new(
            SemanticPoint::new(0, 0),
            SemanticPoint::new(maximum_width_um, next_y_um),
        )?,
    )
}

/// The pages of `strip`, the figures of its card under the first and the sheet's tables after
/// them.
fn pages_of<'a>(
    strip: &'a DrawnStrip,
    presentation: &ResultsQuickViewPresentation,
) -> Result<Vec<StripPage<'a>>, HardcopySourceError> {
    let (viewer, sheet) = (presentation.viewer(), &presentation.sheet);
    let overlay = RetainedQuickViewOverlay::of_strip(strip)?;
    let mut plots = strip_plots(viewer, strip, &overlay, presentation.units)?.into_iter();
    let first = plots
        .next()
        .map(|plot| with_fact_row(plot, sheet.figures_of(strip.analysis_id)));
    let pages: Vec<HardcopySemanticDocument> = first
        .into_iter()
        .chain(plots)
        .map(HardcopySemanticDocument::Plot)
        .chain(table_pages(
            viewer,
            (strip.analysis_id, &strip.title),
            sheet,
        ))
        .collect();
    let count = pages.len();
    let pages = pages
        .into_iter()
        .enumerate()
        .map(|(index, page)| StripPage {
            strip,
            page,
            place: (count > 1).then_some((index + 1, count)),
        });
    Ok(pages.collect())
}

fn resolve_strip_page<A>(
    source_key: String,
    project_id: ProjectId,
    scope: HardcopyScope,
    run: &SimulationRun<A>,
    viewer: ResultViewer,
    page: StripPage<'_>,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    let StripPage { strip, page, place } = page;
    let bounds = page_bounds(&page)?;
    let content_digest = canonical_digest(
        b"rspice-hardcopy-results-strip-v1",
        &(run.dataset_id, run.run_id, strip.analysis_id, viewer, &page),
    )?;
    let strips = std::slice::from_ref(strip);
    resolve_semantic_source(
        strips_identity(&source_key, project_id, run, viewer, (strips, place))?,
        content_digest,
        HardcopyDocumentKind::PlotOrWorksheet,
        scope,
        page,
        bounds,
    )
}

/// What a page of `strips` is and is called: the sheet, its run and, for one strip, what it draws,
/// as the sheet's own bar names them.
pub fn results_strips_identity<A>(
    source_key: &str,
    project_id: ProjectId,
    run: &SimulationRun<A>,
    viewer: ResultViewer,
    strips: &[DrawnStrip],
) -> Result<HardcopySourceIdentity, HardcopySourceError> {
    strips_identity(source_key, project_id, run, viewer, (strips, None))
}

/// [`results_strips_identity`], for one strip of which this is the page at `place`.
fn strips_identity<A>(
    source_key: &str,
    project_id: ProjectId,
    run: &SimulationRun<A>,
    viewer: ResultViewer,
    (strips, place): (&[DrawnStrip], Option<(usize, usize)>),
) -> Result<HardcopySourceIdentity, HardcopySourceError> {
    let mut identity_name = b"rspice-results-strips-v1".to_vec();
    identity_name.extend_from_slice(source_key.as_bytes());
    identity_name.extend_from_slice(viewer.label().as_bytes());
    identity_name.extend_from_slice(run.dataset_id.as_uuid().as_bytes());
    identity_name.extend_from_slice(run.run_id.as_uuid().as_bytes());
    for strip in strips {
        identity_name.extend_from_slice(&strip.analysis_id.to_be_bytes());
    }
    let place = place.map_or_else(String::new, |(page, of)| format!(" ({page} of {of})"));
    let title = match strips {
        [strip] => {
            [viewer.tab_label(), run.label.trim(), strip.title.trim()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" \u{b7} ")
                + &place
        }
        _ => format!("Results \u{b7} {} \u{b7} {}", run.label, viewer.label()),
    };
    HardcopySourceIdentity::try_new(
        source_key,
        HardcopyDocumentId::try_from_uuid(Uuid::new_v5(&project_id.as_uuid(), &identity_name))
            .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?,
        ObjectRevision::INITIAL,
        title,
    )
}
