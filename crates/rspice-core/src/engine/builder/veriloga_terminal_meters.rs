//! Terminal currents of Verilog-A instances, metered where a deck asks for them.
//!
//! Neither Verilog-A route keeps a current a deck can read at the solution. A
//! runtime-compiled body stamps its terminal rows and keeps nothing; a
//! generated body keeps the flow it stamped at its last evaluation, which is
//! the iterate the final linear solve started from rather than the point that
//! solve produced. So a terminal current a deck names is measured by an ideal
//! zero-volt source in series with that terminal, between the deck's net and a
//! private node the instance connects to instead.
//!
//! The meter's branch unknown is the current entering the terminal in the
//! solved system itself, at every point of every analysis: the resistive and
//! the charge part of every contribution, a potential contribution's branch
//! current, and — because the meter sits outside the instance's converters —
//! what a mixed module's boundary drives. A terminal nobody names gets no
//! meter, so the matrix of a run that asks for no such current is the matrix
//! it always was.
//!
//! The spelling is the one RSpice already uses for a device's lead current:
//! `@x1[ia]` (also `x1:ia`, `N(x1:ia)`, and Xyce's `IA(x1)` for a one-letter
//! port), where the label is `i` followed by the port name in lower case — the
//! label a generated model's catalog already gives each terminal. `I(x1)`
//! names the first terminal of an instance with at most two, as it does for
//! every two-terminal SPICE device; with more it names no single current and
//! is refused, naming the labels that do.
//!
//! A generated model an ordinary SPICE card routes to — `R1 in a r2_cmc`, or a
//! diode card whose model selects `diode_cmc` — is the same device and is
//! metered the same way, under the card's name: `I(r1)` means on it what it
//! means on the native resistor. Its terminals are the ones the routing will
//! instantiate it on, and a card's own spelling of a terminal current, a
//! diode's `@d1[id]`, reads the same meter as the catalog's label.
//!
//! The meters are inserted once the Verilog-A sources are resolved, because a
//! port's position and name come from its module, and before any device or
//! boundary is built, because both must see the private node as the
//! instance's own terminal.
//!
//! Inside a runtime-compiled instance a deck names things as Spectre does
//! (`save X1:d`, `save X1:gm`, `save X1.di`): `X1.di` is an internal node,
//! `X1:d` the current into port `d`, `X1:br` a named branch's current and
//! `X1:gm` a module variable, any module-scope variable and not only the ones
//! the source describes. `@X1[name]` and Xyce's `N(X1:name)` are the same
//! request as `X1:name`. Within `V()` and `I()` the separator does not matter,
//! since the accessor says which kind of thing is meant. A name inside a
//! module keeps its case: the declaration spelled exactly wins, and a
//! spelling that differs only in case reads the one declaration it folds to.
//! The legacy label `i` + port (`@X1[id]`) still reads a port's current,
//! unless the module declares a variable of that name, which then reads the
//! variable. Everything is resolved here, before any analysis runs: a request
//! naming nothing inside the instance is refused now, never after a solve.

use super::*;
use crate::engine::UnsupportedCapabilityError;
use crate::netlist::{
    AssertCheck, Element, OutputSymbolKind, SaveSet, SaveSignal, canonical_symbol,
    expression_device_values, hierarchy_pattern_matches, is_current_projection_accessor,
    measure_output_dependencies, measure_probe_signals, measure_texts,
};

/// Capability token of every refusal this module makes.
const CAPABILITY: &str = "output.veriloga.terminal_current";

/// One Verilog-A instance's ports, as the deck's card connects them.
pub(super) struct InstancePorts {
    /// Module (or generated model) name, for diagnostics.
    pub(super) module: String,
    /// What a diagnostic calls the instance: an X-card's "Verilog-A
    /// instance", or the "generated Verilog-A device" an ordinary SPICE card
    /// routes to.
    pub(super) subject: &'static str,
    /// Whether the instance runs on the runtime route, whose instances report
    /// no device parameter other than these terminal currents.
    pub(super) runtime: bool,
    pub(super) ports: Vec<InstancePort>,
    /// The module variables an instance reports beside its terminal
    /// currents, as the module spells them. One that shares a terminal
    /// current's label is what the label reads, so that terminal gets no
    /// meter for it.
    pub(super) outputs: Vec<String>,
    /// The rest of what a deck may name inside a runtime instance; empty for
    /// a generated model, whose catalog lists only its outputs.
    pub(super) inside: ModuleNames,
}

/// What a runtime module declares that a deck may name inside an instance.
#[derive(Default)]
pub(super) struct ModuleNames {
    /// Every module-scope variable, as declared.
    pub(super) variables: Vec<String>,
    /// Internal nets, as declared; not the compiler's own.
    pub(super) nodes: Vec<String>,
    /// Named branches, as declared, and whether the run solves a current for
    /// each: a branch a potential is contributed to has one, a branch only a
    /// flow is contributed to has none of its own.
    pub(super) branches: Vec<(String, bool)>,
    /// Parameters, as declared: named only to say what they are.
    pub(super) parameters: Vec<String>,
}

impl InstancePorts {
    /// Whether a module variable takes the spelling `label` (`iout`), which
    /// then reads the variable rather than a port's current.
    fn variable_takes(&self, label: &str) -> bool {
        self.outputs
            .iter()
            .chain(&self.inside.variables)
            .any(|variable| variable.eq_ignore_ascii_case(label))
    }
}

/// One declaration among `names` that `wanted` names: spelled exactly, or the
/// only one that differs from it in case alone.
fn find_declared<'n, I>(names: I, wanted: &str) -> Lookup<'n>
where
    I: Iterator<Item = &'n str> + Clone,
{
    if let Some(exact) = names.clone().find(|name| *name == wanted) {
        return Lookup::Found(exact);
    }
    let mut folded = names.filter(|name| name.eq_ignore_ascii_case(wanted));
    match (folded.next(), folded.next()) {
        (Some(only), None) => Lookup::Found(only),
        (Some(first), Some(second)) => Lookup::Ambiguous(first, second),
        _ => Lookup::Missing,
    }
}

enum Lookup<'n> {
    Found(&'n str),
    Ambiguous(&'n str, &'n str),
    Missing,
}

