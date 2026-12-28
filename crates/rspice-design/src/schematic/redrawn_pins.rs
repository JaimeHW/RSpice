//! Parts whose settings decide the pins they draw: the multi-bit converters
//! and the S-parameter block. An edit that asks for another shape redraws the
//! part, and the wires on the pins it keeps follow them.

use super::component::Component;
use super::converter_catalog::{conform_converter, converter_block_symbol};
use super::document::SchematicDocument;
use super::moved_pins::{MovedPin, MovedPins};
use super::nport_catalog::{conform_nport, nport_block_symbol};
use rspice_design_model::Point;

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

/// Each pin of a part whose settings decide its pins by name, where it
/// stands, in the order the part draws them. A block's `1+` is its port 1
/// whichever returns it draws.
fn named_pins(component: &Component) -> Vec<(String, Point)> {
    let binding = component.library_cell.as_ref();
    let block = binding.is_some_and(|binding| binding.is_builtin_nport());
    let mut pins = component.terminal_positions_resolved(None);
    if component.source_symbol().is_none() {
        // The pins of a block are counted there; its layout names them.
        for ((name, _), (named, _)) in pins.iter_mut().zip(component.instance_pin_layout()) {
            if let Some(named) = named {
                *name = named;
            }
        }
    }
    for (name, _) in &mut pins {
        if let Some(port) = name.strip_suffix('+').filter(|_| block) {
            *name = port.to_owned();
        }
    }
    pins
}

