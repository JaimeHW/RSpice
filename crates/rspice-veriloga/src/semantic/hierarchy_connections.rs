//! Materialize planned connect instances in each concrete HDL occurrence.
//!
//! Both hierarchy lowerings consume the rewritten occurrence. The connection
//! planner owns selection, merged/split grouping and generated instance names;
//! this adapter supplies typed segments and ordinary executable module bodies.

mod actual;
mod compatibility;
pub(super) use compatibility::net_operands;
mod inputs;
mod net_arrays;
mod packed;

use super::digital_elaborate::{SpecializationKey, SpecializedModule, specialize_module};
use super::{AnalyzedFile, AnalyzedModule, DigitalSignalClass, SemanticAnalyzer};
use crate::ast::{
    Connection, ContinuousAssign, DigitalDeclItem, DigitalLValue, DigitalNetDecl, DigitalNetKind,
    Expression, Identifier, Item, Module, ModuleInstance, NamedPortSyntax, NetDecl, PortDirection,
    Signedness, WrealResolution,
};
use crate::connect::{
    ConnectModuleInsertion, ConnectValueKind, InsertionRule, NetSegment, PortLink, Signal,
    plan_connect_modules, resolve_disciplines,
};
use crate::disciplines::Domain;
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct ConnectionModules {
    pub warnings: Vec<super::SemanticWarning>,
    pub specializations: HashMap<SpecializationKey, Arc<SpecializedModule>>,
    pub prepared: HashMap<(SpecializationKey, SmolStr), Option<Arc<SpecializedModule>>>,
    pub resolved_types: HashMap<SmolStr, Arc<SpecializedModule>>,
    pub modules: HashMap<SmolStr, Arc<SpecializedModule>>,
    /// Concrete inserted bodies and helpers, before net-type resolution.
    pub bound_occurrences: HashMap<SmolStr, Arc<SpecializedModule>>,
    reference_sources: Option<Arc<crate::ast::ReferenceSourceCatalog>>,
    identities: HashMap<String, SmolStr>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SignalIdentity {
    name: SmolStr,
    elements: Vec<i64>,
    bits: Option<(i64, i64)>,
}

impl SignalIdentity {
    fn whole(name: &str) -> Self {
        Self {
            name: name.into(),
            elements: Vec::new(),
            bits: None,
        }
    }
}

#[derive(Clone)]
struct Endpoint {
    identity: SignalIdentity,
    segment: NetSegment,
    net_kind: Option<DigitalNetKind>,
    width: u32,
    unpacked: bool,
}

fn error(message: impl Into<String>, span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::UnsupportedFeature(message.into()),
        span,
    ))
}

pub(super) fn declared_discipline(
    source: &Module,
    module: &AnalyzedModule,
    name: &str,
) -> Option<SmolStr> {
    source
        .nets
        .iter()
        .filter(|net| net.names.iter().any(|candidate| candidate == name))
        .find_map(|net| net.discipline.clone())
        .or_else(|| {
            source
                .port_declarations
                .iter()
                .find(|port| port.names.iter().any(|candidate| candidate == name))
                .and_then(|port| port.discipline.clone())
        })
        .or_else(|| {
            module
                .physical_nodes
                .real_aliases
                .get(name)
                .and_then(|alias| {
                    source
                        .nets
                        .iter()
                        .filter(|net| net.names.contains(&alias.array))
                        .find_map(|net| net.discipline.clone())
                        .or_else(|| {
                            source
                                .port_declarations
                                .iter()
                                .find(|port| port.names.contains(&alias.array))
                                .and_then(|port| port.discipline.clone())
                        })
                })
        })
}

fn endpoint(source: &Module, module: &AnalyzedModule, name: &str) -> Option<Endpoint> {
    if let Some(signal) = module
        .digital
        .signals
        .iter()
        .find(|signal| signal.name == name)
    {
        let discipline = declared_discipline(source, module, name)
            .or_else(|| module.default_for(name).cloned())
            .unwrap_or_else(|| "logic".into());
        let net_kind = match signal.class {
            DigitalSignalClass::Net(kind) => kind,
            DigitalSignalClass::Variable(kind) if kind.is_real() => {
                DigitalNetKind::Wreal(WrealResolution::Single)
            }
            DigitalSignalClass::Variable(_) => DigitalNetKind::Wire,
        };
        return Some(Endpoint {
            identity: SignalIdentity::whole(name),
            segment: NetSegment::new(name)
                .declared(discipline)
                .digital_behavioral()
                .with_value_kind(if signal.class.is_real() {
                    ConnectValueKind::Real
                } else {
                    ConnectValueKind::FourState
                }),
            net_kind: Some(net_kind),
            width: signal.width,
            unpacked: signal.unpacked.is_some(),
        });
    }
    let discipline = module
        .ports
        .iter()
        .find(|port| port.name == name)
        .map(|port| port.discipline.clone())
        .or_else(|| {
            module
                .internal_nodes
                .iter()
                .find(|node| node.name == name)
                .map(|node| node.discipline.clone())
        })
        .or_else(|| {
            (name == "0" || module.ground_nodes.iter().any(|node| node == name))
                .then(|| SmolStr::new("electrical"))
        })?;
    Some(Endpoint {
        identity: SignalIdentity::whole(name),
        segment: NetSegment::new(name).declared(discipline),
        net_kind: None,
        width: 1,
        unpacked: false,
    })
}

