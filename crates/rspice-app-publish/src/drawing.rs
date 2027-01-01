//! One sheet as the page draws it.
//!
//! The lines and letters are the ones the printer draws. The page picks the
//! colours, so each one says what it is instead.

use std::collections::{BTreeMap, HashMap};

use rspice_design::connectivity::summary::DesignNet;
use rspice_design::library::LibraryCatalog;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::design_note::DesignNoteKind;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::off_sheet_references::PartnerReference;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::value_label::component_value_label;
use rspice_design::schematic::wire::WireSegment;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::design_management::SheetId;
use rspice_hardcopy::render::{
    PART_NAME_INK, PART_VALUE_INK, SceneFill, SceneFont, ScenePoint, ScenePrimitive,
    SceneTextRotation, SemanticColor, SheetObject, SheetObjects, StrokePattern, StrokeStyle,
    TextAnchor, sheet_objects,
};
use rspice_hardcopy::sources::{
    HardcopySemanticDocument, SCHEMATIC_UNIT_UM, SchematicHardcopySource, resolve_schematic_source,
};
use rspice_hardcopy_contract::HardcopyScope;
use rspice_hardcopy_contract::sources::HardcopySourceIdentity;
use rspice_project::ProjectWorkspace;
use rspice_publication::format::{Align, Drawing, Ink, Item, Shape, Step};
use uuid::Uuid;

use crate::BuildError;
use crate::circuit::{Circuit, drawing_of};

/// Thousandths of a grid step, the unit of a page's drawing.
const PER_GRID_STEP: i64 = 1000;

/// What each off-sheet connector of a sheet letters by its flag.
pub(crate) type ConnectorReferences = HashMap<u64, PartnerReference>;

/// A sheet and what is needed to place more on it.
pub(crate) struct SheetDrawing {
    pub drawing: Drawing,
    pub scale: Scale,
    pub references: ConnectorReferences,
}

/// What a project draws its sheets from.
pub(crate) struct Sources<'a> {
    pub content: &'a ProjectWorkspace,
    pub catalog: &'a LibraryCatalog,
    pub labels: SchematicParameterLabelVisibility,
}

/// Which sheet of a project is drawn.
pub(crate) struct SheetOf<'a> {
    pub reference: &'a CellViewRef,
    pub page: Option<SheetId>,
    pub name: &'a str,
    /// The nets that its wires belong to.
    pub nets: &'a [DesignNet],
    /// The sheet that each of its blocks opens, by the block's id.
    pub opens: HashMap<u64, usize>,
}

/// Draws the sheet `index` of `circuit`. `None` for a sheet with nothing on
/// it.
pub(crate) fn draw(
    model: &rspice_app_state::workbench::app_state::model::Model,
    labels: SchematicParameterLabelVisibility,
    circuit: &Circuit,
    index: usize,
) -> Result<Option<SheetDrawing>, BuildError> {
    let sheet = &circuit.sheets[index];
    let master = &circuit.masters[sheet.master];
    let Some(authored) = drawing_of(model, &master.reference) else {
        return Ok(None);
    };
    let sources = Sources {
        content: &model.workspace.content,
        catalog: model.library_manager.catalog(),
        labels,
    };
    let of = SheetOf {
        reference: &master.reference,
        page: sheet.page,
        name: &sheet.name,
        nets: &master.nets,
        opens: (master.opens.iter())
            .filter_map(|(id, key)| Some((*id, circuit.first_page(key)?)))
            .collect(),
    };
    draw_sheet(&sources, &authored, of)
}

