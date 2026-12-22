//! Which supply a mixed boundary converts against.
//!
//! Both boundary routes need one number: the level a discrete `1` reaches on
//! an analog node, and the level whose half is the threshold a discrete input
//! compares against. The deck can state it (`.param vcc`, or the parameter
//! `.options auto_bridge_parm_d` renames), a `connectrules` block can state it
//! for one boundary (`vsup`), and otherwise it has to be derived.
//!
//! # Why a derived supply is said out loud
//!
//! It used to be 3.3 V whenever the deck did not say, whatever the deck's
//! rails were. A 1 V core and a 5 V I/O ring both converted at 3.3 V, and
//! nothing in the run said so: the number was not so much wrong as unrelated
//! to the circuit. So the rail that reaches the boundary is used when there is
//! exactly one, with a warning naming it and the parameter that would make it
//! explicit; 3.3 V survives as the answer when no rail reaches the boundary at
//! all, also with a warning; and two rails is a refusal, because picking one
//! of two supplies on the author's behalf is the silent default with extra
//! steps.
//!
//! # One resolver, both boundaries
//!
//! The XSPICE auto-bridge planner and the Verilog-AMS mixed host ask the same
//! question of the same deck, so they ask it here. A deck carrying both gets
//! one answer per *net*, not one per route: the supply is a property of where
//! the net sits in the circuit, which is why the reachability walk is over the
//! netlist rather than over either route's own vocabulary.
//!
//! What counts as a rail and what counts as reaching are stated by
//! [`crate::netlist::analyze_supply_reachability`], which owns both rules.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use crate::SimulationError;
use crate::circuit::{ConverterInsertion, ConverterSource};
use crate::netlist::{
    Element, ElementKind, FunctionalDriveHint, Netlist, analyze_supply_reachability,
};
use crate::notice::BoundarySupplyKind;

/// The level a boundary converts against when the deck names no supply and no
/// rail reaches it.
///
/// This is the number every boundary used to get unconditionally, kept as the
/// answer for the case it was always right for: a deck with no power supply in
/// it at all, which is most small mixed-signal test decks.
pub(super) const DEFAULT_BOUNDARY_SUPPLY: crate::Value = 3.3;

/// Two rails are the same supply when their levels agree this closely,
/// relative to the larger of the two.
///
/// The tolerance exists for rails written as expressions that evaluate to the
/// same volt through different arithmetic, not to merge nearby supplies: 1.8 V
/// and 1.85 V are two supplies and the refusal should say so.
const SUPPLY_LEVEL_TOLERANCE: crate::Value = 1e-9;

/// PSpice's global digital supply net, which its default TTL supply
/// `DIGIFPWR` holds at [`PSPICE_DEFAULT_DIGITAL_SUPPLY`] when the deck does
/// not drive it (PSpice User's Guide, chapter 15, "Default digital power
/// supplies").
const PSPICE_DEFAULT_DPWR: &str = "$G_DPWR";

/// The level `DIGIFPWR` gives `$G_DPWR`, in volts, above its ground,
/// `$G_DGND`, which it holds at 0 V.
const PSPICE_DEFAULT_DIGITAL_SUPPLY: crate::Value = 5.0;

/// PSpice's global digital ground net.
const PSPICE_DEFAULT_DGND: &str = "$G_DGND";

/// A PSpice U-device's digital power and ground pins, which PSpice converts
/// each of its analog boundaries against.
#[derive(Debug, Clone)]
struct DevicePowerPins {
    device: String,
    dpwr: String,
    dgnd: String,
}