/// The discipline basic resolution (Annex F.2.1) gives port `name` of a
/// module that declares none for it: resolved bottom-up from the ports it
/// joins in the instances below, with the `resolveto` statements applied.
/// `None` when it joins none, so the module's default stands.
///
/// Figure 7-3's `digital_blk` joins `cmos1`, `cmos2` and its `twoblks`
/// child's port, itself resolved to `cmos3`, and its port resolves to
/// `cmos1`: the discipline the connect statement that converts it names.
pub(super) fn resolved_interconnect(
    analyzed: &AnalyzedFile,
    sources: &HashMap<SmolStr, &Module>,
    source: &Module,
    module: &AnalyzedModule,
    name: &str,
) -> Option<SmolStr> {
    InterconnectWalk {
        analyzed,
        sources,
        open: HashSet::new(),
        settled: HashMap::new(),
    }
    .resolve(source, module, name)
    .0
}

/// One resolution's walk down the instance hierarchy, keyed by module and
/// port name.
///
/// A module that instantiates itself, directly or through others (a
/// recursive generate), joins a port to the same port of an instance below
/// it. That join is the net the walk is already resolving, so it adds no
/// discipline the other joins do not, and the walk does not follow it. A
/// port reached along several paths (a module instantiated twice at every
/// level) is resolved once. Without both, `tree`'s `clk`, joined to the
/// `clk` of its `left` and `right` children, was walked along every path
/// to the depth bound: 2^256 calls.
struct InterconnectWalk<'a> {
    analyzed: &'a AnalyzedFile,
    sources: &'a HashMap<SmolStr, &'a Module>,
    /// The ports being resolved further up the current path.
    open: HashSet<(SmolStr, SmolStr)>,
    /// Resolutions that left out no join, so they hold on every path.
    settled: HashMap<(SmolStr, SmolStr), Option<SmolStr>>,
}

impl InterconnectWalk<'_> {
    /// The port's discipline, and whether a join was left out because it
    /// leads back up the current path, in which case the result holds only
    /// on this path and is not settled.
    fn resolve(
        &mut self,
        source: &Module,
        module: &AnalyzedModule,
        name: &str,
    ) -> (Option<SmolStr>, bool) {
        if let Some(declared) = declared_discipline(source, module, name) {
            return (Some(declared), false);
        }
        let key = (source.name.clone(), SmolStr::new(name));
        if let Some(settled) = self.settled.get(&key) {
            return (settled.clone(), false);
        }
        self.open.insert(key.clone());
        let mut partial = false;
        let mut signal = Signal::default();
        let mut children = Vec::new();
        for instance in &source.instances {
            let (Some(child_source), Some(child)) = (
                self.sources.get(&instance.module).copied(),
                self.analyzed.modules.get(&instance.module),
            ) else {
                continue;
            };
            for (index, connection) in instance.connections.iter().enumerate() {
                let (port, actual) = match connection {
                    Connection::Named { port, signal, .. } => (Some(port.clone()), signal),
                    Connection::Ordered { signal, .. } => (
                        child_source.ports.get(index).map(|port| port.name.clone()),
                        signal,
                    ),
                };
                let (Some(port), Some(Expression::Identifier(actual))) = (port, actual) else {
                    continue;
                };
                if actual.name != name {
                    continue;
                }
                if self
                    .open
                    .contains(&(child_source.name.clone(), port.clone()))
                {
                    partial = true;
                    continue;
                }
                let (below, below_partial) = self.resolve(child_source, child, &port);
                partial |= below_partial;
                let discipline =
                    below
                        .or_else(|| child.default_for(&port).cloned())
                        .or_else(|| {
                            child
                                .digital
                                .signals
                                .iter()
                                .any(|signal| signal.name == port)
                                .then(|| SmolStr::new("logic"))
                        });
                let Some(discipline) = discipline else {
                    continue;
                };
                let lower = signal.push(NetSegment::new(port.clone()).declared(discipline));
                children.push(PortLink::new(
                    lower,
                    PortDirection::Inout,
                    instance.name.clone(),
                    port,
                ));
            }
        }
        self.open.remove(&key);
        let resolved = (!children.is_empty())
            .then(|| {
                let mut root = NetSegment::new(name);
                root.children = children;
                let root = signal.push(root);
                let resolved = resolve_disciplines(
                    &signal,
                    &self.analyzed.connect_rules,
                    &self.analyzed.disciplines,
                    module.default_for(name).map(SmolStr::as_str),
                    self.analyzed.discipline_resolution,
                )
                .ok()?;
                resolved.discipline(root).map(SmolStr::new)
            })
            .flatten();
        if !partial {
            self.settled.insert(key, resolved.clone());
        }
        (resolved, partial)
    }
}

