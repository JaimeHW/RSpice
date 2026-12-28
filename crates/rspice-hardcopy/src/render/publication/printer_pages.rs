//! The pages of a native printer job.
//!
//! A job keeps its checked plan and scene and draws a page when the spooler
//! asks for it, so it takes the memory of one page however many it has. A
//! page the printer cannot print whole has to be found before the first is
//! sent, so the job is made by looking for ink in the margins of every page,
//! and only those strips are drawn for it.

use rspice_hardcopy_contract::PrinterRasterGeometry;

use super::*;

/// Rows of a physical printer page, over its whole width, in straight-alpha
/// RGBA8 sRGB. The alpha is always 255: a printer plan has an opaque
/// background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterRows {
    top: u32,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl PrinterRows {
    /// The row of the page the first of these is.
    #[must_use]
    pub const fn top(&self) -> u32 {
        self.top
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// The pixels themselves, for a driver that takes them in another order.
    #[must_use]
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }
}

/// One page of a printer job, not drawn yet.
#[derive(Debug, Clone, Copy)]
pub struct PrinterPage<'a> {
    job: &'a PrinterPages,
    page: &'a PreviewPage,
}

impl<'a> PrinterPage<'a> {
    #[must_use]
    pub const fn number(self) -> u32 {
        self.page.number()
    }

    /// The page's width and height in the printer's pixels.
    #[must_use]
    pub fn size(self) -> (u32, u32) {
        self.job.geometry.physical_size_px()
    }

    /// Draw the page from its top down. All but the largest pages come as one
    /// piece.
    pub fn rows(
        self,
    ) -> Result<
        impl Iterator<Item = Result<PrinterRows, HardcopyRenderError>> + 'a,
        HardcopyRenderError,
    > {
        let job = self.job;
        let tree = page_tree(&job.plan, &job.scene, self.page, job.dpi)?;
        let (width, height) = self.size();
        Ok((0..height)
            .step_by(job.rows_at_once as usize)
            .map(move |top| {
                let rows = job.rows_at_once.min(height - top);
                Ok(PrinterRows {
                    top,
                    width,
                    height: rows,
                    rgba: draw_window(&tree, (width, height), (0, top, width, rows))?,
                })
            }))
    }
}

/// A checked printer job, whose pages are drawn as they are asked for.
#[derive(Debug, Clone)]
pub struct PrinterPages {
    plan: HardcopyPlan,
    scene: HardcopyScene,
    dpi: u16,
    geometry: PrinterRasterGeometry,
    rows_at_once: u32,
    faces_used: Vec<HardcopyFace>,
}

impl PrinterPages {
    /// Check the job `plan` makes of `scene`, and that every page's ink lies
    /// where the printer prints. `cancelled` is asked between pages.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::render) fn prepare(
        plan: &HardcopyPlan,
        scene: HardcopyScene,
        device_dpi: u16,
        limits: JobLimits,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, HardcopyRenderError> {
        let RenderTarget::SystemPrinter { job, .. } = plan.setup().render().target() else {
            return Err(HardcopyRenderError::PrinterRasterRequiresNativePlan);
        };
        if plan.setup().render().format() != OutputFormat::NativePrinter {
            return Err(HardcopyRenderError::PrinterRasterRequiresNativePlan);
        }
        if !(72..=9_600).contains(&device_dpi) {
            return Err(HardcopyRenderError::InvalidPrinterDpi(device_dpi));
        }
        if device_dpi != job.resolution_dpi() {
            return Err(HardcopyRenderError::PrinterRasterDpiMismatch);
        }
        let paper = background_color(plan).ok_or(HardcopyRenderError::TransparentPrinterPage)?;
        scene.validate()?;
        validate_plan_font_coverage(plan)?;
        if scene.extent != plan.content_extent() {
            return Err(HardcopyRenderError::ExtentMismatch);
        }
        validate_aggregate_pagination(plan, &scene)?;
        validate_decoration_capacity(plan, &scene)?;
        let pages = plan.pagination().pages();
        validate_render_budget(
            plan,
            &scene,
            &pages.iter().collect::<Vec<_>>(),
            Held::OnePage,
            None,
            limits,
        )?;
        let first_page = pages
            .first()
            .ok_or(HardcopyRenderError::AggregatePaginationMismatch)?;
        if pages
            .iter()
            .any(|page| page.geometry() != first_page.geometry())
        {
            return Err(HardcopyRenderError::PrinterMixedPageGeometryUnsupported);
        }
        let geometry = job.raster_geometry();
        let mut faces = std::collections::BTreeSet::new();
        for page in pages {
            if cancelled() {
                return Err(HardcopyRenderError::Cancelled);
            }
            let ink = margin_ink(plan, &scene, page, device_dpi, geometry, paper)?;
            if let Some(shortfall) = printer_margin_shortfall(
                ink,
                geometry.physical_size_px(),
                geometry.printable_rect_px(),
                device_dpi,
            ) {
                return Err(HardcopyRenderError::InkInPrinterMargin(shortfall));
            }
            add_page_faces(&mut faces, plan, &scene, page)?;
        }
        Ok(Self {
            plan: plan.clone(),
            scene,
            dpi: device_dpi,
            geometry,
            rows_at_once: limits.printer_rows_at_once(geometry.physical_size_px().0),
            faces_used: super::glyph_runs::receipt_faces(&faces)?,
        })
    }