/// Draws one sheet of the schematic `authored`. `None` when nothing is on it.
pub(crate) fn draw_sheet(
    sources: &Sources<'_>,
    authored: &Schematic,
    sheet: SheetOf<'_>,
) -> Result<Option<SheetDrawing>, BuildError> {
    let failed = |reason: String| BuildError::Sheet {
        name: sheet.name.to_owned(),
        reason,
    };
    let content = sources.content;
    let stimuli = &content.stimulus_library;
    let schematic = stimuli.lettered(authored);
    let document = schematic.document();
    if is_empty(document) {
        return Ok(None);
    }
    let resolver = SymbolResolver::<Schematic>::new(sources.catalog, &content.schematic_buffers);
    let key = sheet.reference.key();
    let settings = content.design_management.drawing_sheet_settings();
    let identity = HardcopySourceIdentity::try_new(
        format!("page:{key}"),
        rspice_hardcopy_contract::HardcopyDocumentId::try_from_uuid(Uuid::new_v5(
            &content.project.id().as_uuid(),
            key.as_bytes(),
        ))
        .map_err(|error| failed(error.to_string()))?,
        content.project.revision(),
        sheet.name.to_owned(),
    )
    .map_err(|error| failed(error.to_string()))?;
    let source = resolve_schematic_source(SchematicHardcopySource {
        identity,
        schematic: &schematic,
        selection: None,
        expected_topology_version: schematic.topology_version(),
        symbol_resolver: Some(&resolver),
        sheet_catalog: sheet
            .page
            .and_then(|_| content.design_management.sheet_catalog(&key)),
        sheet_id: sheet.page,
        pages_before: 0,
        project_default_drawing_sheet: Some(&settings.default_format),
        project_title_block_field_values: Some(&settings.title_block_field_values),
        project_owner_logo: None,
        scope: HardcopyScope::CurrentSheet,
        parameter_labels: sources.labels,
        stimulus_marks: stimuli.marks(document),
        // The page letters the values of the run its reader chooses.
        solved_values: None,
    })
    .map_err(|error| failed(error.to_string()))?;
    let references = match source.semantic_document() {
        HardcopySemanticDocument::Schematic(drawn) => drawn
            .off_sheet_references
            .iter()
            .map(|(connector, reference)| (*connector, reference.clone()))
            .collect(),
        _ => ConnectorReferences::new(),
    };
    let drawn = sheet_objects(&source).map_err(|error| failed(error.to_string()))?;
    let scale = Scale {
        x: drawn.origin.x_um,
        y: drawn.origin.y_um,
        step: i64::from(document.grid_size.max(1)) * SCHEMATIC_UNIT_UM,
    };
    let items = Items {
        scale,
        document,
        nets: NetsOfSheet::new(document, sheet.nets),
        opens: sheet.opens,
    }
    .of(drawn);
    let Some(bounds) = bounds_of(&items) else {
        return Ok(None);
    };
    Ok(Some(SheetDrawing {
        drawing: Drawing { bounds, items },
        scale,
        references,
    }))
}

pub(crate) fn is_empty(document: &SchematicDocument) -> bool {
    document.components.is_empty()
        && document.wires.is_empty()
        && document.buses.is_empty()
        && document.net_labels.is_empty()
        && document.design_notes.is_empty()
        && document.documentation_shapes.is_empty()
}

/// From the printer's micrometres to the page's thousandths of a grid step.
#[derive(Clone, Copy)]
pub(crate) struct Scale {
    x: i64,
    y: i64,
    /// Micrometres in one grid step.
    step: i64,
}

impl Scale {
    fn length(self, micrometres: i64) -> i32 {
        let scaled = (micrometres * PER_GRID_STEP) as f64 / self.step as f64;
        scaled.round() as i32
    }

    fn at(self, x: i64, y: i64) -> [i32; 2] {
        [self.length(x + self.x), self.length(y + self.y)]
    }

    fn point(self, point: ScenePoint) -> [i32; 2] {
        self.at(point.x.micrometres() as i64, point.y.micrometres() as i64)
    }

    /// A point of the schematic, in its own units.
    pub fn world(self, x: f64, y: f64) -> [i32; 2] {
        let scale = |value: f64| {
            (value * (SCHEMATIC_UNIT_UM * PER_GRID_STEP) as f64 / self.step as f64).round() as i32
        };
        [scale(x), scale(y)]
    }
}

/// Which net each wire, label and junction of a sheet belongs to.
struct NetsOfSheet<'a> {
    by_wire: HashMap<u64, &'a str>,
    by_name: HashMap<String, &'a str>,
    by_junction: HashMap<u64, &'a str>,
}

impl<'a> NetsOfSheet<'a> {
    fn new(document: &SchematicDocument, nets: &'a [DesignNet]) -> Self {
        let by_wire: HashMap<u64, &str> = nets
            .iter()
            .flat_map(|net| net.wire_ids.iter().map(|id| (*id, net.name.as_str())))
            .collect();
        let mut by_name = HashMap::new();
        for net in nets {
            for name in &net.other_names {
                by_name.insert(name.to_ascii_lowercase(), net.name.as_str());
            }
        }
        for net in nets {
            by_name.insert(net.name.to_ascii_lowercase(), net.name.as_str());
        }
        let by_junction = document
            .junctions
            .iter()
            .filter_map(|junction| {
                let wire = document.wires.iter().find(|wire| {
                    wire.points
                        .windows(2)
                        .any(|ends| WireSegment::new(ends[0], ends[1]).contains_point(junction.pos))
                })?;
                Some((junction.id, *by_wire.get(&wire.id)?))
            })
            .collect();
        Self {
            by_wire,
            by_name,
            by_junction,
        }
    }
}

