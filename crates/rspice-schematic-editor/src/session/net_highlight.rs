//! Which net the canvas is lighting, and nothing about why.
//!
//! This module holds a selection, not a theory of connectivity. It records the
//! wires, pins and names a highlight covers and the exact net name that
//! authorized it; it
//! never decides which conductors belong together. That question has one owner
//! — `rspice_design::connectivity` — and the canvas, the netlister, the
//! electrical rule check and the navigator all read that one answer. A second
//! graph built here would light a different net than the deck solves, which is
//! the failure this module is deliberately incapable of.
//!
//! A named highlight is held as that net, not as the wires it covered when it
//! was lit: after an edit [`NetHighlightState::follow`] re-reads the net from
//! connectivity's answer, so a wire drawn onto it lights and a cut leaves only
//! the part that is still that net lit.

use rspice_design::connectivity::summary::DesignNet;
use rspice_design::schematic::bus::{Bus, BusDeclaration, BusTap};
use std::collections::{HashMap, HashSet};

/// State for tracking highlighted net
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetHighlightState {
    /// IDs of wires in the currently highlighted net
    pub highlighted_wires: HashSet<u64>,
    /// The lit net's pins, by the part each is on, and the names the drawing
    /// writes on it. A net joined by labels or by touching pins has no wire
    /// to light. [`Self::follow`] reads both with the wires.
    pins: HashMap<u64, Vec<String>>,
    names: Vec<String>,
    /// Exact live semantic net selected by a Navigator/Inspector net row.
    /// This remains meaningful for a legal net with no drawn wires.
    pub selected_net_name: Option<String>,
    /// Whether highlighting is active
    pub active: bool,
    /// The document version the lit wires were last read against, as the
    /// caller counts it; `None` until [`Self::follow`] has read them.
    pub followed_version: Option<(u64, u64)>,
}

impl NetHighlightState {
    /// Create a new empty state
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear the highlight
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Check if a wire is highlighted
    pub fn is_wire_highlighted(&self, wire_id: u64) -> bool {
        self.active && self.highlighted_wires.contains(&wire_id)
    }

    /// Highlight a set of wires directly
    pub fn highlight_wires(&mut self, wire_ids: HashSet<u64>) {
        *self = Self {
            active: !wire_ids.is_empty(),
            highlighted_wires: wire_ids,
            ..Self::default()
        };
    }

    /// Highlight one exact live net, including semantic nets that currently
    /// have no drawn conductor geometry.
    pub fn highlight_named_wires(&mut self, name: impl Into<String>, wire_ids: HashSet<u64>) {
        *self = Self {
            active: true,
            highlighted_wires: wire_ids,
            selected_net_name: Some(name.into()),
            ..Self::default()
        };
    }

    /// Whether the pin `pin` of the part `part` is on the lit net. A pin
    /// drawn for a whole vector is on the net of each of its bits.
    pub fn is_pin_highlighted(&self, part: u64, pin: &str) -> bool {
        let Some(lit) = self.pins.get(&part).filter(|_| self.active) else {
            return false;
        };
        lit.iter().any(|lit| lit.eq_ignore_ascii_case(pin))
            || BusDeclaration::parse(pin).is_ok_and(|vector| {
                let mut bits = vector.members().into_iter().map(|bit| bit.to_string());
                bits.any(|bit| lit.iter().any(|lit| lit.eq_ignore_ascii_case(&bit)))
            })
    }

    /// Whether `part` has a pin on the lit net.
    pub fn is_on_part(&self, part: u64) -> bool {
        self.active && self.pins.contains_key(&part)
    }

    /// Whether a label of the name `name` is on the lit net.
    pub fn is_name_highlighted(&self, name: &str) -> bool {
        self.active && self.names.iter().any(|lit| lit.eq_ignore_ascii_case(name))
    }

    /// Whether the lit net is one of the signals `bus` carries.
    pub fn is_bus_highlighted(&self, bus: &Bus) -> bool {
        bus.declaration.as_ref().is_some_and(|declared| {
            self.lit_bit(&declared.name, |index| declared.contains_index(index))
        })
    }

    /// Whether the lit net is one of the signals `tap` takes off its bus.
    pub fn is_tap_highlighted(&self, tap: &BusTap) -> bool {
        let slice = &tap.slice;
        let range = slice.msb.min(slice.lsb)..=slice.msb.max(slice.lsb);
        self.lit_bit(&slice.name, |index| range.contains(&index))
    }

    /// Whether the lit net is a bit of the bus `base` that `holds` accepts.
    fn lit_bit(&self, base: &str, holds: impl Fn(u32) -> bool) -> bool {
        let named = self.selected_net_name.iter().chain(&self.names);
        self.active
            && named
                .filter_map(|name| crate::view::cross_probe::bus_bit(name))
                .any(|(bus, index)| bus.eq_ignore_ascii_case(base) && holds(index))
    }

    /// Whether the lit wires were last read against `version` of the
    /// document, so there is nothing for [`Self::follow`] to do.
    pub fn is_followed_at(&self, version: (u64, u64)) -> bool {
        !self.active || self.selected_net_name.is_none() || self.followed_version == Some(version)
    }

