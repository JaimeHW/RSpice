//! Frozen, authenticated hardcopy sources and their physical geometry.

mod aggregation;
mod design;
mod geometry;
mod mapping;
mod prepared;
mod quick_plot;
mod result_documents;
mod result_panes;
mod result_summary;
mod result_view;
mod retained_results;
mod schematic;
mod schematic_text;
mod semantic;
mod visualization;

pub(crate) use schematic_text::{
    SchematicText, SchematicTextClass, bus_declaration_text, instance_texts, net_label_bounds,
    net_label_text, partner_reference_text, tap_slice_text, wire_bridge_text,
};

pub use aggregation::resolve_hardcopy_source_set_with;
pub use design::{drawing_sheet_title_values, resolve_symbol_document};
pub use geometry::{
    authored_sheet_bounds, clipped_plot_paths, compact_display, drawn_bounds, map_plot_point,
    schematic_bounds, semantic_is_empty, source_set_member_from_resolved, union_bounds,
};
use geometry::{form_layer_mapping, layer_mapping, mapping_entry, symbol_bounds};
use mapping::default_print_mapping;
pub(crate) use mapping::{SYMBOL_PRINT_INK, TRACE_PRINT_INKS, WIRE_PRINT_INK};
pub use prepared::{
    HardcopyCellDrawing, PreparedRetainedHardcopyResolution, RetainedHardcopySourceInput,
};
pub(crate) use quick_plot::PlotArea;
pub(crate) use quick_plot::print_read;
pub use quick_plot::{
    PRINT_COLUMNS_PER_INCH, PlotFrame, QuickAbscissa, QuickResultSeries, ReaderUnits,
    RetainedCursorInterpolation, RetainedQuickMarker, RetainedQuickNote, RetainedQuickNoteAnchor,
    RetainedQuickViewOverlay, RetainedQuickViewOverlays, RetainedQuickViewport,
    nondegenerate_range, plot_axes, print_columns, quick_plot_from_scaled_series,
    quick_plot_from_series, stable_page_id, stable_quick_trace_id,
};
pub use result_documents::{
    resolve_results_sheet, resolve_results_strips, results_strips_identity,
};
pub use result_panes::{HardcopyPane, resolve_result_panes};
pub use result_summary::{LaidCell, LaidSummary};
pub(crate) use result_summary::{SUMMARY_MARGIN_UM, SUMMARY_TITLE_UM, TABLE_TITLE_UM};
pub use result_view::{
    QuickHistogramSettings, QuickSheetReading, QuickSmithSettings, QuickSpectrum,
    ResultsQuickViewPresentation, RetainedQuickViewSource, resolve_results_quick_view_parts,
    results_quick_view_identity,
};
pub use retained_results::{HardcopyRun, HardcopyWaveform, restore_hardcopy_runs};
use rspice_design::schematic::component::Component;
use rspice_design::symbol::{SymbolDocument, SymbolShape};
use rspice_design_model::{Point, design_management::SchematicSheetFormat};
use rspice_hardcopy_contract::sources::{
    DISPLAY_NAME_LIMIT, HardcopySourceError, HardcopySourceIdentity, HardcopySourceSet,
    HardcopySourceSetMember, SOURCE_KEY_LIMIT, canonical_digest, validate_label,
};
use rspice_hardcopy_contract::{
    ActiveHardcopySource, HardcopyDocumentId, HardcopyDocumentKind, HardcopyScope, Length,
    PrintColor, PrintMappingEntry, PrintMappingTable, PrintObjectIdentity, PrintObjectKind,
    PrintRedundancy,
};
use rspice_results::result_presentation::ResultViewer;
use rspice_results::visualization_document::{
    AxisScale, MAX_ANNOTATION_TEXT_BYTES, MAX_VISUALIZATION_LABEL_BYTES,
};
use rspice_vocabulary::product::ContentDigest;
pub use schematic::{
    SchematicHardcopySelection, SchematicHardcopySource, SchematicSheetSetHardcopySource,
    resolve_all_schematic_sheets, resolve_schematic_source, schematic_sheet_identity,
};
pub use semantic::*;
use sha2::{Digest as _, Sha256};
pub use visualization::{visualization_document_pane_source_key, visualization_pane_title};

/// Natural physical scale for schematic coordinates.
///
/// The authored drawing-sheet contract defines exactly four editor units per
/// millimetre. Page fitting can subsequently scale this scene, but retaining
/// the exact 250 micrometre calibration here keeps canvas coordinates,
/// overflow reports, and 1:1 hardcopy physically identical on every target.
pub const SCHEMATIC_UNIT_UM: i64 = 250;
/// Fixed top-left authored page origin in schematic world units.
pub const SCHEMATIC_SHEET_ORIGIN_X_UNITS: i64 = -140;
pub const SCHEMATIC_SHEET_ORIGIN_Y_UNITS: i64 = -40;
/// Natural active-plot canvas, 10 inches wide and as tall as lets its strips
/// fill a landscape page's content once its header, legend and footer are
/// set.
pub const PLOT_WIDTH_UM: i64 = 254_000;
pub const PLOT_HEIGHT_UM: i64 = 176_200;
/// The gap between the pages a paged or aggregated source stacks.
pub const PAGE_GAP_UM: i64 = 5_000;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub const MAX_WORKER_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(super) const WORKER_SNAPSHOT_SCHEMA_VERSION: u32 = 5;
const SCHEMATIC_EDGE_ALLOWANCE_UNITS: i64 = 16;
const SYMBOL_EDGE_ALLOWANCE_UNITS: i64 = 10;
/// Where a symbol printed alone letters a pin's name: this many micrometres
/// right of and above its terminal, set from its start on its baseline.
pub(crate) const SYMBOL_VIEW_PIN_NAME_OFFSET_UM: (i64, i64) = (1_000, -800);
/// The height of the sans face a symbol printed alone letters pin names in.
pub(crate) const SYMBOL_VIEW_PIN_NAME_SIZE_UM: u64 = 2_300;
pub const PLOT_INSET_UM: i64 = 12_700;

