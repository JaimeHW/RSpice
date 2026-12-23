//! Every part of the Component shelf, in every form its settings draw it
//! and in all eight placements, with the texts beside it judged against the
//! ink it draws.

use super::component::{Component, LibraryCellInstance};
use super::component_display::SchematicParameterLabelVisibility;
use super::component_type::ComponentType;
use super::converter_catalog::{ConverterShape, converter_binding, converter_parts};
use super::document::SchematicDocument;
use super::functional_catalog::{
    conform_functional_inputs, functional_library_binding, functional_parts, placement_value,
};
use super::generated_veriloga_catalog::{
    generated_veriloga_devices, generated_veriloga_library_binding,
};
use super::ink::{Ink, lettering_boxes, lettering_symbol, net_label_boxes, overlaps, part_ink};
use super::label_layout::{
    GLYPH_ADVANCE_EM, INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, LayoutPoint, LayoutRect,
    instance_text_placement, text_box,
};
use super::label_position::InstanceText;
use super::label_room::{SIDES, SheetInk};
use super::label_side::{LabelGround, side_on};
use super::net_label::NetLabel;
use super::nport_catalog::{NPortShape, nport_binding};
use super::redrawn_pins;
use super::rotation::Rotation;
use super::value_label::component_value_label;
use super::wire::Wire;
use rspice_design_model::Point;

/// Every part of the shelf, in each form its settings give it, by a name to
/// report it under.
fn shelf_parts() -> Vec<(String, Component)> {
    let mut parts = shaped_parts();
    parts.extend(block_parts());
    parts
}

/// A part that draws `binding`, its settings `params`.
fn placed(binding: LibraryCellInstance, params: &str) -> Component {
    let mut part = Component::new(1, ComponentType::CellInstance, Point::origin());
    part.name = "X1".to_owned();
    part.value = placement_value(&binding);
    params.clone_into(&mut part.params);
    let mut part = part.with_library_cell(binding);
    redrawn_pins::draw(&mut part);
    part
}

/// The primitives, functional parts and built-in Verilog-A models.
fn shaped_parts() -> Vec<(String, Component)> {
    let mut parts = Vec::new();
    for kind in ComponentType::ALL {
        // Ground letters no name, and a cell instance is one of those below.
        if !matches!(kind, ComponentType::CellInstance | ComponentType::Ground) {
            let mut part = Component::new(1, kind, Point::origin());
            part.name = "X1".to_owned();
            if part.value.trim().is_empty() {
                part.value = "Value".to_owned();
            }
            parts.push((format!("{kind:?}"), part));
        }
    }
    for descriptor in functional_parts() {
        let inputs = descriptor
            .inputs
            .into_iter()
            .flat_map(|range| (range.fewest..=range.most).map(|count| format!("INPUTS={count}")));
        let choices = descriptor.parameters.iter().flat_map(|parameter| {
            (parameter.choices.iter()).map(|choice| format!("{}={}", parameter.name, choice.label))
        });
        for params in std::iter::once(String::new()).chain(inputs).chain(choices) {
            let mut part = placed(functional_library_binding(descriptor), &params);
            if conform_functional_inputs(&mut part).is_ok() {
                parts.push((format!("{} {params}", descriptor.display_name), part));
            }
        }
    }
    for device in generated_veriloga_devices() {
        let binding = generated_veriloga_library_binding(device).expect("a compiled model");
        parts.push((device.model_name.to_owned(), placed(binding, "")));
    }
    parts
}

/// The converters and S-parameter blocks, drawn as boxes of rows of pins.
fn block_parts() -> Vec<(String, Component)> {
    let mut parts = Vec::new();
    for descriptor in converter_parts() {
        for bits in 1..=16 {
            for options in 0..16 {
                let shape = ConverterShape {
                    bits,
                    differential: options & 1 != 0,
                    reference_pins: options & 2 != 0,
                    clocked: options & 4 != 0,
                    current: options & 8 != 0,
                };
                let part = placed(converter_binding(descriptor, shape), "");
                parts.push((format!("{} {shape:?}", descriptor.display_name), part));
            }
        }
    }
    for ports in 1..=16 {
        for separate_returns in [false, true] {
            let shape = NPortShape {
                ports,
                separate_returns,
            };
            parts.push((format!("{shape:?}"), placed(nport_binding(shape), "")));
        }
    }
    parts
}

