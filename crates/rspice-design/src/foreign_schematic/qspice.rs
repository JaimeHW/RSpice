//! QSPICE schematics (`.qsch`).
//!
//! A `.qsch` file is a tree of `«keyword fields … children »` blocks after a
//! four-byte file mark. Every component carries its own symbol: its pins in
//! instance-line order, its drawing, and the texts that make up its instance
//! line. QSPICE draws with y pointing up; this reader turns the drawing over
//! so it reads like every other drawing here.

use super::{
    ForeignAttribute, ForeignLettering, ForeignOrientation, ForeignParseError, ForeignPin,
    ForeignPoint, ForeignSchematic, ForeignShape, ForeignStyle, ForeignSymbol,
    ForeignSymbolDefinition, ForeignText, ForeignTextKind, ForeignTool, ForeignValuePiece,
    ForeignWindow, decode_foreign_text,
};
use crate::schematic::label_layout::TextEdge;

/// The bytes QSPICE writes before the schematic tree.
const FILE_MARK: [u8; 4] = [0xFF, 0xD8, 0xFF, 0xDB];
const OPEN: u8 = 0xAB;
const CLOSE: u8 = 0xBB;

/// A note QSPICE writes on a symbol (a vendor's name, a pin legend), never
/// on the instance line.
const COMMENT_TEXT_FLAG: &str = "1";
/// A text QSPICE draws on a symbol without putting it on the instance line,
/// unless it is the symbol's first text, its instance name.
const GRAPHIC_TEXT_FLAG: &str = "2";
/// The attribute holding a symbol's first drawn text after its name: a
/// QSPICE behavioural device's type (`AND`, `MultGmAmp`).
pub(super) const DEVICE_TYPE: &str = "DeviceType";

/// Reads a `.qsch` schematic from its bytes.
pub fn parse_qsch(bytes: &[u8]) -> Result<ForeignSchematic, ForeignParseError> {
    let root = parse_tree(bytes.strip_prefix(&FILE_MARK).unwrap_or(bytes))?;
    if !root.head.trim().eq_ignore_ascii_case("schematic") {
        return Err(ForeignParseError::new(
            root.line,
            "not a QSPICE schematic: the outer block is not «schematic»",
        ));
    }
    let mut schematic = ForeignSchematic::new(ForeignTool::Qspice);
    for node in &root.children {
        let (keyword, fields) = node.keyword();
        match keyword {
            "component" => schematic.symbols.push(component(node)?),
            "wire" => {
                let points = points(fields, node.line)?;
                let [a, b] = first_two(&points, node.line)?;
                schematic.wires.push((a, b));
                schematic
                    .wire_nets
                    .push(quoted(fields).into_iter().next().unwrap_or_default());
            }
            "net" => {
                let points = points(fields, node.line)?;
                let name = quoted(fields)
                    .into_iter()
                    .next()
                    .ok_or_else(|| ForeignParseError::new(node.line, "net label names no net"))?;
                schematic.flags.push(super::ForeignFlag {
                    position: points.first().copied().ok_or_else(|| {
                        ForeignParseError::new(node.line, "net label has no point")
                    })?,
                    name: if name.eq_ignore_ascii_case("GND") {
                        "0".to_owned()
                    } else {
                        name
                    },
                    // The third number marks a pin of the drawing: a block's
                    // schematic flags exactly the pins its symbol shows.
                    port: (numbers_after_points(fields).get(2).map(String::as_str) == Some("1"))
                        .then_some(super::ForeignPortDirection::Bidirectional),
                    facing: Some(text_run(
                        numbers_after_points(fields).get(1).map(String::as_str),
                    )),
                    ..super::ForeignFlag::default()
                });
            }
            "junction" => {
                let points = points(fields, node.line)?;
                schematic.junctions.extend(points.first().copied());
            }
            "text" => {
                let points = points(fields, node.line)?;
                let numbers = numbers_after_points(fields);
                let kind = match numbers.get(2).map(String::as_str) {
                    Some("0") => ForeignTextKind::Directive,
                    _ => ForeignTextKind::Comment,
                };
                schematic.texts.push(ForeignText {
                    position: points.first().copied().unwrap_or_default(),
                    kind,
                    text: quoted(fields).join("\n"),
                    line: node.line,
                    // QSPICE's own drawings hold no text of several lines to
                    // show where it stands one; it is centred whole.
                    lettering: ForeignLettering {
                        size_percent: size_percent(numbers.first().map(String::as_str)),
                        justification: text_justification(numbers.get(1).map(String::as_str)),
                        by_first_line: false,
                        upward: false,
                    },
                });
            }
            "line" | "rect" | "ellipse" | "arc" | "arc3p" | "zigzag" | "coil" | "triangle" => {
                schematic.shapes.extend(shape(keyword, fields, node.line)?);
            }
            // Page furniture, bitmaps and plot settings carry no circuit.
            _ => {}
        }
    }
    Ok(schematic)
}

