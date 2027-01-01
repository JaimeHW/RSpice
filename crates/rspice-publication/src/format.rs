//! The description of a published page, version 1.
//!
//! The page reads this file first and everything else on demand. Lists that
//! can grow with a project (drawings, long tables, curves, texts) are files of
//! their own, named by [`FileRef`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The version this crate writes. A page keeps the version it was written
/// with, so the page's program has to go on reading every version it ever had.
pub const FORMAT: u32 = 1;

/// The index of a file in [`Page::store`].
pub type FileRef = u32;

/// Everything on one version of a published page.
///
/// The address, the version number and the dates are not here. The server
/// gives those to the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub format: u32,
    pub title: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub licence: Licence,
    /// The RSpice version that wrote the page.
    pub app_version: String,
    /// The page this project was downloaded from, when it came from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub based_on: Option<BasedOn>,
    /// Top sheet first, then every sheet under it, depth first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheets: Vec<Sheet>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<ResultSet>,
    /// The author's notes on the whole project, one text per paragraph.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The netlist first, then the source and model files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<TextFile>,
    /// The project file that "Open in RSpice" opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<FileRef>,
    pub opens: Opens,
    /// The picture that a chat or a forum shows beside the link: PNG, 1200 by
    /// 630.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<FileRef>,
    pub store: Vec<StoredFile>,
    pub parts: Vec<Part>,
}

/// What a reader may do with the design.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Licence {
    #[default]
    #[serde(rename = "all-rights-reserved")]
    AllRightsReserved,
    #[serde(rename = "CC-BY-4.0")]
    CcBy4,
    #[serde(rename = "CC-BY-SA-4.0")]
    CcBySa4,
    #[serde(rename = "CC0-1.0")]
    Cc0,
    #[serde(rename = "CERN-OHL-P-2.0")]
    CernOhlP2,
    #[serde(rename = "CERN-OHL-S-2.0")]
    CernOhlS2,
    #[serde(rename = "MIT")]
    Mit,
}

/// The page a project was downloaded from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BasedOn {
    pub title: String,
    pub author: String,
    /// The first part of that page's address. The page makes the link, so an
    /// author cannot send readers to another site.
    pub slug: String,
}

/// What the page shows when it opens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opens {
    /// An index in [`Page::sheets`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub figure: Option<FigureRef>,
}

/// One figure of one result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FigureRef {
    /// An index in [`Page::results`].
    pub result: u32,
    /// An index in [`ResultSet::figures`].
    pub figure: u32,
}

// ---------------------------------------------------------------- schematic

/// One schematic sheet. A sheet that is used many times is listed once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sheet {
    pub name: String,
    /// 0 for a top sheet, 1 for a sheet a block on it opens, and so on.
    pub depth: u8,
    /// Where the sheet is used. A top sheet has one copy with an empty path.
    pub copies: Vec<Copy>,
    /// A [`Drawing`] as JSON.
    pub drawing: FileRef,
}

/// One use of a sheet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Copy {
    /// The name of the block that opens it, or the sheet's own name at the top.
    pub name: String,
    /// What comes before a name in this copy, such as `X2.` or `X2.X1.`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// Nets of the sheet that have another full name than `path` and their own
    /// name: the ones connected to the sheet above, ground, and global nets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub nets: BTreeMap<String, String>,
}

/// The drawing of one sheet. Lengths are in thousandths of a grid step, and y
/// points down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drawing {
    /// Left, top, width and height of everything drawn.
    pub bounds: [i32; 4],
    pub items: Vec<Item>,
}

/// What belongs together on a sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Item {
    Part {
        name: String,
        /// Value or model, as the tip shows it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        value: String,
        /// Left, top, width and height of the area that answers to the pointer.
        area: [i32; 4],
        /// The sheet that this block opens, as an index in [`Page::sheets`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opens: Option<u32>,
        shapes: Vec<Shape>,
    },
    Net {
        /// The name on this sheet. [`Copy`] says what it is called in full.
        name: String,
        shapes: Vec<Shape>,
    },
    /// Directives, comments, frames and pictures' outlines.
    Other { shapes: Vec<Shape> },
}

