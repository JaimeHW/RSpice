//! DRC/ERC violation markers on the canvas.
//!
//! After a check runs, every violation with a resolvable location gets a
//! screen-constant badge at the offending spot — a severity-colored
//! triangle with an exclamation tick. A pin of a part that is not wired yet
//! has a small open square instead, until a check or a run asks for it.
//! Resting on a mark with the select tool shows the message and the suggested
//! fix. Once the topology changes the docbar pill flips to "ERC stale", and
//! only the markers of findings the edit did not touch stay until the next
//! check.

use egui::Painter;
use std::sync::Arc;
use std::time::Duration;

use crate::workbench::app_state::{Model, model_location_anchor};
use rspice_design::drc::{DrcLocation, DrcSeverity, DrcViolation};
use rspice_design_model::cell_view::CellViewRef;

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
    // A mark's card answers the select tool alone, with nothing in hand. A
    // tool that places a part or routes a wire or bus aims at pins, and a card
    // there would cover the very part being wired; the tool's own target tag
    // names the pin.
    let rest = card_rest(painter.ctx(), hands_free(painter.ctx(), state));
    // Once the drawing changed, a finding whose site the edit left alone
    // keeps its marker until the next check; one whose part, pin or wire the
    // edit touched leaves the canvas, since the edit may have fixed it. Its
    // row stays in the console and the dialog either way.
    let of = MarkedFrom {
        drawing: state.model.workspace.content.active_schematic_reference(),
        results: (checks.drc_stamp, result.violations().len()),
        checked: checks.drc_checked_version,
        drawn: state.model.schematic.topology_version(),
        content: state.model.schematic.editor_ref().design.content_stamp(),
        sheets: view
            .sheet_catalog
            .map(|sheets| (sheets.revision(), sheets.active_sheet_id())),
    };
    let id = egui::Id::new("schematic.check-markers");
    let held = painter
        .ctx()
        .data(|data| data.get_temp::<Arc<Marked>>(id))
        .filter(|held| held.of == of);
    let marked = held.unwrap_or_else(|| {
        let marked = Arc::new(Marked::of(
            of,
            &view,
            result.violations(),
            &checks.drc_sites,
            (&checks.unwired, &checks.unwired_sites),
        ));
        painter
            .ctx()
            .data_mut(|data| data.insert_temp(id, Arc::clone(&marked)));
        marked
    });
    let marks = [
        markers::Marks {
            findings: &marked.open_pins,
            badges: &marked.open_badges,
            open_pins: true,
        },
        markers::Marks {
            findings: marked.untouched.as_deref().unwrap_or(result.violations()),
            badges: &marked.badges,
            open_pins: false,
        },
    ];
    let pointer = state.design.canvas_hover;
    let shown = rest == Some(Duration::ZERO);
    let on_mark = markers::draw_violation_markers(painter, viewport, &view, &marks, pointer, shown);
    if let Some(left) = rest.filter(|_| on_mark && !shown) {
        painter.ctx().request_repaint_after(left);
    }
}

/// How long the pointer rests on a mark before its card opens.
const REST: Duration = Duration::from_millis(500);

/// Whether the pointer only looks: the select tool, no button held, and
/// nothing carried or dragged.
fn hands_free(ctx: &egui::Context, state: &CanvasFacts<'_>) -> bool {
    let schematic = &state.model.schematic;
    schematic.session.editor.tool == crate::state::Tool::Select
        && !super::selection_transform::something_floats(state.design, schematic)
        && !state.model.canvas_gesture_in_progress()
        && !egui::DragAndDrop::has_any_payload(ctx)
        && !ctx.input(|input| input.pointer.any_down())
}

/// How long the pointer has still to rest before a card may open where it is:
/// none left once it has rested, and `None` where it was not moved since it
/// last had something in hand, as after a part was placed under it.
fn card_rest(ctx: &egui::Context, free: bool) -> Option<Duration> {
    let id = egui::Id::new("schematic.check-markers.looking");
    let (moved, still) = ctx.input(|input| {
        let pointer = &input.pointer;
        (
            pointer.delta() != egui::Vec2::ZERO,
            pointer.time_since_last_movement(),
        )
    });
    let looking = ctx.data_mut(|data| {
        let looking = data.get_temp_mut_or(id, true);
        *looking = free && (*looking || moved);
        *looking
    });
    // A pointer that never moved has rested without end.
    let still = Duration::try_from_secs_f32(still).unwrap_or(REST);
    looking.then(|| REST.saturating_sub(still))
}

/// The markers of the drawing in front: they are held until something they
/// were worked out from moves, as every frame draws them.
struct Marked {
    of: MarkedFrom,
    /// The findings the edits since the check left alone, or `None` while
    /// the check is current and all of them stand.
    untouched: Option<Vec<DrcViolation>>,
    badges: Vec<markers::BadgeGroup>,
    /// The pins that are not wired yet, and their marks.
    open_pins: Vec<DrcViolation>,
    open_badges: Vec<markers::BadgeGroup>,
}