/// Where one boundary net's supply came from.
#[derive(Debug, Clone)]
pub(super) enum SupplyDerivation {
    /// The deck named it: `.param vcc`, the parameter
    /// `.options auto_bridge_parm_d` renames, or a subcircuit-scoped value for
    /// this net. Authoritative and silent, as it has always been. The
    /// parameter is named in the converter's insertion record.
    Declared { parameter: String },
    /// Exactly one rail reaches this net. The boundary binds to the rail's
    /// node live: see [`live_supply_net`].
    Derived {
        source: String,
        level: crate::Value,
        node: String,
    },
    /// No rail reaches this net.
    Defaulted,
    /// More than one rail reaches this net, at different levels.
    Ambiguous { rails: Vec<(String, crate::Value)> },
    /// The bridged HDL port's `attribute` (`supplySensitivity`) names `net`,
    /// the circuit's own name for it. The built-in converter binds to it
    /// live, above `.param vcc` and a connect statement's numeric `vsup`;
    /// only a statement naming a net outranks it.
    #[cfg(feature = "veriloga")]
    Attribute { attribute: String, net: String },
    /// The PSpice U-devices on this net name their own supply: PSpice
    /// converts each of their pins at its device's DPWR. `device` is the
    /// first of them. `node` is the DPWR net the boundary binds to live; it
    /// is `None` for PSpice's default supply, and for devices whose DPWR nets
    /// differ but sit at one level.
    Device {
        device: String,
        level: crate::Value,
        node: Option<String>,
    },
    /// A U-device on this net has power pins that name no one supply, or a
    /// pin the interface generator could not give converters of its own.
    DeviceRefused { reason: String },
    /// Functional logic parts drive this net, all at one pair of levels:
    /// `part`, the first of them, drives it high at `high` and low at `low`.
    /// Their output stages are controlled sources, which the rail walk does
    /// not see, and the level they drive is the one a converter reading the
    /// net has to compare against.
    Driven {
        part: String,
        high: crate::Value,
        low: crate::Value,
    },
    /// Two functional logic parts drive this net at different levels: each
    /// part with its `VHIGH` and `VLOW`.
    DriversDisagree {
        first: (String, crate::Value, crate::Value),
        other: (String, crate::Value, crate::Value),
    },
}

/// What one PSpice U-device's power pins say of the supply its pins convert
/// at.
#[derive(Debug, Clone)]
pub(super) enum DeviceSupply {
    /// Its DGND is ground, as it is when no rail holds it off 0 V, and its
    /// DPWR is at `level`: on the one rail that reaches it, for `live`, or
    /// else PSpice's undriven `$G_DPWR`.
    Grounded { level: crate::Value, live: bool },
    /// A rail holds its DGND at `ground`, and its DPWR is at `level`, above
    /// it.
    Offset {
        level: crate::Value,
        ground: crate::Value,
    },
    /// No rail reaches its DPWR, and its DGND is ground: it names no supply.
    Unnamed,
    /// Its power pins name no one supply, for the reason given, said of the
    /// device.
    Refused(String),
}

#[cfg(feature = "veriloga")]
impl SupplyDerivation {
    /// Whether an HDL port's attribute named the supply.
    pub(super) fn is_attribute(&self) -> bool {
        matches!(self, Self::Attribute { .. })
    }
}

/// One boundary net's supply, and where it came from.
#[derive(Debug, Clone)]
pub(super) struct ResolvedSupply {
    pub(super) level: crate::Value,
    pub(super) derivation: SupplyDerivation,
}

/// The per-design answer to "what supply does this boundary net convert
/// against", shared by both boundary routes.
pub(super) struct BoundarySupplies<'a> {
    declared: Option<crate::Value>,
    parameter: String,
    elements: &'a [Element],
    reference: Option<&'a str>,
    /// The PSpice U-devices whose digital pins touch each net, by upper-case
    /// net name.
    device_power: BTreeMap<String, Vec<DevicePowerPins>>,
    /// Worked out when the first boundary net asks, so a design with no
    /// boundary never walks its sources for rails.
    reachability: OnceCell<crate::netlist::SupplyReachability>,
    /// Nets already spoken about, so a design with one boundary net and two
    /// bridges on it says its sentence once.
    reported: RefCell<BTreeSet<String>>,
    /// The functional logic outputs on each net, by upper-case net name.
    drivers: BTreeMap<String, Vec<&'a FunctionalDriveHint>>,
}

impl<'a> BoundarySupplies<'a> {
    /// `reference` is the net a deck that names no node 0 has aliased to it,
    /// which is ground to a rail as `0` is. `drives` are the nets the
    /// flattener found functional logic outputs on.
    pub(super) fn new(
        netlist: &Netlist,
        flat_elements: &'a [Element],
        reference: Option<&'a str>,
        drives: &'a [FunctionalDriveHint],
    ) -> Self {
        let mut drivers: BTreeMap<String, Vec<&'a FunctionalDriveHint>> = BTreeMap::new();
        for drive in drives {
            drivers
                .entry(drive.node.to_ascii_uppercase())
                .or_default()
                .push(drive);
        }
        let parameter = netlist
            .options
            .auto_bridge_param_name("d")
            .unwrap_or("vcc")
            .to_string();
        let declared = netlist
            .params
            .get(&parameter)
            .filter(|value| value.is_finite());
        Self {
            declared,
            parameter,
            elements: flat_elements,
            reference,
            device_power: device_power_by_net(flat_elements),
            reachability: OnceCell::new(),
            reported: RefCell::new(BTreeSet::new()),
            drivers,
        }
    }