struct Items<'a> {
    scale: Scale,
    document: &'a SchematicDocument,
    nets: NetsOfSheet<'a>,
    opens: HashMap<u64, usize>,
}

impl Items<'_> {
    fn of(&self, drawn: SheetObjects) -> Vec<Item> {
        let mut under = Vec::new();
        let mut nets = BTreeMap::<&str, Vec<Shape>>::new();
        let mut parts = Vec::<(u64, Vec<Shape>, Vec<Shape>)>::new();
        let mut over = Vec::new();
        let directives: std::collections::HashSet<u64> = self
            .document
            .design_notes
            .iter()
            .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
            .map(|note| note.id)
            .collect();
        for object in drawn.objects {
            let shapes = |ink: Ink, letters: Ink| self.shapes(&object.primitives, ink, letters);
            match object.object {
                SheetObject::Shape(_) => under.extend(shapes(Ink::Frame, Ink::Comment)),
                SheetObject::Wire(id) => {
                    let shapes = shapes(Ink::Wire, Ink::NetName);
                    match self.nets.by_wire.get(&id) {
                        Some(net) => nets.entry(net).or_default().extend(shapes),
                        None => under.extend(shapes),
                    }
                }
                SheetObject::Junction(id) => {
                    let shapes = shapes(Ink::Junction, Ink::NetName);
                    match self.nets.by_junction.get(&id) {
                        Some(net) => nets.entry(net).or_default().extend(shapes),
                        None => over.extend(shapes),
                    }
                }
                SheetObject::NetLabel(id) => {
                    let shapes = shapes(Ink::NetName, Ink::NetName);
                    let label = self.document.net_labels.iter().find(|label| label.id == id);
                    let net = label
                        .and_then(|label| self.nets.by_name.get(&label.name.to_ascii_lowercase()));
                    match net {
                        Some(net) => nets.entry(net).or_default().extend(shapes),
                        None => over.extend(shapes),
                    }
                }
                SheetObject::Bus(_) | SheetObject::BusTap(_) => {
                    under.extend(shapes(Ink::Bus, Ink::NetName));
                }
                SheetObject::Part(id) => {
                    parts.push((id, shapes(Ink::Symbol, Ink::PinName), Vec::new()));
                }
                SheetObject::PartLabels(id) => {
                    let labels = shapes(Ink::Symbol, Ink::NetName);
                    match parts.last_mut().filter(|part| part.0 == id) {
                        Some(part) => part.2 = labels,
                        None => parts.push((id, Vec::new(), labels)),
                    }
                }
                SheetObject::PinMark(_) => over.extend(shapes(Ink::Pin, Ink::PinName)),
                SheetObject::Note(id) => {
                    let ink = match directives.contains(&id) {
                        true => Ink::Directive,
                        false => Ink::Comment,
                    };
                    over.extend(shapes(ink, ink));
                }
            }
        }
        let mut items = Vec::with_capacity(nets.len() + parts.len() + 2);
        if !under.is_empty() {
            items.push(Item::Other { shapes: under });
        }
        items.extend(
            parts
                .into_iter()
                .filter_map(|(id, body, labels)| self.part(id, body, labels)),
        );
        // The page fills the box of a part, so the names of nets go over it.
        items.extend(nets.into_iter().map(|(name, shapes)| Item::Net {
            name: name.to_owned(),
            shapes,
        }));
        if !over.is_empty() {
            items.push(Item::Other { shapes: over });
        }
        items
    }

    fn part(&self, id: u64, body: Vec<Shape>, labels: Vec<Shape>) -> Option<Item> {
        let component = self
            .document
            .components
            .iter()
            .find(|component| component.id == id)?;
        let mut shapes = body;
        let area = bounds_of_shapes(&shapes).or_else(|| bounds_of_shapes(&labels));
        shapes.extend(labels);
        let area = area?;
        if component.name.trim().is_empty() {
            return Some(Item::Other { shapes });
        }
        Some(Item::Part {
            name: component.name.clone(),
            value: component_value_label(component).trim().to_owned(),
            area,
            opens: self.opens.get(&id).map(|sheet| *sheet as u32),
            shapes,
        })
    }

    fn shapes(&self, primitives: &[ScenePrimitive], ink: Ink, letters: Ink) -> Vec<Shape> {
        let mut shapes = Vec::with_capacity(primitives.len());
        for primitive in primitives {
            self.shape(primitive, ink, letters, &mut shapes);
        }
        shapes
    }

    fn shape(&self, primitive: &ScenePrimitive, ink: Ink, letters: Ink, shapes: &mut Vec<Shape>) {
        let scale = self.scale;
        let path = |steps: Vec<Step>, stroke: Option<&StrokeStyle>, fill: Option<&SceneFill>| {
            // A tint is a light shade that the page's one ink cannot say, so
            // a shaded body keeps its outline alone.
            let filled = matches!(fill, Some(SceneFill::Solid { .. }));
            (filled || stroke.is_some()).then(|| Shape::Path {
                ink,
                steps,
                width: stroke.map_or(0, |stroke| {
                    scale.length(stroke.width.micrometres() as i64).max(1)
                }),
                filled,
                dash: stroke.map_or_else(Vec::new, |stroke| self.dash(stroke)),
            })
        };
        match primitive {
            ScenePrimitive::Line { from, to, stroke } => shapes.extend(path(
                vec![Step::Move(scale.point(*from)), Step::Line(scale.point(*to))],
                Some(stroke),
                None,
            )),
            ScenePrimitive::Polyline {
                points,
                closed,
                stroke,
                fill,
            } => {
                let mut steps: Vec<Step> = points
                    .iter()
                    .enumerate()
                    .map(|(index, point)| match index {
                        0 => Step::Move(scale.point(*point)),
                        _ => Step::Line(scale.point(*point)),
                    })
                    .collect();
                if *closed {
                    steps.push(Step::Close);
                }
                shapes.extend(path(steps, Some(stroke), fill.as_ref()));
            }
            ScenePrimitive::Rect { rect, stroke, fill } => {
                shapes.extend(path(rectangle(scale, rect), stroke.as_ref(), fill.as_ref()))
            }
            // A picture is not published. Its place stays visible.
            ScenePrimitive::RasterImage { rect, .. } => shapes.push(Shape::Path {
                ink: Ink::Frame,
                steps: rectangle(scale, rect),
                width: scale.length(200).max(1),
                filled: false,
                dash: Vec::new(),
            }),
            ScenePrimitive::Circle {
                center,
                radius,
                stroke,
                fill,
            } => {
                let radius = radius.micrometres() as f64;
                let mut steps = arc(scale, *center, [radius; 2], 0.0, 360.0);
                steps.push(Step::Close);
                shapes.extend(path(steps, stroke.as_ref(), fill.as_ref()));
            }
            ScenePrimitive::Ellipse {
                center,
                radius_x,
                radius_y,
                start_millidegrees,
                sweep_millidegrees,
                stroke,
            } => {
                let sweep = f64::from(*sweep_millidegrees) / 1000.0;
                let mut steps = arc(
                    scale,
                    *center,
                    [radius_x.micrometres() as f64, radius_y.micrometres() as f64],
                    f64::from(*start_millidegrees) / 1000.0,
                    sweep,
                );
                if sweep.abs() >= 360.0 {
                    steps.push(Step::Close);
                }
                shapes.extend(path(steps, Some(stroke), None));
            }
            ScenePrimitive::Text {
                origin,
                text,
                font,
                size,
                color,
                anchor,
                rotation,
            } => shapes.push(Shape::Text {
                ink: lettering(*color, letters),
                at: scale.point(*origin),
                text: text.clone(),
                size: scale.length(size.micrometres() as i64).max(1),
                align: match anchor {
                    TextAnchor::Start => Align::Start,
                    TextAnchor::Middle => Align::Middle,
                    TextAnchor::End => Align::End,
                },
                turn: match rotation {
                    SceneTextRotation::Upright => 0,
                    SceneTextRotation::Clockwise90 => 90,
                    SceneTextRotation::CounterClockwise90 => -90,
                },
                mono: matches!(font, SceneFont::Monospace | SceneFont::MonospaceMedium),
                bold: matches!(font, SceneFont::SansSemibold),
                bar: false,
            }),
            ScenePrimitive::ClippedGroup { primitives, .. } => {
                for primitive in primitives {
                    self.shape(primitive, ink, letters, shapes);
                }
            }
        }
    }

    fn dash(&self, stroke: &StrokeStyle) -> Vec<i32> {
        let width = stroke.width.micrometres();
        let lengths: Vec<u64> = match (stroke.exact_dash_um(), stroke.pattern) {
            (Some(exact), _) => exact.to_vec(),
            (None, StrokePattern::Solid) => return Vec::new(),
            (None, StrokePattern::Dashed) => vec![4 * width, 3 * width],
            (None, StrokePattern::Dotted) => vec![width, 2 * width],
            (None, StrokePattern::DashDot) => vec![4 * width, 2 * width, width, 2 * width],
        };
        lengths
            .into_iter()
            .map(|length| self.scale.length(length as i64).max(1))
            .collect()
    }
}