/// What a name inside an instance resolves to.
enum Inside<'p> {
    Variable(&'p str),
    Port(usize),
    Branch(&'p str, bool),
    Node,
    Parameter(&'p str),
}

/// How a deck asked for something inside an instance, which decides what
/// the name may be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// `X1:name`, `@X1[name]`, `N(X1:name)`: a variable, a port's current or
    /// a branch's current.
    Quantity,
    /// `I(X1:name)`: a port's current, by its name or its label, or a
    /// branch's current.
    Current,
    /// `V(X1.name)` or a bare `X1.name`: an internal node.
    Node,
}

/// Resolve `name` inside `ports`' instance as `asked` allows: an exact
/// declaration first, then the port-current label, then a declaration that
/// differs in case alone. `Err` holds a refusal's detail.
fn resolve_inside<'p>(
    ports: &'p InstancePorts,
    name: &str,
    asked: Asked,
) -> Result<Option<Inside<'p>>, String> {
    let inside = &ports.inside;
    let variables = || {
        ports
            .outputs
            .iter()
            .chain(&inside.variables)
            .map(String::as_str)
    };
    let port_names = || ports.ports.iter().map(|port| port.name.as_str());
    let branches = || inside.branches.iter().map(|(branch, _)| branch.as_str());
    let nodes = || {
        inside.nodes.iter().map(String::as_str).chain(
            ports
                .ports
                .iter()
                .filter(|port| port.node.is_none())
                .map(|port| port.name.as_str()),
        )
    };
    let port = |found: &str| ports.ports.iter().position(|port| port.name == found);
    let solved = |found: &str| {
        inside
            .branches
            .iter()
            .any(|(branch, solved)| branch == found && *solved)
    };
    let quantity = asked == Asked::Quantity;
    let wants_node = asked == Asked::Node;
    // Spelled exactly as declared.
    if quantity && let Some(found) = variables().find(|variable| *variable == name) {
        return Ok(Some(Inside::Variable(found)));
    }
    if asked != Asked::Node
        && let Some(index) = port_names().position(|port| port == name)
    {
        return Ok(Some(Inside::Port(index)));
    }
    if asked != Asked::Node
        && let Some(found) = branches().find(|branch| *branch == name)
    {
        return Ok(Some(Inside::Branch(found, solved(found))));
    }
    if wants_node && nodes().any(|node| node == name) {
        return Ok(Some(Inside::Node));
    }
    // The legacy label of a port's current, unless a variable takes it:
    // `I(X1:ip)` reads what `X1:ip` reads.
    if asked != Asked::Node
        && !ports.variable_takes(name)
        && let Some(index) = ports.ports.iter().position(|port| {
            std::iter::once(&port.label)
                .chain(&port.aliases)
                .any(|label| label.eq_ignore_ascii_case(name))
        })
    {
        return Ok(Some(Inside::Port(index)));
    }
    // Spelled with another case.
    let ambiguous = names_both;
    let mut kinds: Vec<Inside<'p>> = Vec::new();
    if quantity {
        match find_declared(variables(), name) {
            Lookup::Found(found) => kinds.push(Inside::Variable(found)),
            Lookup::Ambiguous(first, second) => return Err(ambiguous(first, second)),
            Lookup::Missing => {}
        }
    }
    if asked != Asked::Node {
        match find_declared(port_names(), name) {
            Lookup::Found(found) => kinds.extend(port(found).map(Inside::Port)),
            Lookup::Ambiguous(first, second) => return Err(ambiguous(first, second)),
            Lookup::Missing => {}
        }
        match find_declared(branches(), name) {
            Lookup::Found(found) => kinds.push(Inside::Branch(found, solved(found))),
            Lookup::Ambiguous(first, second) => return Err(ambiguous(first, second)),
            Lookup::Missing => {}
        }
    }
    if wants_node {
        match find_declared(nodes(), name) {
            Lookup::Found(_) => kinds.push(Inside::Node),
            Lookup::Ambiguous(first, second) => return Err(ambiguous(first, second)),
            Lookup::Missing => {}
        }
    }
    if kinds.len() > 1 {
        return Err("matches, ignoring case, more than one declaration".to_owned());
    }
    if let Some(found) = kinds.pop() {
        return Ok(Some(found));
    }
    if let Lookup::Found(found) = find_declared(inside.parameters.iter().map(String::as_str), name)
    {
        return Ok(Some(Inside::Parameter(found)));
    }
    Ok(None)
}

fn names_both(first: &str, second: &str) -> String {
    format!("names both '{first}' and '{second}'")
}

/// What an X-card instance is called in a diagnostic.
const INSTANCE: &str = "Verilog-A instance";

pub(super) struct InstancePort {
    /// Port name as the module declares it.
    pub(super) name: String,
    /// Current label: `i` followed by the port name in lower case.
    pub(super) label: String,
    /// Other labels the card gives this terminal's current, lower case: a
    /// diode card's `id` for its anode.
    pub(super) aliases: Vec<String>,
    /// The X-card node this port is connected to; `None` when the card leaves
    /// it unconnected.
    pub(super) node: Option<usize>,
    /// Nets the port spans: one, or one per bit of a vector discrete port.
    pub(super) width: usize,
    /// A mixed module's discrete port, which reaches its net through a
    /// converter that belongs to the instance.
    pub(super) discrete: bool,
}

/// A parameter a deck asks of an instance by name: `gm` of `X1:gm`.
struct AskedParameter {
    /// As authored.
    name: String,
    /// Whether a measurement reads it by a name the deck's parser folds to
    /// upper case. The run publishes the variable under that name too, and a
    /// refusal quotes it.
    folded: bool,
}

/// What a deck asks of device currents, by spelling.
///
/// Each question below is asked of every element of the flattened deck, and
/// a deck may name a current of every one of its devices, so each answers
/// from a map keyed by canonical name. Only wildcard requests, which no map
/// can answer, are scanned.
pub(super) struct CurrentRequests {
    /// Whether the deck names any `I(name)` probe.
    has_currents: bool,
    /// `I(name)` probes a plain name selects, by canonical name.
    selected_currents: HashSet<String>,
    /// The other `I(name)` probes (wildcards), as a selection.
    wildcard_currents: SaveSet,
    /// `I(name)` probes naming one device, in canonical spelling.
    exact_currents: HashSet<String>,
    /// `@device[param]` probes: parameters as authored, by canonical device.
    parameters: HashMap<String, Vec<AskedParameter>>,
    /// `@device[param]` probes whose device is a pattern (`@*[gm]`): the
    /// canonical device pattern and the parameter as authored.
    parameter_patterns: Vec<(String, String)>,
    /// Bare `device:param` probes and Xyce's `N(device:param)`, in the same
    /// form. A bare name may also be a node: one inside a runtime Verilog-A
    /// instance is resolved against the module, any other is not refused
    /// here.
    bare_parameters: HashMap<String, Vec<AskedParameter>>,
    /// `@device[param]` within an expression: parameters as authored, by
    /// canonical device. An expression reads what the run records, and asks
    /// for nothing more.
    expression_parameters: HashMap<String, Vec<String>>,
    /// Names inside an instance a deck reads through `V()`, `I()` or a bare
    /// dotted name (`V(X1.di)`, `I(X1:d)`, `X1.di`), by canonical instance:
    /// the name as authored, how it was asked for, and the whole request as
    /// written, for a refusal.
    inner: HashMap<String, Vec<(String, Asked, String)>>,
    /// Device accessors inside output cards and measurements whose symbol is
    /// one canonical name: their upper-case operators, by symbol.
    accessors: HashMap<String, Vec<String>>,
    /// The other accessors (patterns): upper-case operator, symbol.
    pattern_accessors: Vec<(String, String)>,
}

