//! What each `$simprobe` of a Verilog-A module reads, looked up while the
//! circuit is built (Verilog-AMS LRM 2.4 section 9.16).
//!
//! A call names an instance and one of its quantities. The instance is looked
//! for beside the module that makes the call, as the standard says, then
//! inside that module, then from the top of the deck. The quantity is anything
//! `@instance[quantity]` reads: a variable, a port current or a branch current
//! of a Verilog-A instance, the current `i` or the power `p` of a device with
//! two terminals, and what a device's operating-point report and its instance
//! parameters give.
//!
//! All of it is settled before anything is solved. A name that is not there
//! gives the call's default, or, when it has none, an error that says what was
//! looked for. A variable of a module whose text the call uses can name
//! several; each is looked up, and a call that picks one that is not there
//! fails when it does.

use super::lead_current_meters::{LeadMeter, unused_name};
use super::veriloga_terminal_meters::{InstancePorts, ProbedQuantity, probed_quantity};
use super::*;
use crate::circuit::{Simprobe, SimprobeCaller, SimprobeSource, Simprobes, VerilogAVariableReads};
use crate::netlist::{Element, canonical_symbol};
use rspice_veriloga::canonical_ir::PlacedVariables;
use rspice_veriloga_runtime::AnalogSystemFunction;

/// A Verilog-A instance whose module calls `$simprobe`.
pub(super) struct Caller {
    /// Flattened name.
    pub(super) instance: String,
    /// The module as this instance compiles it.
    pub(super) model: std::sync::Arc<rspice_veriloga::CompiledModel>,
}

/// Whether an instance of `entry` may call `$simprobe`: one of its
/// parameters can choose the part of the module that does.
pub(super) fn may_call(entry: &veriloga_cache::CachedVerilogAModel) -> bool {
    let name = AnalogSystemFunction::Simprobe.name();
    calls(&entry.model)
        || entry.canonical_ir.as_deref().is_some_and(|artifact| {
            artifact
                .parameter_source
                .as_deref()
                .or_else(|| artifact.connections.source())
                .is_some_and(|source| source.contains(name))
        })
}

pub(super) fn calls(model: &rspice_veriloga::CompiledModel) -> bool {
    model
        .analog_system_calls
        .iter()
        .any(|call| call.site.function == AnalogSystemFunction::Simprobe)
}

/// What a name found, before the circuit is built.
enum Target {
    Variable {
        read: usize,
        variable: usize,
    },
    Terminal {
        instance: String,
        port: String,
    },
    Branch {
        unknown: String,
    },
    Current {
        device: String,
    },
    Power {
        device: String,
        nodes: [String; 2],
    },
    /// A quantity only the built device can say it has. `lead` says whether
    /// its current and power could be asked for.
    Device {
        device: String,
        quantity: String,
        lead: bool,
    },
}

struct PlannedProbe {
    /// The caller's flattened name, and the probe's number in it.
    caller: String,
    number: usize,
    /// The place of the call in its module, and whether it gives a default.
    site: usize,
    has_default: bool,
    /// The call and the instance it asks for, as a message names them.
    call: String,
    instance: String,
    /// What was found, or why nothing was.
    target: Result<Target, String>,
}

#[derive(Default)]
pub(super) struct Planned {
    probes: Vec<PlannedProbe>,
    reads: Vec<VerilogAVariableReads>,
    /// The place of each instance among `reads`.
    read_places: HashMap<String, usize>,
    /// Port currents of Verilog-A instances to meter: the instance and the
    /// port's name or label.
    pub(super) terminals: Vec<(String, String)>,
    /// The meters put in series with devices for their current.
    pub(super) meters: Vec<LeadMeter>,
    /// The resistors to build with a current of their own, by upper-case
    /// name.
    pub(super) resistors: HashSet<String>,
}

