//! Run-level publications over retained analysis evidence and frozen specifications.

use super::result_view::{drawn_bounds, strip_plots, with_fact_row};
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

/// A page of a strip: what is on it and, where the strip runs over several, its place among them.
struct StripPage<'a> {
    strip: &'a DrawnStrip,
    plot: SemanticPlot,
    place: Option<(usize, usize)>,
}

/// Resolve the strips a sheet of curves draws, each on a page of its own as the sheet draws it: a
/// family of any size is one strip. One with more lanes and panes than a page can show legibly
/// runs over as many as it takes.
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
    let mut children = Vec::with_capacity(count);
    let mut next_y_um = 0_i64;
    let mut maximum_width_um = 0_i64;
    for (index, page) in pages.into_iter().enumerate() {
        let resolved = resolve_strip_page(
            format!("{source_key}:strip:{index}"),
            project_id,
            HardcopyScope::ActivePlotDocument,
            run,
            viewer,
            page,
        )?;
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
        b"rspice-hardcopy-results-strip-set-v1",
        &(
            run.dataset_id,
            presentation.viewer(),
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
        b"rspice-hardcopy-results-strips-v1",
        &(run.dataset_id, run.run_id, &semantic_document),
    )?;
    resolve_semantic_source(
        results_strips_identity(&source_key, project_id, run, presentation.viewer(), strips)?,
        content_digest,
        HardcopyDocumentKind::PlotOrWorksheet,
        scope,
        semantic_document,
        SemanticBounds::try_new(
            SemanticPoint::new(0, 0),
            SemanticPoint::new(maximum_width_um, next_y_um),
        )?,
    )
}

/// The pages of `strip`, the figures of its card under the first.
fn pages_of<'a>(
    strip: &'a DrawnStrip,
    presentation: &ResultsQuickViewPresentation,
) -> Result<Vec<StripPage<'a>>, HardcopySourceError> {
    let overlay = RetainedQuickViewOverlay::of_strip(strip)?;
    let plots = strip_plots(presentation.viewer(), strip, &overlay)?;
    let count = plots.len();
    let pages = plots
        .into_iter()
        .enumerate()
        .map(|(index, plot)| StripPage {
            strip,
            plot: if index == 0 {
                with_fact_row(plot, presentation.sheet.figures_of(strip.analysis_id))
            } else {
                plot
            },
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
    let StripPage { strip, plot, place } = page;
    let bounds = drawn_bounds(&plot)?;
    let semantic_document = HardcopySemanticDocument::Plot(plot);
    let content_digest = canonical_digest(
        b"rspice-hardcopy-results-strip-v1",
        &(
            run.dataset_id,
            run.run_id,
            strip.analysis_id,
            viewer,
            &semantic_document,
        ),
    )?;
    let strips = std::slice::from_ref(strip);
    resolve_semantic_source(
        strips_identity(&source_key, project_id, run, viewer, (strips, place))?,
        content_digest,
        HardcopyDocumentKind::PlotOrWorksheet,
        scope,
        semantic_document,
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
