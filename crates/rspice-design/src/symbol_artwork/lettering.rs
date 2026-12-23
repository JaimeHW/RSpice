//! The text a symbol letters: its pins' names, and the signs that say what a
//! block does.
//!
//! An artwork's drawing turns and mirrors with its part; its letters are to
//! be read, so they stay level. Each `<text>` hangs off a point of the
//! drawing and lies to one side of it. The point and the side turn with the
//! part and the letters do not: the name of a pin on the left of a block
//! starts at the block's edge, and turned a quarter it hangs centred under
//! the block's top edge.
//!
//! Side by side under an edge, names need more room than they do down it.
//! Where the drawing leaves too little, `data-turned` gives the point a run
//! hangs off on a part turned a quarter, in the drawing's own coordinates,
//! and `data-turned-size` the size it is set in there. A run whose id starts
//! with `still` stays where it is drawn, whichever way the part is turned.

use super::error::SymbolError;
use super::placement::Placement;
use super::types::Symbol;
use crate::schematic::label_layout::{
    CAP_HEIGHT_EM, LINE_BOX_EM, LayoutPoint, PlacedText, TEXT_ASCENT_EM, TextEdge,
};
use usvg::roxmltree::{Document, Node, ParsingOptions};

/// How far each letter of the monospaced face advances, in em.
const MONO_ADVANCE_EM: f32 = 0.6;
const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
/// How far a plus, a minus and a division sign stand centred above their
/// baseline in Plex, in em: its mathematical axis.
const MATHS_AXIS_EM: f32 = 0.305;
/// How far over its capitals a run's bar stands, and how far inside each end
/// of the run the bar stops, in em.
const BAR_RISE_EM: f32 = 0.16;
const BAR_INSET_EM: f32 = 0.06;

/// One run of text an artwork letters in the monospaced face, in its view
/// box's coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolLetters {
    text: String,
    medium: bool,
    opacity: f32,
    barred: bool,
    /// The side of its point the run lies on, on each axis: 1 to the right
    /// of it or below it, -1 to the left or above, 0 centred on it.
    side: (f32, f32),
    /// What stands on the point of a run centred on it from top to bottom:
    /// that height above the baseline, in em.
    middle_em: f32,
    level: Hang,
    /// Where the run hangs on a part turned a quarter.
    turned: Hang,
    /// Whether the run stays where it is drawn as the part turns.
    still: bool,
}

/// The point a run hangs off, and the size it is set in.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hang {
    at: (f32, f32),
    size: f32,
}

/// A run of a symbol's letters as one placed instance sets it, in schematic
/// units about the instance's position.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedLetters {
    pub text: String,
    /// Set in the face's medium weight rather than its regular one.
    pub medium: bool,
    /// How strongly the run is inked, of the symbol's own ink.
    pub opacity: f32,
    pub size: f32,
    pub placed: PlacedText,
    /// The ends of the bar over the run, which marks a name active low.
    pub bar: Option<[LayoutPoint; 2]>,
}

impl Symbol {
    /// The letters an instance sets when its drawing is placed as
    /// [`placed_runs`](Self::placed_runs) places it.
    pub fn placed_letters(
        &self,
        target_width: f32,
        target_height: f32,
        rotation_degrees: i32,
        mirror_h: bool,
        mirror_v: bool,
    ) -> Vec<PlacedLetters> {
        let placement = Placement::new(
            self,
            target_width,
            target_height,
            rotation_degrees,
            mirror_h,
            mirror_v,
        );
        self.letters
            .iter()
            .map(|run| run.placed(&placement))
            .collect()
    }
}

