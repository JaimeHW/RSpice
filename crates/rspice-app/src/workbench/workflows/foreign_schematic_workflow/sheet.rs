//! Where an imported drawing lies on its sheet.
//!
//! The source program's coordinates run anywhere, so the drawing is moved,
//! whole and by whole grid steps, into the middle of the sheet's drawing
//! area clear of the title block. The project's sheet holds it when it fits
//! there; otherwise the drawing gets its own sheet, the smallest standard size
//! of the project sheet's series that holds it.

use rspice_design::schematic::document::SchematicDocument;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_design_model::design_management::{
    AuthoredDrawingSheetSize, DrawingSheetStandard, DrawingSheetStandardSeries,
    DrawingSheetTitleBlockTemplate, SchematicSheetFormat,
};
use rspice_design_model::{Point, SchematicPageOrientation};
use rspice_schematic_editor::view::drawing_sheet::{DrawingSheetGeometry, WorldRect};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use rspice_app_state::workbench::app_state::model::Model;

/// A sheet the drawing was given in place of the project's, with every
/// object the sheet holds.
pub(super) struct OwnSheet {
    pub format: SchematicSheetFormat,
    pub objects: Vec<u64>,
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
