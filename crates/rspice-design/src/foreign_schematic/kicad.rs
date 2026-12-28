//! KiCad schematics (`.kicad_sch`).
//!
//! A `.kicad_sch` file is one s-expression: `(kicad_sch (version …) …)`. It
//! embeds every symbol it places under `lib_symbols`, so a schematic reads on
//! its own. This module reads the text into records shaped as KiCad states
//! them: lengths in KiCad's internal unit of 100 nm, the y axis pointing down
//! on the sheet, and a library symbol's artwork turned over from KiCad's
//! y-up symbol frame so it reads the same way. An item the reader does not
//! know is skipped and named in [`KicadSchematic::notices`]; malformed text
//! is refused with the line it stands on.

use std::collections::BTreeSet;

use super::{ForeignParseError, ForeignPoint, ForeignSchematic};

pub(super) mod drawing;
#[cfg(test)]
mod import_tests;
mod simulation;
#[cfg(test)]
mod simulation_tests;
#[cfg(test)]
mod tests;
mod units;

pub use units::KicadDesign;
pub(super) use units::{pin_name, pin_number};

/// KiCad's standard text height, 50 mil, as a percent of imported
/// lettering's standard size.
pub(super) fn standard_text_percent() -> u16 {
    drawing::size_percent(12_700)
}

/// Reads a `.kicad_sch` file as a foreign drawing.
pub fn parse_kicad_sch(text: &str) -> Result<ForeignSchematic, ForeignParseError> {
    Ok(read_kicad_schematic(text)?.into_foreign())
}

/// KiCad's internal units in a millimetre: one unit is 100 nm.
pub const UNITS_PER_MM: f64 = 10_000.0;
/// The first file version KiCad 7 writes.
pub const FIRST_KICAD7_VERSION: u32 = 20_230_121;
/// The newest file version this reader was written against.
pub const NEWEST_KNOWN_VERSION: u32 = 20_261_106;
/// How deep the reader follows nested lists before it refuses the file.
const DEEPEST_NESTING: usize = 256;

// ---------------------------------------------------------------------------
// The s-expression tree.

/// One element of a list after its head.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// A bare word or number.
    Atom(String),
    /// A quoted string, its escapes resolved.
    Text(String),
    List(Node),
}

/// A list: its head keyword, what follows it, and the line it opens on.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Node {
    pub head: String,
    pub items: Vec<Item>,
    pub line: usize,
}

impl Node {
    /// The lists inside this one.
    pub fn lists(&self) -> impl Iterator<Item = &Node> {
        self.items.iter().filter_map(|item| match item {
            Item::List(node) => Some(node),
            _ => None,
        })
    }

    /// The first list inside this one headed `head`.
    pub fn child(&self, head: &str) -> Option<&Node> {
        self.lists().find(|node| node.head == head)
    }

    /// Every list inside this one headed `head`.
    pub fn children<'a>(&'a self, head: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.lists().filter(move |node| node.head == head)
    }

    /// The words and strings after the head, lists left out, in order.
    pub fn args(&self) -> impl Iterator<Item = &str> {
        self.items.iter().filter_map(|item| match item {
            Item::Atom(text) | Item::Text(text) => Some(text.as_str()),
            Item::List(_) => None,
        })
    }

    /// The `index`th word or string after the head.
    pub fn arg(&self, index: usize) -> Option<&str> {
        self.args().nth(index)
    }

    /// The `index`th word after the head, read as a number.
    pub fn number(&self, index: usize) -> Option<f64> {
        self.arg(index)?
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
    }

    /// The `index`th word after the head, read as a length in millimetres.
    pub fn length(&self, index: usize) -> Option<i32> {
        units(self.number(index)?)
    }

    /// The text of the child `head`'s first word: `(title "Amp")` gives
    /// `Amp`.
    pub fn child_text(&self, head: &str) -> Option<&str> {
        self.child(head)?.arg(0)
    }

    /// Whether the switch `head` is on: a bare word `head` among the
    /// arguments (KiCad before 2024), or a child `(head)`, `(head yes)`.
    pub fn switch(&self, head: &str) -> bool {
        if self.args().any(|word| word == head) {
            return true;
        }
        self.child(head)
            .is_some_and(|node| !matches!(node.arg(0), Some("no" | "false")))
    }

    /// The point of the child `head`: `(at x y …)`, `(xy x y)`; with
    /// `symbol_frame`, a library symbol's y-up coordinate turned down.
    pub fn point(&self, head: &str, symbol_frame: bool) -> Option<ForeignPoint> {
        self.child(head)?.xy(symbol_frame)
    }

    /// This list's first two numbers as a point.
    pub fn xy(&self, symbol_frame: bool) -> Option<ForeignPoint> {
        let (x, y) = (self.length(0)?, self.length(1)?);
        Some(ForeignPoint::new(x, if symbol_frame { -y } else { y }))
    }

    /// The angle in `(at x y angle)`, in whole degrees counter-clockwise.
    pub fn angle(&self) -> i32 {
        self.child("at")
            .and_then(|at| at.number(2))
            .map_or(0, |angle| angle.round() as i32)
            .rem_euclid(360)
    }
}

/// A length in millimetres as KiCad's internal units, when it is a length a
/// drawing can hold.
pub fn units(millimetres: f64) -> Option<i32> {
    let scaled = (millimetres * UNITS_PER_MM).round();
    (scaled.is_finite() && scaled.abs() <= 1.0e9).then_some(scaled as i32)
}