impl CurrentRequests {
    pub(super) fn of(netlist: &Netlist) -> Self {
        let mut requests = Self {
            has_currents: false,
            selected_currents: HashSet::new(),
            wildcard_currents: SaveSet::default(),
            exact_currents: HashSet::new(),
            parameters: HashMap::new(),
            parameter_patterns: Vec::new(),
            bare_parameters: HashMap::new(),
            expression_parameters: HashMap::new(),
            inner: HashMap::new(),
            accessors: HashMap::new(),
            pattern_accessors: Vec::new(),
        };
        // A measure reads `@X1[ip]` and a bare `X1:ip` as a save does. Its
        // `I()` and `V()` are read from its dependencies below. Xyce's
        // expressions keep the case of an `N()`.
        let keeps_case =
            netlist.params.expression_dialect() == crate::config::ExpressionDialect::Xyce;
        let measured: Vec<(SaveSignal, bool)> = netlist
            .measurements
            .iter()
            .flat_map(measure_probe_signals)
            .map(|(text, signal)| (signal, !(keeps_case && text.contains('('))))
            .filter(|(signal, _)| match signal {
                SaveSignal::DeviceParam { .. } => true,
                SaveSignal::Raw(name) => {
                    name.contains(':')
                        && name.chars().all(|character| {
                            character.is_ascii_alphanumeric()
                                || matches!(character, '_' | '$' | '.' | ':')
                        })
                }
                _ => false,
            })
            .collect();
        let probes = netlist
            .saves
            .signals
            .iter()
            .chain(
                netlist
                    .output_requests
                    .iter()
                    .flat_map(|request| request.operand_kinds().iter())
                    .filter_map(|kind| match kind {
                        crate::netlist::OutputOperandKind::Probe(signal) => Some(signal),
                        crate::netlist::OutputOperandKind::Expression { .. } => None,
                    }),
            )
            .map(|signal| (signal, false))
            .chain(measured.iter().map(|(signal, folded)| (signal, *folded)));
        for (signal, folded) in probes {
            match signal {
                SaveSignal::Current(name) => {
                    requests.has_currents = true;
                    // A selection without `*` is the name itself, compared
                    // without case and with `:` read as `.`: its canonical
                    // spelling.
                    if name.contains('*') || name.trim() != name {
                        requests.wildcard_currents.signals.push(signal.clone());
                    } else {
                        requests.selected_currents.insert(canonical_symbol(name));
                    }
                    if !is_pattern(name) {
                        requests.exact_currents.insert(canonical_symbol(name));
                        requests.note_inner(name, Asked::Current, &format!("I({name})"));
                    }
                }
                SaveSignal::DeviceParam { device, param } => {
                    if is_pattern(device) {
                        requests
                            .parameter_patterns
                            .push((canonical_symbol(device), param.trim().to_owned()));
                    } else {
                        requests
                            .parameters
                            .entry(canonical_symbol(device))
                            .or_default()
                            .push(AskedParameter {
                                name: param.trim().to_owned(),
                                folded,
                            });
                    }
                }
                SaveSignal::Raw(name) => {
                    if let Some((device, param)) = name.trim().rsplit_once(':')
                        && !device.trim().is_empty()
                        && !param.trim().is_empty()
                    {
                        requests
                            .bare_parameters
                            .entry(canonical_symbol(device))
                            .or_default()
                            .push(AskedParameter {
                                name: param.trim().to_owned(),
                                folded,
                            });
                    } else if !is_pattern(name) {
                        requests.note_inner(name, Asked::Node, name.trim());
                    }
                }
                SaveSignal::Voltage(node) if !is_pattern(node) => {
                    requests.note_inner(node, Asked::Node, &format!("V({})", node.trim()));
                }
                SaveSignal::VoltageDiff(positive, negative) => {
                    for node in [positive, negative] {
                        if !is_pattern(node) {
                            requests.note_inner(
                                node,
                                Asked::Node,
                                &format!("V({},{})", positive.trim(), negative.trim()),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        let printed = netlist
            .output_requests
            .iter()
            .flat_map(|request| request.operand_kinds().iter())
            .filter_map(|kind| match kind {
                crate::netlist::OutputOperandKind::Expression { body } => Some(body.as_str()),
                crate::netlist::OutputOperandKind::Probe(_) => None,
            });
        let checked = netlist
            .assertions
            .iter()
            .filter_map(|statement| match &statement.check {
                AssertCheck::Expression { expression, .. } => Some(expression.as_str()),
                AssertCheck::Condition { condition } => Some(condition.as_str()),
                _ => None,
            });
        for (device, param) in netlist
            .measurements
            .iter()
            .flat_map(measure_texts)
            .chain(printed)
            .chain(checked)
            .flat_map(expression_device_values)
        {
            requests
                .expression_parameters
                .entry(canonical_symbol(device))
                .or_default()
                .push(param.to_owned());
        }
        let measured = netlist
            .measurements
            .iter()
            .flat_map(measure_output_dependencies);
        let authored = netlist
            .output_requests
            .iter()
            .flat_map(|request| request.dependencies.iter().cloned());
        for dependency in authored.chain(measured) {
            let operator = dependency.operator.trim().to_ascii_uppercase();
            let written = format!(
                "{}({})",
                dependency.operator.trim(),
                dependency.symbol.trim()
            );
            if dependency.kind == OutputSymbolKind::Device {
                let symbol = canonical_symbol(&dependency.symbol);
                if is_pattern(&symbol) {
                    requests.pattern_accessors.push((operator, symbol));
                } else {
                    if is_current_projection_accessor(&operator) {
                        requests.note_inner(&dependency.symbol, Asked::Current, &written);
                    }
                    requests.accessors.entry(symbol).or_default().push(operator);
                }
            } else if !is_pattern(&dependency.symbol) {
                if operator == "N" {
                    // Xyce's `N(X1:gm)` is the bare `X1:gm`.
                    if let Some((device, name)) = dependency.symbol.trim().rsplit_once(':')
                        && !device.trim().is_empty()
                        && !name.trim().is_empty()
                    {
                        requests
                            .bare_parameters
                            .entry(canonical_symbol(device))
                            .or_default()
                            .push(AskedParameter {
                                name: name.trim().to_owned(),
                                folded: false,
                            });
                        continue;
                    }
                }
                if matches!(operator.as_str(), "V" | "VR" | "VI" | "VM" | "VP" | "VDB") {
                    requests.note_inner(&dependency.symbol, Asked::Node, &written);
                }
            }
        }
        requests
    }

    /// Note `name` as a request inside the instance its last separator
    /// splits off, if it has one: `X1.di` inside `X1`, `XA.X1:d` inside
    /// `XA.X1`.
    fn note_inner(&mut self, name: &str, asked: Asked, written: &str) {
        let name = name.trim();
        let Some(split) = name.rfind(['.', ':']) else {
            return;
        };
        let (instance, inner) = (&name[..split], &name[split + 1..]);
        if instance.is_empty() || inner.is_empty() {
            return;
        }
        self.inner
            .entry(canonical_symbol(instance))
            .or_default()
            .push((inner.to_owned(), asked, written.to_owned()));
    }

    fn is_empty(&self) -> bool {
        !self.has_currents
            && self.parameters.is_empty()
            && self.parameter_patterns.is_empty()
            && self.bare_parameters.is_empty()
            && self.expression_parameters.is_empty()
            && self.inner.is_empty()
            && self.accessors.is_empty()
            && self.pattern_accessors.is_empty()
    }

    /// Operators of the accessors whose symbol selects `canonical`: those
    /// naming it, then the patterns matching it.
    fn accessors_of<'a>(&'a self, canonical: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.accessors
            .get(canonical)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .chain(
                self.pattern_accessors
                    .iter()
                    .filter(move |(_, symbol)| hierarchy_pattern_matches(symbol, canonical))
                    .map(|(operator, _)| operator.as_str()),
            )
    }

    /// Whether any request could name a current of `instance`. Every test
    /// below implies this one, so an element it rejects is passed over without
    /// resolving its ports.
    fn mentions(&self, instance: &str) -> bool {
        let canonical = canonical_symbol(instance);
        self.selects_instance_current(instance)
            || self.parameters.contains_key(&canonical)
            || self.bare_parameters.contains_key(&canonical)
            || self.expression_parameters.contains_key(&canonical)
            || self.inner.contains_key(&canonical)
            || self.patterned_parameters_of(&canonical).next().is_some()
            || self.accessors_of(&canonical).next().is_some()
    }

    /// Parameters a device pattern asks of the instance `canonical`.
    fn patterned_parameters_of<'a>(
        &'a self,
        canonical: &'a str,
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.parameter_patterns
            .iter()
            .filter(move |(device, _)| hierarchy_pattern_matches(device, canonical))
            .map(|(_, param)| param.as_str())
    }

    /// Whether `I(instance)` — or a projection of it such as `IM(instance)` —
    /// is asked for, by name or by pattern.
    fn selects_instance_current(&self, instance: &str) -> bool {
        let canonical = canonical_symbol(instance);
        self.selected_currents.contains(&canonical)
            || (!self.wildcard_currents.signals.is_empty()
                && self.wildcard_currents.selects(&format!("I({instance})")))
            || self
                .accessors_of(&canonical)
                .any(is_current_projection_accessor)
    }

    /// Whether `I(instance)` is asked for by name rather than by a pattern
    /// that happens to match it.
    fn names_instance_current(&self, instance: &str) -> bool {
        let canonical = canonical_symbol(instance);
        self.exact_currents.contains(&canonical)
            || self.accessors.get(&canonical).is_some_and(|operators| {
                operators
                    .iter()
                    .any(|operator| is_current_projection_accessor(operator))
            })
    }

    /// Whether a terminal's current is asked for under its label.
    fn selects_terminal(&self, instance: &str, label: &str) -> bool {
        let canonical = canonical_symbol(instance);
        [&self.parameters, &self.bare_parameters]
            .into_iter()
            .filter_map(|parameters| parameters.get(&canonical))
            .flatten()
            .map(|param| param.name.as_str())
            .chain(self.patterned_parameters_of(&canonical))
            .any(|param| {
                param.eq_ignore_ascii_case(label)
                    || (is_pattern(param)
                        && hierarchy_pattern_matches(
                            &param.to_ascii_lowercase(),
                            &label.to_ascii_lowercase(),
                        ))
            })
            || self.accessors_of(&canonical).any(|operator| {
                !is_current_projection_accessor(operator) && operator.eq_ignore_ascii_case(label)
            })
    }

    /// Parameters asked of `instance` by name: `@X1[gm]`, `X1:gm` and
    /// `N(X1:gm)`, each with whether it stands in brackets.
    fn named_quantities_of<'a>(
        &'a self,
        instance: &str,
    ) -> impl Iterator<Item = (&'a AskedParameter, bool)> + 'a {
        let canonical = canonical_symbol(instance);
        let at = self.parameters.get(&canonical).into_iter().flatten();
        let bare = self.bare_parameters.get(&canonical).into_iter().flatten();
        at.map(|param| (param, true))
            .chain(bare.map(|param| (param, false)))
    }

    /// Names inside `instance` read through `V()`, `I()` or a dotted name.
    fn inner_of<'a>(&'a self, instance: &str) -> &'a [(String, Asked, String)] {
        self.inner
            .get(&canonical_symbol(instance))
            .map_or(&[], Vec::as_slice)
    }

    /// Every parameter pattern asked of `instance`: `@X1[*]`, `@*[gm]`.
    fn parameter_patterns_of<'a>(
        &'a self,
        instance: &'a str,
    ) -> impl Iterator<Item = &'a str> + 'a {
        let canonical = canonical_symbol(instance);
        self.parameters
            .get(&canonical)
            .into_iter()
            .flatten()
            .map(|param| param.name.as_str())
            .filter(|param| is_pattern(param))
            .chain(
                self.parameter_patterns
                    .iter()
                    .filter(move |(device, _)| hierarchy_pattern_matches(device, &canonical))
                    .map(|(_, param)| param.as_str()),
            )
    }
}

fn is_pattern(name: &str) -> bool {
    name.contains('*') || name.contains('?')
}

/// The label a terminal's current is saved under: `i` and the port name.
///
/// A generated model's catalog states its own labels, so only a runtime
/// module's ports are labelled here.
#[cfg(feature = "veriloga")]
fn current_label(port: &str) -> String {
    format!("i{}", port.to_ascii_lowercase())
}

/// Ports of an X-card instance of a runtime-compiled module.
///
/// The card names one node per port, in the module's port order, except that
/// a mixed module's vector discrete port takes one node per bit; an analog
/// instance may leave trailing ports unconnected.
#[cfg(feature = "veriloga")]
pub(super) fn runtime_instance_ports(
    element: &Element,
    entry: &veriloga_cache::CachedVerilogAModel,
) -> InstancePorts {
    let names = &entry.model.terminal_names;
    let mixed = entry
        .canonical_ir
        .as_deref()
        .filter(|artifact| artifact.digital.has_executable_content());
    let widths = mixed.map_or_else(
        || vec![1; names.len()],
        |artifact| mixed_modules::port_node_widths(artifact).collect(),
    );
    let mut cursor = 0usize;
    let ports = names
        .iter()
        .zip(widths.into_iter().chain(std::iter::repeat(1)))
        .map(|(name, width)| {
            let node = (cursor < element.nodes.len()).then_some(cursor);
            cursor = cursor.saturating_add(width);
            InstancePort {
                name: name.to_string(),
                label: current_label(name),
                aliases: Vec::new(),
                node,
                width,
                discrete: mixed.is_some_and(|artifact| {
                    artifact
                        .digital
                        .signals
                        .iter()
                        .any(|signal| signal.name == name.as_str())
                }),
            }
        })
        .collect();
    let artifact = entry.canonical_ir.as_deref();
    let outputs = artifact
        .map(|artifact| {
            artifact
                .hir
                .variables
                .iter()
                .filter(|variable| variable.output.is_some())
                .map(|variable| variable.name.to_string())
                .collect()
        })
        .unwrap_or_default();
    let inside = artifact.map_or_else(ModuleNames::default, |artifact| {
        let hir = &artifact.hir;
        let solved: Vec<&str> = entry
            .model
            .branch_sources
            .iter()
            .filter_map(|source| source.declared_name.as_deref())
            .collect();
        ModuleNames {
            variables: hir
                .variables
                .iter()
                .filter(|variable| variable.output.is_none())
                .map(|variable| variable.name.as_str())
                .filter(|name| is_declared_name(name))
                .map(str::to_owned)
                .collect(),
            nodes: hir
                .internal_nodes
                .iter()
                .filter(|node| !node.is_state && is_declared_name(&node.name))
                .map(|node| node.name.to_string())
                .collect(),
            branches: hir
                .branches
                .iter()
                .filter(|branch| is_declared_name(&branch.name))
                .map(|branch| {
                    let name = branch.name.to_string();
                    let has_current = solved.contains(&branch.name.as_str());
                    (name, has_current)
                })
                .collect(),
            parameters: hir
                .parameters
                .iter()
                .map(|parameter| parameter.name.to_string())
                .collect(),
        }
    });
    InstancePorts {
        module: entry.model.name.to_string(),
        subject: INSTANCE,
        runtime: true,
        ports,
        outputs,
        inside,
    }
}

/// Whether a module declaration is the author's, not one the compiler made
/// (`__br1`, `__guard0`, a lowered probe's `ip@...`).
#[cfg(feature = "veriloga")]
fn is_declared_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with("__") && !name.contains(['@', '#', '$'])
}

