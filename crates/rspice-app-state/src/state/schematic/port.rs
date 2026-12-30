//! Interface ports — the pins a schematic cell presents to its parents.
//!
//! A `ComponentType::Port` placed in a schematic does two things at once:
//! it names the net its terminal touches (like a net label), and it declares
//! that net as a pin of the containing cell. The set of ports, in document
//! order, IS the cell's interface: it defines the `.SUBCKT` port list, the
//! node order of every `X` instance of the cell, and the pin layout of the
//! cell's generated symbol.

pub use rspice_design_model::port::{PortDirection, PortSpec};

use super::component::Component;
use super::component_type::ComponentType;
use super::state::SchematicState;

#[cfg(any(test, feature = "test-support"))]
pub use rspice_design::schematic::port::PortDirectionType;
pub use rspice_design::schematic::port::{PortContract, PortDiscipline, PortSignalType};

/// `true` when an `interface_order=` entry expresses either a position or the
/// explicit absence of one. Zero and empty both mean "follow document order".
fn interface_order_is_well_formed(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed
            .parse::<f64>()
            .is_ok_and(|value| value.is_finite() && value >= 0.0 && value.fract() == 0.0)
}

pub use rspice_schematic_editor::session::port::{PendingPortPlacement, PendingPortSequence};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortPlacementError {
    ReadOnly,
    EmptyName,
    NameTooLong,
    InvalidName(&'static str),
    /// The bus authority's own refusal of a range this name declares, carried
    /// verbatim. A pin and a bus share one member space, so they share the
    /// sentence that says a member is outside it.
    DeclaredRange(super::BusParseError),
    /// A name the engine reads as node `0`, or a global net. Neither can be a
    /// pin of one cell.
    ReservedGroundName {
        name: String,
        reason: &'static str,
    },
    DuplicateName(String),
    InvalidContract(&'static str),
    StaleTopology,
    StaleOrder,
}

impl std::fmt::Display for PortPlacementError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOnly => formatter.write_str("the active schematic is read-only"),
            Self::EmptyName => formatter.write_str("enter a port name"),
            Self::NameTooLong => formatter.write_str("port names are limited to 128 characters"),
            Self::InvalidName(reason) => write!(formatter, "port name: {reason}"),
            Self::DeclaredRange(error) => write!(formatter, "{error}"),
            Self::ReservedGroundName { name, reason } => {
                write!(formatter, "port name \u{201c}{name}\u{201d} is {reason}")
            }
            Self::DuplicateName(name) => {
                write!(formatter, "an interface port named '{name}' already exists")
            }
            Self::InvalidContract(reason) => write!(formatter, "interface contract: {reason}"),
            Self::StaleTopology => formatter.write_str(
                "the schematic changed after this port contract was armed; reopen the dialog",
            ),
            Self::StaleOrder => formatter.write_str(
                "the interface order changed after this port contract was armed; reopen the dialog",
            ),
        }
    }
}

impl SchematicState {
    /// The cell's interface: named ports in document order.
    ///
    /// Document order is the contract — it defines `.SUBCKT` port order and
    /// the node order of every instance, so reordering components reorders
    /// the interface. Duplicate names collapse to their first occurrence
    /// (several port flags may pin the same net on different sheets/edges).
    pub fn interface_ports(&self) -> Vec<PortSpec> {
        self.design.document().interface_ports()
    }

    /// `true` when the schematic declares at least one interface port —
    /// i.e. it is a reusable cell rather than a top-level testbench.
    pub fn has_interface(&self) -> bool {
        self.design.document().has_interface()
    }

    pub fn next_interface_order(&self) -> usize {
        self.design
            .document()
            .components
            .iter()
            .enumerate()
            .filter_map(|(document_index, component)| {
                component.port_spec()?;
                Some(
                    component
                        .port_contract()
                        .and_then(|contract| contract.netlist_order)
                        .unwrap_or(document_index + 1),
                )
            })
            .max()
            .unwrap_or(0)
            + 1
    }

    pub fn suggested_port_name(&self, base: &str) -> String {
        let trimmed = base.trim();
        let mut stem = trimmed.chars().take(128).collect::<String>();
        if validate_port_name_syntax(&stem, self.design.document().document_policy.net_naming)
            .is_err()
        {
            stem = "PORT".to_owned();
        }
        if self.validate_new_port_name(&stem).is_ok() {
            return stem;
        }
        // A vector pin's name IS its declaration, so a uniquifying suffix goes
        // on the base and the declared range is carried through untouched — a
        // suffix appended after the range would name nothing the interface can
        // declare.
        let (head, range) = match super::declared_vector(&stem) {
            Some(declaration) => {
                let range = stem[declaration.name.len()..].to_owned();
                (declaration.name, range)
            }
            None => (stem, String::new()),
        };
        (2..)
            .map(|index| {
                let suffix = format!("_{index}");
                let head_budget = 128usize
                    .saturating_sub(suffix.chars().count())
                    .saturating_sub(range.chars().count());
                format!(
                    "{}{suffix}{range}",
                    head.chars().take(head_budget).collect::<String>()
                )
            })
            .find(|candidate| self.validate_new_port_name(candidate).is_ok())
            .expect("the valid bounded stem has an unbounded numeric suffix space")
    }

    /// Validate the exact name accepted by the dialog and netlister.
    pub fn validate_new_port_name(&self, name: &str) -> Result<(), PortPlacementError> {
        self.validate_port_name_except(name, None)
    }

    /// Validate an edited port name while excluding the component being
    /// edited from the case-insensitive uniqueness check.
    pub fn validate_edited_port_name(
        &self,
        component_id: u64,
        name: &str,
    ) -> Result<(), PortPlacementError> {
        self.validate_port_name_except(name, Some(component_id))
    }

