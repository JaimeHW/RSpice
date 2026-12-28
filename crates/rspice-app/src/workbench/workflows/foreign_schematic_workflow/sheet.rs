//! Where an imported drawing lies on its sheet.
//!
//! The source program's coordinates run anywhere, so the drawing is moved,
//! whole and by whole grid steps, into the middle of the sheet's drawing
//! area clear of the title block. The project's sheet holds it when it fits
//! there; otherwise the drawing gets its own sheet, the smallest standard size
//! of the project sheet's series that holds it. A drawing that states its
//! own paper (KiCad's) is drawn on that paper where the source program put
//! it, in RSpice's ISO title block carrying the drawing's title.

use rspice_design::foreign_schematic::{ForeignPaper, ForeignTitleBlock};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_design_model::design_management::{
    AuthoredDrawingSheetSize, DrawingSheetStandard, DrawingSheetStandardSeries,
    DrawingSheetTitleBlockTemplate, SchematicSheetFormat,
};
use rspice_design_model::{Point, SchematicPageOrientation};
use rspice_schematic_editor::view::drawing_sheet::{
    DRAWING_SHEET_ORIGIN, DrawingSheetGeometry, WorldRect,
};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use rspice_app_state::workbench::app_state::model::Model;

/// A sheet the drawing was given in place of the project's, with every
/// object the sheet holds.
pub(super) struct OwnSheet {
    pub format: SchematicSheetFormat,
    pub objects: Vec<u64>,
    /// The title the source drawing gives the sheet when it states its own
    /// paper, empty when it gives none; `None` when RSpice chose the sheet.
    pub stated_title: Option<String>,
}

/// The paper and title block a source drawing states for itself: KiCad's
/// do, LTspice's and QSPICE's do not.
#[derive(Debug, Clone, Default)]
pub(super) struct StatedSheet {
    pub paper: Option<ForeignPaper>,
    pub title_block: Option<ForeignTitleBlock>,
}

/// Puts `document` on the paper its drawing states, where the source
/// program put it on that paper, or, when it states none RSpice has, as
/// [`place_on_sheet`] does.
pub(super) fn sheet_for(
    model: &Model,
    document: &mut SchematicDocument,
    stated: &StatedSheet,
) -> Option<OwnSheet> {
    let Some(format) = stated.paper.as_ref().and_then(stated_format) else {
        return place_on_sheet(model, document);
    };
    // The source program measures from the paper's top left corner, which
    // stands on a whole grid step of the world.
    document.translate(Point::new(
        DRAWING_SHEET_ORIGIN.0 as i32,
        DRAWING_SHEET_ORIGIN.1 as i32,
    ));
    Some(OwnSheet {
        format,
        objects: object_ids(document),
        stated_title: Some(
            stated
                .title_block
                .as_ref()
                .map(|block| block.title.clone())
                .unwrap_or_default(),
        ),
    })
}

/// The sheet of KiCad's paper `paper`, in RSpice's ISO 7200 block; `None`
/// for a paper RSpice has no size for.
fn stated_format(paper: &ForeignPaper) -> Option<SchematicSheetFormat> {
    let orientation = if paper.portrait {
        SchematicPageOrientation::Portrait
    } else {
        SchematicPageOrientation::Landscape
    };
    let standard = match paper.name.as_str() {
        "A5" => Some(DrawingSheetStandard::IsoA5),
        "A4" => Some(DrawingSheetStandard::IsoA4),
        "A3" => Some(DrawingSheetStandard::IsoA3),
        "A2" => Some(DrawingSheetStandard::IsoA2),
        "A1" => Some(DrawingSheetStandard::IsoA1),
        "A0" => Some(DrawingSheetStandard::IsoA0),
        "A" | "USLetter" => Some(DrawingSheetStandard::AnsiA),
        "B" | "USLedger" => Some(DrawingSheetStandard::AnsiB),
        "C" => Some(DrawingSheetStandard::AnsiC),
        "D" => Some(DrawingSheetStandard::AnsiD),
        "E" => Some(DrawingSheetStandard::AnsiE),
        _ => None,
    };
    let mut format = match standard {
        Some(standard) => SchematicSheetFormat::from_standard(standard, orientation),
        None => {
            // KiCad states a sheet of its own size in 100 nm units.
            let (width, height) = match paper.name.as_str() {
                "USLegal" => (215_900, 355_600),
                "User" => {
                    let size = paper.size?;
                    (
                        u64::try_from(size.x / 10).ok()?,
                        u64::try_from(size.y / 10).ok()?,
                    )
                }
                _ => return None,
            };
            let orientation = if width > height {
                SchematicPageOrientation::Landscape
            } else {
                orientation
            };
            SchematicSheetFormat::try_custom(width, height, orientation).ok()?
        }
    };
    format.title_block.template = DrawingSheetTitleBlockTemplate::Standard;
    format.validate().ok()?;
    Some(format)
}

