//! What the open sheet holds outside its authored drawing area, and what it
//! prints.
//!
//! The canvas paints the overflow advisories, the Problems page states them
//! as one finding for the sheet, and the review dialog lists and reaches
//! them. The advisories are held while the drawing and the sheet stand
//! still, so all three report one answer and only one of them pays for it.

use std::sync::Arc;

use super::{Model, SlotFacts};
use crate::product::ContentDigest;
use crate::state::overflow_memo::OverflowKey;
use crate::state::transform_preview_memo::DrawingInputs;
use crate::state::{CellViewRef, SheetId, ViewType};
use crate::workbench::app_state::design_checks::model_design_view;
use crate::workbench::app_state::diagnostic_store::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, FindingVerb, OverflowStep, mint_canonical,
};
use rspice_schematic_editor::session::visibility::SchematicReviewMarkerVisibility;
use rspice_schematic_editor::view::drawing_sheet::{
    self as sheet_view, ActiveDrawingSheet, DrawingSheetOverflowSummary,
    DrawingSheetOverflowTarget, DrawingSheetPrintablePreview,
};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

/// Producer identity the overflow finding carries.
const SHEET_PRODUCER: &str = "rspice.design.drawing-sheet";

/// The code a sheet with objects outside its drawing area is published under.
const OUTSIDE_DRAWING_AREA: &str = "SHEET-OVERFLOW";

impl Model {
    /// Keep the Problems page's one finding for the sheet in front of the
    /// reader in step with what of it stands outside its drawing area: one
    /// finding however many objects it counts, and none once the sheet is
    /// clear.
    ///
    /// Asked every frame. The advisories are the ones the canvas holds, found
    /// only when nothing is held for the drawing and sheet as they stand, and
    /// stated again only when they moved or the store no longer holds them
    /// current. Through a canvas gesture nothing is stated; the drop is.
    pub fn refresh_sheet_overflow(&mut self, facts: SlotFacts) {
        if !self.project_open.is_open()
            || self.canvas_gesture_in_progress()
            || !matches!(
                self.workspace.content.active_view_type(),
                Some(ViewType::Schematic | ViewType::Testbench)
            )
        {
            return;
        }
        let symbol_context = self.frame_symbol_context();
        let sheet = self.active_drawing_sheet();
        let key = self.overflow_key(&symbol_context, &sheet);
        let subject = self.workspace.content.active_schematic_reference();
        let sheet_id = self.active_sheet_id();
        let inputs = DiagnosticInputs::SheetOverflow {
            subject: subject.clone(),
            sheet: sheet_id,
        };
        if let Some(summary) = self.schematic.session.overflow_summary.reported(&key) {
            let stands = match self.diagnostics.batch(&inputs) {
                Some(batch) => {
                    !summary.is_clear()
                        && self.diagnostic_batch_standing(batch, facts).is_current()
                }
                None => summary.is_clear(),
            };
            if stands {
                return;
            }
        }
        self.hold_overflow_summary(facts.review_markers, &symbol_context, &sheet);
        let summary = self.held_overflow_summary(facts.review_markers, &symbol_context, &sheet);
        if summary.is_clear() {
            self.withdraw_diagnostics(&inputs);
        } else {
            let record = self.sheet_overflow_record(&subject, sheet_id, &sheet, &summary);
            // The digest reads the drawing through the design's projection;
            // a design that does not project states nothing until it does.
            if self
                .publish_diagnostics(inputs.clone(), vec![record], facts)
                .is_err()
            {
                self.withdraw_diagnostics(&inputs);
            }
        }
        self.schematic.session.overflow_summary.mark_reported();
    }