/// A part's name and its values say so by their ink; other letters are what
/// their object letters.
fn lettering(color: SemanticColor, other: Ink) -> Ink {
    match other {
        Ink::PinName | Ink::NetName if color == PART_VALUE_INK => Ink::PartValue,
        Ink::NetName if color == PART_NAME_INK => Ink::PartName,
        _ => other,
    }
}

fn rectangle(scale: Scale, rect: &rspice_hardcopy::render::SceneRect) -> Vec<Step> {
    let [left, top] = scale.at(rect.x.micrometres() as i64, rect.y.micrometres() as i64);
    let right = left + scale.length(rect.width.micrometres() as i64);
    let bottom = top + scale.length(rect.height.micrometres() as i64);
    vec![
        Step::Move([left, top]),
        Step::Line([right, top]),
        Step::Line([right, bottom]),
        Step::Line([left, bottom]),
        Step::Close,
    ]
}

/// Part of an ellipse, clockwise on the page, as one cubic curve for each
/// quarter turn or less.
fn arc(scale: Scale, center: ScenePoint, radius: [f64; 2], start: f64, sweep: f64) -> Vec<Step> {
    let (cx, cy) = (center.x.micrometres() as f64, center.y.micrometres() as f64);
    let count = (sweep.abs() / 90.0).ceil().max(1.0);
    let turn = (sweep / count).to_radians();
    let reach = 4.0 / 3.0 * (turn / 4.0).tan();
    let at = |x: f64, y: f64| scale.at(x.round() as i64, y.round() as i64);
    let on = |angle: f64| (cx + radius[0] * angle.cos(), cy + radius[1] * angle.sin());
    let mut angle = start.to_radians();
    let (x, y) = on(angle);
    let mut steps = vec![Step::Move(at(x, y))];
    for _ in 0..count as usize {
        let (x0, y0) = on(angle);
        let next = angle + turn;
        let (x1, y1) = on(next);
        let [ax, ay] = at(
            x0 - reach * radius[0] * angle.sin(),
            y0 + reach * radius[1] * angle.cos(),
        );
        let [bx, by] = at(
            x1 + reach * radius[0] * next.sin(),
            y1 - reach * radius[1] * next.cos(),
        );
        let [ex, ey] = at(x1, y1);
        steps.push(Step::Curve([ax, ay, bx, by, ex, ey]));
        angle = next;
    }
    steps
}

