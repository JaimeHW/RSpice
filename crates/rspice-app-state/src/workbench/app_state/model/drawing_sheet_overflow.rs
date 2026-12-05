//! What the open sheet holds outside its authored drawing area, and what it
//! prints.
//!
//! The canvas paints the overflow advisories, the Problems page states them
//! as one finding for each sheet of the drawing, and the review dialog lists
//! and reaches them. The advisories are held while the drawing and the sheet stand
//! still, so all three report one answer and only one of them pays for it.

use std::sync::Arc;

use super::{Model, SlotFacts};
use crate::product::ContentDigest;
use crate::state::overflow_memo::{OverflowKey, SheetOverflow, SheetsOverflowKey};
use crate::state::transform_preview_memo::DrawingInputs;
use crate::state::{CellViewRef, SheetId, ViewType};
use crate::workbench::app_state::design_checks::model_design_view;
use crate::workbench::app_state::diagnostic_store::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, FindingVerb, OverflowStep, mint_canonical,
};
use rspice_schematic_editor::session::visibility::SchematicReviewMarkerVisibility;
use rspice_schematic_editor::view::drawing_sheet::{
    self as sheet_view, ActiveDrawingSheet, DrawingSheetGeometry, DrawingSheetOverflowSummary,
    DrawingSheetOverflowTarget, DrawingSheetPrintablePreview,
};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

/// Producer identity the overflow finding carries.
const SHEET_PRODUCER: &str = "rspice.design.drawing-sheet";

/// The code a sheet with objects outside its drawing area is published under.
const OUTSIDE_DRAWING_AREA: &str = "SHEET-OVERFLOW";

