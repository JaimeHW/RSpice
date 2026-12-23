//! What a run says about the converters on its mixed boundaries: an input the
//! solver cannot tell from a decision threshold, and an output that drives
//! the level for x.
//!
//! A message names a converter by what its author wrote: the discrete port
//! it serves ([`ConverterInsertion::served_port`]) where the build inserted
//! it, and its instance where the deck places it.

use super::CircuitData;
use super::converter_insertion::{ConverterInsertion, ConverterKind, si};
use crate::Value;
use crate::xspice::verilog::EventPort;
use crate::xspice::{DigitalState, PortConnection, PortDirection, UnknownOutput, XspiceInstance};
use rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection;
use rspice_veriloga::canonical_ir::ids::DigitalSignalId;
use std::collections::{HashMap, HashSet};

/// A converter as a message names it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConverterLabel {
    /// One the build inserted: what converts, the discrete port it serves,
    /// and the module a connect statement sets its values through.
    Inserted {
        module: String,
        port: String,
        statement: String,
    },
    /// One the deck or an auto-bridge template places, by its instance, and
    /// the HDL port on its digital side.
    Placed { name: String, port: Option<String> },
}

impl std::fmt::Display for ConverterLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inserted { module, port, .. } => {
                write!(f, "the {module} converter at port {port}")
            }
            Self::Placed {
                name,
                port: Some(port),
            } => write!(f, "converter {name} on port {port}"),
            Self::Placed { name, port: None } => write!(f, "converter {name}"),
        }
    }
}

impl ConverterLabel {
    /// How the author gives the converter other values of `parameters`.
    fn setting(&self, what: &str, parameters: &[&str]) -> String {
        match self {
            Self::Inserted { statement, .. } => {
                let values = parameters
                    .iter()
                    .map(|name| format!(".{name}(<volts>)"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("set {what} in a connect rule with `connect {statement} #({values});`")
            }
            Self::Placed { .. } => format!("set {what} on its .model line"),
        }
    }
}

/// A converter input found at a decision boundary of a held equilibrium.
///
/// The held discrete state is frozen for every analysis that linearizes
/// around it, so a decision that a perturbation the size of the solver's own
/// error could have flipped is worth naming: the small-signal answer is the
/// answer for *this* decision, and the other one was equally consistent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThresholdFinding {
    /// The converter whose decision is in question.
    pub(crate) converter: ConverterLabel,
    /// The analog net its input senses, or the two a differential input
    /// senses, joined by a comma.
    pub(crate) net: String,
    pub(crate) kind: ThresholdFindingKind,
    /// The input the converter decided on.
    pub(crate) voltage: Value,
}

/// Which boundary a [`ThresholdFinding`] sits on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ThresholdFindingKind {
    /// Within Newton's own tolerance of a switching threshold, and what the
    /// converter published there.
    OnThreshold {
        threshold: Value,
        read: Option<DigitalState>,
    },
    /// Inside an unknown or hysteresis band with no earlier decision, so the
    /// converter published X.
    UndefinedBand { low: Value, high: Value },
    /// The supply within Newton's own tolerance of the least one the
    /// converter works from.
    OnMinimumSupply { minimum: Value },
}

impl ThresholdFinding {
    /// What makes two findings of one run the same one, whatever the level.
    pub(crate) fn cause(&self) -> String {
        let boundary = match self.kind {
            ThresholdFindingKind::OnThreshold { .. } => "threshold",
            ThresholdFindingKind::UndefinedBand { .. } => "band",
            ThresholdFindingKind::OnMinimumSupply { .. } => "supply",
        };
        format!("{boundary} of {} from {}", self.converter, self.net)
    }
}

