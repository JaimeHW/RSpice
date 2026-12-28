//! A KiCad schematic's records as one [`ForeignSchematic`].
//!
//! Each placed symbol carries its own definition, as a QSPICE component
//! does: the embedded library symbol's artwork and pins for the unit and body
//! style it places, under the fields the placed symbol states. KiCad's
//! orientation is a counter-clockwise turn followed by a mirror; it is
//! restated as the clockwise turn and left-right mirror the importer reads.

use std::collections::BTreeSet;

use rspice_design_model::symbol_geometry::{SymbolDash, SymbolFill};
use rspice_design_model::symbol_pin::{SymbolElectricalType, SymbolPinStyle};

use super::units::{self, Elsewhere, Role, UnitPlace};
use super::{
    Across, Dash, Down, Effects, Fill, Graphic, KicadSchematic, Label, LabelKind, LabelShape,
    LibSymbol, Mirror, Pin, PinShape, PinType, Property, Sheet, SheetPin, Stroke, Symbol, TextBox,
};
use crate::foreign_schematic::{
    ForeignAttribute, ForeignFlag, ForeignFlagKind, ForeignLabelShape, ForeignLettering,
    ForeignOrientation, ForeignPaper, ForeignPin, ForeignPoint, ForeignSchematic, ForeignShape,
    ForeignStyle, ForeignSymbol, ForeignSymbolDefinition, ForeignText, ForeignTextKind,
    ForeignTitleBlock, ForeignTool, ForeignValuePiece, ForeignWindow,
};
use crate::schematic::design_note::lettered_note_line_advance;
use crate::schematic::label_layout::{
    CAP_HEIGHT_EM, IMPORTED_TEXT_WORLD, LINE_BOX_EM, TEXT_ASCENT_EM, TextEdge,
};

/// The longest straight piece a Bézier is flattened into: 0.25 mm.
const BEZIER_STEP: f64 = 2_500.0;
/// How many pieces a Bézier is flattened into at least, and at most.
const BEZIER_PIECES: (usize, usize) = (8, 64);
/// How deep `extends` is followed before the chain is taken as a loop.
const DEEPEST_INHERITANCE: usize = 16;

/// How far in from a pin's inner end KiCad letters its name when the symbol
/// does not say: 20 mil.
const DEFAULT_PIN_NAME_OFFSET: i32 = 5_080;
/// How far KiCad stands a pin's number, or a name it letters outside the
/// body, off the lead: its text offset, margin and pen, 14 mil.
const PIN_TEXT_GAP: i32 = 3_556;
/// KiCad's standard text height, 50 mil.
const STANDARD_TEXT: i32 = 12_700;

/// The net names KiCad's SPICE netlist writes as node 0.
const GROUND_NETS: [&str; 2] = ["GND", "0"];

/// The cards by which KiCad knows a text as part of its SPICE netlist.
const SPICE_CARDS: [&str; 38] = [
    "ac", "control", "csparam", "dc", "disto", "else", "elseif", "end", "endc", "endif", "ends",
    "four", "func", "global", "ic", "if", "include", "lib", "meas", "model", "nodeset", "noise",
    "op", "options", "param", "plot", "print", "probe", "pz", "save", "sens", "sp", "subckt",
    "temp", "tf", "title", "tran", "width",
];

/// The field a sheet symbol carries its child's file in.
pub const SHEET_FILE_FIELD: &str = "Sheetfile";
/// The field a sheet symbol carries the hierarchical path inside it in.
pub const SHEET_PATH_FIELD: &str = "Sheetpath";
/// The field that keeps a part out of the simulation when it reads `0`.
pub const SIM_ENABLE_FIELD: &str = "Sim.Enable";
/// The window a field other than the reference and value is lettered in:
/// LTspice's attribute numbers name none of KiCad's other fields.
const OTHER_FIELD: u32 = u32::MAX;

/// Whether a text of the drawing is part of its SPICE netlist, as KiCad tells
/// it: one of its lines is a card KiCad knows, or a `K` line that names two
/// or more inductors of the drawing before their coupling. The whole text goes
/// with that line, the comments among it too.
fn is_spice(text: &str, symbols: &[ForeignSymbol]) -> bool {
    let is_inductor = |word: &str| {
        word.starts_with(['L', 'l'])
            && symbols.iter().any(|symbol| {
                symbol
                    .attribute("InstName")
                    .is_some_and(|name| name.eq_ignore_ascii_case(word))
            })
    };
    text.lines().any(|line| {
        let words = line.split_whitespace().collect::<Vec<_>>();
        let Some((first, rest)) = words.split_first() else {
            return false;
        };
        if let Some(card) = first.strip_prefix('.') {
            return SPICE_CARDS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(card));
        }
        let windings = rest.iter().take_while(|word| is_inductor(word)).count();
        first.starts_with(['K', 'k']) && windings >= 2 && windings < rest.len()
    })
}

impl KicadSchematic {
    /// The drawing in the shared record set every importer reads, as the
    /// root of its hierarchy.
    pub fn into_foreign(self) -> ForeignSchematic {
        let path = format!("/{}", self.uuid);
        self.into_foreign_at(&path)
    }

    /// The drawing as the sheet at hierarchical path `path` shows it: each
    /// part with the designator KiCad's instance data gives it there.
    pub fn into_foreign_at(self, path: &str) -> ForeignSchematic {
        self.into_foreign_among(path, &Elsewhere::default())
    }

