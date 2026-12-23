//! Parts whose settings decide the pins they draw: the multi-bit converters
//! and the S-parameter block. An edit that asks for another shape redraws the
//! part, and the wires on the pins it keeps follow them.

use super::component::Component;
use super::converter_catalog::{conform_converter, converter_block_symbol};
use super::nport_catalog::{conform_nport, nport_block_symbol};

/// Redraw `component` for the shape its parameters now ask for, or say why
/// it cannot take them. Its pins keep their names, so a caller can carry each
/// wire to the pin of the same name. Any other part is left alone.
pub fn conform(component: &mut Component) -> Result<(), String> {
    conform_converter(component)?;
    conform_nport(component)
}

/// Give a placement the symbol its settings draw; leave any other part
/// alone.
pub fn draw(component: &mut Component) {
    if let Some(symbol) = component
        .library_cell
        .as_ref()
        .and_then(|binding| converter_block_symbol(binding).or_else(|| nport_block_symbol(binding)))
    {
        component.set_source_symbol(crate::symbol::SymbolDocument::from_generated(symbol));
    }
}

/// Each pin of such a part by name, where it stands. A block's `1+` is its
/// port 1 whichever returns it draws.
fn named_pins(component: &Component) -> Vec<(String, rspice_design_model::Point)> {
    let Some(binding) = component
        .library_cell
        .as_ref()
        .filter(|binding| binding.is_builtin_converter() || binding.is_builtin_nport())
    else {
        return Vec::new();
    };
    let name = |pin: &String| match pin.strip_suffix('+') {
        Some(port) if binding.is_builtin_nport() => port.to_owned(),
        _ => pin.clone(),
    };
    binding
        .terminal_order
        .iter()
        .map(name)
        .zip(
            component
                .terminal_positions()
                .into_iter()
                .map(|(_, point)| point),
        )
        .collect()
}

/// The pins of a functional part that `after` names otherwise than `before`
/// did, by the old name and the new one: the same pins, which one of its
/// settings renamed.
fn renamed_pins<'a>(
    before: &'a Component,
    after: &'a Component,
) -> impl Iterator<Item = (&'a String, &'a String)> {
    let functional = |component: &'a Component| {
        let binding = component.library_cell.as_ref()?;
        let contract = binding.builtin_functional.as_ref()?;
        Some((&contract.stable_id, &binding.terminal_order))
    };
    functional(before)
        .zip(functional(after))
        .filter(|((was, old), (is, new))| was == is && old.len() == new.len())
        .into_iter()
        .flat_map(|((_, old), (_, new))| old.iter().zip(new))
        .filter(|(was, now)| was != now)
}

