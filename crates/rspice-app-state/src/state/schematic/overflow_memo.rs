//! The sheet's overflow advisories, kept across frames while the drawing and
//! the sheet stand still.
//!
//! Finding them measures every object's printable extent; the answer changes
//! only on an edit or a sheet change, so a steady frame reuses it.

use std::sync::Arc;

use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::design_management::{SchematicSheetFormat, SheetId};
use rspice_schematic_editor::session::drawing_inputs::DrawingInputs;
use rspice_schematic_editor::view::drawing_sheet::{
    DrawingSheetGeometry, DrawingSheetOverflowSummary,
};

/// Everything the advisories are found from: the drawing, its symbols and
/// active sheet, and the sheet's geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct OverflowKey {
    pub drawing: DrawingInputs,
    pub geometry: DrawingSheetGeometry,
}

/// Everything the advisories of every sheet of a drawing are found from: the
/// drawing, its symbols and its sheet catalog, whichever sheet is in front,
/// and the format a sheet that inherits the project's prints on.
#[derive(Debug, Clone, PartialEq)]
pub struct SheetsOverflowKey {
    pub subject: CellViewRef,
    /// The drawing's inputs with no sheet in front.
    pub drawing: DrawingInputs,
    pub default_format: SchematicSheetFormat,
}

/// What one sheet of a drawing holds outside its drawing area.
#[derive(Debug, Clone)]
pub struct SheetOverflow {
    /// `None` for a drawing without a sheet catalog.
    pub sheet: Option<SheetId>,
    /// What the sheet's size is called.
    pub size: String,
    pub summary: Arc<DrawingSheetOverflowSummary>,
}

/// The advisories of every sheet of one drawing, and whether the Problems
/// page was given them.
#[derive(Debug, Clone)]
struct SheetsOverflow {
    key: SheetsOverflowKey,
    sheets: Vec<SheetOverflow>,
    reported: bool,
}

#[derive(Clone, Default)]
pub struct OverflowSummaryMemo {
    /// The sheet in front, as the canvas paints it.
    entry: Option<(OverflowKey, Arc<DrawingSheetOverflowSummary>)>,
    /// Every sheet of the drawing, as the Problems page states it, so a
    /// frame in which nothing moved finds nothing to state again.
    sheets: Option<SheetsOverflow>,
}

impl std::fmt::Debug for OverflowSummaryMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OverflowSummaryMemo")
            .field(
                "findings",
                &self
                    .entry
                    .as_ref()
                    .map(|(_, summary)| summary.finding_count()),
            )
            .field(
                "sheets",
                &self.sheets.as_ref().map(|held| held.sheets.len()),
            )
            .finish()
    }
}

impl OverflowSummaryMemo {
    /// The advisories found from exactly `key`, if they are held.
    pub fn current(&self, key: &OverflowKey) -> Option<Arc<DrawingSheetOverflowSummary>> {
        self.entry
            .as_ref()
            .filter(|(held, _)| held == key)
            .map(|(_, summary)| Arc::clone(summary))
    }

    pub fn store(&mut self, key: OverflowKey, summary: Arc<DrawingSheetOverflowSummary>) {
        self.entry = Some((key, summary));
    }

    /// The advisories of every sheet found from exactly these inputs, if
    /// they are held, and whether the Problems page was given them.
    pub fn sheets(
        &self,
        subject: &CellViewRef,
        drawing: &DrawingInputs,
        default_format: &SchematicSheetFormat,
    ) -> Option<(&[SheetOverflow], bool)> {
        self.sheets
            .as_ref()
            .filter(|held| {
                held.key.drawing == *drawing
                    && held.key.subject == *subject
                    && held.key.default_format == *default_format
            })
            .map(|held| (held.sheets.as_slice(), held.reported))
    }

    pub fn store_sheets(&mut self, key: SheetsOverflowKey, sheets: Vec<SheetOverflow>) {
        self.sheets = Some(SheetsOverflow {
            key,
            sheets,
            reported: false,
        });
    }

    /// Say that the advisories of every sheet held are the ones the Problems
    /// page was given.
    pub fn mark_reported(&mut self) {
        if let Some(held) = &mut self.sheets {
            held.reported = true;
        }
    }
}