/// One `«…»` block: the text before its first child, and its children.
#[derive(Debug, Default)]
struct Node {
    head: String,
    children: Vec<Node>,
    line: usize,
}

impl Node {
    fn keyword(&self) -> (&str, &str) {
        let head = self.head.trim();
        match head.find(|c: char| c.is_whitespace() || c == ':') {
            Some(end) => (&head[..end], head[end..].trim_start_matches(':').trim()),
            None => (head, ""),
        }
    }

    fn child(&self, keyword: &str) -> Option<&Node> {
        self.children
            .iter()
            .find(|child| child.keyword().0 == keyword)
    }
}

fn parse_tree(bytes: &[u8]) -> Result<Node, ForeignParseError> {
    // QSPICE writes its structure in single bytes (« is 0xAB, » is 0xBB) and
    // one record per line, while a text inside a record may be UTF-8 whose
    // bytes include 0xBB. So a line opens a block when it starts with «,
    // holds a whole record when it also ends with », and closes a block when
    // it is a lone ».
    let mut stack: Vec<Node> = Vec::new();
    let mut root = None;
    for (index, raw) in bytes.split(|byte| *byte == b'\n').enumerate() {
        let line = index + 1;
        let record = raw.trim_ascii();
        if record.is_empty() {
            continue;
        }
        if record == [CLOSE] {
            let node = stack
                .pop()
                .ok_or_else(|| ForeignParseError::new(line, "» closes no block"))?;
            match stack.last_mut() {
                Some(parent) => parent.children.push(node),
                None if root.is_none() => root = Some(node),
                None => return Err(ForeignParseError::new(line, "a second top-level block")),
            }
            continue;
        }
        let Some(content) = record.strip_prefix(&[OPEN]) else {
            return Err(ForeignParseError::new(line, "a line outside any «» record"));
        };
        match content.strip_suffix(&[CLOSE]) {
            Some(leaf) => {
                let parent = stack
                    .last_mut()
                    .ok_or_else(|| ForeignParseError::new(line, "a record outside any block"))?;
                parent.children.push(Node {
                    head: decode_record(leaf),
                    children: Vec::new(),
                    line,
                });
            }
            None => stack.push(Node {
                head: decode_record(content),
                children: Vec::new(),
                line,
            }),
        }
    }
    if let Some(open) = stack.last() {
        return Err(ForeignParseError::new(open.line, "a block is never closed"));
    }
    root.ok_or_else(|| ForeignParseError::new(0, "not a QSPICE schematic: no «» block"))
}

/// A record's text: UTF-8 when it is valid UTF-8, the Windows code page
/// otherwise (QSPICE's device letters such as `Ø` and `¥` are single bytes).
fn decode_record(bytes: &[u8]) -> String {
    decode_foreign_text(bytes)
}