/// Carry the wires on each redrawn part's pins to where the pins went,
/// squared as a move squares them. `before` holds the parts as they stood.
/// A pin the redraw keeps takes its wires with it; a pin it takes away
/// leaves its wires' ends where they were, for the dangling-wire check to
/// report. A wire's connection to a pin that a setting renamed takes the
/// pin's new name. Returns whether any wire moved.
pub fn follow_redrawn_pins(
    document: &mut super::document::SchematicDocument,
    before: &[Component],
) -> bool {
    let mut moves: Vec<(rspice_design_model::Point, rspice_design_model::Point)> = Vec::new();
    for after in &document.components {
        let Some(old) = before.iter().find(|old| old.id == after.id) else {
            continue;
        };
        if old.library_cell == after.library_cell {
            continue;
        }
        for (was, now) in renamed_pins(old, after) {
            for connection in &mut document.connections {
                if connection.component_id == after.id && connection.terminal_name == *was {
                    connection.terminal_name.clone_from(now);
                }
            }
        }
        let new_pins = named_pins(after);
        for (name, from) in named_pins(old) {
            if let Some((_, to)) = new_pins.iter().find(|(pin, _)| *pin == name)
                && *to != from
            {
                moves.push((from, *to));
            }
        }
    }
    if moves.is_empty() {
        return false;
    }
    let carried = |point: &rspice_design_model::Point| {
        moves
            .iter()
            .find(|(from, _)| from == point)
            .map(|(_, to)| *to)
    };
    let mut moved_any = false;
    for index in 0..document.wires.len() {
        let wire = &document.wires[index];
        let (Some(first), Some(last)) = (wire.points.first(), wire.points.last()) else {
            continue;
        };
        if carried(first).is_none() && carried(last).is_none() {
            continue;
        }
        let mut moved = wire.points.clone();
        let end = moved.len() - 1;
        for point in [0, end] {
            if let Some(to) = carried(&moved[point]) {
                moved[point] = to;
            }
        }
        let route = if wire.is_orthogonal() {
            super::movement::orthogonal_route_for_corresponding_points(
                document,
                wire.id,
                &wire.points,
                &moved,
            )
            .map_or(moved, |(route, _)| route)
        } else {
            moved
        };
        document.wires[index].points = route;
        moved_any = true;
    }
    moved_any
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::converter_catalog::{converter_library_binding, converter_part};
    use crate::schematic::nport_catalog::nport_library_binding;

    #[test]
    fn a_wire_stays_connected_to_a_pin_a_setting_renames() {
        use crate::schematic::document::SchematicDocument;
        use crate::schematic::functional_catalog::{
            conform_functional_inputs, functional_library_binding, functional_part,
        };
        use crate::schematic::wire::WireConnection;
        let regulator = functional_part("rspice.functional.linear_regulator").expect("it ships");
        let fixed = Component::new(1, ComponentType::CellInstance, Default::default())
            .with_library_cell(functional_library_binding(regulator));
        let mut adjustable = fixed.clone();
        adjustable.params = "TYPE=Adjustable".to_owned();
        conform_functional_inputs(&mut adjustable).expect("a setting it takes");
        let mut document = SchematicDocument {
            components: vec![adjustable],
            connections: vec![
                WireConnection::new(7, 0, 1, "GND"),
                WireConnection::new(8, 0, 1, "OUT"),
                WireConnection::new(9, 0, 2, "GND"),
            ],
            ..Default::default()
        };
        assert!(!follow_redrawn_pins(&mut document, &[fixed]));
        let names = document
            .connections
            .iter()
            .map(|connection| connection.terminal_name.as_str());
        assert!(names.eq(["ADJ", "OUT", "GND"]));
    }

    #[test]
    fn a_redraw_takes_the_wires_on_the_pins_it_keeps_along() {
        use crate::schematic::document::SchematicDocument;
        use crate::schematic::wire::Wire;
        let descriptor = converter_part("rspice.converter.adc").expect("the ADC");
        let mut adc = Component::new(1, ComponentType::CellInstance, Default::default())
            .with_library_cell(converter_library_binding(descriptor));
        conform(&mut adc).expect("the default settings");
        let pin = |component: &Component, name: &str| {
            named_pins(component)
                .into_iter()
                .find(|(pin, _)| pin == name)
                .map(|(_, point)| point)
                .expect("the pin")
        };
        let ovr = pin(&adc, "OVR");
        let d7 = pin(&adc, "D7");
        let d0 = pin(&adc, "D0");
        let away = |point: rspice_design_model::Point| {
            rspice_design_model::Point::new(point.x + 100, point.y)
        };
        let mut document = SchematicDocument {
            wires: vec![
                Wire::new(1, vec![away(ovr), ovr]),
                Wire::new(2, vec![d7, away(d7)]),
                Wire::new(3, vec![away(d0), d0]),
            ],
            ..SchematicDocument::default()
        };
        let before = vec![adc.clone()];
        let mut redrawn = adc;
        redrawn.params = "bits=4".to_owned();
        conform(&mut redrawn).expect("four bits");
        document.components = vec![redrawn.clone()];
        assert!(follow_redrawn_pins(&mut document, &before));
        // OVR and D0 moved, and their wires still end on them, square; D7
        // went away, so its wire stays where it was.
        let ends = |id: u64| {
            let wire = document.wires.iter().find(|wire| wire.id == id).unwrap();
            (wire.points.clone(), wire.is_orthogonal())
        };
        let (ovr_wire, square) = ends(1);
        assert_eq!(ovr_wire.last(), Some(&pin(&redrawn, "OVR")), "{ovr_wire:?}");
        assert_eq!(ovr_wire.first(), Some(&away(ovr)));
        assert!(square, "{ovr_wire:?}");
        let (d0_wire, square) = ends(3);
        assert_eq!(d0_wire.last(), Some(&pin(&redrawn, "D0")), "{d0_wire:?}");
        assert!(square, "{d0_wire:?}");
        assert_eq!(ends(2).0, vec![d7, away(d7)]);
    }

    /// A wire on port 2 stays on it when the block takes a return per port
    /// and when a new file gives it more ports.
    #[test]
    fn a_wire_stays_on_its_port_when_a_block_is_redrawn() {
        use crate::schematic::document::SchematicDocument;
        use crate::schematic::wire::Wire;
        let mut block = Component::new(1, ComponentType::CellInstance, Default::default())
            .with_library_cell(nport_library_binding());
        conform(&mut block).expect("the default settings");
        let port_2 = |component: &Component| {
            named_pins(component)
                .into_iter()
                .find(|(pin, _)| pin == "2")
                .map(|(_, point)| point)
                .expect("port 2")
        };
        for params in ["file=amp.s2p returns=\"One per port\"", "file=line.s4p"] {
            let from = port_2(&block);
            let away = rspice_design_model::Point::new(from.x + 200, from.y);
            let mut redrawn = block.clone();
            redrawn.params = params.to_owned();
            conform(&mut redrawn).expect("settings the block takes");
            let mut document = SchematicDocument {
                wires: vec![Wire::new(1, vec![away, from])],
                components: vec![redrawn.clone()],
                ..SchematicDocument::default()
            };
            assert!(follow_redrawn_pins(
                &mut document,
                std::slice::from_ref(&block)
            ));
            let wire = &document.wires[0];
            assert_eq!(wire.points.last(), Some(&port_2(&redrawn)), "{params}");
            assert!(wire.is_orthogonal(), "{params}: {:?}", wire.points);
        }
    }
}
