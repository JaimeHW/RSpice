//! The picture that a chat or a forum shows beside the link to the page.

use std::fmt::Write as _;

use rspice_hardcopy::render::{PICTURE_MONO, PICTURE_SANS, svg_to_png};
use rspice_publication::format::{Align, Drawing, Ink, Item, Shape, Step};

const WIDTH: u32 = 1200;
const HEIGHT: u32 = 630;
/// Around the drawing, in pixels.
const RIM: f64 = 36.0;
/// The most pixels a grid step takes: a circuit of three parts does not fill
/// the picture.
const WIDEST_STEP: f64 = 30.0;

/// The sheet as the page shows it on a screen, as a PNG.
pub(crate) fn draw(sheet: &Drawing) -> Result<Vec<u8>, String> {
    svg_to_png(&svg(sheet), WIDTH, HEIGHT).map_err(|error| error.to_string())
}

fn svg(sheet: &Drawing) -> String {
    let [left, top, width, height] = sheet.bounds.map(f64::from);
    let (room_across, room_down) = (f64::from(WIDTH) - 2.0 * RIM, f64::from(HEIGHT) - 2.0 * RIM);
    let scale = (room_across / width.max(1.0))
        .min(room_down / height.max(1.0))
        .min(WIDEST_STEP / 1000.0);
    let x = f64::from(WIDTH) / 2.0 - (left + width / 2.0) * scale;
    let y = f64::from(HEIGHT) / 2.0 - (top + height / 2.0) * scale;
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{WIDTH}\" height=\"{HEIGHT}\">\
         <rect width=\"{WIDTH}\" height=\"{HEIGHT}\" fill=\"#0d1317\"/>\
         <g transform=\"translate({x} {y}) scale({scale})\" stroke-linecap=\"round\" \
         stroke-linejoin=\"round\" font-family=\"{PICTURE_SANS}\">"
    );
    for item in &sheet.items {
        let shapes = match item {
            Item::Part { shapes, .. } | Item::Net { shapes, .. } | Item::Other { shapes } => shapes,
        };
        for shape in shapes {
            draw_shape(&mut svg, shape, scale);
        }
    }
    svg.push_str("</g></svg>");
    svg
}

fn draw_shape(svg: &mut String, shape: &Shape, scale: f64) {
    match shape {
        Shape::Path {
            ink,
            steps,
            width,
            filled,
            dash,
        } => {
            let colour = colour(*ink);
            svg.push_str("<path d=\"");
            for step in steps {
                let _ = match step {
                    Step::Move([x, y]) => write!(svg, "M{x} {y}"),
                    Step::Line([x, y]) => write!(svg, "L{x} {y}"),
                    Step::Curve([a, b, c, d, x, y]) => write!(svg, "C{a} {b} {c} {d} {x} {y}"),
                    Step::Close => write!(svg, "Z"),
                };
            }
            let fill = if *filled { colour } else { "none" };
            let _ = write!(svg, "\" fill=\"{fill}\"");
            if *width > 0 {
                // A line is never thinner than the page draws it.
                let width = f64::from(*width).max(1.2 / scale);
                let _ = write!(svg, " stroke=\"{colour}\" stroke-width=\"{width}\"");
            }
            if !dash.is_empty() {
                let dash: Vec<String> = dash.iter().map(i32::to_string).collect();
                let _ = write!(svg, " stroke-dasharray=\"{}\"", dash.join(" "));
            }
            svg.push_str("/>");
        }
        Shape::Text {
            ink,
            at: [x, y],
            text,
            size,
            align,
            turn,
            mono,
            bold,
            bar,
        } => {
            let anchor = match align {
                Align::Start => "start",
                Align::Middle => "middle",
                Align::End => "end",
            };
            let _ = write!(
                svg,
                "<text x=\"{x}\" y=\"{y}\" font-size=\"{size}\" fill=\"{}\" \
                 text-anchor=\"{anchor}\"",
                colour(*ink)
            );
            if *turn != 0 {
                let _ = write!(svg, " transform=\"rotate({turn} {x} {y})\"");
            }
            if *mono {
                let _ = write!(svg, " font-family=\"{PICTURE_MONO}\"");
            }
            if *bold {
                svg.push_str(" font-weight=\"600\"");
            }
            if *bar {
                svg.push_str(" text-decoration=\"overline\"");
            }
            svg.push('>');
            for letter in text.chars() {
                match letter {
                    '&' => svg.push_str("&amp;"),
                    '<' => svg.push_str("&lt;"),
                    '>' => svg.push_str("&gt;"),
                    letter if letter.is_control() => svg.push(' '),
                    letter => svg.push(letter),
                }
            }
            svg.push_str("</text>");
        }
    }
}

/// The page's colours on a screen.
fn colour(ink: Ink) -> &'static str {
    match ink {
        Ink::Wire | Ink::Bus | Ink::Junction => "#5a8a88",
        Ink::Symbol | Ink::Pin => "#cbd2d7",
        Ink::PartName => "#e6e9eb",
        Ink::PartValue => "#a3aab0",
        Ink::NetName => "#dcb155",
        Ink::PinName => "#93999e",
        Ink::Directive | Ink::Comment => "#8d959b",
        Ink::Frame => "#4b5963",
    }
}