impl Planned {
    /// The place of `variable` of `instance` among the reads.
    fn read(&mut self, instance: &str, variable: &str) -> Target {
        let read = match self.read_places.get(instance) {
            Some(&read) => read,
            None => {
                self.reads.push(VerilogAVariableReads {
                    instance: instance.to_owned(),
                    variables: Vec::new(),
                    branches: Vec::new(),
                    aliases: Vec::new(),
                    values: Vec::new(),
                    places: None,
                });
                let read = self.reads.len() - 1;
                self.read_places.insert(instance.to_owned(), read);
                read
            }
        };
        let variables = &mut self.reads[read].variables;
        let variable = variables
            .iter()
            .position(|known| known == variable)
            .unwrap_or_else(|| {
                variables.push(variable.to_owned());
                variables.len() - 1
            });
        Target::Variable { read, variable }
    }
}

/// How the current into the first terminal of a device with two is read.
enum Lead {
    /// The device solves its own current.
    Solved,
    /// A resistor that solves its own current when asked to.
    Resistor,
    /// A meter in series with the terminal.
    Metered,
}

fn lead(kind: &ElementKind) -> Option<Lead> {
    match kind {
        ElementKind::VoltageSource(_)
        | ElementKind::VoltageSourceDeferred(_)
        | ElementKind::RfPortDeferred { .. }
        | ElementKind::Vcvs { .. }
        | ElementKind::Ccvs { .. }
        | ElementKind::BehavioralVoltage { .. }
        | ElementKind::Inductor { .. } => Some(Lead::Solved),
        // One whose value follows a voltage, or whose model may heat it, has
        // no such form.
        ElementKind::Resistor {
            value,
            value_expr,
            model: None,
            ..
        } if value.is_finite()
            && !value_expr
                .as_deref()
                .is_some_and(expression_references_circuit_state) =>
        {
            Some(Lead::Resistor)
        }
        ElementKind::Resistor { .. }
        | ElementKind::Capacitor { .. }
        | ElementKind::JilesAthertonInductor { .. }
        | ElementKind::CurrentSource(_)
        | ElementKind::CurrentSourceDeferred(_)
        | ElementKind::Diode { .. }
        | ElementKind::XyceMemristor { .. }
        | ElementKind::Vccs { .. }
        | ElementKind::Cccs { .. }
        | ElementKind::BehavioralCurrent { .. }
        | ElementKind::ElectronicLoad { .. }
        | ElementKind::VSwitch { .. }
        | ElementKind::ISwitch { .. }
        | ElementKind::GenericSwitch { .. } => Some(Lead::Metered),
        _ => None,
    }
}