struct BoundarySignal {
    signal: Signal,
    actual: Expression,
    upper_kind: Option<DigitalNetKind>,
    sites: HashMap<usize, ConnectionSite>,
}

struct ConnectionSite {
    kind: Option<DigitalNetKind>,
    target: ConnectionTarget,
}

enum ConnectionTarget {
    Scalar { instance: usize, port: usize },
    Packed { net: SmolStr, bit: u32 },
}

/// Insert at typed module boundaries after generate specialization. Concrete
/// physical vector lanes, packed bits and unpacked elements retain their own
/// signal identities and connecting-scope assignments.
pub(super) fn prepare(
    analyzed: &AnalyzedFile,
    sources: &HashMap<SmolStr, &Module>,
    source: &Module,
    module: &AnalyzedModule,
    bodies: &mut ConnectionModules,
    path: &str,
) -> CompileResult<Option<Arc<SpecializedModule>>> {
    let array_views = net_arrays::prepare(analyzed, source, module)?;
    let (source, module) = array_views
        .as_deref()
        .map(|prepared| (&prepared.source, &prepared.analyzed))
        .unwrap_or((source, module));
    Ok(prepare_boundaries(analyzed, sources, source, module, bodies, path)?.or(array_views))
}

fn prepare_boundaries(
    analyzed: &AnalyzedFile,
    sources: &HashMap<SmolStr, &Module>,
    source: &Module,
    module: &AnalyzedModule,
    bodies: &mut ConnectionModules,
    path: &str,
) -> CompileResult<Option<Arc<SpecializedModule>>> {
    if source.instances.is_empty() {
        return Ok(None);
    }
    let has_rules = !analyzed.connect_rules.insertions().is_empty();
    let mut prepared_inputs = false;
    let mut input_types = None;
    let mut signals: BTreeMap<SignalIdentity, BoundarySignal> = BTreeMap::new();
    let scope = super::node_vectors::ConnectionScope::new(source, module);
    let mut prepared = source.clone();
    let mut used = declared_names(source);
    let mut aliases = module.digital.bit_aliases.clone();
    let constants = super::instance_parameters::constants(source);
    for (instance_index, instance) in source.instances.iter().enumerate() {
        let child_path = if path.is_empty() {
            instance.name.to_string()
        } else {
            format!("{path}.{}", instance.name)
        };
        let bound = bodies.bound_occurrences.get(child_path.as_str()).cloned();
        let Some(child) = bound
            .as_deref()
            .map(|body| &body.analyzed)
            .or_else(|| analyzed.modules.get(&instance.module))
        else {
            continue;
        };
        if !has_rules && child.digital.signals.is_empty() {
            continue;
        }
        let Some(child_source) = bound
            .as_deref()
            .map(|body| &body.source)
            .or_else(|| sources.get(&instance.module).copied())
        else {
            continue;
        };
        let (_, specialized) = specialize_module(
            analyzed,
            &mut bodies.specializations,
            instance,
            child_source,
            child,
            &constants,
            Some(source),
            source.time_scale,
            &child_path,
        )?;
        let (child_source, child) = specialized
            .as_deref()
            .map(|module| (&module.source, &module.analyzed))
            .unwrap_or((child_source, child));
        let resolved = bodies.resolved_types.get(child_path.as_str()).cloned();
        let (child_source, child) = resolved
            .as_deref()
            .map(|module| (&module.source, &module.analyzed))
            .unwrap_or((child_source, child));
        let connections =
            super::node_vectors::bind_connections(instance, child, &scope, &instance.name)?;
        prepared.instances[instance_index].connections = child
            .ports
            .iter()
            .zip(&connections)
            .map(|(port, signal)| Connection::Named {
                syntax: NamedPortSyntax::Explicit,
                port: port.name.clone(),
                signal: signal.clone(),
                span: instance.span,
            })
            .collect();
        for (port_index, actual) in connections.iter().enumerate() {
            let Some(actual) = actual else { continue };
            let port = &child.ports[port_index];
            let Some(mut lower) = endpoint(child_source, child, &port.name) else {
                continue;
            };
            // A discrete port the child declares no discipline for takes the
            // one its own interconnect resolves to.
            if lower.net_kind.is_some()
                && declared_discipline(child_source, child, &port.name).is_none()
                && let Some(resolved) =
                    resolved_interconnect(analyzed, sources, child_source, child, &port.name)
                && analyzed
                    .disciplines
                    .get_discipline(&resolved)
                    .is_some_and(|discipline| discipline.domain == Domain::Discrete)
            {
                lower.segment.declared = Some(resolved);
            }
            compatibility::check_actual(
                analyzed,
                source,
                module,
                actual,
                &lower,
                &child_path,
                &port.name,
            )?;
            // A port coerced to inout (IEEE 1364-2005 section 12.3.8) that
            // is connected to no net has nothing outside to drive, so it
            // takes its connection as the input it was declared.
            let names_nets = matches!(
                actual,
                Expression::Identifier(_)
                    | Expression::ArrayAccess(_)
                    | Expression::ArrayLiteral(_)
                    | Expression::Digital(crate::ast::DigitalExpr::PartSelect(_))
            );
            if (port.direction == PortDirection::Input || (port.coerced_from_input && !names_nets))
                && lower.net_kind.is_some()
                && !scope.contains_physical(actual)
                && let Some(declared) = child
                    .digital
                    .signals
                    .iter()
                    .find(|signal| signal.name == port.name)
                && inputs::requires_assignment(actual, module, declared)
            {
                inputs::insert(
                    &mut prepared,
                    &mut used,
                    child,
                    &lower,
                    (instance_index, port_index),
                    actual,
                );
                prepared_inputs = true;
                continue;
            }
            if !has_rules {
                continue;
            }
            if port.direction == PortDirection::Input
                && lower.net_kind.is_some()
                && lower.width != 0
                && (lower.width > 1 || matches!(actual, Expression::ArrayLiteral(_)))
                && scope.contains_physical(actual)
            {
                if input_types.is_none() {
                    input_types = Some(
                        crate::canonical_ir::digital_lower::ConnectionShapes::new(module, source)
                            .map_err(|diagnostics| {
                            error(
                                diagnostics
                                    .iter()
                                    .map(|entry| entry.diagnostic.to_string())
                                    .collect::<Vec<_>>()
                                    .join("; "),
                                actual.span(),
                            )
                        })?,
                    );
                }
                packed::Connections {
                    source,
                    module,
                    constants: &constants,
                    prepared: &mut prepared,
                    used: &mut used,
                    signals: &mut signals,
                    aliases: &mut aliases,
                }
                .connect_input(
                    child,
                    instance,
                    (instance_index, port_index),
                    &lower,
                    actual,
                    &scope,
                    input_types
                        .as_mut()
                        .expect("prepared input expression types"),
                )?;
                continue;
            }
            if lower.net_kind.is_some()
                && lower.width > 1
                && let Some(lanes) = scope.physical_selection(actual)?
            {
                packed::Connections {
                    source,
                    module,
                    constants: &constants,
                    prepared: &mut prepared,
                    used: &mut used,
                    signals: &mut signals,
                    aliases: &mut aliases,
                }
                .connect(
                    child,
                    instance,
                    (instance_index, port_index),
                    &lower,
                    &lanes,
                )?;
                continue;
            }
            // A selected discrete actual can only create a mixed boundary at
            // a continuous formal. Leave ordinary digital selection semantics
            // to the digital hierarchy binder, including dynamic expressions.
            let selected = !matches!(actual, Expression::Identifier(_) | Expression::Number(_));
            if selected && lower.net_kind.is_some() {
                continue;
            }
            let Some((upper, actual)) = actual::endpoint(source, module, actual, &constants)?
            else {
                continue;
            };
            let name = upper.segment.name.clone();
            if upper.net_kind.is_some() == lower.net_kind.is_some() {
                continue;
            }
            if port.coerced_from_input {
                return Err(super::digital_elaborate::coerced_boundary_error(
                    &port.name,
                    &child_path,
                    &name,
                    actual.span(),
                ));
            }
            if [(&upper, name.as_str()), (&lower, port.name.as_str())]
                .iter()
                .any(|(endpoint, _)| endpoint.width > 1 || endpoint.unpacked)
            {
                return Err(error(
                    format!(
                        "Port '{}.{}' joins a continuous and a discrete net through a vector or \
                         an array; connect each bit as its own scalar net",
                        instance.name, port.name,
                    ),
                    actual.span(),
                ));
            }
            let connection_index = port_index;
            let boundary = signals.entry(upper.identity).or_insert_with(|| {
                let mut signal = Signal::default();
                signal.push(upper.segment);
                BoundarySignal {
                    signal,
                    actual: actual.clone(),
                    upper_kind: upper.net_kind,
                    sites: HashMap::new(),
                }
            });
            let lower_index = boundary.signal.push(lower.segment);
            boundary.signal.segments[0].children.push(PortLink::new(
                lower_index,
                port.direction,
                instance.name.clone(),
                port.name.clone(),
            ));
            boundary.sites.insert(
                lower_index,
                ConnectionSite {
                    kind: lower.net_kind,
                    target: ConnectionTarget::Scalar {
                        instance: instance_index,
                        port: connection_index,
                    },
                },
            );
        }
    }
    let has_boundaries = !signals.is_empty();
    if !has_boundaries && !prepared_inputs {
        return Ok(None);
    }
    let (mut planned, mut delegated) = (0usize, 0usize);
    let trace = crate::compiler_phase_trace_enabled();
    for boundary in signals.into_values() {
        let resolved = resolve_disciplines(
            &boundary.signal,
            &analyzed.connect_rules,
            &analyzed.disciplines,
            module.default_discipline.as_deref(),
            analyzed.discipline_resolution,
        )
        .map_err(|cause| {
            error(
                format!("module '{}': {cause}", source.name),
                boundary.actual.span(),
            )
        })?;
        let plan = plan_connect_modules(
            &boundary.signal,
            &resolved,
            &analyzed.connect_rules,
            &analyzed.disciplines,
        )
        .map_err(|cause| {
            error(
                format!("module '{}': {cause}", source.name),
                boundary.actual.span(),
            )
        })?;
        for insertion in plan.insertions {
            if trace {
                for binding in &insertion.bindings {
                    eprintln!(
                        "Verilog-AMS {} converter {} in {} ({}, {:?}, {:?}) connects {} to {}.{}",
                        analyzed.discipline_resolution.keyword(),
                        insertion.instance,
                        if path.is_empty() {
                            source.name.as_str()
                        } else {
                            path
                        },
                        insertion.connect_module,
                        binding.required,
                        insertion.mode,
                        boundary.signal.segments[binding.upper].name,
                        binding.instance,
                        binding.port
                    );
                }
            }
            let span = boundary.actual.span();
            if !used.insert(insertion.instance.clone().into()) {
                return Err(error(
                    format!(
                        "The connect module instance '{}' that RSpice inserts has the name of a \
                         declaration in module '{}'; rename that declaration",
                        insertion.instance, source.name,
                    ),
                    span,
                ));
            }
            let lower_kind = boundary.sites[&insertion.bindings[0].lower].kind;
            let rule = &analyzed.connect_rules.insertions()[insertion.rule_index];
            // Connect rules have no parent instance parameter scope. Validate
            // their constants before ordinary hierarchy override resolution.
            rule.bound_parameters()
                .map_err(|cause| error(cause.to_string(), cause.span().unwrap_or(span)))?;
            // A shipped module the source names, or declares only as its
            // signature, has no body to materialize here, and a module with
            // supply ports binds them to the circuit nets that power the
            // port, which the host has. Either way the boundary stays, and
            // the discrete port is linked on the net's circuit node, where
            // the rules in force convert it.
            planned += 1;
            if !executes_body(analyzed, &rule.connect_module) || !rule.supplies.is_empty() {
                delegated += 1;
                continue;
            }
            let body_name = bodies.materialize(analyzed, sources, source, rule, &insertion)?;
            let mut private: SmolStr = format!("{}__net", insertion.instance).into();
            while !used.insert(private.clone()) {
                private = format!("{private}_").into();
            }
            let lower_discipline = if lower_kind.is_some() {
                insertion.discrete.clone()
            } else {
                insertion.continuous.clone()
            };
            prepared.nets.push(NetDecl {
                dimensions: Vec::new(),
                range: None,
                discipline: Some(lower_discipline),
                names: vec![private.clone()],
                is_ground: false,
                is_internal: true,
                attributes: Vec::new(),
                span,
            });
            if let Some(kind) = lower_kind {
                prepared.synthetic_digital.insert(private.clone());
                prepared.digital_nets.push(DigitalNetDecl {
                    nettype: None,
                    kind,
                    signedness: Signedness::Unsigned,
                    range: None,
                    items: vec![DigitalDeclItem {
                        name: private.clone(),
                        dimensions: Vec::new(),
                        init: None,
                        span,
                    }],
                    span,
                });
            }
            let private_expression = Expression::Identifier(Identifier {
                name: private.clone(),
                span,
            });
            for binding in &insertion.bindings {
                let site = &boundary.sites[&binding.lower];
                if site.kind != lower_kind {
                    return Err(error(
                        "One connect module would join discrete nets of different net types; give \
                         the joined nets one net type",
                        span,
                    ));
                }
                match &site.target {
                    ConnectionTarget::Scalar { instance, port } => {
                        match &mut prepared.instances[*instance].connections[*port] {
                            Connection::Named { signal, .. }
                            | Connection::Ordered { signal, .. } => {
                                *signal = Some(private_expression.clone());
                            }
                        }
                    }
                    ConnectionTarget::Packed { net, bit } => {
                        aliases.push(super::digital::ElaboratedDigitalBitAlias {
                            left: private.clone(),
                            left_bit: 0,
                            right: net.clone(),
                            right_element: None,
                            right_bit: *bit,
                            span,
                        });
                    }
                }
            }
            let upper = if lower_kind.is_none()
                && rule.discrete.direction != PortDirection::Inout
                && !matches!(
                    boundary.actual,
                    Expression::Identifier(_) | Expression::Number(_)
                ) {
                let mut tap: SmolStr = format!("{}__actual", insertion.instance).into();
                while !used.insert(tap.clone()) {
                    tap = format!("{tap}_").into();
                }
                prepared.nets.push(NetDecl {
                    dimensions: Vec::new(),
                    range: None,
                    discipline: Some(insertion.discrete.clone()),
                    names: vec![tap.clone()],
                    is_ground: false,
                    is_internal: true,
                    attributes: Vec::new(),
                    span,
                });
                prepared.synthetic_digital.insert(tap.clone());
                prepared.digital_nets.push(DigitalNetDecl {
                    nettype: None,
                    kind: boundary.upper_kind.expect("selected discrete actual"),
                    signedness: Signedness::Unsigned,
                    range: None,
                    items: vec![DigitalDeclItem {
                        name: tap.clone(),
                        dimensions: Vec::new(),
                        init: None,
                        span,
                    }],
                    span,
                });
                let tap_expression = Expression::Identifier(Identifier {
                    name: tap.clone(),
                    span,
                });
                let (target, value) = if rule.discrete.direction == PortDirection::Input {
                    (
                        DigitalLValue::Identifier { name: tap, span },
                        boundary.actual.clone(),
                    )
                } else {
                    (actual::lvalue(&boundary.actual), tap_expression.clone())
                };
                prepared.continuous_assigns.push(ContinuousAssign {
                    target,
                    value,
                    delay: None,
                    strength: None,
                    gate: None,
                    span,
                });
                tap_expression
            } else {
                boundary.actual.clone()
            };
            let (continuous, discrete) = if lower_kind.is_some() {
                (upper, private_expression)
            } else {
                (private_expression, upper)
            };
            prepared.instances.push(ModuleInstance {
                type_arguments: Vec::new(),
                module: body_name,
                name: insertion.instance.into(),
                parameters: insertion.parameters,
                connections: vec![
                    Connection::Named {
                        syntax: NamedPortSyntax::Explicit,
                        port: insertion.continuous_port,
                        signal: Some(continuous),
                        span,
                    },
                    Connection::Named {
                        syntax: NamedPortSyntax::Explicit,
                        port: insertion.discrete_port,
                        signal: Some(discrete),
                        span,
                    },
                ],
                span,
                array: None,
            });
        }
    }
    let mut analyzed = analyze_occurrence(
        analyzed,
        &prepared,
        module.default_transition,
        module.default_discipline.clone(),
    )?;
    // Converter insertion replaces authored selectors with concrete lanes. Keep
    // the dependencies already recorded before that rewrite, or a scalar
    // parameter update could leave the selected topology unchanged.
    retain_parameter_guards(module, &mut analyzed);
    // Boundaries whose every module the deck converts insert nothing here.
    let inserted = planned == 0 || delegated < planned;
    analyzed.hierarchical_connections =
        module.hierarchical_connections || (has_boundaries && inserted);
    analyzed.digital.bit_aliases = aliases;
    Ok(Some(Arc::new(SpecializedModule {
        source: prepared,
        analyzed,
    })))
}