    fn reachability(&self) -> &crate::netlist::SupplyReachability {
        self.reachability
            .get_or_init(|| analyze_supply_reachability(self.elements, self.reference))
    }

    /// One boundary net's supply.
    ///
    /// The PSpice U-devices on the net outrank everything: their DPWR pins
    /// are the deck's own statement of the supply each of their pins
    /// converts at. `scoped` is a value the deck stated for this net
    /// specifically -- the subcircuit-scoped `vcc` the flattener records for
    /// a hierarchical instance -- and outranks the design-wide parameter, as
    /// it always has. Below both, a net functional logic parts drive converts
    /// at the level they drive, which no rail walk can see; the walk answers
    /// every other net.
    pub(super) fn resolve(&self, node_label: &str, scoped: Option<crate::Value>) -> ResolvedSupply {
        if let Some(resolved) = self.device_supply(node_label) {
            return resolved;
        }
        if let Some(level) = scoped.filter(|value| value.is_finite()).or(self.declared) {
            return ResolvedSupply {
                level,
                derivation: SupplyDerivation::Declared {
                    parameter: self.parameter.clone(),
                },
            };
        }
        if let Some(resolved) = self.driven_supply(node_label) {
            return resolved;
        }

        match self.distinct_rails(node_label).as_slice() {
            [] => ResolvedSupply {
                level: DEFAULT_BOUNDARY_SUPPLY,
                derivation: SupplyDerivation::Defaulted,
            },
            [only] => ResolvedSupply {
                level: only.level,
                derivation: SupplyDerivation::Derived {
                    source: only.source.clone(),
                    level: only.level,
                    node: only.node.clone(),
                },
            },
            many => ResolvedSupply {
                level: DEFAULT_BOUNDARY_SUPPLY,
                derivation: SupplyDerivation::Ambiguous {
                    rails: many
                        .iter()
                        .map(|rail| (rail.source.clone(), rail.level))
                        .collect(),
                },
            },
        }
    }

    /// The level the functional logic outputs on `node_label` drive, if any
    /// do. Outputs that agree are one driver, as a tri-state bus of like parts
    /// is; outputs that disagree are refused when the level is used.
    fn driven_supply(&self, node_label: &str) -> Option<ResolvedSupply> {
        let drivers = self.drivers.get(&node_label.to_ascii_uppercase())?;
        let (first, rest) = drivers.split_first()?;
        let levels = |drive: &FunctionalDriveHint| (drive.part.clone(), drive.high, drive.low);
        if let Some(other) = rest
            .iter()
            .find(|other| !same_level(other.high, first.high) || !same_level(other.low, first.low))
        {
            return Some(ResolvedSupply {
                level: DEFAULT_BOUNDARY_SUPPLY,
                derivation: SupplyDerivation::DriversDisagree {
                    first: levels(first),
                    other: levels(other),
                },
            });
        }
        Some(ResolvedSupply {
            level: first.high,
            derivation: SupplyDerivation::Driven {
                part: first.part.clone(),
                high: first.high,
                low: first.low,
            },
        })
    }

