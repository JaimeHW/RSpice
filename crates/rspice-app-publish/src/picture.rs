//! One sheet as a picture made of pixels, for where no page draws it.

use std::fmt::Write as _;

use egui::Color32;
use rspice_hardcopy::render::{PICTURE_MONO, PICTURE_SANS, svg_to_png};
use rspice_publication::format::{Align, Drawing, Ink, Item, Shape, Step};

/// What a picture of a sheet looks like. Every size is in pixels.
pub(crate) struct Look {
    pub ground: Color32,
    pub colour: fn(Ink) -> Color32,
    /// The least width of a line.
    pub thinnest: fn(Ink) -> f64,
    /// Letters that are smaller are left out.
    pub smallest_letters: f64,
}

/// The pixels that a thousandth of a grid step takes when `sheet` fills
/// `room` and no grid step takes more than `widest_step`.
pub(crate) fn scale_to_fit(sheet: &Drawing, room: [f64; 2], widest_step: f64) -> f64 {
    let [_, _, width, height] = sheet.bounds.map(f64::from);
    (room[0] / width.max(1.0))
        .min(room[1] / height.max(1.0))
        .min(widest_step / 1000.0)
}

/// `sheet` in the middle of a PNG of `size`.
pub(crate) fn draw(
    sheet: &Drawing,
    size: [u32; 2],
    scale: f64,
    look: &Look,
) -> Result<Vec<u8>, String> {
    let [width, height] = size;
    svg_to_png(&svg(sheet, size, scale, look), width, height).map_err(|error| error.to_string())
}

fn svg(sheet: &Drawing, [width, height]: [u32; 2], scale: f64, look: &Look) -> String {
    let [left, top, across, down] = sheet.bounds.map(f64::from);
    let x = f64::from(width) / 2.0 - (left + across / 2.0) * scale;
    let y = f64::from(height) / 2.0 - (top + down / 2.0) * scale;
    let ground = hex(look.ground);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\">\
         <rect width=\"{width}\" height=\"{height}\" fill=\"{ground}\"/>\
         <g transform=\"translate({x} {y}) scale({scale})\" stroke-linecap=\"round\" \
         stroke-linejoin=\"round\" font-family=\"{PICTURE_SANS}\">"
    );
    for item in &sheet.items {
        let shapes = match item {
            Item::Part { shapes, .. } | Item::Net { shapes, .. } | Item::Other { shapes } => shapes,
        };
        for shape in shapes {
            draw_shape(&mut svg, shape, scale, look);
        }
    }
    svg.push_str("</g></svg>");
    svg
}

fn hex(colour: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", colour.r(), colour.g(), colour.b())
}

/// How wide a shape is.
fn across(steps: &[Step]) -> f64 {
    let ends = steps.iter().filter_map(|step| match step {
        Step::Move([x, _]) | Step::Line([x, _]) | Step::Curve([.., x, _]) => Some(f64::from(*x)),
        Step::Close => None,
    });
    let (least, most) = ends.fold((f64::INFINITY, f64::NEG_INFINITY), |(least, most), x| {
        (least.min(x), most.max(x))
    });
    (most - least).max(0.0)
}

fn draw_shape(svg: &mut String, shape: &Shape, scale: f64, look: &Look) {
    match shape {
        Shape::Path {
            ink,
            steps,
            width,
            filled,
            dash,
        } => {
            let colour = hex((look.colour)(*ink));
            svg.push_str("<path d=\"");
            for step in steps {
                let _ = match step {
                    Step::Move([x, y]) => write!(svg, "M{x} {y}"),
                    Step::Line([x, y]) => write!(svg, "L{x} {y}"),
                    Step::Curve([a, b, c, d, x, y]) => write!(svg, "C{a} {b} {c} {d} {x} {y}"),
                    Step::Close => write!(svg, "Z"),
                };
            }
            let fill = if *filled { colour.as_str() } else { "none" };
            let _ = write!(svg, "\" fill=\"{fill}\"");
            let thinnest = (look.thinnest)(*ink) / scale;
            let width = match ink {
                // A junction reads apart from a crossing at every scale.
                Ink::Junction => (2.5 * thinnest - across(steps)).max(0.0),
                _ if *width > 0 => f64::from(*width).max(thinnest),
                _ => 0.0,
            };
            if width > 0.0 {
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
            if f64::from(*size) * scale < look.smallest_letters {
                return;
            }
            let anchor = match align {
                Align::Start => "start",
                Align::Middle => "middle",
                Align::End => "end",
            };
            let _ = write!(
                svg,
                "<text x=\"{x}\" y=\"{y}\" font-size=\"{size}\" fill=\"{}\" \
                 text-anchor=\"{anchor}\"",
                hex((look.colour)(*ink))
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