/// Reads the text of a `.kicad_sch` file into its tree.
pub fn parse_tree(text: &str) -> Result<Node, ForeignParseError> {
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let mut line = 1;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\n' => line += 1,
            c if c.is_whitespace() => {}
            '(' => {
                if root.is_some() {
                    return Err(ForeignParseError::new(
                        line,
                        "text follows the end of the schematic",
                    ));
                }
                if stack.len() >= DEEPEST_NESTING {
                    return Err(ForeignParseError::new(
                        line,
                        "the lists nest deeper than any schematic does",
                    ));
                }
                stack.push(Node {
                    line,
                    ..Node::default()
                });
            }
            ')' => {
                let Some(node) = stack.pop() else {
                    return Err(ForeignParseError::new(line, "a `)` closes nothing"));
                };
                match stack.last_mut() {
                    Some(parent) => parent.items.push(Item::List(node)),
                    None => root = Some(node),
                }
            }
            '"' => {
                let opened = line;
                let mut value = String::new();
                loop {
                    let Some(ch) = chars.next() else {
                        return Err(ForeignParseError::new(
                            opened,
                            "a quoted string is never closed",
                        ));
                    };
                    match ch {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => value.push('\n'),
                            Some('t') => value.push('\t'),
                            Some('r') => value.push('\r'),
                            Some(other @ ('"' | '\\' | '\'')) => value.push(other),
                            Some(other) => {
                                if other == '\n' {
                                    line += 1;
                                }
                                value.push('\\');
                                value.push(other);
                            }
                            None => {
                                return Err(ForeignParseError::new(
                                    opened,
                                    "a quoted string is never closed",
                                ));
                            }
                        },
                        '\n' => {
                            line += 1;
                            value.push('\n');
                        }
                        other => value.push(other),
                    }
                }
                push_word(&mut stack, Item::Text(value), line)?;
            }
            first => {
                let mut word = String::from(first);
                while let Some(&next) = chars.peek() {
                    if next.is_whitespace() || matches!(next, '(' | ')' | '"') {
                        break;
                    }
                    word.push(next);
                    chars.next();
                }
                push_word(&mut stack, Item::Atom(word), line)?;
            }
        }
    }
    if let Some(open) = stack.first() {
        return Err(ForeignParseError::new(
            open.line,
            "a `(` here is never closed",
        ));
    }
    root.ok_or_else(|| ForeignParseError::new(1, "the file holds no schematic"))
}

/// Puts a word into the list being read: its head when it is the first.
fn push_word(stack: &mut [Node], item: Item, line: usize) -> Result<(), ForeignParseError> {
    let Some(node) = stack.last_mut() else {
        return Err(ForeignParseError::new(
            line,
            "text stands outside the schematic's list",
        ));
    };
    match item {
        Item::Atom(word) if node.head.is_empty() && node.items.is_empty() => node.head = word,
        item => node.items.push(item),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The records.

/// How a text's box stands on its point, across.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Across {
    Left,
    #[default]
    Center,
    Right,
}

/// How a text's box stands on its point, down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Down {
    Top,
    #[default]
    Center,
    Bottom,
}

/// How a text is lettered (`effects`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    /// Glyph height and width, in internal units.
    pub size: (i32, i32),
    pub thickness: Option<i32>,
    pub bold: bool,
    pub italic: bool,
    pub across: Across,
    pub down: Down,
    /// The text reads mirrored (a library text drawn from the back).
    pub mirrored: bool,
    pub hidden: bool,
}

impl Default for Effects {
    /// KiCad's standard lettering: 1.27 mm, centred.
    fn default() -> Self {
        Self {
            size: (12_700, 12_700),
            thickness: None,
            bold: false,
            italic: false,
            across: Across::Center,
            down: Down::Center,
            mirrored: false,
            hidden: false,
        }
    }
}

/// A line's dash pattern (`stroke (type …)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dash {
    /// The default for the item: solid everywhere but where a setting says.
    #[default]
    Default,
    Solid,
    Dash,
    Dot,
    DashDot,
    DashDotDot,
}

/// A line's width and pattern; width 0 draws the item's default width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stroke {
    pub width: i32,
    pub dash: Dash,
}

/// How a closed shape's inside is painted (`fill (type …)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fill {
    #[default]
    None,
    /// In the outline's colour.
    Outline,
    /// In the body background colour.
    Background,
    /// In a colour of its own.
    Color,
    /// Hatched.
    Hatch,
}

/// A drawn shape, in a library symbol or on the sheet.
#[derive(Debug, Clone, PartialEq)]
pub enum Graphic {
    Polyline {
        points: Vec<ForeignPoint>,
        stroke: Stroke,
        fill: Fill,
    },
    Rectangle {
        start: ForeignPoint,
        end: ForeignPoint,
        stroke: Stroke,
        fill: Fill,
    },
    Circle {
        center: ForeignPoint,
        radius: i32,
        stroke: Stroke,
        fill: Fill,
    },
    /// The arc from `start` through `mid` to `end`.
    Arc {
        start: ForeignPoint,
        mid: ForeignPoint,
        end: ForeignPoint,
        stroke: Stroke,
        fill: Fill,
    },
    /// A cubic Bézier: start, two control points, end.
    Bezier {
        points: [ForeignPoint; 4],
        stroke: Stroke,
        fill: Fill,
    },
    Text(Text),
    TextBox(TextBox),
}

/// A text placed by itself (`text`).
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub text: String,
    pub at: ForeignPoint,
    /// Degrees counter-clockwise.
    pub angle: i32,
    pub effects: Effects,
    pub exclude_from_sim: bool,
    pub line: usize,
}

/// A text in a box (`text_box`, and a table's `table_cell`).
#[derive(Debug, Clone, PartialEq)]
pub struct TextBox {
    pub text: String,
    /// The box's top-left corner.
    pub at: ForeignPoint,
    pub size: ForeignPoint,
    pub angle: i32,
    pub stroke: Stroke,
    /// The box draws its outline: KiCad strokes none of a negative width.
    pub border: bool,
    /// How far in from its left, top, right and bottom edges the text
    /// stands.
    pub margins: [i32; 4],
    pub fill: Fill,
    pub effects: Effects,
    /// How many columns and rows a table cell spans.
    pub span: (u32, u32),
    pub exclude_from_sim: bool,
    pub line: usize,
}

/// A named field of a symbol or sheet (`property`).
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    pub value: String,
    pub at: ForeignPoint,
    pub angle: i32,
    pub effects: Effects,
    /// The field letters its name before its value.
    pub show_name: bool,
}

