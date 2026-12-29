//! A part KiCad draws in units, read as the one part its netlist writes.
//!
//! A designator is one line of KiCad's netlist with the pins of every unit,
//! wherever they stand. Here the placed unit with the lowest number carries
//! the part. The other units of its sheet are its own artwork, each pin where
//! the drawing has it. A unit on another sheet is artwork of that sheet: a
//! global name joins each of its nets to the part, which shows those pins in
//! a box of their own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rspice_design_model::Point;
use rspice_design_model::symbol_pin::SymbolPinStyle;

use super::drawing::{
    add_pins, beside_lead, field_text, foreign_symbol, lead, orientation, own_net,
    pin_number_order, size_percent, unapply,
};
use super::{Effects, KicadSchematic, LibSymbol, Pin, Symbol, read_kicad_schematic};
use crate::foreign_schematic::functional::SourceNets;
use crate::foreign_schematic::{
    ForeignFlag, ForeignFlagKind, ForeignLabelShape, ForeignLettering, ForeignOrientation,
    ForeignPin, ForeignPoint, ForeignSchematic, ForeignShape, ForeignStyle, ForeignSymbol,
    ForeignSymbolDefinition, ForeignText, ForeignTextKind,
};
use crate::schematic::label_layout::TextEdge;

/// KiCad's grid for parts, 100 mil.
const STEP: i32 = 25_400;
/// About how wide one letter of KiCad's standard text stands, 40 mil.
const LETTER: i32 = 10_160;
/// The radius of the circle that marks an inverted pin, 25 mil.
const INVERSION: i32 = 6_350;

/// A unit in the frame of the symbol that carries its part.
pub(super) struct UnitPlace {
    pub unit: u32,
    pub body_style: u32,
    /// The pins that every unit draws and another place shows, by number.
    pub shown_elsewhere: BTreeSet<String>,
    from: (ForeignPoint, ForeignOrientation),
    to: (ForeignPoint, ForeignOrientation),
}

impl UnitPlace {
    /// `unit`, as `symbol` places it, drawn in the frame of `carrier`.
    fn new(symbol: &Symbol, unit: u32, carrier: &Symbol) -> Self {
        let frame = |symbol: &Symbol| (symbol.at, orientation(symbol.angle, symbol.mirror));
        Self {
            unit,
            body_style: symbol.body_style,
            shown_elsewhere: BTreeSet::new(),
            from: frame(symbol),
            to: frame(carrier),
        }
    }

    pub fn holds(&self, unit: u32, body_style: u32) -> bool {
        (unit == 0 || unit == self.unit) && (body_style == 0 || body_style == self.body_style)
    }

    pub fn at(&self, point: ForeignPoint) -> ForeignPoint {
        within(self.to, self.on_sheet(point))
    }

    fn on_sheet(&self, point: ForeignPoint) -> ForeignPoint {
        self.from.0.offset(self.from.1.apply(point))
    }

    /// Whether the unit is turned over against its carrier.
    pub fn flipped(&self) -> bool {
        self.from.1.mirrored != self.to.1.mirrored
    }

    pub fn pin(&self, pin: &Pin) -> Pin {
        let run = match pin.angle.rem_euclid(360) {
            90 => ForeignPoint::new(0, -1),
            180 => ForeignPoint::new(-1, 0),
            270 => ForeignPoint::new(0, 1),
            _ => ForeignPoint::new(1, 0),
        };
        Pin {
            at: self.at(pin.at),
            angle: angle(unapply(self.to.1, self.from.1.apply(run))),
            ..pin.clone()
        }
    }
}

/// The way `run` points, in KiCad's degrees counter-clockwise.
fn angle(run: ForeignPoint) -> i32 {
    match (run.x.signum(), run.y.signum()) {
        (_, -1) => 90,
        (-1, _) => 180,
        (_, 1) => 270,
        _ => 0,
    }
}

/// The point of the sheet `sheet` in the frame of a symbol.
fn within((at, turn): (ForeignPoint, ForeignOrientation), sheet: ForeignPoint) -> ForeignPoint {
    unapply(turn, ForeignPoint::new(sheet.x - at.x, sheet.y - at.y))
}

/// The letters KiCad gives the `unit`th unit: A to Z, then AA.
fn letters(unit: u32) -> String {
    let mut rest = unit;
    let mut letters = String::new();
    while rest > 0 {
        rest -= 1;
        letters.insert(0, char::from(b'A' + (rest % 26) as u8));
        rest /= 26;
    }
    letters
}

fn counted(noun: &str, names: &[String]) -> String {
    let (last, first) = names.split_last().expect("something is named");
    if first.is_empty() {
        format!("{noun} {last}")
    } else {
        format!("{noun}s {} and {last}", first.join(", "))
    }
}

/// One placed unit of a part that has several.
#[derive(Clone)]
struct Unit {
    reference: String,
    unit: u32,
    /// Its symbol's place among the sheet's.
    symbol: usize,
}

/// The placed units, on the sheet at `path`, of the parts that have several,
/// by part: the designator and the library symbol.
fn units_on(sheet: &KicadSchematic, path: &str) -> Vec<((String, String), Unit)> {
    let parts = sheet.symbols.iter().enumerate();
    parts
        .filter_map(|(index, symbol)| {
            let library = sheet.inherited(sheet.lib_symbol(symbol.library_symbol())?);
            let several = library.units.iter().any(|unit| unit.unit > 1);
            if library.power.is_some() || !several {
                return None;
            }
            let (reference, unit) = symbol.placed_at(path);
            // One KiCad has not numbered yet belongs to no other.
            if reference.is_empty() || reference.ends_with('?') {
                return None;
            }
            let part = (
                reference.to_ascii_uppercase(),
                symbol.library_symbol().to_owned(),
            );
            let unit = Unit {
                reference: reference.to_owned(),
                unit,
                symbol: index,
            };
            Some((part, unit))
        })
        .collect()
}