/// `part` in all eight ways it can stand.
fn placements(part: &Component) -> impl Iterator<Item = Component> + '_ {
    [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270]
        .into_iter()
        .flat_map(|rotation| [(rotation, false), (rotation, true)])
        .map(|(rotation, mirror_h)| {
            let mut placed = part.clone();
            (placed.rotation, placed.mirror_h) = (rotation, mirror_h);
            placed
        })
}

/// A wire run straight on from each of `part`'s pins, away from its body: a
/// pin at a corner takes one either way.
fn wires_on(part: &Component) -> Vec<Ink> {
    const LENGTH: f32 = 400.0;
    let (min_x, min_y, max_x, max_y) = {
        let (width, height) = part.symbol_dimensions();
        let (width, height) = if part.rotation.is_vertical() {
            (height, width)
        } else {
            (width, height)
        };
        let (x, y) = (part.pos.x as f32, part.pos.y as f32);
        let (half_width, half_height) = (width as f32 / 2.0, height as f32 / 2.0);
        (
            x - half_width,
            y - half_height,
            x + half_width,
            y + half_height,
        )
    };
    let mut wires = Vec::new();
    for (pin, tip) in part.terminal_positions() {
        let (x, y) = (tip.x as f32, tip.y as f32);
        let ways = [
            (x - min_x, LayoutPoint::new(x - LENGTH, y)),
            (max_x - x, LayoutPoint::new(x + LENGTH, y)),
            (y - min_y, LayoutPoint::new(x, y - LENGTH)),
            (max_y - y, LayoutPoint::new(x, y + LENGTH)),
        ];
        let drawn = wires.len();
        wires.extend(
            ways.into_iter()
                .filter(|(inside, _)| *inside < 0.5)
                .map(|(_, end)| Ink::Stroke(LayoutPoint::new(x, y), end)),
        );
        assert!(wires.len() > drawn, "pin {pin} of {part:?} is on its edge");
    }
    wires
}

/// Which net names put down on `parts`' pins, in all eight placements, cross
/// the part, its pins' names or its own name and value, with a wire run
/// straight on from every pin where `wired`. One is left out where what the
/// part itself draws and those wires leave it no side: no place of the name
/// and value would clear it.
fn crossed_net_names(parts: &[(String, Component)], wired: bool) -> Vec<String> {
    let everywhere = LayoutRect {
        min: LayoutPoint::new(-1.0e5, -1.0e5),
        max: LayoutPoint::new(1.0e5, 1.0e5),
    };
    let crosses = |ink: &[Ink], label: &NetLabel| {
        (net_label_boxes(label).into_iter()).any(|text| ink.iter().any(|ink| ink.meets(text)))
    };
    let mut crossed = Vec::new();
    for (shown, part) in parts {
        for part in placements(part) {
            let mut document = SchematicDocument::default();
            document.components.push(part.clone());
            let mut drawn = part_ink(&part, None);
            if wired {
                for ink in wires_on(&part) {
                    if let Ink::Stroke(from, to) = ink {
                        let id = 100 + document.wires.len() as u64;
                        let ends = [from, to].map(|at| Point::new(at.x as i32, at.y as i32));
                        document.wires.push(Wire::new(id, ends.to_vec()));
                    }
                    drawn.push(ink);
                }
            }
            let texts = lettering_boxes(
                &part,
                lettering_symbol(&part, || None),
                SchematicParameterLabelVisibility::NamesAndValues,
                |part| component_value_label(part).into_owned(),
            )
            .into_iter()
            .map(Ink::Letters)
            .collect::<Vec<_>>();
            let ground = LabelGround::of(&document, &|_| false);
            let sheet = SheetInk::of(ground, |_: &Component| None, everywhere);
            for (pin, at) in part.terminal_positions() {
                for name in ["n", "sens", "supply_mon"] {
                    let mut label = NetLabel::new(2, at, name.to_owned());
                    label.side = side_on(&sheet, ground, &label, &|_| None);
                    let left_no_side = || {
                        SIDES.into_iter().all(|side| {
                            let label = NetLabel {
                                side,
                                ..label.clone()
                            };
                            crosses(&drawn, &label)
                        })
                    };
                    if (crosses(&drawn, &label) || crosses(&texts, &label)) && !left_no_side() {
                        crossed.push(format!(
                            "{shown} at {:?}{}, {name} on {pin}: {:?}",
                            part.rotation,
                            if part.mirror_h { ", mirrored" } else { "" },
                            label.side,
                        ));
                    }
                }
            }
        }
    }
    crossed
}