    fn validate_port_name_except(
        &self,
        name: &str,
        excluded_component_id: Option<u64>,
    ) -> Result<(), PortPlacementError> {
        let name = name.trim();
        validate_port_name_syntax(name, self.design.document().document_policy.net_naming)?;
        // A net LABEL may name the ground net; an interface port may not. The
        // port list is the cell's contract, and a formal named `0` is illegal
        // in every dialect while one named `GND` silently shorts to global
        // ground under ngspice.
        if let Some(reason) = super::ground_names::reserved_ground_name(name) {
            return Err(PortPlacementError::ReservedGroundName {
                name: name.to_owned(),
                reason,
            });
        }
        if self.design.document().components.iter().any(|component| {
            Some(component.id) != excluded_component_id
                && component
                    .port_spec()
                    .is_some_and(|port| port.name.eq_ignore_ascii_case(name))
        }) {
            return Err(PortPlacementError::DuplicateName(name.to_owned()));
        }
        Ok(())
    }

    pub fn validate_pending_port(
        &self,
        pending: &PendingPortPlacement,
    ) -> Result<(), PortPlacementError> {
        if self.session.read_only {
            return Err(PortPlacementError::ReadOnly);
        }
        self.validate_new_port_name(&pending.name)?;
        validate_contract_fields(&pending.contract)?;
        if pending.contract.netlist_order != Some(pending.expected_netlist_order) {
            return Err(PortPlacementError::InvalidContract(
                "the durable netlist order does not match the armed placement",
            ));
        }
        if self.topology_version() != pending.expected_topology_version {
            return Err(PortPlacementError::StaleTopology);
        }
        if self.next_interface_order() != pending.expected_netlist_order {
            return Err(PortPlacementError::StaleOrder);
        }
        Ok(())
    }

    /// Validate a complete edited port candidate against the live interface,
    /// excluding its own stable object from uniqueness checks.
    pub fn validate_edited_port_contract(
        &self,
        component_id: u64,
        candidate: &Component,
    ) -> Result<(), PortPlacementError> {
        if candidate.kind != ComponentType::Port {
            return Err(PortPlacementError::InvalidContract(
                "the edited object is not an interface port",
            ));
        }
        self.validate_edited_port_name(component_id, candidate.value.trim())?;
        let encoded = crate::state::parse_params_string(&candidate.params);
        if encoded
            .get("documentation")
            .is_none_or(|documentation| documentation.trim().is_empty())
        {
            return Err(PortPlacementError::InvalidContract(
                "documentation is empty",
            ));
        }
        if encoded
            .get("interface_order")
            .is_some_and(|raw| !interface_order_is_well_formed(raw))
        {
            return Err(PortPlacementError::InvalidContract(
                "pin order must be a whole number",
            ));
        }
        let contract = candidate
            .port_contract()
            .ok_or(PortPlacementError::EmptyName)?;
        validate_contract_fields(&contract)?;
        if let Some(order) = contract.netlist_order
            && self.design.document().components.iter().any(|component| {
                component.id != component_id
                    && component
                        .port_contract()
                        .and_then(|other| other.netlist_order)
                        == Some(order)
            })
        {
            return Err(PortPlacementError::InvalidContract(
                "netlist order conflicts with another interface port",
            ));
        }
        Ok(())
    }

    /// Place one named typed port as a single undoable document transaction.
    pub fn place_pending_port(
        &mut self,
        pos: super::Point,
        pending: PendingPortPlacement,
    ) -> Result<u64, PortPlacementError> {
        self.validate_pending_port(&pending)?;
        let mut placed_id = None;
        let name = pending.name.trim().to_owned();
        let params = pending.contract.encoded_params();
        let changed = self.with_undo(format!("place pin {name}"), |schematic| {
            let id = schematic.add_component(ComponentType::Port, pos);
            schematic
                .design
                .set_placed_port_contract(id, &name, &params);
            placed_id = Some(id);
        });
        if !changed {
            return Err(PortPlacementError::ReadOnly);
        }
        Ok(placed_id.expect("a changed placement records its stable identifier"))
    }