/// A pin's electrical type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PinType {
    Input,
    Output,
    Bidirectional,
    TriState,
    #[default]
    Passive,
    Unspecified,
    PowerIn,
    PowerOut,
    OpenCollector,
    OpenEmitter,
    NoConnect,
    Free,
}

/// The mark a pin draws (`line`, `inverted`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PinShape {
    #[default]
    Line,
    Inverted,
    Clock,
    InvertedClock,
    InputLow,
    ClockLow,
    OutputLow,
    EdgeClockHigh,
    NonLogic,
}

/// A pin of a library symbol, in the symbol's frame with y down.
#[derive(Debug, Clone, PartialEq)]
pub struct Pin {
    pub electrical: PinType,
    pub shape: PinShape,
    /// The pin's tip, where a wire attaches.
    pub at: ForeignPoint,
    /// The way the pin runs from its tip into the body, in degrees
    /// counter-clockwise from +x: 0 for a pin on the body's left side.
    pub angle: i32,
    pub length: i32,
    pub hidden: bool,
    pub name: String,
    pub number: String,
    pub name_size: Option<i32>,
    pub number_size: Option<i32>,
}

/// One unit and body style of a library symbol (`symbol "Name_1_1"`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SymbolUnit {
    /// 0 for artwork every unit shares.
    pub unit: u32,
    /// 0 for artwork every body style shares; 1 the normal, 2 De Morgan.
    pub body_style: u32,
    pub graphics: Vec<Graphic>,
    pub pins: Vec<Pin>,
}

/// Whether a library symbol is a power symbol, and how far its net reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerScope {
    Global,
    /// KiCad 9's local power symbol: its net joins this sheet only.
    Local,
}

/// A symbol embedded under `lib_symbols`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LibSymbol {
    /// `library:name` as the schematic writes it.
    pub name: String,
    /// The symbol it inherits its artwork from, by name in the same library.
    pub extends: Option<String>,
    pub power: Option<PowerScope>,
    pub pin_numbers_hidden: bool,
    pub pin_names_hidden: bool,
    /// How far in from the pin's inner end KiCad starts a pin name; 0 puts
    /// names outside the body, over and under the pin.
    pub pin_name_offset: Option<i32>,
    pub exclude_from_sim: bool,
    pub properties: Vec<Property>,
    pub units: Vec<SymbolUnit>,
    pub line: usize,
}

impl LibSymbol {
    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .find(|property| property.name.eq_ignore_ascii_case(name))
    }
}

/// How a placed symbol is mirrored after it is turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirror {
    /// About the x axis: top to bottom.
    X,
    /// About the y axis: left to right.
    Y,
}

/// The designator one hierarchical path gives a placed symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub path: String,
    pub reference: String,
    pub unit: u32,
}

/// A placed symbol (`symbol` outside `lib_symbols`).
#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub lib_id: String,
    /// The embedded symbol's name when it differs from `lib_id`.
    pub lib_name: Option<String>,
    pub at: ForeignPoint,
    /// Degrees counter-clockwise: 0, 90, 180 or 270.
    pub angle: i32,
    pub mirror: Option<Mirror>,
    pub unit: u32,
    pub body_style: u32,
    pub exclude_from_sim: bool,
    pub dnp: bool,
    pub properties: Vec<Property>,
    pub instances: Vec<Instance>,
    pub uuid: String,
    pub line: usize,
}

impl Symbol {
    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .find(|property| property.name.eq_ignore_ascii_case(name))
    }

    /// The designator and the unit of this symbol on the sheet at `path`, or
    /// on the first sheet its file knows when it says nothing of that one.
    pub fn placed_at(&self, path: &str) -> (&str, u32) {
        let instance = self
            .instances
            .iter()
            .find(|instance| instance.path == path)
            .or_else(|| self.instances.first());
        match instance {
            Some(instance) if !instance.reference.is_empty() => {
                (&instance.reference, instance.unit.max(1))
            }
            _ => {
                let field = self.property("Reference");
                (field.map_or("", |field| field.value.trim()), self.unit)
            }
        }
    }

    /// The name of the embedded symbol this one places.
    pub fn library_symbol(&self) -> &str {
        self.lib_name.as_deref().unwrap_or(&self.lib_id)
    }
}

/// The outline a global or hierarchical label, or a sheet pin, draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelShape {
    Input,
    Output,
    Bidirectional,
    TriState,
    #[default]
    Passive,
}

/// What a label is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelKind {
    Local,
    Global(LabelShape),
    Hierarchical(LabelShape),
    /// A net-class flag (`netclass_flag`, once `directive_label`).
    Directive,
}

/// A net label of any kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub kind: LabelKind,
    pub text: String,
    pub at: ForeignPoint,
    pub angle: i32,
    pub effects: Effects,
    pub line: usize,
}

/// A pin on a sheet symbol's edge, joining a hierarchical label inside.
#[derive(Debug, Clone, PartialEq)]
pub struct SheetPin {
    pub name: String,
    pub shape: LabelShape,
    pub at: ForeignPoint,
    pub angle: i32,
    pub effects: Effects,
}

/// A sheet symbol: a box standing for a child schematic file.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    pub at: ForeignPoint,
    pub size: ForeignPoint,
    pub stroke: Stroke,
    pub fill: Fill,
    pub name: String,
    pub file: String,
    pub properties: Vec<Property>,
    pub pins: Vec<SheetPin>,
    pub exclude_from_sim: bool,
    /// The step this sheet adds to the hierarchical path of everything
    /// inside it.
    pub uuid: String,
    pub line: usize,
}

/// A bitmap placed on the sheet.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    /// The image's centre.
    pub at: ForeignPoint,
    pub scale: f64,
    /// The PNG, base64-encoded.
    pub data: String,
    pub line: usize,
}