fn component(node: &Node) -> Result<ForeignSymbol, ForeignParseError> {
    let (_, fields) = node.keyword();
    let position = points(fields, node.line)?
        .first()
        .copied()
        .ok_or_else(|| ForeignParseError::new(node.line, "component has no position"))?;
    let numbers = numbers_after_points(fields);
    let code = numbers
        .first()
        .and_then(|number| number.parse::<u8>().ok())
        .unwrap_or(0);
    let orientation = orientation(code).ok_or_else(|| {
        ForeignParseError::new(
            node.line,
            "the component is turned by 45 degrees, which a schematic grid cannot hold",
        )
    })?;
    let symbol_node = node
        .child("symbol")
        .ok_or_else(|| ForeignParseError::new(node.line, "component has no symbol"))?;
    let (_, symbol_name) = symbol_node.keyword();
    let mut definition = ForeignSymbolDefinition::default();
    let mut texts = Vec::new();
    let mut device_type = None;
    for child in &symbol_node.children {
        let (keyword, fields) = child.keyword();
        match keyword {
            "type" => definition.symbol_type = fields.to_owned(),
            "description" | "library" | "shorted" => {
                let (name, value) = child
                    .head
                    .trim()
                    .split_once(':')
                    .unwrap_or((child.head.trim(), ""));
                definition.attributes.push(ForeignAttribute {
                    name: name.trim().to_owned(),
                    value: value.trim().to_owned(),
                });
            }
            "pin" => {
                let pin_points = points(fields, child.line)?;
                // A second string names the net the pin joins when nothing
                // is wired to it; `¥` marks a pin that may stay open.
                let mut strings = quoted(fields).into_iter();
                let name = strings.next().unwrap_or_default();
                let default_net = strings
                    .next()
                    .map(|net| net.trim().to_owned())
                    .filter(|net| !net.is_empty() && net != "¥");
                definition.pins.push(ForeignPin {
                    name,
                    spice_order: definition.pins.len() + 1,
                    default_net,
                    own_net: None,
                    name_hidden: !pin_name_lettered(
                        numbers_after_points(fields).get(1).map(String::as_str),
                    ),
                    name_offset: None,
                    // The second point is where the name stands from the
                    // pin; its text code justifies it there.
                    name_at: pin_points.get(1).map(|offset| {
                        (
                            *offset,
                            text_reach(numbers_after_points(fields).get(1).map(String::as_str)),
                        )
                    }),
                    name_upward: false,
                    position: pin_points
                        .first()
                        .copied()
                        .ok_or_else(|| ForeignParseError::new(child.line, "pin has no point"))?,
                    ..ForeignPin::default()
                });
            }
            "text" => {
                let text_points = points(fields, child.line)?;
                let flags = numbers_after_points(fields);
                match flags.get(2).map(String::as_str) {
                    Some(COMMENT_TEXT_FLAG) => continue,
                    Some(GRAPHIC_TEXT_FLAG) if !texts.is_empty() => {
                        // A behavioural device draws its type this way.
                        if device_type.is_none() {
                            device_type = Some(quoted(fields).join(" "));
                        }
                        continue;
                    }
                    _ => {}
                }
                texts.push((
                    text_points.first().copied().unwrap_or_default(),
                    quoted(fields).join(" "),
                    text_reach(flags.get(1).map(String::as_str)),
                    size_percent(flags.first().map(String::as_str)),
                ));
            }
            _ => definition
                .shapes
                .extend(shape(keyword, fields, child.line)?),
        }
    }
    let mut attributes = Vec::new();
    if let Some(device_type) = device_type {
        attributes.push(ForeignAttribute {
            name: DEVICE_TYPE.to_owned(),
            value: device_type,
        });
    }
    let mut windows = Vec::new();
    let mut texts = texts.into_iter();
    if let Some((offset, name, reach, size_percent)) = texts.next() {
        attributes.push(ForeignAttribute {
            name: "InstName".to_owned(),
            value: name,
        });
        windows.push(ForeignWindow {
            attribute: 0,
            offset,
            reach,
            hidden: false,
            vertical: false,
            size_percent,
        });
    }
    let rest = texts.collect::<Vec<_>>();
    if let Some((offset, _, reach, size_percent)) = rest.first() {
        windows.push(ForeignWindow {
            attribute: 3,
            offset: *offset,
            reach: *reach,
            hidden: false,
            vertical: false,
            size_percent: *size_percent,
        });
        attributes.push(ForeignAttribute {
            name: "Value".to_owned(),
            value: rest
                .iter()
                .map(|(_, text, ..)| text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        });
    }
    // QSPICE letters each attribute where the drawing put it, at its own
    // size; a value of several texts keeps them apart.
    let value_pieces = if !rest.is_empty() {
        rest.into_iter()
            .map(|(offset, text, reach, size_percent)| ForeignValuePiece {
                text,
                window: ForeignWindow {
                    attribute: 3,
                    offset,
                    reach,
                    hidden: false,
                    vertical: false,
                    size_percent,
                },
                size_percent,
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(ForeignSymbol {
        symbol: symbol_name.to_owned(),
        position,
        orientation,
        attributes,
        windows,
        value_pieces,
        embedded: Some(definition),
        line: node.line,
    })
}

/// A text's size in hundredths of QSPICE's standard size, from the size the
/// record gives as a multiple of it.
fn size_percent(size: Option<&str>) -> u16 {
    size.and_then(|size| size.parse::<f64>().ok())
        .filter(|size| size.is_finite() && *size > 0.0)
        .map_or(100, |size| {
            (size * 100.0).round().min(f64::from(u16::MAX)) as u16
        })
}

/// Which way a symbol's text box reaches from its anchor, across and down,
/// in the symbol's own frame. QSPICE's text code keeps the justification in
/// its low four bits: bits 2 and 3 say where the box lies across (1 starts
/// at the anchor, 2 ends there, 3 centres on it) and bits 0 and 1 where it
/// lies down (1 hangs below the anchor, 2 stands on it, 3 centres on it).
/// Bits 5 and 6 turn the text counter-clockwise in quarters, which keeps it
/// upright on a turned symbol. Both axes count: a value that starts at its
/// anchor and hangs below it clears the edge the anchor sits on.
fn text_reach(code: Option<&str>) -> ForeignPoint {
    let code = code.and_then(|code| code.parse::<u8>().ok()).unwrap_or(7);
    let side = |bits: u8| match bits & 3 {
        1 => 1,
        2 => -1,
        _ => 0,
    };
    let mut reach = ForeignPoint::new(side(code >> 2), side(code));
    for _ in 0..(code >> 5) & 3 {
        reach = ForeignPoint::new(reach.y, -reach.x);
    }
    reach
}

/// Whether QSPICE letters a pin's name, read from the name's text code. A
/// code with no justification draws none, and neither does one centred on
/// the pin's own point, where the name would sit on the terminal: QSPICE's
/// amplifiers mark such inputs with their own + and - artwork instead.
fn pin_name_lettered(code: Option<&str>) -> bool {
    let code = code.and_then(|code| code.parse::<u32>().ok()).unwrap_or(0);
    !matches!(code & 15, 0 | 15)
}

/// Which edge of a text's box, across and down, stands on its anchor, read
/// from QSPICE's text code as [`text_run`] reads it. A text with no
/// justification is centred.
fn text_justification(code: Option<&str>) -> (TextEdge, TextEdge) {
    let code = code.and_then(|code| code.parse::<u32>().ok()).unwrap_or(7);
    let edge = |bits: u32| match bits & 3 {
        1 => TextEdge::Start,
        2 => TextEdge::End,
        _ => TextEdge::Center,
    };
    (edge(code >> 2), edge(code))
}

/// The way a text runs from its anchor, read from QSPICE's text code: a unit
/// step, or none for a text centred on its anchor. A net label's code says
/// the same of its name, and of a ground's glyph.
fn text_run(code: Option<&str>) -> ForeignPoint {
    let code = code.and_then(|code| code.parse::<u8>().ok()).unwrap_or(7);
    let across = match (code >> 2) & 3 {
        1 => 1,
        2 => -1,
        _ => 0,
    };
    let down = match code & 3 {
        1 => 1,
        2 => -1,
        _ => 0,
    };
    let mut run = if across == 0 {
        ForeignPoint::new(0, down)
    } else {
        ForeignPoint::new(across, 0)
    };
    for _ in 0..(code >> 5) & 3 {
        run = ForeignPoint::new(run.y, -run.x);
    }
    run
}

/// QSPICE's orientation code: the low three bits turn the symbol
/// counter-clockwise in eighths of a turn, and bit 3 mirrors it left to right
/// before it turns. With the drawing turned over, a counter-clockwise turn by
/// `k` quarters is LTspice's clockwise turn by `4 - k`, and a mirrored one is
/// LTspice's `M` by `k`.
fn orientation(code: u8) -> Option<ForeignOrientation> {
    let eighths = code & 7;
    if !eighths.is_multiple_of(2) {
        return None;
    }
    let quarters = eighths / 2;
    Some(if code & 8 != 0 {
        ForeignOrientation::new(quarters, true)
    } else {
        ForeignOrientation::new((4 - quarters) % 4, false)
    })
}

fn shape(keyword: &str, fields: &str, line: usize) -> Result<Vec<ForeignShape>, ForeignParseError> {
    let points = points(fields, line)?;
    Ok(match (keyword, points.as_slice()) {
        ("line", [a, b, ..]) => vec![ForeignShape::Line(*a, *b)],
        ("rect", [a, b, ..]) => vec![ForeignShape::Rectangle(*a, *b, ForeignStyle::default())],
        ("zigzag", [a, b, ..]) => zigzag(*a, *b),
        ("coil", [a, b, ..]) => coil(*a, *b),
        ("ellipse", [a, b, ..]) => vec![ForeignShape::Ellipse(*a, *b, ForeignStyle::default())],
        ("triangle", [a, b, c, ..]) => vec![
            ForeignShape::Line(*a, *b),
            ForeignShape::Line(*b, *c),
            ForeignShape::Line(*c, *a),
        ],
        // Turned over, a counter-clockwise sweep runs the other way.
        ("arc" | "arc3p", [a, b, c, d, ..]) => {
            vec![ForeignShape::Arc([*a, *b, *d, *c], ForeignStyle::default())]
        }
        ("arc3p", [start, end, center]) => vec![ForeignShape::Arc(
            arc_around(*start, *end, *center),
            ForeignStyle::default(),
        )],
        _ => Vec::new(),
    })
}

/// The point `along` the longer side of the box `a`-`b`, from its top or left
/// end, and `across` its centre line: to the right of a standing box, above a
/// lying one, so that turning one into the other is a rotation.
fn along_box(a: ForeignPoint, b: ForeignPoint, along: i32, across: i32) -> ForeignPoint {
    let (left, top) = (a.x.min(b.x), a.y.min(b.y));
    let (width, height) = ((a.x - b.x).abs(), (a.y - b.y).abs());
    if height >= width {
        ForeignPoint::new(left + width / 2 + across, top + along)
    } else {
        ForeignPoint::new(left + along, top + height / 2 - across)
    }
}

/// A box's longer side and half its shorter one.
fn length_and_reach(a: ForeignPoint, b: ForeignPoint) -> (i32, i32) {
    let (width, height) = ((a.x - b.x).abs(), (a.y - b.y).abs());
    (width.max(height), width.min(height) / 2)
}

/// A resistor's zigzag, which QSPICE names only by its box: three full swings
/// from end to end, leaving and reaching the centre line.
fn zigzag(a: ForeignPoint, b: ForeignPoint) -> Vec<ForeignShape> {
    let (length, reach) = length_and_reach(a, b);
    let corners = [
        (0, 0),
        (1, reach),
        (3, -reach),
        (5, reach),
        (7, -reach),
        (9, reach),
        (11, -reach),
        (12, 0),
    ]
    .map(|(twelfths, across)| along_box(a, b, length * twelfths / 12, across));
    corners
        .windows(2)
        .map(|ends| ForeignShape::Line(ends[0], ends[1]))
        .collect()
}

/// An inductor's coil, which QSPICE names only by its box: three overlapping
/// loops from end to end, each left open where it crosses its neighbour.
fn coil(a: ForeignPoint, b: ForeignPoint) -> Vec<ForeignShape> {
    let (length, reach) = length_and_reach(a, b);
    let radius = length / 5;
    let waist = -(reach * 2 / 3);
    let first = along_box(a, b, radius * 7 / 4, waist);
    let second = along_box(a, b, length - radius * 7 / 4, waist);
    let loop_around = |centre: i32, start: ForeignPoint, end: ForeignPoint| {
        ForeignShape::Arc(
            [
                along_box(a, b, centre - radius, -reach),
                along_box(a, b, centre + radius, reach),
                start,
                end,
            ],
            ForeignStyle::default(),
        )
    };
    vec![
        loop_around(radius, first, along_box(a, b, 0, 0)),
        loop_around(length / 2, second, first),
        loop_around(length - radius, along_box(a, b, length, 0), second),
    ]
}

/// The box and rays of QSPICE's three-point arc: counter-clockwise on screen
/// from `start` to `end` around `center`, on the axis-aligned ellipse through
/// both ends, or the circle between them when the ends fix no ellipse (an
/// AND gate's front, an OR gate's back).
fn arc_around(start: ForeignPoint, end: ForeignPoint, center: ForeignPoint) -> [ForeignPoint; 4] {
    let (x1, y1) = (f64::from(start.x - center.x), f64::from(start.y - center.y));
    let (x2, y2) = (f64::from(end.x - center.x), f64::from(end.y - center.y));
    let determinant = x1 * x1 * y2 * y2 - x2 * x2 * y1 * y1;
    let ellipse = (determinant.abs() > f64::EPSILON)
        .then(|| {
            (
                (y2 * y2 - y1 * y1) / determinant,
                (x1 * x1 - x2 * x2) / determinant,
            )
        })
        .filter(|(across, down)| *across > 0.0 && *down > 0.0);
    let (across, down) = match ellipse {
        Some((across, down)) => (1.0 / across.sqrt(), 1.0 / down.sqrt()),
        None => {
            let radius = (x1.hypot(y1) + x2.hypot(y2)) / 2.0;
            (radius, radius)
        }
    };
    let (across, down) = (across.round() as i32, down.round() as i32);
    [
        ForeignPoint::new(center.x - across, center.y - down),
        ForeignPoint::new(center.x + across, center.y + down),
        start,
        end,
    ]
}

/// Every `(x,y)` in a record, turned over so y points down.
fn points(fields: &str, line: usize) -> Result<Vec<ForeignPoint>, ForeignParseError> {
    let mut points = Vec::new();
    let mut rest = unquoted(fields);
    while let Some(open) = rest.find('(') {
        let close = rest[open..]
            .find(')')
            .map(|offset| open + offset)
            .ok_or_else(|| ForeignParseError::new(line, "a point is never closed"))?;
        let (x, y) = rest[open + 1..close]
            .split_once(',')
            .ok_or_else(|| ForeignParseError::new(line, "a point needs two coordinates"))?;
        let parse = |text: &str| {
            text.trim()
                .parse::<i32>()
                .ok()
                .filter(|value| value.abs() <= 100_000_000)
                .ok_or_else(|| {
                    ForeignParseError::new(line, format!("`{text}` is not a coordinate"))
                })
        };
        points.push(ForeignPoint::new(parse(x)?, -parse(y)?));
        rest = &rest[close + 1..];
    }
    Ok(points)
}

fn first_two(points: &[ForeignPoint], line: usize) -> Result<[ForeignPoint; 2], ForeignParseError> {
    match points {
        [a, b, ..] => Ok([*a, *b]),
        _ => Err(ForeignParseError::new(line, "a wire needs two points")),
    }
}

/// The bare words after the last point of a record, before its strings.
fn numbers_after_points(fields: &str) -> Vec<String> {
    let text = unquoted(fields);
    let start = text.rfind(')').map_or(0, |index| index + 1);
    text[start..]
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect()
}

/// The record with its quoted strings cut off.
fn unquoted(fields: &str) -> &str {
    fields.find('"').map_or(fields, |index| &fields[..index])
}

/// The quoted strings of a record, with `\n` as a line break. QSPICE writes a
/// string's own quotes unescaped, so the strings run from the record's first
/// quote to its last, and only a quote, spaces and a quote divide two.
fn quoted(fields: &str) -> Vec<String> {
    let (Some(first), Some(last)) = (fields.find('"'), fields.rfind('"')) else {
        return Vec::new();
    };
    if last <= first {
        return Vec::new();
    }
    let mut strings = Vec::new();
    let mut rest = &fields[first + 1..last];
    loop {
        let divider = rest.char_indices().find_map(|(index, character)| {
            if character != '"' {
                return None;
            }
            let after = &rest[index + 1..];
            let spaces = after.len() - after.trim_start().len();
            (spaces > 0 && after[spaces..].starts_with('"'))
                .then_some((index, index + 1 + spaces + 1))
        });
        match divider {
            Some((end, next)) => {
                strings.push(clean_text(&rest[..end]));
                rest = &rest[next..];
            }
            None => {
                strings.push(clean_text(rest));
                return strings;
            }
        }
    }
}

/// A string's text: `\n` is a line break, and the byte-order mark QSPICE
/// sometimes writes at the start is dropped.
fn clean_text(text: &str) -> String {
    text.trim_start_matches('\u{FEFF}')
        .trim_start_matches("\u{EF}\u{BB}\u{BF}")
        .replace("\\n", "\n")
}