/// Ports of a generated model, labelled as the model's catalog labels them.
///
/// The first `authored` terminals connect to the card's nodes in order; the
/// rest are the card's omitted terminals. `aliases` are the card's other
/// spellings of a terminal's current.
#[cfg(feature = "veriloga-builtins-base")]
fn catalog_ports(
    model: &str,
    authored: usize,
    aliases: &[crate::device::veriloga_builtins::GeneratedTerminalCurrentAlias],
    subject: &'static str,
) -> Option<InstancePorts> {
    let descriptor = crate::device::veriloga_builtins::generated_veriloga_model_descriptors()
        .iter()
        .find(|descriptor| descriptor.model_name.eq_ignore_ascii_case(model))?;
    let ports = descriptor
        .terminals
        .iter()
        .enumerate()
        .map(|(index, terminal)| InstancePort {
            name: terminal.name.to_owned(),
            label: terminal.current_parameter.to_ascii_lowercase(),
            aliases: aliases
                .iter()
                .filter(|alias| alias.terminal.eq_ignore_ascii_case(terminal.name))
                .map(|alias| alias.parameter.to_ascii_lowercase())
                .collect(),
            node: (index < authored).then_some(index),
            width: 1,
            discrete: false,
        })
        .collect();
    Some(InstancePorts {
        module: descriptor.model_name.to_owned(),
        subject,
        runtime: false,
        ports,
        outputs: descriptor
            .outputs
            .iter()
            .map(|output| output.name.to_owned())
            .collect(),
        inside: ModuleNames::default(),
    })
}