impl std::fmt::Display for ThresholdFinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let volts = |value| si(value, "V");
        let converter = &self.converter;
        let thresholds = || converter.setting("other thresholds", &["vtlo", "vthi"]);
        match self.net.split_once(',') {
            Some((positive, negative)) => {
                write!(f, "the voltage from {positive} to {negative} is ")?
            }
            None => write!(f, "net {} is at ", self.net)?,
        }
        write!(f, "{}", volts(self.voltage))?;
        match self.kind {
            ThresholdFindingKind::OnThreshold { threshold, read } => {
                let (read, other) = match read {
                    Some(DigitalState::Zero) => ("0", "the opposite"),
                    Some(DigitalState::One) => ("1", "the opposite"),
                    Some(_) | None => ("x", "another"),
                };
                write!(
                    f,
                    ", too close to the {} threshold of {converter} for the solver to tell them \
                     apart. The run read it as {read}; {other} reading is just as consistent and \
                     can give a different result. Move the net away from the threshold, or {}.",
                    volts(threshold),
                    thresholds(),
                )
            }
            ThresholdFindingKind::UndefinedBand { low, high } => write!(
                f,
                ", between the {} and {} thresholds of {converter}, and nothing before this \
                 point decided its value, so the run read it as x. Drive the net below {} or \
                 above {}, or {}.",
                volts(low),
                volts(high),
                volts(low),
                volts(high),
                thresholds(),
            ),
            ThresholdFindingKind::OnMinimumSupply { minimum } => write!(
                f,
                ", too close to the {} minimum supply of {converter} for the solver to tell them \
                 apart. The run took the converter as {}; the opposite is just as consistent and \
                 can give a different result. Move the supply away from that level, or {}.",
                volts(minimum),
                if self.voltage < minimum {
                    "unpowered"
                } else {
                    "powered"
                },
                converter.setting("another minimum", &["vsupmin"]),
            ),
        }
    }
}

impl CircuitData {
    /// How a message names the converter `instance`, whose digital side is
    /// the event node `digital`.
    pub(crate) fn converter_label_of(
        &self,
        instance: &str,
        digital: Option<usize>,
    ) -> ConverterLabel {
        match self.converter_record(instance) {
            Some(record) if record.kind != ConverterKind::Template => ConverterLabel::Inserted {
                module: record.module.clone(),
                port: record.served_port().to_owned(),
                statement: statement_module(record),
            },
            _ => ConverterLabel::Placed {
                name: instance.to_owned(),
                port: digital.and_then(|node| self.mixed_host_port_on(node)),
            },
        }
    }
}

/// A net a converter drives at its level for x.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UnknownDrive {
    /// The analog net.
    pub(crate) net: String,
    /// The level the converter drives it to (V).
    pub(crate) level: Value,
    pub(crate) driver: UnknownDriver,
    /// Whether the digital side has been x since time zero.
    pub(crate) from_start: bool,
}

/// What puts the x on a converter's digital side.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum UnknownDriver {
    /// An HDL port, `xdut.q[3]`.
    Port {
        name: String,
        /// Whether some statement of the design can give it a value.
        assigned: bool,
        /// Whether it is a variable, which an `initial` block can set.
        variable: bool,
    },
    /// A placed code model, by its instance.
    CodeModel(String),
    /// Nothing drives this event net.
    Undriven(String),
}

/// The run an [`UnknownDrive`] is reported for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum UnknownSpan<'a> {
    /// One bias, by what the message calls it: `Operating point`.
    Bias(&'a str),
    /// A DC sweep of this many points, and at how many of them each net was
    /// driven at the level for x, in the order of the drives.
    Sweep { total: usize, points: &'a [usize] },
    /// A transient, whose drives never left x.
    Transient,
}

impl UnknownDrive {
    /// What makes two of one run's findings the same one, whatever the level.
    pub(crate) fn cause(&self) -> String {
        format!("{} drives {} as x", self.driver.name(), self.net)
    }

    /// Whether both are one driver's x on one net.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.net == other.net && self.driver == other.driver
    }
}