/// What a line, area or text is. The page picks its colour, on screen and on
/// paper.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ink {
    Wire,
    Bus,
    Junction,
    Symbol,
    Pin,
    PartName,
    PartValue,
    NetName,
    PinName,
    Directive,
    Comment,
    Frame,
}

/// One line, area or text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Shape {
    Path {
        ink: Ink,
        /// `M`, `L`, `C` or `Z`, each followed by its points.
        steps: Vec<Step>,
        /// Line width, or 0 for an area without an outline.
        #[serde(default)]
        width: i32,
        #[serde(default, skip_serializing_if = "is_false")]
        filled: bool,
        /// Lengths drawn and left out in turn. Empty for a solid line.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dash: Vec<i32>,
    },
    Text {
        ink: Ink,
        at: [i32; 2],
        text: String,
        /// Height of the letters' em square.
        size: i32,
        #[serde(default)]
        align: Align,
        /// Degrees, clockwise.
        #[serde(default, skip_serializing_if = "is_zero")]
        turn: i32,
        #[serde(default, skip_serializing_if = "is_false")]
        mono: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        bold: bool,
        /// A line above the letters, for an inverted signal.
        #[serde(default, skip_serializing_if = "is_false")]
        bar: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// Start a line here.
    #[serde(rename = "M")]
    Move([i32; 2]),
    /// Draw a straight line to here.
    #[serde(rename = "L")]
    Line([i32; 2]),
    /// Draw a cubic curve: two control points and the end.
    #[serde(rename = "C")]
    Curve([i32; 6]),
    /// Close the line.
    #[serde(rename = "Z")]
    Close,
}

/// Which point of a text is at its position. The position is on the baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    #[default]
    Start,
    Middle,
    End,
}

// ------------------------------------------------------------------ results

/// One analysis and what the author shows of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultSet {
    pub name: String,
    /// One line about how it was made: "AC sweep, 10 Hz to 100 kHz".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// The author's note, one text per paragraph.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note: Vec<String>,
    /// The figure that shows the note.
    #[serde(default)]
    pub note_figure: u32,
    /// The schematic changed after this ran.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale: bool,
    pub figures: Vec<Figure>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Measured>,
}

/// A measured value and its limit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measured {
    pub name: String,
    /// The value with its unit, as RSpice shows it. Empty when there is none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// The limit in words: "at most 0.5 dB", "196 of 200 pass".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub limit: String,
    #[serde(default)]
    pub verdict: Verdict,
    /// Why there is no value, or why the one there is, is not decided.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// The figure that shows it, as an index in [`ResultSet::figures`].
    #[serde(default)]
    pub figure: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// The author set no limit.
    #[default]
    NoLimit,
    Pass,
    Fail,
    /// It could not be measured, so nobody knows whether it passes.
    Unknown,
}

/// One row in the list on the left: one graph or table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Figure {
    pub name: String,
    /// The small picture in the list. Empty when the page draws it itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picture: Vec<PictureLine>,
    /// Lists for the Info panel, such as the values of one transistor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<InfoList>,
    /// Values written on the schematic while this figure is selected.
    #[serde(default, skip_serializing_if = "OnCircuit::is_empty")]
    pub on_circuit: OnCircuit,
    pub content: Content,
}

/// A line of the small picture. 0 to 255 is left to right and top to bottom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PictureLine {
    pub colour: Colour,
    pub points: Vec<[u8; 2]>,
}

/// Red, green and blue, as RSpice draws it on its dark background. The page
/// darkens it for paper.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Colour(pub [u8; 3]);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfoList {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    pub rows: Vec<InfoRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfoRow {
    pub name: String,
    pub value: String,
    /// A sentence that explains the row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// The part, by its full name, that lights up with the row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
    /// The net, by its full name, that lights up with the row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
}

/// Values written on the schematic, and what is lit there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnCircuit {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<CircuitNote>,
    /// Voltages by the net's full name, for the tip.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub nets: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lit_parts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lit_nets: Vec<String>,
}

