//! Paste and Duplicate float the copy under the pointer until a click
//! places it, as Virtuoso's Copy and KiCad's Paste do.
//!
//! Nothing on the drawing changes while the copy floats. It is held bound to
//! the cell view it was asked for in, R and M turn it, Esc lets it go, and
//! the click pastes it as one undo step joined to the wiring it lands on.
//! History waits while it floats, as it waits for a drag.

use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::schematic::component_edit::{SelectionTransform, transform_clipboard};
use rspice_design::stimulus_library::exchange::{Arrival, ClashChoice};

use super::{bound_to_active_cell, named_net_connections, object_count};
use crate::state::transform_preview_memo::PreviewPace;
use crate::state::{DuplicateExternalNets, Point, Tool};
use crate::workbench::app::dialogs::selection::array::{
    ArraySelectionDialogState, cancel_armed_array_selection_in,
};
use crate::workbench::app::dialogs::selection::move_selection::{
    MoveSelectionDialogState, cancel_armed_move_selection_in,
};
use crate::workbench::app::dialogs::selection::stretch::{
    StretchSelectionDialogState, cancel_armed_stretch_selection_in,
};
use crate::workbench::app::schematic::stale_arm::{ArmChange, ArmedTool, DUPLICATE, PASTE};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

/// A Paste or Duplicate floating under the pointer until a click places it.
///
/// The drawing does not change while it floats: the copy is held here, bound
/// to the cell view it was asked for in and turned as R and M asked, and the
/// click pastes it there as one undo step.
#[derive(Debug, Clone)]
pub struct FloatingPaste {
    pub objects: rspice_design::schematic::clipboard::ClipboardData,
    /// The copy as it was taken, before R and M turned it: a label lands
    /// with the side it was copied with unless where it lands reads another
    /// way.
    pub copied: rspice_design::schematic::clipboard::ClipboardData,
    /// Where the copy's middle sat when the pointer took hold of it.
    pub start: crate::state::Point,
    /// The grid point the pointer took hold at; until the pointer is over
    /// the canvas, nothing has, and the copy jumps to it when it arrives.
    pub grab: Option<crate::state::Point>,
    /// How far the pointer has carried the copy since.
    pub delta: crate::state::Point,
    /// The cell view and sheet the copy was bound to.
    pub view_path: String,
    pub sheet: Option<crate::state::SheetId>,
    pub origin: FloatingPasteOrigin,
    /// The drawing the placement would leave, for the position, content and
    /// orientation it was worked out for.
    pub preview: Option<FloatingPastePreview>,
    pub pace: PreviewPace,
    /// The stimuli the copy's sources follow that this project does not
    /// hold, and what each does: they come in when the copy lands, and not
    /// before, so a paste let go brings nothing.
    pub bringing: Vec<(Arrival, ClashChoice)>,
}

impl FloatingPaste {
    /// Where the copy's middle sits now, on the document grid.
    pub fn at(&self) -> crate::state::Point {
        self.start + self.delta
    }
}

#[derive(Debug, Clone)]
pub struct FloatingPastePreview {
    pub(crate) at: crate::state::Point,
    pub(crate) content_version: u64,
    /// What the placement would change, taken once when the preview is
    /// worked out rather than searched for on every repaint.
    pub(crate) diff: rspice_schematic_editor::view::preview::TransformCandidateDiff,
    pub(crate) result: Result<bool, String>,
    /// The copy as it was laid down there, joined to nothing.
    pub(crate) alone: rspice_schematic_editor::view::preview::TransformCandidateDiff,
}

/// What floated, for the line the placement answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatingPasteOrigin {
    Paste,
    Duplicate {
        count: usize,
        kept: usize,
        unresolved_nets: bool,
    },
}