/// A table of text cells.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub column_count: u32,
    pub column_widths: Vec<i32>,
    pub row_heights: Vec<i32>,
    pub cells: Vec<TextBox>,
    pub line: usize,
}

/// The title block's fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TitleBlock {
    pub title: String,
    pub date: String,
    pub revision: String,
    pub company: String,
    /// Comments by their number, 1 to 9.
    pub comments: Vec<(u32, String)>,
}

/// The paper the schematic is drawn on.
#[derive(Debug, Clone, PartialEq)]
pub struct Paper {
    /// `A4`, `USLetter`, …, or `User` with `size`.
    pub name: String,
    /// The width and height of a `User` sheet, in internal units.
    pub size: Option<ForeignPoint>,
    pub portrait: bool,
}

/// A bus entry: the slanted stub from `at` to `at + size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusEntry {
    pub at: ForeignPoint,
    pub size: ForeignPoint,
}

/// A whole `.kicad_sch` file, as KiCad states it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KicadSchematic {
    pub version: u32,
    pub generator: String,
    /// The file's own identity: the first step of every hierarchical path
    /// when it is the root sheet.
    pub uuid: String,
    pub paper: Option<Paper>,
    pub title_block: Option<TitleBlock>,
    pub lib_symbols: Vec<LibSymbol>,
    pub symbols: Vec<Symbol>,
    pub wires: Vec<(ForeignPoint, ForeignPoint)>,
    pub buses: Vec<(ForeignPoint, ForeignPoint)>,
    pub bus_entries: Vec<BusEntry>,
    /// Junction dots, each with its diameter (0: the default).
    pub junctions: Vec<(ForeignPoint, i32)>,
    pub no_connects: Vec<ForeignPoint>,
    pub labels: Vec<Label>,
    pub sheets: Vec<Sheet>,
    pub texts: Vec<Text>,
    pub text_boxes: Vec<TextBox>,
    /// Lines and shapes drawn on the sheet.
    pub graphics: Vec<Graphic>,
    pub images: Vec<Image>,
    pub tables: Vec<Table>,
    pub rule_areas: usize,
    /// What the reader passed over, for the import report.
    pub notices: Vec<String>,
}

impl KicadSchematic {
    /// The embedded symbol a placed symbol names.
    pub fn lib_symbol(&self, name: &str) -> Option<&LibSymbol> {
        self.lib_symbols.iter().find(|symbol| symbol.name == name)
    }
}

/// Heads the reader knows and has no use for.
const PASSED_OVER: &[&str] = &[
    "uuid",
    "generator_version",
    "embedded_fonts",
    "embedded_files",
    "sheet_instances",
    "bus_alias",
    "group",
    "net_chain",
    "fields_autoplaced",
    "in_bom",
    "on_board",
    "in_pos_files",
    "color",
    "stroke",
    "effects",
    "property",
    "instances",
    "default_instance",
    "custom_property",
    "pin",
    "locked",
    "private",
    "hyperlink",
    "href",
    "do_not_autoplace",
    "show_name",
    "length",
    "shape",
    "duplicate_pin_numbers_are_jumpers",
    "jumper_pin_groups",
    "body_styles",
    "footprints",
    "pin_maps",
    "pin_map_override",
    "symbol_override",
    "variants",
];

/// Reads a `.kicad_sch` file.
pub fn read_kicad_schematic(text: &str) -> Result<KicadSchematic, ForeignParseError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim_start().starts_with("EESchema") {
        return Err(ForeignParseError::new(
            1,
            "this is a KiCad 5 schematic (.sch); open it in KiCad 7 or later and save it as a .kicad_sch file",
        ));
    }
    let root = parse_tree(text)?;
    if root.head != "kicad_sch" {
        return Err(ForeignParseError::new(
            root.line,
            format!("the file holds `{}`, not a KiCad schematic", root.head),
        ));
    }
    let mut reader = Reader::default();
    let mut schematic = KicadSchematic::default();
    let Some(version) = root.child("version").and_then(|node| node.number(0)) else {
        return Err(ForeignParseError::new(
            root.line,
            "the schematic states no file version",
        ));
    };
    schematic.version = version as u32;
    for node in root.lists() {
        match node.head.as_str() {
            "version" => {}
            "generator" => schematic.generator = node.arg(0).unwrap_or_default().to_owned(),
            "uuid" => schematic.uuid = node.arg(0).unwrap_or_default().to_owned(),
            "paper" => schematic.paper = Some(paper(node)),
            "title_block" => schematic.title_block = Some(title_block(node)),
            "lib_symbols" => {
                for symbol in node.children("symbol") {
                    schematic.lib_symbols.push(reader.lib_symbol(symbol));
                }
            }
            "symbol" => {
                if let Some(symbol) = reader.symbol(node) {
                    schematic.symbols.push(symbol);
                }
            }
            "wire" | "bus" => {
                let points = points(node, false);
                let segments = points.windows(2).map(|pair| (pair[0], pair[1]));
                if node.head == "wire" {
                    schematic.wires.extend(segments);
                } else {
                    schematic.buses.extend(segments);
                }
            }
            "bus_entry" => {
                if let (Some(at), Some(size)) = (node.point("at", false), node.point("size", false))
                {
                    schematic.bus_entries.push(BusEntry { at, size });
                }
            }
            "junction" => {
                if let Some(at) = node.point("at", false) {
                    let diameter = node
                        .child("diameter")
                        .and_then(|diameter| diameter.length(0))
                        .unwrap_or(0);
                    schematic.junctions.push((at, diameter));
                }
            }
            "no_connect" => schematic.no_connects.extend(node.point("at", false)),
            "label" | "global_label" | "hierarchical_label" | "netclass_flag"
            | "directive_label" => {
                if let Some(label) = reader.label(node) {
                    schematic.labels.push(label);
                }
            }
            "sheet" => {
                if let Some(sheet) = reader.sheet(node) {
                    schematic.sheets.push(sheet);
                }
            }
            "text" => schematic.texts.extend(reader.text(node, false)),
            "text_box" => schematic.text_boxes.extend(reader.text_box(node, false)),
            "polyline" | "rectangle" | "circle" | "arc" | "bezier" | "ellipse" | "ellipse_arc" => {
                schematic.graphics.extend(reader.graphic(node, false));
            }
            "image" => schematic.images.extend(image(node)),
            "table" => schematic.tables.push(reader.table(node)),
            "rule_area" => schematic.rule_areas += 1,
            "symbol_instances" => reader.legacy_instances(node),
            head if PASSED_OVER.contains(&head) => {}
            head => reader.skip("", head),
        }
    }
    // KiCad 6 kept each symbol's designators in one list at the file's end.
    for symbol in &mut schematic.symbols {
        if symbol.instances.is_empty()
            && let Some((_, instance)) = reader
                .legacy
                .iter()
                .find(|(path, _)| !symbol.uuid.is_empty() && path.ends_with(&symbol.uuid))
        {
            symbol.instances.push(instance.clone());
        }
    }
    schematic.notices = reader.notices(schematic.version);
    Ok(schematic)
}