/// Moves `document` onto the project's sheet, or onto the smallest larger
/// standard sheet that holds it, and returns that sheet when it is not the
/// project's. A drawing too large for every standard sheet goes on the
/// largest in the project's orientation, its top left corner in the drawing
/// area's.
pub(super) fn place_on_sheet(model: &Model, document: &mut SchematicDocument) -> Option<OwnSheet> {
    let resolver = SymbolResolver::new(
        model.library_manager.catalog(),
        &model.workspace.content.schematic_buffers,
    );
    let drawing = WorldRect::from_bounds(
        SchematicSymbolContext::new(document, None, &resolver, 0).content_bounds(document)?,
    );
    let project = &model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .default_format;
    let candidates = std::iter::once(project.clone()).chain(larger_sheets(project));
    let mut largest = None;
    for (index, format) in candidates.enumerate() {
        let geometry = DrawingSheetGeometry::from_format(&format);
        if geometry.holding_area(drawing).is_some() {
            document.translate(geometry.placement_step(drawing, document.grid_size));
            return (index > 0).then(|| OwnSheet {
                format,
                objects: object_ids(document),
                stated_title: None,
            });
        }
        if format.orientation == project.orientation {
            largest = Some((format, geometry));
        }
    }
    let (format, geometry) = largest?;
    document.translate(geometry.placement_step(drawing, document.grid_size));
    (format != *project).then(|| OwnSheet {
        format,
        objects: object_ids(document),
        stated_title: None,
    })
}

/// The middle of what `document` draws, where a reader is taken to see it.
pub(super) fn drawing_centre(model: &Model, document: &SchematicDocument) -> Point {
    let resolver = SymbolResolver::new(
        model.library_manager.catalog(),
        &model.workspace.content.schematic_buffers,
    );
    SchematicSymbolContext::new(document, None, &resolver, 0)
        .content_bounds(document)
        .map_or(Point::new(0, 0), |(min_x, min_y, max_x, max_y)| {
            Point::new(min_x.midpoint(max_x), min_y.midpoint(max_y))
        })
}

/// A place for text of its own below what `document` draws, at its left.
pub(super) fn below_drawing(model: &Model, document: &SchematicDocument) -> Point {
    let resolver = SymbolResolver::new(
        model.library_manager.catalog(),
        &model.workspace.content.schematic_buffers,
    );
    SchematicSymbolContext::new(document, None, &resolver, 0)
        .content_bounds(document)
        .map_or(Point::new(0, 0), |(min_x, _, _, max_y)| {
            Point::new(min_x, max_y + 2 * note_line())
        })
}

/// From one line of a note lettered at full size to the next.
pub(super) fn note_line() -> i32 {
    rspice_design::schematic::design_note::lettered_note_line_advance(100).round() as i32
}

/// The standard sheets of `project`'s series larger than it, smallest
/// first, each in the project's orientation and then the other.
fn larger_sheets(project: &SchematicSheetFormat) -> impl Iterator<Item = SchematicSheetFormat> {
    let series = match &project.authored_size {
        AuthoredDrawingSheetSize::Standard { standard } => standard.series(),
        AuthoredDrawingSheetSize::Custom { snapshot } => snapshot
            .started_from
            .unwrap_or(DrawingSheetStandardSeries::Iso),
    };
    let area = |(width, height): (u64, u64)| u128::from(width) * u128::from(height);
    let project_area = area(project.portrait_dimensions_um());
    let mut standards = DrawingSheetStandard::ALL
        .into_iter()
        .filter(|standard| standard.series() == series)
        .filter(|standard| area(standard.portrait_dimensions_um()) > project_area)
        .collect::<Vec<_>>();
    standards.sort_by_key(|standard| area(standard.portrait_dimensions_um()));
    let orientations = match project.orientation {
        SchematicPageOrientation::Landscape => [
            SchematicPageOrientation::Landscape,
            SchematicPageOrientation::Portrait,
        ],
        SchematicPageOrientation::Portrait => [
            SchematicPageOrientation::Portrait,
            SchematicPageOrientation::Landscape,
        ],
    };
    let project = project.clone();
    standards.into_iter().flat_map(move |standard| {
        let project = project.clone();
        orientations.into_iter().map(move |orientation| {
            let mut format = SchematicSheetFormat::from_standard(standard, orientation);
            format.display_unit = project.display_unit;
            // A larger sheet keeps the compact block the project's sheet
            // carries, rather than taking the standard's formal form.
            if project.title_block.template == DrawingSheetTitleBlockTemplate::Compact {
                format.title_block.template = DrawingSheetTitleBlockTemplate::Compact;
            }
            format
        })
    })
}

/// Every object a sheet of `document` holds.
fn object_ids(document: &SchematicDocument) -> Vec<u64> {
    let mut ids = std::collections::BTreeSet::new();
    ids.extend(document.components.iter().map(|object| object.id));
    ids.extend(document.wires.iter().map(|object| object.id));
    ids.extend(document.buses.iter().map(|object| object.id));
    ids.extend(document.bus_taps.iter().map(|object| object.id));
    ids.extend(document.junctions.iter().map(|object| object.id));
    ids.extend(document.net_labels.iter().map(|object| object.id));
    ids.extend(document.design_notes.iter().map(|object| object.id));
    ids.extend(document.documentation_shapes.iter().map(|object| object.id));
    ids.extend(document.probes.iter().map(|object| object.id));
    ids.into_iter().collect()
}
