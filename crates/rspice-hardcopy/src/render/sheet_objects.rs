//! A schematic sheet as the objects on it, each with what the print draws
//! for it.
//!
//! A printed page is one list of lines and letters. A reader who points at a
//! part or a wire needs to know which lines are its own, so this runs the
//! same compiler and keeps apart what each object drew.

use super::*;

/// What a drawn object of a sheet is, by the identity the schematic gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetObject {
    /// The symbol of a part.
    Part(u64),
    /// The name and the values lettered beside a part.
    PartLabels(u64),
    Wire(u64),
    Bus(u64),
    BusTap(u64),
    Junction(u64),
    NetLabel(u64),
    /// The mark of a pin that nothing meets, or that is marked unconnected.
    PinMark(SchematicPoint),
    Note(u64),
    /// A line, a frame or another shape of the documentation.
    Shape(u64),
}

/// One object and what it draws, in micrometres from [`SheetObjects::origin`].
#[derive(Debug, Clone, PartialEq)]
pub struct SheetObjectDrawing {
    pub object: SheetObject,
    pub primitives: Vec<ScenePrimitive>,
}

/// Every object of a sheet, in the order the print draws them.
#[derive(Debug, Clone, PartialEq)]
pub struct SheetObjects {
    pub origin: SemanticPoint,
    pub objects: Vec<SheetObjectDrawing>,
}

/// The ink a part's name is lettered in.
pub const PART_NAME_INK: SemanticColor = SemanticColor::Exact(schematic_text::NAME_INK);
/// The ink a part's values are lettered in.
pub const PART_VALUE_INK: SemanticColor = SemanticColor::Exact(schematic_text::VALUE_INK);

/// Lettering can reach past the bounds of the parts it belongs to.
const MARGIN_UM: i64 = 1_000_000;

/// Draws every object of `source`, a schematic sheet, without its paper.
pub fn sheet_objects(
    source: &ResolvedHardcopyDocument,
) -> Result<SheetObjects, HardcopyRenderError> {
    let HardcopySemanticDocument::Schematic(schematic) = source.semantic_document() else {
        return Err(conversion_error("the source is not a schematic sheet"));
    };
    let drawn = crate::sources::schematic_bounds(schematic).map_err(converted)?;
    let bounds = SemanticBounds::try_new(
        SemanticPoint::new(
            drawn.minimum.x_um - MARGIN_UM,
            drawn.minimum.y_um - MARGIN_UM,
        ),
        SemanticPoint::new(
            drawn.maximum.x_um + MARGIN_UM,
            drawn.maximum.y_um + MARGIN_UM,
        ),
    )
    .map_err(converted)?;
    let mapping = source.default_print_mapping();
    let mut compiler = SemanticSceneCompiler::new(
        bounds,
        bounds.content_extent().map_err(converted)?,
        mapping,
        SchematicHardcopySetup::default(),
    );
    compiler.starts = Some(Vec::new());
    let mut unframed = (**schematic).clone();
    unframed.drawing_sheet = None;
    compiler.schematic(&unframed)?;
    let mut ends = compiler.starts.take().unwrap_or_default();
    let mut primitives = compiler.primitives;
    let mut objects = Vec::with_capacity(ends.len());
    while let Some((object, start)) = ends.pop() {
        let primitives = primitives.split_off(start);
        if !primitives.is_empty() {
            objects.push(SheetObjectDrawing { object, primitives });
        }
    }
    objects.reverse();
    Ok(SheetObjects {
        origin: bounds.minimum,
        objects,
    })
}

fn converted(error: impl std::fmt::Display) -> HardcopyRenderError {
    HardcopyRenderError::SourceConversion(error.to_string())
}