/// How wide `text` sets in `role` at `size_um`, in micrometres.
pub(crate) fn set_width(role: rspice_fonts::Role, text: &str, size_um: u64) -> u64 {
    (rspice_fonts::print::width_em(role, text) * size_um as f64).ceil() as u64
}

/// A name off a result, held to what the result's own document allows one, so
/// whatever a document keeps prints.
fn validate_name(field: &'static str, name: &str) -> Result<(), HardcopySourceError> {
    validate_written(field, name, MAX_VISUALIZATION_LABEL_BYTES)
}

/// Words the reader wrote on a result, of at most `maximum_bytes`.
fn validate_written(
    field: &'static str,
    text: &str,
    maximum_bytes: usize,
) -> Result<(), HardcopySourceError> {
    if text.trim().is_empty() || text.len() > maximum_bytes || text.chars().any(char::is_control) {
        return Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(format!(
            "{field} is blank, holds a control character or is longer than {maximum_bytes} bytes"
        )));
    }
    Ok(())
}

/// The screen's axis grammar in page measure: the screen letters a plot's
/// values 11 px high and the page letters them 2.3 mm, so a pixel of the
/// screen's axis row is this much of the page.
pub const AXIS_PIXEL_UM: i64 = 2_300 / 11;
/// The gutter's values end this far left of the frame: the screen's 7 px.
pub const Y_VALUE_GAP_UM: i64 = 7 * AXIS_PIXEL_UM;
/// An ordinate's unit stands alone at the head of its values where the
/// topmost is at least this far under the frame's top: a value's height and
/// a half, and the 4 px the screen keeps between two values.
pub const Y_UNIT_ROOM_UM: i64 = 3 * 2_300 / 2 + 4 * AXIS_PIXEL_UM;
/// The abscissa's caption ends this far left of the frame, in the gutter
/// beside the values under it: the screen's 8 px.
pub const X_CAPTION_GAP_UM: i64 = 8 * AXIS_PIXEL_UM;
/// The abscissa's caption is lettered this high: the screen's 10 px.
pub const X_CAPTION_TEXT_UM: u64 = 10 * AXIS_PIXEL_UM.unsigned_abs();
/// The room left of a frame the caption can take: the inset, less the space
/// before the frame, and 3 mm of the paper's margin beyond it, which the
/// margins a page starts with leave clear on Letter as on A4.
const X_CAPTION_GUTTER_UM: u64 = (PLOT_INSET_UM - X_CAPTION_GAP_UM + 3_000).unsigned_abs();
/// A caption too long for the gutter stands this far under the frame, clear
/// of the values above it.
const X_CAPTION_BELOW_UM: i64 = 5_000;
/// A value at either end of the abscissa stands this far inside the frame,
/// as the screen holds it 2 px in, clear of the caption.
pub const X_EDGE_VALUE_INSET_UM: i64 = 2 * AXIS_PIXEL_UM;

/// Validate captured source semantics and bind their exact publication identity.
pub fn resolve_semantic_source(
    identity: HardcopySourceIdentity,
    content_digest: ContentDigest,
    kind: HardcopyDocumentKind,
    scope: HardcopyScope,
    semantic_document: HardcopySemanticDocument,
    bounds: SemanticBounds,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    identity.validate()?;
    semantic::validate_worker_semantics(&semantic_document)?;
    finish_resolved(
        identity,
        content_digest,
        kind,
        scope,
        semantic_document,
        bounds,
    )
}

fn finish_resolved(
    identity: HardcopySourceIdentity,
    content_digest: ContentDigest,
    kind: HardcopyDocumentKind,
    scope: HardcopyScope,
    semantic_document: HardcopySemanticDocument,
    bounds: SemanticBounds,
) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    let content_extent = bounds.content_extent()?;
    let default_print_mapping = default_print_mapping(&semantic_document)?;
    let authority = ActiveHardcopySource::try_new(
        identity.document_id,
        identity.revision,
        content_digest,
        identity.display_name,
        kind,
        scope,
    )
    .map_err(|error| HardcopySourceError::HardcopyContract(error.to_string()))?;
    Ok(ResolvedHardcopyDocument {
        source_key: identity.source_key,
        authority,
        semantic_document,
        bounds,
        content_extent,
        default_print_mapping,
    })
}