/// The one message a run says about the nets its converters drive at the
/// level for x, or `None` when there is none.
pub(crate) fn unknown_drive_text(drives: &[UnknownDrive], span: UnknownSpan<'_>) -> Option<String> {
    const SHOWN: usize = 8;
    let first = drives.first()?;
    let one = drives.len() == 1;
    let transient = span == UnknownSpan::Transient;
    let is = if transient { "was" } else { "is" };
    let every_point = matches!(span, UnknownSpan::Sweep { total, points }
        if points.iter().all(|&at| at == total));
    let mut nets = drives
        .iter()
        .enumerate()
        .take(SHOWN)
        .map(|(index, drive)| {
            let points = match span {
                UnknownSpan::Sweep { total, points } if !every_point => {
                    format!(" at {} of {total} points", points[index])
                }
                _ => String::new(),
            };
            format!(
                "{} {} {is} driven at {}{points} because {}",
                if index == 0 { "Net" } else { "net" },
                drive.net,
                si(drive.level, "V"),
                drive.driver.why(transient)
            )
        })
        .collect::<Vec<_>>();
    if drives.len() > SHOWN {
        nets.push(format!("and {} more", drives.len() - SHOWN));
    }
    let start = match span {
        UnknownSpan::Bias(label) => label.to_owned(),
        UnknownSpan::Sweep { .. } => "DC sweep".to_owned(),
        UnknownSpan::Transient => "Transient analysis".to_owned(),
    };
    let subject = if one {
        "1 digital output".to_owned()
    } else {
        format!("{} digital outputs", drives.len())
    };
    let state = match (span, one) {
        (UnknownSpan::Transient, true) => {
            "was x for the whole run, so its converter drove its level for x and never a logic 0 \
             or 1"
        }
        (UnknownSpan::Transient, false) => {
            "were x for the whole run, so their converters drove their level for x and never a \
             logic 0 or 1"
        }
        (UnknownSpan::Sweep { .. }, true) if every_point => {
            "is x at every point, so its converter drives its level for x instead of a logic 0 or \
             1"
        }
        (UnknownSpan::Sweep { .. }, false) if every_point => {
            "are x at every point, so their converters drive their level for x instead of a logic \
             0 or 1"
        }
        (_, true) => "is x, so its converter drives its level for x instead of a logic 0 or 1",
        (_, false) => {
            "are x, so their converters drive their level for x instead of a logic 0 or 1"
        }
    };
    Some(format!(
        "{start}: {subject} {state}. {}. If this is not intended, {}.",
        nets.join("; "),
        drives
            .iter()
            .find_map(|drive| drive.driver.remedy(one))
            .unwrap_or_else(|| first.driver.check())
    ))
}

impl UnknownDriver {
    fn name(&self) -> &str {
        match self {
            Self::Port { name, .. } | Self::CodeModel(name) | Self::Undriven(name) => name,
        }
    }

    /// Why the value is x, after `because`.
    fn why(&self, transient: bool) -> String {
        match (self, transient) {
            (
                Self::Port {
                    name,
                    assigned: false,
                    ..
                },
                _,
            ) => {
                format!("no statement assigns port {name}")
            }
            (Self::Port { name, .. }, false) => format!("port {name} has no 0 or 1 yet"),
            (Self::Port { name, .. }, true) => format!("port {name} never got a 0 or 1"),
            (Self::CodeModel(name), false) => format!("{name} outputs x"),
            (Self::CodeModel(name), true) => format!("{name} never output a 0 or 1"),
            (Self::Undriven(net), _) => format!("nothing drives net {net}"),
        }
    }

    /// How to give the port a value, where a statement can.
    fn remedy(&self, one: bool) -> Option<String> {
        let Self::Port {
            name,
            assigned,
            variable,
        } = self
        else {
            return None;
        };
        let local = name
            .rsplit_once('.')
            .map_or(name.as_str(), |(_, port)| port);
        let local = local.split_once('[').map_or(local, |(bus, _)| bus);
        let statement = match (*variable, *assigned) {
            (true, _) => format!("initial {local} = 0;"),
            (false, false) => format!("assign {local} = 0;"),
            (false, true) => return None,
        };
        Some(format!(
            "give {} a value, for example with `{statement}`",
            if one { "the port" } else { "each port" }
        ))
    }

    /// Where to look when no single statement is known to be missing.
    fn check(&self) -> String {
        match self {
            Self::Port { name, .. } => format!("check what the module assigns to port {name}"),
            Self::CodeModel(name) => format!("check the inputs and the initial state of {name}"),
            Self::Undriven(net) => format!("connect a digital output to net {net}"),
        }
    }
}

/// One converter output that drives its level for x, before anything is said
/// about it: cheap enough to collect at every point of a sweep.
pub(crate) struct UnknownSite {
    converter: usize,
    pub(crate) output: UnknownOutput,
}

impl CircuitData {
    /// The converter outputs that drive their level for x at the present
    /// state. A released output is `z`, not x, and is not listed.
    pub(crate) fn unknown_sites(&self) -> Vec<UnknownSite> {
        self.xspice_instances
            .iter()
            .enumerate()
            .flat_map(|(converter, instance)| {
                instance
                    .unknown_outputs()
                    .into_iter()
                    .map(move |output| UnknownSite { converter, output })
            })
            .collect()
    }

    /// The converter and element of `site`, which name it in every circuit
    /// the points of one sweep build.
    pub(crate) fn unknown_site_key(&self, site: &UnknownSite) -> (String, usize) {
        let name = &self.xspice_instances[site.converter].name;
        (name.clone(), site.output.element)
    }

