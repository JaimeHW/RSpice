//! A page not printed or exported before follows its target until the user
//! changes it, and so does one whose printer or paper is gone.
//!
//! In a file, a drawing sheet is laid out as drawn: its own paper, at 1:1.
//! Anything else is fitted to A4 where the project's lengths are metric and
//! to US Letter where they are in inches. Sent to a printer, either is fitted
//! to the printable area of the paper the printer starts on (a sheet's own
//! when the printer offers it), clear of the margin the driver cannot print,
//! so a print with nothing saved is never refused for ink the printer cannot
//! reach. Only a 1:1 the user chose can be. The dialog lays the page out
//! again only while it is exactly as the dialog last laid it; anything the
//! user changed stays, and goes along to another source.

use super::*;
use crate::workbench::hardcopy_adapters::print::{
    PrinterCapabilitySnapshot, PrinterPaperCapability,
};
use rspice_hardcopy::render::{PrinterMarginShortfall, printer_margin_shortfall};
use rspice_hardcopy_contract::PrinterRasterGeometry;

/// A sheet's paper and a printer's are the same paper within this, as the
/// printer selection matches them.
const PAPER_MATCH_UM: u64 = 100;

/// How the dialog last laid the page out, and how a file lays it out while
/// nothing else is saved for the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageAsLaid {
    in_file: HardcopySetup,
    laid_out: HardcopySetup,
    /// The page is the one last printed or exported, and stays as it is.
    saved: bool,
}

/// The page of a file of `document`, where nothing is saved for it: its own
/// sheets' or, with none, the usual paper where lengths are read in `unit`.
pub(super) fn page_in_file(document: &ResolvedHardcopyDocument, unit: LengthUnit) -> HardcopySetup {
    if let Some(sheets) = sheet_as_drawn(document) {
        return sheets;
    }
    let letter = HardcopySetup::default();
    match unit {
        LengthUnit::Inches => letter,
        LengthUnit::Millimetres => with_page(
            &letter,
            PaperSize::Standard(StandardPaper::A4),
            letter.physical_page().margins(),
            letter.scale(),
        )
        .unwrap_or(letter),
    }
}

/// `setup` on `paper` inside `margins`, at `scale`.
fn with_page(
    setup: &HardcopySetup,
    paper: PaperSize,
    margins: PageMargins,
    scale: ScaleMode,
) -> Result<HardcopySetup, HardcopyError> {
    HardcopySetup::try_new_with_schematic(
        PhysicalPageSetup::try_new(paper, margins, setup.physical_page().orientation())?,
        scale,
        setup.render().clone(),
        setup.decorations().clone(),
        setup.schematic(),
        setup.print_mapping().clone(),
    )
}

pub(super) fn prints_sheets(setup: &HardcopySetup) -> bool {
    matches!(
        setup.physical_page().paper(),
        PaperSize::MatchAuthoredSheets(_)
    )
}

impl PageAsLaid {
    pub(super) const fn new(in_file: HardcopySetup, laid_out: HardcopySetup, saved: bool) -> Self {
        Self {
            in_file,
            laid_out,
            saved,
        }
    }

    /// Whether `page` is laid out as the dialog last did.
    pub(super) fn is_same_page(&self, page: &HardcopySetup) -> bool {
        same_page(page, &self.laid_out)
    }
}

impl HardcopyDialogState {
    /// Lay the page out for where it now goes, while the reader has left it
    /// as the dialog last laid it.
    pub(crate) fn follow_target(&mut self) {
        if self.format == OutputFormat::NativePrinter {
            self.fit_page_to_printer();
        } else if let Some((in_file, _)) = self.followed_unsaved_page() {
            self.lay_out_unsaved_page(&in_file);
        }
    }

    /// Fit a page with nothing saved to the printable area of the paper it
    /// prints on with this printer, in its own orientation, centred, a sheet
    /// with the header, legend and provenance bands still off. Its margin is
    /// set once the driver's printable rectangle for that paper is known; see
    /// [`Self::keep_unsaved_page_inside`]. Returns whether the page was laid
    /// out again.
    pub fn fit_unsaved_page_to_printer(
        &mut self,
        capabilities: &PrinterCapabilitySnapshot,
        default_paper: Option<i16>,
    ) -> bool {
        let Some((in_file, _)) = self.followed_unsaved_page() else {
            return false;
        };
        let Some(paper) = unsaved_page_paper(&in_file, capabilities.papers(), default_paper) else {
            return false;
        };
        let margins = if prints_sheets(&in_file) {
            PageMargins::uniform(Length::ZERO)
        } else {
            in_file.physical_page().margins()
        };
        let Ok(fitted) = offered_paper(paper)
            .and_then(|paper| with_page(&in_file, paper, margins, ScaleMode::FitPrintableArea))
        else {
            return false;
        };
        self.lay_out_unsaved_page(&fitted)
    }