    /// The plan the pages belong to.
    #[must_use]
    pub const fn plan(&self) -> &HardcopyPlan {
        &self.plan
    }

    #[must_use]
    pub const fn dpi(&self) -> u16 {
        self.dpi
    }

    /// The device pixels of a page, and where in them the printer prints:
    /// every page's ink was found to lie there.
    #[must_use]
    pub const fn geometry(&self) -> PrinterRasterGeometry {
        self.geometry
    }

    #[must_use]
    pub fn page_count(&self) -> usize {
        self.plan.pagination().pages().len()
    }

    /// Every face the pages' text is lettered in, as the receipt records it.
    #[must_use]
    pub fn faces_used(&self) -> &[HardcopyFace] {
        &self.faces_used
    }

    /// The pages in the order they print.
    pub fn pages(&self) -> impl Iterator<Item = PrinterPage<'_>> {
        self.plan
            .pagination()
            .pages()
            .iter()
            .map(|page| PrinterPage { job: self, page })
    }
}

/// The ink of `page` in the strips along its edges the printer cannot print,
/// or `None` where they are bare. Only the strips are rendered, at the
/// printer's resolution.
#[cfg(not(target_arch = "wasm32"))]
fn margin_ink(
    plan: &HardcopyPlan,
    scene: &HardcopyScene,
    page: &PreviewPage,
    dpi: u16,
    geometry: PrinterRasterGeometry,
    paper: Rgb8,
) -> Result<Option<InkBounds>, HardcopyRenderError> {
    let size = geometry.physical_size_px();
    let (width, height) = size;
    let (x, y, printable_width, printable_height) = geometry.printable_rect_px();
    let (right, bottom) = (x + printable_width, y + printable_height);
    let strips = [
        (0, 0, width, y),
        (0, bottom, width, height - bottom),
        (0, y, x, printable_height),
        (right, y, width - right, printable_height),
    ];
    let mut found: Option<InkBounds> = None;
    let mut tree = None;
    for strip in strips {
        let (left, top, strip_width, strip_height) = strip;
        if strip_width == 0 || strip_height == 0 {
            continue;
        }
        let tree = match &tree {
            Some(tree) => tree,
            None => tree.insert(page_tree(plan, scene, page, dpi)?),
        };
        let rgba = draw_window(tree, size, strip)?;
        if let Some(ink) = opaque_page_ink(&rgba, strip_width, paper)? {
            let ink = InkBounds {
                left: ink.left + left,
                top: ink.top + top,
                right: ink.right + left,
                bottom: ink.bottom + top,
            };
            found = Some(found.map_or(ink, |found| found.union(ink)));
        }
    }
    Ok(found)
}