impl SymbolLetters {
    fn placed(&self, placement: &Placement) -> PlacedLetters {
        let hang = if placement.is_quarter_turn() && !self.still {
            self.turned
        } else {
            self.level
        };
        let size = hang.size * placement.scale();
        let ((x, y), (across, down)) = if self.still {
            (placement.still(hang.at.0, hang.at.1), self.side)
        } else {
            (
                placement.point(hang.at.0, hang.at.1),
                placement.direction(self.side),
            )
        };
        let baseline = y + size
            * if down > 0.5 {
                CAP_HEIGHT_EM
            } else if down < -0.5 {
                0.0
            } else {
                self.middle_em
            };
        let horizontal = if across > 0.5 {
            TextEdge::Start
        } else if across < -0.5 {
            TextEdge::End
        } else {
            TextEdge::Center
        };
        let bar = self.barred.then(|| {
            let width = self.width(size);
            let start = match horizontal {
                TextEdge::Start => x,
                TextEdge::Center => x - 0.5 * width,
                TextEdge::End => x - width,
            };
            let inset = BAR_INSET_EM * size;
            let y = baseline - (CAP_HEIGHT_EM + BAR_RISE_EM) * size;
            [
                LayoutPoint::new(start + inset, y),
                LayoutPoint::new(start + width - inset, y),
            ]
        });
        PlacedLetters {
            text: self.text.clone(),
            medium: self.medium,
            opacity: self.opacity,
            size,
            placed: PlacedText {
                // The middle of the line box whose baseline that is.
                anchor: LayoutPoint::new(x, baseline + (0.5 * LINE_BOX_EM - TEXT_ASCENT_EM) * size),
                horizontal,
                vertical: TextEdge::Center,
                upward: false,
            },
            bar,
        }
    }

    fn width(&self, size: f32) -> f32 {
        self.text.chars().count() as f32 * MONO_ADVANCE_EM * size
    }
}

/// Reads the text an artwork letters. Lettering this cannot set as the
/// artwork asks is refused: the SVG parser drops every text element, so the
/// symbol would draw without it and nothing would say so.
pub(super) fn read_letters(svg: &str) -> Result<Vec<SymbolLetters>, SymbolError> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    // A document that does not parse is refused by the SVG parser itself.
    let Ok(document) = Document::parse_with_options(svg, options) else {
        return Ok(Vec::new());
    };
    document
        .descendants()
        .filter(|node| {
            node.tag_name().namespace() == Some(SVG_NAMESPACE)
                && matches!(node.tag_name().name(), "text" | "flowRoot")
        })
        .map(|node| {
            read_run(node).map_err(|reason| {
                let text: String = node
                    .descendants()
                    .filter(Node::is_text)
                    .filter_map(|text| text.text())
                    .collect();
                SymbolError::ParseError(format!(
                    "the text \"{}\" {reason}",
                    text.split_whitespace().collect::<Vec<_>>().join(" ")
                ))
            })
        })
        .collect()
}

/// The attributes a run may carry itself. It takes its font from its groups
/// as well, and is drawn in the symbol's ink whatever it is filled with.
const RUN_ATTRIBUTES: [&str; 13] = [
    "id",
    "x",
    "y",
    "text-anchor",
    "dominant-baseline",
    "text-decoration",
    "font-family",
    "font-size",
    "font-weight",
    "fill",
    "fill-opacity",
    "data-turned",
    "data-turned-size",
];

