//! Every part the Component shelf offers, measured as the canvas draws it:
//! each terminal's lead runs one pin length straight in from the terminal
//! and ends on the body.

use super::{Symbol, SymbolLibrary};
use crate::schematic::component::Component;
use crate::schematic::component_category::ComponentCategory;
use crate::schematic::component_palette::{PaletteRow, palette_rows};
use crate::schematic::component_type::ComponentType;
use crate::schematic::converter_catalog::{converter_block_symbol, converter_library_binding};
use crate::schematic::device_catalog::builtin_xspice_library_binding;
use crate::schematic::functional_catalog::{conform_functional_inputs, functional_library_binding};
use crate::symbol::SYMBOL_PIN_LENGTH;
use crate::symbol_generation::lead_inner;
use rspice_design_model::Point;

/// How near, in symbol units, two points are one: the tolerance the
/// library matches artwork leads to terminals with.
const TOUCH: f32 = 0.25;

type Xy = (f32, f32);

/// Parts whose leads keep the lengths their customary drawing gives them
/// rather than one pin length: discrete devices drawn to their usual
/// proportions on terminals placed designs already wire to, the curved back
/// of the OR family, an OTA's bias pin on the triangle's slant, and the
/// ideal op-amp, whose box leaves its triangle too short for longer leads.
/// Whether these change awaits a ruling.
const CUSTOMARY_LEADS: &[&str] = &[
    "Port",
    "Ground",
    "Earth Ground",
    "Chassis Ground",
    "Resistor",
    "Capacitor",
    "Polarized Capacitor",
    "Inductor",
    "Memristor",
    "Potentiometer",
    "Crystal",
    "Battery",
    "Electronic Load",
    "Diode",
    "Zener Diode",
    "Schottky Diode",
    "LED",
    "NMOS",
    "PMOS",
    "NMOS SOI",
    "PMOS SOI",
    "NPN BJT",
    "PNP BJT",
    "NPN BJT (substrate)",
    "PNP BJT (substrate)",
    "NPN BJT (thermal)",
    "PNP BJT (thermal)",
    "N-JFET",
    "P-JFET",
    "N-MESFET",
    "P-MESFET",
    "N-VDMOS",
    "P-VDMOS",
    "DIAC",
    "SCR",
    "TRIAC",
    "IGBT",
    "Ideal Op-Amp",
    "OTA",
    "I-Switch (W)",
    "Expression Switch (S)",
    "OR Gate",
    "NOR Gate",
    "XOR Gate",
    "XNOR Gate",
    "Transformer",
    "Saturable Inductor",
    "Transmission Line",
    "Lossy Transmission Line",
    "Coupled Transmission Line",
    "RF Port",
    "Coupled Microstrip Line",
    "Microstrip Line",
    "Microstrip Open",
    "Varistor",
    "Fuse",
    "Loop Probe",
    "Differential Loop Probe",
];

/// Parts whose control leads stand open beside their + and - marks, as a
/// sensed voltage is drawn.
const OPEN_CONTROL_LEADS: &[&str] = &["V-Switch (S)"];

/// Whether `part`, perhaps at an input count, is the part `listed` names.
fn names(listed: &[&str], part: &str) -> bool {
    listed
        .iter()
        .any(|name| part == *name || part.starts_with(&format!("{name} with ")))
}

/// A part as the canvas draws it unturned at the origin: each stroked
/// element as its runs, each filled mark (a dot, an arrowhead, a contact) as
/// its outline, and the terminals its leads must reach.
struct Drawing {
    name: String,
    elements: Vec<Vec<Vec<Xy>>>,
    marks: Vec<Vec<Vec<Xy>>>,
    terminals: Vec<(String, Xy)>,
}

/// Every part the shelf offers and keeps: each primitive, functional part
/// at each input count it takes, converter and microstrip. The other code
/// models are leaving the shelf, and a supply is a net flag, not a part.
fn shelf_parts() -> Vec<(String, Component)> {
    let mut parts = Vec::new();
    for category in ComponentCategory::ALL {
        for row in palette_rows(category) {
            let at = Point::origin();
            match row {
                PaletteRow::Primitive(entry) if !entry.kind.is_xspice() => {
                    let mut component = Component::new(1, entry.kind, at);
                    component.symbol_variant = entry.variant.map(str::to_owned);
                    parts.push((entry.label.to_owned(), component));
                }
                PaletteRow::Functional(descriptor) => {
                    let counts = descriptor
                        .inputs
                        .map_or(0..=0, |inputs| inputs.fewest..=inputs.most);
                    for inputs in counts {
                        let mut component = Component::new(1, ComponentType::CellInstance, at)
                            .with_library_cell(functional_library_binding(descriptor));
                        let mut name = descriptor.display_name.to_owned();
                        if inputs > 0 {
                            component.params = format!("INPUTS={inputs}");
                            conform_functional_inputs(&mut component).expect("a count it takes");
                            name = format!("{name} with {inputs} inputs");
                        }
                        parts.push((name, component));
                    }
                }
                PaletteRow::Converter(descriptor) => parts.push((
                    descriptor.display_name.to_owned(),
                    Component::new(1, ComponentType::CellInstance, at)
                        .with_library_cell(converter_library_binding(descriptor)),
                )),
                PaletteRow::Xspice(descriptor)
                    if descriptor.symbol_asset.contains("microstrip") =>
                {
                    parts.push((
                        descriptor.display_name.to_owned(),
                        Component::new(1, ComponentType::CellInstance, at).with_library_cell(
                            builtin_xspice_library_binding(descriptor).expect("binding"),
                        ),
                    ));
                }
                _ => {}
            }
        }
    }
    parts
}