/// What a floating Paste or Duplicate reads and writes of the design
/// feature's state: the copy it holds, the armed commands it stops, where
/// the pointer is, the clipboard Paste floats and how Duplicate treats the
/// nets it leaves.
pub struct FloatingCopyParts<'a> {
    pub(crate) floating_paste: &'a mut Option<FloatingPaste>,
    pub(crate) move_selection: &'a mut MoveSelectionDialogState,
    pub(crate) stretch_selection: &'a mut StretchSelectionDialogState,
    pub(crate) array_selection: &'a mut ArraySelectionDialogState,
    pub(crate) canvas_hover: Option<(f64, f64)>,
    pub(crate) canvas_view_center: Option<(f64, f64)>,
    pub(crate) clipboard: &'a ClipboardData,
    pub(crate) duplicate_external_nets: DuplicateExternalNets,
    /// Where a paste that brings stimuli whose names are in use asks what
    /// each does.
    pub(crate) stimulus_exchange:
        &'a mut crate::workbench::app::dialogs::stimulus_exchange::StimulusExchangeState,
}

impl FloatingCopyParts<'_> {
    /// [`schematic_paste_anchor`] for this pointer.
    pub(crate) fn paste_anchor(&self, model: &Model) -> Point {
        schematic_paste_anchor(self.canvas_hover, self.canvas_view_center, model)
    }
}

/// Where a paste should land, snapped to the schematic grid: under the
/// cursor when it hovers the canvas, otherwise the center of the visible
/// canvas (menu-driven paste), otherwise a sane fixed spot.
pub(crate) fn schematic_paste_anchor(
    canvas_hover: Option<(f64, f64)>,
    canvas_view_center: Option<(f64, f64)>,
    model: &Model,
) -> Point {
    let grid = model.schematic.document().grid_size.max(1);
    let (x, y) = canvas_hover.or(canvas_view_center).unwrap_or((20.0, 20.0));
    Point::new((x.round() as i32) * grid, (y.round() as i32) * grid)
}

/// Float `objects` with their middle at `anchor`. The pointer carries
/// the copy from there; a copy asked for with the pointer off the canvas
/// jumps to the pointer when it arrives.
pub(super) fn float_schematic_objects(
    design: &mut FloatingCopyParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    objects: &ClipboardData,
    anchor: Point,
    origin: FloatingPasteOrigin,
    bringing: Vec<(Arrival, ClashChoice)>,
) -> Result<(), String> {
    let objects = bound_to_active_cell(model, objects)?.into_owned();
    // A copy floating is the command now running; the one before it
    // stops, as a new command stops the last in every schematic editor.
    if design.move_selection.armed {
        cancel_armed_move_selection_in(design.move_selection, model);
    }
    if design.stretch_selection.armed {
        cancel_armed_stretch_selection_in(design.stretch_selection, model);
    }
    if design.array_selection.armed {
        cancel_armed_array_selection_in(design.array_selection, model);
    }
    if model.schematic.session.editor.tool != Tool::Select {
        model.schematic.cancel_tool();
    }
    let grid = model.schematic.document().grid_size;
    let floating = FloatingPaste {
        copied: objects.clone(),
        objects,
        start: on_grid(anchor, grid),
        grab: design
            .canvas_hover
            .map(|_| on_grid(design.paste_anchor(model), grid)),
        delta: Point::origin(),
        view_path: model.workspace.content.active_view.display_path(),
        sheet: active_sheet(model),
        origin,
        preview: None,
        pace: PreviewPace::default(),
        bringing,
    };
    wb.prompt(placing_hint(&floating));
    *design.floating_paste = Some(floating);
    Ok(())
}

/// What the floating copy takes next, for as long as it floats: "Paste 3
/// objects: click to place, R rotate, M mirror, Esc to cancel".
pub(crate) fn placing_hint(floating: &FloatingPaste) -> String {
    let doing = match floating.origin {
        FloatingPasteOrigin::Paste => "Paste",
        FloatingPasteOrigin::Duplicate { .. } => "Duplicate",
    };
    format!(
        "{doing} {}: click to place, R rotate, M mirror, Esc to cancel",
        object_count(floating.objects.count())
    )
}

