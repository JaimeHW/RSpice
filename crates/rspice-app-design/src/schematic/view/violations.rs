//! DRC/ERC violation markers on the canvas.
//!
//! After a check runs, every violation with a resolvable location gets a
//! screen-constant badge at the offending spot — a severity-colored
//! triangle with an exclamation tick. Hovering a badge with the select tool
//! shows the message and the suggested fix. Once the topology changes the
//! docbar pill flips to "ERC stale", and only the markers of findings the
//! edit did not touch stay until the next check.

use egui::Painter;
use std::sync::Arc;

use crate::workbench::app_state::{Model, model_location_anchor};
use rspice_design::drc::{DrcLocation, DrcSeverity, DrcViolation};
use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::design_management::SheetCatalog;

use super::parts::CanvasFacts;
use super::viewport::Viewport;
use rspice_schematic_editor::view::violations as markers;

/// Where one finding location in the drawing in front of the reader points,
/// when it points anywhere.
///
/// Every surface that offers "go to this finding" resolves through here or,
/// for a finding in another cell view, through [`model_location_anchor`] —
/// the canvas badges, the console's per-finding rows and the published rule
/// findings. One resolver keeps them from sending the author to different
/// places for one location.
pub(crate) fn location_anchor(
    model: &Model,
    location: &DrcLocation,
) -> Option<crate::diagnostics::LogAnchor> {
    model_location_anchor(
        model,
        &model.workspace.content.active_schematic_reference(),
        location,
    )
}

/// Where the canvas marks the other objects the current finding involves:
/// each one the drawing in front of the reader draws on the sheet in view,
/// with the finding's severity.
///
/// The current finding may come from a check of another cellview — a loop
/// stated inside an instance of this one — so this asks the store for it
/// rather than the active drawing's own results.
pub fn related_marks(state: &CanvasFacts<'_>) -> Option<(DrcSeverity, Vec<crate::state::Point>)> {
    let subject = state.model.workspace.content.active_schematic_reference();
    let (severity, locations) = state.current_finding_related_marks(&subject)?;
    let view = state.design_view();
    let points = locations
        .iter()
        .filter_map(|location| markers::anchor(&view, location))
        .collect();
    Some((severity, points))
}

/// Draw only check results that remain current for the active schematic,
/// with the current finding's other objects marked beneath them.
pub(super) fn draw_violation_markers(
    painter: &Painter,
    viewport: &Viewport,
    state: &CanvasFacts<'_>,
) {
    if let Some((severity, points)) = related_marks(state) {
        markers::draw_related_marks(painter, viewport, &points, severity);
    }
    let checks = &state.model.design_checks;
    let Some(result) = &checks.drc_results else {
        return;
    };
    let view = state.design_view();
    // A badge's card answers the select tool alone. A tool that places a
    // part or routes a wire or bus aims at pins, and a card there would cover
    // the very part being wired; the tool's own target tag names the pin.
    let pointer = state.design.canvas_hover.filter(|_| {
        state.model.schematic.session.editor.tool == crate::state::Tool::Select
            && !egui::DragAndDrop::has_any_payload(painter.ctx())
    });
    if checks.drc_checked_version == state.model.schematic.topology_version() {
        markers::draw_violation_markers(painter, viewport, &view, result.violations(), pointer);
        return;
    }
    // Once the drawing changed, a finding whose site the edit left alone
    // keeps its marker until the next check; one whose part, pin or wire the
    // edit touched leaves the canvas, since the edit may have fixed it. Its
    // row stays in the console and the dialog either way.
    let of = UntouchedOf {
        drawing: state.model.workspace.content.active_schematic_reference(),
        checked: checks.drc_checked_version,
        drawn: state.model.schematic.topology_version(),
        sheets: view.sheet_catalog.map(SheetCatalog::revision),
    };
    let id = egui::Id::new("schematic.untouched-findings");
    let held = painter
        .ctx()
        .data(|data| data.get_temp::<(UntouchedOf, Arc<Vec<DrcViolation>>)>(id))
        .filter(|(held, _)| *held == of);
    let untouched = held.map_or_else(
        || {
            let kept = result.violations().iter().zip(&checks.drc_sites);
            let kept = kept.filter(|(violation, site)| {
                let location = &violation.location;
                markers::site_fingerprint(view.document, view.sheet_catalog, location) == **site
            });
            let kept = kept.map(|(violation, _)| violation.clone());
            let kept = Arc::new(kept.collect::<Vec<_>>());
            let holding = (of, Arc::clone(&kept));
            painter.ctx().data_mut(|data| data.insert_temp(id, holding));
            kept
        },
        |(_, kept)| kept,
    );
    markers::draw_violation_markers(painter, viewport, &view, &untouched, pointer);
}

/// What the findings an edit left alone were gathered from: they are held
/// until one of these moves, as every frame draws them.
#[derive(Clone, PartialEq)]
struct UntouchedOf {
    drawing: CellViewRef,
    checked: u64,
    drawn: u64,
    sheets: Option<u64>,
}