#[derive(Default)]
struct Reader {
    /// `context head` pairs passed over, for one notice.
    skipped: BTreeSet<String>,
    /// KiCad 6's `symbol_instances`: path and designator.
    legacy: Vec<(String, Instance)>,
    /// Items left out for a reason of their own.
    remarks: Vec<String>,
}

impl Reader {
    fn skip(&mut self, context: &str, head: &str) {
        let name = if context.is_empty() {
            format!("`{head}`")
        } else {
            format!("`{head}` in a {context}")
        };
        self.skipped.insert(name);
    }

    fn notices(&mut self, version: u32) -> Vec<String> {
        let mut notices = Vec::new();
        if version < FIRST_KICAD7_VERSION {
            notices.push(format!(
                "The schematic was saved by a KiCad older than 7 (file version {version}); RSpice reads KiCad 7 and later, so some of it may not come across."
            ));
        } else if version > NEWEST_KNOWN_VERSION {
            notices.push(format!(
                "The schematic was saved by a KiCad newer than RSpice knows (file version {version}); anything RSpice does not recognise is skipped."
            ));
        }
        notices.append(&mut self.remarks);
        if !self.skipped.is_empty() {
            let names = std::mem::take(&mut self.skipped)
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            notices.push(format!(
                "KiCad items RSpice does not read were skipped: {names}."
            ));
        }
        notices
    }

    fn legacy_instances(&mut self, node: &Node) {
        for path in node.children("path") {
            let reference = path.child_text("reference").unwrap_or_default();
            let unit = path
                .child("unit")
                .and_then(|unit| unit.number(0))
                .map_or(1, |unit| unit as u32);
            let full = path.arg(0).unwrap_or_default().to_owned();
            self.legacy.push((
                full.clone(),
                Instance {
                    path: full,
                    reference: reference.to_owned(),
                    unit,
                },
            ));
        }
    }

    fn lib_symbol(&mut self, node: &Node) -> LibSymbol {
        let name = node.arg(0).unwrap_or_default().to_owned();
        let mut symbol = LibSymbol {
            name,
            line: node.line,
            ..LibSymbol::default()
        };
        for child in node.lists() {
            match child.head.as_str() {
                "extends" => symbol.extends = child.arg(0).map(str::to_owned),
                "power" => {
                    symbol.power = Some(if child.arg(0) == Some("local") {
                        PowerScope::Local
                    } else {
                        PowerScope::Global
                    });
                }
                "pin_numbers" => symbol.pin_numbers_hidden = child.switch("hide"),
                "pin_names" => {
                    symbol.pin_names_hidden = child.switch("hide");
                    symbol.pin_name_offset = child.child("offset").and_then(|node| node.length(0));
                }
                "exclude_from_sim" => symbol.exclude_from_sim = yes(child),
                "property" => symbol.properties.extend(property(child, true)),
                "symbol" => symbol.units.push(self.symbol_unit(child)),
                // A symbol of one unit may state its artwork and pins
                // directly (KiCad 6 and some generators).
                "polyline" | "rectangle" | "circle" | "arc" | "bezier" | "text" | "text_box"
                | "pin" | "ellipse" | "ellipse_arc" => {
                    if symbol.units.is_empty() {
                        symbol.units.push(SymbolUnit::default());
                    }
                    let unit = self.symbol_unit_item(child);
                    if let Some(first) = symbol.units.first_mut() {
                        first.graphics.extend(unit.graphics);
                        first.pins.extend(unit.pins);
                    }
                }
                "unit_name" => {}
                head if PASSED_OVER.contains(&head) => {}
                head => self.skip("library symbol", head),
            }
        }
        symbol
    }

    /// A one-item unit for an item a symbol states outside any unit.
    fn symbol_unit_item(&mut self, child: &Node) -> SymbolUnit {
        let mut unit = SymbolUnit::default();
        self.symbol_unit_child(child, &mut unit);
        unit
    }

    fn symbol_unit(&mut self, node: &Node) -> SymbolUnit {
        // `Name_1_2`: unit 1, body style 2.
        let name = node.arg(0).unwrap_or_default();
        let mut numbers = name.rsplit('_');
        let body_style = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(1);
        let unit_number = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(1);
        let mut unit = SymbolUnit {
            unit: unit_number,
            body_style,
            ..SymbolUnit::default()
        };
        for child in node.lists() {
            self.symbol_unit_child(child, &mut unit);
        }
        unit
    }

    fn symbol_unit_child(&mut self, child: &Node, unit: &mut SymbolUnit) {
        match child.head.as_str() {
            "pin" => unit.pins.extend(pin(child)),
            "unit_name" => {}
            "polyline" | "rectangle" | "circle" | "arc" | "bezier" | "text" | "text_box"
            | "ellipse" | "ellipse_arc" => unit.graphics.extend(self.graphic(child, true)),
            head if PASSED_OVER.contains(&head) => {}
            head => self.skip("symbol unit", head),
        }
    }