/// What a sheet's own drawing does not say of the parts it draws units of.
#[derive(Default)]
pub(super) struct Elsewhere {
    /// The symbols, by place, whose part another sheet carries.
    drawn: BTreeSet<usize>,
    /// The pins on other sheets of the part a symbol carries.
    pins: BTreeMap<usize, Vec<AwayPin>>,
    /// Names given to nets that reach a part on another sheet.
    pub flags: Vec<ForeignFlag>,
    /// The sheet's own names that such a net keeps, made global.
    shared: BTreeSet<String>,
    pub notices: Vec<String>,
}

/// A pin of a unit on another sheet, and the net it joins; `None` when
/// nothing reaches it, `closed` when the sheet marks that as meant.
struct AwayPin {
    number: String,
    net: Option<String>,
    closed: bool,
}

/// The two corners of the room something takes on a sheet.
type Area = (ForeignPoint, ForeignPoint);

impl Elsewhere {
    /// The sheet's label `flag`, global when a part on another sheet is on
    /// its net.
    pub fn label(&self, mut flag: ForeignFlag) -> ForeignFlag {
        if self.shared.contains(&flag.name) {
            flag.kind = GLOBAL;
            flag.port = None;
        }
        flag
    }
}

const GLOBAL: ForeignFlagKind = ForeignFlagKind::Global {
    shape: ForeignLabelShape::Passive,
};

/// KiCad's standard text, level, standing on its point by the edge across
/// and the edge down of `justification`.
fn standard_text(justification: (TextEdge, TextEdge)) -> ForeignLettering {
    ForeignLettering {
        size_percent: size_percent(Effects::default().size.0),
        justification,
        by_first_line: false,
        upward: false,
    }
}

/// How a sheet draws a placed symbol.
pub(super) enum Role {
    /// A part by itself, or the unit that carries one, with the other units
    /// the sheet draws of it.
    Part(Vec<(usize, u32)>),
    /// A unit another symbol of the sheet carries.
    Carried,
    /// A unit whose part stands on another sheet.
    Artwork,
}

/// The role of every symbol of the sheet at `path`, and what to say of parts
/// whose units disagree.
pub(super) fn roles(
    sheet: &KicadSchematic,
    path: &str,
    elsewhere: &Elsewhere,
) -> (Vec<Role>, Vec<String>) {
    let mut roles = (0..sheet.symbols.len())
        .map(|index| {
            if elsewhere.drawn.contains(&index) {
                Role::Artwork
            } else {
                Role::Part(Vec::new())
            }
        })
        .collect::<Vec<_>>();
    let mut parts = BTreeMap::<_, Vec<Unit>>::new();
    for (part, unit) in units_on(sheet, path) {
        if !elsewhere.drawn.contains(&unit.symbol) {
            parts.entry(part).or_default().push(unit);
        }
    }
    let mut notices = Vec::new();
    for mut units in parts.into_values() {
        // A unit drawn twice is KiCad's own error; the second stays a part.
        units.sort_by_key(|unit| unit.unit);
        units.dedup_by_key(|unit| unit.unit);
        let (first, others) = units.split_first().expect("a part has a unit");
        let model = |unit: &Unit| model_fields(&sheet.symbols[unit.symbol]);
        if others.iter().any(|unit| model(unit) != model(first)) {
            notices.push(disagreement(first));
        }
        for unit in others {
            roles[unit.symbol] = Role::Carried;
        }
        roles[first.symbol] =
            Role::Part(others.iter().map(|unit| (unit.symbol, unit.unit)).collect());
    }
    (roles, notices)
}

fn disagreement(first: &Unit) -> String {
    format!(
        "{}: its units state different values or models. The import reads those of unit {}.",
        first.reference,
        letters(first.unit)
    )
}

/// What a placed symbol says of the model its part runs.
fn model_fields(symbol: &Symbol) -> Vec<(String, &str)> {
    let mut fields = symbol
        .properties
        .iter()
        .map(|field| (field.name.to_ascii_lowercase(), field.value.trim()))
        .filter(|(name, value)| {
            (name == "value" || name.starts_with("sim.") || name.starts_with("spice_"))
                && !value.is_empty()
        })
        .collect::<Vec<_>>();
    fields.sort();
    fields
}

/// The pins `library` draws in every unit of `symbol`, a pin of a unit of its
/// own left out.
fn shared_pins<'a>(library: &'a LibSymbol, symbol: &Symbol) -> impl Iterator<Item = &'a Pin> {
    let style = symbol.body_style;
    (library.units.iter())
        .filter(move |unit| unit.unit == 0 && (unit.body_style == 0 || unit.body_style == style))
        .flat_map(|unit| &unit.pins)
}