/// `a`, `a or b`, `a, b or c`.
fn either(names: &[String]) -> String {
    match names {
        [rest @ .., last] if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// Where a name was found among the elements.
enum Found {
    Element(usize),
    /// A module placed inside the Verilog-A instance at the first index, by
    /// its path below it.
    Placed(usize, String),
}

/// Look up what every `$simprobe` of `callers` asks for, and put a meter in
/// series with each device whose current one reads.
///
/// `ports_of` gives what a Verilog-A instance offers, `placed_of` the
/// variables of the modules placed inside one.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan(
    callers: &[Caller],
    elements: &mut Vec<Element>,
    lead_meters: &[LeadMeter],
    known_device_names: &mut terminal_probes::KnownDeviceNames,
    max_elements: usize,
    ports_of: &dyn Fn(&Element) -> Option<InstancePorts>,
    placed_of: &mut dyn FnMut(&Element) -> Result<Option<PlacedVariables>, SimulationError>,
    abort: &dyn AbortSignal,
) -> Result<Planned, SimulationError> {
    let mut planned = Planned::default();
    let places: HashMap<String, usize> = elements
        .iter()
        .enumerate()
        .map(|(index, element)| (canonical_symbol(&element.name), index))
        .collect();
    let mut placed: HashMap<usize, Option<PlacedVariables>> = HashMap::new();
    let mut meters = None;
    for caller in callers {
        let mut number = 0;
        for (site, call) in caller.model.analog_system_calls.iter().enumerate() {
            let site_call = &call.site;
            for probe in &site_call.probes {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let scope = format!("{}{}", caller.instance, site_call.instance);
                let target = match find(
                    &scope,
                    &probe.instance,
                    elements,
                    &places,
                    &mut placed,
                    placed_of,
                )? {
                    None => Err(not_found(&scope, &probe.instance, &places)),
                    Some(Found::Placed(index, path)) => {
                        let instance = elements[index].name.clone();
                        placed_variable(&placed[&index], &path, &probe.quantity)
                            .map(|variable| planned.read(&instance, &variable))
                            .map_err(|has| {
                                format!(
                                    "'{instance}{path}' is a module inside '{instance}' and has \
                                     no variable '{}'. {has}",
                                    probe.quantity
                                )
                            })
                    }
                    Some(Found::Element(index)) => match ports_of(&elements[index]) {
                        Some(ports) => {
                            let element = &elements[index];
                            let instance = element.name.clone();
                            probed_quantity(element, &ports, &probe.quantity).map(|found| {
                                match found {
                                    ProbedQuantity::Variable(name) => {
                                        planned.read(&instance, &name)
                                    }
                                    ProbedQuantity::Reported(quantity) => Target::Device {
                                        device: instance,
                                        quantity,
                                        lead: false,
                                    },
                                    ProbedQuantity::Branch(name) => Target::Branch {
                                        unknown: format!("{instance}:{name}"),
                                    },
                                    ProbedQuantity::Terminal { port, asked } => {
                                        planned.terminals.push((instance.clone(), asked));
                                        Target::Terminal { instance, port }
                                    }
                                }
                            })
                        }
                        None => {
                            let meters =
                                meters.get_or_insert_with(|| Meters::new(elements, lead_meters));
                            Ok(device_target(
                                index,
                                &probe.quantity,
                                elements,
                                meters,
                                known_device_names,
                            ))
                        }
                    },
                };
                planned.probes.push(PlannedProbe {
                    caller: caller.instance.clone(),
                    number,
                    site,
                    has_default: !site_call.targets.is_empty(),
                    call: format!(
                        "{}(\"{}\", \"{}\")",
                        site_call.label(),
                        probe.instance,
                        probe.quantity
                    ),
                    instance: probe.instance.clone(),
                    target,
                });
                number += 1;
            }
        }
    }
    if let Some(meters) = meters {
        ResourceLimitError::ensure(
            ResourceKind::FlattenedElements,
            elements.len().saturating_add(meters.elements.len()),
            max_elements,
        )?;
        elements.extend(meters.elements);
        planned.meters = meters.meters;
        planned.resistors = meters.resistors;
    }
    Ok(planned)
}

/// The meters a run of [`plan`] puts in series with devices.
struct Meters {
    pins: terminal_probes::PassivePins,
    nodes: HashSet<String>,
    /// The deck's node at the first terminal of each metered device, by the
    /// device's name.
    outside: HashMap<String, String>,
    elements: Vec<Element>,
    meters: Vec<LeadMeter>,
    resistors: HashSet<String>,
}

impl Meters {
    /// `lead_meters` are those the deck's own readings put there.
    fn new(elements: &[Element], lead_meters: &[LeadMeter]) -> Self {
        Self {
            pins: terminal_probes::PassivePins::new(elements),
            nodes: elements
                .iter()
                .flat_map(|element| element.nodes.iter())
                .map(|node| node.to_ascii_uppercase())
                .collect(),
            outside: lead_meters
                .iter()
                .map(|meter| (meter.device.clone(), meter.external.clone()))
                .collect(),
            elements: Vec::new(),
            meters: Vec::new(),
            resistors: HashSet::new(),
        }
    }
}

/// The instance `written` names for a call made in the module `scope`.
fn find(
    scope: &str,
    written: &str,
    elements: &[Element],
    places: &HashMap<String, usize>,
    placed: &mut HashMap<usize, Option<PlacedVariables>>,
    placed_of: &mut dyn FnMut(&Element) -> Result<Option<PlacedVariables>, SimulationError>,
) -> Result<Option<Found>, SimulationError> {
    for candidate in candidates(scope, written) {
        let key = canonical_symbol(&candidate);
        if let Some(&index) = places.get(&key) {
            return Ok(Some(Found::Element(index)));
        }
        // A module inside a Verilog-A instance is no element of its own.
        for (at, _) in key.rmatch_indices('.') {
            let Some(&index) = places.get(&key[..at]) else {
                continue;
            };
            if let std::collections::hash_map::Entry::Vacant(entry) = placed.entry(index) {
                entry.insert(placed_of(&elements[index])?);
            }
            let path = placed[&index].as_ref().and_then(|modules| {
                modules
                    .keys()
                    .find(|path| path.as_str() == &candidate[at..])
                    .or_else(|| {
                        modules
                            .keys()
                            .find(|path| path.eq_ignore_ascii_case(&key[at..]))
                    })
            });
            if let Some(path) = path {
                return Ok(Some(Found::Placed(index, path.to_string())));
            }
        }
    }
    Ok(None)
}

/// The full names `written` can stand for, in the order they are tried.
fn candidates(scope: &str, written: &str) -> Vec<String> {
    let written = written.trim();
    if let Some(prefix) = written.get(..6)
        && prefix.eq_ignore_ascii_case("$root.")
    {
        return vec![written[6..].to_owned()];
    }
    let mut names = Vec::new();
    if let Some(parent) = scope.rfind(['.', ':']) {
        names.push(format!("{}.{written}", &scope[..parent]));
    } else {
        names.push(written.to_owned());
    }
    names.push(format!("{scope}.{written}"));
    if !names.iter().any(|name| name == written) {
        names.push(written.to_owned());
    }
    names
}

fn not_found(scope: &str, written: &str, places: &HashMap<String, usize>) -> String {
    let near = candidates(scope, written).iter().find_map(|candidate| {
        rspice_veriloga::preprocessor::closest_name(
            &canonical_symbol(candidate),
            places.keys().map(String::as_str),
        )
    });
    let near = near.map_or_else(String::new, |near| {
        format!(" (did you mean '{}'?)", near.to_ascii_lowercase())
    });
    format!(
        "there is no instance '{written}' beside '{scope}', which makes the call, inside it or at \
         the top of the deck{near}"
    )
}

/// The variable of the module at `path` that `quantity` names, by the name
/// its outer module has for it, or a sentence that lists what there is.
fn placed_variable(
    modules: &Option<PlacedVariables>,
    path: &str,
    quantity: &str,
) -> Result<String, String> {
    let variables = modules.as_ref().and_then(|modules| modules.get(path));
    let names = || variables.into_iter().flatten();
    let exact = names().find(|(name, _)| *name == quantity);
    let mut folded = names().filter(|(name, _)| name.eq_ignore_ascii_case(quantity));
    let found = exact.or_else(|| folded.next().filter(|_| folded.next().is_none()));
    found
        .map(|(_, flattened)| flattened.to_string())
        .ok_or_else(|| {
            let names: Vec<String> = names().map(|(name, _)| name.to_string()).collect();
            if names.is_empty() {
                "It has no variables".to_owned()
            } else {
                format!("Only its variables can be read: {}", either(&names))
            }
        })
}

/// What `quantity` of the device at `index` reads, with a meter in series
/// where its current needs one.
fn device_target(
    index: usize,
    quantity: &str,
    elements: &mut [Element],
    meters: &mut Meters,
    known_device_names: &mut terminal_probes::KnownDeviceNames,
) -> Target {
    let device = elements[index].name.clone();
    let quantity = quantity.trim();
    let power = quantity.eq_ignore_ascii_case("p");
    let lead = lead(&elements[index].kind).filter(|_| elements[index].nodes.len() >= 2);
    let Some(lead) = lead
        .as_ref()
        .filter(|_| power || quantity.eq_ignore_ascii_case("i"))
    else {
        return Target::Device {
            device,
            quantity: quantity.to_owned(),
            lead: lead.is_some(),
        };
    };
    let outside = if let Some(outside) = meters.outside.get(&device) {
        outside.clone()
    } else if !matches!(lead, Lead::Metered) && !meters.pins.needs_meter(&elements[index]) {
        if matches!(lead, Lead::Resistor) {
            meters.resistors.insert(device.to_ascii_uppercase());
        }
        elements[index].nodes[0].clone()
    } else {
        let base = format!("{device}.__LEAD");
        let private = unused_name(&base, &mut meters.nodes);
        let meter = unused_name(&base, known_device_names.of(elements));
        let external = meters.pins.split(elements, index, 0, &private);
        meters.elements.push(Element {
            name: meter.clone(),
            kind: ElementKind::VoltageSource(SourceSpec::Dc(0.0)),
            nodes: vec![external.clone(), private.clone()],
            provenance: Default::default(),
        });
        meters.meters.push(LeadMeter {
            device: device.clone(),
            meter,
            shunted_resistor: false,
            private,
            external: external.clone(),
        });
        meters.outside.insert(device.clone(), external.clone());
        external
    };
    if power {
        let nodes = [outside, elements[index].nodes[1].clone()];
        Target::Power { device, nodes }
    } else {
        Target::Current { device }
    }
}

/// Find in the built circuit what every probe reads, and refuse a call that
/// can read nothing and gives no default.
pub(super) fn resolve(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    planned: Planned,
) -> Result<(), SimulationError> {
    let Planned {
        probes, mut reads, ..
    } = planned;
    if probes.is_empty() {
        return Ok(());
    }
    circuit.find_veriloga_variables(&mut reads);
    let mut all = Simprobes::default();
    let index = Index::of(circuit, &probes);
    // The calls that can read something, and the first reason of each that
    // cannot.
    let mut answered = HashSet::new();
    let mut unanswered: Vec<((String, usize), String)> = Vec::new();
    for probe in probes {
        let call = (probe.caller.clone(), probe.site);
        let source = match probe.target {
            Ok(target) => source(circuit, netlist, (target, &probe.instance), &reads, &index)
                .map_err(|error| error.for_call(&probe.call))?,
            Err(reason) => Err(reason),
        };
        match source {
            Ok(source) => {
                answered.insert(call);
                if let SimprobeSource::Reported { device, .. } = &source {
                    all.reported.insert(device.clone());
                }
                all.probes.push(Simprobe {
                    caller: index.caller(&probe.caller)?,
                    number: probe.number,
                    call: probe.call,
                    source,
                });
            }
            Err(reason) if !probe.has_default => {
                unanswered.push((call, format!("{}: {reason}", probe.call)));
            }
            Err(_) => {}
        }
    }
    if let Some((_, reason)) = unanswered
        .into_iter()
        .find(|(call, _)| !answered.contains(call))
    {
        return Err(SimulationError::Netlist(reason));
    }
    if all.probes.is_empty() {
        return Ok(());
    }
    all.reads = reads;
    let unsolved = vec![0.0; all.probes.len()];
    circuit.simprobes = Some(Box::new(all));
    circuit.set_simprobes(&unsolved);
    Ok(())
}

/// What the probes look for in the built circuit, by upper-case name.
struct Index {
    callers: HashMap<String, SimprobeCaller>,
    /// The meters of Verilog-A terminals, by the name of the current.
    terminals: HashMap<String, usize>,
    /// What each probed device reports, with its name as the circuit has it.
    reported: HashMap<String, (String, Vec<String>)>,
}

impl Index {
    fn of(circuit: &CircuitData, probes: &[PlannedProbe]) -> Self {
        let devices = circuit.veriloga_devices.iter().enumerate();
        let hosts = circuit.mixed_signal_hosts.iter().enumerate();
        let targets = || probes.iter().filter_map(|probe| probe.target.as_ref().ok());
        let wanted: HashSet<String> = targets()
            .filter_map(|target| match target {
                Target::Device { device, .. } => Some(device.to_ascii_uppercase()),
                _ => None,
            })
            .collect();
        let mut terminals = HashMap::new();
        if targets().any(|target| matches!(target, Target::Terminal { .. })) {
            for (index, meter) in circuit.veriloga_terminal_meters().iter().enumerate() {
                terminals.entry(meter.source.clone()).or_insert(index);
            }
        }
        Self {
            callers: hosts
                .map(|(index, host)| {
                    let name = host.instance_name().to_ascii_uppercase();
                    (name, SimprobeCaller::MixedHost(index))
                })
                .chain(devices.map(|(index, device)| {
                    let name = device.name.to_ascii_uppercase();
                    (name, SimprobeCaller::Device(index))
                }))
                .collect(),
            terminals,
            reported: if wanted.is_empty() {
                HashMap::new()
            } else {
                circuit.reported_quantities(&wanted)
            },
        }
    }

    fn caller(&self, instance: &str) -> Result<SimprobeCaller, SimulationError> {
        self.callers
            .get(&instance.to_ascii_uppercase())
            .copied()
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "the Verilog-A instance '{instance}', which calls $simprobe, was not built"
                ))
            })
    }
}