    /// The supply the PSpice U-devices on `node_label` name, if any of them
    /// names one RSpice can find.
    ///
    /// A device's DPWR net converts at the one rail that reaches it, bound
    /// live; an undriven `$G_DPWR` at PSpice's default 5 V; a DPWR net no rail
    /// reaches names nothing, and the net falls back to the rails that reach
    /// it. PSpice gives every device pin an interface at its own device's
    /// supply, and the interface generator ([`super::pspice_interfaces`])
    /// has given pins of their own every pin whose devices disagree, or whose
    /// DGND is held off ground, so the devices left on one net share a
    /// grounded supply. What can still be refused is a device whose power
    /// pins name no one supply, and a pin the generator could not move.
    fn device_supply(&self, node_label: &str) -> Option<ResolvedSupply> {
        let devices = self.device_power.get(&node_label.to_ascii_uppercase())?;
        let refused = |reason: String| ResolvedSupply {
            level: DEFAULT_BOUNDARY_SUPPLY,
            derivation: SupplyDerivation::DeviceRefused { reason },
        };
        let mut supplies: Vec<(&DevicePowerPins, crate::Value, Option<&str>)> = Vec::new();
        for pins in devices {
            match self.device_supply_of(&pins.dpwr, &pins.dgnd) {
                DeviceSupply::Refused(reason) => {
                    return Some(refused(format!(
                        "boundary net '{node_label}' connects U-device {}, {reason}",
                        pins.device
                    )));
                }
                DeviceSupply::Offset { ground, .. } => {
                    return Some(refused(format!(
                        "boundary net '{node_label}' connects U-device {}, whose DGND net '{}' \
                         is held at {ground} V, through {UNMOVED_PIN}",
                        pins.device, pins.dgnd
                    )));
                }
                DeviceSupply::Grounded { level, live } => {
                    supplies.push((pins, level, live.then_some(pins.dpwr.as_str())));
                }
                DeviceSupply::Unnamed => {}
            }
        }
        let ((first, level, node), rest) = supplies.split_first()?;
        if let Some((other, other_level, _)) = rest
            .iter()
            .find(|(_, other, _)| !same_level(*other, *level))
        {
            return Some(refused(format!(
                "boundary net '{node_label}' connects U-device {}, whose DPWR net '{}' is at {level} \
                 V, and U-device {}, whose DPWR net '{}' is at {other_level} V, through \
                 {UNMOVED_PIN}",
                first.device, first.dpwr, other.device, other.dpwr
            )));
        }
        let shared_node = node.filter(|node| {
            rest.iter()
                .all(|(_, _, other)| other.is_some_and(|other| other.eq_ignore_ascii_case(node)))
        });
        Some(ResolvedSupply {
            level: *level,
            derivation: SupplyDerivation::Device {
                device: first.device.clone(),
                level: *level,
                node: shared_node.map(str::to_string),
            },
        })
    }