    /// Re-read the named net from `nets`, the document's nets at `version`.
    ///
    /// The net keeps its identity through the edit: a net named by a label, a
    /// port or a ground keeps that name; an automatically named net, whose
    /// name the netlister may hand to another net after an edit, is the net
    /// that kept most of the wires that were lit; a net with no wire is known
    /// by its name alone. A net the edit removed is no longer lit. A highlight
    /// of loose wires names no net and is left as it is.
    pub fn follow(&mut self, nets: &[DesignNet], version: (u64, u64)) {
        self.followed_version = Some(version);
        let Some(name) = self.selected_net_name.as_deref() else {
            return;
        };
        let named = nets.iter().find(|net| net.name.eq_ignore_ascii_case(name));
        let net = match named {
            Some(net) if net.authored_name => Some(net),
            _ if self.highlighted_wires.is_empty() => named,
            _ => nets
                .iter()
                .map(|net| {
                    let kept = net
                        .wire_ids
                        .iter()
                        .filter(|id| self.highlighted_wires.contains(id))
                        .count();
                    (net, kept)
                })
                .filter(|(_, kept)| *kept > 0)
                .max_by_key(|(_, kept)| *kept)
                .map(|(net, _)| net),
        };
        match net {
            Some(net) => {
                if !net.name.eq_ignore_ascii_case(name) {
                    self.selected_net_name = Some(net.name.clone());
                }
                if self.highlighted_wires.len() != net.wire_ids.len()
                    || net
                        .wire_ids
                        .iter()
                        .any(|id| !self.highlighted_wires.contains(id))
                {
                    self.highlighted_wires = net.wire_ids.iter().copied().collect();
                }
                self.names = std::iter::once(&net.name)
                    .chain(&net.other_names)
                    .cloned()
                    .collect();
                self.pins.clear();
                for terminal in &net.terminals {
                    let pins = self.pins.entry(terminal.component_id).or_default();
                    pins.push(terminal.pin.clone());
                }
            }
            None => self.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(values: &[u64]) -> HashSet<u64> {
        values.iter().copied().collect()
    }

    /// A net joined by labels or by touching pins lights its pins and its
    /// labels, a bit of a bus lights the bus and its tap, and another net,
    /// or no light, lights none of them.
    #[test]
    fn a_net_without_wires_lights_its_pins_labels_and_buses() {
        use rspice_design::connectivity::summary::{NetClass, NetTerminal};
        use rspice_design::schematic::bus::BusTapOrientation;
        use rspice_design_model::{Point, bus::BusSlice};
        let net = |name: &str, part: u64, pin: &str| DesignNet {
            name: name.to_owned(),
            authored_name: true,
            other_names: vec!["alias".to_owned()],
            class: NetClass::Signal,
            terminals: vec![NetTerminal {
                component_id: part,
                reference: format!("X{part}"),
                pin: pin.to_owned(),
            }],
            port: None,
            wire_ids: Vec::new(),
            domain: Default::default(),
        };
        let nets = [net("MID", 1, "2"), net("D#3", 2, "D[3]")];
        let ends = [Point::new(0, 0), Point::new(80, 0)];
        let bus =
            Bus::segment(9, ends[0], ends[1], BusDeclaration::parse("D[7:0]").ok()).expect("a bus");
        let tap = |slice: &str| {
            let slice = BusSlice::parse(slice).expect("a slice");
            let end = Point::new(40, 20);
            BusTap::new(
                10,
                &bus,
                Point::new(40, 0),
                end,
                slice,
                BusTapOrientation::Down,
            )
            .expect("a tap")
        };

        let mut lit = NetHighlightState::default();
        lit.highlight_named_wires("mid", HashSet::new());
        lit.follow(&nets, (1, 1));
        assert!(lit.is_pin_highlighted(1, "2") && !lit.is_pin_highlighted(1, "1"));
        assert!(lit.is_on_part(1) && !lit.is_on_part(2));
        assert!(lit.is_name_highlighted("Mid") && lit.is_name_highlighted("ALIAS"));
        assert!(!lit.is_bus_highlighted(&bus));

        lit.highlight_named_wires("D#3", HashSet::new());
        assert!(!lit.is_on_part(1), "the last net's pins went out with it");
        lit.follow(&nets, (1, 1));
        assert!(lit.is_pin_highlighted(2, "D[7:0]") && lit.is_pin_highlighted(2, "D[3]"));
        assert!(!lit.is_pin_highlighted(2, "D[2:0]"));
        assert!(lit.is_bus_highlighted(&bus));
        assert!(lit.is_tap_highlighted(&tap("D[3]")) && !lit.is_tap_highlighted(&tap("D[4]")));

        lit.clear();
        assert!(!lit.is_on_part(2) && !lit.is_bus_highlighted(&bus));
    }

    #[test]
    fn named_wireless_net_remains_exact_until_any_ordinary_highlight_change() {
        let mut highlight = NetHighlightState::default();
        highlight.highlight_named_wires("PORT_OUT", HashSet::new());
        assert!(highlight.active);
        assert_eq!(highlight.selected_net_name.as_deref(), Some("PORT_OUT"));

        highlight.highlight_wires(ids(&[7]));
        assert!(highlight.selected_net_name.is_none());
        highlight.clear();
        assert!(!highlight.active);
        assert!(highlight.selected_net_name.is_none());
    }
}
