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
    INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, LayoutPoint, LayoutRect, instance_text_placement,
    text_box,
};
use super::label_position::InstanceText;
use super::label_room::{SIDES, SheetInk};
use super::label_side::{LabelGround, side_on};
use super::net_label::NetLabel;
use super::nport_catalog::{NPortShape, nport_binding};
use super::redrawn_pins;
use super::rotation::Rotation;
use super::value_label::component_value_label;
use rspice_design_model::Point;

/// Every primitive, functional part, converter, S-parameter block and
/// built-in Verilog-A model, in each form its settings give it, by a name
/// to report it under.
fn shelf_parts() -> Vec<(String, Component)> {
    let placed = |binding: LibraryCellInstance, params: &str| {
        let mut part = Component::new(1, ComponentType::CellInstance, Point::origin());
        part.value = placement_value(&binding);
        params.clone_into(&mut part.params);
        let mut part = part.with_library_cell(binding);
        redrawn_pins::draw(&mut part);
        part
    };
    let mut parts = Vec::new();
    for kind in ComponentType::ALL {
        // Ground letters no name, and a cell instance is one of those below.
        if !matches!(kind, ComponentType::CellInstance | ComponentType::Ground) {
            let mut part = Component::new(1, kind, Point::origin());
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
    for device in generated_veriloga_devices() {
        let binding = generated_veriloga_library_binding(device).expect("a compiled model");
        parts.push((device.model_name.to_owned(), placed(binding, "")));
    }
    for (_, part) in &mut parts {
        part.name = "X1".to_owned();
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

/// A net name put down on any pin of any part stands clear of the part, its
/// pins' names and its own name and value. On a turned built-in Verilog-A
/// model the letter of a pin and the model's own name can take both sides of
/// that pin's wire; only where they leave no side clear is one crossed.
#[test]
fn a_net_name_put_down_on_any_pin_stands_clear_of_the_part() {
    let everywhere = LayoutRect {
        min: LayoutPoint::new(-1.0e5, -1.0e5),
        max: LayoutPoint::new(1.0e5, 1.0e5),
    };
    let ground = Component::new(1, ComponentType::Ground, Point::origin());
    let mut parts = shelf_parts();
    parts.push(("Ground".to_owned(), ground));
    let mut crossed = Vec::new();
    for (shown, part) in &parts {
        let device = generated_veriloga_devices()
            .iter()
            .any(|device| device.model_name == shown);
        for part in placements(part) {
            let mut ink = part_ink(&part, None);
            ink.extend(
                lettering_boxes(
                    &part,
                    lettering_symbol(&part, || None),
                    SchematicParameterLabelVisibility::NamesAndValues,
                    |part| component_value_label(part).into_owned(),
                )
                .into_iter()
                .map(Ink::Area),
            );
            let crosses = |label: &NetLabel| {
                (net_label_boxes(label).into_iter())
                    .any(|text| ink.iter().any(|ink| ink.meets(text)))
            };
            let mut document = SchematicDocument::default();
            document.components.push(part.clone());
            let ground = LabelGround::of(&document, &|_| false);
            let sheet = SheetInk::of(ground, |_: &Component| None, everywhere);
            for (pin, at) in part.terminal_positions() {
                for name in ["n", "sens", "supply_mon"] {
                    let mut label = NetLabel::new(2, at, name.to_owned());
                    label.side = side_on(&sheet, ground, &label, &|_| None);
                    let blocked = || {
                        SIDES.into_iter().all(|side| {
                            crosses(&NetLabel {
                                side,
                                ..label.clone()
                            })
                        })
                    };
                    if crosses(&label) && !(device && blocked()) {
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
    assert!(
        crossed.is_empty(),
        "{} crossed:\n{}",
        crossed.len(),
        crossed.join("\n")
    );
}

/// A part's name and value stand clear of its body, of its leads and the
/// wires that run on from them, of its pins' names and of each other,
/// however it is placed and however long either text is.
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
                let met = |text| ink.iter().any(|ink| ink.meets(text));
                if met(name) || met(value) || overlaps(name, value) {
                    crossed.push(format!(
                        "{shown} at {:?}{}: {name_text} {}, {value_text} {}",
                        part.rotation,
                        if part.mirror_h { ", mirrored" } else { "" },
                        if met(name) { "crossed" } else { "clear" },
                        if met(value) { "crossed" } else { "clear" },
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