/// Land the floating copy where it sits now, with the stimuli its sources
/// bring, as one step of Undo. Returns whether anything was placed.
pub fn place_floating_paste(
    floating: &mut Option<FloatingPaste>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    crate::state::one_undo_step(|| {
        let Some(brought) = bring_floating_stimuli(floating, model) else {
            return false;
        };
        let placed = land_floating_paste(floating, model, wb);
        if brought && !placed {
            model.withdraw_stimulus_step();
        }
        placed
    })
}

/// Bring in the stimuli the floating copy's sources follow, as each was
/// answered, and point those sources at what each answers to here: the
/// first part of a landing, before the drawing opens its step, so that one
/// Undo takes back the stimuli and the paste together. `Some` with whether
/// a step was taken, which the caller withdraws when the copy then does
/// not land; `None`, with the reason in a notice and the copy let go, when
/// they cannot come in.
pub(crate) fn bring_floating_stimuli(
    floating: &mut Option<FloatingPaste>,
    model: &mut Model,
) -> Option<bool> {
    let Some(held) = floating.as_mut() else {
        return Some(false);
    };
    if held.bringing.is_empty()
        || model.drawing_in_front_read_only()
        || floating_scope(model, held).is_err()
    {
        return Some(false);
    }
    match crate::workbench::app::actions::stimulus::exchange::bring_with_paste(
        model,
        &held.objects,
        &held.bringing,
    ) {
        Ok((objects, taken)) => {
            held.objects = objects;
            held.bringing.clear();
            Some(taken)
        }
        // Known only as the copy lands.
        Err(reason) => {
            model.report_failure(
                format!("{} cancelled", held.origin.verb()),
                crate::schematic::view::notice_sentence(&reason),
            );
            *floating = None;
            None
        }
    }
}

/// Land the floating copy where it sits now, as the drawing's step. Returns
/// whether anything was placed.
pub(crate) fn land_floating_paste(
    floating: &mut Option<FloatingPaste>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    let Some(floating) = floating.take() else {
        return false;
    };
    if let Err(change) = floating_scope(model, &floating) {
        let notice = floating.origin.armed_tool().notice(change);
        wb.prompt_warning(format!("{} cancelled. {notice}", floating.origin.verb()));
        return false;
    }
    let pasted = super::paste_schematic_objects_at(
        model,
        wb,
        &floating.objects,
        &floating.copied,
        floating.at(),
        floating.origin.undo_step(),
    );
    let placed = matches!(pasted, Ok(true));
    let said = match (pasted, floating.origin) {
        (Ok(true), FloatingPasteOrigin::Paste) => {
            format!("Pasted {}.", object_count(floating.objects.count()))
        }
        (
            Ok(true),
            FloatingPasteOrigin::Duplicate {
                count,
                kept,
                unresolved_nets,
            },
        ) => {
            if unresolved_nets {
                format!(
                    "Duplicated {}; named-net connections could not be resolved.",
                    object_count(count)
                )
            } else if kept == 0 {
                format!("Duplicated {}.", object_count(count))
            } else {
                format!(
                    "Duplicated {}; kept {}.",
                    object_count(count),
                    named_net_connections(kept)
                )
            }
        }
        (Ok(false), origin) => format!("Nothing was {}.", origin.participle()),
        (Err(reason), _) => {
            wb.prompt_warning(reason);
            return false;
        }
    };
    wb.prompt(said);
    placed
}

impl FloatingPasteOrigin {
    pub(crate) fn verb(self) -> &'static str {
        match self {
            Self::Paste => "Paste",
            Self::Duplicate { .. } => "Duplicate",
        }
    }

    /// The undo step the placed copy makes, named for the command that
    /// floated it: "Undo duplicate", not "Undo paste", after a Duplicate.
    pub(crate) fn undo_step(self) -> &'static str {
        match self {
            Self::Paste => "paste",
            Self::Duplicate { .. } => "duplicate",
        }
    }

    fn participle(self) -> &'static str {
        match self {
            Self::Paste => "pasted",
            Self::Duplicate { .. } => "duplicated",
        }
    }

    /// The command as a notice names it when its copy is let go.
    fn armed_tool(self) -> &'static ArmedTool {
        match self {
            Self::Paste => &PASTE,
            Self::Duplicate { .. } => &DUPLICATE,
        }
    }
}