    /// What one U-device's power pins, `dpwr` and `dgnd`, say of its
    /// supply.
    ///
    /// A DGND a 0 V rail holds is ground. PSpice's `DIGIFPWR` holds an
    /// undriven `$G_DPWR` 5 V above `$G_DGND`.
    pub(super) fn device_supply_of(&self, dpwr: &str, dgnd: &str) -> DeviceSupply {
        let named = |rails: &[&crate::netlist::SupplyRail]| {
            rails
                .iter()
                .map(|rail| format!("{} = {} V", rail.source, rail.level))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let ground = match self.distinct_rails(dgnd).as_slice() {
            [] => None,
            [only] if same_level(only.level, 0.0) => None,
            [only] => Some(*only),
            many => {
                return DeviceSupply::Refused(format!(
                    "whose DGND net '{dgnd}' is reached by {} supply rails at different levels \
                     ({}); RSpice will not choose one of them for you.",
                    many.len(),
                    named(many)
                ));
            }
        };
        let (level, live) = match self.distinct_rails(dpwr).as_slice() {
            [] if dpwr.eq_ignore_ascii_case(PSPICE_DEFAULT_DPWR) => (
                PSPICE_DEFAULT_DIGITAL_SUPPLY + self.ground_level(PSPICE_DEFAULT_DGND),
                false,
            ),
            [] => {
                return match ground {
                    None => DeviceSupply::Unnamed,
                    Some(rail) => DeviceSupply::Refused(format!(
                        "whose DGND net '{dgnd}' is held at {} V by {}, while no supply \
                         reaches its DPWR net '{dpwr}'.",
                        rail.level, rail.source
                    )),
                };
            }
            [only] => (only.level, true),
            many => {
                return DeviceSupply::Refused(format!(
                    "whose DPWR net '{dpwr}' is reached by {} supply rails at different levels \
                     ({}); RSpice will not choose one of them for you.",
                    many.len(),
                    named(many)
                ));
            }
        };
        match ground {
            None => DeviceSupply::Grounded { level, live },
            Some(rail) if level > rail.level => DeviceSupply::Offset {
                level,
                ground: rail.level,
            },
            Some(rail) => DeviceSupply::Refused(format!(
                "whose DPWR net '{dpwr}', at {level} V, is not above its DGND net '{dgnd}', held \
                 at {} V by {}.",
                rail.level, rail.source
            )),
        }
    }

    /// The level of the one rail that holds `net`, or 0 V.
    fn ground_level(&self, net: &str) -> crate::Value {
        match self.distinct_rails(net).as_slice() {
            [only] => only.level,
            _ => 0.0,
        }
    }

    /// Whether any rail reaches `net`.
    pub(super) fn is_reached(&self, net: &str) -> bool {
        !self.reachability().rails_reaching(net).is_empty()
    }

    /// The rails that reach `node_label`, one per distinct level.
    fn distinct_rails(&self, node_label: &str) -> Vec<&crate::netlist::SupplyRail> {
        let mut distinct: Vec<&crate::netlist::SupplyRail> = Vec::new();
        for rail in self.reachability().rails_reaching(node_label) {
            if !distinct
                .iter()
                .any(|kept| same_level(kept.level, rail.level))
            {
                distinct.push(rail);
            }
        }
        distinct
    }

    /// The one constant rail that reaches `node_label`, if exactly one does.
    ///
    /// Unlike [`Self::resolve`], a deck parameter does not answer this: a
    /// supply port needs a net to be wired to, and `.param vcc` is a level.
    #[cfg(feature = "veriloga")]
    pub(super) fn inferred_rail(&self, node_label: &str) -> Option<SupplyDerivation> {
        // Only `Derived` is returned, so a caller matches it alone.
        match self.distinct_rails(node_label).as_slice() {
            [only] => Some(SupplyDerivation::Derived {
                source: only.source.clone(),
                level: only.level,
                node: only.node.clone(),
            }),
            _ => None,
        }
    }

    /// The DC level of the rail that holds `net` itself, if a constant source
    /// does: the nominal level of a supply bound live to it.
    #[cfg(feature = "veriloga")]
    pub(super) fn rail_level(&self, net: &str) -> Option<crate::Value> {
        self.reachability()
            .rails_reaching(net)
            .iter()
            .find(|rail| rail.node.eq_ignore_ascii_case(net))
            .map(|rail| rail.level)
    }

    /// Say what a boundary net's supply was derived from, or refuse to guess.
    ///
    /// Call this only where the derived number is actually about to be used: a
    /// boundary whose `connectrules` block states a `vsup` takes that instead,
    /// and warning about a rail nothing consulted would be noise.
    pub(super) fn report(
        &self,
        node_label: &str,
        derivation: &SupplyDerivation,
        live: bool,
    ) -> Result<(), SimulationError> {
        if let SupplyDerivation::DeviceRefused { reason } = derivation {
            return Err(SimulationError::Circuit(reason.clone()));
        }
        if let SupplyDerivation::Ambiguous { rails } = derivation {
            let named = rails
                .iter()
                .map(|(source, level)| format!("{source} = {level} V"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(SimulationError::Circuit(format!(
                "boundary net '{node_label}' is reached by {} supply rails at different levels \
                 ({named}); RSpice will not choose one of them for you. Set '.param {}=<volts>' \
                 for the design, or give this boundary a connectrules block with an explicit \
                 vsup.",
                rails.len(),
                self.parameter
            )));
        }
        if let SupplyDerivation::DriversDisagree { first, other } = derivation {
            let named = |(part, high, low): &(String, crate::Value, crate::Value)| {
                if *low == 0.0 {
                    format!("{part} at {high} V")
                } else {
                    format!("{part} between {low} V and {high} V")
                }
            };
            return Err(SimulationError::Circuit(format!(
                "boundary net '{node_label}' is driven by {} and by {}, and RSpice will not \
                 choose one of those levels for you. Give the parts the same VHIGH and VLOW, set \
                 '.param {}=<volts>' for the design, or give this boundary a connectrules block \
                 with an explicit vsup.",
                named(first),
                named(other),
                self.parameter
            )));
        }

        if !self
            .reported
            .borrow_mut()
            .insert(node_label.to_ascii_uppercase())
        {
            return Ok(());
        }

        let (kind, level, from, stated) = match derivation {
            SupplyDerivation::Declared { .. }
            | SupplyDerivation::Ambiguous { .. }
            | SupplyDerivation::DeviceRefused { .. }
            | SupplyDerivation::DriversDisagree { .. } => {
                return Ok(());
            }
            SupplyDerivation::Driven { part, high, low } => {
                if *low == 0.0 {
                    log::info!(
                        "supply for boundary net '{node_label}' is the level {part} drives, \
                         VHIGH = {high} V"
                    );
                } else {
                    log::info!(
                        "supply for boundary net '{node_label}' is the swing {part} drives, \
                         VLOW = {low} V to VHIGH = {high} V"
                    );
                }
                return Ok(());
            }
            SupplyDerivation::Device {
                device,
                level,
                node,
            } => {
                match node {
                    Some(net) if live => log::info!(
                        "supply for boundary net '{node_label}' is the DPWR pin of {device}, net \
                         '{net}' = {level} V, bound live"
                    ),
                    Some(net) => log::info!(
                        "supply for boundary net '{node_label}' is the DPWR pin of {device}, net \
                         '{net}' = {level} V"
                    ),
                    None => log::info!(
                        "supply for boundary net '{node_label}' is the DPWR pin of {device} at \
                         {level} V"
                    ),
                }
                return Ok(());
            }
            #[cfg(feature = "veriloga")]
            SupplyDerivation::Attribute { attribute, net } => {
                log::info!(
                    "supply for boundary net '{node_label}' is net '{net}', bound live (named by \
                     the {attribute} attribute of the HDL port it bridges)"
                );
                return Ok(());
            }
            SupplyDerivation::Derived {
                source,
                level,
                node,
            } if live => (
                BoundarySupplyKind::Inferred,
                *level,
                Some(source.as_str()),
                crate::log_scope::warn_line!(
                    "supply for boundary net '{node_label}' derived from {source} = {level} V, \
                     bound live to net '{node}' (inferred); set '.param {}={level}' to make it \
                     explicit and static",
                    self.parameter
                ),
            ),
            SupplyDerivation::Derived { source, level, .. } => (
                BoundarySupplyKind::Inferred,
                *level,
                Some(source.as_str()),
                crate::log_scope::warn_line!(
                    "supply for boundary net '{node_label}' derived from {source} = {level} V; \
                     set '.param {}={level}' to make it explicit",
                    self.parameter
                ),
            ),
            SupplyDerivation::Defaulted => (
                BoundarySupplyKind::Defaulted,
                DEFAULT_BOUNDARY_SUPPLY,
                None,
                crate::log_scope::warn_line!(
                    "no supply reaches boundary net '{node_label}'; defaulting to \
                     {DEFAULT_BOUNDARY_SUPPLY} V. Set '.param {}=<volts>' to say what it is",
                    self.parameter
                ),
            ),
        };
        crate::notice::boundary_supply(node_label, kind, level, from, stated);
        Ok(())
    }
}

/// The net a planned boundary's supply binds to live, if it binds to one.
///
/// A connect statement naming a net (`#(.vsup(vdd))`) binds to it, declared.
/// A connect statement stating a level, or the deck's `.param`, is static, as
/// Spectre's default connect rules are. A rail inferred from the netlist binds
/// to the rail's node, because that inference is a statement about which net
/// the boundary is powered from, and Spectre's supply-sensitive connect
/// modules read that net's voltage rather than a snapshot of it.
///
/// The A/D and D/A converters track a supply, and so does the built-in
/// connect-rule bidirectional converter; ngspice's `bidi_bridge`, which an
/// XSPICE boundary no connect rule reaches still uses, converts against its
/// static level.
pub(super) fn live_supply_net(bridge: &super::PlannedXspiceAutoBridge) -> Option<&str> {
    let tracks = match bridge.kind {
        super::XspiceAutoBridgeKind::Adc | super::XspiceAutoBridgeKind::Dac => true,
        #[cfg(feature = "veriloga")]
        super::XspiceAutoBridgeKind::Bidi => super::connect_modules::converts_built_in(bridge),
        _ => false,
    };
    if !tracks {
        return None;
    }
    #[cfg(feature = "veriloga")]
    if let Some(selected) = &bridge.connect_module {
        if let Some(net) = selected.supply_net() {
            return Some(net);
        }
        // An HDL port's supplySensitivity outranks a numeric vsup.
        if selected.states_supply()
            && !bridge
                .supply
                .as_ref()
                .is_some_and(SupplyDerivation::is_attribute)
        {
            return None;
        }
    }
    match bridge.supply.as_ref()? {
        SupplyDerivation::Derived { node, .. } => Some(node),
        SupplyDerivation::Device { node, .. } => node.as_deref(),
        #[cfg(feature = "veriloga")]
        SupplyDerivation::Attribute { net, .. } => Some(net),
        SupplyDerivation::Declared { .. }
        | SupplyDerivation::Defaulted
        | SupplyDerivation::Ambiguous { .. }
        | SupplyDerivation::DeviceRefused { .. }
        | SupplyDerivation::Driven { .. }
        | SupplyDerivation::DriversDisagree { .. } => None,
    }
}

/// The low level of the swing a functional logic part drives on a planned
/// boundary, where that is not ground.
///
/// The converters convert against one supply from ground: an A/D compares
/// at half of it and a D/A drives low at 0 V. A part driving from `VLOW`
/// to `VHIGH` is read at their midpoint and driven low at `VLOW`, so each
/// converter is told the low level too, where its law can carry it.
pub(super) fn driven_low(bridge: &super::PlannedXspiceAutoBridge) -> Option<crate::Value> {
    match bridge.supply.as_ref()? {
        SupplyDerivation::Driven { low, .. } if *low != 0.0 => Some(*low),
        _ => None,
    }
}

/// Say that a template's card was given only the high level of a part that
/// does not drive low at ground, so a level the card works out from it is
/// not one of the part's swing. Said of a net once per run.
pub(super) fn warn_template_reads_from_ground(
    node_label: &str,
    bridge: &super::PlannedXspiceAutoBridge,
    key: &str,
) {
    let Some(SupplyDerivation::Driven { part, high, low }) = &bridge.supply else {
        return;
    };
    if *low == 0.0 {
        return;
    }
    let warning = format!(
        "boundary net '{node_label}' is driven by {part} between {low} V and {high} V, but bridge \
         template '{key}' is given one supply above ground, vcc = {high} V, as ngspice gives it. \
         A threshold the template works out from vcc is not the midpoint of that swing. Write \
         the levels into the template, or set VLOW of {part} to 0 V"
    );
    if crate::log_scope::first_saying(&warning) {
        log::warn!("{warning}");
    }
}

/// The circuit node a planned converter's live supply binds to.
///
/// A connect statement may name a net the deck does not have, which is a
/// refusal naming both rather than a converter silently left static.
pub(super) fn live_supply_node(
    circuit: &crate::CircuitData,
    bridge: &super::PlannedXspiceAutoBridge,
) -> Result<Option<usize>, SimulationError> {
    let Some(net) = live_supply_net(bridge) else {
        return Ok(None);
    };
    match circuit.get_node_by_name(net) {
        Some(node) if node > 0 => Ok(Some(node)),
        _ => {
            let names = circuit.node_names_sorted();
            Err(SimulationError::Circuit(format!(
                "boundary net '{}' converts against supply net '{net}', which is not a net of \
                 this circuit (or is ground); name the net that powers the boundary",
                super::xspice_auto_bridge_node_label(Some(&names), bridge.node)
            )))
        }
    }
}

/// The supply-tracking form of a built-in converter: the model reads its
/// supply through a `sup` port wired to `supply`. The Verilog-AMS route's
/// converters choose their tracking form themselves; the XSPICE auto-bridge's
/// stock `adc_bridge`/`dac_bridge` are swapped for their tracking twins, so a
/// deck's explicit `adc_bridge` cards keep the stock model untouched.
pub(super) fn with_live_supply(
    bridge: &super::PlannedXspiceAutoBridge,
    supply: Option<usize>,
    code_model: std::sync::Arc<dyn crate::xspice::CodeModel>,
    mut connections: Vec<crate::xspice::PortConnection>,
) -> (
    std::sync::Arc<dyn crate::xspice::CodeModel>,
    Vec<crate::xspice::PortConnection>,
) {
    let Some(supply) = supply else {
        return (code_model, connections);
    };
    connections.push(crate::xspice::PortConnection::Analog(supply));
    if bridge.event_node.is_some() {
        return (code_model, connections);
    }
    let code_model: std::sync::Arc<dyn crate::xspice::CodeModel> = match bridge.kind {
        super::XspiceAutoBridgeKind::Adc => {
            std::sync::Arc::new(crate::xspice::models::TrackingAdcBridge)
        }
        super::XspiceAutoBridgeKind::Dac => {
            std::sync::Arc::new(crate::xspice::models::TrackingDacBridge)
        }
        _ => code_model,
    };
    (code_model, connections)
}

/// Where a planned converter's supply came from, as its insertion record
/// says it.
///
/// Rails that disagree are refused before any converter exists
/// ([`BoundarySupplies::report`]), so a record never carries them; were one
/// to, it would say the default it was planned with.
pub(super) fn supply_source(derivation: Option<&SupplyDerivation>) -> ConverterSource {
    match derivation {
        Some(SupplyDerivation::Declared { parameter }) => {
            ConverterSource::Parameter(parameter.clone())
        }
        Some(SupplyDerivation::Derived { source, level, .. }) => ConverterSource::Inferred {
            source: source.clone(),
            level: *level,
        },
        Some(SupplyDerivation::Device { device, level, .. }) => ConverterSource::DevicePower {
            device: device.clone(),
            level: *level,
        },
        Some(SupplyDerivation::Driven { part, high, .. }) => ConverterSource::DrivingPart {
            part: part.clone(),
            level: *high,
        },
        #[cfg(feature = "veriloga")]
        Some(SupplyDerivation::Attribute { attribute, .. }) => {
            ConverterSource::PortAttribute(attribute.clone())
        }
        Some(
            SupplyDerivation::Ambiguous { .. }
            | SupplyDerivation::DeviceRefused { .. }
            | SupplyDerivation::DriversDisagree { .. }
            | SupplyDerivation::Defaulted,
        )
        | None => ConverterSource::Default(DEFAULT_BOUNDARY_SUPPLY),
    }
}

/// Record that each boundary a template's card bridges converts against the
/// static level formatted into it, as the line `stated` says.
pub(super) fn report_template_static(
    records: &[ConverterInsertion],
    stated: crate::log_scope::LogLine,
) {
    for record in records {
        let ConverterSource::Template(key) = &record.rules else {
            continue;
        };
        let Some(supply) = &record.supply else {
            continue;
        };
        crate::notice::boundary_supply(
            &record.boundary,
            BoundarySupplyKind::TemplateStatic,
            supply.level,
            Some(key),
            stated,
        );
    }
}

/// Say that a boundary converts against a net its connect statement named.
#[cfg(feature = "veriloga")]
pub(super) fn report_declared_live(node_label: &str, net: &str) {
    log::info!(
        "supply for boundary net '{node_label}' is net '{net}', bound live (declared by its \
         connect statement)"
    );
}

/// Say which net an authored connect module's supply port is wired to, and
/// what bound it.
#[cfg(feature = "veriloga")]
pub(super) fn report_supply_port(
    node_label: &str,
    module: &str,
    binding: &super::connect_modules::supply_ports::SupplyPortBinding,
) {
    log::info!(
        "supply port '{}' of connect module '{module}' at boundary net '{node_label}' is net \
         '{}', bound live ({})",
        binding.port,
        binding.net,
        binding.source
    );
}

/// The PSpice U-devices whose digital pins touch each net, and the DPWR and
/// DGND nets they name, by upper-case net name.
fn device_power_by_net(elements: &[Element]) -> BTreeMap<String, Vec<DevicePowerPins>> {
    let mut by_net: BTreeMap<String, Vec<DevicePowerPins>> = BTreeMap::new();
    for element in elements {
        let ElementKind::Xspice {
            ports,
            pspice_u_timing: Some(timing),
            ..
        } = &element.kind
        else {
            continue;
        };
        let Some((dpwr, dgnd)) = &timing.power_pins else {
            continue;
        };
        let pins = DevicePowerPins {
            device: element.name.clone(),
            dpwr: dpwr.clone(),
            dgnd: dgnd.clone(),
        };
        for port in ports.iter().filter(|port| port.is_digital()) {
            for net in port.node_names() {
                by_net
                    .entry(net.to_ascii_uppercase())
                    .or_default()
                    .push(pins.clone());
            }
        }
    }
    by_net
}

/// What a refusal says of a U-device pin that kept its net's converter where
/// its supply needed one of its own. The interface generator gives one to
/// every input and output pin on a node it finds analog, so this is a node
/// the circuit made analog in a way the generator did not see.
const UNMOVED_PIN: &str = "a pin that kept the net's one converter: RSpice did not find what makes \
                           the net analog before it gave pins converters of their own";

pub(super) fn same_level(left: crate::Value, right: crate::Value) -> bool {
    (left - right).abs() <= SUPPLY_LEVEL_TOLERANCE * left.abs().max(right.abs()).max(1.0)
}