/// Gives each pin that every unit draws to one of `places`: the first where
/// something reaches it, else the first. The numbers of those that something
/// reaches at another place as well.
fn share_pins(
    sheet: &KicadSchematic,
    path: &str,
    pins: &[&Pin],
    places: &mut [UnitPlace],
) -> Vec<String> {
    let point = |at: ForeignPoint| Point::new(at.x, at.y);
    let wires = sheet.wires.iter().map(|(a, b)| (point(*a), point(*b)));
    let labels = sheet.labels.iter().map(|label| (point(label.at), ""));
    let nets = SourceNets::new(&wires.collect::<Vec<_>>(), &labels.collect::<Vec<_>>());
    let tips = (sheet.symbols.iter())
        .filter_map(|symbol| {
            let library = sheet.inherited(sheet.lib_symbol(symbol.library_symbol())?);
            let place = UnitPlace::new(symbol, symbol.placed_at(path).1, symbol);
            let units = library.units.iter();
            let drawn = units.filter(|unit| place.holds(unit.unit, unit.body_style));
            let pins = drawn.flat_map(|unit| &unit.pins);
            Some(pins.map(|pin| place.on_sheet(pin.at)).collect::<Vec<_>>())
        })
        .flatten()
        .collect::<Vec<_>>();
    let reached = |at: ForeignPoint| {
        nets.net(point(at)).is_some() || tips.iter().filter(|tip| **tip == at).count() > 1
    };
    let mut twice = Vec::new();
    for pin in pins {
        let mut held = (0..places.len()).filter(|place| reached(places[*place].on_sheet(pin.at)));
        let shown = held.next().unwrap_or(0);
        if held.next().is_some() {
            twice.push(pin.number.clone());
        }
        for (_, place) in (places.iter_mut().enumerate()).filter(|(index, _)| *index != shown) {
            place.shown_elsewhere.insert(pin.number.clone());
        }
    }
    twice
}

/// A pin the box beside a part shows: `net` is the name it joins its net
/// by, and `closed` marks one that is meant to join nothing.
struct BoxedPin<'a> {
    unit: u32,
    pin: &'a Pin,
    net: Option<&'a str>,
    closed: bool,
}

/// The part that the symbol at `index` carries, with the pins of all its
/// units: those of `others` where the sheet draws them, the rest in a box
/// beside it. A pin of a unit on another sheet joins its net there by name;
/// one of a unit the design draws nowhere is marked unconnected. The marks,
/// the names and what the import says of the part go into `drawing` and
/// `notices`.
pub(super) fn part(
    sheet: &KicadSchematic,
    path: &str,
    index: usize,
    library: &LibSymbol,
    others: &[(usize, u32)],
    elsewhere: &Elsewhere,
    (drawing, notices): (&mut ForeignSchematic, &mut Vec<String>),
) -> ForeignSymbol {
    let carrier = &sheet.symbols[index];
    let (reference, unit) = carrier.placed_at(path);
    let mut places = vec![UnitPlace::new(carrier, unit, carrier)];
    places.extend(
        others
            .iter()
            .map(|(symbol, unit)| UnitPlace::new(&sheet.symbols[*symbol], *unit, carrier)),
    );
    let shared = shared_pins(library, carrier).collect::<Vec<_>>();
    if !others.is_empty() && !shared.is_empty() {
        let mut twice = share_pins(sheet, path, &shared, &mut places);
        if !twice.is_empty() {
            twice.sort_by(|a, b| pin_number_order(a, b));
            notices.push(format!(
                "{reference}: every unit draws {}, and more than one of them has a connection there. The import joins only that of the first.",
                counted("pin", &twice)
            ));
        }
    }
    let mut placed = foreign_symbol(carrier, library, path, &places);
    let frame = (placed.position, placed.orientation);
    for (symbol, unit) in others {
        let symbol = &sheet.symbols[*symbol];
        if let Some(name) = symbol
            .property("Reference")
            .filter(|field| !field.effects.hidden)
            && let Some(definition) = placed.embedded.as_mut()
        {
            let text = format!("{{name}}{}", letters(*unit));
            let text = field_text(frame, symbol, name, text);
            definition.texts.push(text);
        }
    }
    let away = elsewhere.pins.get(&index).map_or(&[][..], Vec::as_slice);
    let (mut left_out, mut units_left_out) = (Vec::new(), BTreeSet::new());
    let mut boxed = Vec::new();
    for (unit, pin) in library
        .units
        .iter()
        .filter(|unit| unit.unit > 0 && places.iter().all(|place| place.unit != unit.unit))
        .filter(|unit| unit.body_style == 0 || unit.body_style == carrier.body_style)
        .flat_map(|unit| unit.pins.iter().map(|pin| (unit.unit, pin)))
    {
        let joined = away.iter().find(|away| away.number == pin.number);
        if joined.is_none() {
            left_out.push(pin.number.clone());
            units_left_out.insert(unit);
        }
        boxed.push(BoxedPin {
            unit,
            pin,
            net: joined.and_then(|away| away.net.as_deref()),
            closed: joined.is_none_or(|away| away.closed),
        });
    }
    if boxed.is_empty() {
        return placed;
    }
    if !left_out.is_empty() && !reference.is_empty() {
        left_out.sort_by(|a, b| pin_number_order(a, b));
        let units = units_left_out.into_iter().map(letters).collect::<Vec<_>>();
        notices.push(format!(
            "{reference}: this sheet does not draw {}. A box beside the part shows {}, connected to nothing.",
            counted("unit", &units),
            counted("pin", &left_out)
        ));
    }
    boxed.sort_by(|a, b| {
        (a.unit.cmp(&b.unit)).then_with(|| pin_number_order(&a.pin.number, &b.pin.number))
    });
    let taken = taken(sheet, path);
    let beside = taken[index].map_or(placed.position, |(low, high)| {
        ForeignPoint::new(low.x, high.y)
    });
    let taken = taken.into_iter().flatten().collect::<Vec<_>>();
    if let Some(definition) = placed.embedded.as_mut() {
        box_pins(
            definition,
            frame,
            library,
            (&boxed, beside, &taken),
            drawing,
        );
    }
    placed
}

