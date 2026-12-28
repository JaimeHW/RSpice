//! What one print or export may take while it is rendered.
//!
//! A browser tab has fixed limits: it cannot say what its machine has. A
//! desktop's job is bounded by the memory installed, weighed at what a page
//! and a mark on it cost, so a job is refused only when it would not fit.

use super::*;

/// The bytes a pixel costs while part of a page is drawn for a printer: the
/// part itself and the layer its content is clipped in, at four bytes each,
/// the layer's mask, and the lines being filled.
///
/// Measured with a counting allocator on Letter pages at 600 dpi: 8.4 on a
/// page with little on it, 10.6 on the fullest of twenty. Rounded up.
#[cfg(not(target_arch = "wasm32"))]
const PRINTER_BYTES_PER_PIXEL: u64 = 11;

/// The most pixels a printer is sent at once: a device bitmap counts its
/// bytes, four a pixel, in a signed 32-bit number.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DEVICE_BITMAP_PIXELS: u64 = i32::MAX as u64 / 4;

/// What one print or export may take while it is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobLimits {
    /// The fixed counts of a browser tab, and of a machine that does not say
    /// what memory it has.
    Fixed,
    /// The bytes a job may hold at once.
    Memory(u64),
}

impl JobLimits {
    /// Half the memory of a machine with `installed_bytes`: the rest is for
    /// the open project, the system and the other programs.
    #[must_use]
    pub fn for_machine(installed_bytes: Option<u64>) -> Self {
        installed_bytes.map_or(Self::Fixed, |installed| Self::Memory(installed / 2))
    }

    /// The rows of a printer page `width` pixels wide that are drawn and sent
    /// at once. That is every page whole but the largest, so a page prints at
    /// the resolution it was given whatever its size: a part takes at most a
    /// quarter of what the job may hold.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::render) fn printer_rows_at_once(self, width: u32) -> u32 {
        let bytes = match self {
            Self::Fixed => MAX_RASTER_WORKING_BYTES,
            Self::Memory(available) => available / 4,
        };
        let pixels = (bytes / PRINTER_BYTES_PER_PIXEL).min(MAX_DEVICE_BITMAP_PIXELS);
        u32::try_from(pixels / u64::from(width.max(1)))
            .unwrap_or(u32::MAX)
            .max(1)
    }

    /// Check raster pages drawn one at a time: the largest has
    /// `largest_page` pixels, and `kept` pixels are kept, compressed, until
    /// the job ends.
    pub(in crate::render) fn admit_raster(
        self,
        largest_page: u64,
        kept: u64,
        bytes_per_pixel: u64,
    ) -> Result<(), HardcopyRenderError> {
        let needed = largest_page.saturating_mul(bytes_per_pixel);
        match self {
            Self::Fixed => {
                within(
                    "raster pixels per page",
                    largest_page,
                    MAX_RASTER_PIXELS_PER_PAGE,
                )?;
                within("aggregate raster pixels", kept, MAX_RASTER_PIXELS_TOTAL)?;
                within("raster working-set bytes", needed, MAX_RASTER_WORKING_BYTES)
            }
            Self::Memory(available) => admit(needed, available),
        }
    }

    /// Check the files a job wrote, the largest of `largest` bytes and all of
    /// `total`. What a desktop's job may write was weighed before it began.
    pub(in crate::render) fn admit_files(
        self,
        largest: u64,
        total: u64,
    ) -> Result<(), HardcopyRenderError> {
        match self {
            Self::Fixed => {
                within("artifact part bytes", largest, MAX_ARTIFACT_BYTES as u64)?;
                within("aggregate publication bytes", total, MAX_PUBLICATION_BYTES)
            }
            Self::Memory(_) => Ok(()),
        }
    }
}

pub(in crate::render) fn within(
    scope: &'static str,
    count: u64,
    maximum: u64,
) -> Result<(), HardcopyRenderError> {
    if count > maximum {
        Err(HardcopyRenderError::ResourceLimit { scope, maximum })
    } else {
        Ok(())
    }
}

pub(in crate::render) fn admit(needed: u64, available: u64) -> Result<(), HardcopyRenderError> {
    if needed > available {
        Err(HardcopyRenderError::JobTooLarge { needed, available })
    } else {
        Ok(())
    }
}

/// How much of a job is held at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::render) enum Held {
    /// One page, dropped before the next is drawn.
    OnePage,
    /// Every page, until the file is whole.
    EveryPage,
}

/// What the part of the scene on one page costs to draw.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::render) struct PageCost {
    marks: u64,
    vertices: u64,
    hatch_lines: u64,
    text_bytes: u64,
    image_bytes: u64,
    image_pixels: u64,
    legend_entries: u64,
}