/// One drawn element of `symbol` as an instance draws it at `width` x
/// `height`, moved by `offset`.
fn element_strokes(
    symbol: &Symbol,
    index: usize,
    width: f32,
    height: f32,
    offset: Xy,
) -> Vec<Vec<Xy>> {
    let alone = Symbol {
        paths: vec![symbol.paths[index].clone()],
        ..symbol.clone()
    };
    alone
        .placed_runs(width, height, 0, false, false)
        .into_iter()
        .map(|run| {
            run.points
                .into_iter()
                .map(|(x, y)| (x + offset.0, y + offset.1))
                .collect()
        })
        .collect()
}

fn xy(point: Point) -> Xy {
    (point.x as f32, point.y as f32)
}

/// What the canvas draws for `component`: its own artwork with any lead it
/// carries out to a terminal, a primitive's symbol, or a converter's block.
fn drawing(name: String, component: &Component, library: &SymbolLibrary) -> Drawing {
    let terminals = component
        .terminal_positions()
        .into_iter()
        .map(|(pin, point)| (pin.to_owned(), xy(point)))
        .collect();
    let (mut elements, mut marks) = (Vec::new(), Vec::new());
    if let Some(asset) = component.builtin_artwork() {
        let (width, height) = component.artwork_dimensions();
        let (width, height) = (width as f32, height as f32);
        assert!(
            library.artwork_fits(component, asset, width, height),
            "{name}: its artwork must end its leads on its terminals"
        );
        let symbol = library.get_asset(asset).expect("embedded asset");
        let offset = component.artwork_offset();
        for (index, path) in symbol.paths.iter().enumerate() {
            let strokes = element_strokes(symbol, index, width, height, offset);
            if path.filled {
                marks.push(strokes);
            } else {
                elements.push(strokes);
            }
        }
        for (edge, terminal) in component.artwork_lead_extensions() {
            elements.push(vec![vec![xy(edge), xy(terminal)]]);
        }
        for stroke in component.artwork_strokes() {
            let mut run = stroke.points.clone();
            if stroke.closed
                && let Some(&first) = run.first()
            {
                run.push(first);
            }
            elements.push(vec![run]);
        }
    } else if let Some(block) = component
        .library_cell
        .as_ref()
        .and_then(converter_block_symbol)
    {
        for (points, closed) in block.body_outline() {
            let mut run = points.into_iter().map(xy).collect::<Vec<_>>();
            if closed && let Some(&first) = run.first() {
                run.push(first);
            }
            elements.push(vec![run]);
        }
        for pin in &block.pins {
            let inner = lead_inner(pin.offset, pin.side, Some(block.body_bounds()));
            elements.push(vec![vec![xy(pin.offset), xy(inner)]]);
        }
    } else {
        let (symbol, rotation) = library
            .component_symbol(component)
            .unwrap_or_else(|| panic!("{name}: no symbol"));
        assert_eq!(rotation, 0, "{name}");
        for (index, path) in symbol.paths.iter().enumerate() {
            let strokes = element_strokes(
                symbol,
                index,
                symbol.target_width,
                symbol.target_height,
                (0.0, 0.0),
            );
            if path.filled {
                marks.push(strokes);
            } else {
                elements.push(strokes);
            }
        }
    }
    Drawing {
        name,
        elements,
        marks,
        terminals,
    }
}