/// Whether the source declares `connect_module` with a body to execute. A
/// shipped module named without a declaration, or declared only as its
/// signature, has none: the deck's converter law runs it.
fn executes_body(analyzed: &AnalyzedFile, connect_module: &str) -> bool {
    analyzed.source.items.iter().any(|item| {
        matches!(item, Item::ConnectModule(module) if module.name == connect_module
            && (module.analog_block.is_some()
                || module.analog_initial.is_some()
                || !module.instances.is_empty()
                || !module.continuous_assigns.is_empty()
                || !module.digital_processes.is_empty()
                || !module.gate_arrays.is_empty()))
    })
}

fn retain_parameter_guards(module: &AnalyzedModule, analyzed: &mut AnalyzedModule) {
    // Boundary insertion reanalyzes source, which cannot encode storage aliases.
    // Keep those identities alongside the parameter specialization guards.
    let element_aliases: HashMap<_, _> = module
        .digital
        .signals
        .iter()
        .filter_map(|signal| {
            signal
                .element_alias
                .as_ref()
                .map(|alias| (&signal.name, alias))
        })
        .collect();
    for signal in &mut analyzed.digital.signals {
        if let Some(alias) = element_aliases.get(&signal.name) {
            signal.element_alias = Some((*alias).clone());
        }
    }
    let original_parameters: HashMap<_, _> = module
        .parameters
        .iter()
        .map(|parameter| (&parameter.name, parameter))
        .collect();
    for parameter in &mut analyzed.parameters {
        if let Some(original) = original_parameters.get(&parameter.name) {
            parameter.elaboration_value =
                parameter.elaboration_value.or(original.elaboration_value);
            parameter.elaboration_given =
                parameter.elaboration_given.or(original.elaboration_given);
        }
    }
}

