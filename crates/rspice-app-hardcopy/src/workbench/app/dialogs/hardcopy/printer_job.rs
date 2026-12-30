//! The printer a draft goes to, and the job made for it.
//!
//! There is a job only while the printer has the paper the page is laid on.
//! What the reader chose for the printer is kept apart from it, so the job is
//! made again, with the same choices, whenever the source, its extent, the
//! paper or the orientation changes.

use super::printer_service::PrinterMode;
use super::*;
#[cfg(any(test, not(target_arch = "wasm32")))]
use crate::workbench::hardcopy_adapters::print::PrinterDescription;
use crate::workbench::hardcopy_adapters::print::{
    DriverSettings, PrinterCapabilitySnapshot, PrinterDriverSettingsSuggestion,
    PrinterPaperCapability,
};
use rspice_hardcopy_contract::{DuplexMode, PrinterMediaSource, ResolvedOrientation};

/// The resolution a new job starts at, where the printer has it.
const USUAL_PRINTER_DPI: u16 = 600;

/// What the reader chose for the printer. A printer that lacks one of these
/// prints with its own default instead, and the choice stays for a printer
/// that has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrinterChoices {
    /// The printer's own number of the paper, where its driver's settings
    /// named one: a printer can have two papers of the same size.
    paper_id: Option<i16>,
    pub(crate) media_source: PrinterMediaSource,
    /// `None` until one is chosen.
    pub(crate) resolution_dpi: Option<u16>,
    pub(crate) duplex: DuplexMode,
    pub(crate) copies: u16,
    pub(crate) collate: bool,
    /// All else that was set in the driver's own window.
    pub(crate) driver: Option<DriverSettings>,
}

impl Default for PrinterChoices {
    fn default() -> Self {
        Self {
            paper_id: None,
            media_source: PrinterMediaSource::AutomaticCompatibleTray,
            resolution_dpi: None,
            duplex: DuplexMode::Off,
            copies: 1,
            collate: false,
            driver: None,
        }
    }
}

impl From<&PrinterJobSettings> for PrinterChoices {
    fn from(job: &PrinterJobSettings) -> Self {
        Self {
            paper_id: job.selected_paper_id().parse().ok(),
            media_source: job.media_source().clone(),
            resolution_dpi: Some(job.resolution_dpi()),
            duplex: job.duplex(),
            copies: job.copies(),
            collate: job.collate(),
            driver: None,
        }
    }
}

impl PrinterChoices {
    /// Take what the reader set in the driver's own dialog.
    fn take_driver_settings(
        &mut self,
        settings: PrinterDriverSettingsSuggestion,
        driver: Option<DriverSettings>,
    ) {
        *self = Self {
            paper_id: settings.paper_platform_id,
            media_source: settings.media_source,
            resolution_dpi: settings.resolution_dpi.or(self.resolution_dpi),
            duplex: settings.duplex,
            copies: settings.copies,
            collate: settings.collate,
            driver,
        };
    }

    /// What a job on this printer takes of the choices.
    pub(crate) fn on(&self, printer: &PrinterCapabilitySnapshot) -> Self {
        let copies = self.copies.clamp(1, printer.maximum_copies());
        Self {
            paper_id: self.paper_id,
            media_source: Some(&self.media_source)
                .filter(|source| media_supported(source, printer))
                .cloned()
                .unwrap_or(PrinterMediaSource::AutomaticCompatibleTray),
            resolution_dpi: self
                .resolution_dpi
                .filter(|dpi| square_resolutions(printer).any(|offered| offered == *dpi))
                .or_else(|| usual_resolution(square_resolutions(printer))),
            duplex: Some(self.duplex)
                .filter(|duplex| printer.duplex_modes().contains(duplex))
                .unwrap_or(DuplexMode::Off),
            copies,
            collate: self.collate && copies > 1 && printer.supports_collation(),
            driver: self
                .driver
                .clone()
                .filter(|settings| settings.is_of(printer)),
        }
    }
}