/// A net name put down on any pin of any part stands clear of the part, its
/// pins' names and its own name and value.
#[test]
fn a_net_name_put_down_on_any_pin_stands_clear_of_the_part() {
    let mut parts = shelf_parts();
    let ground = Component::new(1, ComponentType::Ground, Point::origin());
    parts.push(("Ground".to_owned(), ground));
    let crossed = crossed_net_names(&parts, false);
    assert!(
        crossed.is_empty(),
        "{} crossed:\n{}",
        crossed.len(),
        crossed.join("\n")
    );
}

/// The same with every pin wired. The rows of a block stand too close for a
/// name between the wires of two, wherever its own name and value are.
#[test]
fn a_net_name_put_down_on_a_wired_pin_stands_clear_of_the_part() {
    let crossed = crossed_net_names(&shaped_parts(), true);
    assert!(
        crossed.is_empty(),
        "{} crossed:\n{}",
        crossed.len(),
        crossed.join("\n")
    );
}

/// A part's name and value stand clear of its body, of its leads and the
/// wires that run on from them, of its pins' names and of each other,
/// however it is placed and however long either text is, a letter's width
/// from any other lettering on their line.
#[test]
fn every_parts_name_and_value_stand_clear_of_it() {
    let mut crossed = Vec::new();
    for (shown, part) in shelf_parts() {
        for part in placements(&part) {
            let mut ink = part_ink(&part, None);
            ink.extend(wires_on(&part));
            let symbol = part.source_symbol().map(|symbol| symbol.document());
            let name = instance_text_placement(&part, symbol, InstanceText::Name);
            let value = instance_text_placement(&part, symbol, InstanceText::Value);
            for (name_text, value_text) in [
                ("X1", part.value.as_str()),
                ("XAMPLIFIER12", "A value of thirty letters here"),
            ] {
                let name = text_box(name, name_text, INSTANCE_NAME_WORLD);
                let value = text_box(value, value_text, INSTANCE_VALUE_WORLD);
                let aired = |text: LayoutRect, size: f32| {
                    let letter = size * GLYPH_ADVANCE_EM - 0.01;
                    LayoutRect {
                        min: LayoutPoint::new(text.min.x - letter, text.min.y),
                        max: LayoutPoint::new(text.max.x + letter, text.max.y),
                    }
                };
                let met = |text, size| {
                    (ink.iter()).any(|ink| match ink {
                        Ink::Letters(_) => ink.meets(aired(text, size)),
                        _ => ink.meets(text),
                    })
                };
                let name_met = met(name, INSTANCE_NAME_WORLD);
                let value_met = met(value, INSTANCE_VALUE_WORLD);
                if name_met || value_met || overlaps(aired(name, INSTANCE_NAME_WORLD), value) {
                    crossed.push(format!(
                        "{shown} at {:?}{}: {name_text} {}, {value_text} {}",
                        part.rotation,
                        if part.mirror_h { ", mirrored" } else { "" },
                        if name_met { "crossed" } else { "clear" },
                        if value_met { "crossed" } else { "clear" },
                    ));
                }
            }
        }
    }
    assert!(
        crossed.is_empty(),
        "{} crossed:\n{}",
        crossed.len(),
        crossed.join("\n")
    );
}