    /// The one finding for `sheet_id` of `subject`, printed on `sheet`:
    /// how many objects stand outside its drawing area, where, and the way
    /// to the first of them and to the review of them all.
    fn sheet_overflow_record(
        &self,
        subject: &CellViewRef,
        sheet_id: Option<SheetId>,
        sheet: &ActiveDrawingSheet,
        summary: &DrawingSheetOverflowSummary,
    ) -> DiagnosticRecord {
        let project = self.workspace.content.project.id();
        let revision = self.workspace.content.project.revision().get();
        // A drawing without a catalog is the one sheet it would be named as.
        let name = sheet_id.map_or_else(|| "Sheet 1".to_owned(), |id| self.sheet_name(id));
        let key = FindingKey::new(
            SHEET_PRODUCER,
            OUTSIDE_DRAWING_AREA,
            subject.key(),
            sheet_id.map_or_else(String::new, |id| id.to_string()),
        );
        let canonical = mint_canonical(std::slice::from_ref(&key), revision, "drawing-sheet")
            .pop()
            .expect("one key mints one identity");
        let route = |step| DiagnosticRoute::SheetOverflow {
            cell_view: subject.clone(),
            sheet: sheet_id,
            step,
        };
        DiagnosticRecord::new(
            canonical,
            DiagnosticLevel::Warning,
            DiagnosticSubject::new(project, name).in_cell_view(subject.clone()),
            overflow_message(summary, sheet.format.authored_size.label()),
        )
        .keyed(key)
        .with_details(overflow_breakdown(summary))
        .with_verbs(vec![
            FindingVerb {
                label: "Show first".to_owned(),
                description: "Select and frame the first object outside the drawing area"
                    .to_owned(),
                route: route(OverflowStep::ShowFirst),
            },
            FindingVerb {
                label: "Review all\u{2026}".to_owned(),
                description: "List every object outside the drawing area".to_owned(),
                route: route(OverflowStep::ReviewAll),
            },
        ])
    }
    /// What a canvas derivation reads from the open drawing besides its own
    /// inputs.
    pub fn drawing_inputs(&self, symbol_context: &SchematicSymbolContext) -> DrawingInputs {
        let catalog = self.active_sheet_catalog();
        DrawingInputs {
            topology_version: self.schematic.topology_version(),
            content_version: self.schematic.content_version(),
            symbol_revision: symbol_context.revision(),
            active_sheet: catalog.and_then(crate::state::SheetCatalog::active_sheet_id),
            sheet_catalog_revision: catalog.map(crate::state::SheetCatalog::revision),
        }
    }

    /// What the held advisories answer for: the drawing as it stands and the
    /// sheet's geometry.
    pub fn overflow_key(
        &self,
        symbol_context: &SchematicSymbolContext,
        sheet: &ActiveDrawingSheet,
    ) -> OverflowKey {
        OverflowKey {
            drawing: self.drawing_inputs(symbol_context),
            geometry: sheet.geometry.clone(),
        }
    }

    /// The advisories held for the drawing and sheet as they stand, or found
    /// afresh, through the drawing as it shows `review_markers`, when nothing
    /// is held for them.
    pub fn held_overflow_summary(
        &self,
        review_markers: SchematicReviewMarkerVisibility,
        symbol_context: &SchematicSymbolContext,
        sheet: &ActiveDrawingSheet,
    ) -> Arc<DrawingSheetOverflowSummary> {
        self.schematic
            .session
            .overflow_summary
            .current(&self.overflow_key(symbol_context, sheet))
            .unwrap_or_else(|| {
                Arc::new(sheet_view::drawing_sheet_overflow_summary(
                    &model_design_view(self, review_markers),
                    symbol_context,
                    sheet,
                ))
            })
    }

    /// Hold the advisories for the drawing and sheet as they stand, finding
    /// them, through the drawing as it shows `review_markers`, only if
    /// nothing is held for exactly these inputs.
    pub fn hold_overflow_summary(
        &mut self,
        review_markers: SchematicReviewMarkerVisibility,
        symbol_context: &SchematicSymbolContext,
        sheet: &ActiveDrawingSheet,
    ) {
        let key = self.overflow_key(symbol_context, sheet);
        if self
            .schematic
            .session
            .overflow_summary
            .current(&key)
            .is_some()
        {
            return;
        }
        let summary = Arc::new(sheet_view::drawing_sheet_overflow_summary(
            &model_design_view(self, review_markers),
            symbol_context,
            sheet,
        ));
        self.schematic.session.overflow_summary.store(key, summary);
    }