impl OnCircuit {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One value written on a sheet, placed where RSpice places it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CircuitNote {
    /// An index in [`Page::sheets`].
    pub sheet: u32,
    /// The path of the copy it belongs to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub at: [i32; 2],
    #[serde(default)]
    pub align: Align,
    pub text: String,
}

/// What a figure is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Content {
    /// Graphs above each other that share their x axis.
    Strips(Strips),
    /// Curves that each have their own x and y: Smith chart, polar plot,
    /// Nyquist plot, eye diagram, one measured value against another.
    Plane(Plane),
    /// Poles, zeros and multipliers in the complex plane.
    Roots(Roots),
    /// One row for each part or value.
    Table(Table),
    /// Nothing below the schematic: everything is in `on_circuit` and `lists`.
    Circuit {},
}

/// An axis and its unit. The page adds the prefix.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Axis {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub log: bool,
    /// What it shows first. Everything when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 2]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Strips {
    pub x: Axis,
    pub strips: Vec<Strip>,
    pub data: Vec<Data>,
    /// Where the two cursors start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursors: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<Network>,
}

/// One graph of a stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Strip {
    pub y: Axis,
    /// Height, compared with the other strips.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub height: f32,
    /// The y axis always includes zero.
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_zero: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traces: Vec<Trace>,
    /// Digital signals, top to bottom. A strip has these or traces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<Lane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bars: Option<Bars>,
    /// Horizontal lines with a text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<Level>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Mark>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    pub name: String,
    /// The net it belongs to, by its full name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
    pub colour: Colour,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dash: Vec<u8>,
    #[serde(default)]
    pub style: TraceStyle,
    /// The runs it is drawn from. An ordinary trace has one without a name; a
    /// stepped, corner or Monte Carlo trace has one for each run.
    pub runs: Vec<Run>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TraceStyle {
    #[default]
    Line,
    /// Holds its value until the next sample.
    Steps,
    /// A vertical line at each sample, for a spectrum.
    Stems,
    Dots,
}

/// One run of a trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    /// "R1 = 2 kΩ", "Run 17, corner at 998 Hz".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// An index in the figure's `data`.
    pub data: u32,
    /// The column of that data that holds y.
    pub y: u32,
}

/// A digital signal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
    pub colour: Colour,
    /// The number of bits.
    pub bits: u32,
    /// [`Events`] as JSON.
    pub events: FileRef,
}

/// When a digital signal changes, and to what.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Events {
    pub at: Vec<f64>,
    /// One text of `0`, `1`, `x` and `z` for each time, most significant bit
    /// first, as wide as the signal.
    pub to: Vec<String>,
}

/// A histogram.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bars {
    pub colour: Colour,
    /// From, to and height of each bar.
    pub bars: Vec<[f64; 3]>,
    /// The limits of the value, drawn as vertical lines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Level {
    pub at: f64,
    pub text: String,
}

/// A named point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    pub at: [f64; 2],
    pub text: String,
    /// The measured value it shows, as an index in [`ResultSet::values`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plane {
    pub x: Axis,
    pub y: Axis,
    #[serde(default)]
    pub grid: Grid,
    /// One unit is as long on both axes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub equal: bool,
    /// The impedance in the middle of a Smith chart, in ohms. The page needs it
    /// to give an impedance for a reflection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<Data>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub curves: Vec<PlaneCurve>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boxes: Vec<BoxPlot>,
    /// Areas that a signal must stay out of, such as an eye mask.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<Vec<[f64; 2]>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Mark>,
    /// A few words beside the title: "300 runs".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<Network>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Grid {
    #[default]
    Square,
    Smith,
    Polar,
    /// A square grid with the circle of radius one.
    UnitCircle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaneCurve {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
    pub colour: Colour,
    #[serde(default)]
    pub style: TraceStyle,
    /// 0 to 1. Below 1 for the many passes of an eye diagram.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub opacity: f32,
    pub data: u32,
    pub x: u32,
    pub y: u32,
    /// What each point is: the data's own x column is the frequency, the time
    /// or the run, in this unit. The page names it under the pointer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<Axis>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxPlot {
    pub name: String,
    /// Lowest, lower quarter, middle, upper quarter, highest.
    pub at: [f64; 5],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside: Vec<f64>,
}