/// A quantity that is there and that this build cannot read, default or not.
struct Unreadable(String);

impl Unreadable {
    fn for_call(self, call: &str) -> SimulationError {
        SimulationError::Circuit(format!("{call}: {}", self.0))
    }
}

fn source(
    circuit: &CircuitData,
    netlist: &Netlist,
    (target, written): (Target, &str),
    reads: &[VerilogAVariableReads],
    index: &Index,
) -> Result<Result<SimprobeSource, String>, Unreadable> {
    let current = |device: &str| {
        circuit
            .get_branch_by_name(device)
            .map(|_| device.to_owned())
            .ok_or_else(|| Unreadable(format!("the current of '{device}' was not built")))
    };
    let node = |name: &str| circuit.get_node_by_name(name).unwrap_or(0);
    Ok(Ok(match target {
        Target::Variable { read, variable } => {
            if reads[read].places.is_none() {
                return Err(Unreadable(format!(
                    "'{}' has digital parts, and RSpice cannot read a variable of such an \
                     instance; bring the value out through a port instead",
                    reads[read].instance
                )));
            }
            SimprobeSource::Variable { read, variable }
        }
        Target::Terminal { instance, port } => {
            let source = format!("{instance}:{port}");
            let meter =
                index.terminals.get(&source).copied().ok_or_else(|| {
                    Unreadable(format!("the current of '{source}' was not built"))
                })?;
            SimprobeSource::Terminal(meter)
        }
        Target::Branch { unknown } => SimprobeSource::Branch(
            circuit
                .get_node_by_name(&unknown)
                .ok_or_else(|| Unreadable(format!("the current of '{unknown}' was not built")))?,
        ),
        Target::Current { device } => SimprobeSource::Current {
            device: current(&device)?,
        },
        Target::Power {
            device,
            nodes: [positive, negative],
        } => SimprobeSource::Power {
            device: current(&device)?,
            positive: node(&positive),
            negative: node(&negative),
        },
        Target::Device {
            device,
            quantity,
            lead,
        } => {
            let reported = index.reported.get(&device.to_ascii_uppercase());
            let asked = |name: &str| {
                name.eq_ignore_ascii_case(&quantity)
                    || (quantity.eq_ignore_ascii_case("p")
                        && name == crate::circuit::OpLabel::POWER.as_str())
            };
            let found = reported
                .and_then(|(device, names)| Some((device, names.iter().find(|name| asked(name))?)));
            if let Some((device, name)) = found {
                SimprobeSource::Reported {
                    device: device.clone(),
                    quantity: name.clone(),
                }
            } else if let Some(value) = circuit.named_static_parameter(netlist, &device, &quantity)
            {
                SimprobeSource::Constant(value)
            } else {
                let mut names = reported.map_or_else(Vec::new, |(_, names)| names.clone());
                if lead {
                    names.extend(["i".to_owned(), "p".to_owned()]);
                }
                let has = if names.is_empty() {
                    "Only its instance parameters can be read".to_owned()
                } else {
                    format!("It has {} and its instance parameters", names.join(", "))
                };
                return Ok(Err(format!("'{written}' has no '{quantity}'. {has}")));
            }
        }
    }))
}