    /// The net and the driver behind each of `sites`, or `None` for an output
    /// that drives no net.
    pub(crate) fn unknown_drives(&self, sites: &[UnknownSite]) -> Vec<Option<UnknownDrive>> {
        if sites.is_empty() {
            return Vec::new();
        }
        let mut drivers = EventDrivers::of(self);
        sites
            .iter()
            .map(|site| {
                let instance = &self.xspice_instances[site.converter];
                let (node, _) = instance.output_element_nodes(site.output.element)?;
                Some(UnknownDrive {
                    net: self.node_name_by_id(node).unwrap_or("0").to_owned(),
                    level: site.output.level,
                    driver: drivers.behind(instance, site.output.element)?,
                    from_start: site.output.from_start,
                })
            })
            .collect()
    }
}

/// What can drive each event net: the HDL ports and the code models on it.
struct EventDrivers<'a> {
    circuit: &'a CircuitData,
    /// Each driven event node's HDL port, by the host's place in the circuit.
    ports: HashMap<usize, (usize, &'a EventPort)>,
    /// The code models that drive each event node, in instance order.
    models: HashMap<usize, Vec<&'a str>>,
    /// The signals each host's module gives a value, once one is asked for.
    assigned: HashMap<usize, HashSet<DigitalSignalId>>,
}

impl<'a> EventDrivers<'a> {
    fn of(circuit: &'a CircuitData) -> Self {
        let mut ports = HashMap::new();
        for (index, host) in circuit.mixed_signal_hosts.iter().enumerate() {
            for (port, _) in host.direct_event_ports() {
                if port.direction != DigitalLinkDirection::Input {
                    ports.entry(port.node).or_insert((index, port));
                }
            }
        }
        let mut models: HashMap<usize, Vec<&str>> = HashMap::new();
        for instance in &circuit.xspice_instances {
            for (index, port) in instance.ports().iter().enumerate() {
                if port.direction == PortDirection::In {
                    continue;
                }
                for node in instance
                    .connection_at(index)
                    .into_iter()
                    .flat_map(PortConnection::event_nodes)
                {
                    models.entry(node).or_default().push(&instance.name);
                }
            }
        }
        Self {
            circuit,
            ports,
            models,
            assigned: HashMap::new(),
        }
    }

    /// What drives the digital side of `converter`'s output `element`.
    fn behind(&mut self, converter: &XspiceInstance, element: usize) -> Option<UnknownDriver> {
        let nodes = converter
            .ports()
            .iter()
            .enumerate()
            .filter(|(_, port)| port.direction != PortDirection::Out)
            .filter_map(|(index, _)| converter.connection_at(index))
            .map(|connection| connection.event_nodes().collect::<Vec<_>>())
            .find(|nodes| !nodes.is_empty())?;
        let node = nodes.get(element).or(nodes.first()).copied()?;
        if let Some(&(index, port)) = self.ports.get(&node) {
            let host = &self.circuit.mixed_signal_hosts[index];
            let assigned = self
                .assigned
                .entry(index)
                .or_insert_with(|| host.assigned_signals());
            return Some(UnknownDriver::Port {
                name: format!("{}.{}", host.instance_name(), host.event_port_label(port)),
                assigned: assigned.contains(&port.signal),
                variable: host.is_variable(port.signal),
            });
        }
        // A converter with one element per driver of its net lists them in
        // instance order.
        let drivers = self.models.get(&node).into_iter().flatten();
        let mut drivers = drivers.filter(|name| **name != converter.name);
        let first = drivers.next();
        let name = match element.checked_sub(1) {
            Some(rest) => drivers.nth(rest).or(first),
            None => first,
        };
        Some(match name {
            Some(name) => {
                UnknownDriver::CodeModel(self.circuit.converter_names().device(name).to_owned())
            }
            None => UnknownDriver::Undriven(
                self.circuit.node_name_by_id(node).unwrap_or("0").to_owned(),
            ),
        })
    }
}

/// The connect module whose statement sets the values `record` converts
/// with. No statement chose one of ngspice's own bridges; the built-in
/// converter for the same boundary takes its place under a rule.
fn statement_module(record: &ConverterInsertion) -> String {
    match record.kind {
        ConverterKind::AdcBridge => "a2d".to_owned(),
        ConverterKind::DacBridge => "d2a".to_owned(),
        ConverterKind::BidiBridge => "bidir".to_owned(),
        _ => record.module.clone(),
    }
}