    /// Declare a port for each of a symbol's `pins`, with the pin's name and
    /// direction, as the one undo step `step`.
    ///
    /// The ports stand inside `area`, the sheet's drawing area, as
    /// Virtuoso's symbol-to-schematic places its pins: the outputs in a
    /// column at its right edge, every other pin in a column at its left
    /// edge, each port at the first place down its column that touches
    /// nothing the schematic holds. They keep the order the pins are given
    /// and take the next netlist places. A pin whose name cannot name a port
    /// is left out and returned with the reason. No port already declared is
    /// touched: this adds, it never removes.
    pub fn declare_ports_for_symbol_pins(
        &mut self,
        pins: &[crate::state::SymbolPin],
        step: &str,
        area: rspice_schematic_editor::view::drawing_sheet::WorldRect,
    ) -> Result<SymbolPinPorts, PortPlacementError> {
        if self.session.read_only {
            return Err(PortPlacementError::ReadOnly);
        }
        let mut outcome = SymbolPinPorts::default();
        let mut declared = Vec::new();
        for pin in pins {
            let name = pin.name.trim();
            match self.validate_new_port_name(name) {
                Ok(()) => declared.push((name.to_owned(), port_contract_for_symbol_pin(pin))),
                Err(error) => outcome.refused.push((pin.name.clone(), error)),
            }
        }
        if declared.is_empty() {
            return Ok(outcome);
        }
        // A port stands centred on its terminal: each column keeps a port's
        // half width and two grid steps inside the drawing area's edge, and
        // a port keeps a grid step clear of anything drawn.
        let grid = self.design.document().grid_size.max(1);
        let (port_left, port_top, port_right, port_bottom) =
            Component::new(0, ComponentType::Port, super::Point::origin()).bounding_box();
        let half = port_right.max(-port_left);
        let up = |value: f64| (value.ceil() as i32 + grid - 1).div_euclid(grid) * grid;
        let down = |value: f64| (value.floor() as i32).div_euclid(grid) * grid;
        let left = up(area.min_x) + grid * 2 + half;
        let right = down(area.max_x) - grid * 2 - half;
        let top = up(area.min_y) + grid * 2 - port_top;
        let document = self.design.document();
        let between = |a: super::Point, b: super::Point| {
            (a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
        };
        let lines = document.wires.iter().map(|wire| &wire.points);
        let lines = lines.chain(document.buses.iter().map(|bus| &bus.points));
        let mut taken = document
            .components
            .iter()
            .map(Component::bounding_box)
            .chain(lines.flat_map(|points| points.windows(2).map(|ends| between(ends[0], ends[1]))))
            .chain(
                document
                    .bus_taps
                    .iter()
                    .map(|tap| between(tap.bus_point, tap.connection_point)),
            )
            .chain(
                document
                    .net_labels
                    .iter()
                    .map(|label| between(label.pos, label.pos)),
            )
            .collect::<Vec<_>>();
        let mut places = Vec::with_capacity(declared.len());
        for (_, contract) in &declared {
            let x = if contract.direction == PortDirection::Out {
                right
            } else {
                left
            };
            let mut y = top;
            let clear = |y: i32, taken: &[(i32, i32, i32, i32)]| {
                let (min_x, min_y, max_x, max_y) = (
                    x + port_left - grid,
                    y + port_top - grid,
                    x + port_right + grid,
                    y + port_bottom + grid,
                );
                taken.iter().all(|&(left, top, right, bottom)| {
                    right < min_x || left > max_x || bottom < min_y || top > max_y
                })
            };
            while !clear(y, &taken) {
                y += grid;
            }
            taken.push((x + port_left, y + port_top, x + port_right, y + port_bottom));
            places.push(super::Point::new(x, y));
        }
        let first_order = self.next_interface_order();
        let changed = self.with_undo(step, |schematic| {
            for (index, ((name, mut contract), at)) in declared.into_iter().zip(places).enumerate()
            {
                let id = schematic.add_component(ComponentType::Port, at);
                contract.netlist_order = Some(first_order + index);
                schematic
                    .design
                    .set_placed_port_contract(id, &name, &contract.encoded_params());
                outcome.added.push(name);
            }
        });
        if !changed {
            return Err(PortPlacementError::ReadOnly);
        }
        Ok(outcome)
    }
}

/// What declaring ports for a symbol's pins did: the ports added, by name,
/// and each pin left out with why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolPinPorts {
    pub added: Vec<String>,
    pub refused: Vec<(String, PortPlacementError)>,
}

/// The port contract a symbol pin asks of its schematic: the pin's
/// direction, and the signal its electrical type carries, as one of the
/// typed combinations a port may take. A supply pin is a rail, whatever
/// its pin type says.
fn port_contract_for_symbol_pin(pin: &crate::state::SymbolPin) -> PortContract {
    use crate::state::SymbolElectricalType;
    let direction = pin.direction;
    let signal_type = match (direction, pin.electrical_type()) {
        (PortDirection::Supply, _)
        | (PortDirection::InOut, SymbolElectricalType::Power | SymbolElectricalType::Ground) => {
            PortSignalType::Power
        }
        (_, SymbolElectricalType::Logic) => PortSignalType::Logic,
        _ => PortSignalType::Analog,
    };
    let discipline = PortDiscipline::default();
    PortContract {
        direction,
        signal_type,
        discipline,
        netlist_order: None,
        documentation: format!(
            "{} {} {} interface port",
            pin.name.trim(),
            direction.keyword(),
            discipline.keyword()
        ),
    }
}

/// The one syntax rule for an interface pin's name.
///
/// A pin carries either one conductor or a declared vector, and the name says
/// which: `DATA[7:0]` parses as a declaration through
/// [`super::BusDeclaration::parse`] — the single authority for range syntax —
/// and a name with no bus delimiters is one conductor. Nothing between the two
/// is a pin. `DATA[3]` selects one member of a bus, and the bus is the pin
/// rather than the bit; the deck does not carry that spelling either — a
/// projected bit travels under its deck spelling, `DATA#3`.
///
/// Width is not bounded a second time here. Every conductor a pin declares
/// becomes one formal of the `.SUBCKT` header and one node of every instance,
/// so an unbounded range would be an unbounded deck — but the range is already
/// held to [`super::MAX_BUS_MEMBER_INDEX`] by the declaration parser, and a pin
/// declares the same member space a bus does: `DATA[4095:0]` is a legal bus and
/// a legal pin, and `D[4096:0]` is neither. A range the parser refuses is
/// reported in the parser's own words, so the author reads one sentence about
/// the member space wherever the range was written.
fn validate_port_name_syntax(
    name: &str,
    policy: super::NetNamingPolicy,
) -> Result<(), PortPlacementError> {
    if name.is_empty() {
        return Err(PortPlacementError::EmptyName);
    }
    if name.chars().count() > 128 {
        return Err(PortPlacementError::NameTooLong);
    }
    super::NetLabel::validate_name(name, policy).map_err(PortPlacementError::InvalidName)?;
    if name.contains(['[', ']', '<', '>'])
        && let Err(error) = super::BusDeclaration::parse(name)
    {
        return Err(match error {
            super::BusParseError::IndexOutOfRange(_) => PortPlacementError::DeclaredRange(error),
            _ => PortPlacementError::InvalidName(
                "a pin carries one conductor or a declared range such as DATA[7:0]; \
                 a single member such as DATA[3] is a bit of a bus, not a pin",
            ),
        });
    }
    Ok(())
}

