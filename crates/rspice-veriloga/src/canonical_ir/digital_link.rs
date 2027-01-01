//! Link immutable instance plans into one digital scheduling and resolution domain.
//!
//! Whole-port net connections collapse. Variable ports retain their storage
//! and get a directional assignment at the boundary. Local CFG value and
//! block IDs remain local to their process. Signals, drivers, processes, probes
//! and source-file identities are relocated before the combined plan is sealed.

use std::collections::{BTreeMap, BTreeSet};

use smol_str::SmolStr;

use super::cfg::DigitalDisableTarget;
use super::digital::*;
use super::ids::{DigitalAnalogProbeId, DigitalProcessId, DigitalSignalId};
use super::{
    CfgFunction, CfgTerminator, CfgValueKind, CfgValueType, CompilerPhase, DigitalWait,
    IrDiagnostic, SourceSpanRef, SsaBuilder,
};
use crate::PipelineControl;

type LinkResult<T> = Result<T, Vec<IrDiagnostic>>;

/// Direction of a resolved instance port at the linking boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalLinkDirection {
    Input,
    Output,
    Inout,
}

/// A port's resolved signal identity; a port alias need not match a signal name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalLinkPort {
    pub name: String,
    pub signal: DigitalSignalId,
    pub direction: DigitalLinkDirection,
}

/// One elaborated instance. Its plan and port declarations stay immutable.
pub struct DigitalLinkInstance<'a> {
    pub name: &'a str,
    pub plan: &'a CanonicalDigitalPlan,
    pub ports: &'a [DigitalLinkPort],
}

/// A whole-port connection to a named resolved net. Endpoints are instance/port
/// pairs. All endpoints must have the same value domain and width; their packed
/// index ranges may differ. Partial-port and width-converting connections need
/// explicit elaborated adapters before this linking stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalLinkNet {
    pub name: String,
    pub ports: Vec<(String, String)>,
}

/// Local-to-design identities for an instance's analog adapter and debugger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalLinkedInstance {
    pub name: String,
    pub signals: Vec<DigitalSignalId>,
    pub processes: Vec<DigitalProcessId>,
    pub drivers: BTreeMap<DigitalDriverId, DigitalDriverId>,
    pub connection_processes: Vec<DigitalProcessId>,
    pub analog_probes: Vec<DigitalAnalogProbeId>,
    /// Original file ID to design file ID; byte spans retain their source offsets.
    pub source_files: BTreeMap<u32, u32>,
}

/// A sealed plan plus names and ownership needed by circuit integration.
pub struct LinkedDigitalPlan {
    pub plan: CanonicalDigitalPlan,
    /// Includes collapsed instance-local names and every authored net alias.
    pub signal_names: BTreeMap<String, DigitalSignalId>,
    /// Sorted by instance name, matching deterministic process allocation.
    pub instances: Vec<DigitalLinkedInstance>,
}

fn error(detail: impl Into<String>) -> Vec<IrDiagnostic> {
    vec![IrDiagnostic::global_error(CompilerPhase::Artifact, detail)]
}

fn index(value: usize, entity: &str) -> LinkResult<u32> {
    u32::try_from(value).map_err(|_| error(format!("linked digital {entity} count exceeds u32")))
}

fn check_cancel(control: &dyn PipelineControl) -> LinkResult<()> {
    if control.is_cancelled() {
        Err(error("digital linking cancelled"))
    } else {
        Ok(())
    }
}

fn root(parents: &mut [usize], mut node: usize) -> usize {
    let mut result = node;
    while parents[result] != result {
        result = parents[result];
    }
    while parents[node] != node {
        let next = parents[node];
        parents[node] = result;
        node = next;
    }
    result
}

fn join(parents: &mut [usize], left: usize, right: usize) {
    let left = root(parents, left);
    let right = root(parents, right);
    parents[left.max(right)] = left.min(right);
}

struct Layout<'a> {
    instance: &'a DigitalLinkInstance<'a>,
    first_signal: usize,
    port_names: BTreeMap<&'a str, (usize, DigitalLinkDirection)>,
    map: DigitalLinkedInstance,
    /// Where this instance's system call sites, scopes and observers start in
    /// the linked plan's tables.
    tables: TableOffsets,
    /// The linked plan's entry for each resolution function this instance
    /// holds, by the position the instance holds it at. Not an offset like
    /// the tables above: instances share an entry for the same function.
    resolvers: Vec<u32>,
}

#[derive(Clone, Copy, Default)]
struct TableOffsets {
    sites: u32,
    scopes: u32,
    observers: u32,
    overrides: u32,
    aliases: u32,
}

/// An instance scope's path with its root renamed to the instance: each
/// linked instance is a root of the design, named by its instance path (design
/// P2 section 4.9).
fn instance_scope_path(instance: &str, path: &str) -> SmolStr {
    match path.split_once('.') {
        Some((_, rest)) => format!("{instance}.{rest}").into(),
        None => instance.into(),
    }
}