    /// The same, with what the design's other sheets hold of the parts this
    /// one draws units of.
    pub(super) fn into_foreign_among(self, path: &str, elsewhere: &Elsewhere) -> ForeignSchematic {
        let mut drawing = ForeignSchematic::new(ForeignTool::Kicad);
        let mut notices = self.notices.clone();
        notices.extend(elsewhere.notices.iter().cloned());
        // A name another sheet reaches its net by goes before the net's own.
        drawing.flags.clone_from(&elsewhere.flags);
        drawing.wires.clone_from(&self.wires);
        drawing.buses.clone_from(&self.buses);
        drawing.bus_taps = self
            .bus_entries
            .iter()
            .map(|entry| (entry.at, entry.at.offset(entry.size)))
            .collect();
        drawing.junctions = self.junctions.iter().map(|(at, _)| *at).collect();
        drawing.no_connects.clone_from(&self.no_connects);
        let mut flags_dropped = 0;
        for label in &self.labels {
            match foreign_flag(label) {
                Some(flag) => drawing.flags.push(elsewhere.label(flag)),
                None => flags_dropped += 1,
            }
        }
        if flags_dropped > 0 {
            notices.push(format!(
                "{flags_dropped} net-class flag(s) were left out; RSpice does not assign net classes from a drawing."
            ));
        }
        if self.rule_areas > 0 {
            notices.push(format!(
                "{} rule area(s) were left out; RSpice has no rule areas.",
                self.rule_areas
            ));
        }
        let mut missing = BTreeSet::new();
        let mut dropped = BTreeSet::new();
        let mut dropped_count = 0;
        let (roles, disagreements) = units::roles(&self, path, elsewhere);
        notices.extend(disagreements);
        for (index, (symbol, role)) in self.symbols.iter().zip(&roles).enumerate() {
            for field in dropped_fields(symbol) {
                dropped.insert(field);
                dropped_count += 1;
            }
            let Some(library) = self.lib_symbol(symbol.library_symbol()) else {
                missing.insert(symbol.library_symbol().to_owned());
                continue;
            };
            let resolved = self.inherited(library);
            let others = match role {
                Role::Part(others) => others,
                Role::Carried => continue,
                Role::Artwork => {
                    let (shapes, texts) = units::artwork(&self, path, index, &resolved);
                    drawing.shapes.extend(shapes);
                    drawing.texts.extend(texts.into_iter().map(|mut text| {
                        let kind = KicadText::FieldOrBox;
                        text.position = kicad_text_point(text.position, &text.lettering, 1, kind);
                        text
                    }));
                    continue;
                }
            };
            let said = (&mut drawing, &mut notices);
            let mut placed = units::part(&self, path, index, &resolved, others, elsewhere, said);
            // A power symbol is a net's flag and simulates as nothing.
            if resolved.power.is_none() {
                let simulated = super::simulation::simulate(&mut placed);
                if let Some(file) = simulated.library
                    && !drawing.model_files.contains(&file)
                {
                    drawing.model_files.push(file);
                }
                notices.extend(simulated.notice);
            }
            // KiCad joins a net only through a power symbol's power input
            // pin; one whose pin drives (PWR_FLAG) is a mark for its
            // electrical rules check, drawn and joining nothing.
            let names_net = resolved
                .units
                .iter()
                .flat_map(|unit| unit.pins.iter())
                .any(|pin| pin.electrical == PinType::PowerIn);
            if resolved.power.is_some() && !names_net {
                drawing.shapes.extend(placed.placed_shapes());
                if let Some(field) = symbol
                    .property("Value")
                    .filter(|field| !field.effects.hidden)
                {
                    let lettering = field_lettering(
                        &field_window(symbol.at, placed.orientation, field, 3),
                        placed.orientation,
                    );
                    drawing.texts.push(ForeignText {
                        position: kicad_text_point(field.at, &lettering, 1, KicadText::FieldOrBox),
                        kind: ForeignTextKind::Comment,
                        text: attribute(&placed.attributes, "Value")
                            .unwrap_or_default()
                            .to_owned(),
                        line: symbol.line,
                        lettering,
                    });
                }
                continue;
            }
            // A ground draws its own symbol, its Value lettered with it.
            if resolved.power.is_some()
                && let Some(field) = symbol
                    .property("Value")
                    .filter(|field| !field.effects.hidden)
                && let Some(definition) = placed.embedded.as_mut()
            {
                let value = attribute(&placed.attributes, "Value").unwrap_or_default();
                let frame = (symbol.at, placed.orientation);
                let text = field_text(frame, field, value.to_owned(), symbol.line);
                definition.texts.push(text);
            }
            if resolved.power.is_some()
                && let Some(pin) = placed
                    .embedded
                    .as_ref()
                    .and_then(|definition| definition.pins.first())
            {
                let value = attribute(&placed.attributes, "Value").unwrap_or_default();
                let name = if GROUND_NETS
                    .iter()
                    .any(|ground| value.eq_ignore_ascii_case(ground))
                {
                    "0".to_owned()
                } else {
                    super::net_name(value)
                };
                // The name stands where the symbol letters its value.
                let shown = symbol
                    .property("Value")
                    .filter(|field| !field.effects.hidden)
                    .map(|field| {
                        let lettering = field_lettering(
                            &field_window(symbol.at, placed.orientation, field, 3),
                            placed.orientation,
                        );
                        (
                            kicad_text_point(field.at, &lettering, 1, KicadText::FieldOrBox),
                            lettering,
                        )
                    });
                drawing.flags.push(ForeignFlag {
                    position: placed
                        .position
                        .offset(placed.orientation.apply(pin.position)),
                    name,
                    kind: ForeignFlagKind::Power {
                        symbol: drawing.symbols.len(),
                        value: shown.map(|(point, _)| point),
                    },
                    lettering: shown.map(|(_, lettering)| lettering),
                    ..ForeignFlag::default()
                });
            }
            drawing.symbols.push(placed);
        }
        if dropped_count > 0 {
            notices.push(format!(
                "{dropped_count} hidden part field(s) were left out ({}); RSpice keeps a part's name, value and simulation fields.",
                dropped.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        if !missing.is_empty() {
            notices.push(format!(
                "The schematic places symbols it does not embed, so they were left out: {}.",
                missing.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        for text in &self.texts {
            let directive = !text.exclude_from_sim && is_spice(&text.text, &drawing.symbols);
            let lettering = lettering(&text.effects, text.angle);
            drawing.texts.push(ForeignText {
                position: kicad_text_point(
                    text.at,
                    &lettering,
                    line_count(&text.text),
                    KicadText::Free,
                ),
                kind: if directive {
                    ForeignTextKind::Directive
                } else {
                    ForeignTextKind::Comment
                },
                text: text.text.clone(),
                line: text.line,
                lettering,
            });
        }
        // A text box is a note in its box: SPICE directives when its text
        // is, as KiCad's netlist reads a box's text as it reads a text's.
        for boxed in &self.text_boxes {
            let directive = !boxed.exclude_from_sim && is_spice(&boxed.text, &drawing.symbols);
            let lettering = lettering(&boxed.effects, boxed.angle);
            drawing.texts.push(ForeignText {
                position: kicad_text_point(
                    text_box_point(boxed),
                    &lettering,
                    line_count(&boxed.text),
                    KicadText::FieldOrBox,
                ),
                kind: if directive {
                    ForeignTextKind::Directive
                } else {
                    ForeignTextKind::Comment
                },
                text: boxed.text.clone(),
                line: boxed.line,
                lettering,
            });
            if boxed.border {
                drawing.shapes.push(ForeignShape::Rectangle(
                    boxed.at,
                    boxed.at.offset(boxed.size),
                    style(boxed.stroke, Fill::None),
                ));
            }
        }
        drawing
            .shapes
            .extend(self.graphics.iter().filter_map(foreign_shape));
        drawing
            .symbols
            .extend(self.sheets.iter().map(|sheet| sheet_symbol(sheet, path)));
        // RSpice draws no pictures or tables on a sheet.
        if !self.images.is_empty() {
            notices.push(format!(
                "{} image(s) were left out; RSpice draws no images on a sheet.",
                self.images.len()
            ));
        }
        if !self.tables.is_empty() {
            notices.push(format!(
                "{} table(s) were left out; RSpice draws no tables on a sheet.",
                self.tables.len()
            ));
        }
        drawing.title_block = self.title_block.as_ref().map(|block| ForeignTitleBlock {
            title: block.title.clone(),
            date: block.date.clone(),
            revision: block.revision.clone(),
            company: block.company.clone(),
            comments: block.comments.clone(),
        });
        drawing.paper = self.paper.as_ref().map(|paper| ForeignPaper {
            name: paper.name.clone(),
            size: paper.size,
            portrait: paper.portrait,
        });
        drawing.notices = notices;
        drawing
    }

    /// A library symbol with what it inherits through `extends` folded in:
    /// the parent's artwork and pins, under the child's own fields.
    pub(super) fn inherited(&self, symbol: &LibSymbol) -> LibSymbol {
        let mut resolved = symbol.clone();
        let mut parent = symbol.extends.clone();
        let mut depth = 0;
        while let Some(name) = parent.take()
            && depth < DEEPEST_INHERITANCE
        {
            depth += 1;
            // The parent is named without the child's library nickname.
            let library = symbol.name.split_once(':').map(|(library, _)| library);
            let found = library
                .and_then(|library| self.lib_symbol(&format!("{library}:{name}")))
                .or_else(|| self.lib_symbol(&name));
            let Some(found) = found else {
                break;
            };
            if resolved.units.iter().all(|unit| unit.pins.is_empty()) {
                resolved.units.extend(found.units.iter().cloned());
            }
            for property in &found.properties {
                if resolved.property(&property.name).is_none() {
                    resolved.properties.push(property.clone());
                }
            }
            resolved.power = resolved.power.or(found.power);
            parent.clone_from(&found.extends);
        }
        resolved
    }
}

/// A label as a flag; `None` for a net-class flag, which names no net.
fn foreign_flag(label: &Label) -> Option<ForeignFlag> {
    let (kind, port) = match label.kind {
        LabelKind::Local => (ForeignFlagKind::Local, None),
        LabelKind::Global(shape) => (
            ForeignFlagKind::Global {
                shape: label_shape(shape),
            },
            None,
        ),
        LabelKind::Hierarchical(shape) => {
            let shape = label_shape(shape);
            (
                ForeignFlagKind::Hierarchical { shape },
                Some(shape.direction()),
            )
        }
        LabelKind::Directive => return None,
    };
    // A label in an outline runs from its point the way its turn says:
    // right at 0°, up at 90°, left at 180°, down at 270°.
    let outlined = matches!(
        label.kind,
        LabelKind::Global(_) | LabelKind::Hierarchical(_)
    );
    let facing = outlined.then(|| match label.angle {
        90 => ForeignPoint::new(0, -1),
        180 => ForeignPoint::new(-1, 0),
        270 => ForeignPoint::new(0, 1),
        _ => ForeignPoint::new(1, 0),
    });
    Some(ForeignFlag {
        position: label.at,
        name: label.text.clone(),
        port,
        facing,
        kind,
        lettering: Some(lettering(&label.effects, label.angle)),
    })
}

fn label_shape(shape: LabelShape) -> ForeignLabelShape {
    match shape {
        LabelShape::Input => ForeignLabelShape::Input,
        LabelShape::Output => ForeignLabelShape::Output,
        LabelShape::Bidirectional => ForeignLabelShape::Bidirectional,
        LabelShape::TriState => ForeignLabelShape::TriState,
        LabelShape::Passive => ForeignLabelShape::Passive,
    }
}

/// A KiCad text height as a percent of the size imported lettering takes at
/// 100: KiCad's height is a capital's, RSpice's size an em.
pub(super) fn size_percent(height: i32) -> u16 {
    let units_per_world = f64::from(ForeignTool::Kicad.units_per_grid()) / 10.0;
    let em = f64::from(height) / units_per_world / f64::from(CAP_HEIGHT_EM);
    (em / f64::from(IMPORTED_TEXT_WORLD) * 100.0)
        .round()
        .clamp(1.0, f64::from(u16::MAX)) as u16
}

/// How a text stands on its point: KiCad states the edge across and down
/// of an upright text, and of a turned one along and across its run.
pub(super) fn lettering(effects: &Effects, angle: i32) -> ForeignLettering {
    let across = match effects.across {
        Across::Left => TextEdge::Start,
        Across::Center => TextEdge::Center,
        Across::Right => TextEdge::End,
    };
    let down = match effects.down {
        Down::Top => TextEdge::Start,
        Down::Center => TextEdge::Center,
        Down::Bottom => TextEdge::End,
    };
    // A text turned half round reads upright with its edges swapped, as
    // KiCad letters it.
    let (across, down, upward) = match angle {
        180 => (flip(across), flip(down), false),
        90 => (across, down, true),
        270 => (flip(across), flip(down), true),
        _ => (across, down, false),
    };
    ForeignLettering {
        size_percent: size_percent(effects.size.0),
        justification: (across, down),
        by_first_line: false,
        upward,
    }
}

/// Which of KiCad's texts a text is: a free text, which KiCad draws a
/// quarter of a millimetre higher than its other texts
/// (`SCH_TEXT::GetSchematicTextOffset`), or a field or text box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KicadText {
    Free,
    FieldOrBox,
}

/// How many lines KiCad draws a text in: a closing line break starts none.
fn line_count(text: &str) -> usize {
    text.trim().lines().count().max(1)
}

/// The point RSpice stands a text on so its lines land where KiCad draws
/// them from `point`. KiCad draws the first baseline 22/21 of the text's
/// height below the point when the text hangs from it, its glyphs sitting
/// a twenty-first below the line; less half of, or all of, the first
/// line's 1.17 heights and the pitch of the lines after it when the text
/// is centred on the point or stands on it (`FONT::getLinePositions`).
/// RSpice stands the top, middle or bottom of its lines' boxes on the point
/// instead, so the point moves across the lines by the difference.
fn kicad_text_point(
    point: ForeignPoint,
    lettering: &ForeignLettering,
    lines: usize,
    text: KicadText,
) -> ForeignPoint {
    let em = f64::from(IMPORTED_TEXT_WORLD) * f64::from(lettering.size_percent) / 100.0;
    let height = em * f64::from(CAP_HEIGHT_EM);
    let beyond = lines.saturating_sub(1) as f64;
    // KiCad's line pitch: 1.68 heights, by its stroke font's 0.9583.
    let (first, pitch) = (height * 1.17, height * 1.68 * 0.9583);
    let raised = match text {
        // 0.25 mm in world units of 0.254 mm.
        KicadText::Free => 0.25 / 0.254,
        KicadText::FieldOrBox => 0.0,
    };
    let kicad = height * 22.0 / 21.0
        - raised
        - match lettering.justification.1 {
            TextEdge::Start => 0.0,
            TextEdge::Center => (first + beyond * pitch) / 2.0,
            TextEdge::End => first + beyond * pitch,
        };
    let (line_box, advance) = (
        em * f64::from(LINE_BOX_EM),
        f64::from(lettered_note_line_advance(lettering.size_percent)),
    );
    let rspice = em * f64::from(TEXT_ASCENT_EM)
        - match lettering.justification.1 {
            TextEdge::Start => 0.0,
            TextEdge::Center => (line_box + beyond * advance) / 2.0,
            TextEdge::End => line_box + beyond * advance,
        };
    let units_per_world = f64::from(ForeignTool::Kicad.units_per_grid()) / 10.0;
    let shift = ((kicad - rspice) * units_per_world).round() as i32;
    // Down a level text's lines is down the page; down an upward one's,
    // to the right.
    if lettering.upward {
        ForeignPoint::new(point.x + shift, point.y)
    } else {
        ForeignPoint::new(point.x, point.y + shift)
    }
}

/// The middle of the box RSpice letters `text` of a symbol in, in the symbol's
/// frame, so its line lands where KiCad draws it with the symbol turned
/// `turn`: the edge it stands on its point by is the one the sheet shows.
pub fn symbol_text_middle(text: &ForeignText, turn: ForeignOrientation) -> ForeignPoint {
    let down = if text.lettering.upward {
        ForeignPoint::new(1, 0)
    } else {
        ForeignPoint::new(0, 1)
    };
    let placed = turn.apply(down);
    let over = placed.x + placed.y < 0;
    let edge = text.lettering.justification.1;
    let edge = if over { flip(edge) } else { edge };
    let level = ForeignLettering {
        upward: false,
        justification: (TextEdge::Start, edge),
        ..text.lettering
    };
    let line = kicad_text_point(ForeignPoint::default(), &level, 1, KicadText::FieldOrBox).y;
    let units_per_world = f64::from(ForeignTool::Kicad.units_per_grid()) / 10.0;
    let em = f64::from(IMPORTED_TEXT_WORLD) * f64::from(level.size_percent) / 100.0;
    let half = (em * f64::from(LINE_BOX_EM) / 2.0 * units_per_world).round() as i32;
    let middle = match edge {
        TextEdge::Start => line + half,
        TextEdge::Center => line,
        TextEdge::End => line - half,
    };
    let middle = if over { -middle } else { middle };
    (text.position).offset(ForeignPoint::new(down.x * middle, down.y * middle))
}

fn flip(edge: TextEdge) -> TextEdge {
    match edge {
        TextEdge::Start => TextEdge::End,
        TextEdge::Center => TextEdge::Center,
        TextEdge::End => TextEdge::Start,
    }
}

/// KiCad's counter-clockwise turn and mirror as a clockwise turn followed
/// by a left-right mirror: mirroring about the y axis is that mirror, and
/// about the x axis is that mirror after a further half turn.
pub(super) fn orientation(angle: i32, mirror: Option<Mirror>) -> ForeignOrientation {
    let clockwise = ((360 - angle.rem_euclid(360)) / 90 % 4) as u8;
    match mirror {
        None => ForeignOrientation::new(clockwise, false),
        Some(Mirror::Y) => ForeignOrientation::new(clockwise, true),
        Some(Mirror::X) => ForeignOrientation::new(clockwise + 2, true),
    }
}

/// A sheet symbol as the block it places: its box, a pin at each sheet pin
/// named as the child's hierarchical label is, and its name and file
/// lettered where KiCad letters them. Its fields carry the child's file and
/// the hierarchical path inside this copy of it.
fn sheet_symbol(sheet: &Sheet, path: &str) -> ForeignSymbol {
    let local = |point: ForeignPoint| ForeignPoint::new(point.x - sheet.at.x, point.y - sheet.at.y);
    let pins = sheet
        .pins
        .iter()
        .enumerate()
        .map(|(index, pin)| ForeignPin {
            name: pin.name.clone(),
            spice_order: index + 1,
            position: local(pin.at),
            // KiCad letters a sheet pin's name inside the box, past its
            // label's outline by its text offset.
            name_offset: Some(2 * outline_half(pin) + pin.effects.size.0 * 3 / 20),
            ..ForeignPin::default()
        })
        .collect::<Vec<_>>();
    let mut shapes = vec![ForeignShape::Rectangle(
        ForeignPoint::default(),
        sheet.size,
        style(sheet.stroke, sheet.fill),
    )];
    shapes.extend(sheet.pins.iter().map(|pin| {
        ForeignShape::Polyline(
            sheet_pin_outline(pin, local(pin.at)),
            ForeignStyle::default(),
        )
    }));
    let texts = sheet
        .properties
        .iter()
        .filter(|field| !field.effects.hidden)
        .filter_map(|field| {
            let text = if field.name.eq_ignore_ascii_case(SHEET_FILE_FIELD)
                || field.name.eq_ignore_ascii_case("Sheet file")
            {
                format!("File: {}", field.value)
            } else if field.name.eq_ignore_ascii_case("Sheetname")
                || field.name.eq_ignore_ascii_case("Sheet name")
            {
                field.value.clone()
            } else {
                return None;
            };
            Some(ForeignText {
                position: local(field.at),
                kind: ForeignTextKind::Comment,
                text,
                line: sheet.line,
                lettering: lettering(&field.effects, field.angle),
            })
        })
        .collect();
    let stem = sheet.file.rsplit(['/', '\\']).next().unwrap_or(&sheet.file);
    let stem = stem.strip_suffix(".kicad_sch").unwrap_or(stem);
    // A sheet's name may hold anything; an instance name is one word.
    let name = sheet
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>();
    ForeignSymbol {
        symbol: stem.to_owned(),
        position: sheet.at,
        orientation: ForeignOrientation::default(),
        attributes: vec![
            ForeignAttribute {
                name: "InstName".to_owned(),
                value: name,
            },
            ForeignAttribute {
                name: SHEET_FILE_FIELD.to_owned(),
                value: sheet.file.clone(),
            },
            ForeignAttribute {
                name: SHEET_PATH_FIELD.to_owned(),
                value: format!("{path}/{}", sheet.uuid),
            },
            ForeignAttribute {
                name: SIM_ENABLE_FIELD.to_owned(),
                value: if sheet.exclude_from_sim { "0" } else { "1" }.to_owned(),
            },
        ],
        windows: Vec::new(),
        value_pieces: Vec::new(),
        embedded: Some(ForeignSymbolDefinition {
            symbol_type: String::new(),
            pins,
            shapes,
            attributes: Vec::new(),
            windows: Vec::new(),
            texts,
        }),
        line: sheet.line,
    }
}

/// Half the height of a sheet pin's outline: half its text's height, as
/// KiCad draws it, to the nearest whole step of RSpice's sheet, so that the
/// outline stays even about its pin once each corner lands on the step.
fn outline_half(pin: &SheetPin) -> i32 {
    let step = ForeignTool::Kicad.units_per_grid() / 10;
    let half = pin.effects.size.0 / 2;
    ((half + step / 2) / step).max(1) * step
}

/// The outline KiCad draws at a sheet pin, from the pin's point `at` into
/// the box: a hierarchical label's (`TemplateShape` in KiCad's
/// `sch_label.cpp`), with input and output swapped, so an input points into
/// the sheet and an output out of it.
fn sheet_pin_outline(pin: &SheetPin, at: ForeignPoint) -> Vec<ForeignPoint> {
    // Corners in half heights along the outline's run and across it.
    let corners: &[(i32, i32)] = match pin.shape {
        LabelShape::Input => &[(2, 0), (1, -1), (0, -1), (0, 1), (1, 1), (2, 0)],
        LabelShape::Output => &[(0, 0), (1, 1), (2, 1), (2, -1), (1, -1), (0, 0)],
        LabelShape::Bidirectional | LabelShape::TriState => {
            &[(0, 0), (1, -1), (2, 0), (1, 1), (0, 0)]
        }
        LabelShape::Passive => &[(0, -1), (2, -1), (2, 1), (0, 1), (0, -1)],
    };
    // A pin on the box's right edge runs left into it, one on its top edge
    // down, one on its left edge right, one on its bottom edge up.
    let (x, y) = match pin.angle.rem_euclid(360) {
        0 => (-1, 0),
        90 => (0, 1),
        180 => (1, 0),
        _ => (0, -1),
    };
    let half = outline_half(pin);
    corners
        .iter()
        .map(|&(along, across)| {
            ForeignPoint::new(
                at.x + half * (along * x - across * y),
                at.y + half * (along * y + across * x),
            )
        })
        .collect()
}

/// `symbol` with the pins and artwork of the units at `places`, in its own
/// frame. A pin that every unit draws is the part's at one of them, and
/// artwork at the others.
pub(super) fn foreign_symbol(
    symbol: &Symbol,
    library: &LibSymbol,
    path: &str,
    places: &[UnitPlace],
) -> ForeignSymbol {
    let mut definition = ForeignSymbolDefinition::default();
    let mut pins = Vec::<Pin>::new();
    for place in places {
        let units = library
            .units
            .iter()
            .filter(|unit| place.holds(unit.unit, unit.body_style))
            .collect::<Vec<_>>();
        let drawn = units.iter().flat_map(|unit| &unit.pins);
        for pin in drawn {
            let placed = place.pin(pin);
            if !place.shown_elsewhere.contains(&pin.number) {
                pins.push(placed);
            } else if !pin.hidden {
                let (lead, name) = units::pin_artwork(&foreign_pin(&placed, library));
                definition.shapes.extend(lead);
                definition.texts.extend(name);
                definition
                    .texts
                    .extend(pin_numbers([&placed].into_iter(), library));
            }
        }
        for graphic in units.iter().flat_map(|unit| &unit.graphics) {
            if let Graphic::Text(text) = graphic {
                definition.texts.push(ForeignText {
                    position: place.at(text.at),
                    kind: ForeignTextKind::Comment,
                    text: text.text.clone(),
                    line: text.line,
                    lettering: lettering(&text.effects, text.angle),
                });
            } else if let Some(shape) = foreign_shape(graphic) {
                let shape = shape.placed(|point| place.at(point), place.flipped());
                definition.shapes.push(shape);
            }
        }
    }
    add_pins(&mut definition, &pins, library);
    // The placed symbol's fields over the library's defaults, every
    // `${FIELD}` resolved as KiCad letters it.
    let mut fields = library
        .properties
        .iter()
        .map(|property| (property.name.clone(), property.value.clone()))
        .collect::<Vec<_>>();
    for property in &symbol.properties {
        match fields
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(&property.name))
        {
            Some((_, value)) => value.clone_from(&property.value),
            None => fields.push((property.name.clone(), property.value.clone())),
        }
    }
    // The designator the sheet's path states wins over the field's own,
    // which KiCad keeps only as the last one shown.
    if let Some((_, value)) = fields
        .iter_mut()
        .find(|(name, _)| name.eq_ignore_ascii_case("Reference"))
    {
        symbol.placed_at(path).0.clone_into(value);
    }
    // KiCad 7 kept a part out of the simulation with `Sim.Enable` 0; later
    // versions say `exclude_from_sim`, which the field now states.
    if symbol.exclude_from_sim {
        match fields
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(SIM_ENABLE_FIELD))
        {
            Some((_, value)) => "0".clone_into(value),
            None => fields.push((SIM_ENABLE_FIELD.to_owned(), "0".to_owned())),
        }
    }
    let resolved = fields
        .iter()
        .map(|(name, value)| (name.clone(), expand_fields(value, &fields)))
        .collect::<Vec<_>>();
    let mut attributes = Vec::new();
    for (name, value) in &resolved {
        let name = if name.eq_ignore_ascii_case("Reference") {
            "InstName".to_owned()
        } else {
            name.clone()
        };
        attributes.push(ForeignAttribute {
            name,
            value: value.clone(),
        });
    }
    // Reference and Value stand where the placed symbol puts them; the
    // Value is lettered as KiCad shows it, every `${FIELD}` resolved.
    let orientation = orientation(symbol.angle, symbol.mirror);
    let window = |name: &str, number: u32| {
        symbol
            .property(name)
            .map(|field| field_window(symbol.at, orientation, field, number))
    };
    let windows = [window("Reference", 0), window("Value", 3)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let mut value_pieces = windows
        .iter()
        .find(|window| window.attribute == 3 && !window.hidden)
        .cloned()
        .zip(attribute(&attributes, "Value").filter(|value| !value.trim().is_empty()))
        .map(|(window, value)| ForeignValuePiece {
            text: value.trim().to_owned(),
            size_percent: window.size_percent,
            window,
        })
        .into_iter()
        .collect::<Vec<_>>();
    // Any other field KiCad shows on the sheet is lettered with the value,
    // as KiCad shows it and where: text that stands while the part keeps
    // the value and parameters it came with.
    value_pieces.extend(
        symbol
            .properties
            .iter()
            .filter(|field| !field.effects.hidden && !names_the_part(&field.name))
            .filter_map(|field| {
                let value = attribute(&attributes, &field.name)?.trim();
                if value.is_empty() || value == "~" {
                    return None;
                }
                let window = field_window(symbol.at, orientation, field, OTHER_FIELD);
                Some(ForeignValuePiece {
                    text: if field.show_name {
                        format!("{}: {value}", field.name)
                    } else {
                        value.to_owned()
                    },
                    size_percent: window.size_percent,
                    window,
                })
            }),
    );
    ForeignSymbol {
        symbol: symbol.lib_id.split_once(':').map_or_else(
            || super::shown_text(&symbol.lib_id),
            |(_, name)| super::shown_text(name),
        ),
        position: symbol.at,
        orientation,
        attributes,
        windows,
        value_pieces,
        embedded: Some(definition),
        line: symbol.line,
    }
}

/// Where and how a placed symbol's field is lettered, in the symbol's own
/// frame as the importer reads a window. KiCad writes the field's point on
/// the sheet, and its turn and justification as they stand before the
/// symbol is turned and mirrored: the box they make turns with the symbol,
/// and the text reads level or upward in it, never upside down.
fn field_window(
    origin: ForeignPoint,
    orientation: ForeignOrientation,
    field: &Property,
    attribute: u32,
) -> ForeignWindow {
    let step = |across: Across| match across {
        Across::Left => 1,
        Across::Center => 0,
        Across::Right => -1,
    };
    let along = step(field.effects.across);
    let down = match field.effects.down {
        Down::Top => 1,
        Down::Center => 0,
        Down::Bottom => -1,
    };
    // A field turned half round stands as the level one with its edges
    // swapped, as KiCad letters it.
    let angle = field.angle.rem_euclid(360);
    let (along, down) = if angle >= 180 {
        (-along, -down)
    } else {
        (along, down)
    };
    let vertical = angle % 180 == 90;
    // A text reading upward runs up the page, its top to the left.
    let reach = if vertical {
        ForeignPoint::new(down, -along)
    } else {
        ForeignPoint::new(along, down)
    };
    ForeignWindow {
        attribute,
        offset: unapply(
            orientation,
            ForeignPoint::new(field.at.x - origin.x, field.at.y - origin.y),
        ),
        reach,
        hidden: field.effects.hidden,
        vertical,
        size_percent: size_percent(field.effects.size.0),
    }
}

/// How a field's text stands on the sheet once its symbol is turned and
/// mirrored: level or reading upward, by the edges its box reaches from.
fn field_lettering(window: &ForeignWindow, orientation: ForeignOrientation) -> ForeignLettering {
    let reach = orientation.apply(window.reach);
    let upward = window.vertical != (orientation.quarter_turns % 2 == 1);
    let edge = |step: i32| match step.signum() {
        1 => TextEdge::Start,
        -1 => TextEdge::End,
        _ => TextEdge::Center,
    };
    ForeignLettering {
        size_percent: window.size_percent,
        justification: if upward {
            (edge(-reach.y), edge(reach.x))
        } else {
            (edge(reach.x), edge(reach.y))
        },
        by_first_line: false,
        upward,
    }
}

/// `text` lettered as a symbol placed at `frame` letters its `field`, in the
/// symbol's own frame.
pub(super) fn field_text(
    (at, orientation): (ForeignPoint, ForeignOrientation),
    field: &Property,
    text: String,
    line: usize,
) -> ForeignText {
    let window = field_window(at, orientation, field, OTHER_FIELD);
    let edge = |step: i32| match step.signum() {
        1 => TextEdge::Start,
        -1 => TextEdge::End,
        _ => TextEdge::Center,
    };
    ForeignText {
        position: window.offset,
        kind: ForeignTextKind::Comment,
        text,
        line,
        lettering: ForeignLettering {
            size_percent: window.size_percent,
            justification: if window.vertical {
                (edge(-window.reach.y), edge(window.reach.x))
            } else {
                (edge(window.reach.x), edge(window.reach.y))
            },
            by_first_line: false,
            upward: window.vertical,
        },
    }
}

/// The point in a symbol's own frame that `orientation` places at `point`.
pub(super) fn unapply(orientation: ForeignOrientation, point: ForeignPoint) -> ForeignPoint {
    let point = if orientation.mirrored {
        ForeignPoint::new(-point.x, point.y)
    } else {
        point
    };
    ForeignOrientation::new(4 - orientation.quarter_turns, false).apply(point)
}

/// Pin numbers in KiCad's netlist order: numbers by value, names after.
pub(super) fn pin_number_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// The lead a pin draws from its tip into the body: KiCad's angle reads
/// counter-clockwise in its y-up frame, so down the page up is negative.
pub(super) fn lead(pin: &Pin) -> ForeignPoint {
    let radians = f64::from(pin.angle).to_radians();
    ForeignPoint::new(
        (radians.cos() * f64::from(pin.length)).round() as i32,
        (-radians.sin() * f64::from(pin.length)).round() as i32,
    )
}

/// How far in from a pin's inner end the symbol letters pin names; 0 puts
/// them outside the body, over or beside each lead.
fn name_offset(library: &LibSymbol) -> i32 {
    library.pin_name_offset.unwrap_or(DEFAULT_PIN_NAME_OFFSET)
}

/// The numbers KiCad letters at a symbol's pins, as texts of the symbol: at
/// the middle of each lead, over it (beside it, reading up, for a lead that
/// runs up and down), or under it (on its other side) when the pin's name
/// stands there.
fn pin_numbers<'a>(pins: impl Iterator<Item = &'a Pin>, library: &LibSymbol) -> Vec<ForeignText> {
    let names_outside = name_offset(library) == 0 && !library.pin_names_hidden;
    pins.filter(|pin| !pin.hidden && !library.pin_numbers_hidden && !pin.number.is_empty())
        .map(|pin| {
            let height = pin.number_size.unwrap_or(STANDARD_TEXT);
            let lead = lead(pin);
            let across = lead.y == 0;
            let below = names_outside && !pin.name.trim().is_empty();
            let gap = if below { PIN_TEXT_GAP } else { -PIN_TEXT_GAP };
            let middle = ForeignPoint::new(pin.at.x + lead.x / 2, pin.at.y + lead.y / 2);
            ForeignText {
                position: if across {
                    ForeignPoint::new(middle.x, middle.y + gap)
                } else {
                    ForeignPoint::new(middle.x + gap, middle.y)
                },
                kind: ForeignTextKind::Comment,
                text: pin.number.clone(),
                line: 0,
                lettering: ForeignLettering {
                    size_percent: size_percent(height),
                    justification: (
                        TextEdge::Center,
                        if below {
                            TextEdge::Start
                        } else {
                            TextEdge::End
                        },
                    ),
                    by_first_line: false,
                    upward: !across,
                },
            }
        })
        .collect()
}

/// Adds `pins` with their numbers to a definition. Until the part's
/// simulation fields say otherwise, its pins take their numbers' order.
pub(super) fn add_pins(
    definition: &mut ForeignSymbolDefinition,
    pins: &[Pin],
    library: &LibSymbol,
) {
    definition.texts.extend(pin_numbers(pins.iter(), library));
    let drawn = pins.iter().map(|pin| foreign_pin(pin, library));
    definition.pins.extend(drawn);
    let pins = &mut definition.pins;
    let mut order = (0..pins.len()).collect::<Vec<_>>();
    order.sort_by(|&a, &b| pin_number_order(&pins[a].number, &pins[b].number));
    for (place, index) in order.into_iter().enumerate() {
        pins[index].spice_order = place + 1;
    }
}

fn foreign_pin(pin: &Pin, library: &LibSymbol) -> ForeignPin {
    let lead = lead(pin);
    let offset = name_offset(library);
    // Inside the body a name starts this far from the tip, reading up a
    // lead that runs up and down (`SCH_PIN::PlotPinTexts`): down into the
    // body from a pin at the top, up into it from one at the bottom.
    // Outside, it stands over the lead's middle, or beside it reading up.
    let (name_offset, name_at) = if offset > 0 && lead.y != 0 {
        let inward = ForeignPoint::new(0, lead.y.signum());
        let anchor = ForeignPoint::new(0, inward.y * (pin.length + offset));
        (None, Some((anchor, inward)))
    } else if offset > 0 {
        (Some(pin.length + offset), None)
    } else {
        let middle = ForeignPoint::new(lead.x / 2, lead.y / 2);
        let off = if lead.y == 0 {
            ForeignPoint::new(0, -1)
        } else {
            ForeignPoint::new(-1, 0)
        };
        let gap = ForeignPoint::new(off.x * PIN_TEXT_GAP, off.y * PIN_TEXT_GAP);
        (None, Some((middle.offset(gap), off)))
    };
    let electrical = match pin.electrical {
        PinType::PowerIn | PinType::PowerOut => Some(SymbolElectricalType::Power),
        PinType::Passive => Some(SymbolElectricalType::Passive),
        _ => None,
    };
    let name = if pin.name.trim().is_empty() {
        pin.number.clone()
    } else {
        pin.name.clone()
    };
    ForeignPin {
        name,
        spice_order: 0,
        position: pin.at,
        default_net: None,
        name_hidden: pin.hidden || library.pin_names_hidden || pin.name.trim().is_empty(),
        name_offset,
        name_at,
        name_upward: lead.y != 0,
        name_size_percent: Some(size_percent(pin.name_size.unwrap_or(STANDARD_TEXT))),
        lead: Some(lead),
        decoration: match pin.shape {
            PinShape::Inverted | PinShape::InputLow | PinShape::OutputLow => {
                SymbolPinStyle::Inverted
            }
            PinShape::Clock | PinShape::EdgeClockHigh => SymbolPinStyle::Clock,
            PinShape::InvertedClock | PinShape::ClockLow => SymbolPinStyle::InvertedClock,
            PinShape::Line | PinShape::NonLogic => SymbolPinStyle::Plain,
        },
        number: pin.number.clone(),
        number_hidden: pin.hidden || library.pin_numbers_hidden,
        electrical,
    }
}

/// Where KiCad stands a text box's text: in from the edges its
/// justification names by the box's margins, or on the box's middle
/// (`SCH_TEXTBOX::GetDrawPos`).
fn text_box_point(boxed: &TextBox) -> ForeignPoint {
    let [left, top, right, bottom] = boxed.margins;
    let corner = boxed.at.offset(boxed.size);
    let (x0, x1) = (boxed.at.x.min(corner.x), boxed.at.x.max(corner.x));
    let (y0, y1) = (boxed.at.y.min(corner.y), boxed.at.y.max(corner.y));
    let (across, down) = (boxed.effects.across, boxed.effects.down);
    // A box turned a quarter reads up its left edge.
    if boxed.angle.rem_euclid(180) == 90 {
        let y = match across {
            Across::Left => y1 - bottom,
            Across::Center => (y0 + y1) / 2,
            Across::Right => y0 + top,
        };
        let x = match down {
            Down::Top => x0 + left,
            Down::Center => (x0 + x1) / 2,
            Down::Bottom => x1 - right,
        };
        return ForeignPoint::new(x, y);
    }
    let x = match across {
        Across::Left => x0 + left,
        Across::Center => (x0 + x1) / 2,
        Across::Right => x1 - right,
    };
    let y = match down {
        Down::Top => y0 + top,
        Down::Center => (y0 + y1) / 2,
        Down::Bottom => y1 - bottom,
    };
    ForeignPoint::new(x, y)
}

/// Whether a field is the part's reference or value, which every part
/// letters as its name and value.
fn names_the_part(field: &str) -> bool {
    field.eq_ignore_ascii_case("Reference") || field.eq_ignore_ascii_case("Value")
}

/// The fields a placed symbol hides that RSpice keeps nowhere: any but its
/// reference, value and simulation fields, when they say anything. A field
/// still named `Fieldname` and lettered `Value`, as an added field starts,
/// says nothing anyone set.
fn dropped_fields(symbol: &Symbol) -> impl Iterator<Item = &str> {
    symbol
        .properties
        .iter()
        .filter(|field| {
            let value = field.value.trim();
            field.effects.hidden
                && !names_the_part(&field.name)
                && !field.name.to_ascii_lowercase().starts_with("sim.")
                && !field.name.eq_ignore_ascii_case("Spice_Model")
                && !field.name.eq_ignore_ascii_case("Spice_Primitive")
                && !value.is_empty()
                && value != "~"
                && (field.name != "Fieldname" || value != "Value")
        })
        .map(|field| field.name.as_str())
}

/// Resolves `${FIELD}` in a field's text from the symbol's fields, as KiCad
/// letters `${SIM.PARAMS}` or `${REFERENCE}`; an unknown name stays as
/// written.
pub(super) fn expand_fields(text: &str, fields: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut rest = text;
    // Each field is expanded once, so a field naming itself ends.
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match fields
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
        {
            Some((_, value)) if !value.contains("${") => out.push_str(value),
            _ => out.push_str(&rest[start..start + 3 + end]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn attribute<'a>(attributes: &'a [ForeignAttribute], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|attribute| attribute.name.eq_ignore_ascii_case(name))
        .map(|attribute| attribute.value.as_str())
}

fn style(stroke: Stroke, fill: Fill) -> ForeignStyle {
    ForeignStyle {
        width: stroke.width,
        dash: match stroke.dash {
            Dash::Default | Dash::Solid => SymbolDash::Solid,
            Dash::Dash | Dash::DashDot | Dash::DashDotDot => SymbolDash::Dashed,
            Dash::Dot => SymbolDash::Dotted,
        },
        fill: match fill {
            Fill::None => SymbolFill::None,
            Fill::Outline => SymbolFill::Solid,
            Fill::Background | Fill::Color | Fill::Hatch => SymbolFill::Background,
        },
    }
}

/// A drawn shape in the shared record set; texts are not shapes.
pub(super) fn foreign_shape(graphic: &Graphic) -> Option<ForeignShape> {
    Some(match graphic {
        Graphic::Polyline {
            points,
            stroke,
            fill,
        } => ForeignShape::Polyline(points.clone(), style(*stroke, *fill)),
        Graphic::Rectangle {
            start,
            end,
            stroke,
            fill,
        } => ForeignShape::Rectangle(*start, *end, style(*stroke, *fill)),
        Graphic::Circle {
            center,
            radius,
            stroke,
            fill,
        } => ForeignShape::Ellipse(
            ForeignPoint::new(center.x - radius, center.y - radius),
            ForeignPoint::new(center.x + radius, center.y + radius),
            style(*stroke, *fill),
        ),
        Graphic::Arc {
            start,
            mid,
            end,
            stroke,
            fill,
        } => arc(*start, *mid, *end, style(*stroke, *fill)),
        Graphic::Bezier {
            points,
            stroke,
            fill,
        } => ForeignShape::Polyline(flattened(points), style(*stroke, *fill)),
        Graphic::Text(_) | Graphic::TextBox(_) => return None,
    })
}

/// The arc from `start` through `mid` to `end`, as the part of its circle
/// that runs counter-clockwise on the page between two rays; three points
/// in a line are the line between the ends.
fn arc(
    start: ForeignPoint,
    mid: ForeignPoint,
    end: ForeignPoint,
    style: ForeignStyle,
) -> ForeignShape {
    let [ax, ay, bx, by, cx, cy] = [start.x, start.y, mid.x, mid.y, end.x, end.y].map(f64::from);
    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1.0 {
        return ForeignShape::Polyline(vec![start, end], style);
    }
    let square = |x: f64, y: f64| x * x + y * y;
    let ux =
        (square(ax, ay) * (by - cy) + square(bx, by) * (cy - ay) + square(cx, cy) * (ay - by)) / d;
    let uy =
        (square(ax, ay) * (cx - bx) + square(bx, by) * (ax - cx) + square(cx, cy) * (bx - ax)) / d;
    let radius = square(ax - ux, ay - uy).sqrt();
    // Angles as the page shows them: y runs down, so counter-clockwise on
    // the page is the angle of the y-negated point.
    let angle = |x: f64, y: f64| (-(y - uy)).atan2(x - ux);
    let turn = |from: f64, to: f64| (to - from).rem_euclid(std::f64::consts::TAU);
    let (from, through, to) = (angle(ax, ay), angle(bx, by), angle(cx, cy));
    let counter_clockwise = turn(from, through) <= turn(from, to);
    let corner = |sign: f64| {
        ForeignPoint::new(
            (ux + sign * radius).round() as i32,
            (uy + sign * radius).round() as i32,
        )
    };
    let (first, second) = if counter_clockwise {
        (start, end)
    } else {
        (end, start)
    };
    ForeignShape::Arc([corner(-1.0), corner(1.0), first, second], style)
}

/// A cubic Bézier as the polyline that follows it.
fn flattened(points: &[ForeignPoint; 4]) -> Vec<ForeignPoint> {
    let [p0, p1, p2, p3] = points.map(|point| [f64::from(point.x), f64::from(point.y)]);
    let length = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let span = length(p0, p1) + length(p1, p2) + length(p2, p3);
    let pieces = ((span / BEZIER_STEP).ceil() as usize).clamp(BEZIER_PIECES.0, BEZIER_PIECES.1);
    let mut line = (0..=pieces)
        .map(|index| {
            let t = index as f64 / pieces as f64;
            let u = 1.0 - t;
            let weights = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let at = |axis: usize| {
                weights[0] * p0[axis]
                    + weights[1] * p1[axis]
                    + weights[2] * p2[axis]
                    + weights[3] * p3[axis]
            };
            ForeignPoint::new(at(0).round() as i32, at(1).round() as i32)
        })
        .collect::<Vec<_>>();
    line.dedup();
    line
}