fn read_run(node: Node<'_, '_>) -> Result<SymbolLetters, String> {
    if node.tag_name().name() != "text" || node.children().any(|child| !child.is_text()) {
        return Err("must be one plain run".to_owned());
    }
    if let Some(unread) = node
        .attributes()
        .find(|attribute| !RUN_ATTRIBUTES.contains(&attribute.name()))
    {
        return Err(format!("has an unread {}", unread.name()));
    }
    if node
        .ancestors()
        .any(|group| group.has_attribute("transform") || group.has_attribute("style"))
    {
        return Err("stands in a transformed or styled group".to_owned());
    }
    let still = match node.attribute("id") {
        None => false,
        Some(id) if id.starts_with("still") => true,
        Some(id) => return Err(format!("has the unread id \"{id}\"")),
    };
    if still && node.has_attribute("data-turned") {
        return Err("stays where it is drawn but has a data-turned".to_owned());
    }
    let text = node.text().unwrap_or_default().trim().to_owned();
    if text.is_empty() {
        return Err("is empty".to_owned());
    }
    let inherited = |name| node.ancestors().find_map(|group| group.attribute(name));
    let number = |name: &str, value: &str| {
        value
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|number| number.is_finite())
            .ok_or_else(|| format!("has no {name} in \"{value}\""))
    };
    let own = |name| {
        node.attribute(name)
            .ok_or_else(|| format!("has no {name}"))
            .and_then(|value| number(name, value))
    };
    if inherited("font-family") != Some("monospace") {
        return Err("is not in a monospace font".to_owned());
    }
    let size = number(
        "font-size",
        inherited("font-size").ok_or("has no font-size")?,
    )?;
    let level = Hang {
        at: (own("x")?, own("y")?),
        size,
    };
    let turned = Hang {
        at: match node.attribute("data-turned") {
            Some(point) => {
                let (x, y) = point
                    .split_once(' ')
                    .ok_or("has no point in its data-turned")?;
                (number("data-turned", x)?, number("data-turned", y)?)
            }
            None => level.at,
        },
        size: inherited("data-turned-size")
            .map_or(Ok(size), |value| number("data-turned-size", value))?,
    };
    if level.size <= 0.0 || turned.size <= 0.0 {
        return Err("has no size".to_owned());
    }
    let across = match node.attribute("text-anchor") {
        None | Some("start") => 1.0,
        Some("middle") => 0.0,
        Some("end") => -1.0,
        Some(other) => return Err(format!("has the unread text-anchor \"{other}\"")),
    };
    let (down, middle_em) = match node.attribute("dominant-baseline") {
        None | Some("alphabetic") => (-1.0, 0.5 * CAP_HEIGHT_EM),
        Some("central") => (0.0, 0.5 * CAP_HEIGHT_EM),
        Some("mathematical") => (0.0, MATHS_AXIS_EM),
        Some("hanging") => (1.0, 0.5 * CAP_HEIGHT_EM),
        Some(other) => return Err(format!("has the unread dominant-baseline \"{other}\"")),
    };
    Ok(SymbolLetters {
        text,
        medium: match inherited("font-weight") {
            None | Some("400") => false,
            Some("500") => true,
            Some(other) => return Err(format!("has the unread font-weight \"{other}\"")),
        },
        opacity: inherited("fill-opacity")
            .map_or(Ok(1.0), |value| number("fill-opacity", value))?,
        barred: match node.attribute("text-decoration") {
            None => false,
            Some("overline") => true,
            Some(other) => return Err(format!("has the unread text-decoration \"{other}\"")),
        },
        side: (across, down),
        middle_em,
        level,
        turned,
        still,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{SymbolLibrary, parser::parse_svg};
    use super::*;

    const TURNS: [(i32, bool); 8] = [
        (0, false),
        (90, false),
        (180, false),
        (270, false),
        (0, true),
        (90, true),
        (180, true),
        (270, true),
    ];

    fn letters(symbol: &Symbol, (degrees, mirrored): (i32, bool)) -> Vec<PlacedLetters> {
        symbol.placed_letters(symbol.width(), symbol.height(), degrees, mirrored, false)
    }

    /// The box a run's ink takes: `[left, top, right, bottom]`.
    fn ink_of(run: &PlacedLetters) -> [f32; 4] {
        let width = run.text.chars().count() as f32 * MONO_ADVANCE_EM * run.size;
        let left = match run.placed.horizontal {
            TextEdge::Start => run.placed.anchor.x,
            TextEdge::Center => run.placed.anchor.x - 0.5 * width,
            TextEdge::End => run.placed.anchor.x - width,
        };
        let baseline = run.placed.anchor.y - (0.5 * LINE_BOX_EM - TEXT_ASCENT_EM) * run.size;
        let bearing = 0.05 * run.size;
        [
            left + bearing,
            run.bar
                // A bar is a stroke one unit wide.
                .map_or(baseline - CAP_HEIGHT_EM * run.size, |[start, _]| {
                    start.y - 0.5
                }),
            left + width - bearing,
            // A capital Q's tail is the only stroke below the line.
            baseline
                + if run.text.contains('Q') {
                    0.17 * run.size
                } else {
                    0.0
                },
        ]
    }

    /// How far a point lies from a box: 0 inside it.
    fn from_box((x, y): (f32, f32), [left, top, right, bottom]: [f32; 4]) -> f32 {
        let across = (left - x).max(x - right).max(0.0);
        let down = (top - y).max(y - bottom).max(0.0);
        across.hypot(down)
    }

    /// A pin's name lies on the inner side of its pin at every turn, level,
    /// and the bar over it goes with it.
    #[test]
    fn a_pins_name_keeps_to_its_pin_and_stays_level() {
        let symbol = parse_svg(
            r#"<svg viewBox="0 0 40 40" xmlns="http://www.w3.org/2000/svg">
                <path d="M 0,10 H 10 V 40 H 40 V 0 H 10 V 10" stroke="black"/>
                <text x="12" y="10" dominant-baseline="central" text-decoration="overline" font-family="monospace" font-size="10">CLR</text>
            </svg>"#,
        )
        .expect("a lettered symbol");
        use TextEdge::{Center, End, Start};
        for (turn, at, horizontal) in [
            ((0, false), (-8.0, -10.0), Start),
            ((90, false), (10.0, -8.0), Center),
            ((180, false), (8.0, 10.0), End),
            ((270, false), (-10.0, 8.0), Center),
            ((0, true), (8.0, -10.0), End),
            ((90, true), (10.0, 8.0), Center),
        ] {
            let run = letters(&symbol, turn).remove(0);
            assert_eq!(run.placed.horizontal, horizontal, "{turn:?}");
            assert!(!run.placed.upward);
            let [left, _, right, bottom] = ink_of(&run);
            let top = bottom - CAP_HEIGHT_EM * 10.0;
            let hung = (
                match horizontal {
                    Start => left - 0.5,
                    Center => 0.5 * (left + right),
                    End => right + 0.5,
                },
                match turn {
                    (90, false) => top,
                    (270, false) | (90, true) => bottom,
                    _ => 0.5 * (top + bottom),
                },
            );
            assert!(
                (hung.0 - at.0).hypot(hung.1 - at.1) < 0.01,
                "{turn:?}: hangs at {hung:?}, not {at:?}"
            );
            let [start, end] = run.bar.expect("the bar over it");
            assert!(start.y == end.y && start.y < top && start.x > left && end.x < right);
        }
    }

    /// At every turn, mirrored or not, a symbol's letters stand inside its
    /// box and clear of its drawing and of each other.
    #[test]
    fn every_symbols_letters_stand_clear_at_every_turn() {
        // From the middle of a stroke one unit wide: half a unit clear of it.
        const OFF_A_LINE: f32 = 1.0;
        const APART: f32 = 1.5;
        let library = SymbolLibrary::load_embedded().expect("library loads");
        let mut crossed = Vec::new();
        for name in library.asset_names() {
            let symbol = library.get_asset(&name).expect("asset");
            for turn in TURNS {
                let runs = letters(symbol, turn);
                let (width, height) = if turn.0 % 180 == 0 {
                    (symbol.width(), symbol.height())
                } else {
                    (symbol.height(), symbol.width())
                };
                let drawn =
                    symbol.placed_runs(symbol.width(), symbol.height(), turn.0, turn.1, false);
                for (index, run) in runs.iter().enumerate() {
                    let ink = ink_of(run);
                    if ink[0].min(-ink[2]) < -0.5 * width || ink[1].min(-ink[3]) < -0.5 * height {
                        crossed.push(format!("{name} {turn:?}: {} leaves the box", run.text));
                    }
                    let nearest = drawn
                        .iter()
                        .flat_map(|path| path.points.windows(2))
                        .flat_map(|ends| {
                            let ((x, y), (to_x, to_y)) = (ends[0], ends[1]);
                            let steps = ((to_x - x).hypot(to_y - y) * 4.0).ceil().max(1.0);
                            (0..=steps as usize).map(move |step| {
                                let along = step as f32 / steps;
                                (x + along * (to_x - x), y + along * (to_y - y))
                            })
                        })
                        .map(|point| from_box(point, ink))
                        .fold(f32::MAX, f32::min);
                    if nearest < OFF_A_LINE {
                        crossed.push(format!(
                            "{name} {turn:?}: {} is {nearest:.2} from a line",
                            run.text
                        ));
                    }
                    for other in &runs[index + 1..] {
                        let theirs = ink_of(other);
                        let across = (theirs[0] - ink[2]).max(ink[0] - theirs[2]);
                        let down = (theirs[1] - ink[3]).max(ink[1] - theirs[3]);
                        if across.max(down) < APART {
                            crossed.push(format!(
                                "{name} {turn:?}: {} meets {}",
                                run.text, other.text
                            ));
                        }
                    }
                }
            }
        }
        assert!(crossed.is_empty(), "{}", crossed.join("\n"));
    }
}