/// Whether `component` is a part whose settings decide its pins.
fn settings_draw_pins(component: &Component) -> bool {
    component.library_cell.as_ref().is_some_and(|binding| {
        binding.is_builtin_converter()
            || binding.is_builtin_nport()
            || binding.builtin_functional.is_some()
    })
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

/// Each pin of `stood` where `now` has the pin of its name, `renamed` giving
/// the name it has there where that is another. One `now` lacks was taken
/// away, and one only `now` has is new.
pub(crate) fn pins_by_name<'a>(
    stood: &'a [(String, Point)],
    now: &[(String, Point)],
    renamed: impl Fn(&'a str) -> &'a str,
) -> Vec<MovedPin> {
    let mut new = now.iter().collect::<Vec<_>>();
    let mut pins = stood
        .iter()
        .map(|(name, before)| {
            let name = renamed(name);
            let kept = new
                .iter()
                .position(|(pin, _)| pin.eq_ignore_ascii_case(name))
                .map(|index| new.remove(index).1);
            MovedPin {
                before: Some(*before),
                after: kept,
            }
        })
        .collect::<Vec<_>>();
    pins.extend(new.into_iter().map(|(_, after)| MovedPin {
        before: None,
        after: Some(*after),
    }));
    pins
}

/// Where the pins of the parts of `after` went that stood as `before` has
/// them and that an edit of their settings redrew.
#[must_use]
pub fn redrawn_parts(before: &[Component], after: &[Component]) -> MovedPins {
    let mut moved = MovedPins::default();
    for (index, now) in after.iter().enumerate() {
        let Some(stood) = before
            .get(index)
            .filter(|stood| stood.id == now.id)
            .or_else(|| before.iter().find(|stood| stood.id == now.id))
        else {
            continue;
        };
        if stood.library_cell == now.library_cell
            || !settings_draw_pins(stood)
            || !settings_draw_pins(now)
        {
            continue;
        }
        let (old, new) = (named_pins(stood), named_pins(now));
        let renamed = renamed_pins(stood, now)
            .map(|(was, is)| (was.as_str(), is.as_str()))
            .collect::<Vec<_>>();
        let pins = pins_by_name(&old, &new, |name| {
            let new_name = renamed.iter().find(|(was, _)| *was == name);
            new_name.map_or(name, |(_, is)| is)
        });
        if pins.iter().any(|pin| pin.before != pin.after) {
            moved.insert(now.id, pins);
        }
    }
    moved
}

/// Give a wire's connection to a pin that a setting renamed the pin's new
/// name. `before` holds the parts as they stood.
pub fn rename_connections(document: &mut SchematicDocument, before: &[Component]) {
    if document.connections.is_empty() {
        return;
    }
    for after in &document.components {
        let Some(old) = before.iter().find(|old| old.id == after.id) else {
            continue;
        };
        for (was, now) in renamed_pins(old, after) {
            for connection in &mut document.connections {
                if connection.component_id == after.id && connection.terminal_name == *was {
                    connection.terminal_name.clone_from(now);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::converter_catalog::{converter_library_binding, converter_part};
    use crate::schematic::nport_catalog::nport_library_binding;

    /// Redraw the one part of `document`, `stood`, as `now`, its wiring
    /// following it.
    fn redraw(document: &mut SchematicDocument, stood: &Component, now: &Component) {
        use crate::schematic::owned::Schematic;
        let pins = |part: &Component| {
            let pins = part.terminal_positions_resolved(None).into_iter();
            pins.map(|(_, point)| point).collect::<Vec<_>>()
        };
        document.components = vec![stood.clone()];
        let mut drawing = Schematic::from_document(document.clone());
        let before = drawing.before_move(Default::default(), pins);
        let moved = redrawn_parts(std::slice::from_ref(stood), std::slice::from_ref(now));
        assert!(!moved.is_empty());
        drawing.put_components(vec![now.clone()]);
        drawing.follow_redrawn_parts(&before, &moved, pins);
        assert_eq!(drawing.net_change_since(&before, &moved, pins), None);
        *document = drawing.document().clone();
    }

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
        rename_connections(&mut document, &[fixed]);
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
        let mut redrawn = adc.clone();
        redrawn.params = "bits=4".to_owned();
        conform(&mut redrawn).expect("four bits");
        redraw(&mut document, &adc, &redrawn);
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

    /// The rows of a gate's inputs stand elsewhere for another number of
    /// them; each signal stays on the input it was on, and the output's wire
    /// on the output.
    #[test]
    fn a_gate_given_other_inputs_keeps_each_signal_on_its_input() {
        use crate::schematic::document::SchematicDocument;
        use crate::schematic::functional_catalog::{
            conform_functional_inputs, functional_library_binding, functional_part,
        };
        use crate::schematic::net_label::NetLabel;
        use crate::schematic::wire::Wire;
        let part = functional_part("rspice.functional.and").expect("it ships");
        let gate = |inputs: u32| {
            let mut gate = Component::new(1, ComponentType::CellInstance, Default::default())
                .with_library_cell(functional_library_binding(part));
            gate.params = format!("INPUTS={inputs}");
            conform_functional_inputs(&mut gate).expect("a count it takes");
            gate
        };
        let kept_pins = |gate: &Component| {
            let pins = named_pins(gate);
            ["A", "B", "Y"].map(|name| {
                let pin = pins.iter().find(|(pin, _)| pin == name);
                pin.expect("the pin").1
            })
        };
        for (stood, now) in [(gate(4), gate(2)), (gate(2), gate(3)), (gate(2), gate(5))] {
            let [a, b, y] = kept_pins(&stood);
            let (away, load) = (Point::new(b.x - 100, b.y), Point::new(y.x + 100, y.y));
            let mut document = SchematicDocument {
                net_labels: vec![NetLabel::new(11, a, "FIRST")],
                wires: vec![Wire::new(12, vec![away, b]), Wire::new(13, vec![y, load])],
                ..SchematicDocument::default()
            };
            redraw(&mut document, &stood, &now);
            let [a, b, y] = kept_pins(&now);
            assert_eq!(document.net_labels[0].pos, a, "{}", now.params);
            let ends = [document.wires[0].start(), document.wires[0].end()];
            assert_eq!(ends, [Some(away), Some(b)], "{}", now.params);
            let ends = [document.wires[1].start(), document.wires[1].end()];
            assert_eq!(ends, [Some(y), Some(load)], "{}", now.params);
        }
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
                ..SchematicDocument::default()
            };
            redraw(&mut document, &block, &redrawn);
            let wire = &document.wires[0];
            assert_eq!(wire.points.last(), Some(&port_2(&redrawn)), "{params}");
            assert!(wire.is_orthogonal(), "{params}: {:?}", wire.points);
        }
    }
}