impl Marked {
    fn of(
        of: MarkedFrom,
        view: &rspice_schematic_editor::view::design_view::DesignView<'_>,
        violations: &[DrcViolation],
        sites: &[u64],
        (unwired, unwired_sites): (&[DrcViolation], &[u64]),
    ) -> Self {
        #[cfg(test)]
        WORKED_OUT.set(WORKED_OUT.get() + 1);
        let mut open_pins = unwired.to_vec();
        let untouched = (of.checked != of.drawn).then(|| {
            let drawn = markers::DrawnObjects::new(view.document, view.sheet_catalog);
            let kept = |findings: &[DrcViolation], sites: &[u64]| {
                findings
                    .iter()
                    .zip(sites)
                    .filter(|(finding, site)| drawn.site_fingerprint(&finding.location) == **site)
                    .map(|(finding, _)| finding.clone())
                    .collect::<Vec<_>>()
            };
            open_pins = kept(unwired, unwired_sites);
            kept(violations, sites)
        });
        let badges = markers::badge_groups(view, untouched.as_deref().unwrap_or(violations));
        let open_badges = markers::badge_groups(view, &open_pins);
        Self {
            of,
            untouched,
            badges,
            open_pins,
            open_badges,
        }
    }
}

/// What the markers were worked out from.
#[derive(Clone, PartialEq)]
struct MarkedFrom {
    drawing: CellViewRef,
    /// The stamp of the results, and how many findings they hold.
    results: (u64, usize),
    /// The drawing's topology when it was checked, and as it is drawn.
    checked: u64,
    drawn: u64,
    content: u64,
    sheets: Option<(u64, Option<crate::state::SheetId>)>,
}

#[cfg(test)]
thread_local! {
    /// How often the markers were worked out on this thread.
    static WORKED_OUT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::view::viewport_from_camera;
    use crate::state::{Component, ComponentType, Point};
    use crate::workbench::design::test_host::{DesignTestHost, canvas_facts};
    use rspice_design::drc::{DrcResult, DrcViolationType};
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// The card of a mark opens where the pointer has rested on it for half a
    /// second. It does not open beside a part just placed, nor while a part
    /// is dragged, until the pointer is moved.
    #[test]
    fn a_marks_card_opens_only_where_the_pointer_comes_to_rest() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut rest = |to: Option<egui::Pos2>, after: f64, free: bool| {
            time += after;
            let input = egui::RawInput {
                time: Some(time),
                events: to.map(egui::Event::PointerMoved).into_iter().collect(),
                ..Default::default()
            };
            let mut left = None;
            let _ = ctx.run_headless(input, |ui| left = card_rest(ui.ctx(), free));
            left
        };
        let on_mark = egui::pos2(40.0, 40.0);
        rest(Some(egui::pos2(5.0, 5.0)), 0.1, true);
        assert!(rest(Some(on_mark), 0.1, true).is_some_and(|left| left > Duration::ZERO));
        assert!(rest(None, 0.3, true).is_some_and(|left| left > Duration::ZERO));
        assert_eq!(rest(None, 0.3, true), Some(Duration::ZERO));

        assert_eq!(rest(None, 0.1, false), None, "a part is dragged");
        assert_eq!(rest(None, 2.0, true), None, "and has just been put down");
        rest(Some(egui::pos2(60.0, 40.0)), 0.1, true);
        assert_eq!(rest(None, 0.6, true), Some(Duration::ZERO));
    }

    /// The markers are worked out once and stand while nothing changes. An
    /// edit works them out again, and takes away the one of the part it
    /// touched; new results do too.
    #[test]
    fn markers_are_worked_out_once_for_a_change() {
        let mut state = DesignTestHost::default();
        let parts = &mut state.model.schematic.document_mut_for_test().components;
        for (id, x) in [(4, 0), (7, 400)] {
            let part = Component::new(id, ComponentType::Resistor, Point::new(x, 0));
            parts.push(part.with_name_value(format!("R{id}"), "1k"));
        }
        let mut result = DrcResult::new();
        for (ordinal, id) in [4, 7].into_iter().enumerate() {
            let at = DrcLocation::Component {
                id,
                name: format!("R{id}"),
            };
            let rule = DrcViolationType::UnconnectedPin;
            result.add_violation(DrcViolation::new(ordinal + 1, rule, "open", at));
        }
        let drawn = markers::DrawnObjects::new(state.model.schematic.document(), None);
        let found = result.violations().iter();
        let sites = found.map(|finding| drawn.site_fingerprint(&finding.location));
        let sites = sites.collect::<Vec<_>>();
        state.model.design_checks.drc_sites = sites;
        state.model.design_checks.drc_checked_version = state.model.schematic.topology_version();
        state.model.design_checks.drc_results = Some(result);

        let ctx = egui::Context::default();
        let badges = |state: &DesignTestHost| {
            let before = WORKED_OUT.get();
            let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
                let viewport = viewport_from_camera((0.0, 0.0), 1.0, rect, 1.0);
                draw_violation_markers(&ui.painter_at(rect), &viewport, &canvas_facts(state));
            });
            let id = egui::Id::new("schematic.check-markers");
            let held = ctx.data(|data| data.get_temp::<Arc<Marked>>(id));
            let badges = held.map_or(0, |held| held.badges.len());
            (badges, WORKED_OUT.get() - before)
        };
        assert_eq!(badges(&state), (2, 1));
        assert_eq!(badges(&state), (2, 0), "nothing changed");
        assert!(state.model.schematic.with_undo("value", |schematic| {
            schematic.document_mut_for_test().components[0].value = "2k".to_owned();
            schematic.recalculate_runtime_state();
        }));
        assert_eq!(badges(&state).1, 1, "a value was edited");
        assert_eq!(badges(&state).1, 0);
        state.model.design_checks.drc_stamp = rspice_vocabulary::stamped::issue();
        assert_eq!(badges(&state).1, 1, "the check gave new results");
    }
}