impl PageCost {
    pub(in crate::render) fn of(
        scene: &HardcopyScene,
        page: &PreviewPage,
    ) -> Result<Self, HardcopyRenderError> {
        let legend = page_legend(scene, page)?;
        let mut cost = Self {
            legend_entries: legend.len() as u64,
            ..Self::default()
        };
        for primitive in page_primitives(scene, page)? {
            cost.marks += 1;
            cost.add(primitive)?;
        }
        for entry in legend {
            cost.text_bytes += entry.label.len() as u64;
        }
        Ok(cost)
    }

    fn add(&mut self, primitive: &ScenePrimitive) -> Result<(), HardcopyRenderError> {
        if let ScenePrimitive::ClippedGroup { primitives, .. } = primitive {
            return primitives
                .iter()
                .try_for_each(|primitive| self.add(primitive));
        }
        self.vertices += primitive_vertex_count(primitive) as u64;
        self.hatch_lines = self
            .hatch_lines
            .saturating_add(primitive_hatch_line_count(primitive));
        match primitive {
            ScenePrimitive::Text { text, .. } => self.text_bytes += text.len() as u64,
            ScenePrimitive::RasterImage { png, .. } => {
                let (width, height) = png_dimensions(png)?;
                self.image_bytes += png.len() as u64;
                self.image_pixels += u64::from(width) * u64::from(height);
            }
            _ => {}
        }
        Ok(())
    }

    fn work_units(self) -> u64 {
        self.marks
            .saturating_add(self.vertices)
            .saturating_add(self.hatch_lines.saturating_mul(2))
            .saturating_add(self.text_bytes.div_ceil(16))
            .saturating_add(self.image_pixels.div_ceil(64))
    }

    /// The bytes the page takes as SVG or PDF, its typefaces apart.
    fn vector_bytes(self) -> u64 {
        32_768_u64
            .saturating_add(self.marks.saturating_mul(192))
            .saturating_add(self.vertices.saturating_mul(40))
            .saturating_add(self.text_bytes.saturating_mul(6))
            .saturating_add(self.image_bytes.saturating_mul(2))
            .saturating_add(self.legend_entries.saturating_mul(320))
    }

    /// The bytes its embedded figures take decoded.
    fn decoded_bytes(self) -> u64 {
        self.image_pixels.saturating_mul(4)
    }

    /// The bytes a PDF spends on hatching, which it draws line by line and
    /// SVG as a pattern.
    fn pdf_hatch_bytes(self) -> u64 {
        self.hatch_lines.saturating_mul(48)
    }
}

/// Weigh drawing `pages` of `scene`, each at the cost of its own part of it,
/// against `limits`. `faces` are the typefaces the file carries.
pub(in crate::render) fn validate_render_budget(
    plan: &HardcopyPlan,
    scene: &HardcopyScene,
    pages: &[&PreviewPage],
    held: Held,
    faces: Option<&std::collections::BTreeSet<PrintFace>>,
    limits: JobLimits,
) -> Result<(), HardcopyRenderError> {
    let format = plan.setup().render().format();
    let pdf =
        held == Held::EveryPage && matches!(format, OutputFormat::PdfVector | OutputFormat::PdfA);
    let (mut work, mut all_pages, mut largest_page, mut decoded) = (0_u64, 0_u64, 0_u64, 0_u64);
    for page in pages {
        let cost = PageCost::of(scene, page)?;
        let bytes =
            cost.vector_bytes()
                .saturating_add(if pdf { cost.pdf_hatch_bytes() } else { 0 });
        work = work.saturating_add(cost.work_units());
        all_pages = all_pages.saturating_add(bytes);
        largest_page = largest_page.max(bytes);
        decoded = decoded.max(cost.decoded_bytes());
    }
    // Each SVG file carries its own faces; the other formats carry them once.
    let copies = if format == OutputFormat::SvgVector {
        pages.len() as u64
    } else {
        1
    };
    let fonts = faces
        .map_or(0, embedded_font_allowance)
        .saturating_mul(copies);
    match limits {
        JobLimits::Fixed => {
            within("render work units", work, MAX_RENDER_WORK_UNITS)?;
            within(
                "embedded figure decoded bytes",
                decoded,
                MAX_RASTER_WORKING_BYTES / 2,
            )?;
            within(
                "estimated vector bytes",
                all_pages.saturating_add(fonts),
                MAX_ESTIMATED_VECTOR_BYTES,
            )
        }
        JobLimits::Memory(available) => {
            let drawn = match held {
                Held::OnePage => largest_page,
                Held::EveryPage => all_pages,
            };
            admit(
                drawn.saturating_add(decoded).saturating_add(fonts),
                available,
            )
        }
    }
}

/// `bytes` as a reader says them.
pub(in crate::render) fn memory_words(bytes: &u64) -> String {
    const GIGABYTE: f64 = (1_u64 << 30) as f64;
    let gigabytes = *bytes as f64 / GIGABYTE;
    if gigabytes >= 1.0 {
        format!("{gigabytes:.1} GB")
    } else {
        format!("{} MB", bytes.div_ceil(1 << 20))
    }
}