/// Ports of an X-card instance of a generated model.
#[cfg(feature = "veriloga-builtins-base")]
pub(super) fn generated_instance_ports(element: &Element, model: &str) -> Option<InstancePorts> {
    catalog_ports(model, element.nodes.len(), &[], INSTANCE)
}

/// Without a generated catalog no X-card names a generated model.
#[cfg(not(feature = "veriloga-builtins-base"))]
pub(super) fn generated_instance_ports(_element: &Element, _model: &str) -> Option<InstancePorts> {
    None
}

/// Ports of the generated device an ordinary SPICE card routes to:
/// `R1 in a r2_cmc`, or a diode card whose model selects `diode_cmc`.
#[cfg(feature = "veriloga-builtins-base")]
pub(super) fn card_routed_ports(
    netlist: &ModelResolution<'_>,
    element: &Element,
    config: &crate::engine::SimulationConfig,
) -> Option<InstancePorts> {
    let card = super::generated_model_routing::generated_card_terminals(netlist, element, config)?;
    catalog_ports(
        card.model_name,
        card.authored,
        card.aliases,
        "generated Verilog-A device",
    )
}

/// Without a generated catalog every SPICE card stays native.
#[cfg(not(feature = "veriloga-builtins-base"))]
pub(super) fn card_routed_ports(
    _netlist: &ModelResolution<'_>,
    _element: &Element,
    _config: &crate::engine::SimulationConfig,
) -> Option<InstancePorts> {
    None
}

/// Every label an instance's terminal currents are saved under, for a refusal
/// that names the supported spelling.
/// Each port's current, as Spectre names it: `X1:d, X1:g or X1:s`.
fn terminal_forms(instance: &str, ports: &InstancePorts) -> String {
    let forms: Vec<String> = ports
        .ports
        .iter()
        .map(|port| format!("{instance}:{}", port.name))
        .collect();
    match forms.as_slice() {
        [rest @ .., last] if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => forms.concat(),
    }
}

fn refusal(instance: &str, module: &str, detail: String) -> SimulationError {
    UnsupportedCapabilityError::new(CAPABILITY, detail)
        .for_instance(instance.to_owned())
        .for_module(module.to_owned())
        .as_whole_message()
        .into()
}