impl Model {
    /// Keep the Problems page's findings for the open drawing in step with
    /// what of each of its sheets stands outside its drawing area: one
    /// finding for a sheet however many objects it counts, none for a sheet
    /// that is clear, and none for a sheet the drawing no longer has.
    ///
    /// Asked every frame. Every sheet is found again only when the drawing,
    /// its catalog or the default format moved, the sheet in front through
    /// the advisories the canvas holds, and stated again only when they moved
    /// or the store no longer holds them current. Through a canvas gesture
    /// nothing is stated; the drop is.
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
        let subject = self.workspace.content.active_schematic_reference();
        let drawing = DrawingInputs {
            active_sheet: None,
            ..self.drawing_inputs(&symbol_context)
        };
        let default_format = &self
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .default_format;
        let held =
            self.schematic
                .session
                .overflow_summary
                .sheets(&subject, &drawing, default_format);
        if let Some((sheets, true)) = held
            && sheets
                .iter()
                .all(|sheet| self.sheet_overflow_stands(&subject, sheet, facts))
        {
            return;
        }
        let sheets = match held {
            Some((sheets, _)) => sheets.to_vec(),
            None => {
                let key = SheetsOverflowKey {
                    subject: subject.clone(),
                    drawing,
                    default_format: default_format.clone(),
                };
                let sheets = self.sheet_overflows(facts.review_markers, &symbol_context);
                self.schematic
                    .session
                    .overflow_summary
                    .store_sheets(key, sheets.clone());
                sheets
            }
        };
        // A sheet deleted, or a catalog made or dropped, leaves no row.
        let owner = owner_key(&subject);
        let gone: Vec<DiagnosticInputs> = self
            .diagnostics
            .batches()
            .filter(|batch| match &batch.inputs {
                DiagnosticInputs::SheetOverflow { subject, sheet } => {
                    owner_key(subject) == owner && sheets.iter().all(|held| held.sheet != *sheet)
                }
                _ => false,
            })
            .map(|batch| batch.inputs.clone())
            .collect();
        for inputs in &gone {
            self.withdraw_diagnostics(inputs);
        }
        for sheet in &sheets {
            let inputs = DiagnosticInputs::SheetOverflow {
                subject: subject.clone(),
                sheet: sheet.sheet,
            };
            if sheet.summary.is_clear() {
                self.withdraw_diagnostics(&inputs);
                continue;
            }
            let record = self.sheet_overflow_record(&subject, sheet);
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

    /// Whether the store states `sheet` of `subject` as it was found: its
    /// finding current, or no finding for a sheet that is clear.
    fn sheet_overflow_stands(
        &self,
        subject: &CellViewRef,
        sheet: &SheetOverflow,
        facts: SlotFacts,
    ) -> bool {
        let inputs = DiagnosticInputs::SheetOverflow {
            subject: subject.clone(),
            sheet: sheet.sheet,
        };
        match self.diagnostics.batch(&inputs) {
            Some(batch) => {
                !sheet.summary.is_clear()
                    && self.diagnostic_batch_standing(batch, facts).is_current()
            }
            None => sheet.summary.is_clear(),
        }
    }

    /// What of each sheet of the open drawing stands outside its drawing
    /// area, in the catalog's order: the sheet in front through the
    /// advisories the canvas holds, every other sheet on the format it prints
    /// on. A drawing without a catalog is its one sheet.
    fn sheet_overflows(
        &mut self,
        review_markers: SchematicReviewMarkerVisibility,
        symbol_context: &SchematicSymbolContext,
    ) -> Vec<SheetOverflow> {
        let in_front = self.active_drawing_sheet();
        self.hold_overflow_summary(review_markers, symbol_context, &in_front);
        let in_front_id = self.active_sheet_id();
        let shown = SheetOverflow {
            sheet: in_front_id,
            size: in_front.format.authored_size.label().to_owned(),
            summary: self.held_overflow_summary(review_markers, symbol_context, &in_front),
        };
        let (Some(catalog), Some(_)) = (self.active_sheet_catalog(), in_front_id) else {
            return vec![shown];
        };
        let view = model_design_view(self, review_markers);
        catalog
            .sheets()
            .iter()
            .map(|sheet| {
                if Some(sheet.id()) == in_front_id {
                    return shown.clone();
                }
                let format = self.sheet_print_format(sheet);
                let summary = sheet_view::catalog_sheet_overflow_summary(
                    &view,
                    symbol_context,
                    sheet.id(),
                    &DrawingSheetGeometry::from_format(&format),
                );
                SheetOverflow {
                    sheet: Some(sheet.id()),
                    size: format.authored_size.label().to_owned(),
                    summary: Arc::new(summary),
                }
            })
            .collect()
    }

    /// The one finding for `sheet` of `subject`: how many objects stand
    /// outside its drawing area, where, and the way to the first of them and
    /// to the review of them all.
    fn sheet_overflow_record(
        &self,
        subject: &CellViewRef,
        sheet: &SheetOverflow,
    ) -> DiagnosticRecord {
        let project = self.workspace.content.project.id();
        let revision = self.workspace.content.project.revision().get();
        let sheet_id = sheet.sheet;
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
            overflow_message(&sheet.summary, &sheet.size),
        )
        .keyed(key)
        .with_details(overflow_breakdown(&sheet.summary))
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

/// How many objects stand outside the drawing area of a sheet of `size`, or
/// on its title block, as the row states it: `71 objects lie outside the
/// drawing area of ISO A4.`
fn overflow_message(summary: &DrawingSheetOverflowSummary, size: &str) -> String {
    let count = summary.finding_count();
    let (objects, lie) = if count == 1 {
        ("object", "lies")
    } else {
        ("objects", "lie")
    };
    let block = if summary.title_block_collisions > 0 {
        " or on its title block"
    } else {
        ""
    };
    format!("{count} {objects} {lie} outside the drawing area of {size}{block}.")
}

/// The owner a store files a drawing's findings under, whatever case its
/// names are written in.
fn owner_key(subject: &CellViewRef) -> crate::state::CanonicalCellViewOwnerKey {
    crate::state::canonical_cell_view_owner_key(&subject.library, &subject.cell, &subject.view)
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
        crate::state::canonical_cell_view_owner_key(&subject.library, &subject.cell, &subject.view)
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
        assert_eq!(
            overflow_breakdown(&summary(0, 0, 3)),
            "3 overlap the title block."
        );
    }
}