    /// A drawn shape or text; `symbol_frame` for one inside a library
    /// symbol, whose y runs up.
    fn graphic(&mut self, node: &Node, symbol_frame: bool) -> Option<Graphic> {
        let stroke = stroke(node);
        let fill = fill(node);
        Some(match node.head.as_str() {
            "polyline" => {
                let points = points(node, symbol_frame);
                if points.len() < 2 {
                    return None;
                }
                Graphic::Polyline {
                    points,
                    stroke,
                    fill,
                }
            }
            "rectangle" => Graphic::Rectangle {
                start: node.point("start", symbol_frame)?,
                end: node.point("end", symbol_frame)?,
                stroke,
                fill,
            },
            "circle" => Graphic::Circle {
                center: node.point("center", symbol_frame)?,
                radius: node.child("radius")?.length(0)?,
                stroke,
                fill,
            },
            "arc" => {
                let (start, end) = (
                    node.point("start", symbol_frame)?,
                    node.point("end", symbol_frame)?,
                );
                let mid = match node.point("mid", symbol_frame) {
                    Some(mid) => mid,
                    None => {
                        self.remarks.push(format!(
                            "An arc on line {} is written in KiCad 6's form, which RSpice does not read; it was left out.",
                            node.line
                        ));
                        return None;
                    }
                };
                Graphic::Arc {
                    start,
                    mid,
                    end,
                    stroke,
                    fill,
                }
            }
            "bezier" => {
                let points = points(node, symbol_frame);
                let [a, b, c, d] = points.as_slice() else {
                    return None;
                };
                Graphic::Bezier {
                    points: [*a, *b, *c, *d],
                    stroke,
                    fill,
                }
            }
            "text" => Graphic::Text(self.text(node, symbol_frame)?),
            "text_box" => Graphic::TextBox(self.text_box(node, symbol_frame)?),
            head => {
                self.skip(if symbol_frame { "symbol" } else { "sheet" }, head);
                return None;
            }
        })
    }

    fn text(&mut self, node: &Node, symbol_frame: bool) -> Option<Text> {
        Some(Text {
            text: shown_text(node.arg(0)?),
            at: node.point("at", symbol_frame)?,
            angle: text_angle(node),
            effects: effects(node),
            exclude_from_sim: node.child("exclude_from_sim").is_some_and(yes),
            line: node.line,
        })
    }

    fn text_box(&mut self, node: &Node, symbol_frame: bool) -> Option<TextBox> {
        // Before 2022-03-28 a text box stated two corners.
        let (at, size) = match (node.point("at", symbol_frame), node.child("size")) {
            (Some(at), Some(size)) => (at, size.xy(false)?),
            _ => {
                let start = node.point("start", symbol_frame)?;
                let end = node.point("end", symbol_frame)?;
                (
                    ForeignPoint::new(start.x.min(end.x), start.y.min(end.y)),
                    ForeignPoint::new((end.x - start.x).abs(), (end.y - start.y).abs()),
                )
            }
        };
        // A library box is stated from its y-up corner; turned down, its
        // stated corner is the bottom-left.
        let at = if symbol_frame {
            ForeignPoint::new(at.x, at.y - size.y)
        } else {
            at
        };
        let span = node.child("span").map_or((1, 1), |span| {
            (
                span.number(0).map_or(1, |n| n.max(1.0) as u32),
                span.number(1).map_or(1, |n| n.max(1.0) as u32),
            )
        });
        let (stroke, effects) = (stroke(node), effects(node));
        // A box saved before KiCad stated margins stands its text in by
        // half its outline and three quarters of its text's height.
        let margins = node
            .child("margins")
            .and_then(|margins| {
                Some([
                    margins.length(0)?,
                    margins.length(1)?,
                    margins.length(2)?,
                    margins.length(3)?,
                ])
            })
            .unwrap_or([(stroke.width + 1) / 2 + (effects.size.0 * 3 + 2) / 4; 4]);
        let border = node
            .child("stroke")
            .and_then(|stroke| stroke.child("width"))
            .and_then(|width| width.length(0))
            .is_none_or(|width| width >= 0);
        Some(TextBox {
            text: shown_text(node.arg(0).unwrap_or_default()),
            at,
            size,
            angle: text_angle(node),
            stroke,
            border,
            margins,
            fill: fill(node),
            effects,
            span,
            exclude_from_sim: node.child("exclude_from_sim").is_some_and(yes),
            line: node.line,
        })
    }

    fn symbol(&mut self, node: &Node) -> Option<Symbol> {
        let lib_id = node.child_text("lib_id")?.to_owned();
        let mut symbol = Symbol {
            lib_id,
            lib_name: node.child_text("lib_name").map(str::to_owned),
            at: node.point("at", false)?,
            angle: node.angle(),
            mirror: None,
            unit: 1,
            body_style: 1,
            exclude_from_sim: false,
            dnp: false,
            properties: Vec::new(),
            instances: Vec::new(),
            uuid: node.child_text("uuid").unwrap_or_default().to_owned(),
            line: node.line,
        };
        for child in node.lists() {
            match child.head.as_str() {
                "lib_id" | "lib_name" | "at" => {}
                "mirror" => {
                    symbol.mirror = match child.arg(0) {
                        Some("x") => Some(Mirror::X),
                        Some("y") => Some(Mirror::Y),
                        _ => None,
                    };
                }
                "unit" => symbol.unit = child.number(0).map_or(1, |n| n.max(1.0) as u32),
                "body_style" | "convert" => {
                    symbol.body_style = child.number(0).map_or(1, |n| n.max(1.0) as u32);
                }
                "exclude_from_sim" => symbol.exclude_from_sim = yes(child),
                "dnp" => symbol.dnp = yes(child),
                "property" => symbol.properties.extend(property(child, false)),
                "instances" => {
                    for project in child.children("project") {
                        for path in project.children("path") {
                            symbol.instances.push(Instance {
                                path: path.arg(0).unwrap_or_default().to_owned(),
                                reference: path
                                    .child_text("reference")
                                    .unwrap_or_default()
                                    .to_owned(),
                                unit: path
                                    .child("unit")
                                    .and_then(|unit| unit.number(0))
                                    .map_or(symbol.unit, |unit| unit as u32),
                            });
                        }
                    }
                }
                head if PASSED_OVER.contains(&head) => {}
                head => self.skip("symbol", head),
            }
        }
        Some(symbol)
    }