/// `a`, `a and b`, `a, b and c`.
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a runtime instance offers a deck, in the names a deck reads it by.
fn instance_contents(instance: &str, ports: &InstancePorts) -> String {
    let plural = |count: usize, one: &str, many: &str| {
        if count == 1 {
            one.to_owned()
        } else {
            many.to_owned()
        }
    };
    let mut parts = Vec::new();
    let currents: Vec<String> = ports
        .ports
        .iter()
        .map(|port| format!("{instance}:{}", port.name))
        .collect();
    if !currents.is_empty() {
        parts.push(format!(
            "the {} {}",
            plural(currents.len(), "port current", "port currents"),
            listed(&currents)
        ));
    }
    let nodes: Vec<String> = ports
        .inside
        .nodes
        .iter()
        .map(|node| format!("{instance}.{node}"))
        .collect();
    if !nodes.is_empty() {
        parts.push(format!(
            "the {} {}",
            plural(nodes.len(), "internal node", "internal nodes"),
            listed(&nodes)
        ));
    }
    let branches: Vec<String> = ports
        .inside
        .branches
        .iter()
        .filter(|(_, solved)| *solved)
        .map(|(branch, _)| format!("{instance}:{branch}"))
        .collect();
    if !branches.is_empty() {
        parts.push(format!(
            "the {} {}",
            plural(branches.len(), "branch current", "branch currents"),
            listed(&branches)
        ));
    }
    let outputs: Vec<String> = ports
        .outputs
        .iter()
        .map(|output| format!("{instance}:{output}"))
        .collect();
    if !outputs.is_empty() {
        parts.push(format!(
            "the {} {}",
            plural(outputs.len(), "variable", "variables"),
            listed(&outputs)
        ));
    }
    let mut sentence = format!("It has {}.", listed(&parts));
    if parts.is_empty() {
        sentence = "It has no port, node or variable a run records.".to_owned();
    }
    if !ports.inside.variables.is_empty() {
        sentence.push_str(" Any other variable of the module is read by its own name.");
    }
    sentence
}

/// The refusal of `written`, a request inside `instance` that `found` (or
/// nothing) cannot answer; `None` when it can.
fn refuse_inside(
    instance: &str,
    element: &Element,
    ports: &InstancePorts,
    written: &str,
    asked: Asked,
    found: Result<Option<Inside<'_>>, String>,
) -> Option<SimulationError> {
    let module = ports.module.as_str();
    let subject = ports.subject;
    let netlist = |detail: String| Some(SimulationError::Netlist(detail));
    match found {
        Ok(Some(
            Inside::Variable(_) | Inside::Port(_) | Inside::Node | Inside::Branch(_, true),
        )) => None,
        Ok(Some(Inside::Branch(branch, false))) => Some(refusal(
            instance,
            module,
            format!(
                "`{written}` names the branch '{branch}' of the {subject} '{instance}' of \
                 '{module}'. Only a current is contributed to that branch, so the solution holds \
                 no current of its own for it; read the variable the contribution is computed \
                 from, or a port's current."
            ),
        )),
        Ok(Some(Inside::Parameter(parameter))) => netlist(format!(
            "`{written}` names the parameter '{parameter}' of '{module}'. A parameter is set \
             on the card, not computed by the run, so it is not recorded. {}",
            instance_contents(instance, ports)
        )),
        Err(detail) => netlist(format!(
            "`{written}` {detail} inside the {subject} '{instance}' of '{module}'; spell the one \
             meant exactly."
        )),
        Ok(None) => {
            if asked == Asked::Node {
                let inner = written_inner(written);
                if let Some((port, net)) = ports.ports.iter().find_map(|port| {
                    let net = element.nodes.get(port.node?)?;
                    port.name
                        .eq_ignore_ascii_case(inner)
                        .then_some((&port.name, net))
                }) {
                    return netlist(format!(
                        "`{written}` names the port '{port}' of the {subject} '{instance}' of \
                         '{module}', which is the deck's net '{net}'; read V({net})."
                    ));
                }
            }
            netlist(format!(
                "`{written}` names nothing inside the {subject} '{instance}' of '{module}'. {}",
                instance_contents(instance, ports)
            ))
        }
    }
}

/// What a `$simprobe` reads of a Verilog-A instance.
#[cfg(feature = "veriloga")]
pub(super) enum ProbedQuantity {
    /// A variable of a runtime instance, as declared.
    Variable(String),
    /// A quantity a generated instance reports.
    Reported(String),
    /// A named branch the run solves the current of.
    Branch(String),
    /// The current into `port`; `asked` is the name [`materialize`] meters it
    /// by.
    Terminal { port: String, asked: String },
}

/// What `quantity` names inside the instance of `element`, as `@X1[quantity]`
/// does, or a sentence that says why it names nothing. `i` is the current of
/// an instance with at most two ports, as `I(X1)` is.
#[cfg(feature = "veriloga")]
pub(super) fn probed_quantity(
    element: &Element,
    ports: &InstancePorts,
    quantity: &str,
) -> Result<ProbedQuantity, String> {
    let instance = element.name.as_str();
    let mut found = resolve_inside(ports, quantity, Asked::Quantity);
    if matches!(found, Ok(None))
        && quantity.eq_ignore_ascii_case("i")
        && (1..=2).contains(&ports.ports.len())
    {
        found = Ok(Some(Inside::Port(0)));
    }
    let port = match &found {
        Ok(Some(Inside::Variable(name))) if ports.runtime => {
            return Ok(ProbedQuantity::Variable((*name).to_owned()));
        }
        Ok(Some(Inside::Variable(name))) => {
            return Ok(ProbedQuantity::Reported((*name).to_owned()));
        }
        Ok(Some(Inside::Branch(name, true))) => {
            return Ok(ProbedQuantity::Branch((*name).to_owned()));
        }
        Ok(Some(Inside::Port(index))) => &ports.ports[*index],
        _ => {
            let written = format!("{instance}:{quantity}");
            let refusal = refuse_inside(instance, element, ports, &written, Asked::Quantity, found);
            return Err(refusal.map_or_else(
                || format!("`{written}` cannot be read"),
                |error| match error {
                    SimulationError::Netlist(detail) => detail,
                    other => other.to_string(),
                },
            ));
        }
    };
    let twin = ports
        .ports
        .iter()
        .any(|other| other.label == port.label && other.name != port.name);
    if port.node.is_none() || port.width != 1 || twin {
        return Err(format!(
            "no current is read into the port '{}' of '{instance}': {}",
            port.name,
            if port.node.is_none() {
                "the card leaves it unconnected"
            } else if twin {
                "another port's name differs from it only in case"
            } else {
                "it has more than one bit"
            }
        ));
    }
    Ok(ProbedQuantity::Terminal {
        port: port.name.clone(),
        asked: if ports.runtime {
            port.name.clone()
        } else {
            port.label.clone()
        },
    })
}

/// The name after the last separator of a request such as `V(X1.d)`.
fn written_inner(written: &str) -> &str {
    let inner = written
        .rsplit_once(['.', ':'])
        .map_or(written, |(_, inner)| inner);
    inner.trim_end_matches(')').trim()
}

/// What [`materialize`] decides before any device is built.
pub(super) struct Materialized {
    /// The terminal meters, whose branch ordinals [`resolve`] fills in.
    meters: Vec<crate::circuit::VerilogATerminalMeter>,
    /// The module variables the deck reads of each runtime instance.
    variable_reads: Vec<crate::circuit::VerilogAVariableReads>,
    /// Nodes named inside a generated instance, checked once its nodes
    /// exist: the instance, the node as named, the request as written.
    pending_nodes: Vec<(String, String, String)>,
}