/// Link independently elaborated plans without recompiling source or executing
/// any process. Allocation order is stable under reordering the instance/net
/// input slices. Process-local module scales are preserved; runtime delay
/// conversion uses the finest precision of the linked design.
pub fn link_digital_plans(
    instances: &[DigitalLinkInstance<'_>],
    nets: &[DigitalLinkNet],
    control: &dyn PipelineControl,
) -> LinkResult<LinkedDigitalPlan> {
    check_cancel(control)?;
    if instances.is_empty() {
        return Err(error("a linked digital design needs an instance"));
    }
    let mut instances: Vec<_> = instances.iter().collect();
    instances.sort_by_key(|instance| instance.name);
    let mut slots = Vec::new();
    let mut layouts = Vec::new();
    let mut source_count = 0usize;
    let mut tables = TableOffsets::default();
    // One entry per resolution function, not per instance that uses one. Two
    // instances of modules that share a package nettype resolve through the
    // same function, and a net of one tied to a port of the other is a single
    // net -- which holds only while both sides name the same entry, since a
    // net carries its resolution in its kind and a tie compares kinds. Keyed
    // by the name the function is known by, which carries the package or
    // module it was declared in, so two functions of the same short name in
    // different scopes stay apart.
    let mut resolver_ids: BTreeMap<SmolStr, u32> = BTreeMap::new();
    let mut plan = CanonicalDigitalPlan {
        timing: instances[0].plan.timing,
        ..Default::default()
    };
    for instance in instances {
        check_cancel(control)?;
        if instance.name.is_empty()
            || layouts
                .last()
                .is_some_and(|previous: &Layout<'_>| previous.instance.name == instance.name)
        {
            return Err(error(format!(
                "duplicate or empty digital instance name '{}'",
                instance.name
            )));
        }
        instance.plan.validate().map_err(|diagnostics| {
            error(format!(
                "digital instance '{}': {}",
                instance.name,
                diagnostics
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        })?;
        plan.timing.precision_exponent = plan
            .timing
            .precision_exponent
            .min(instance.plan.timing.precision_exponent);
        for parameter in &instance.plan.elaboration_parameters {
            let mut parameter = parameter.clone();
            parameter.name = format!("{}.{}", instance.name, parameter.name).into();
            for alias in &mut parameter.aliases {
                *alias = format!("{}.{}", instance.name, alias).into();
            }
            parameter.is_public = false;
            plan.elaboration_parameters.push(parameter);
        }
        let mut files = BTreeSet::new();
        for span in instance
            .plan
            .signals
            .iter()
            .map(|item| item.span)
            .chain(instance.plan.processes.iter().map(|item| item.span))
            .chain(instance.plan.drivers.iter().map(|item| item.span))
            .chain(instance.plan.bit_aliases.iter().map(|item| item.span))
            .chain(instance.plan.real_aliases.iter().map(|item| item.span))
            .chain(instance.plan.analog_probes.iter().map(|item| item.span))
            .chain(instance.plan.system_calls.iter().map(|item| item.span))
            .chain(
                instance
                    .plan
                    .elaboration_messages
                    .iter()
                    .map(|item| item.span),
            )
            .chain(instance.plan.routines.iter().map(|item| item.span))
            // A resolution function has spans of its own, in the file that
            // declares it -- which can be a file nothing else of the design
            // is written in, a package of a real-number-modelling library
            // being the ordinary case.
            .chain(instance.plan.real_resolvers.iter().flat_map(|item| {
                std::iter::once(item.span).chain(item.routines.iter().map(|routine| routine.span))
            }))
            .chain(
                instance
                    .plan
                    .delays
                    .expressions
                    .iter()
                    .map(|site| site.evaluator.span),
            )
            .chain(instance.plan.overrides.iter().flat_map(|item| {
                std::iter::once(item.span)
                    .chain(item.value.as_ref().map(|value| value.evaluator.span))
            }))
        {
            files.insert(span.source_file_id);
        }
        let mut source_files = BTreeMap::new();
        for file in files {
            source_files.insert(file, index(source_count, "source file")?);
            source_count += 1;
        }
        let mut resolver_map = Vec::with_capacity(instance.plan.real_resolvers.len());
        for resolver in &instance.plan.real_resolvers {
            // A function a package declares carries the package in its name,
            // and two instances that use the same package nettype hold the
            // one function. A function a module declares is that module's
            // own and its name carries no scope, so two instances that each
            // declare a `res` hold two functions and are kept apart here.
            let key: SmolStr = if resolver.name.contains("::") {
                resolver.name.clone()
            } else {
                format!("{}::{}", instance.name, resolver.name).into()
            };
            let next = index(resolver_ids.len(), "real nettype resolution function")?;
            resolver_map.push(*resolver_ids.entry(key).or_insert(next));
        }
        let first_signal = slots.len();
        for (offset, signal) in instance.plan.signals.iter().enumerate() {
            if offset & 1023 == 0 {
                check_cancel(control)?;
            }
            index(slots.len(), "signal")?;
            let mut signal = signal.clone();
            signal.name = format!("{}.{}", instance.name, signal.name).into();
            signal.span.source_file_id = source_files[&signal.span.source_file_id];
            // A net of a real nettype carries the identity of its resolution
            // function, which moves with this instance's entries.
            if let DigitalSignalKind::Real(DigitalRealResolution::Function(resolver))
            | DigitalSignalKind::ResolvedIntegral { resolver, .. } = &mut signal.kind
            {
                let Some(&id) = resolver_map.get(resolver.index()) else {
                    return Err(error(format!(
                        "digital instance '{}': net '{}' resolves through a function \
                         its own plan does not hold",
                        instance.name, signal.name
                    )));
                };
                *resolver = DigitalRealResolverId(id);
            }
            slots.push(signal);
        }
        let mut port_names = BTreeMap::new();
        for port in instance.ports {
            if port.name.is_empty()
                || instance
                    .plan
                    .signal(port.signal)
                    .is_none_or(|signal| signal.local.is_some())
            {
                return Err(error(format!(
                    "digital instance '{}' has invalid port '{}'",
                    instance.name, port.name
                )));
            }
            let binding = (first_signal + usize::from(port.signal), port.direction);
            if port_names.insert(port.name.as_str(), binding).is_some() {
                return Err(error(format!(
                    "digital instance '{}' repeats port '{}'",
                    instance.name, port.name
                )));
            }
        }
        let instance_tables = tables;
        tables.sites = tables
            .sites
            .checked_add(index(instance.plan.system_calls.len(), "system call")?)
            .ok_or_else(|| error("linked system call count exceeds u32"))?;
        tables.scopes = tables
            .scopes
            .checked_add(index(instance.plan.scopes.len(), "scope")?)
            .ok_or_else(|| error("linked scope count exceeds u32"))?;
        tables.observers = tables
            .observers
            .checked_add(index(instance.plan.observers.len(), "observer")?)
            .ok_or_else(|| error("linked observer count exceeds u32"))?;
        tables.overrides = tables
            .overrides
            .checked_add(index(instance.plan.overrides.len(), "override")?)
            .ok_or_else(|| error("linked override count exceeds u32"))?;
        tables.aliases = tables
            .aliases
            .checked_add(index(instance.plan.signal_aliases.len(), "port alias")?)
            .ok_or_else(|| error("linked port alias count exceeds u32"))?;
        layouts.push(Layout {
            tables: instance_tables,
            resolvers: resolver_map,
            instance,
            first_signal,
            port_names,
            map: DigitalLinkedInstance {
                name: instance.name.into(),
                signals: Vec::new(),
                processes: Vec::new(),
                drivers: BTreeMap::new(),
                connection_processes: Vec::new(),
                analog_probes: Vec::new(),
                source_files,
            },
        });
    }
    let original_signals = slots.len();
    let instance_names: BTreeMap<_, _> = layouts
        .iter()
        .enumerate()
        .map(|(i, layout)| (layout.instance.name, i))
        .collect();
    let mut parents: Vec<_> = (0..slots.len()).collect();
    let mut nets: Vec<_> = nets.iter().collect();
    nets.sort_by_key(|net| &net.name);
    let mut previous_net: Option<&str> = None;
    // source slot, destination slot, owning instance. Variable ports cross
    // through a copy process; net ports join the common resolved signal.
    let mut copies = BTreeSet::new();
    for net in nets {
        check_cancel(control)?;
        if net.name.is_empty() || previous_net == Some(net.name.as_str()) || net.ports.is_empty() {
            return Err(error(format!(
                "digital net '{}' needs a unique nonempty name and at least one port",
                net.name
            )));
        }
        previous_net = Some(&net.name);
        let mut endpoints = BTreeMap::new();
        for (offset, (instance_name, port_name)) in net.ports.iter().enumerate() {
            if offset & 1023 == 0 {
                check_cancel(control)?;
            }
            let &owner = instance_names.get(instance_name.as_str()).ok_or_else(|| {
                error(format!(
                    "digital net '{}' names unknown instance '{instance_name}'",
                    net.name
                ))
            })?;
            let layout = &layouts[owner];
            let &(slot, direction) = layout.port_names.get(port_name.as_str()).ok_or_else(|| error(format!(
                "digital net '{}' names unknown discrete port '{instance_name}.{port_name}'", net.name)))?;
            if slots[slot].nettype && !slots[slot].kind.is_real() {
                return Err(error(format!(
                    "digital link `{}` cannot merge user-defined net `{}` across compilation units. Use an ordinary port with an explicit assignment",
                    net.name, slots[slot].name
                )));
            }
            if endpoints
                .insert((owner, slot), direction)
                .is_some_and(|previous| previous != direction)
            {
                return Err(error(format!(
                    "digital port aliases on '{}' disagree about direction",
                    slots[slot].name
                )));
            }
        }
        let (&(_, first), _) = endpoints.first_key_value().unwrap();
        let mut signal = slots[first].clone();
        signal.name = net.name.clone().into();
        signal.procedurally_assignable = false;
        signal.input_variable = false;
        if signal.kind.is_two_state() {
            signal.kind = DigitalSignalKind::FourState;
        }
        // The resolved net of an `integer` variable port is a net, not an
        // integer variable: its connection process copies the variable's
        // signed [31:0] value onto it.
        signal.integer = false;
        // A variable port retains its initializer on its own storage. Its
        // connection process drives this resolved net after initialization.
        signal.initial_value = None;
        let net_slot = slots.len();
        index(net_slot, "signal")?;
        slots.push(signal);
        parents.push(net_slot);
        for ((owner, slot), direction) in endpoints {
            if (slots[slot].kind != slots[net_slot].kind
                && !(slots[slot].kind.is_two_state()
                    && slots[net_slot].kind == DigitalSignalKind::FourState))
                || slots[slot].width != slots[net_slot].width
            {
                return Err(error(format!(
                    "digital net '{}' has incompatible domain, resolution or width at '{}'",
                    net.name, slots[slot].name
                )));
            }
            if slots[slot].procedurally_assignable {
                if slots[slot].input_variable && direction == DigitalLinkDirection::Input {
                    copies.insert((net_slot, slot, owner));
                    continue;
                }
                let kind = match direction {
                    DigitalLinkDirection::Output if slots[slot].input_variable => {
                        return Err(error(format!(
                            "input variable '{}' cannot drive a digital net",
                            slots[slot].name
                        )));
                    }
                    DigitalLinkDirection::Output => {
                        copies.insert((slot, net_slot, owner));
                        continue;
                    }
                    DigitalLinkDirection::Input => "input",
                    DigitalLinkDirection::Inout => "bidirectional",
                };
                return Err(error(format!(
                    "{kind} digital port '{}' must be a net",
                    slots[slot].name
                )));
            } else {
                join(&mut parents, slot, net_slot);
            }
        }
    }
    // A hierarchical name into another top-level module (IEEE 1364-2005
    // section 12.5) is storage of the referring root that stands for the
    // named root's own signal: the two are one signal of the design.
    let mut stand_ins = BTreeSet::new();
    for layout in &layouts {
        for external in &layout.instance.plan.external_signals {
            let target = instance_names
                .get(external.root.as_str())
                .map(|&owner| &layouts[owner])
                .ok_or_else(|| {
                    error(format!(
                        "digital instance '{}' names top-level module '{}', which is not part \
                         of this design",
                        layout.instance.name, external.root
                    ))
                })?;
            let held = target
                .instance
                .plan
                .signals
                .iter()
                .position(|signal| signal.name == external.name)
                .ok_or_else(|| {
                    error(format!(
                        "digital instance '{}' names '{}.{}', which that module does not declare",
                        layout.instance.name, external.root, external.name
                    ))
                })?;
            let stand_in = layout.first_signal + usize::from(external.signal);
            let held = target.first_signal + held;
            if slots[stand_in].kind != slots[held].kind
                || slots[stand_in].width != slots[held].width
            {
                return Err(error(format!(
                    "digital instance '{}' declares '{}.{}' with another type than that module",
                    layout.instance.name, external.root, external.name
                )));
            }
            join(&mut parents, stand_in, held);
            stand_ins.insert(stand_in);
        }
    }
    // Every import of one package object aliases the same storage. A
    // linked top may have compiled its own copy before the other roots
    // were known. Join every cell, verifying shape before relocation.
    let mut package_slots = BTreeMap::new();
    let mut duplicate_arrays = BTreeSet::new();
    for layout in &layouts {
        let source = layout.instance.plan;
        if source.package_variables.is_empty() {
            continue;
        }
        let arrays: BTreeMap<_, _> = source.arrays.iter().map(|a| (a.storage.base, a)).collect();
        for object in &source.package_variables {
            let slot = layout.first_signal + usize::from(object.signal);
            let bounds = arrays
                .get(&object.signal)
                .map(|a| (a.declared_dimensions(), a.storage.len));
            let init = object.initializer.is_some();
            let Some(&(first, shape, initialized)) = package_slots.get(&object.name) else {
                package_slots.insert(&object.name, (slot, bounds, init));
                continue;
            };
            let conflict = || {
                error(format!(
                    "linked declarations of package variable `{}` disagree",
                    object.name
                ))
            };
            if shape != bounds || initialized != init {
                return Err(conflict());
            }
            if bounds.is_some() {
                duplicate_arrays.insert(slot);
            }
            for index in 0..bounds.map_or(1, |(_, n)| n as usize) {
                let a = &slots[first + index];
                let b = &slots[slot + index];
                if a.kind != b.kind
                    || a.width != b.width
                    || a.bounds != b.bounds
                    || a.signed != b.signed
                    || a.integer != b.integer
                    || a.initial_value != b.initial_value
                {
                    return Err(conflict());
                }
                join(&mut parents, first + index, slot + index);
            }
        }
    }
    let roots: Vec<_> = (0..slots.len())
        .map(|slot| root(&mut parents, slot))
        .collect();
    let mut representatives = BTreeMap::new();
    for (slot, &root) in roots.iter().enumerate() {
        let chosen = representatives.entry(root).or_insert(slot);
        // Prefer the first explicitly named net to an internal port name,
        // and a signal to the storage that stands for it.
        if (*chosen < original_signals && slot >= original_signals)
            || (stand_ins.contains(chosen) && !stand_ins.contains(&slot) && slot < original_signals)
        {
            *chosen = slot;
        }
    }
    let mut root_ids = BTreeMap::new();
    for (&root, &representative) in &representatives {
        let id = DigitalSignalId::new(index(plan.signals.len(), "signal")?);
        let mut signal = slots[representative].clone();
        signal.id = id;
        // Normalize storage indices while retaining each process's original
        // read-select bounds. Write targets are translated below.
        signal.bounds = (signal.width > 1).then(|| (i64::from(signal.width) - 1, 0));
        plan.signals.push(signal);
        root_ids.insert(root, id);
    }
    let relocation: Vec<_> = roots.iter().map(|root| root_ids[root]).collect();
    let mut signal_names = BTreeMap::new();
    for (slot, signal) in slots.iter().enumerate() {
        let id = relocation[slot];
        if signal_names
            .insert(signal.name.to_string(), id)
            .is_some_and(|previous| previous != id)
        {
            return Err(error(format!(
                "linked digital name '{}' identifies different signals",
                signal.name
            )));
        }
    }
    let routine_maps = routine_maps(&layouts, &instance_names)?;
    let mut package_initializers = BTreeMap::new();
    let mut has_shared_startup = false;
    let mut driver_counts = vec![0u32; plan.signals.len()];
    for (layout, routines) in layouts.iter_mut().zip(&routine_maps) {
        check_cancel(control)?;
        let source = layout.instance.plan;
        layout.map.signals =
            relocation[layout.first_signal..layout.first_signal + source.signals.len()].to_vec();
        for array in &source.arrays {
            if duplicate_arrays.contains(&(layout.first_signal + usize::from(array.storage.base))) {
                continue;
            }
            let mut array = array.clone();
            array.name = format!("{}.{}", layout.instance.name, array.name).into();
            relocate_array(&mut array.storage, &layout.map)?;
            plan.arrays.push(array);
        }
        for probe in &source.analog_probes {
            let id = DigitalAnalogProbeId::new(index(plan.analog_probes.len(), "analog probe")?);
            let mut probe = probe.clone();
            probe.id = id;
            probe.event_signal = probe
                .event_signal
                .map(|signal| layout.map.signals[usize::from(signal)]);
            match &mut probe.target {
                super::digital::DigitalAnalogProbeTarget::Nodes { positive, negative } => {
                    *positive = qualify_probe_node(layout.instance.name, positive).into();
                    *negative = negative
                        .as_ref()
                        .map(|node| qualify_probe_node(layout.instance.name, node).into());
                }
                super::digital::DigitalAnalogProbeTarget::Branch { name }
                | super::digital::DigitalAnalogProbeTarget::Variable { name } => {
                    *name = format!("{}.{name}", layout.instance.name).into();
                }
                // Absolute from the deck root, so no instance prefixes it.
                super::digital::DigitalAnalogProbeTarget::External { .. } => {}
            }
            relocate_span(&mut probe.span, &layout.map);
            layout.map.analog_probes.push(id);
            plan.analog_probes.push(probe);
        }
        for alias in &source.bit_aliases {
            let mut alias = alias.clone();
            alias.left.signal = layout.map.signals[usize::from(alias.left.signal)];
            alias.right.signal = layout.map.signals[usize::from(alias.right.signal)];
            relocate_span(&mut alias.span, &layout.map);
            plan.bit_aliases.push(alias);
        }
        for alias in &source.real_aliases {
            let mut alias = alias.clone();
            alias.left = layout.map.signals[usize::from(alias.left)];
            alias.right = layout.map.signals[usize::from(alias.right)];
            relocate_span(&mut alias.span, &layout.map);
            plan.real_aliases.push(alias);
        }
        for alias in &source.signal_aliases {
            plan.signal_aliases
                .push(super::digital::DigitalSignalAlias {
                    signal: layout.map.signals[usize::from(alias.signal)],
                    name: format!("{}.{}", layout.instance.name, alias.name).into(),
                });
        }
        for update in &source.driver_updates {
            plan.driver_updates
                .push(super::digital::DigitalDriverUpdate {
                    port: layout.map.signals[usize::from(update.port)],
                    counter: layout.map.signals[usize::from(update.counter)],
                });
        }
        for observer in &source.absdelta {
            let mut observer = observer.clone();
            observer.signal = layout.map.signals[usize::from(observer.signal)];
            observer.operands = observer
                .operands
                .map(|probe| layout.map.analog_probes[usize::from(probe)]);
            for (probe, _) in &mut observer.enable_bounds {
                *probe = layout.map.analog_probes[usize::from(*probe)];
            }
            relocate_span(&mut observer.span, &layout.map);
            plan.absdelta.push(observer);
        }
        let mut reused = BTreeMap::new();
        for variable in &source.package_variables {
            if let Some(id) = variable.initializer
                && let Some(&existing) = package_initializers.get(&variable.name)
            {
                reused.insert(id, existing);
                has_shared_startup = true;
            }
        }
        let first_process = plan.processes.len();
        let mut next = first_process;
        for process in &source.processes {
            if let Some(&existing) = reused.get(&process.id) {
                layout.map.processes.push(existing);
            } else {
                layout
                    .map
                    .processes
                    .push(DigitalProcessId::new(index(next, "process")?));
                next = next
                    .checked_add(1)
                    .ok_or_else(|| error("linked process count overflow"))?;
            }
        }
        for variable in &source.package_variables {
            let slot = layout.first_signal + usize::from(variable.signal);
            if package_slots[&variable.name].0 != slot {
                continue;
            }
            let mut binding = variable.clone();
            binding.signal = layout.map.signals[usize::from(binding.signal)];
            if let Some(id) = binding.initializer {
                let linked = layout.map.processes[usize::from(id)];
                package_initializers.insert(binding.name.clone(), linked);
                binding.initializer = Some(linked);
            }
            plan.package_variables.push(binding);
        }
        for source_signal in &source.signals {
            if let Some(local) = &source_signal.local {
                let signal = layout.map.signals[usize::from(source_signal.id)];
                let mut local = local.clone();
                local.process = layout.map.processes[usize::from(local.process)];
                plan.signals[usize::from(signal)].local = Some(local);
            }
        }
        let mut drivers = BTreeMap::new();
        for driver in &source.drivers {
            let mut linked = driver.clone();
            relocate_target(&mut linked.target, source, &layout.map);
            linked.id = allocate_driver(linked.target.signal, &mut driver_counts)?;
            linked.process = layout.map.processes[usize::from(driver.process)];
            relocate_span(&mut linked.span, &layout.map);
            drivers.insert(driver.id, linked.id);
            plan.drivers.push(linked);
        }
        for net in &source.strength.nets {
            plan.strength.nets.push(super::digital::DigitalTypedNet {
                signal: layout.map.signals[usize::from(net.signal)],
                net_type: net.net_type,
            });
        }
        for driver in &source.strength.drivers {
            plan.strength
                .drivers
                .push(super::digital::DigitalDriverStrength {
                    driver: drivers[&driver.driver],
                    strength: driver.strength,
                });
        }
        for gate in &source.strength.gates {
            let mut linked = gate.clone();
            linked.driver = drivers[&gate.driver];
            if let Some(target) = &mut linked.source {
                relocate_target(target, source, &layout.map);
            }
            plan.strength.gates.push(linked);
        }
        let delay_base = index(plan.delays.expressions.len(), "delay expression")?;
        for expression in &source.delays.expressions {
            check_cancel(control)?;
            let mut expression = expression.clone();
            let evaluator = &mut expression.evaluator;
            relocate_span(&mut evaluator.span, &layout.map);
            relocate_function(
                &mut evaluator.function,
                source,
                &layout.map,
                &drivers,
                (layout.tables, routines),
                control,
            )?;
            plan.delays.expressions.push(expression);
        }
        let relocate_delay = |mut delay: super::digital::DigitalTransitionDelay| {
            delay.expression = delay.expression.map(|index| delay_base + index);
            delay
        };
        for delayed in &source.delays.drivers {
            plan.delays
                .drivers
                .push(super::digital::DigitalDriverDelay {
                    driver: drivers[&delayed.driver],
                    delay: relocate_delay(delayed.delay),
                });
        }
        for delayed in &source.delays.nets {
            plan.delays.nets.push(super::digital::DigitalNetDelay {
                signal: layout.map.signals[usize::from(delayed.signal)],
                delay: relocate_delay(delayed.delay),
            });
        }
        for site in &source.delays.sites {
            use super::digital::DigitalTimingTarget;
            let mut site = site.clone();
            site.scope.0 += layout.tables.scopes;
            match &mut site.target {
                DigitalTimingTarget::Output { signal, .. } => {
                    *signal = layout.map.signals[usize::from(*signal)];
                }
                DigitalTimingTarget::Port { index: path, .. }
                | DigitalTimingTarget::Path { index: path, .. } => {
                    *path = index(*path as usize + plan.delays.paths.len(), "module path")?;
                }
                DigitalTimingTarget::Check { index: check, .. } => {
                    *check = index(*check as usize + plan.delays.checks.len(), "timing check")?;
                }
            }
            plan.delays.sites.push(site);
        }
        for path in &source.delays.paths {
            let signal = |id: DigitalSignalId| layout.map.signals[usize::from(id)];
            plan.delays.paths.push(super::digital::DigitalModulePath {
                source: signal(path.source),
                destination: signal(path.destination),
                condition: path.condition.map(signal),
                ..*path
            });
        }
        for check in &source.delays.checks {
            let signal = |id: DigitalSignalId| layout.map.signals[usize::from(id)];
            let condition = |condition: Option<super::digital::DigitalCheckCondition>| {
                condition.map(|condition| super::digital::DigitalCheckCondition {
                    signal: signal(condition.signal),
                    ..condition
                })
            };
            let event =
                |event: &super::digital::DigitalCheckEvent| super::digital::DigitalCheckEvent {
                    signal: signal(event.signal),
                    condition: condition(event.condition),
                    ..*event
                };
            plan.delays.checks.push(super::digital::DigitalTimingCheck {
                reference: event(&check.reference),
                data: check.data.as_ref().map(event),
                timestamp_condition: condition(check.timestamp_condition),
                timecheck_condition: condition(check.timecheck_condition),
                notifier: check.notifier.map(signal),
                ..check.clone()
            });
        }
        // A resolution function reaches nothing of the design: its body runs
        // against the values of a net's drivers and its own variables, so
        // only the files its spans name move with it. An instance that names
        // a function an earlier one already linked adds no entry of its own:
        // they share the one the signal kinds copied above were pointed at.
        for (held, resolver) in source.real_resolvers.iter().enumerate() {
            let id = DigitalRealResolverId(layout.resolvers[held]);
            if resolver_linked(&plan, id) {
                continue;
            }
            let mut resolver = resolver.clone();
            resolver.id = id;
            relocate_span(&mut resolver.span, &layout.map);
            for routine in &mut resolver.routines {
                relocate_span(&mut routine.span, &layout.map);
            }
            plan.real_resolvers.push(resolver);
        }
        for process in &source.processes {
            check_cancel(control)?;
            if usize::from(layout.map.processes[usize::from(process.id)]) < first_process {
                continue;
            }
            let mut process = process.clone();
            process.id = layout.map.processes[usize::from(process.id)];
            relocate_span(&mut process.span, &layout.map);
            if let Some(sensitivity) = &mut process.static_sensitivity {
                relocate_terms(&mut sensitivity.terms, &layout.map);
            }
            relocate_function(
                &mut process.function,
                source,
                &layout.map,
                &drivers,
                (layout.tables, routines),
                control,
            )?;
            plan.processes.push(process);
        }
        for routine in &source.routines {
            check_cancel(control)?;
            if source
                .external_routines
                .iter()
                .any(|external| external.routine == routine.id)
            {
                continue;
            }
            let mut routine = routine.clone();
            routine.id = routines[routine.id.index()];
            routine.scope = DigitalScopeId(routine.scope.0 + layout.tables.scopes);
            relocate_span(&mut routine.span, &layout.map);
            for param in routine.params.iter_mut().chain(routine.result.as_mut()) {
                if let DigitalRoutineStorage::Signal(signal) = &mut param.storage {
                    *signal = layout.map.signals[usize::from(*signal)];
                }
            }
            relocate_function(
                &mut routine.function,
                source,
                &layout.map,
                &drivers,
                (layout.tables, routines),
                control,
            )?;
            plan.routines.push(routine);
        }
        // Scopes, call sites and observers keep their order, shifted to where
        // this instance's tables start; every identity they hold moves with
        // the table it names.
        for scope in &source.scopes {
            let mut scope = scope.clone();
            // A scope standing for another top-level module keeps its path.
            let external = source.external_scopes.contains(&scope.id);
            scope.id = DigitalScopeId(scope.id.0 + layout.tables.scopes);
            scope.parent = scope
                .parent
                .map(|parent| DigitalScopeId(parent.0 + layout.tables.scopes));
            if external {
                plan.external_scopes.push(scope.id);
            } else {
                scope.path = instance_scope_path(layout.instance.name, &scope.path);
            }
            plan.scopes.push(scope);
        }
        for parameter in &source.dump_parameters {
            let mut parameter = parameter.clone();
            parameter.scope = DigitalScopeId(parameter.scope.0 + layout.tables.scopes);
            plan.dump_parameters.push(parameter);
        }
        for block in &source.clocking {
            let mut block = block.clone();
            block.remap(&layout.map.signals);
            // The source plan already rounded to module precision. Its ticks
            // may be coarser than those of another linked instance.
            if source.timing.precision_exponent != plan.timing.precision_exponent {
                let shift = source.timing.precision_exponent - plan.timing.precision_exponent;
                let scale = 10_u64.pow(shift as u32);
                for output in &mut block.outputs {
                    output.skew = output
                        .skew
                        .checked_mul(scale)
                        .ok_or_else(|| error("clocking skew exceeds the linked time range"))?;
                }
            }
            plan.clocking.push(block);
        }
        for message in &source.elaboration_messages {
            let mut message = message.clone();
            message.scope.0 += layout.tables.scopes;
            relocate_span(&mut message.span, &layout.map);
            plan.elaboration_messages.push(message);
        }
        for property in &source.properties {
            let mut property = property.clone();
            property.scope.0 += layout.tables.scopes;
            property.remap(&layout.map.signals);
            relocate_span(&mut property.span, &layout.map);
            for value in &mut property.expressions {
                let evaluator = &mut value.evaluator;
                relocate_span(&mut evaluator.span, &layout.map);
                relocate_function(
                    &mut evaluator.function,
                    source,
                    &layout.map,
                    &drivers,
                    (layout.tables, routines),
                    control,
                )?;
            }
            plan.properties.push(property);
        }
        for site in &source.system_calls {
            let mut site = site.clone();
            site.id = DigitalSystemCallId(site.id.0 + layout.tables.sites);
            site.scope = DigitalScopeId(site.scope.0 + layout.tables.scopes);
            site.observer = site.observer.map(|index| index + layout.tables.observers);
            relocate_span(&mut site.span, &layout.map);
            for net in &mut site.nets {
                net.signal = layout.map.signals[usize::from(net.signal)];
            }
            for argument in &mut site.arguments {
                match argument {
                    DigitalSystemArgument::Array { array, .. }
                    | DigitalSystemArgument::MemoryWord { array, .. } => {
                        relocate_array(array, &layout.map)?;
                    }
                    DigitalSystemArgument::Scope(scope) => {
                        *scope = DigitalScopeId(scope.0 + layout.tables.scopes);
                    }
                    DigitalSystemArgument::Signal(signal) => {
                        *signal = layout.map.signals[usize::from(*signal)];
                    }
                    DigitalSystemArgument::Alias(alias) => *alias += layout.tables.aliases,
                    DigitalSystemArgument::Empty
                    | DigitalSystemArgument::String(_)
                    | DigitalSystemArgument::Format { .. }
                    | DigitalSystemArgument::Value { .. }
                    | DigitalSystemArgument::RealTime { .. }
                    | DigitalSystemArgument::Output { .. } => {}
                }
            }
            plan.system_calls.push(site);
        }
        for observer in &source.observers {
            let mut observer = observer.clone();
            observer.site = DigitalSystemCallId(observer.site.0 + layout.tables.sites);
            observer.process = layout.map.processes[usize::from(observer.process)];
            for value in &mut observer.function.values {
                relocate_value(
                    &mut value.kind,
                    source,
                    &layout.map,
                    &drivers,
                    (layout.tables, routines),
                )?;
            }
            for signal in &mut observer.dependencies {
                *signal = layout.map.signals[usize::from(*signal)];
            }
            observer.dependencies.sort_unstable();
            observer.dependencies.dedup();
            plan.observers.push(observer);
        }
        for expression in &source.analog_event_expressions {
            check_cancel(control)?;
            let mut expression = expression.clone();
            for signal in &mut expression.slots {
                *signal = layout.map.signals[usize::from(*signal)];
            }
            let evaluator = &mut expression.value.evaluator;
            relocate_span(&mut evaluator.span, &layout.map);
            relocate_function(
                &mut evaluator.function,
                source,
                &layout.map,
                &drivers,
                (layout.tables, routines),
                control,
            )?;
            plan.analog_event_expressions.push(expression);
        }
        for site in &source.overrides {
            check_cancel(control)?;
            let mut site = site.clone();
            site.id = DigitalOverrideId(site.id.0 + layout.tables.overrides);
            relocate_span(&mut site.span, &layout.map);
            for target in &mut site.targets {
                relocate_target(&mut target.target, source, &layout.map);
            }
            if let Some(value) = &mut site.value {
                // The evaluator's id only attributes a diagnostic; a site in a
                // task of a root with no process of its own keeps its own.
                if let Some(process) = layout.map.processes.get(usize::from(value.evaluator.id)) {
                    value.evaluator.id = *process;
                }
                relocate_span(&mut value.evaluator.span, &layout.map);
                relocate_function(
                    &mut value.evaluator.function,
                    source,
                    &layout.map,
                    &drivers,
                    (layout.tables, routines),
                    control,
                )?;
                for signal in &mut value.dependencies {
                    *signal = layout.map.signals[usize::from(*signal)];
                }
                value.dependencies.sort_unstable();
                value.dependencies.dedup();
            }
            plan.overrides.push(site);
        }
        layout.map.drivers = drivers;
    }
    // Collapsed aliases of one output connection publish only one driver.
    let copies: BTreeSet<_> = copies
        .into_iter()
        .map(|(source, target, owner)| (relocation[source], relocation[target], owner))
        .collect();
    for (source, target, owner) in copies {
        check_cancel(control)?;
        let process = add_copy_process(
            &mut plan,
            source,
            target,
            &layouts[owner],
            &mut driver_counts,
        )?;
        layouts[owner].map.connection_processes.push(process);
    }
    // Each instance starts in its own order, instances in name order, and the
    // connection processes last.
    if layouts
        .iter()
        .any(|layout| !layout.instance.plan.start_order.is_empty())
    {
        let mut order = Vec::with_capacity(plan.processes.len());
        for layout in &layouts {
            let own = &layout.instance.plan.start_order;
            if own.is_empty() {
                order.extend(layout.map.processes.iter().copied());
            } else {
                order.extend(
                    own.iter()
                        .map(|process| layout.map.processes[usize::from(*process)]),
                );
            }
        }
        order.extend(
            layouts
                .iter()
                .flat_map(|layout| layout.map.connection_processes.iter().copied()),
        );
        if has_shared_startup {
            let mut seen = vec![false; plan.processes.len()];
            order.retain(|id| !std::mem::replace(&mut seen[usize::from(*id)], true));
        }
        plan.start_order = order;
    }
    // A cross-module call may have used a stand-in at source lowering.
    // Resolve its hidden signal reads now that it names the actual body.
    for event in &mut plan.analog_event_expressions {
        event.value.dependencies = super::digital_event_calls::dependencies(
            &event.value.evaluator.function,
            event.value.result,
            &plan.routines,
        )
        .map_err(error)?;
    }
    check_cancel(control)?;
    let plan = plan.seal()?;
    Ok(LinkedDigitalPlan {
        plan,
        signal_names,
        instances: layouts.into_iter().map(|layout| layout.map).collect(),
    })
}

fn qualify_probe_node(instance: &str, node: &str) -> String {
    if node == "0" {
        node.into()
    } else {
        format!("{instance}.{node}")
    }
}

/// Whether an earlier instance already linked the entry `id` names.
///
/// Entries are handed out in the order the instances are walked and pushed in
/// that same order, so an id below the table's length is one already in it.
fn resolver_linked(plan: &CanonicalDigitalPlan, id: DigitalRealResolverId) -> bool {
    id.index() < plan.real_resolvers.len()
}

fn relocate_span(span: &mut SourceSpanRef, map: &DigitalLinkedInstance) {
    span.source_file_id = map.source_files[&span.source_file_id];
}

fn allocate_driver(signal: DigitalSignalId, counts: &mut [u32]) -> LinkResult<DigitalDriverId> {
    let count = &mut counts[usize::from(signal)];
    let id = DigitalDriverId {
        signal,
        index: *count,
    };
    *count = count
        .checked_add(1)
        .ok_or_else(|| error("linked driver count exceeds u32"))?;
    Ok(id)
}

fn relocate_terms(terms: &mut [DigitalSensitivityTerm], map: &DigitalLinkedInstance) {
    for term in terms {
        term.signal = map.signals[usize::from(term.signal)];
    }
}

fn relocate_function(
    function: &mut CfgFunction,
    source: &CanonicalDigitalPlan,
    map: &DigitalLinkedInstance,
    drivers: &BTreeMap<DigitalDriverId, DigitalDriverId>,
    (tables, routines): (TableOffsets, &[DigitalRoutineId]),
    control: &dyn PipelineControl,
) -> LinkResult<()> {
    for block in &mut function.blocks {
        if let CfgTerminator::Wait { wait, .. } = &mut block.terminator {
            relocate_wait(wait, map);
            match wait {
                DigitalWait::Call { routine, .. }
                | DigitalWait::Disable {
                    target: DigitalDisableTarget::Task(routine),
                } => relocate_routine(routine, routines)?,
                DigitalWait::Disable {
                    target: DigitalDisableTarget::Block(scope),
                } => *scope = DigitalScopeId(scope.0 + tables.scopes),
                _ => {}
            }
        }
    }
    for (offset, value) in function.values.iter_mut().enumerate() {
        if offset & 1023 == 0 {
            check_cancel(control)?;
        }
        relocate_value(&mut value.kind, source, map, drivers, (tables, routines))?;
    }
    Ok(())
}

/// Where each routine of each instance lands in the linked plan, by the
/// instance's routine id. A routine standing for one of another top-level
/// module (IEEE 1364-2005 section 12.5) takes no place of its own: it lands
/// on the routine it names there, so a call to it calls that routine.
fn routine_maps(
    layouts: &[Layout<'_>],
    instance_names: &BTreeMap<&str, usize>,
) -> LinkResult<Vec<Vec<DigitalRoutineId>>> {
    let mut next = 0u32;
    let mut maps = Vec::with_capacity(layouts.len());
    for layout in layouts {
        let plan = layout.instance.plan;
        let mut map = Vec::with_capacity(plan.routines.len());
        for routine in &plan.routines {
            if plan
                .external_routines
                .iter()
                .any(|external| external.routine == routine.id)
            {
                map.push(DigitalRoutineId(u32::MAX));
            } else {
                map.push(DigitalRoutineId(next));
                next = next
                    .checked_add(1)
                    .ok_or_else(|| error("linked routine count exceeds u32"))?;
            }
        }
        maps.push(map);
    }
    for (owner, layout) in layouts.iter().enumerate() {
        for external in &layout.instance.plan.external_routines {
            let named = format!("'{}.{}'", external.root, external.name);
            let target = instance_names
                .get(external.root.as_str())
                .copied()
                .ok_or_else(|| {
                    error(format!(
                        "digital instance '{}' calls {named}, whose top-level module is not \
                         part of this design",
                        layout.instance.name
                    ))
                })?;
            let plan = layouts[target].instance.plan;
            let path = plan
                .scopes
                .first()
                .map(|root| format!("{}.{}", root.path, external.name));
            let held = plan
                .routines
                .iter()
                .find(|routine| {
                    plan.scopes
                        .get(routine.scope.index())
                        .is_some_and(|scope| Some(scope.path.as_str()) == path.as_deref())
                        && !plan
                            .external_routines
                            .iter()
                            .any(|other| other.routine == routine.id)
                })
                .ok_or_else(|| {
                    error(format!(
                        "digital instance '{}' calls {named}, which that module does not declare",
                        layout.instance.name
                    ))
                })?;
            let stand_in = layout
                .instance
                .plan
                .routine(external.routine)
                .ok_or_else(|| error(format!("the stand-in for {named} is not a routine")))?;
            let same = |left: &DigitalRoutineParam, right: &DigitalRoutineParam| {
                left.direction == right.direction
                    && left.value_type == right.value_type
                    && left.signed == right.signed
            };
            if stand_in.kind != held.kind
                || stand_in.params.len() != held.params.len()
                || !stand_in
                    .params
                    .iter()
                    .zip(&held.params)
                    .all(|(left, right)| same(left, right))
                || stand_in.result.is_some() != held.result.is_some()
                || !stand_in
                    .result
                    .iter()
                    .zip(&held.result)
                    .all(|(left, right)| same(left, right))
            {
                return Err(error(format!(
                    "digital instance '{}' calls {named} with another signature than that \
                     module declares",
                    layout.instance.name
                )));
            }
            maps[owner][external.routine.index()] = maps[target][held.id.index()];
        }
    }
    Ok(maps)
}

fn relocate_routine(
    routine: &mut DigitalRoutineId,
    routines: &[DigitalRoutineId],
) -> LinkResult<()> {
    *routine = routines.get(routine.index()).copied().ok_or_else(|| {
        error(format!(
            "a call names routine {routine}, which is not declared"
        ))
    })?;
    Ok(())
}

fn relocate_wait(wait: &mut DigitalWait, map: &DigitalLinkedInstance) {
    match wait {
        DigitalWait::Event(terms) => relocate_terms(terms, map),
        DigitalWait::Expressions(terms) => {
            for term in terms {
                if let Some(selection) = &mut term.assignment {
                    selection.array.base = map.signals[usize::from(selection.array.base)];
                }
            }
        }
        DigitalWait::Startup
        | DigitalWait::Delay(_)
        | DigitalWait::Call { .. }
        | DigitalWait::Fork { .. }
        | DigitalWait::Disable { .. } => {}
        DigitalWait::Repeat { event, .. } => relocate_wait(event, map),
    }
}

fn relocate_target(
    target: &mut DigitalWriteTarget,
    source: &CanonicalDigitalPlan,
    map: &DigitalLinkedInstance,
) {
    let bounds = source.signals[usize::from(target.signal)].declared_range();
    let position = |index: i64| -> i64 {
        let delta = if bounds.msb >= bounds.lsb {
            i128::from(index) - i128::from(bounds.lsb)
        } else {
            i128::from(bounds.lsb) - i128::from(index)
        };
        // An unrepresentably distant index remains outside the normalized
        // signal. Saturation preserves ignored/clipped out-of-range writes.
        delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    };
    target.select = match target.select {
        DigitalWriteSelect::Whole => DigitalWriteSelect::Whole,
        DigitalWriteSelect::Bit(bit) => DigitalWriteSelect::Bit(position(bit)),
        DigitalWriteSelect::Part { msb, lsb } => DigitalWriteSelect::Part {
            msb: position(msb),
            lsb: position(lsb),
        },
    };
    target.signal = map.signals[usize::from(target.signal)];
}

fn relocate_array(
    array: &mut super::digital::DigitalArrayRef,
    map: &DigitalLinkedInstance,
) -> LinkResult<()> {
    let range = array
        .cell_range()
        .ok_or_else(|| error("invalid linked array extent"))?;
    let base = map.signals[usize::from(array.base)];
    for (offset, source) in range.enumerate() {
        if base.index().checked_add(offset as u32) != Some(map.signals[source as usize].index()) {
            return Err(error(
                "linking must preserve distinct contiguous array cells",
            ));
        }
    }
    array.base = base;
    Ok(())
}

fn relocate_value(
    kind: &mut CfgValueKind,
    source: &CanonicalDigitalPlan,
    map: &DigitalLinkedInstance,
    drivers: &BTreeMap<DigitalDriverId, DigitalDriverId>,
    (tables, routines): (TableOffsets, &[DigitalRoutineId]),
) -> LinkResult<()> {
    match kind {
        CfgValueKind::DigitalExpression { function, .. } => {
            for value in &mut function.values {
                relocate_value(&mut value.kind, source, map, drivers, (tables, routines))?;
            }
        }
        CfgValueKind::DigitalSystemTask { site, .. }
        | CfgValueKind::DigitalSystemFunction { site, .. } => {
            *site = DigitalSystemCallId(site.0 + tables.sites);
        }
        CfgValueKind::DigitalCallOutput { .. }
        | CfgValueKind::DigitalPure { .. }
        | CfgValueKind::DigitalRoutineOutput { .. }
        | CfgValueKind::DigitalRoutineCompleted
        | CfgValueKind::FrameSlotRead { .. }
        | CfgValueKind::FrameSlotWrite { .. } => {}
        CfgValueKind::DigitalCall { routine, .. } => relocate_routine(routine, routines)?,
        CfgValueKind::DigitalUnwinding { scope } => {
            *scope = DigitalScopeId(scope.0 + tables.scopes);
        }
        CfgValueKind::DigitalOverride { site } => {
            *site = DigitalOverrideId(site.0 + tables.overrides);
        }
        CfgValueKind::DigitalArrayRead { array, .. }
        | CfgValueKind::DigitalArrayBlockingWrite { array, .. } => {
            // Declaration relocation already checked member contiguity once.
            array.base = map.signals[usize::from(array.base)];
        }
        CfgValueKind::DigitalArrayNonblockingWrite { array, wait, .. } => {
            array.base = map.signals[usize::from(array.base)];
            if let Some(wait) = wait {
                relocate_wait(wait, map);
            }
        }
        CfgValueKind::DigitalPackedNonblockingWrite { signal, wait, .. } => {
            *signal = map.signals[usize::from(*signal)];
            if let Some(wait) = wait {
                relocate_wait(wait, map);
            }
        }
        CfgValueKind::DigitalPackedBlockingWrite { signal, .. }
        | CfgValueKind::DigitalDriverQuery { port: signal, .. }
        | CfgValueKind::DigitalSignalRead { signal }
        | CfgValueKind::DigitalRealSignalRead { signal } => {
            *signal = map.signals[usize::from(*signal)];
        }
        CfgValueKind::DigitalAnalogPotential { probe }
        | CfgValueKind::DigitalAnalogFlow { probe }
        | CfgValueKind::DigitalAnalogVariable { probe, .. } => {
            *probe = map.analog_probes[usize::from(*probe)]
        }
        CfgValueKind::DigitalBlockingWrite { target, .. } => relocate_target(target, source, map),
        CfgValueKind::DigitalNonblockingWrite { target, wait, .. } => {
            relocate_target(target, source, map);
            if let Some(wait) = wait {
                relocate_wait(wait, map);
            }
        }
        CfgValueKind::DigitalDriverWrite { target, driver, .. } => {
            relocate_target(target, source, map);
            *driver = drivers[driver];
        }
        CfgValueKind::FourStateConstant(_)
        | CfgValueKind::DigitalArrayOffset { .. }
        | CfgValueKind::IntegerConstant(_)
        | CfgValueKind::RealConstant(_)
        | CfgValueKind::BlockParameter
        | CfgValueKind::DigitalTime { .. }
        | CfgValueKind::DigitalDelayTicks { .. }
        | CfgValueKind::DigitalRepeatCount { .. }
        | CfgValueKind::DigitalRealNegate { .. }
        | CfgValueKind::DigitalRealArithmetic { .. }
        | CfgValueKind::DigitalRealCompare { .. }
        | CfgValueKind::DigitalRealSelect { .. }
        | CfgValueKind::DigitalRealToBits { .. }
        | CfgValueKind::DigitalBitsToReal { .. }
        | CfgValueKind::DigitalIntegerToReal { .. }
        | CfgValueKind::DigitalRealToInteger { .. }
        | CfgValueKind::DigitalBitwise { .. }
        | CfgValueKind::DigitalBitwiseNot { .. }
        | CfgValueKind::DigitalToTwoState { .. }
        | CfgValueKind::DigitalLogical { .. }
        | CfgValueKind::DigitalLogicalNot { .. }
        | CfgValueKind::DigitalEquality { .. }
        | CfgValueKind::DigitalCaseMatch { .. }
        | CfgValueKind::DigitalRelational { .. }
        | CfgValueKind::DigitalArithmetic { .. }
        | CfgValueKind::DigitalPower { .. }
        | CfgValueKind::DigitalShift { .. }
        | CfgValueKind::DigitalPartSelect { .. }
        | CfgValueKind::DigitalBitSelect { .. }
        | CfgValueKind::DigitalIndexedPartSelect { .. }
        | CfgValueKind::DigitalPackedUpdate { .. }
        | CfgValueKind::DigitalConcat { .. }
        | CfgValueKind::DigitalSelect { .. } => {}
        // A newly added signal-bearing value must acquire an explicit
        // relocation rule, never silently retain instance-local identities.
        _ => {
            return Err(error(
                "digital linker has no relocation rule for this CFG value",
            ));
        }
    }
    Ok(())
}

fn add_copy_process(
    plan: &mut CanonicalDigitalPlan,
    source: DigitalSignalId,
    target: DigitalSignalId,
    owner: &Layout<'_>,
    counts: &mut [u32],
) -> LinkResult<DigitalProcessId> {
    let id = DigitalProcessId::new(index(plan.processes.len(), "process")?);
    let span = plan.signals[usize::from(source)].span;
    let real = plan.signals[usize::from(source)].kind.is_real();
    let ty = if real {
        CfgValueType::Real
    } else {
        CfgValueType::FourState {
            width: plan.signals[usize::from(source)].width,
        }
    };
    let mut builder = SsaBuilder::new();
    let entry = builder.create_block();
    let value = builder.push(
        entry,
        ty,
        if real {
            CfgValueKind::DigitalRealSignalRead { signal: source }
        } else {
            CfgValueKind::DigitalSignalRead { signal: source }
        },
    );
    let target = DigitalWriteTarget {
        signal: target,
        select: DigitalWriteSelect::Whole,
    };
    let write = if plan.signals[usize::from(target.signal)].procedurally_assignable {
        CfgValueKind::DigitalBlockingWrite { target, value }
    } else {
        let driver = allocate_driver(target.signal, counts)?;
        plan.drivers.push(DigitalDriver {
            id: driver,
            target: target.clone(),
            process: id,
            span,
        });
        CfgValueKind::DigitalDriverWrite {
            driver,
            target,
            value,
            enable: None,
        }
    };
    builder.push(entry, CfgValueType::Effect, write);
    builder.set_terminator(
        entry,
        CfgTerminator::Wait {
            wait: DigitalWait::Event(vec![DigitalSensitivityTerm::whole(source, None)]),
            resume: entry,
            resume_args: Vec::new(),
        },
    );
    builder.seal_all_blocks();
    let function = builder
        .finish(entry)
        .map_err(|detail| error(format!("digital port copy: {detail}")))?;
    plan.processes.push(CfgDigitalProcess {
        id,
        kind: DigitalProcessKind::ContinuousAssign,
        time_scale: owner.instance.plan.timing.root,
        function,
        static_sensitivity: None,
        span,
        origin: None,
    });
    Ok(id)
}