/// The coherent direction/signal matrix.
///
/// A signal that travels either way travels either way whatever it carries, so
/// logic and analog each take In, Out and InOut. Power is the one that is not
/// symmetric: a rail is fed, not driven by the cell, so Power pairs with InOut
/// (a rail the cell both draws from and can feed) and with Supply (a rail the
/// parent feeds), and with nothing else.
///
/// This used to refuse `(Out, Logic)` and `(InOut, Logic)`, which is to say it
/// refused the output of every digital block in the product.
fn validate_contract_fields(contract: &PortContract) -> Result<(), PortPlacementError> {
    let valid_direction_type = matches!(
        (contract.direction, contract.signal_type),
        (PortDirection::In, PortSignalType::Logic)
            | (PortDirection::Out, PortSignalType::Logic)
            | (PortDirection::InOut, PortSignalType::Logic)
            | (PortDirection::In, PortSignalType::Analog)
            | (PortDirection::Out, PortSignalType::Analog)
            | (PortDirection::InOut, PortSignalType::Analog)
            | (PortDirection::InOut, PortSignalType::Power)
            | (PortDirection::Supply, PortSignalType::Power)
    );
    if !valid_direction_type {
        return Err(PortPlacementError::InvalidContract(
            "direction and signal type are not one of the supported typed combinations",
        ));
    }
    if contract.documentation.trim().is_empty() {
        return Err(PortPlacementError::InvalidContract(
            "documentation is empty",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Point;

    fn port(state: &mut SchematicState, name: &str, params: &str) -> u64 {
        let id = state.add_component(ComponentType::Port, Point::new(0, 0));
        let component = state
            .design
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|c| c.id == id)
            .expect("component exists");
        component.value = name.to_string();
        component.params = params.to_string();
        id
    }

    #[test]
    fn a_symbols_missing_pins_become_ports_inside_the_drawing_area_as_one_step() {
        use crate::state::{SymbolElectricalType, SymbolPin};
        let mut state = SchematicState::default();
        let existing = port(&mut state, "IN", "dir=in");
        state.add_component(ComponentType::Resistor, Point::new(100, 40));
        state.clear_undo_history();
        let before = state.design.document().components.clone();
        let pins = [
            SymbolPin::new("OUT", PortDirection::Out, None),
            SymbolPin::new("VDD", PortDirection::Supply, None),
            SymbolPin::new("CLK", PortDirection::In, None).with_contract(
                SymbolElectricalType::Logic,
                crate::state::SymbolPinSide::Left,
            ),
            SymbolPin::new("in", PortDirection::In, None),
        ];

        // A drawing area whose top left corner IN stands at.
        let area = rspice_schematic_editor::view::drawing_sheet::WorldRect {
            min_x: -60.0,
            min_y: -60.0,
            max_x: 600.0,
            max_y: 400.0,
        };
        let outcome = state
            .declare_ports_for_symbol_pins(&pins, "Create schematic pins from symbol", area)
            .expect("an editable schematic takes ports");

        assert_eq!(outcome.added, ["OUT", "VDD", "CLK"]);
        assert_eq!(
            outcome.refused.len(),
            1,
            "IN is declared already, in any case"
        );
        assert_eq!(outcome.refused[0].0, "in");
        let components = &state.design.document().components;
        assert_eq!(
            components[..before.len()],
            before[..],
            "nothing declared is touched"
        );
        let added = &components[before.len()..];
        let contracts = added
            .iter()
            .map(|port| port.port_contract().expect("a declared port"))
            .collect::<Vec<_>>();
        assert_eq!(
            contracts.iter().map(|c| c.direction).collect::<Vec<_>>(),
            [PortDirection::Out, PortDirection::Supply, PortDirection::In]
        );
        assert_eq!(contracts[1].signal_type, PortSignalType::Power);
        assert_eq!(contracts[2].signal_type, PortSignalType::Logic);
        // The output at the right edge, the rest down the left edge in
        // order, every port on the grid, inside the area and touching
        // nothing that was there.
        let grid = state.design.document().grid_size;
        let (out, vdd, clk) = (&added[0], &added[1], &added[2]);
        assert_eq!(vdd.pos.x, clk.pos.x);
        assert!(clk.pos.y > vdd.pos.y);
        assert!(out.pos.x > 300 && vdd.pos.x < 100, "{out:?} {vdd:?}");
        for port in added {
            assert!(port.pos.x % grid == 0 && port.pos.y % grid == 0);
            let (left, top, right, bottom) = port.bounding_box();
            assert!(
                f64::from(left) > area.min_x
                    && f64::from(top) > area.min_y
                    && f64::from(right) < area.max_x
                    && f64::from(bottom) < area.max_y,
                "{} stands inside the drawing area",
                port.value
            );
            for held in &before {
                let (held_left, held_top, held_right, held_bottom) = held.bounding_box();
                assert!(
                    right < held_left
                        || left > held_right
                        || bottom < held_top
                        || top > held_bottom,
                    "{} touches {}",
                    port.value,
                    held.value
                );
            }
        }
        let orders = state
            .interface_ports()
            .iter()
            .map(|port| port.name.clone())
            .collect::<Vec<_>>();
        assert_eq!(orders, ["IN", "OUT", "VDD", "CLK"]);

        assert_eq!(
            state.undo_description(),
            Some("Create schematic pins from symbol")
        );
        assert!(state.undo());
        assert_eq!(
            state.design.document().components,
            before,
            "one step undoes it all"
        );
        assert!(!state.can_undo());
        assert_eq!(existing, before[0].id);
    }

    /// A pin put down on the length of a wire would join its net.
    #[test]
    fn a_pin_made_from_a_symbol_stands_clear_of_a_wire_across_its_column() {
        use crate::state::SymbolPin;
        let area = rspice_schematic_editor::view::drawing_sheet::WorldRect {
            min_x: -60.0,
            min_y: -60.0,
            max_x: 600.0,
            max_y: 400.0,
        };
        let pins = [SymbolPin::new("IN", PortDirection::In, None)];
        let placed = |across: Option<i32>| {
            let mut state = SchematicState::default();
            if let Some(y) = across {
                state.add_wire(vec![Point::new(-400, y), Point::new(900, y)]);
            }
            state
                .declare_ports_for_symbol_pins(&pins, "Create schematic pins from symbol", area)
                .expect("an editable schematic takes ports");
            let port = state.design.document().components.last().expect("the pin");
            (port.pos, port.bounding_box())
        };
        let (first, _) = placed(None);
        let (moved, (_, top, _, _)) = placed(Some(first.y));
        assert_eq!(moved.x, first.x);
        assert!(top > first.y, "{moved:?} stands on the wire at {}", first.y);
    }

    #[test]
    fn interface_follows_document_order_and_dedupes() {
        let mut state = SchematicState::default();
        port(&mut state, "inp", "dir=in");
        port(&mut state, "out", "dir=out");
        port(&mut state, "vdd", "dir=supply");
        port(&mut state, "INP", "dir=in"); // duplicate, different case

        let ports = state.interface_ports();
        let names: Vec<&str> = ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["inp", "out", "vdd"]);
        assert_eq!(ports[0].direction, PortDirection::In);
        assert_eq!(ports[2].direction, PortDirection::Supply);
    }

    #[test]
    fn a_ports_name_declares_how_many_conductors_it_carries() {
        let mut state = SchematicState::default();
        port(&mut state, "DATA[3:0]", "dir=inout");
        port(&mut state, "EN", "dir=in");

        let ports = state.interface_ports();
        // The contract still has one entry per drawn pin: a vector is one pin
        // of the interface, and expanding it is the deck's business.
        assert_eq!(ports.len(), 2);
        assert_eq!(
            ports[0].vector().map(|declaration| declaration.width()),
            Some(4)
        );
        assert_eq!(ports[0].width(), 4);
        assert!(ports[1].vector().is_none());
        assert_eq!(ports[1].width(), 1);
    }

    #[test]
    fn unnamed_ports_declare_nothing() {
        let mut state = SchematicState::default();
        let id = state.add_component(ComponentType::Port, Point::new(0, 0));
        state
            .design
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|c| c.id == id)
            .expect("component exists")
            .value
            .clear();
        assert!(state.interface_ports().is_empty());
        assert!(!state.has_interface());
    }

    #[test]
    fn placed_ports_autoname_uniquely() {
        let mut state = SchematicState::default();
        state.add_component(ComponentType::Port, Point::new(0, 0));
        state.add_component(ComponentType::Port, Point::new(10, 0));
        let names: Vec<String> = state
            .design
            .document()
            .components
            .iter()
            .map(|c| c.value.clone())
            .collect();
        assert_eq!(names.len(), 2);
        assert_ne!(names[0], names[1]);
        assert!(names.iter().all(|n| !n.is_empty()));
    }

    #[test]
    fn suggested_name_is_valid_and_bounded_for_invalid_or_max_length_bases() {
        let mut state = SchematicState::default();
        port(&mut state, "PORT", "dir=in");
        assert_eq!(state.suggested_port_name("invalid name"), "PORT_2");

        let long = "A".repeat(128);
        port(&mut state, &long, "dir=in");
        let suggested = state.suggested_port_name(&long);
        assert_eq!(suggested.chars().count(), 128);
        assert!(suggested.ends_with("_2"));
        assert!(state.validate_new_port_name(&suggested).is_ok());
    }

    #[test]
    fn a_port_cannot_be_named_ground() {
        let mut state = SchematicState::default();
        for reserved in ["0", "gnd", "GND!", "Ground", "vdd!"] {
            let error = state
                .validate_new_port_name(reserved)
                .expect_err("a ground alias or global net is not an interface pin");
            assert!(
                matches!(&error, PortPlacementError::ReservedGroundName { name, .. } if name == reserved),
                "`{reserved}` was rejected as {error:?}"
            );
            assert!(
                error.to_string().contains(reserved),
                "the message names the port: {error}"
            );
        }
        // Ordinary supply pins keep working: no dialect ties them to node 0.
        for supply in ["GNDA", "VSS", "AGND", "VEE"] {
            assert_eq!(state.validate_new_port_name(supply), Ok(()));
        }

        // Every placement and rename path funnels through the same rejection.
        let pending = PendingPortPlacement::new(
            "GND",
            PortDirectionType::InOutPower,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        assert!(matches!(
            state.place_pending_port(Point::origin(), pending),
            Err(PortPlacementError::ReservedGroundName { .. })
        ));
        assert!(state.design.document().components.is_empty());

        let placed_id = port(&mut state, "BIAS", "dir=in");
        assert!(matches!(
            state.validate_edited_port_name(placed_id, "GROUND"),
            Err(PortPlacementError::ReservedGroundName { .. })
        ));

        // A net label may still mark the ground net.
        assert!(
            crate::state::NetLabel::validate_name(
                "0",
                state.design.document().document_policy.net_naming
            )
            .is_ok()
        );
    }

    /// The pin-name rule, at every gate that admits a name: a conductor or a
    /// declared range, never one member of one.
    #[test]
    fn a_pin_name_is_a_conductor_or_a_declared_range_and_never_one_member() {
        let mut state = SchematicState::default();
        for pin in ["DATA[7:0]", "ADDR<0:3>", "EN", "bias_1"] {
            assert_eq!(state.validate_new_port_name(pin), Ok(()), "{pin}");
        }
        for member in ["DATA[3]", "DATA<3>", "DATA[7:0]_2", "DATA[]", "DATA[3:3]"] {
            let error = state
                .validate_new_port_name(member)
                .expect_err("one bus member is not a pin");
            assert!(
                matches!(error, PortPlacementError::InvalidName(_)),
                "`{member}` was rejected as {error:?}"
            );
            // The message states the rule rather than only the verdict.
            assert!(
                error.to_string().contains("DATA[7:0]"),
                "the message states the rule: {error}"
            );
        }

        // The same rule guards a rename and an armed placement.
        let placed = port(&mut state, "DATA[7:0]", "dir=inout");
        assert!(matches!(
            state.validate_edited_port_name(placed, "DATA[3]"),
            Err(PortPlacementError::InvalidName(_))
        ));
        let pending = PendingPortPlacement::new(
            "DATA[3]",
            PortDirectionType::InOutPower,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        assert!(matches!(
            state.place_pending_port(Point::origin(), pending),
            Err(PortPlacementError::InvalidName(_))
        ));

        // Autonaming stays inside the rule: the suffix lands on the base so the
        // declared range survives, and the candidate it produces is accepted.
        let suggested = state.suggested_port_name("DATA[7:0]");
        assert_eq!(suggested, "DATA_2[7:0]");
        assert_eq!(state.validate_new_port_name(&suggested), Ok(()));
        assert_eq!(
            PortSpec {
                name: suggested,
                direction: PortDirection::InOut,
            }
            .width(),
            8
        );
    }

    /// A pin declares the member space a bus declares — no more and no less —
    /// and one sentence says so wherever the range was written. The whole space
    /// is a legal pin; a member past it is refused in the bus parser's own
    /// words rather than in a second sentence of this module's invention.
    #[test]
    fn a_pin_declares_the_same_member_space_a_bus_does() {
        let mut state = SchematicState::default();
        let highest = rspice_design::schematic::bus::MAX_BUS_MEMBER_INDEX as usize;

        let widest = format!("D[{highest}:0]");
        assert!(
            crate::state::BusDeclaration::parse(&widest).is_ok(),
            "the whole member space is a legal bus"
        );
        assert_eq!(
            crate::state::declared_width(&widest),
            highest + 1,
            "the widest accepted range spans the whole member space"
        );
        assert_eq!(state.validate_new_port_name(&widest), Ok(()));

        let too_wide = format!("D[{}:0]", highest + 1);
        let bus_refusal = crate::state::BusDeclaration::parse(&too_wide)
            .expect_err("a member past the space is not a bus");
        assert_eq!(
            state.validate_new_port_name(&too_wide),
            Err(PortPlacementError::DeclaredRange(bus_refusal.clone()))
        );
        assert_eq!(
            PortPlacementError::DeclaredRange(bus_refusal.clone()).to_string(),
            bus_refusal.to_string(),
            "the pin reports the bus refusal verbatim"
        );
        assert_eq!(
            bus_refusal.to_string(),
            format!(
                "bus member index {} is out of range: the highest member a bus declares is \
                 {highest}",
                highest + 1
            )
        );

        // The member space guards the rename and the armed placement too, so no
        // path can arrive at a header the deck cannot carry.
        let placed = port(&mut state, "EN", "dir=in");
        assert!(matches!(
            state.validate_edited_port_name(placed, &too_wide),
            Err(PortPlacementError::DeclaredRange(_))
        ));
        let baseline = state.design.document().components.clone();
        let pending = PendingPortPlacement::new(
            too_wide.as_str(),
            PortDirectionType::InOutPower,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        assert!(matches!(
            state.place_pending_port(Point::origin(), pending),
            Err(PortPlacementError::DeclaredRange(_))
        ));
        assert_eq!(state.design.document().components, baseline);

        // A bracketed name that is not a range at all still reads as the pin
        // rule it broke, not as a member-space sentence.
        assert!(matches!(
            state.validate_new_port_name("D[3]"),
            Err(PortPlacementError::InvalidName(_))
        ));
    }

    /// A supply pin is its own declared contract, and it stays one across the
    /// two encodings a project has: the `dir=`/`signal_type=` parameter pair
    /// the document stores, and the serialized [`PortSpec`] a bound instance
    /// carries. A supply that read back as `inout` would put the rail on the
    /// wrong symbol edge and drop the drive the topology preflight reads.
    #[test]
    fn a_supply_port_round_trips_as_a_supply_port() {
        assert_eq!(
            PortDirectionType::SupplyPower.direction(),
            PortDirection::Supply
        );
        assert_eq!(
            PortDirectionType::SupplyPower.signal_type(),
            PortSignalType::Power
        );

        let mut state = SchematicState::default();
        let pending = PendingPortPlacement::new(
            "VDDA",
            PortDirectionType::SupplyPower,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        let placed_id = state
            .place_pending_port(Point::new(20, 20), pending)
            .expect("a supply contract is one of the supported typed combinations");

        let encoded = serde_json::to_string(&state).expect("schematic serializes");
        let restored: SchematicState = serde_json::from_str(&encoded).expect("schematic restores");
        let restored_port = restored
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == placed_id)
            .expect("stable identity survives persistence");
        let contract = restored_port
            .port_contract()
            .expect("the restored port declares its contract");
        assert_eq!(contract.direction, PortDirection::Supply);
        assert_eq!(contract.signal_type, PortSignalType::Power);
        assert_eq!(
            restored.interface_ports()[0].direction,
            PortDirection::Supply
        );

        let spec = restored_port
            .port_spec()
            .expect("a named port declares a pin");
        let encoded_spec = serde_json::to_string(&spec).expect("a pin serializes");
        assert_eq!(
            serde_json::from_str::<PortSpec>(&encoded_spec).expect("a pin restores"),
            spec
        );
    }

    #[test]
    fn every_typed_contract_places_and_round_trips_losslessly() {
        for direction_type in PortDirectionType::ALL {
            for discipline in PortDiscipline::ALL {
                let mut state = SchematicState::default();
                let pending = PendingPortPlacement::new(
                    "PORT_A",
                    direction_type,
                    discipline,
                    state.topology_version(),
                    state.next_interface_order(),
                );
                let expected = pending.contract.clone();
                let stable_id = state
                    .place_pending_port(Point::new(10, 20), pending)
                    .expect("valid typed contract places atomically");
                let placed = state
                    .design
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == stable_id)
                    .expect("stable identity is retained");
                assert_eq!(placed.port_contract(), Some(expected.clone()));

                let encoded = serde_json::to_string(&state).expect("schematic serializes");
                let restored: SchematicState =
                    serde_json::from_str(&encoded).expect("schematic restores");
                let restored_port = restored
                    .design
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == stable_id)
                    .expect("stable identity survives persistence");
                assert_eq!(restored_port.port_contract(), Some(expected));
                assert!(restored.session.editor.pending_port_sequence.is_none());
            }
        }
    }

    #[test]
    fn typed_interface_order_survives_component_storage_reordering() {
        let mut state = SchematicState::default();
        for name in ["IN", "OUT"] {
            let pending = PendingPortPlacement::new(
                name,
                PortDirectionType::InputAnalog,
                PortDiscipline::Electrical,
                state.topology_version(),
                state.next_interface_order(),
            );
            state
                .place_pending_port(Point::origin(), pending)
                .expect("port places");
        }
        state.design.document_mut_for_test().components.reverse();

        let names = state
            .interface_ports()
            .into_iter()
            .map(|port| port.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["IN", "OUT"]);
        assert_eq!(state.next_interface_order(), 3);
    }

    #[test]
    fn duplicate_and_stale_pending_ports_make_no_document_change() {
        let mut state = SchematicState::default();
        port(&mut state, "BIAS_EN", "dir=in");
        let baseline = state.design.document().components.clone();
        let duplicate = PendingPortPlacement::new(
            "bias_en",
            PortDirectionType::InputLogic,
            PortDiscipline::Logic,
            state.topology_version(),
            state.next_interface_order(),
        );
        assert!(matches!(
            state.place_pending_port(Point::origin(), duplicate),
            Err(PortPlacementError::DuplicateName(_))
        ));
        assert_eq!(state.design.document().components, baseline);

        let stale = PendingPortPlacement::new(
            "UNIQUE",
            PortDirectionType::OutputAnalog,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        state.bump_topology_version();
        assert_eq!(
            state.place_pending_port(Point::origin(), stale),
            Err(PortPlacementError::StaleTopology)
        );
        assert_eq!(state.design.document().components, baseline);

        let mut malformed = PendingPortPlacement::new(
            "UNIQUE",
            PortDirectionType::OutputAnalog,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        // A signal type that is not coherent with the direction: a rail is fed
        // or bidirectional, never an output.
        malformed.contract.signal_type = PortSignalType::Power;
        assert!(matches!(
            state.place_pending_port(Point::origin(), malformed),
            Err(PortPlacementError::InvalidContract(_))
        ));
        assert_eq!(state.design.document().components, baseline);
    }

    /// The matrix a digital block needs. Direction and signal type are
    /// independent for logic and analog; power is the one pairing that is not
    /// symmetric, because a rail is fed rather than driven.
    #[test]
    fn output_logic_is_a_legal_contract() {
        let mut state = SchematicState::default();
        for (direction, signal) in [
            (PortDirection::In, PortSignalType::Logic),
            (PortDirection::Out, PortSignalType::Logic),
            (PortDirection::InOut, PortSignalType::Logic),
            (PortDirection::In, PortSignalType::Analog),
            (PortDirection::Out, PortSignalType::Analog),
            (PortDirection::InOut, PortSignalType::Analog),
            (PortDirection::InOut, PortSignalType::Power),
            (PortDirection::Supply, PortSignalType::Power),
        ] {
            let pending = PendingPortPlacement::from_contract(
                format!("PIN_{}_{}", direction.keyword(), signal.keyword()),
                direction,
                signal,
                PortDiscipline::Logic,
                state.topology_version(),
                state.next_interface_order(),
            );
            state
                .place_pending_port(Point::origin(), pending)
                .unwrap_or_else(|error| {
                    panic!("{direction:?}/{signal:?} is a coherent contract: {error}")
                });
        }

        for (direction, signal) in [
            (PortDirection::In, PortSignalType::Power),
            (PortDirection::Out, PortSignalType::Power),
            (PortDirection::Supply, PortSignalType::Logic),
            (PortDirection::Supply, PortSignalType::Analog),
        ] {
            let pending = PendingPortPlacement::from_contract(
                "REFUSED",
                direction,
                signal,
                PortDiscipline::Electrical,
                state.topology_version(),
                state.next_interface_order(),
            );
            assert!(
                matches!(
                    state.place_pending_port(Point::origin(), pending),
                    Err(PortPlacementError::InvalidContract(_))
                ),
                "{direction:?}/{signal:?} is not a coherent contract"
            );
        }
    }

    /// Each name in a sequence is measured against the document as it is when
    /// the click happens, which is the whole reason repeat placement works: the
    /// first placement bumps the topology version and takes the next interface
    /// order, and a payload frozen at arming time would have refused itself.
    #[test]
    fn a_sequence_builds_each_payload_against_the_live_document() {
        let mut state = SchematicState::default();
        let mut sequence = PendingPortSequence::new(
            ["INP", "INN", "OUT"].map(str::to_owned),
            PortDirection::In,
            PortSignalType::Analog,
            PortDiscipline::Electrical,
        );
        assert_eq!(sequence.total, 3);

        let mut placed = Vec::new();
        for expected_order in 1..=3 {
            assert_eq!(sequence.position(), expected_order);
            let pending = sequence
                .next_placement(state.topology_version(), state.next_interface_order())
                .expect("a name is still pending");
            assert_eq!(pending.expected_netlist_order, expected_order);
            assert_eq!(pending.expected_topology_version, state.topology_version());
            placed.push(pending.name.clone());
            state
                .place_pending_port(Point::new(10 * expected_order as i32, 0), pending)
                .expect("each name places in turn");
            let more = sequence.advance();
            assert_eq!(more, expected_order < 3);
        }

        assert_eq!(placed, ["INP", "INN", "OUT"]);
        assert!(
            sequence
                .next_placement(state.topology_version(), state.next_interface_order())
                .is_none()
        );
        assert_eq!(
            state
                .interface_ports()
                .into_iter()
                .map(|port| port.name)
                .collect::<Vec<_>>(),
            ["INP", "INN", "OUT"]
        );
        assert_eq!(state.next_interface_order(), 4);
    }

    /// A name taken between arming and the click is refused by the model, in
    /// the model's own words, and the sequence is untouched by the refusal.
    #[test]
    fn a_name_taken_after_arming_is_refused_at_the_click() {
        let mut state = SchematicState::default();
        let mut sequence = PendingPortSequence::new(
            ["EN".to_owned(), "OUT".to_owned()],
            PortDirection::Out,
            PortSignalType::Logic,
            PortDiscipline::Logic,
        );
        port(&mut state, "en", "dir=in");

        let pending = sequence
            .next_placement(state.topology_version(), state.next_interface_order())
            .expect("a pending name");
        assert!(matches!(
            state.place_pending_port(Point::origin(), pending),
            Err(PortPlacementError::DuplicateName(_))
        ));
        assert_eq!(sequence.next_name(), Some("EN"));
        assert_eq!(sequence.position(), 1);

        sequence.advance();
        let pending = sequence
            .next_placement(state.topology_version(), state.next_interface_order())
            .expect("the second name");
        state
            .place_pending_port(Point::new(20, 0), pending)
            .expect("the untaken name still places");
        assert_eq!(sequence.next_name(), Some("OUT"));
    }

    #[test]
    fn edited_contract_rejects_invalid_type_pair_empty_docs_and_duplicate_order() {
        let mut state = SchematicState::default();
        let first = PendingPortPlacement::new(
            "IN",
            PortDirectionType::InputAnalog,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        let first_id = state
            .place_pending_port(Point::origin(), first)
            .expect("first port places");
        let second = PendingPortPlacement::new(
            "OUT",
            PortDirectionType::OutputAnalog,
            PortDiscipline::Electrical,
            state.topology_version(),
            state.next_interface_order(),
        );
        let second_id = state
            .place_pending_port(Point::origin(), second)
            .expect("second port places");
        let baseline = state
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == second_id)
            .expect("second port exists")
            .clone();

        let rewrite = |component: &Component, key: &str, value: String| {
            let mut candidate = component.clone();
            let mut params = crate::state::parse_params_string(&candidate.params);
            params.insert(key.to_owned(), value);
            candidate.params = crate::state::format_params_string(&params);
            candidate
        };
        // Output logic is supported; a power signal cannot be output-only.
        let invalid_pair = rewrite(&baseline, "signal_type", "power".to_owned());
        assert!(matches!(
            state.validate_edited_port_contract(second_id, &invalid_pair),
            Err(PortPlacementError::InvalidContract(_))
        ));

        let empty_docs = rewrite(&baseline, "documentation", String::new());
        assert!(matches!(
            state.validate_edited_port_contract(second_id, &empty_docs),
            Err(PortPlacementError::InvalidContract(_))
        ));

        let first_order = state
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == first_id)
            .and_then(Component::port_contract)
            .and_then(|contract| contract.netlist_order)
            .expect("first order");
        let duplicate_order = rewrite(&baseline, "interface_order", first_order.to_string());
        assert!(matches!(
            state.validate_edited_port_contract(second_id, &duplicate_order),
            Err(PortPlacementError::InvalidContract(_))
        ));
    }

    /// A bound instance's electrical terminals follow the generated,
    /// direction-aware symbol layout, in interface order.
    #[test]
    fn bound_instance_terminals_follow_the_generated_layout() {
        use crate::state::LibraryCellInstance;

        let specs = vec![
            PortSpec {
                name: "inp".into(),
                direction: PortDirection::In,
            },
            PortSpec {
                name: "inn".into(),
                direction: PortDirection::In,
            },
            PortSpec {
                name: "out".into(),
                direction: PortDirection::Out,
            },
            PortSpec {
                name: "vdd".into(),
                direction: PortDirection::Supply,
            },
            PortSpec {
                name: "vss".into(),
                direction: PortDirection::Supply,
            },
        ];
        let mut binding = LibraryCellInstance::new("work", "ota_5t", "schematic");
        binding.bind_interface(&specs);

        let mut state = SchematicState::default();
        let id = state.add_library_cell_component(Point::new(100, 100), binding);
        let component = state
            .design
            .document()
            .components
            .iter()
            .find(|c| c.id == id)
            .expect("instance exists");

        let terminals = component.terminal_positions();
        assert_eq!(terminals.len(), 5);
        // An amplifier's pin set draws the triangle.
        assert_eq!(terminals[0].1, Point::new(60, 80)); // inp — left, upper
        assert_eq!(terminals[1].1, Point::new(60, 120)); // inn — left, lower
        assert_eq!(terminals[2].1, Point::new(140, 100)); // out — the apex
        assert_eq!(terminals[3].1, Point::new(100, 60)); // vdd — top rail
        assert_eq!(terminals[4].1, Point::new(100, 140)); // vss — bottom rail
    }
}