impl HardcopyDialogState {
    /// Print to `printer`, with the choices made so far or, where the reader
    /// set it up in its driver's own dialog, with `settings`. A page with
    /// nothing saved is fitted to the paper the printer gives it, unless the
    /// driver's settings just named one.
    pub(crate) fn choose_printer(
        &mut self,
        printer: PrinterCapabilitySnapshot,
        settings: Option<(PrinterDriverSettingsSuggestion, Option<DriverSettings>)>,
    ) {
        let fits = settings.is_none();
        if let Some((settings, driver)) = settings {
            if let Some(turned) = settings
                .orientation
                .filter(|orientation| *orientation != self.page_orientation())
            {
                self.orientation = match turned {
                    ResolvedOrientation::Portrait => Orientation::Portrait,
                    ResolvedOrientation::Landscape => Orientation::Landscape,
                };
            }
            self.printer_choices.take_driver_settings(settings, driver);
        } else if self.printer_choices.driver.is_none() {
            self.printer_choices.driver = self.last_driver_settings.clone();
        }
        self.printer_id = printer.device_id().to_owned();
        self.printer_capabilities = Some(printer);
        // Chosen again, a printer that would not answer is asked again.
        self.printers.ask_none();
        // The page previews in the colors the chosen printer prints, not
        // only once Output is opened.
        self.fit_colors_to_printer();
        if fits {
            self.fit_page_to_printer();
        }
        self.refresh_preview();
    }

    /// Print to the printer named `printer_id`, once it has said what it is.
    pub(crate) fn ask_printer(&mut self, printer_id: &str) {
        if self.printer_id != printer_id {
            self.printer_id = printer_id.to_owned();
            self.printer_job = None;
        }
        self.printer_capabilities = None;
        self.printers.ask(printer_id);
        self.refresh_preview();
    }