    fn label(&mut self, node: &Node) -> Option<Label> {
        let shape = label_shape(node);
        let kind = match node.head.as_str() {
            "label" => LabelKind::Local,
            "global_label" => LabelKind::Global(shape),
            "hierarchical_label" => LabelKind::Hierarchical(shape),
            _ => LabelKind::Directive,
        };
        Some(Label {
            kind,
            text: net_name(node.arg(0).unwrap_or_default()),
            at: node.point("at", false)?,
            angle: node.angle(),
            effects: effects(node),
            line: node.line,
        })
    }

    fn sheet(&mut self, node: &Node) -> Option<Sheet> {
        let properties = node
            .children("property")
            .filter_map(|child| property(child, false))
            .collect::<Vec<_>>();
        // KiCad 6 named the fields "Sheet name" and "Sheet file".
        let field = |names: &[&str]| {
            properties
                .iter()
                .find(|property| {
                    names
                        .iter()
                        .any(|name| property.name.eq_ignore_ascii_case(name))
                })
                .map(|property| property.value.clone())
                .unwrap_or_default()
        };
        let name = field(&["Sheetname", "Sheet name"]);
        let file = field(&["Sheetfile", "Sheet file"]);
        let pins = node
            .children("pin")
            .filter_map(|pin| {
                Some(SheetPin {
                    name: net_name(pin.arg(0)?),
                    shape: shape_word(pin.arg(1).unwrap_or("passive")),
                    at: pin.point("at", false)?,
                    angle: pin.angle(),
                    effects: effects(pin),
                })
            })
            .collect();
        for child in node.lists() {
            match child.head.as_str() {
                "at" | "size" | "fill" | "exclude_from_sim" | "dnp" => {}
                head if PASSED_OVER.contains(&head) => {}
                head => self.skip("sheet", head),
            }
        }
        Some(Sheet {
            at: node.point("at", false)?,
            size: node.point("size", false)?,
            stroke: stroke(node),
            fill: fill(node),
            name,
            file,
            properties,
            pins,
            exclude_from_sim: node.child("exclude_from_sim").is_some_and(yes),
            uuid: node.child_text("uuid").unwrap_or_default().to_owned(),
            line: node.line,
        })
    }

    fn table(&mut self, node: &Node) -> Table {
        let lengths = |head: &str| {
            node.child(head).map_or_else(Vec::new, |list| {
                (0..list.args().count())
                    .filter_map(|index| list.length(index))
                    .collect()
            })
        };
        Table {
            column_count: node
                .child("column_count")
                .and_then(|count| count.number(0))
                .map_or(1, |count| count.max(1.0) as u32),
            column_widths: lengths("column_widths"),
            row_heights: lengths("row_heights"),
            cells: node
                .child("cells")
                .map(|cells| {
                    cells
                        .children("table_cell")
                        .filter_map(|cell| self.text_box(cell, false))
                        .collect()
                })
                .unwrap_or_default(),
            line: node.line,
        }
    }
}

/// Whether a `(head yes|no)` switch is on; a bare `(head)` is.
fn yes(node: &Node) -> bool {
    !matches!(node.arg(0), Some("no" | "false"))
}

/// A text's angle: `(at x y angle)` states it in degrees, and KiCad 6 in
/// tenths for some items; anything past 360 is read as tenths.
fn text_angle(node: &Node) -> i32 {
    let raw = node
        .child("at")
        .and_then(|at| at.number(2))
        .unwrap_or_default();
    let degrees = if raw.abs() > 360.0 { raw / 10.0 } else { raw };
    (degrees.round() as i32).rem_euclid(360)
}

/// The points of a `(pts (xy …) …)` child.
fn points(node: &Node, symbol_frame: bool) -> Vec<ForeignPoint> {
    node.child("pts")
        .map(|pts| {
            pts.children("xy")
                .filter_map(|xy| xy.xy(symbol_frame))
                .collect()
        })
        .unwrap_or_default()
}

fn stroke(node: &Node) -> Stroke {
    let Some(stroke) = node.child("stroke") else {
        return Stroke::default();
    };
    Stroke {
        width: stroke
            .child("width")
            .and_then(|width| width.length(0))
            .unwrap_or(0)
            .max(0),
        dash: match stroke.child_text("type") {
            Some("solid") => Dash::Solid,
            Some("dash") => Dash::Dash,
            Some("dot") => Dash::Dot,
            Some("dash_dot") => Dash::DashDot,
            Some("dash_dot_dot") => Dash::DashDotDot,
            _ => Dash::Default,
        },
    }
}

fn fill(node: &Node) -> Fill {
    match node.child("fill").and_then(|fill| fill.child_text("type")) {
        Some("outline") => Fill::Outline,
        Some("background") => Fill::Background,
        Some("color") => Fill::Color,
        Some("hatch" | "reverse_hatch" | "cross_hatch") => Fill::Hatch,
        _ => Fill::None,
    }
}

fn effects(node: &Node) -> Effects {
    let mut effects = Effects::default();
    let Some(node) = node.child("effects") else {
        return effects;
    };
    if let Some(font) = node.child("font") {
        if let Some(size) = font.child("size")
            && let (Some(height), Some(width)) = (size.length(0), size.length(1))
        {
            effects.size = (height.max(0), width.max(0));
        }
        effects.thickness = font
            .child("thickness")
            .and_then(|thickness| thickness.length(0));
        effects.bold = font.switch("bold");
        effects.italic = font.switch("italic");
    }
    if let Some(justify) = node.child("justify") {
        for word in justify.args() {
            match word {
                "left" => effects.across = Across::Left,
                "right" => effects.across = Across::Right,
                "top" => effects.down = Down::Top,
                "bottom" => effects.down = Down::Bottom,
                "mirror" => effects.mirrored = true,
                _ => {}
            }
        }
    }
    effects.hidden = node.switch("hide");
    effects
}