    /// Keep a fitted page with nothing saved clear of the widest margin the
    /// driver cannot print: a sheet inside just that on every side, so it
    /// stays centred on its paper, any other page inside its own margins where
    /// they are wider.
    pub fn keep_unsaved_page_inside(&mut self, geometry: PrinterRasterGeometry, dpi: u16) {
        let Some((in_file, laid_out)) = self.followed_unsaved_page() else {
            return;
        };
        let widest = widest_unprintable_margin(geometry, dpi, self.display_unit);
        let physical = laid_out.physical_page();
        let own = physical.margins();
        let margins = if prints_sheets(&in_file) {
            PageMargins::uniform(widest)
        } else {
            PageMargins {
                top: own.top.max(widest),
                right: own.right.max(widest),
                bottom: own.bottom.max(widest),
                left: own.left.max(widest),
            }
        };
        let paper = physical.paper().clone();
        let Ok(inside) = with_page(&laid_out, paper, margins, laid_out.scale()) else {
            return;
        };
        self.lay_out_unsaved_page(&inside);
    }

    /// How far the ink of the page in preview reaches into the strip the
    /// selected printer cannot print, measured on the preview against the
    /// printable area the platform states for the paper. `None` when every
    /// mark prints, when no printer is the target, or when nothing states
    /// the printer's area.
    pub(crate) fn preview_printer_shortfall(&self) -> Option<PrinterMarginShortfall> {
        if self.format != OutputFormat::NativePrinter {
            return None;
        }
        let job = self.printer_job.as_ref()?;
        if !self
            .printer_capabilities
            .as_ref()?
            .states_printable_area(job.selected_paper_id())
        {
            return None;
        }
        let preview = self.preview.as_ref()?;
        let ink = preview.ink(self.preview_plan.as_ref()?)?;
        // The printer's rectangle, in the preview's pixels: its margins grow
        // to whole preview pixels, so a mark the preview shows inside them is
        // inside them on paper too.
        let geometry = job.raster_geometry();
        let (width, height) = geometry.physical_size_px();
        let (x, y, printable_width, printable_height) = geometry.printable_rect_px();
        let across = |pixels: u32, from: u32, to: u32| {
            u32::try_from((u64::from(pixels) * u64::from(to)).div_ceil(u64::from(from.max(1))))
                .unwrap_or(u32::MAX)
        };
        let (preview_width, preview_height) = (preview.width(), preview.height());
        let left = across(x, width, preview_width);
        let top = across(y, height, preview_height);
        let right = across(
            width.saturating_sub(x.saturating_add(printable_width)),
            width,
            preview_width,
        );
        let bottom = across(
            height.saturating_sub(y.saturating_add(printable_height)),
            height,
            preview_height,
        );
        printer_margin_shortfall(
            Some(ink),
            (preview_width, preview_height),
            (
                left,
                top,
                preview_width.saturating_sub(left.saturating_add(right)),
                preview_height.saturating_sub(top.saturating_add(bottom)),
            ),
            preview.dpi(),
        )
    }

    /// Whether a 1:1 page goes to a printer that states no printable area,
    /// so nothing can check the page against what it can print.
    pub(crate) fn printer_area_unstated(&self) -> bool {
        self.format == OutputFormat::NativePrinter
            && self.scale == ScaleMode::EngineeringOneToOne
            && self.printer_job.as_ref().is_some_and(|job| {
                self.printer_capabilities
                    .as_ref()
                    .is_some_and(|capabilities| {
                        !capabilities.states_printable_area(job.selected_paper_id())
                    })
            })
    }

    /// How a file lays out the page with nothing saved and how it is laid out
    /// now, while it is still as the dialog last laid it.
    fn followed_unsaved_page(&self) -> Option<(HardcopySetup, HardcopySetup)> {
        let laid = self.page_as_laid.as_ref()?;
        if laid.saved {
            return None;
        }
        let current = self.page_layout().ok()?;
        laid.is_same_page(&current)
            .then(|| (laid.in_file.clone(), laid.laid_out.clone()))
    }

    /// Lay out a page saved for a printer or a paper that is gone as one with
    /// nothing saved.
    pub(super) fn drop_saved_page(&mut self) {
        if let Some(laid) = self.page_as_laid.as_mut() {
            laid.saved = false;
        }
    }

    /// Lay the page out as `layout` does, leaving where it is sent, its
    /// colour, fonts and print mapping as they are, and remember the page as
    /// the draft now builds it.
    fn lay_out_unsaved_page(&mut self, layout: &HardcopySetup) -> bool {
        let unit = self.display_unit;
        let physical = layout.physical_page();
        let margins = physical.margins();
        self.paper = PaperDraft::from_paper(physical.paper(), unit);
        self.orientation = physical.orientation();
        self.margin_top = format_length(margins.top, unit);
        self.margin_right = format_length(margins.right, unit);
        self.margin_bottom = format_length(margins.bottom, unit);
        self.margin_left = format_length(margins.left, unit);
        // Laid out here, not chosen: the Margins row reads them afresh.
        self.margins_choice = None;
        self.scale = layout.scale();
        let decorations = layout.decorations();
        self.include_legends = decorations.includes_legends();
        self.include_header = decorations.includes_header();
        self.include_provenance = decorations.includes_provenance();
        self.include_cursors_markers = decorations.includes_cursors_and_markers();
        self.include_notes = decorations.includes_notes();
        let laid_out = self.page_layout().ok();
        match (self.page_as_laid.as_mut(), laid_out) {
            (Some(sheet), Some(laid_out)) => {
                sheet.laid_out = laid_out;
                true
            }
            _ => {
                self.page_as_laid = None;
                false
            }
        }
    }
}