fn bounds_of(items: &[Item]) -> Option<[i32; 4]> {
    let mut extent = None;
    for item in items {
        let (Item::Part { shapes, .. } | Item::Net { shapes, .. } | Item::Other { shapes }) = item;
        extend(&mut extent, shapes);
    }
    extent.map(sized)
}

fn bounds_of_shapes(shapes: &[Shape]) -> Option<[i32; 4]> {
    let mut extent = None;
    extend(&mut extent, shapes);
    extent.map(sized)
}

/// Left, top, right and bottom as left, top, width and height.
fn sized([left, top, right, bottom]: [i32; 4]) -> [i32; 4] {
    [left, top, right - left, bottom - top]
}

fn extend(extent: &mut Option<[i32; 4]>, shapes: &[Shape]) {
    let mut include = |x: i32, y: i32| {
        let [left, top, right, bottom] = extent.get_or_insert([x, y, x, y]);
        *left = (*left).min(x);
        *top = (*top).min(y);
        *right = (*right).max(x);
        *bottom = (*bottom).max(y);
    };
    for shape in shapes {
        match shape {
            Shape::Path { steps, .. } => {
                for step in steps {
                    match step {
                        Step::Move([x, y]) | Step::Line([x, y]) => include(*x, *y),
                        Step::Curve([ax, ay, bx, by, x, y]) => {
                            include(*ax, *ay);
                            include(*bx, *by);
                            include(*x, *y);
                        }
                        Step::Close => {}
                    }
                }
            }
            Shape::Text {
                at: [x, y],
                text,
                size,
                align,
                turn,
                ..
            } => {
                // The letters of both faces are about 0.6 em wide. The page
                // measures them itself; this only has to leave room.
                let width = (text.chars().count() as f32 * *size as f32 * 0.6) as i32;
                let from = match align {
                    Align::Start => 0,
                    Align::Middle => -width / 2,
                    Align::End => -width,
                };
                let (rise, fall) = (-size * 4 / 5, size / 4);
                for (along, across) in [(from, rise), (from + width, fall)] {
                    match turn {
                        0 => include(x + along, y + across),
                        90 => include(x - across, y + along),
                        _ => include(x + across, y - along),
                    }
                }
            }
        }
    }
}