/// Insert a meter on every Verilog-A instance terminal the deck asks for,
/// note the module variables it reads, and refuse a request that names
/// nothing inside an instance, all before any device is built. `probed` lists
/// the terminals a `$simprobe` reads besides, by instance and by name or
/// label.
pub(super) fn materialize(
    netlist: &Netlist,
    elements: &mut Vec<Element>,
    known_device_names: &mut super::terminal_probes::KnownDeviceNames,
    max_elements: usize,
    ports_of: impl Fn(&Element) -> Option<InstancePorts>,
    probed: &[(String, String)],
    abort: &dyn AbortSignal,
) -> Result<Materialized, SimulationError> {
    let mut materialized = Materialized {
        meters: Vec::new(),
        variable_reads: Vec::new(),
        pending_nodes: Vec::new(),
    };
    let mut requests = CurrentRequests::of(netlist);
    for (instance, terminal) in probed {
        requests
            .parameters
            .entry(canonical_symbol(instance))
            .or_default()
            .push(AskedParameter {
                name: terminal.clone(),
                folded: false,
            });
    }
    // A deck that keeps every vector keeps each runtime instance's described
    // variables with it, as it keeps the instance's nodes.
    let keeps_everything = netlist.saves.keeps_everything();
    if requests.is_empty() && !keeps_everything {
        return Ok(materialized);
    }
    let known_device_names = known_device_names.of(elements);
    struct Planned {
        element: usize,
        node: usize,
        power: bool,
        port: String,
        label: String,
        aliases: Vec<String>,
        instance_current: bool,
        discrete: bool,
    }
    let mut planned = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        if index.is_multiple_of(64) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let kept = keeps_everything && matches!(element.kind, ElementKind::Subcircuit { .. });
        if !(kept || requests.mentions(&element.name)) {
            continue;
        }
        let Some(ports) = ports_of(element) else {
            continue;
        };
        let instance = element.name.as_str();
        let module = ports.module.as_str();
        let subject = ports.subject;
        if requests.names_instance_current(instance) && ports.ports.len() > 2 {
            return Err(refusal(
                instance,
                module,
                format!(
                    "`I({instance})` names the {subject} '{instance}' of '{module}', \
                     which has {} terminals and so no single current; save one terminal's \
                     current instead: {}.",
                    ports.ports.len(),
                    terminal_forms(instance, &ports)
                ),
            ));
        }
        let mut metered = vec![false; ports.ports.len()];
        // Xyce's `P(X1)`, the power the instance absorbs, sums every
        // connected port's current times its net's voltage.
        let canonical = canonical_symbol(instance);
        let power = requests
            .accessors_of(&canonical)
            .any(|operator| matches!(operator, "P" | "W"));
        if power {
            for (position, port) in ports.ports.iter().enumerate() {
                metered[position] = port.node.is_some() && !port.discrete && port.width == 1;
            }
        }
        let mut reads: Vec<String> = Vec::new();
        let mut aliases: Vec<(String, String)> = Vec::new();
        let mut branch_reads: Vec<String> = Vec::new();
        let read = |reads: &mut Vec<String>, variable: &str| {
            if !reads.iter().any(|known| known == variable) {
                reads.push(variable.to_owned());
            }
        };
        if ports.runtime && keeps_everything {
            for variable in &ports.outputs {
                read(&mut reads, variable);
            }
        }
        if ports.runtime {
            let variables = || ports.outputs.iter().chain(&ports.inside.variables);
            for (asked_parameter, bracketed) in requests.named_quantities_of(instance) {
                let param = asked_parameter.name.as_str();
                if is_pattern(param) {
                    let pattern = param.to_ascii_lowercase();
                    for variable in variables() {
                        if hierarchy_pattern_matches(&pattern, &variable.to_ascii_lowercase()) {
                            read(&mut reads, variable);
                        }
                    }
                    continue;
                }
                let asked = Asked::Quantity;
                let found = resolve_inside(&ports, param, asked);
                let published = if asked_parameter.folded {
                    param.to_ascii_uppercase()
                } else {
                    param.to_owned()
                };
                match &found {
                    Ok(Some(Inside::Variable(variable))) => {
                        read(&mut reads, variable);
                        // The folded name may be another variable's own.
                        let same = published == param
                            || matches!(
                                resolve_inside(&ports, &published, asked),
                                Ok(Some(Inside::Variable(own))) if own == *variable
                            );
                        if published != *variable
                            && same
                            && !aliases.iter().any(|(written, _)| *written == published)
                        {
                            aliases.push((published.clone(), (*variable).to_owned()));
                        }
                    }
                    Ok(Some(Inside::Port(port))) => metered[*port] = true,
                    Ok(Some(Inside::Branch(branch, true))) => read(&mut branch_reads, branch),
                    _ => {}
                }
                // One that names two variables is quoted as authored.
                let quoted = if found.is_err() {
                    param
                } else {
                    published.as_str()
                };
                let written = if bracketed {
                    format!("@{instance}[{quoted}]")
                } else {
                    format!("{instance}:{quoted}")
                };
                if let Some(error) =
                    refuse_inside(instance, element, &ports, &written, asked, found)
                {
                    return Err(error);
                }
            }
            // An expression that names two variables has no value either.
            for param in requests
                .expression_parameters
                .get(&canonical)
                .into_iter()
                .flatten()
            {
                if let Lookup::Ambiguous(first, second) =
                    find_declared(variables().map(String::as_str), param)
                    && let Some(error) = refuse_inside(
                        instance,
                        element,
                        &ports,
                        &format!("@{instance}[{param}]"),
                        Asked::Quantity,
                        Err(names_both(first, second)),
                    )
                {
                    return Err(error);
                }
            }
            for pattern in requests.parameter_patterns_of(instance) {
                let pattern = pattern.to_ascii_lowercase();
                for variable in variables() {
                    if hierarchy_pattern_matches(&pattern, &variable.to_ascii_lowercase()) {
                        read(&mut reads, variable);
                    }
                }
            }
            for (name, asked, written) in requests.inner_of(instance) {
                let found = resolve_inside(&ports, name, *asked);
                if *asked == Asked::Current
                    && let Ok(Some(Inside::Port(port))) = &found
                {
                    metered[*port] = true;
                }
                if let Some(error) =
                    refuse_inside(instance, element, &ports, written, *asked, found)
                {
                    return Err(error);
                }
            }
        } else {
            for (name, asked, written) in requests.inner_of(instance) {
                match asked {
                    Asked::Current => {
                        let Some(port) = ports.ports.iter().position(|port| {
                            port.name.eq_ignore_ascii_case(name)
                                || std::iter::once(&port.label)
                                    .chain(&port.aliases)
                                    .any(|label| label.eq_ignore_ascii_case(name))
                        }) else {
                            return Err(SimulationError::Netlist(format!(
                                "`{written}` names no port of the {subject} '{instance}' of \
                                 '{module}'; its port currents are {}.",
                                listed(
                                    &ports
                                        .ports
                                        .iter()
                                        .map(|port| format!("{instance}:{}", port.name))
                                        .collect::<Vec<_>>()
                                )
                            )));
                        };
                        metered[port] = true;
                    }
                    Asked::Node | Asked::Quantity => materialized.pending_nodes.push((
                        instance.to_owned(),
                        name.clone(),
                        written.clone(),
                    )),
                }
            }
        }
        if !reads.is_empty() || !branch_reads.is_empty() {
            // An alias of a variable the deck also names exactly would
            // publish the same name twice.
            aliases.retain(|(written, _)| !reads.contains(written));
            materialized
                .variable_reads
                .push(crate::circuit::VerilogAVariableReads {
                    instance: instance.to_owned(),
                    variables: reads,
                    branches: branch_reads,
                    aliases,
                    values: Vec::new(),
                    #[cfg(feature = "veriloga")]
                    places: None,
                });
        }
        let instance_current =
            ports.ports.len() <= 2 && requests.selects_instance_current(instance);
        for (position, port) in ports.ports.iter().enumerate() {
            let primary = instance_current && position == 0;
            if !primary
                && !metered[position]
                && !std::iter::once(&port.label)
                    .chain(&port.aliases)
                    .filter(|label| !ports.variable_takes(label))
                    .any(|label| requests.selects_terminal(instance, label))
            {
                continue;
            }
            if let Some(other) = ports
                .ports
                .iter()
                .find(|other| other.label == port.label && other.name != port.name)
            {
                return Err(refusal(
                    instance,
                    module,
                    format!(
                        "`@{instance}[{}]` names two terminals of the {subject} \
                         '{instance}' of '{module}', '{}' and '{}', whose names differ only \
                         in case.",
                        port.label, port.name, other.name
                    ),
                ));
            }
            if port.width != 1 {
                return Err(refusal(
                    instance,
                    module,
                    format!(
                        "`@{instance}[{}]` names the {}-bit discrete port '{}' of the \
                         {subject} '{instance}' of '{module}'; a terminal current is \
                         reported for a scalar port only.",
                        port.label, port.width, port.name
                    ),
                ));
            }
            let Some(node) = port.node else {
                return Err(refusal(
                    instance,
                    module,
                    format!(
                        "`@{instance}[{}]` names the port '{}' of the {subject} \
                         '{instance}' of '{module}', which the card leaves unconnected.",
                        port.label, port.name
                    ),
                ));
            };
            // The port's own name reads its current too, as Spectre's
            // `X1:d` does. A label a module variable takes reads the
            // variable, so the meter does not publish under it.
            let mut aliases: Vec<String> = port
                .aliases
                .iter()
                .filter(|alias| !ports.variable_takes(alias))
                .cloned()
                .collect();
            if !port.name.eq_ignore_ascii_case(&port.label) && !ports.variable_takes(&port.name) {
                aliases.push(port.name.to_ascii_lowercase());
            }
            let label = if ports.variable_takes(&port.label) {
                String::new()
            } else {
                port.label.clone()
            };
            planned.push(Planned {
                element: index,
                node,
                power: power && !port.discrete,
                port: port.name.clone(),
                label,
                aliases,
                instance_current: primary,
                discrete: port.discrete,
            });
        }
    }
    if planned.is_empty() {
        return Ok(materialized);
    }
    ResourceLimitError::ensure(
        ResourceKind::FlattenedElements,
        elements.len().saturating_add(planned.len()),
        max_elements,
    )?;
    let mut nodes = elements
        .iter()
        .flat_map(|element| element.nodes.iter())
        .map(|node| node.to_ascii_uppercase())
        .collect::<HashSet<_>>();
    for plan in planned {
        let instance = elements[plan.element].name.clone();
        // Spectre's name for the port's current, `X1:d`, is the meter's.
        let source = format!("{instance}:{}", plan.port);
        let private = format!("{source}#meter");
        if !known_device_names.insert(source.to_ascii_uppercase())
            || !nodes.insert(private.to_ascii_uppercase())
        {
            return Err(SimulationError::Circuit(format!(
                "the current meter for terminal '{}' of the Verilog-A instance '{instance}' \
                 cannot be named '{source}': the deck already uses that name",
                plan.port
            )));
        }
        let external = std::mem::replace(
            &mut elements[plan.element].nodes[plan.node],
            private.clone(),
        );
        elements.push(Element {
            name: source.clone(),
            kind: ElementKind::VoltageSource(SourceSpec::Dc(0.0)),
            nodes: vec![external.clone(), private.clone()],
            provenance: Default::default(),
        });
        materialized
            .meters
            .push(crate::circuit::VerilogATerminalMeter {
                instance,
                label: plan.label,
                aliases: plan.aliases,
                instance_current: plan.instance_current,
                discrete: plan.discrete,
                power: plan.power,
                source,
                private_node: private,
                external_node: external,
                branch: 0,
            });
    }
    Ok(materialized)
}