/// The parameters of a network, for the Info panel at the pointer's frequency.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// Its x column is the frequency.
    pub data: u32,
    pub parameters: Vec<NetworkParameter>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkParameter {
    /// "S21".
    pub name: String,
    pub colour: Colour,
    pub real: u32,
    pub imaginary: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roots {
    /// "Hz", or empty for multipliers without a unit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(default)]
    pub grid: Grid,
    pub groups: Vec<RootGroup>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootGroup {
    /// "Poles". The page counts them.
    pub name: String,
    /// "Pole", for a list of them.
    pub one: String,
    pub mark: RootMark,
    pub colour: Colour,
    /// Real and imaginary part.
    pub at: Vec<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RootMark {
    Cross,
    Circle,
    Dot,
}

/// A table that fills the pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub columns: Vec<TableColumn>,
    pub rows: Rows,
    /// The column it is sorted by when it opens, largest first. The order of
    /// the rows when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableColumn {
    pub name: String,
    /// The unit of its numbers. A cell can have its own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub numbers: bool,
    /// A bar from zero beside each number. At most one column has bars.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bars: bool,
    /// Left out when the pane is narrow.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Rows {
    /// In this file, for a short table.
    Here(Vec<Row>),
    /// `Vec<Row>` as JSON.
    File(FileRef),
    /// The samples of an analysis: x and then the columns named.
    Samples { data: Data, columns: Vec<u32> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    /// The part, by its full name, that lights up with the row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cell {
    Text(String),
    /// A number in the column's unit.
    Number(f64),
    /// A number with its own unit.
    WithUnit(f64, String),
    /// A text that sorts as this number, such as "8.2 kΩ".
    Sorted(String, f64),
    /// No value.
    None(()),
}

// --------------------------------------------------------------- the files

/// The length of a full block of numbers. A page loads a curve block by block.
pub const BLOCK: u32 = 65_536;

/// Columns of equal length that share their x.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Data {
    /// Samples in each column.
    pub length: u32,
    pub order: Order,
    /// Little-endian `f64`, in blocks of [`BLOCK`].
    pub x: Vec<Block>,
    pub columns: Vec<Vec<Block>>,
    /// Coarser copies, finest first. Empty for a short curve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<Coarse>,
}

/// How x runs. Only a rising or falling x can be searched and summarized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Order {
    Rising,
    Falling,
    Free,
}

/// A coarser copy: one entry for each `every` samples.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Coarse {
    pub every: u32,
    /// The x of the first sample of each group, as little-endian `f64`.
    pub x: Vec<Block>,
    /// The lowest and highest value of each group, as pairs of little-endian
    /// `f32`. A group without a finite value holds two NaN.
    pub columns: Vec<Vec<Block>>,
}

/// Where a block of numbers is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub file: FileRef,
    /// Bytes from the start of the file.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub at: u32,
}

/// A text that the page shows with line numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextFile {
    /// "Netlist", or the file's own name.
    pub name: String,
    pub language: Language,
    /// One line about it, such as a Touchstone file's ports and range.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// Absent when the circuit needs the file and the author left it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileRef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    Spice,
    VerilogA,
    Verilog,
    Touchstone,
    Plain,
}

/// One file of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredFile {
    pub kind: FileKind,
    /// Stored with gzip, and sent that way.
    #[serde(default, skip_serializing_if = "is_false")]
    pub gzip: bool,
    /// An index in [`Page::parts`].
    pub part: u16,
    pub at: u32,
    /// Stored bytes.
    pub length: u32,
    /// Bytes after unpacking.
    pub size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileKind {
    Json,
    Numbers,
    Text,
    Png,
    Project,
}

/// One uploaded part. Its files follow each other without gaps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub size: u32,
    /// Hexadecimal, lower case.
    pub sha256: String,
}

fn is_false(value: &bool) -> bool {
    !value
}
fn is_zero(value: &i32) -> bool {
    *value == 0
}
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}
fn one() -> f32 {
    1.0
}
fn is_one(value: &f32) -> bool {
    *value == 1.0
}