    /// The sheet's overflow advisories: the ones the canvas holds while the
    /// drawing and sheet stand still, so the Problems page and the canvas report
    /// one answer and only one of them pays for it. Read through the drawing
    /// as it shows `review_markers`.
    pub fn overflow_summary(
        &self,
        review_markers: SchematicReviewMarkerVisibility,
        symbol_context: &SchematicSymbolContext,
        sheet: &ActiveDrawingSheet,
    ) -> DrawingSheetOverflowSummary {
        self.held_overflow_summary(review_markers, symbol_context, sheet)
            .as_ref()
            .clone()
    }

    /// What the open sheet prints, read through the drawing as it shows
    /// `review_markers`.
    pub fn drawing_sheet_printable_preview(
        &self,
        review_markers: SchematicReviewMarkerVisibility,
    ) -> Vec<DrawingSheetPrintablePreview> {
        sheet_view::drawing_sheet_printable_preview(
            &model_design_view(self, review_markers),
            &self.schematic_symbol_context(),
        )
    }

    /// Recompute at invocation time before selecting and centering a current
    /// item, as the drawing shows `review_markers`.
    pub fn show_first_drawing_sheet_overflow(
        &mut self,
        review_markers: SchematicReviewMarkerVisibility,
    ) -> bool {
        let first_target = {
            let symbol_context = self.schematic_symbol_context();
            let sheet = self.active_drawing_sheet();
            self.overflow_summary(review_markers, &symbol_context, &sheet)
                .first_target
        };
        first_target.is_some_and(|target| self.show_overflow_target(review_markers, target))
    }

    /// Select `target` and center the canvas on it, as the advisories the
    /// drawing shows with `review_markers` place it.
    pub fn show_overflow_target(
        &mut self,
        review_markers: SchematicReviewMarkerVisibility,
        target: DrawingSheetOverflowTarget,
    ) -> bool {
        let center = {
            let symbol_context = self.schematic_symbol_context();
            let sheet = self.active_drawing_sheet();
            self.overflow_summary(review_markers, &symbol_context, &sheet)
                .items
                .into_iter()
                .find(|item| item.target == target)
                .map(|item| item.center())
        };
        let Some(center) = center else {
            return false;
        };
        match target {
            DrawingSheetOverflowTarget::Component(id) => {
                self.schematic
                    .session
                    .editor
                    .selection
                    .select_only_component(id);
            }
            DrawingSheetOverflowTarget::Wire(id) => {
                self.schematic.session.editor.selection.select_only_wire(id);
            }
            DrawingSheetOverflowTarget::Bus(id) => {
                self.schematic.session.editor.selection.select_only_bus(id);
            }
            DrawingSheetOverflowTarget::BusTap(id) => {
                self.schematic
                    .session
                    .editor
                    .selection
                    .select_only_bus_tap(id);
            }
            DrawingSheetOverflowTarget::Junction(id) => {
                let Some(position) = self
                    .schematic
                    .document()
                    .junctions
                    .iter()
                    .find(|junction| junction.id == id)
                    .map(|junction| junction.pos)
                else {
                    return false;
                };
                self.schematic
                    .session
                    .editor
                    .selection
                    .select_only_junction(position);
            }
            DrawingSheetOverflowTarget::NetLabel(id) => {
                self.schematic
                    .session
                    .editor
                    .selection
                    .select_only_net_label(id);
            }
            DrawingSheetOverflowTarget::DesignNote(id) => {
                self.schematic
                    .session
                    .editor
                    .selection
                    .select_only_design_note(id);
            }
            DrawingSheetOverflowTarget::DocumentationShape(id) => {
                self.schematic
                    .session
                    .editor
                    .selection
                    .select_only_documentation_shape(id);
            }
        }
        self.schematic.session.editor.center_request = Some(center);
        true
    }
}

/// How many objects stand outside the drawing area of a sheet of `size`, as
/// the row states it: `71 objects lie outside the drawing area of ISO A4.`
fn overflow_message(summary: &DrawingSheetOverflowSummary, size: &str) -> String {
    let count = summary.finding_count();
    let (objects, lie) = if count == 1 {
        ("object", "lies")
    } else {
        ("objects", "lie")
    };
    format!("{count} {objects} {lie} outside the drawing area of {size}.")
}