    /// Print to `printer`, which has just said what it is. A print to a file
    /// has no use for it: its page, and a job on its way, are no printer's.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn take_printer(&mut self, printer: PrinterDescription) {
        self.printers.know(&printer);
        if self.format == OutputFormat::NativePrinter {
            self.choose_printer(printer.capabilities, None);
        }
    }

    /// Take what the system and its printers have answered since they were
    /// last looked at. The page goes to the printer it was saved for, else to
    /// the one the system prints on.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_printer_answers(&mut self) {
        let to_printer = self.format == OutputFormat::NativePrinter;
        if self.printers.names_came() && to_printer {
            let names = self.printers.names();
            let saved = names.iter().find(|name| **name == self.printer_id);
            let gone = saved.is_none();
            let first = saved.or_else(|| names.first()).cloned();
            if gone {
                self.drop_saved_page();
            }
            match first {
                Some(printer) => self.ask_printer(&printer),
                None => self.clear_printer(),
            }
        }
        if let Some((asked, answer)) = self.printers.chosen_came() {
            match answer {
                Some(printer) => self.take_printer(printer),
                None if to_printer && asked == self.printer_id => {
                    self.printer_job = None;
                    self.refresh_preview();
                }
                None => {}
            }
        }
        if self.printers.mode_came() {
            self.fit_page_to_printer();
            self.refresh_preview();
        }
        // The page on the desk is no longer the one that is set up: once the
        // printer is late with the new one, the desk says so.
        if self.preview_plan.is_some()
            && self.looks_for_its_printer()
            && matches!(
                self.printers.waits_for(),
                Some(PrinterWait::Answer { late: true } | PrinterWait::Names { late: true })
            )
        {
            self.preview_plan = None;
            self.invalidate_preview_raster();
        }
    }

    /// Whether what the dialog makes is a file: an export, or a print to one.
    pub(crate) const fn goes_to_a_file(&self) -> bool {
        !matches!(
            self.format,
            OutputFormat::NativePrinter | OutputFormat::BrowserPrintDocument
        )
    }

    /// Fit a page with nothing saved to the paper the chosen printer gives
    /// it, inside the margin the printer cannot print.
    pub(super) fn fit_page_to_printer(&mut self) {
        if self.format != OutputFormat::NativePrinter {
            return;
        }
        let Some(printer) = self.printer_capabilities.clone() else {
            return;
        };
        if self.printer_paper(&printer).is_none() {
            self.drop_saved_page();
        }
        let default_paper = self.printers.default_paper(printer.device_id());
        if self.fit_unsaved_page_to_printer(&printer, default_paper)
            && self.remake_printer_job()
            && let Some(job) = self.printer_job.as_ref()
        {
            let (geometry, dpi) = (job.raster_geometry(), job.resolution_dpi());
            self.keep_unsaved_page_inside(geometry, dpi);
        }
    }

    /// Make the printer's job again for the page as it is now. Returns
    /// whether the page can go where it is sent: always to a file, and to a
    /// printer once it has a job. A job read from a saved setup stays as it
    /// is until its printer is found.
    pub(crate) fn remake_printer_job(&mut self) -> bool {
        if self.format != OutputFormat::NativePrinter {
            return true;
        }
        self.refused_page = None;
        let Some(printer) = self.printer_capabilities.as_ref() else {
            return false;
        };
        let Some(paper_id) = self
            .printer_paper(printer)
            .map(PrinterPaperCapability::platform_id)
        else {
            self.printer_job = None;
            return false;
        };
        let chosen = self.printer_choices.on(printer);
        let mode = PrinterMode {
            printer: printer.content_digest(),
            paper_id,
            dpi: chosen.resolution_dpi.unwrap_or(USUAL_PRINTER_DPI),
            orientation: self.page_orientation(),
            driver: chosen.driver.as_ref().map(DriverSettings::digest),
        };
        let geometry = match self
            .printers
            .geometry(printer, mode, chosen.driver.as_ref())
        {
            Some(Err(refusal)) => {
                self.refused_page = Some(refusal);
                None
            }
            Some(Ok(geometry)) => Some(geometry),
            None => None,
        };
        self.printer_job = geometry.and_then(|geometry| {
            PrinterJobSettings::try_new(
                mode.printer,
                paper_id.to_string(),
                geometry,
                chosen.media_source,
                mode.dpi,
                chosen.duplex,
                chosen.copies,
                chosen.collate,
            )
            .ok()
        });
        self.printer_job.is_some()
    }

    /// Why there is no job to print.
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn no_printer_job(&self) -> HardcopyDialogError {
        if let Some(paper) = self.paper_the_printer_lacks() {
            return HardcopyDialogError::PrinterLacksPaper { paper };
        }
        self.refused_page.clone().map_or(
            HardcopyDialogError::MissingPrinterCapabilities,
            HardcopyDialogError::PrinterRefusedPage,
        )
    }

    /// The paper of `printer` the page is laid on: the one its driver's
    /// settings named while it has the page's size, or the first that does.
    fn printer_paper<'a>(
        &self,
        printer: &'a PrinterCapabilitySnapshot,
    ) -> Option<&'a PrinterPaperCapability> {
        let (width, height) = self.page_paper()?.portrait_dimensions();
        let fits = |paper: &&PrinterPaperCapability| {
            let (paper_width, paper_height) = paper.portrait_dimensions_um();
            paper_width.abs_diff(width.micrometres()) <= 100
                && paper_height.abs_diff(height.micrometres()) <= 100
        };
        printer
            .papers()
            .iter()
            .filter(fits)
            .find(|paper| Some(paper.platform_id()) == self.printer_choices.paper_id)
            .or_else(|| printer.papers().iter().find(fits))
    }

    /// The paper the page is laid on, once its fields say one.
    fn page_paper(&self) -> Option<PaperSize> {
        let authored_media = self
            .resolved_document
            .as_ref()
            .and_then(|document| document.authored_sheet_output_media().ok());
        self.paper.build(self.display_unit, authored_media).ok()
    }

    /// The paper the page is laid on, as a refusal names it ("ISO A3",
    /// "Tabloid"), when the chosen printer lists its papers and none is that
    /// size: a printer job is only ever made on a paper the printer has.
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    fn paper_the_printer_lacks(&self) -> Option<String> {
        let paper = self.page_paper()?;
        if self
            .printer_paper(self.printer_capabilities.as_ref()?)
            .is_some()
        {
            return None;
        }
        // "ISO A3 landscape · 420 × 297 mm" reads "ISO A3": a printer takes a
        // paper whichever way the sheet is turned.
        let short = |name: &str| {
            let name = name.split(" · ").next().unwrap_or_default();
            name.strip_suffix(" landscape")
                .or_else(|| name.strip_suffix(" portrait"))
                .unwrap_or(name)
                .to_owned()
        };
        Some(match &paper {
            PaperSize::Standard(standard) => short(render::standard_paper_label(*standard)),
            PaperSize::MatchAuthoredSheets(media) => media
                .first()
                .map(|sheet| short(sheet.name()))
                .unwrap_or_default(),
            PaperSize::Custom(_) => {
                let PaperDraft::Custom { width, height, .. } = &self.paper else {
                    return Some(String::new());
                };
                let unit = match self.display_unit {
                    LengthUnit::Inches => "in",
                    LengthUnit::Millimetres => "mm",
                };
                format!("{width} × {height} {unit}")
            }
        })
    }

    fn page_orientation(&self) -> ResolvedOrientation {
        match self.orientation {
            Orientation::Portrait => ResolvedOrientation::Portrait,
            Orientation::Landscape => ResolvedOrientation::Landscape,
            Orientation::AutomaticPerPage => {
                if self
                    .content_extent
                    .is_some_and(|extent| extent.width() > extent.height())
                {
                    ResolvedOrientation::Landscape
                } else {
                    ResolvedOrientation::Portrait
                }
            }
        }
    }

    /// Show another source, or another extent of this one, keeping what the
    /// reader chose: where it goes, the printer and its settings, the colors
    /// and, where the reader changed the page, the page. A page left as it
    /// was laid out is laid out for the new source, as when the dialog opens
    /// on it.
    pub(crate) fn change_source(
        &mut self,
        document: ResolvedHardcopyDocument,
        saved: Option<&HardcopySetup>,
        display_unit: LengthUnit,
    ) -> Result<(), HardcopyError> {
        let mut next = Self::default();
        next.open_resolved(self.workflow, document, saved, display_unit)?;
        let last = std::mem::replace(self, next);

        let page_changed = match last.page_as_laid.as_ref() {
            Some(laid) => !last
                .page_layout()
                .is_ok_and(|page| laid.is_same_page(&page)),
            None => false,
        };
        if page_changed {
            let has_sheets = self
                .resolved_document
                .as_ref()
                .is_some_and(|document| document.authored_sheet_output_media().is_ok());
            self.set_display_unit(last.display_unit)?;
            // Only a drawing sheet has a paper of its own to match.
            if last.paper != PaperDraft::MatchAuthoredSheets || has_sheets {
                self.paper = last.paper;
                self.orientation = last.orientation;
            }
            self.margin_top = last.margin_top;
            self.margin_right = last.margin_right;
            self.margin_bottom = last.margin_bottom;
            self.margin_left = last.margin_left;
            self.margins_choice = last.margins_choice;
            self.scale = last.scale;
            self.custom_scale_percent = last.custom_scale_percent;
            self.schematic_extent = last.schematic_extent;
            self.outside_sheet_content = last.outside_sheet_content;
            self.include_sheet_paper = last.include_sheet_paper;
            self.include_sheet_border = last.include_sheet_border;
            self.include_sheet_title_block = last.include_sheet_title_block;
            self.include_sheet_zones = last.include_sheet_zones;
            self.include_schematic_grid = last.include_schematic_grid;
            self.include_legends = last.include_legends;
            self.include_header = last.include_header;
            self.include_provenance = last.include_provenance;
            self.include_cursors_markers = last.include_cursors_markers;
            self.include_notes = last.include_notes;
        }

        self.format = last.format;
        self.raster_dpi_draft = last.raster_dpi_draft;
        self.color_mapping = last.color_mapping;
        self.background = last.background;
        self.embed_fonts = last.embed_fonts;
        self.searchable_text = last.searchable_text;
        self.soft_proof = last.soft_proof;
        self.preview_view = last.preview_view;
        self.preview_dpi = last.preview_dpi;

        self.printer_id = last.printer_id;
        self.printer_job = last.printer_job;
        self.printer_choices = last.printer_choices;
        self.printers = last.printers;
        self.last_driver_settings = last.last_driver_settings;
        self.printer_capabilities = last.printer_capabilities;
        self.follow_target();
        self.refresh_preview();
        Ok(())
    }
}