pub(super) fn declared_names(source: &Module) -> HashSet<SmolStr> {
    source.declared_names()
}

pub(super) fn analyze_occurrence(
    file: &AnalyzedFile,
    source: &Module,
    transition: f64,
    default_discipline: Option<SmolStr>,
) -> CompileResult<AnalyzedModule> {
    let mut analyzer = SemanticAnalyzer::new().with_limexp(file.limexp);
    analyzer.disciplines = file.disciplines.clone();
    analyzer.implicit_discrete_ports =
        super::interconnect::implicitly_discrete_ports_of(&file.source, source, &file.disciplines);
    analyzer.current_default_transition = transition;
    let mut module = analyzer.analyze_module(source, transition)?;
    module.default_discipline = default_discipline;
    Ok(module)
}

impl ConnectionModules {
    fn materialize(
        &mut self,
        analyzed: &AnalyzedFile,
        sources: &HashMap<SmolStr, &Module>,
        parent: &Module,
        rule: &InsertionRule,
        insertion: &ConnectModuleInsertion,
    ) -> CompileResult<SmolStr> {
        let key = format!(
            "{:?}:{:?}:{:?}:{:?}:{:?}:{:?}",
            rule.connect_module,
            insertion.continuous,
            insertion.discrete,
            rule.continuous.direction,
            rule.discrete.direction,
            parent
                .reference_context
                .as_ref()
                .map(|path| (path, &insertion.instance))
        );
        if let Some(name) = self.identities.get(&key) {
            return Ok(name.clone());
        }
        let mut transition = SemanticAnalyzer::SIMULATOR_DEFAULT_TRANSITION;
        let mut default_discipline = None;
        let mut body = None;
        for item in &analyzed.source.items {
            match item {
                Item::DefaultTransition(directive) => {
                    transition =
                        SemanticAnalyzer::eval_const_with(&directive.value, &HashMap::new())
                            .ok_or_else(|| {
                                error(
                                    "The `default_transition of the connect source is not a \
                                     constant; write a constant time",
                                    directive.span,
                                )
                            })?;
                }
                Item::DefaultDiscipline(directive) if directive.qualifier.is_none() => {
                    default_discipline = directive.discipline.clone()
                }
                Item::ConnectModule(module) if module.name == rule.connect_module => {
                    body = Some(module.clone());
                    break;
                }
                _ => {}
            }
        }
        let mut body = body.ok_or_else(|| {
            error(
                format!(
                    "RSpice lost the source of connect module '{}'; this is a fault in RSpice, \
                     please report it with this file",
                    rule.connect_module,
                ),
                rule.span,
            )
        })?;
        let mut id = self.modules.len();
        let name = loop {
            let name: SmolStr = format!("__rspice_connect_{id}").into();
            if !sources.contains_key(&name) && !self.modules.contains_key(&name) {
                break name;
            }
            id += 1;
        };
        fn apply_ports(
            body: &mut Module,
            name: &SmolStr,
            rule: &InsertionRule,
            insertion: &ConnectModuleInsertion,
        ) {
            body.name = name.clone();
            body.port_declarations = body
                .port_declarations
                .iter()
                .flat_map(|port| {
                    port.names.iter().map(|port_name| {
                        let mut port = port.clone();
                        port.names = vec![port_name.clone()];
                        for (selected, discipline) in [
                            (&rule.continuous, &insertion.continuous),
                            (&rule.discrete, &insertion.discrete),
                        ] {
                            if *port_name == selected.name {
                                port.direction = selected.direction;
                                port.discipline = Some(discipline.clone());
                            }
                        }
                        port
                    })
                })
                .collect();
            body.nets = body
                .nets
                .iter()
                .flat_map(|net| {
                    net.names.iter().map(|net_name| {
                        let mut net = net.clone();
                        net.names = vec![net_name.clone()];
                        if *net_name == rule.continuous.name {
                            net.discipline = Some(insertion.continuous.clone());
                        }
                        if *net_name == rule.discrete.name {
                            net.discipline = Some(insertion.discrete.clone());
                        }
                        net
                    })
                })
                .collect();
            if let Some(template) = &mut body.generate_template {
                apply_ports(&mut template.module, name, rule, insertion);
            }
        }
        apply_ports(&mut body, &name, rule, insertion);
        let module = if parent.reference_context.is_some() {
            let catalog = self
                .reference_sources
                .clone()
                .or_else(|| parent.reference_sources.clone())
                .ok_or_else(|| {
                    error(
                        "RSpice lost the source of the selected connect module; this is a fault \
                           in RSpice, please report it with this file",
                        rule.span,
                    )
                })?;
            let (catalog, occurrences) = super::source_references::context::insert(
                catalog,
                parent,
                &body,
                &rule.connect_module,
                ModuleInstance {
                    type_arguments: Vec::new(),
                    module: name.clone(),
                    name: insertion.instance.clone().into(),
                    parameters: insertion.parameters.clone(),
                    connections: Vec::new(),
                    span: rule.span,
                    array: None,
                },
            )?;
            for source in occurrences {
                let (source_transition, source_discipline) = if source.name == name {
                    (transition, default_discipline.clone())
                } else {
                    declaration_defaults(analyzed, &source)?
                };
                let module =
                    analyze_occurrence(analyzed, &source, source_transition, source_discipline)?;
                self.bound_occurrences.insert(
                    source
                        .reference_context
                        .clone()
                        .expect("inserted occurrence context"),
                    Arc::new(SpecializedModule {
                        source,
                        analyzed: module,
                    }),
                );
            }
            self.reference_sources = Some(catalog);
            let path = if parent.reference_context.as_deref() == Some("") {
                insertion.instance.clone()
            } else {
                format!(
                    "{}.{}",
                    parent.reference_context.as_ref().unwrap(),
                    insertion.instance
                )
            };
            let occurrence = &self.bound_occurrences[path.as_str()];
            body = occurrence.source.clone();
            occurrence.analyzed.clone()
        } else {
            analyze_occurrence(analyzed, &body, transition, default_discipline)?
        };
        // A natureless discrete discipline is still discrete storage; conversely
        // an overridden continuous port must remain a physical unknown.
        for (port, domain) in [
            (&rule.continuous.name, Domain::Continuous),
            (&rule.discrete.name, Domain::Discrete),
        ] {
            let discrete = module
                .digital
                .signals
                .iter()
                .any(|signal| &signal.name == port);
            if discrete != (domain == Domain::Discrete) {
                return Err(error(
                    format!(
                        "Port '{port}' of connect module '{}' is declared in the other domain \
                         from the net the rule connects; match the port's discipline to the \
                         connect rule",
                        rule.connect_module
                    ),
                    rule.span,
                ));
            }
        }
        self.modules.insert(
            name.clone(),
            Arc::new(SpecializedModule {
                source: body,
                analyzed: module,
            }),
        );
        self.identities.insert(key, name.clone());
        Ok(name)
    }
}

fn declaration_defaults(
    file: &AnalyzedFile,
    source: &Module,
) -> CompileResult<(f64, Option<SmolStr>)> {
    let mut transition = SemanticAnalyzer::SIMULATOR_DEFAULT_TRANSITION;
    let mut discipline = None;
    for item in &file.source.items {
        match item {
            Item::DefaultTransition(directive) => {
                transition = SemanticAnalyzer::eval_const_with(&directive.value, &HashMap::new())
                    .ok_or_else(|| {
                    error(
                        "The `default_transition value is not a constant; write \
                                          a constant time",
                        directive.span,
                    )
                })?;
            }
            Item::DefaultDiscipline(directive) if directive.qualifier.is_none() => {
                discipline = directive.discipline.clone()
            }
            Item::Module(module) if module.name == source.name => {
                return Ok((transition, discipline));
            }
            _ => {}
        }
    }
    Err(error(
        format!(
            "RSpice lost the declaration of inserted module '{}'; this is a fault in RSpice, \
             please report it with this file",
            source.name
        ),
        source.span,
    ))
}