/// Draws the `boxed` pins on the left edge of a box of their own, on free
/// ground near `beside`, titled with their units. The pins stand two steps
/// apart: the outline of a global label is taller than one.
fn box_pins(
    definition: &mut ForeignSymbolDefinition,
    frame: (ForeignPoint, ForeignOrientation),
    library: &LibSymbol,
    (boxed, beside, taken): (&[BoxedPin<'_>], ForeignPoint, &[Area]),
    drawing: &mut ForeignSchematic,
) {
    let widest = |lengths: &mut dyn Iterator<Item = usize>| {
        lengths.max().unwrap_or_default() as i32 * LETTER
    };
    let names = widest(&mut boxed.iter().map(|pin| pin.pin.name.chars().count()));
    let nets = boxed.iter().filter_map(|pin| pin.net);
    let units = boxed.iter().map(|pin| pin.unit).collect::<BTreeSet<_>>();
    let units = units.into_iter().map(letters).collect::<Vec<_>>();
    let title = counted("Unit", &units);
    let title_width = title.chars().count() as i32 * LETTER;
    // A global label stands in an outline, two letters longer than its name,
    // and a ground reaches two steps out.
    let labels = widest(&mut nets.map(|net| net.chars().count() + 2)).max(2 * STEP);
    let labels = (labels + STEP - 1) / STEP * STEP;
    let body = ForeignPoint::new(
        ((names + STEP) / STEP + 1).max(3) * STEP,
        boxed.len() as i32 * 2 * STEP,
    );
    let whole = ForeignPoint::new(labels + STEP + body.x.max(title_width), body.y + STEP);
    let corner = clear_place(on_grid(beside), whole, taken);
    let tip = on_grid(ForeignPoint::new(corner.x + labels, corner.y + 2 * STEP));
    let edge = ForeignPoint::new(tip.x + STEP, tip.y - STEP);
    definition.shapes.push(ForeignShape::Rectangle(
        within(frame, edge),
        within(frame, edge.offset(body)),
        ForeignStyle::default(),
    ));
    definition.texts.push(ForeignText {
        position: within(frame, ForeignPoint::new(edge.x, edge.y - LETTER / 2)),
        kind: ForeignTextKind::Comment,
        text: title,
        line: 0,
        lettering: standard_text((TextEdge::Start, TextEdge::End)),
    });
    let run = angle(unapply(frame.1, ForeignPoint::new(1, 0)));
    let mut shown = Vec::new();
    for (row, boxed) in (0..).zip(boxed) {
        let at = ForeignPoint::new(tip.x, tip.y + row * 2 * STEP);
        shown.push(Pin {
            at: within(frame, at),
            angle: run,
            length: STEP,
            hidden: false,
            ..boxed.pin.clone()
        });
        if let Some(net) = boxed.net {
            drawing.flags.push(ForeignFlag {
                position: at,
                name: net.to_owned(),
                facing: Some(ForeignPoint::new(-1, 0)),
                kind: GLOBAL,
                lettering: Some(standard_text((TextEdge::Center, TextEdge::Center))),
                ..ForeignFlag::default()
            });
        }
        if boxed.closed {
            drawing.no_connects.push(at);
        }
    }
    add_pins(definition, &shown, library);
}

/// A unit whose part stands on another sheet, as artwork of this one: its
/// body, its pins with their names, and the name KiCad letters at it.
pub(super) fn artwork(
    sheet: &KicadSchematic,
    path: &str,
    index: usize,
    library: &LibSymbol,
) -> (Vec<ForeignShape>, Vec<ForeignText>) {
    let symbol = &sheet.symbols[index];
    let (reference, unit) = symbol.placed_at(path);
    // Drawn as from a carrier that stands level at the sheet's corner, so its
    // own frame is the sheet's.
    let level = Symbol {
        at: ForeignPoint::default(),
        angle: 0,
        mirror: None,
        ..symbol.clone()
    };
    let place = UnitPlace::new(symbol, unit, &level);
    let drawn = foreign_symbol(symbol, library, path, &[place]);
    let definition = drawn.embedded.unwrap_or_default();
    let (mut shapes, mut texts) = (definition.shapes, definition.texts);
    for pin in &definition.pins {
        let (lead, lettered) = pin_artwork(pin);
        shapes.extend(lead);
        texts.extend(lettered);
    }
    if let Some(name) = symbol
        .property("Reference")
        .filter(|field| !field.effects.hidden)
    {
        let text = format!("{reference}{}", letters(unit));
        let frame = (level.at, ForeignOrientation::default());
        texts.push(field_text(frame, symbol, name, text));
    }
    (shapes, texts)
}

/// The lead, the name and the number a pin draws, as KiCad draws them.
pub(super) fn pin_artwork(pin: &ForeignPin) -> (Vec<ForeignShape>, Vec<ForeignText>) {
    let lead = pin.lead.unwrap_or_default();
    let run = ForeignPoint::new(lead.x.signum(), lead.y.signum());
    let inner = pin.position.offset(lead);
    let inverted = matches!(
        pin.decoration,
        SymbolPinStyle::Inverted | SymbolPinStyle::InvertedClock
    );
    let step = |from: ForeignPoint, by: i32| from.offset(ForeignPoint::new(run.x * by, run.y * by));
    let mut shapes = Vec::new();
    if inverted {
        let middle = step(inner, -INVERSION);
        shapes.push(ForeignShape::Line(pin.position, step(middle, -INVERSION)));
        shapes.push(ForeignShape::Ellipse(
            middle.offset(ForeignPoint::new(-INVERSION, -INVERSION)),
            middle.offset(ForeignPoint::new(INVERSION, INVERSION)),
            ForeignStyle::default(),
        ));
    } else if lead != ForeignPoint::default() {
        shapes.push(ForeignShape::Line(pin.position, inner));
    }
    let level = ForeignOrientation::default();
    let texts = [pin_name(pin, level), pin_number(pin, level)];
    (shapes, texts.into_iter().flatten().collect())
}

/// The number a pin letters with its symbol turned `turn`, as a text of the
/// symbol: on the other side of the lead from a name that stands outside the
/// body. `None` where the pin letters none.
pub fn pin_number(pin: &ForeignPin, turn: ForeignOrientation) -> Option<ForeignText> {
    let size_percent = pin.number_size_percent?;
    let lead = pin.lead?;
    let named = pin.name_outside && !pin.name_hidden;
    let (offset, reach) = beside_lead(lead, turn, named);
    let across = if reach.x + reach.y > 0 {
        TextEdge::Start
    } else {
        TextEdge::End
    };
    Some(ForeignText {
        position: pin.position.offset(offset),
        kind: ForeignTextKind::Comment,
        text: pin.number.clone(),
        line: 0,
        lettering: ForeignLettering {
            size_percent,
            upward: lead.y != 0,
            ..standard_text((TextEdge::Center, across))
        },
    })
}

/// The name a pin letters with its symbol turned `turn`, as a text of the
/// symbol; `None` where it letters none.
pub fn pin_name(pin: &ForeignPin, turn: ForeignOrientation) -> Option<ForeignText> {
    let lead = pin.lead.unwrap_or_default();
    let run = ForeignPoint::new(lead.x.signum(), lead.y.signum());
    let edge = |step: i32| match step.signum() {
        1 => TextEdge::Start,
        -1 => TextEdge::End,
        _ => TextEdge::Center,
    };
    let name_at = if pin.name_outside {
        Some(beside_lead(lead, turn, false))
    } else {
        pin.name_at
    };
    let (at, justification) = match (name_at, pin.name_offset) {
        (Some((offset, reach)), _) => (
            pin.position.offset(offset),
            if pin.name_upward {
                (edge(-reach.y), edge(reach.x))
            } else {
                (edge(reach.x), edge(reach.y))
            },
        ),
        (None, Some(offset)) => (
            pin.position
                .offset(ForeignPoint::new(run.x * offset, run.y * offset)),
            (edge(run.x), TextEdge::Center),
        ),
        (None, None) => return None,
    };
    let standard = standard_text(justification);
    (!pin.name_hidden).then(|| ForeignText {
        position: at,
        kind: ForeignTextKind::Comment,
        text: pin.name.clone(),
        line: 0,
        lettering: ForeignLettering {
            upward: pin.name_at.is_some() && pin.name_upward,
            size_percent: pin.name_size_percent.unwrap_or(standard.size_percent),
            ..standard
        },
    })
}

/// The room each symbol of the sheet takes, then every wire, label, text,
/// shown field and child sheet; `None` for a symbol that draws nothing.
fn taken(sheet: &KicadSchematic, path: &str) -> Vec<Option<Area>> {
    let bounds = |points: &mut dyn Iterator<Item = ForeignPoint>| {
        points.map(|point| (point, point)).reduce(|(a, b), (c, _)| {
            (
                ForeignPoint::new(a.x.min(c.x), a.y.min(c.y)),
                ForeignPoint::new(b.x.max(c.x), b.y.max(c.y)),
            )
        })
    };
    let around = |at: ForeignPoint, text: &str| {
        let wide = text.lines().map(|line| line.chars().count()).max();
        let reach = ForeignPoint::new(
            wide.unwrap_or_default() as i32 * LETTER,
            text.lines().count() as i32 * STEP,
        );
        Some((
            ForeignPoint::new(at.x - reach.x, at.y - reach.y),
            at.offset(reach),
        ))
    };
    let mut taken = (0..sheet.symbols.len())
        .map(|index| {
            let symbol = &sheet.symbols[index];
            let library = sheet.inherited(sheet.lib_symbol(symbol.library_symbol())?);
            let (shapes, _) = artwork(sheet, path, index, &library);
            let mut points = shapes.iter().flat_map(ForeignShape::points);
            bounds(&mut points)
        })
        .collect::<Vec<_>>();
    let wires = sheet.wires.iter().chain(&sheet.buses);
    taken.extend(wires.map(|(a, b)| bounds(&mut [*a, *b].into_iter())));
    taken.extend(
        sheet
            .labels
            .iter()
            .map(|label| around(label.at, &label.text)),
    );
    taken.extend(sheet.texts.iter().map(|text| around(text.at, &text.text)));
    // A turned field, or one of a turned symbol, may read upward: it takes
    // its length both ways.
    let fields = (sheet.symbols.iter())
        .flat_map(|symbol| symbol.properties.iter().map(move |field| (symbol, field)))
        .filter(|(_, field)| !field.effects.hidden && !field.value.trim().is_empty());
    taken.extend(fields.map(|(symbol, field)| {
        let (low, high) = around(field.at, &field.value)?;
        if (symbol.angle + field.angle) % 180 == 0 {
            return Some((low, high));
        }
        let long = (high.x - field.at.x).max(high.y - field.at.y);
        Some((
            field.at.offset(ForeignPoint::new(-long, -long)),
            field.at.offset(ForeignPoint::new(long, long)),
        ))
    }));
    taken.extend(
        sheet
            .text_boxes
            .iter()
            .map(|boxed| bounds(&mut [boxed.at, boxed.at.offset(boxed.size)].into_iter())),
    );
    taken.extend(
        sheet
            .sheets
            .iter()
            .map(|child| bounds(&mut [child.at, child.at.offset(child.size)].into_iter())),
    );
    taken
}

fn on_grid(point: ForeignPoint) -> ForeignPoint {
    let step = |value: i32| (value + STEP / 2).div_euclid(STEP) * STEP;
    ForeignPoint::new(step(point.x), step(point.y))
}

/// The corner nearest `from` where a box of `size` stands clear of all that
/// is `taken`.
fn clear_place(from: ForeignPoint, size: ForeignPoint, taken: &[Area]) -> ForeignPoint {
    let clear = |low: ForeignPoint| {
        let high = low.offset(size);
        low.x >= 0
            && low.y >= 0
            && taken.iter().all(|(a, b)| {
                b.x + STEP <= low.x
                    || a.x >= high.x + STEP
                    || b.y + STEP <= low.y
                    || a.y >= high.y + STEP
            })
    };
    let reach = -40..=40;
    let mut steps = reach
        .clone()
        .flat_map(|x| reach.clone().map(move |y| (x, y)))
        .collect::<Vec<(i32, i32)>>();
    steps.sort_by_key(|(x, y)| (x.abs() + y.abs(), -y, -x));
    steps
        .into_iter()
        .map(|(x, y)| from.offset(ForeignPoint::new(x * STEP, y * STEP)))
        .find(|low| clear(*low))
        .unwrap_or_else(|| {
            let under = taken.iter().map(|(_, high)| high.y).max();
            ForeignPoint::new(
                from.x.max(0),
                on_grid(ForeignPoint::new(0, under.unwrap_or_default())).y + 2 * STEP,
            )
        })
}

/// The sheets of a KiCad design, each file read once, with the parts whose
/// units stand on several of them made one.
pub struct KicadDesign {
    files: Vec<(PathBuf, KicadSchematic)>,
    sheets: Vec<PlacedSheet>,
    elsewhere: Vec<Elsewhere>,
}

/// A file as one sheet of the design.
struct PlacedSheet {
    file: usize,
    path: String,
    /// The sheet that places it, and which of its sheet symbols does.
    parent: Option<(usize, usize)>,
}

impl KicadDesign {
    /// The design whose root sheet is the file `top`. `child` finds the file
    /// a sheet's symbol names, and `text` reads a file. A file that cannot be
    /// read is left out here; the import says so when it comes to it.
    pub fn read(
        top: &Path,
        child: impl Fn(&Path, &str) -> Option<PathBuf>,
        text: impl Fn(&Path) -> Option<String>,
    ) -> Self {
        let mut design = Self {
            files: Vec::new(),
            sheets: Vec::new(),
            elsewhere: Vec::new(),
        };
        type Placement = (PathBuf, Option<String>, Option<(usize, usize)>);
        let mut open: Vec<Placement> = vec![(top.to_path_buf(), None, None)];
        while let Some((file, path, parent)) = open.pop() {
            let known = design.files.iter().position(|(known, _)| *known == file);
            let index = match known {
                Some(index) => index,
                None => {
                    let Some(sheet) = text(&file).and_then(|text| read_kicad_schematic(&text).ok())
                    else {
                        continue;
                    };
                    design.files.push((file.clone(), sheet));
                    design.files.len() - 1
                }
            };
            // A sheet that places itself, through others or not, has no end.
            let mut above = parent.map(|(sheet, _)| sheet);
            let mut inside_itself = false;
            while let Some(sheet) = above {
                inside_itself |= design.sheets[sheet].file == index;
                above = design.sheets[sheet].parent.map(|(sheet, _)| sheet);
            }
            if inside_itself {
                continue;
            }
            let path = path.unwrap_or_else(|| format!("/{}", design.files[index].1.uuid));
            let sheet = design.sheets.len();
            open.extend(design.files[index].1.sheets.iter().enumerate().filter_map(
                |(symbol, placed)| {
                    let file = child(&file, &placed.file)?;
                    Some((
                        file,
                        Some(format!("{path}/{}", placed.uuid)),
                        Some((sheet, symbol)),
                    ))
                },
            ));
            design.sheets.push(PlacedSheet {
                file: index,
                path,
                parent,
            });
        }
        design
            .elsewhere
            .resize_with(design.sheets.len(), Elsewhere::default);
        design.join_units();
        design
    }

    /// The drawing of `file` as the sheet at `path` shows it, the root when
    /// that is `None`; `None` when the design has no such sheet.
    pub fn drawing(&self, file: &Path, path: Option<&str>) -> Option<ForeignSchematic> {
        let index = self.sheets.iter().position(|sheet| {
            self.files[sheet.file].0 == file && path.is_none_or(|path| sheet.path == path)
        })?;
        let sheet = &self.sheets[index];
        let drawing = self.files[sheet.file].1.clone();
        Some(drawing.into_foreign_among(&sheet.path, &self.elsewhere[index]))
    }

    fn sheet(&self, index: usize) -> &KicadSchematic {
        &self.files[self.sheets[index].file].1
    }

    /// Joins each part whose units stand on several sheets.
    fn join_units(&mut self) {
        let mut parts = BTreeMap::<_, Vec<(usize, Unit)>>::new();
        for (index, sheet) in self.sheets.iter().enumerate() {
            for (part, unit) in units_on(self.sheet(index), &sheet.path) {
                parts.entry(part).or_default().push((index, unit));
            }
        }
        let split = parts
            .into_values()
            .filter_map(|mut units| {
                units.sort_by_key(|(sheet, unit)| (unit.unit, *sheet));
                units.dedup_by_key(|(_, unit)| unit.unit);
                let home = units[0].0;
                units
                    .iter()
                    .any(|(sheet, _)| *sheet != home)
                    .then_some(units)
            })
            .collect::<Vec<_>>();
        if split.is_empty() {
            return;
        }
        let mut nets = DesignNets::new(self);
        for units in split {
            self.join_part(&units, &mut nets);
        }
    }

    fn join_part(&mut self, units: &[(usize, Unit)], nets: &mut DesignNets) {
        let (home, first) = &units[0];
        let reference = &first.reference;
        let file = |sheet: usize| self.sheets[sheet].file;
        let placed_again = |sheet: usize| {
            let copies = self.sheets.iter().filter(|other| other.file == file(sheet));
            copies.count() > 1
        };
        if units.iter().any(|(sheet, _)| placed_again(*sheet)) {
            self.elsewhere[*home].notices.push(format!(
                "{reference} is drawn in units on sheets that the design places more than once. Its units were not joined: each sheet has a part of its own, with the pins of the units on other sheets connected to nothing."
            ));
            return;
        }
        let model = |sheet: usize, unit: &Unit| {
            model_fields(&self.sheet(sheet).symbols[unit.symbol])
                .into_iter()
                .map(|(name, value)| (name, value.to_owned()))
                .collect::<Vec<_>>()
        };
        let stated = model(*home, first);
        if units
            .iter()
            .any(|(sheet, unit)| model(*sheet, unit) != stated)
        {
            self.elsewhere[*home].notices.push(disagreement(first));
        }
        let mut away = Vec::new();
        let mut told = BTreeMap::<usize, Vec<String>>::new();
        let mut lost = BTreeSet::new();
        for (sheet, unit) in units.iter().filter(|(sheet, _)| sheet != home) {
            told.entry(*sheet).or_default().push(letters(unit.unit));
            self.elsewhere[*sheet].drawn.insert(unit.symbol);
            let drawn = &self.sheet(*sheet).symbols[unit.symbol];
            let library = self
                .sheet(*sheet)
                .lib_symbol(drawn.library_symbol())
                .map(|library| self.sheet(*sheet).inherited(library));
            let turn = orientation(drawn.angle, drawn.mirror);
            let shared = (library.iter()).flat_map(|library| shared_pins(library, drawn));
            lost.extend(
                shared
                    .filter(|pin| nets.sheets[*sheet].reaches(drawn.at.offset(turn.apply(pin.at))))
                    .map(|pin| pin.number.clone()),
            );
            let pins = library
                .iter()
                .flat_map(|library| library.units.iter().map(move |part| (library, part)))
                .filter(|(_, part)| part.unit == unit.unit)
                .filter(|(_, part)| part.body_style == 0 || part.body_style == drawn.body_style)
                .flat_map(|(library, part)| part.pins.iter().map(move |pin| (library, pin)))
                .map(|(library, pin)| {
                    let inward = turn.apply(lead(pin));
                    let tip = PinTip {
                        at: drawn.at.offset(turn.apply(pin.at)),
                        outward: ForeignPoint::new(-inward.x, -inward.y),
                    };
                    (pin.number.clone(), tip, own_net(pin, library))
                })
                .collect::<Vec<_>>();
            for (number, tip, own) in pins {
                let (wanted, at) = (format!("{reference}_{number}"), tip.at);
                let net = match own {
                    // No part stands on that sheet to hold the pin's net.
                    Some(own) => {
                        if nets.sheets[*sheet].reaches(at) {
                            nets.give(*sheet, tip, &own, &mut self.elsewhere);
                        }
                        Some(own)
                    }
                    None => nets.name(*sheet, tip, &wanted, &mut self.elsewhere),
                };
                away.push(AwayPin {
                    net,
                    closed: nets.sheets[*sheet].drawing.no_connects.contains(&at),
                    number,
                });
            }
        }
        let others = told
            .iter()
            .map(|(sheet, units)| {
                let file = &self.files[self.sheets[*sheet].file].0;
                format!(
                    "{} on \u{201c}{}\u{201d}",
                    counted("unit", units),
                    file.file_name().unwrap_or_default().to_string_lossy()
                )
            })
            .collect::<Vec<_>>();
        self.elsewhere[*home].notices.push(format!(
            "{reference} is one part drawn in units on several sheets. This sheet carries it, and global nets join it to {}.",
            others.join(" and to ")
        ));
        if !lost.is_empty() {
            let mut lost = lost.into_iter().collect::<Vec<_>>();
            lost.sort_by(|a, b| pin_number_order(a, b));
            self.elsewhere[*home].notices.push(format!(
                "{reference}: every unit draws {}, and a unit on another sheet has a connection there. The import joins only that of this sheet.",
                counted("pin", &lost)
            ));
        }
        self.elsewhere[*home].pins.insert(first.symbol, away);
    }
}

/// The nets of every sheet, and the names given to those a part on another
/// sheet joins.
struct DesignNets {
    sheets: Vec<SheetNets>,
}

/// The tip of a pin on its sheet, and the way out of what carries the pin.
#[derive(Clone, Copy)]
struct PinTip {
    at: ForeignPoint,
    outward: ForeignPoint,
}

struct SheetNets {
    drawing: ForeignSchematic,
    nets: SourceNets,
    given: Vec<(ForeignPoint, String)>,
    /// The sheet that places this one, and where the pins of its symbol
    /// stand there, by name.
    parent: Option<(usize, Vec<(String, PinTip)>)>,
}

impl SheetNets {
    fn same_net(&self, a: ForeignPoint, b: ForeignPoint) -> bool {
        let net = |at: ForeignPoint| self.nets.net(Point::new(at.x, at.y));
        a == b || net(a).is_some_and(|net_a| net(b) == Some(net_a))
    }

    /// Whether a wire, a label or another pin reaches the pin at `at`.
    fn reaches(&self, at: ForeignPoint) -> bool {
        let pins = self.drawing.symbols.iter().flat_map(|symbol| {
            let definition = symbol.embedded.iter();
            definition
                .flat_map(|definition| &definition.pins)
                .map(|pin| {
                    symbol
                        .position
                        .offset(symbol.orientation.apply(pin.position))
                })
        });
        self.nets.net(Point::new(at.x, at.y)).is_some() || pins.filter(|pin| *pin == at).count() > 1
    }

    fn names(&self, name: &str) -> bool {
        let given = self.given.iter().map(|(_, given)| given);
        self.drawing
            .flags
            .iter()
            .map(|flag| &flag.name)
            .chain(given)
            .any(|known| known.eq_ignore_ascii_case(name))
    }
}

impl DesignNets {
    fn new(design: &KicadDesign) -> Self {
        let point = |at: ForeignPoint| Point::new(at.x, at.y);
        let sheets = design
            .sheets
            .iter()
            .enumerate()
            .map(|(index, sheet)| {
                let drawing = design.sheet(index).clone().into_foreign_at(&sheet.path);
                let wires = drawing
                    .wires
                    .iter()
                    .map(|(a, b)| (point(*a), point(*b)))
                    .collect::<Vec<_>>();
                let flags = drawing
                    .flags
                    .iter()
                    .map(|flag| (point(flag.position), flag.name.as_str()))
                    .collect::<Vec<_>>();
                let nets = SourceNets::new(&wires, &flags);
                let parent = sheet.parent.map(|(parent, symbol)| {
                    let placed = &design.sheet(parent).sheets[symbol];
                    let tip = |at: ForeignPoint| PinTip {
                        at,
                        outward: ForeignPoint::new(if at.x <= placed.at.x { -1 } else { 1 }, 0),
                    };
                    let pins = placed.pins.iter();
                    (
                        parent,
                        pins.map(|pin| (pin.name.clone(), tip(pin.at))).collect(),
                    )
                });
                SheetNets {
                    nets,
                    drawing,
                    given: Vec::new(),
                    parent,
                }
            })
            .collect();
        Self { sheets }
    }

    /// The name by which every sheet reaches the net at the pin on `sheet`:
    /// ground, the net's own global name, or one it is given, `wanted` when
    /// its own is another net's name on another sheet. `None` when nothing
    /// reaches the pin.
    fn name(
        &mut self,
        mut sheet: usize,
        PinTip {
            mut at,
            mut outward,
        }: PinTip,
        wanted: &str,
        elsewhere: &mut [Elsewhere],
    ) -> Option<String> {
        if !self.sheets[sheet].reaches(at) {
            return None;
        }
        loop {
            let here = &self.sheets[sheet];
            if let Some((_, name)) = here
                .given
                .iter()
                .find(|(point, _)| here.same_net(*point, at))
            {
                return Some(name.clone());
            }
            let flags = here
                .drawing
                .flags
                .iter()
                .filter(|flag| here.same_net(flag.position, at))
                .collect::<Vec<_>>();
            if let Some(flag) = flags.iter().find(|flag| flag.is_ground()).or_else(|| {
                flags.iter().find(|flag| {
                    matches!(
                        flag.kind,
                        ForeignFlagKind::Global { .. } | ForeignFlagKind::Power { .. }
                    )
                })
            }) {
                return Some(flag.name.clone());
            }
            // A hierarchical label's net is the net of the sheet's pin.
            let outside = here.parent.as_ref().and_then(|(parent, pins)| {
                let port = flags.iter().find(|flag| flag.port.is_some())?;
                let (_, tip) = pins.iter().find(|(name, _)| *name == port.name)?;
                Some((*parent, *tip))
            });
            if let Some((parent, tip)) = outside {
                (sheet, at, outward) = (parent, tip.at, tip.outward);
                continue;
            }
            let own = flags.first().map(|flag| flag.name.clone()).filter(|name| {
                let mut others = self.sheets.iter().enumerate();
                !others.any(|(other, nets)| other != sheet && nets.names(name))
            });
            let name = match own {
                Some(name) => {
                    elsewhere[sheet].shared.insert(name.clone());
                    name
                }
                None => {
                    let mut name = wanted.to_owned();
                    while self.sheets.iter().any(|nets| nets.names(&name)) {
                        name.push('_');
                    }
                    self.give(sheet, PinTip { at, outward }, &name, elsewhere);
                    return Some(name);
                }
            };
            self.sheets[sheet].given.push((at, name.clone()));
            return Some(name);
        }
    }

    /// Writes the global `name` on the net at the pin on `sheet`.
    fn give(&mut self, sheet: usize, tip: PinTip, name: &str, elsewhere: &mut [Elsewhere]) {
        elsewhere[sheet].flags.push(ForeignFlag {
            position: tip.at,
            name: name.to_owned(),
            facing: Some(tip.outward),
            kind: GLOBAL,
            lettering: Some(standard_text((TextEdge::Center, TextEdge::Center))),
            ..ForeignFlag::default()
        });
        self.sheets[sheet].given.push((tip.at, name.to_owned()));
    }
}