/// Whether two setups lay out the same page, whatever each is sent to.
fn same_page(left: &HardcopySetup, right: &HardcopySetup) -> bool {
    left.physical_page() == right.physical_page()
        && left.scale() == right.scale()
        && left.decorations() == right.decorations()
        && left.schematic() == right.schematic()
}

/// The paper a page with nothing saved prints on: a sheet's own when the
/// printer offers it, otherwise the driver's default paper. When the driver
/// names none, the offered paper of the page's own family (A4 for an ISO
/// size, US Letter for any other), and failing that the first paper offered.
fn unsaved_page_paper<'a>(
    in_file: &HardcopySetup,
    papers: &'a [PrinterPaperCapability],
    default_paper: Option<i16>,
) -> Option<&'a PrinterPaperCapability> {
    let offered = |(width, height): (Length, Length)| {
        papers.iter().find(|paper| {
            let (paper_width, paper_height) = paper.portrait_dimensions_um();
            paper_width.abs_diff(width.micrometres()) <= PAPER_MATCH_UM
                && paper_height.abs_diff(height.micrometres()) <= PAPER_MATCH_UM
        })
    };
    let sheet = match in_file.physical_page().paper() {
        PaperSize::MatchAuthoredSheets(media) => media
            .first()
            .filter(|first| {
                media
                    .iter()
                    .all(|other| other.portrait_dimensions() == first.portrait_dimensions())
            })
            .map(AuthoredSheetMedia::portrait_dimensions),
        _ => None,
    };
    let own = match in_file.physical_page().paper() {
        PaperSize::Standard(standard) => Some(standard.portrait_dimensions()),
        _ => sheet,
    };
    let family = own.map_or(StandardPaper::Letter, |(width, height)| {
        let ratio = height.micrometres() as f64 / width.micrometres().max(1) as f64;
        if (ratio - std::f64::consts::SQRT_2).abs() < 0.01 {
            StandardPaper::A4
        } else {
            StandardPaper::Letter
        }
    });
    sheet
        .and_then(offered)
        .or_else(|| {
            default_paper.and_then(|id| papers.iter().find(|paper| paper.platform_id() == id))
        })
        .or_else(|| offered(family.portrait_dimensions()))
        .or_else(|| papers.first())
}

/// A printer's `paper` as a page setup names it.
fn offered_paper(paper: &PrinterPaperCapability) -> Result<PaperSize, HardcopyError> {
    let (width_um, height_um) = paper.portrait_dimensions_um();
    let (width, height) = (
        Length::from_micrometres(width_um),
        Length::from_micrometres(height_um),
    );
    let standard = [
        StandardPaper::Letter,
        StandardPaper::Legal,
        StandardPaper::Tabloid,
        StandardPaper::A4,
        StandardPaper::A3,
        StandardPaper::A2,
        StandardPaper::A1,
        StandardPaper::A0,
    ]
    .into_iter()
    .find(|standard| {
        let (standard_width, standard_height) = standard.portrait_dimensions();
        standard_width.micrometres().abs_diff(width_um) <= PAPER_MATCH_UM
            && standard_height.micrometres().abs_diff(height_um) <= PAPER_MATCH_UM
    });
    Ok(match standard {
        Some(standard) => PaperSize::Standard(standard),
        None => PaperSize::Custom(CustomPaper::try_new(
            paper.display_name(),
            width,
            height,
            LengthUnit::Millimetres,
        )?),
    })
}

/// The widest strip on any side of the page the driver cannot print,
/// rounded up to the step a margin is read in `unit`, so the margin fields
/// read it as typed (0.17 in, not 0.169291) and it still clears the strip.
pub(super) fn widest_unprintable_margin(
    geometry: PrinterRasterGeometry,
    dpi: u16,
    unit: LengthUnit,
) -> Length {
    let (width, height) = geometry.physical_size_px();
    let (x, y, printable_width, printable_height) = geometry.printable_rect_px();
    let widest = [
        x,
        y,
        width.saturating_sub(x.saturating_add(printable_width)),
        height.saturating_sub(y.saturating_add(printable_height)),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    let micrometres = (u64::from(widest) * 25_400).div_ceil(u64::from(dpi.max(1)));
    let step = super::margin_step_um(unit);
    Length::from_micrometres(micrometres.div_ceil(step) * step)
}