impl FloatingPaste {
    /// Carry the copy with the pointer, now over `pointer` on the grid.
    pub(crate) fn follow(&mut self, pointer: Point) {
        match self.grab {
            Some(grab) => self.delta = pointer - grab,
            None => {
                self.start = pointer;
                self.grab = Some(pointer);
                self.delta = Point::origin();
            }
        }
    }

    /// Shift the copy by `step` without the pointer, as the arrow keys do.
    pub(crate) fn nudge(&mut self, step: Point) {
        self.start = self.start + step;
    }

    /// The drawing the placement would leave, if it was worked out for the
    /// copy as it now sits on the drawing as it now stands.
    pub(crate) fn current_preview(&self, content_version: u64) -> Option<&FloatingPastePreview> {
        self.preview
            .as_ref()
            .filter(|preview| preview.at == self.at() && preview.content_version == content_version)
    }

    /// The drawing a placement elsewhere would have left, which holds the copy
    /// as it is laid down here too, if one was worked out for the copy as it
    /// is turned and the drawing as it now stands.
    pub(crate) fn preview_elsewhere(&self, content_version: u64) -> Option<&FloatingPastePreview> {
        let preview = self.preview.as_ref()?;
        (preview.at != self.at()
            && preview.content_version == content_version
            && preview.result == Ok(true))
        .then_some(preview)
    }
}

/// Let the floating copy go, saying so on `wb`'s status bar. Returns whether
/// a copy was floating.
pub fn cancel_floating_paste_in(
    floating: &mut Option<FloatingPaste>,
    wb: &mut WorkbenchSession,
) -> bool {
    let Some(floating) = floating.take() else {
        return false;
    };
    wb.prompt(format!("{} cancelled.", floating.origin.verb()));
    true
}

/// Turn or flip the floating copy about its middle. Returns whether a copy
/// was floating.
pub fn turn_floating_paste(
    floating: &mut Option<FloatingPaste>,
    transform: SelectionTransform,
) -> bool {
    let Some(floating) = floating.as_mut() else {
        return false;
    };
    transform_clipboard(&mut floating.objects, transform);
    floating.preview = None;
    true
}

/// Why the floating copy can no longer land where it was asked for, as a
/// notice's sentences, if it cannot: it was bound to one cell view and one
/// sheet.
pub fn floating_paste_scope(floating: &Option<FloatingPaste>, model: &Model) -> Result<(), String> {
    match floating.as_ref() {
        Some(floating) => floating_scope(model, floating)
            .map_err(|change| floating.origin.armed_tool().notice(change)),
        None => Ok(()),
    }
}

/// What took the copy's drawing away from it since it was picked up.
fn floating_scope(model: &Model, floating: &FloatingPaste) -> Result<(), ArmChange> {
    if floating.view_path != model.workspace.content.active_view.display_path() {
        return Err(ArmChange::Drawing("Another drawing was opened"));
    }
    if floating.sheet != active_sheet(model) {
        return Err(ArmChange::Drawing("Another sheet was opened"));
    }
    if model.drawing_in_front_read_only() {
        return Err(ArmChange::ReadOnly);
    }
    Ok(())
}

fn active_sheet(model: &Model) -> Option<crate::state::SheetId> {
    let key = model.workspace.content.active_schematic_reference().key();
    model
        .workspace
        .content
        .design_management
        .sheet_catalog(&key)
        .and_then(|catalog| catalog.active_sheet_id())
}

/// `point` on the nearest point of a `grid` pitch.
pub fn on_grid(point: Point, grid: i32) -> Point {
    let grid = grid.max(1);
    let snap = |value: i32| {
        let value = f64::from(value) / f64::from(grid);
        (value.round() as i32).saturating_mul(grid)
    };
    Point::new(snap(point.x), snap(point.y))
}