/// Register the meters on the built circuit: their private nodes carry no
/// shunt and never become the reference, and each meter learns the branch
/// its current is solved in.
pub(super) fn resolve(
    circuit: &mut CircuitData,
    materialized: Materialized,
) -> Result<(), SimulationError> {
    let Materialized {
        mut meters,
        variable_reads,
        pending_nodes,
    } = materialized;
    for (instance, name, written) in pending_nodes {
        let node = format!("{instance}.{name}");
        if circuit.get_node_by_name(&node).is_none()
            && circuit
                .get_node_by_name(&format!("{instance}:{name}"))
                .is_none()
        {
            return Err(SimulationError::Netlist(format!(
                "`{written}` names no node of the Verilog-A instance '{instance}'."
            )));
        }
    }
    circuit.place_veriloga_variable_reads(variable_reads);
    for meter in &mut meters {
        let position = circuit
            .voltage_sources
            .names
            .iter()
            .position(|name| *name == meter.source)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "the current meter '{}' of the Verilog-A instance '{}' was not built",
                    meter.source, meter.instance
                ))
            })?;
        meter.branch = circuit.voltage_sources.branch_indices[position];
        if let (Some(private), Some(external)) = (
            circuit.get_node_by_name(&meter.private_node),
            circuit.get_node_by_name(&meter.external_node).or(Some(0)),
        ) {
            circuit.terminal_probe_nodes.insert(private, external);
        }
        circuit
            .terminal_probe_source_names
            .insert(meter.source.to_ascii_uppercase());
        // The meter's node is the build's, not the module's or the deck's:
        // no output lists it.
        circuit.veriloga_instance_unknowns.push((
            meter.private_node.clone(),
            crate::solver::InstanceUnknown::Private,
        ));
    }
    circuit.veriloga_terminal_labels = meters
        .iter()
        .enumerate()
        .flat_map(|(index, meter)| meter.label_branches().map(move |name| (index, name)))
        .collect();
    circuit.veriloga_terminal_meters = meters;
    Ok(())
}
