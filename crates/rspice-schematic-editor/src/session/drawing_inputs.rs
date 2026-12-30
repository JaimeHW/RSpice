//! What identifies the state of the open drawing to whatever is derived from
//! it and held across frames.

use rspice_design_model::design_management::SheetId;

/// What a canvas derivation reads from the drawing besides its own inputs:
/// the drawing as it stands, the symbols that give its pins and bounds, and
/// the sheet whose objects it may reach. Shared by every memo that holds
/// something derived from the open drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawingInputs {
    /// The stamp of the drawing's content, which every edit issues anew: no
    /// two drawings that differ share one.
    pub content: u64,
    pub symbol_revision: u64,
    pub active_sheet: Option<SheetId>,
    pub sheet_catalog_revision: Option<u64>,
}