/// Where they stand, in full: outside the border and how many of those
/// beyond the paper edge, and on the title block.
fn overflow_breakdown(summary: &DrawingSheetOverflowSummary) -> String {
    let mut clauses = Vec::with_capacity(2);
    let outside = summary.outside_border;
    if outside > 0 {
        let lie = if outside == 1 { "lies" } else { "lie" };
        let beyond = match summary.off_paper {
            0 => String::new(),
            1 if outside == 1 => ", beyond the paper edge".to_owned(),
            off if off == outside => ", all of them beyond the paper edge".to_owned(),
            off => format!(", {off} of them beyond the paper edge"),
        };
        clauses.push(format!("{outside} {lie} outside the border{beyond}"));
    }
    let overlapping = summary.title_block_collisions;
    if overlapping > 0 {
        let overlap = if overlapping == 1 {
            "overlaps"
        } else {
            "overlap"
        };
        clauses.push(format!("{overlapping} {overlap} the title block"));
    }
    match clauses.as_slice() {
        [] => String::new(),
        [only] => format!("{only}."),
        [first, rest @ ..] => format!("{first}, and {}.", rest.join(", and ")),
    }
}

/// The digest of what decides what of `sheet` of `subject` stands outside its
/// drawing area: the drawing as the design projects it, the sheet's own
/// definition, the objects it holds and the format it prints on, and the
/// library its symbols are drawn from. A drawing without a catalog is its one
/// sheet, on the project's default format, until a catalog is made for it.
pub(in crate::workbench) fn sheet_overflow_digest(
    model: &Model,
    subject: &CellViewRef,
    sheet: Option<SheetId>,
) -> Result<ContentDigest, String> {
    let projection = model
        .design_projection_through_gesture()
        .map_err(|error| error.to_string())?;
    let key = subject.key();
    let drawing = projection
        .schematic_buffers()
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
        .map(|(_, schematic)| {
            schematic
                .content_digest()
                .ok_or_else(|| format!("could not digest schematic {key}"))
        })
        .transpose()?;
    let design_management = &model.workspace.content.design_management;
    let catalog = design_management.sheet_catalog(&key);
    let page = match sheet {
        Some(id) => catalog.and_then(|catalog| catalog.find(id)).map(|page| {
            let members = catalog
                .map(|catalog| {
                    catalog
                        .object_assignments()
                        .iter()
                        .filter(|(_, on)| **on == id)
                        .map(|(object, _)| *object)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (
                page.semantic_digest(),
                members,
                model.sheet_print_format(page),
            )
        }),
        None => None,
    };
    let default_format = (sheet.is_none() && catalog.is_none()).then(|| {
        design_management
            .drawing_sheet_settings()
            .default_format
            .clone()
    });
    crate::workbench::app_state::diagnostic_store::digest_of(&(
        model.workspace.content.project.id(),
        crate::state::canonical_cell_view_owner_key(
            &subject.library,
            &subject.cell,
            &subject.view,
        )
        .to_string(),
        sheet,
        drawing,
        page,
        default_format,
        model.library_manager.revision(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(outside: usize, off: usize, title: usize) -> DrawingSheetOverflowSummary {
        DrawingSheetOverflowSummary {
            outside_border: outside,
            off_paper: off,
            title_block_collisions: title,
            first_target: None,
            items: Vec::new(),
        }
    }

    /// The breakdown is one sentence however the objects fall.
    #[test]
    fn the_breakdown_is_one_sentence() {
        assert_eq!(
            overflow_breakdown(&summary(69, 69, 2)),
            "69 lie outside the border, all of them beyond the paper edge, and 2 overlap the \
             title block."
        );
        assert_eq!(
            overflow_breakdown(&summary(5, 2, 0)),
            "5 lie outside the border, 2 of them beyond the paper edge."
        );
        assert_eq!(
            overflow_breakdown(&summary(1, 1, 1)),
            "1 lies outside the border, beyond the paper edge, and 1 overlaps the title block."
        );
        assert_eq!(overflow_breakdown(&summary(0, 0, 3)), "3 overlap the title block.");
    }
}