fn square_resolutions(printer: &PrinterCapabilitySnapshot) -> impl Iterator<Item = u16> + '_ {
    printer
        .resolutions()
        .iter()
        .filter(|resolution| resolution.horizontal_dpi() == resolution.vertical_dpi())
        .map(|resolution| resolution.horizontal_dpi())
}

/// The resolution to print at where none is chosen: 600 dpi, or the finest
/// up to 1,200, or the coarsest there is.
fn usual_resolution(offered: impl Iterator<Item = u16>) -> Option<u16> {
    let offered = offered.collect::<Vec<_>>();
    if offered.contains(&USUAL_PRINTER_DPI) {
        return Some(USUAL_PRINTER_DPI);
    }
    offered
        .iter()
        .copied()
        .filter(|dpi| *dpi <= 1_200)
        .max()
        .or_else(|| offered.iter().copied().min())
}

fn media_supported(source: &PrinterMediaSource, printer: &PrinterCapabilitySnapshot) -> bool {
    match source {
        PrinterMediaSource::AutomaticCompatibleTray => true,
        PrinterMediaSource::NamedTray(name) => printer
            .trays()
            .iter()
            .any(|tray| tray.display_name() == name),
        PrinterMediaSource::ManualFeed => printer
            .trays()
            .iter()
            .any(|tray| matches!(tray.platform_id(), 4 | 6)),
        PrinterMediaSource::Roll { width } => printer.papers().iter().any(|paper| {
            let (paper_width, _) = paper.portrait_dimensions_um();
            paper_width.abs_diff(width.micrometres()) <= 100
        }),
    }
}

#[cfg(all(
    test,
    any(target_os = "windows", target_os = "macos", target_os = "linux")
))]
mod tests;