fn distance(a: Xy, b: Xy) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn point_to_segment(point: Xy, (a, b): (Xy, Xy)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let along = if length == 0.0 {
        0.0
    } else {
        (((point.0 - a.0) * dx + (point.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    };
    distance(point, (a.0 + along * dx, a.1 + along * dy))
}

fn segments(run: &[Xy]) -> impl Iterator<Item = (Xy, Xy)> + '_ {
    run.windows(2).map(|pair| (pair[0], pair[1]))
}

/// The straight lead from `terminal`: how far it runs, and whether its inner
/// end meets anything else drawn. None when nothing drawn starts there. A
/// mark drawn on the lead, as a pivot's dot or a current's arrowhead, does
/// not end it; the first stroke that meets it does.
fn lead(drawing: &Drawing, terminal: Xy) -> Option<(f32, bool)> {
    let all = drawing
        .elements
        .iter()
        .flatten()
        .flat_map(|run| segments(run))
        .collect::<Vec<_>>();
    let starts_at = |segment: &(Xy, Xy), point: Xy| {
        if distance(segment.0, point) <= TOUCH {
            Some(segment.1)
        } else if distance(segment.1, point) <= TOUCH {
            Some(segment.0)
        } else {
            None
        }
    };
    let (first, mut end) = all
        .iter()
        .enumerate()
        .find_map(|(index, segment)| starts_at(segment, terminal).map(|far| (index, far)))?;
    let direction = |from: Xy, to: Xy| {
        let length = distance(from, to).max(f32::EPSILON);
        ((to.0 - from.0) / length, (to.1 - from.1) / length)
    };
    let heading = direction(terminal, end);
    let mut used = vec![first];
    // Straight on through every segment carrying the line further.
    while let Some((index, far)) = all.iter().enumerate().find_map(|(index, segment)| {
        if used.contains(&index) {
            return None;
        }
        let far = starts_at(segment, end)?;
        let step = direction(end, far);
        (distance(end, far) > TOUCH && (step.0 * heading.0 + step.1 * heading.1) > 0.9999)
            .then_some((index, far))
    }) {
        used.push(index);
        end = far;
    }
    // The lead stops at the first ink anything else draws on it: where a
    // line through a box enters the box, or where a body's edge crosses it.
    let reach = distance(terminal, end);
    let first_touch = all
        .iter()
        .enumerate()
        .filter(|(index, _)| !used.contains(index))
        .filter_map(|(_, segment)| touch_along(terminal, heading, reach, *segment))
        .filter(|&along| along > TOUCH)
        .min_by(f32::total_cmp);
    Some(match first_touch {
        Some(along) => (along, true),
        None => {
            let marked = drawing.marks.iter().flatten().any(|outline| {
                segments(outline).any(|segment| point_to_segment(end, segment) <= TOUCH)
                    || inside(end, outline)
            });
            (reach, marked)
        }
    })
}

/// Whether `point` lies inside the closed `outline`, by the crossings of a
/// ray from it.
fn inside(point: Xy, outline: &[Xy]) -> bool {
    segments(outline)
        .filter(|&(a, b)| (a.1 > point.1) != (b.1 > point.1))
        .filter(|&(a, b)| point.0 < a.0 + (point.1 - a.1) / (b.1 - a.1) * (b.0 - a.0))
        .count()
        % 2
        == 1
}

/// How far along the lead from `start`, heading `heading` for `reach`, the
/// segment first touches it, if it does.
fn touch_along(start: Xy, heading: Xy, reach: f32, (a, b): (Xy, Xy)) -> Option<f32> {
    let along = |point: Xy| (point.0 - start.0) * heading.0 + (point.1 - start.1) * heading.1;
    let across = |point: Xy| (point.0 - start.0) * -heading.1 + (point.1 - start.1) * heading.0;
    let on_lead = |point: Xy| {
        let at = along(point);
        (across(point).abs() <= TOUCH && (-TOUCH..=reach + TOUCH).contains(&at)).then_some(at)
    };
    let (across_a, across_b) = (across(a), across(b));
    let crossing = (across_a * across_b < 0.0).then(|| {
        let share = across_a / (across_a - across_b);
        along((a.0 + share * (b.0 - a.0), a.1 + share * (b.1 - a.1)))
    });
    [
        on_lead(a),
        on_lead(b),
        crossing.filter(|at| (-TOUCH..=reach + TOUCH).contains(at)),
    ]
    .into_iter()
    .flatten()
    .map(|at| at.clamp(0.0, reach))
    .min_by(f32::total_cmp)
}

/// Each part the shelf keeps draws every lead straight in from its terminal,
/// one pin length long, ending on the body: none longer or shorter than the
/// others, none left standing apart from the drawing.
#[test]
fn every_shelf_part_draws_each_lead_one_pin_length_onto_its_body() {
    let library = SymbolLibrary::load_embedded().expect("symbol library");
    let parts = shelf_parts();
    let (mut uneven, mut open) = (Vec::new(), Vec::new());
    for (name, component) in &parts {
        let drawing = drawing(name.clone(), component, &library);
        for (pin, terminal) in &drawing.terminals {
            let Some((length, meets)) = lead(&drawing, *terminal) else {
                panic!("{name}: {pin} has no lead");
            };
            if (length - SYMBOL_PIN_LENGTH as f32).abs() > TOUCH {
                uneven.push((
                    name.as_str(),
                    format!("{name}: {pin}'s lead is {length:.2} long"),
                ));
            }
            if !meets {
                open.push((
                    name.as_str(),
                    format!("{name}: {pin}'s lead ends apart from the body"),
                ));
            }
        }
    }
    assert!(!parts.is_empty(), "the shelf offers parts");
    for (findings, listed) in [(&uneven, CUSTOMARY_LEADS), (&open, OPEN_CONTROL_LEADS)] {
        let unlisted = findings
            .iter()
            .filter(|(part, _)| !names(listed, part))
            .map(|(_, finding)| finding.as_str())
            .collect::<Vec<_>>();
        assert!(unlisted.is_empty(), "{}", unlisted.join("\n"));
        for name in listed {
            assert!(
                findings.iter().any(|(part, _)| names(&[name], part)),
                "{name} draws as the rest do now, so it leaves the list"
            );
        }
    }
}