/// `text` with each character KiCad writes as a word in braces, one its
/// files or its netlists read a meaning in: `VPP{slash}MCLR` is the name
/// KiCad shows as `VPP/MCLR`. Any other word in braces stays as it is. KiCad
/// shows the names and numbers of pins as they are written.
pub(super) fn shown_text(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        shown.push_str(&rest[..open]);
        rest = &rest[open..];
        let written = rest[1..].split_once('}').and_then(|(word, after)| {
            let character = match word {
                "slash" => '/',
                "backslash" => '\\',
                "space" => ' ',
                "colon" => ':',
                "comma" => ',',
                "bar" => '|',
                "dollar" => '$',
                "lt" => '<',
                "gt" => '>',
                "quote" => '\'',
                "dblquote" => '"',
                "brace" => '{',
                "tab" => '\t',
                "return" => '\n',
                _ => return None,
            };
            Some((character, after))
        });
        let (character, after) = written.unwrap_or(('{', &rest[1..]));
        shown.push(character);
        rest = after;
    }
    shown.push_str(rest);
    shown
}

/// The net that a label, a sheet pin or a power symbol naming `text` is on,
/// as KiCad's SPICE netlist writes it: a space or a comma, which would end
/// the name there, is an underscore.
pub(super) fn net_name(text: &str) -> String {
    shown_text(text).replace([' ', ',', '\t', '\n'], "_")
}

fn property(node: &Node, symbol_frame: bool) -> Option<Property> {
    let effects = effects(node);
    Some(Property {
        name: node.arg(0)?.to_owned(),
        value: shown_text(node.arg(1).unwrap_or_default()),
        at: node.point("at", symbol_frame).unwrap_or_default(),
        angle: text_angle(node),
        // Before 2025-10-28 a hidden field said so in its effects; since,
        // the property may say so itself.
        effects: Effects {
            hidden: effects.hidden || node.switch("hide"),
            ..effects
        },
        show_name: node.switch("show_name"),
    })
}

fn pin(node: &Node) -> Option<Pin> {
    let electrical = match node.arg(0)? {
        "input" => PinType::Input,
        "output" => PinType::Output,
        "bidirectional" => PinType::Bidirectional,
        "tri_state" => PinType::TriState,
        "passive" => PinType::Passive,
        "power_in" => PinType::PowerIn,
        "power_out" => PinType::PowerOut,
        "open_collector" => PinType::OpenCollector,
        "open_emitter" => PinType::OpenEmitter,
        "no_connect" | "unconnected" => PinType::NoConnect,
        "free" => PinType::Free,
        _ => PinType::Unspecified,
    };
    let shape = match node.arg(1).unwrap_or("line") {
        "inverted" => PinShape::Inverted,
        "clock" => PinShape::Clock,
        "inverted_clock" => PinShape::InvertedClock,
        "input_low" => PinShape::InputLow,
        "clock_low" => PinShape::ClockLow,
        "output_low" => PinShape::OutputLow,
        "edge_clock_high" => PinShape::EdgeClockHigh,
        "non_logic" => PinShape::NonLogic,
        _ => PinShape::Line,
    };
    let text_and_size = |head: &str| {
        let child = node.child(head)?;
        // Before 2025-03-18 a lone `~` meant no text.
        let text = child.arg(0).filter(|text| *text != "~").unwrap_or_default();
        let size = child
            .child("effects")
            .and_then(|effects| effects.child("font"))
            .and_then(|font| font.child("size"))
            .and_then(|size| size.length(0));
        Some((text.to_owned(), size))
    };
    let (name, name_size) = text_and_size("name").unwrap_or_default();
    let (number, number_size) = text_and_size("number").unwrap_or_default();
    Some(Pin {
        electrical,
        shape,
        at: node.point("at", true)?,
        angle: node.angle(),
        length: node.child("length").and_then(|length| length.length(0))?,
        hidden: node.switch("hide"),
        name,
        number,
        name_size,
        number_size,
    })
}

fn shape_word(word: &str) -> LabelShape {
    match word {
        "input" => LabelShape::Input,
        "output" => LabelShape::Output,
        "bidirectional" => LabelShape::Bidirectional,
        "tri_state" => LabelShape::TriState,
        _ => LabelShape::Passive,
    }
}

fn label_shape(node: &Node) -> LabelShape {
    shape_word(node.child_text("shape").unwrap_or("passive"))
}

fn paper(node: &Node) -> Paper {
    let name = node.arg(0).unwrap_or("A4").to_owned();
    let size = (name == "User")
        .then(|| Some(ForeignPoint::new(node.length(1)?, node.length(2)?)))
        .flatten();
    Paper {
        name,
        size,
        portrait: node.args().any(|word| word == "portrait"),
    }
}

fn title_block(node: &Node) -> TitleBlock {
    let text = |head: &str| node.child_text(head).unwrap_or_default().to_owned();
    TitleBlock {
        title: text("title"),
        date: text("date"),
        revision: text("rev"),
        company: text("company"),
        comments: node
            .children("comment")
            .filter_map(|comment| {
                Some((
                    comment.number(0)? as u32,
                    comment.arg(1).unwrap_or_default().to_owned(),
                ))
            })
            .collect(),
    }
}

fn image(node: &Node) -> Option<Image> {
    Some(Image {
        at: node.point("at", false)?,
        scale: node
            .child("scale")
            .and_then(|scale| scale.number(0))
            .unwrap_or(1.0),
        data: node
            .child("data")
            .map(|data| data.args().collect::<String>())
            .unwrap_or_default(),
        line: node.line,
    })
}
