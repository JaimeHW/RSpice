//! How the Print and Export dialog names its settings: the label each value is shown
//! by, the key a choice list stores it under, and the options a list offers.

use super::*;

pub(super) fn document_kind_label(kind: HardcopyDocumentKind) -> &'static str {
    match kind {
        HardcopyDocumentKind::SchematicOrSymbol => "Schematic",
        HardcopyDocumentKind::LayoutWithLayerLegend => "Layout + layer legend",
        HardcopyDocumentKind::PlotOrWorksheet => "Plot / worksheet",
        HardcopyDocumentKind::EngineeringDocument => "Engineering document",
    }
}

/// A scope as the Extent list names it for a document of `kind`: a schematic
/// has sheets and a plot panes, and each is named for what it has.
pub(super) fn scope_label(
    scope: &HardcopyScope,
    kind: Option<HardcopyDocumentKind>,
) -> &'static str {
    match scope {
        HardcopyScope::Selection => "Selection",
        HardcopyScope::CurrentSheet => "This sheet",
        HardcopyScope::WholeHierarchy => "All cells in this design",
        HardcopyScope::ActivePlotDocument => "This plot",
        HardcopyScope::ActiveDocument => "This document",
        HardcopyScope::AllSheetsOrPanes => match kind {
            Some(HardcopyDocumentKind::SchematicOrSymbol) => "Every sheet",
            Some(HardcopyDocumentKind::PlotOrWorksheet) => "Every pane",
            _ => "Every sheet or pane",
        },
        HardcopyScope::NamedPrintSet(_) => "Print set",
    }
}

/// What a print of all the cells leaves out: the cells the design uses whose
/// view has no drawing. Three are named, and the rest counted.
pub(super) fn left_out_note(cells: &[String]) -> Option<String> {
    const NAMED: usize = 3;
    let names = match cells {
        [] => return None,
        [one] => return Some(format!("{one} has no drawing and is left out.")),
        _ if cells.len() > NAMED => {
            let rest = cells.len() - NAMED;
            format!("{} and {rest} more", cells[..NAMED].join(", "))
        }
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    };
    Some(format!("{names} have no drawing and are left out."))
}

pub(super) fn paper_label(paper: &PaperDraft) -> String {
    match paper {
        PaperDraft::Standard(paper) => standard_paper_label(*paper).to_owned(),
        PaperDraft::MatchAuthoredSheets => "Match each drawing sheet".to_owned(),
        PaperDraft::Custom { name, .. } => format!("Custom · {name}"),
    }
}

pub(super) fn scale_key(value: ScaleMode) -> u8 {
    match value {
        ScaleMode::FitPrintableArea => 0,
        ScaleMode::EngineeringOneToOne => 1,
        ScaleMode::CustomPercent { .. } => 2,
        ScaleMode::FitWidth => 3,
    }
}

pub(super) fn format_label(format: OutputFormat) -> &'static str {
    match format {
        OutputFormat::NativePrinter => "System printer",
        OutputFormat::BrowserPrintDocument => {
            if cfg!(target_arch = "wasm32") {
                "Browser print dialog"
            } else {
                "Print-ready document"
            }
        }
        OutputFormat::PdfVector => "PDF · vector",
        OutputFormat::PdfA => "PDF/A · vector",
        OutputFormat::SvgVector => "SVG · vector",
        // The resolution is its own field, so the format no longer spells one
        // out. It used to read "PNG · 600 dpi" — a number nobody could change,
        // and on a browser-sized raster budget one nothing could deliver.
        OutputFormat::Png { .. } => "PNG · raster",
        OutputFormat::Tiff { .. } => "TIFF · raster",
    }
}

pub(super) fn background_label(background: BackgroundMode) -> &'static str {
    match background {
        BackgroundMode::White => "White",
        BackgroundMode::Transparent => "Transparent · PDF or SVG",
        BackgroundMode::WorkspaceBackground => "Workspace background",
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub(super) fn duplex_label(value: DuplexMode) -> &'static str {
    match value {
        DuplexMode::Off => "Off",
        DuplexMode::LongEdge => "Long edge",
        DuplexMode::ShortEdge => "Short edge",
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub(super) fn media_label(value: &PrinterMediaSource) -> String {
    match value {
        PrinterMediaSource::AutomaticCompatibleTray => "Automatic compatible tray".to_owned(),
        PrinterMediaSource::NamedTray(name) => name.clone(),
        PrinterMediaSource::ManualFeed => "Manual feed".to_owned(),
        PrinterMediaSource::Roll { width } => {
            format!("Roll · {} μm", width.micrometres())
        }
    }
}
