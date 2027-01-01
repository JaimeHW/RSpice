//! Elaboration of a digital module hierarchy into one flat scope.
//!
//! A Verilog design is a tree of module instances and a simulation is a flat
//! set of processes over a flat set of nets. This pass is the step between the
//! two, for the discrete half of the language: it walks the instance tree of
//! the module being compiled and emits one
//! [`ElaboratedDigitalInstance`](super::ElaboratedDigitalInstance) per
//! instance, so that the canonical-IR lowering sees a list of frames rather
//! than a tree and produces one plan.
//!
//! The analog and digital lowerings share concrete specialized occurrences.
//! This pass binds digital nets and retains each occurrence's source and analysis;
//! analog elaboration consumes that same specialization and supplies its relocated
//! state and probe bindings. A mixed child therefore retains both domains.
//!
//! # What a port connection means
//!
//! This is the design decision of the pass, so it is stated in full. IEEE
//! 1364-2005 section 12.3.9 gives a port connection two readings, and the
//! standard uses both: a connection can be a *net collapse*, joining the two
//! nets into one, or an *implicit continuous assignment* from one side to the
//! other. The port class, direction and connection form determine the binding:
//!
//! * **Computed inputs become parent-side continuous assignments.** Input
//!   expressions, dynamic selections and width/type conversions are prepared
//!   before binding, with the formal's type and the parent's parameters, arrays
//!   and time scale. The resulting temporary net binds through the ordinary
//!   net path below. Existing constant selections keep their direct path.
//!
//! * **A port declared as a net collapses.** Equal-width nets with matching
//!   packed bounds and signedness share one elaborated signal. Differing views
//!   retain their own declarations and join the same positional wire bits, so
//!   each body uses its local coordinates and signed expression semantics.
//!   Section 12.3.9.3 makes an inout connection exactly this — a bidirectional
//!   join, which no assignment in either direction describes — and section
//!   12.3.10, which asks what net type results when two dissimilar nets are
//!   connected, only has a question to answer because the two nets *become
//!   one*. Collapsing nets retains every original driver and lets either
//!   body's reads observe the shared resolution. It adds no assignment process,
//!   copied driver value or scheduling delta. A generated input binding whose
//!   formal view differs from its actual instead uses an assignment, including
//!   when the actual is a variable with no net resolution to share.
//!
//! * **A net of a different width is not collapsed.** Section 12.3.9 truncates
//!   or extends such a connection the way an assignment does, so an input
//!   becomes `assign port = net;` and an output `assign net = port;`. An inout
//!   joins only the bits the two share, counted from the least significant.
//!
//! * **A bit- or part-select input/output connection becomes an implicit
//!   continuous assignment.** An inout connection instead aliases the selected
//!   wire bits. Each original driver contributes to the shared resolution, and
//!   releasing one side cannot leave a copied value driving the other side.
//!
//! * **A variable output port becomes an implicit continuous assignment.**
//!   Section 12.3.9.2 permits an output port to be a variable, and a variable
//!   cannot be collapsed with a net: one holds a value written procedurally,
//!   the other is the resolution of its drivers. So `output q; reg q;` keeps
//!   its own elaborated signal and the connection becomes a driver on the
//!   connected net — a real
//!   [`DigitalDriver`](crate::canonical_ir::DigitalDriver) with a real
//!   identity, indistinguishable from an `assign` the parent could have
//!   written itself.
//!
//! Collapsing an output port does not make its driver invisible. A driver is
//! identified by net and by index among that net's drivers, so two instances
//! driving one net through collapsed output ports produce two drivers of that
//! net with indices 0 and 1, and a resolver sees both. That property is the
//! reason a driver identity exists at all, and it is what makes collapsing
//! safe here.
//!
//! Numeric child parameter overrides are closed in the parent's effective scope,
//! with the child's declared assignment type. Equal specializations share an
//! analyzed template, while each instance retains independent storage and process
//! identities. Widths, initializers and generated structure are rebuilt together.
//! Conditional generate can therefore terminate recursive module instantiation.
//! The explicit traversal stack detects repeating specializations on an ancestor
//! path and bounds depth and total instances without using the host call stack.
//!
//! # What is refused
//!
//! Every refusal names the construct and the clause. Nothing is dropped.
//!
//! * output/inout connection forms not normalized by mixed-boundary preparation
//!   that are neither declared nets nor bit/part selections (section 12.3.9);
//! * a connection naming something that is not a declared discrete-domain
//!   signal after structural implicit-net creation (section 4.5);
//! * an output/inout net collapse whose widths differ; input conversions and
//!   variable outputs instead use assignment sizing (section 12.3.9);
//! * an `input` or `inout` port declared as a variable (section 12.3.3);
//! * an output or inout port connected to a variable (section 12.3.9.2), or
//!   to anything the connecting scope sees as an input port, which section
//!   12.3.8 would coerce to inout and this compiler coerces only for the
//!   module's own drivers;
//! * an input port coerced to inout (section 12.3.8) on a continuous net,
//!   which needs a bidirectional converter;
//! * a repeating specialization on one ancestor path, or a hierarchy exceeding
//!   the documented resource limits, as a source-located error.

use super::{
    AnalyzedContinuousAssign, AnalyzedFile, AnalyzedModule, ElaboratedDigitalInstance,
    ElaboratedDigitalSignal,
};
use crate::ast::{
    ArrayAccessExpr, ContinuousAssign, DigitalExpr, DigitalLValue, Expression, Identifier, Module,
    ModuleInstance, PartSelectExpr, PortDirection,
};
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

mod array_ports;
mod bind;

/// Elaborate the digital instance tree of `root` into a flat frame list.
///
/// Returns an empty list when nothing in the tree is digital, which is every
/// continuous-domain hierarchy this compiler has ever compiled: the pass is
/// reached only through [`super::elaborate_executable_module`], and a module
/// with no digital child leaves it exactly as it found it.
pub(crate) fn elaborate_digital_hierarchy(
    analyzed: &AnalyzedFile,
    source_modules: &HashMap<SmolStr, &Module>,
    root_source: &Module,
    root: &AnalyzedModule,
) -> CompileResult<ElaboratedHierarchy> {
    let (required, sdf) = subtree_features(analyzed, source_modules, Some(&root_source.name));
    let mut elaborator = DigitalElaborator {
        analyzed,
        source_modules,
        binds: bind::Bindings::new(analyzed, source_modules, root_source)?,
        instances: Vec::new(),
        occurrences: HashMap::new(),
        required,
        sdf: sdf || root.digital.has_sdf,
        connections: Default::default(),
        hoisted: Default::default(),
    };
    elaborator.connections.resolved_types = super::net_types::resolve(
        analyzed,
        source_modules,
        root_source,
        root,
        &elaborator.connections.bound_occurrences,
        &mut elaborator.connections.specializations,
        &mut elaborator.connections.warnings,
    )?;
    let resolved_root = elaborator.connections.resolved_types.get("").cloned();
    let (root_source, root) = resolved_root
        .as_deref()
        .map(|root| (&root.source, &root.analyzed))
        .unwrap_or((root_source, root));
    let prepared_root = super::hierarchy_connections::prepare(
        analyzed,
        source_modules,
        root_source,
        root,
        &mut elaborator.connections,
        "",
    )?
    .or(resolved_root.clone());
    let (root_source, root) = prepared_root
        .as_deref()
        .map(|root| (&root.source, &root.analyzed))
        .unwrap_or((root_source, root));
    elaborator.append_instances(root_source, Scope::for_root(root, root_source)?)?;
    // Domain resolution may turn an entire structural subtree into physical
    // connectivity. Empty frames must not force a digital runtime for that tree.
    // Once the design runs digitally, an empty frame stays as a scope: `%m`
    // names its children through it, and `$printtimescale` or `$dumpvars`
    // may name it (IEEE 1364-2005 sections 17.4.2 and 18.1.2).
    let occupied = |frame: &ElaboratedDigitalInstance| {
        !frame.signals.is_empty()
            || !frame.processes.is_empty()
            || !frame.continuous_assigns.is_empty()
            || !frame.port_drivers.is_empty()
            || !frame.bit_aliases.is_empty()
            || !frame.analog_events.is_empty()
            || !frame.event_assigned_variables.is_empty()
            || !frame.immutable_analog_variables.is_empty()
    };
    let digital = &root.digital;
    let runs = !digital.signals.is_empty()
        || !digital.processes.is_empty()
        || !digital.continuous_assigns.is_empty()
        || !digital.bit_aliases.is_empty()
        || elaborator.instances.iter().any(occupied);
    if !runs {
        elaborator.instances.clear();
    }
    Ok(ElaboratedHierarchy {
        warnings: elaborator.connections.warnings,
        root: prepared_root,
        instances: elaborator.instances,
        occurrences: elaborator.occurrences,
        hoisted: elaborator.hoisted.into_inner(),
    })
}

/// One specialization per occurrence, shared by both domain lowerings.
pub(super) struct ElaboratedHierarchy {
    pub warnings: Vec<super::SemanticWarning>,
    pub root: Option<std::sync::Arc<SpecializedModule>>,
    pub instances: Vec<ElaboratedDigitalInstance>,
    pub occurrences: HashMap<SmolStr, std::sync::Arc<SpecializedModule>>,
    pub hoisted: Vec<HoistedConnection>,
}

/// Include analog containers of digital descendants and all concrete source
/// occurrences needed by hierarchical references, including inactive templates.
/// Other pure analog subtrees retain their symbolic parameter-array path.
pub(super) fn digital_subtrees(
    analyzed: &AnalyzedFile,
    sources: &HashMap<SmolStr, &Module>,
) -> HashSet<SmolStr> {
    subtree_features(analyzed, sources, None).0
}

fn subtree_features(
    analyzed: &AnalyzedFile,
    sources: &HashMap<SmolStr, &Module>,
    root: Option<&SmolStr>,
) -> (HashSet<SmolStr>, bool) {
    use crate::ast::GenerateConstruct;
    let mut required = HashSet::new();
    let mut parents: HashMap<SmolStr, Vec<SmolStr>> = HashMap::new();
    for (name, source) in sources {
        let mut modules = vec![*source];
        while let Some(module) = modules.pop() {
            if module.reference_context.is_some()
                || module.has_digital_content()
                || module
                    .nets
                    .iter()
                    .filter_map(|net| net.discipline.as_ref())
                    .chain(
                        module
                            .port_declarations
                            .iter()
                            .filter_map(|port| port.discipline.as_ref()),
                    )
                    .any(|name| {
                        analyzed
                            .disciplines
                            .get_discipline(name)
                            .is_some_and(|discipline| {
                                discipline.domain == crate::disciplines::Domain::Discrete
                            })
                    })
            {
                required.insert(name.clone());
            }
            for instance in &module.instances {
                parents
                    .entry(instance.module.clone())
                    .or_default()
                    .push(name.clone());
            }
            if let Some(template) = &module.generate_template {
                modules.push(&template.module);
            }
            let mut constructs: Vec<_> = module.generates.iter().collect();
            while let Some(construct) = constructs.pop() {
                let blocks: Vec<_> = match construct {
                    GenerateConstruct::Loop(value) => vec![&value.body],
                    GenerateConstruct::Conditional(value) => std::iter::once(&value.then_block)
                        .chain(value.else_block.iter())
                        .collect(),
                    GenerateConstruct::Case(value) => value
                        .items
                        .iter()
                        .map(|item| &item.block)
                        .chain(value.default.iter())
                        .collect(),
                    GenerateConstruct::Block(block) => vec![block],
                };
                for block in blocks {
                    modules.push(&block.items);
                    constructs.extend(&block.nested);
                }
            }
        }
        if analyzed
            .modules
            .get(name)
            .is_some_and(|module| module.digital.has_executable_content())
        {
            required.insert(name.clone());
        }
    }
    let include_parents = |set: &mut HashSet<SmolStr>| {
        let mut pending: Vec<_> = set.iter().cloned().collect();
        while let Some(name) = pending.pop() {
            for parent in parents.get(&name).into_iter().flatten() {
                if set.insert(parent.clone()) {
                    pending.push(parent.clone());
                }
            }
        }
    };
    include_parents(&mut required);
    let sdf = root.is_some_and(|root| {
        let mut annotated = analyzed
            .modules
            .iter()
            .filter(|(_, module)| module.digital.has_sdf)
            .map(|(name, _)| name.clone())
            .collect();
        include_parents(&mut annotated);
        annotated.contains(root)
    });
    // A module that declares nothing of either domain is a scope a digital
    // parent may name; it never makes its parent digital.
    required.extend(
        sources
            .iter()
            .filter(|(_, module)| declares_nothing(module))
            .map(|(name, _)| name.clone()),
    );
    (required, sdf)
}

/// No ports, declarations or behaviour: only parameters and instances.
fn declares_nothing(module: &Module) -> bool {
    module.ports.is_empty()
        && module.nets.is_empty()
        && module.variables.is_empty()
        && module.branches.is_empty()
        && module.analog_block.is_none()
        && module.analog_initial.is_none()
        && module.analog_final.is_none()
        && module.external_leaves.is_empty()
        && module.gate_arrays.is_empty()
        && module.generates.is_empty()
        && module.generate_template.is_none()
        && !module.has_digital_content()
}

/// How the elaborated scope sees one name.
#[derive(Debug, Clone)]
struct Binding {
    /// The name this signal has in the flat scope.
    elaborated: SmolStr,
    width: u32,
    /// Coordinates in this occurrence, independent of a collapsed outer name.
    range: super::VectorBounds,
    signed: bool,
    /// Whether the elaborated signal is a variable (`reg`) rather than a net.
    is_variable: bool,
    /// Whether *this view* of the signal is an input port.
    ///
    /// Accumulated down the hierarchy rather than read off one declaration: a
    /// net that the parent may drive is still one the child may not, once the
    /// child receives it through an `input` port. Nothing below the port may
    /// drive it, however many levels down the driver is written.
    is_input_port: bool,
}

/// The discrete-domain names one module body resolves against.
#[derive(Debug, Default)]
struct Scope {
    connections: super::node_vectors::ConnectionScope,
    signals: HashMap<SmolStr, Binding>,
    modport_inputs: Option<std::sync::Arc<crate::ast::ModportInputs>>,
    const_variables: HashSet<SmolStr>,
    constants: super::DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
}

impl Scope {
    fn for_root(root: &AnalyzedModule, source: &Module) -> CompileResult<Self> {
        let mut scope = Self {
            connections: super::node_vectors::ConnectionScope::new(source, root),
            modport_inputs: source.modport_inputs.clone(),
            constants: super::DigitalConstants::from_module(source),
            time_scale: source.time_scale,
            ..Self::default()
        };
        for signal in &root.digital.signals {
            if signal.is_const {
                scope.const_variables.insert(signal.name.clone());
            }
            scope.signals.insert(
                signal.name.clone(),
                Binding {
                    elaborated: element_binding_name(signal, &root.digital, "")?,
                    width: signal.width,
                    range: signal.range.unwrap_or(super::VectorBounds::SCALAR),
                    signed: signal.signedness.is_signed(),
                    is_variable: signal.class.is_variable(),
                    // The compiled module's own ports are its boundary with
                    // the rest of the circuit, not something an enclosing
                    // module drives, so nothing here is an input port yet.
                    is_input_port: false,
                },
            );
        }
        Ok(scope)
    }
}

/// Keep the canonical element spelling through analog as well as digital
/// hierarchy. Scalar child ports then resolve the same storage and drivers.
fn element_binding_name(
    signal: &super::AnalyzedDigitalSignal,
    digital: &super::AnalyzedDigital,
    path: &str,
) -> CompileResult<SmolStr> {
    if let Some(origin) = digital
        .package_variables
        .as_deref()
        .and_then(|vars| vars.get(&signal.name))
    {
        return Ok(origin.clone());
    }
    let declarations = &digital.signals;
    let Some(alias) = &signal.element_alias else {
        return Ok(if path.is_empty() {
            signal.name.clone()
        } else {
            qualify(path, &signal.name)
        });
    };
    let array = declarations
        .iter()
        .find(|item| item.name == alias.array)
        .ok_or_else(|| {
            internal_error(format!("array view '{}' has no source array", signal.name))
        })?;
    let bounds: Vec<_> = array
        .dimensions
        .iter()
        .map(|axis| (axis.msb, axis.lsb))
        .collect();
    let layout = crate::array_index::UnpackedArrayLayout::new(
        &bounds,
        crate::semantic::max_array_elements(),
    )
    .map_err(|_| {
        internal_error(format!(
            "array view '{}' has an invalid source shape",
            signal.name
        ))
    })?;
    if alias.offset as usize >= layout.len() {
        return Err(internal_error(format!(
            "array view '{}' is outside its source array",
            signal.name
        )));
    }
    let name = if path.is_empty() {
        alias.array.clone()
    } else {
        qualify(path, &alias.array)
    };
    Ok(crate::array_index::element_name(&name, &layout, alias.offset as usize).into())
}

struct DigitalElaborator<'a> {
    sdf: bool,
    connections: super::hierarchy_connections::ConnectionModules,
    analyzed: &'a AnalyzedFile,
    source_modules: &'a HashMap<SmolStr, &'a Module>,
    binds: Option<Box<bind::Bindings<'a>>>,
    instances: Vec<ElaboratedDigitalInstance>,
    occurrences: HashMap<SmolStr, std::sync::Arc<SpecializedModule>>,
    required: HashSet<SmolStr>,
    hoisted: std::cell::RefCell<Vec<HoistedConnection>>,
}

/// A discrete port connected to a continuous net of the instantiating
/// module: a discipline boundary inside the design. The port keeps its own
/// signal, which the host links on that net's circuit node as it links a
/// deck-level port, so the deck's converter law, supplies and connect rules
/// convert it.
#[derive(Debug, Clone)]
pub(super) struct HoistedConnection {
    /// The instantiating occurrence's path below the root, empty at the root.
    pub parent: SmolStr,
    /// The continuous net, as that module names it.
    pub net: SmolStr,
    /// The port's own elaborated signal.
    pub signal: SmolStr,
    pub real: bool,
    pub direction: PortDirection,
    /// The port's discrete discipline; see [`HirHoistedPort::discipline`].
    ///
    /// [`HirHoistedPort::discipline`]: crate::canonical_ir::HirHoistedPort::discipline
    pub discipline: Option<SmolStr>,
    /// The port's occurrence path below the root, whose scope declares the
    /// nets its supply attributes name.
    pub child: SmolStr,
    /// The nets the port's `supplySensitivity` and `groundSensitivity`
    /// attributes name, as its module names them.
    pub supply: Option<SmolStr>,
    pub ground: Option<SmolStr>,
    pub span: Span,
}

pub(super) fn check_hierarchy_capacity(
    depth: usize,
    instances: usize,
    path: &str,
    span: Span,
) -> CompileResult<()> {
    let detail = if depth > MAX_HIERARCHY_DEPTH {
        format!("exceeds the module hierarchy depth limit of {MAX_HIERARCHY_DEPTH}")
    } else if instances >= MAX_HIERARCHY_INSTANCES {
        format!("exceeds the module hierarchy instance limit of {MAX_HIERARCHY_INSTANCES}")
    } else {
        return Ok(());
    };
    Err(semantic_error(
        SemanticErrorKind::UnsupportedFeature(format!("Instance `{path}` {detail}")),
        span,
    ))
}

#[derive(Debug, Clone)]
pub(super) struct SpecializedModule {
    pub source: Module,
    pub analyzed: AnalyzedModule,
}

/// These bounds apply to the hierarchy below the compiled root, in the
/// discrete pass and the continuous one alike. They limit non-repeating
/// expansion as well as finite but oversized designs.
const MAX_HIERARCHY_DEPTH: usize = 256;
const MAX_HIERARCHY_INSTANCES: usize = 65_536;

/// Closed explicit overrides identify a deterministic source specialization.
/// An omitted override and an explicit value equal to its default may have
/// different keys; this can delay cycle detection, but cannot
/// reject a finite hierarchy or permit unbounded expansion.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct SpecializationKey {
    module: SmolStr,
    overrides: Vec<(usize, String)>,
    context: Option<SmolStr>,
}

impl SpecializationKey {
    pub(super) fn same_specialization(&self, other: &Self) -> bool {
        self.module == other.module && self.overrides == other.overrides
    }
    pub(super) fn root(source: &Module) -> CompileResult<Self> {
        let overrides = source
            .parameters
            .iter()
            .enumerate()
            .filter(|(_, parameter)| parameter.is_given)
            .filter_map(|(index, parameter)| parameter.default.as_ref().map(|value| (index, value)))
            .map(|(index, value)| {
                super::instance_parameters::override_identity(value)
                    .map(|identity| (index, identity))
                    .map_err(internal_error)
            })
            .collect::<CompileResult<Vec<_>>>()?;
        Ok(Self {
            module: source.name.clone(),
            overrides,
            context: source.reference_context.clone(),
        })
    }
}

struct HierarchyFrame {
    key: SpecializationKey,
    path: SmolStr,
    scope: Scope,
    pending: std::vec::IntoIter<ModuleInstance>,
    seen: HashSet<SmolStr>,
}

impl DigitalElaborator<'_> {
    /// The discrete discipline of port `port` of `child` where it meets a
    /// continuous net: the one it declares, or the one its interconnect
    /// resolves to (Annex F.2.1), else the `default_discipline` in force where
    /// `child` was declared (section 3.8); `None` for `logic`.
    fn hoisted_discipline(&self, child: &AnalyzedModule, port: &str) -> Option<SmolStr> {
        let source = self.source_modules.get(&child.name).copied()?;
        super::hierarchy_connections::resolved_interconnect(
            self.analyzed,
            self.source_modules,
            source,
            child,
            port,
        )
        .or_else(|| child.default_for(port).cloned())
        .filter(|discipline| {
            self.analyzed
                .disciplines
                .get_discipline(discipline)
                .is_some_and(|discipline| discipline.domain == crate::disciplines::Domain::Discrete)
        })
    }

    fn append_instances(&mut self, source: &Module, scope: Scope) -> CompileResult<()> {
        let mut stack = vec![HierarchyFrame {
            key: SpecializationKey::root(source)?,
            path: "".into(),
            scope,
            pending: bind::pending(self.binds.as_deref_mut(), source, "")?,
            seen: HashSet::new(),
        }];
        // Depth-first source order is retained, including signal/process IDs.
        // Finished siblings leave the stack, so sharing their specialization
        // is not mistaken for an ancestor cycle.
        while let Some(mut frame) = stack.pop() {
            let Some(instance) = frame.pending.next() else {
                continue;
            };
            if !frame.seen.insert(instance.name.clone()) {
                return Err(semantic_error(
                    SemanticErrorKind::DuplicateSymbol {
                        name: instance.name.clone(),
                        first_defined: instance.span,
                    },
                    instance.span,
                ));
            }
            let path = qualify(&frame.path, &instance.name);
            let bound = self.connections.bound_occurrences.get(&path).cloned();
            let connection = self.connections.modules.get(&instance.module).cloned();
            let child = connection
                .as_deref()
                .map(|module| &module.analyzed)
                .or_else(|| bound.as_deref().map(|module| &module.analyzed))
                .or_else(|| self.analyzed.modules.get(&instance.module))
                .ok_or_else(|| {
                    semantic_error(
                        undefined_module(&instance.module, self.analyzed),
                        instance.span,
                    )
                })?;
            stack.push(frame);
            if connection.is_none() && bound.is_none() && !self.required.contains(&instance.module)
            {
                continue;
            }
            check_hierarchy_capacity(stack.len(), self.instances.len(), &path, instance.span)?;
            let next = self.append_instance(&instance, child, &stack, &path)?;
            stack.push(next);
        }
        if let Some(binds) = &self.binds {
            binds.check_targets()?;
        }
        Ok(())
    }

    fn append_instance(
        &mut self,
        instance: &ModuleInstance,
        child: &AnalyzedModule,
        ancestors: &[HierarchyFrame],
        path: &str,
    ) -> CompileResult<HierarchyFrame> {
        // Count only modules with the same definition along this path.
        // Siblings and intervening generate scopes do not consume a level.
        if let Some(limit) = self.analyzed.recursive_module_limit
            && ancestors
                .iter()
                .filter(|parent| parent.key.module == instance.module)
                .nth(limit as usize)
                .is_some()
        {
            return Err(semantic_error(
                SemanticErrorKind::InvalidExpression(format!(
                    "Instance `{path}` of `{}` exceeds the requested recursive module limit of {limit} (-pRECURSIVE_MOD_LIMIT).",
                    instance.module
                )),
                instance.span,
            ));
        }
        let parent_scope = &ancestors.last().expect("instance parent").scope;
        let connection = self.connections.modules.get(&instance.module).cloned();
        let bound = self.connections.bound_occurrences.get(path).cloned();
        let child_source = bound
            .as_deref()
            .or(connection.as_deref())
            .map(|module| &module.source)
            .or_else(|| self.source_modules.get(&instance.module).copied())
            .ok_or_else(|| {
                internal_error(format!(
                    "digital module '{}' was analyzed but not retained",
                    instance.module
                ))
            })?;

        let (key, specialized) = specialize_module(
            self.analyzed,
            &mut self.connections.specializations,
            instance,
            child_source,
            child,
            &parent_scope.constants,
            ancestors.last().and_then(|parent| {
                // Forwarded types are lexical to the specialized parent.
                // Ordinary value arguments already have its constant table.
                if !instance.type_arguments.is_empty()
                    && let Some(m) = self.occurrences.get(&parent.path)
                {
                    return Some(&m.source);
                }
                self.source_modules.get(&parent.key.module).copied()
            }),
            parent_scope.time_scale,
            path,
        )?;
        if let Some(first) = ancestors
            .iter()
            .position(|frame| frame.key.same_specialization(&key))
        {
            let mut cycle: Vec<_> = ancestors[first..]
                .iter()
                .map(|frame| frame.key.module.as_str())
                .collect();
            cycle.push(instance.module.as_str());
            let origin = &ancestors[first].path;
            let origin = if origin.is_empty() {
                "<root>"
            } else {
                origin.as_str()
            };
            return Err(semantic_error(
                SemanticErrorKind::CircularDependency(format!(
                    "digital module hierarchy {} at instance '{path}': specialization repeats ancestor '{origin}'",
                    cycle.join(" -> ")
                )),
                instance.span,
            ));
        }
        let (child_source, child) = specialized
            .as_deref()
            .map(|specialized| (&specialized.source, &specialized.analyzed))
            .unwrap_or((child_source, child));

        if connection.is_some() {
            // Authored connect bodies become concrete modules only after boundary
            // selection. Resolve their internal hierarchy with the same contract.
            let resolved = super::net_types::resolve(
                self.analyzed,
                self.source_modules,
                child_source,
                child,
                &self.connections.bound_occurrences,
                &mut self.connections.specializations,
                &mut self.connections.warnings,
            )?;
            for (relative, module) in resolved {
                let name = if child_source.reference_context.is_some() {
                    relative
                } else if relative.is_empty() {
                    path.into()
                } else {
                    qualify(path, &relative)
                };
                self.connections.resolved_types.insert(name, module);
            }
        }
        let resolved = self.connections.resolved_types.get(path).cloned();
        let (child_source, child) = resolved
            .as_deref()
            .map(|module| (&module.source, &module.analyzed))
            .unwrap_or((child_source, child));
        let preparation_key = (
            key.clone(),
            if self.connections.resolved_types.is_empty() {
                SmolStr::default()
            } else {
                path.into()
            },
        );
        let connected = if let Some(prepared) = self.connections.prepared.get(&preparation_key) {
            prepared.clone()
        } else {
            let prepared = super::hierarchy_connections::prepare(
                self.analyzed,
                self.source_modules,
                child_source,
                child,
                &mut self.connections,
                path,
            )?
            .or(resolved.clone());
            self.connections
                .prepared
                .insert(preparation_key, prepared.clone());
            prepared
        };
        let (child_source, child) = connected
            .as_deref()
            .map(|module| (&module.source, &module.analyzed))
            .unwrap_or((child_source, child));

        let connections = super::node_vectors::bind_connections(
            instance,
            child,
            &parent_scope.connections,
            path,
        )?;
        let attached = match &self.binds {
            None => false,
            Some(binds) => binds.is_checker(instance, path)?,
        };
        if attached {
            bind::check_inputs(child_source, child, &connections, path, instance.span)?;
        }
        if !child_source.empty_ports.is_empty() {
            for (port, actual) in child.ports.iter().zip(&connections) {
                if let Some(actual) = actual
                    && child_source.empty_ports.contains(&port.name)
                {
                    return Err(semantic_error(
                        SemanticErrorKind::InvalidContribution(format!(
                            "empty port slot of instance '{path}' cannot be connected"
                        )),
                        actual.span(),
                    ));
                }
            }
        }
        let borrowed: Vec<_> = connections.iter().map(Option::as_ref).collect();
        let parent_source = ancestors
            .last()
            .and_then(|parent| self.source_modules.get(&parent.key.module))
            .copied();
        let (signals, mut scope, port_drivers, bit_aliases, sdf_pins) = self.bind_ports(
            child,
            parent_scope,
            parent_source,
            path,
            (instance, &borrowed),
            child_source.unconnected_drive,
        )?;
        scope.connections = super::node_vectors::ConnectionScope::new(child_source, child);
        scope.modport_inputs = child_source.modport_inputs.clone();
        scope.constants = super::DigitalConstants::from_module(child_source);
        scope.time_scale = child_source.time_scale;

        // A continuous assignment driving one of the child's own `input` ports
        // is *not* checked here. Semantic analysis refuses it on the module
        // itself, before the module is instantiated at all — which is where the
        // check belongs, because the prohibition is a property of the module's
        // own text and holds whether or not anybody instantiates it. What is
        // left for the connection to police is the other half: an output or
        // inout port connected to something the connecting scope receives
        // through an input port, which `bind_ports` refuses above.

        let retained = connected
            .clone()
            .or_else(|| specialized.clone())
            .unwrap_or_else(|| {
                self.connections
                    .specializations
                    .entry(key.clone())
                    .or_insert_with(|| {
                        std::sync::Arc::new(SpecializedModule {
                            source: child_source.clone(),
                            analyzed: child.clone(),
                        })
                    })
                    .clone()
            });
        self.occurrences.insert(path.into(), retained);
        self.instances.push(ElaboratedDigitalInstance {
            sdf_pins,
            analog_events: child.digital.analog_events.clone(),
            event_assigned_variables: child.digital.event_assigned_variables.clone(),
            immutable_analog_variables: child.digital.immutable_analog_variables.clone(),
            analog_variables: HashMap::new(),
            time_scale: child.digital.time_scale,
            compilation_precision: child.digital.compilation_precision,
            elaboration_parameters: child.digital.elaboration_parameters.clone(),
            path: path.into(),
            // A library binding's `library.cell`, which `%l` prints.
            module: child_source.binding.as_ref().map_or_else(
                || instance.module.clone(),
                |binding| binding.display.clone(),
            ),
            cell: child_source
                .binding
                .as_ref()
                .map_or_else(|| instance.module.clone(), |binding| binding.cell.clone()),
            signals,
            processes: child.digital.processes.clone(),
            routines: child.digital.routines.clone(),
            resolution_functions: child.digital.resolution_functions.clone(),
            generate_blocks: child.digital.generate_blocks.clone(),
            routine_names: child.digital.routine_names.clone(),
            package_variables: child.digital.package_variables.clone(),
            signal_references: child
                .digital
                .signal_references
                .iter()
                .map(|(symbol, reference)| {
                    let mut reference = reference.clone();
                    if !reference.absolute {
                        reference.path = match (path.is_empty(), reference.path.is_empty()) {
                            (true, _) => reference.path.clone(),
                            (_, true) => path.into(),
                            _ => format!("{path}.{}", reference.path).into(),
                        };
                        reference.absolute = true;
                    }
                    (symbol.clone(), reference)
                })
                .collect(),
            scope_references: child
                .digital
                .scope_references
                .iter()
                .map(|(symbol, reference)| {
                    let mut reference = reference.clone();
                    if !reference.absolute {
                        reference.path = match (path.is_empty(), reference.path.is_empty()) {
                            (true, _) => reference.path.clone(),
                            (_, true) => path.into(),
                            _ => format!("{path}.{}", reference.path).into(),
                        };
                        reference.absolute = true;
                    }
                    (symbol.clone(), reference)
                })
                .collect(),
            top_level_references: child.digital.top_level_references.clone(),
            continuous_assigns: child.digital.continuous_assigns.clone(),
            port_drivers,
            bit_aliases,
            paths: child.digital.paths.clone(),
            timing_checks: child.digital.timing_checks.clone(),
            properties: child.digital.properties.clone(),
            clocking: child.digital.clocking.clone(),
            constants: child.digital.constants.clone(),
            span: instance.span,
        });

        Ok(HierarchyFrame {
            key,
            path: path.into(),
            scope,
            pending: if attached {
                // A bound instance cannot itself be a target.
                Vec::new().into_iter()
            } else {
                bind::pending(self.binds.as_deref_mut(), child_source, path)?
            },
            seen: HashSet::new(),
        })
    }

    /// Resolve one instance's ports into elaborated names.
    ///
    /// Returns the instance's signals with the name each takes in the flat
    /// scope, the scope its body resolves against, and the implicit continuous
    /// assignments and wire-bit aliases its port connections produce.
    fn bind_ports(
        &self,
        child: &AnalyzedModule,
        parent_scope: &Scope,
        parent_source: Option<&Module>,
        path: &str,
        (instance, connections): (&ModuleInstance, &[Option<&Expression>]),
        unconnected: Option<bool>,
    ) -> CompileResult<(
        Vec<ElaboratedDigitalSignal>,
        Scope,
        Vec<AnalyzedContinuousAssign>,
        Vec<super::digital::ElaboratedDigitalBitAlias>,
        Vec<(SmolStr, SmolStr, PortDirection)>,
    )> {
        let mut bindings: HashMap<SmolStr, Binding> = HashMap::new();
        let mut port_drivers = Vec::new();
        let mut bit_aliases = Vec::new();
        let mut sdf_pins = Vec::new();

        for (index, port) in child.ports.iter().enumerate() {
            let Some(declared) = child
                .digital
                .signals
                .iter()
                .find(|signal| signal.name == port.name)
            else {
                // Continuous ports are bound by the analog lowering of this
                // same occurrence. They never become discrete signal storage.
                continue;
            };
            // SV input and output variables have distinct storage even
            // when the widths coincide. A port copy is directional.
            let is_variable = declared.class.is_variable();
            let sv_parent = parent_source
                .is_some_and(|source| source.language == crate::ast::SourceLanguage::SystemVerilog);
            let variable_destination =
                port.direction == PortDirection::Output && declared.width != 0 && sv_parent;
            let own = element_binding_name(declared, &child.digital, path)?;
            let mut form = connections[index]
                .map(|expression| connection_form(expression, parent_scope, path, &port.name))
                .transpose()?;
            if port.direction != PortDirection::Input
                && (parent_scope.modport_inputs.is_some()
                    || !parent_scope.const_variables.is_empty())
                && let Some(connection) = &form
            {
                connection.check_destination(parent_scope)?;
            }
            // A discipline boundary inside the design: the port keeps its own
            // signal, as an unconnected port does, and the host links that
            // signal on the continuous net's circuit node.
            let hoist = match &form {
                Some(ConnectionForm::Net(identifier))
                    if !parent_scope.signals.contains_key(&identifier.name)
                        && parent_scope.connections.is_physical(&identifier.name) =>
                {
                    Some(*identifier)
                }
                _ => None,
            };
            if declared.record_origin().is_some() && hoist.is_some() {
                return Err(semantic_error(
                    SemanticErrorKind::UnsupportedFeature(
                        "a record cannot connect directly to an electrical node; use an explicit real-valued bridge".into(),
                    ),
                    declared.span,
                ));
            }
            if declared.class.user_declaration().is_some() || declared.record_origin().is_some() {
                if let Some(identifier) = hoist.filter(|_| declared.width != 0) {
                    return Err(semantic_error(
                        SemanticErrorKind::UnsupportedFeature(
                            "an integral nettype requires an ordinary digital port at a continuous boundary".into(),
                        ),
                        identifier.span,
                    ));
                }
                if let Some(ConnectionForm::Select { span, .. } | ConnectionForm::Concat(_, span)) =
                    &form
                {
                    return Err(semantic_error(
                        SemanticErrorKind::UnsupportedFeature(
                            "a user-defined net port requires a whole signal connection".into(),
                        ),
                        *span,
                    ));
                }
            }
            if let Some(identifier) = hoist {
                if port.coerced_from_input {
                    return Err(coerced_boundary_error(
                        &port.name,
                        path,
                        &identifier.name,
                        identifier.span,
                    ));
                }
                if declared.width > 1 {
                    return Err(semantic_error(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "{}-bit discrete port `{}` of instance `{path}` connects continuous \
                             net `{}`; this compiler links a discrete port on a continuous net \
                             inside a design one scalar at a time, so connect the port bit by \
                             bit",
                            declared.width, port.name, identifier.name
                        )),
                        identifier.span,
                    ));
                }
                self.hoisted.borrow_mut().push(HoistedConnection {
                    parent: path
                        .rsplit_once('.')
                        .map_or("", |(parent, _)| parent)
                        .into(),
                    net: identifier.name.clone(),
                    signal: own.clone(),
                    real: declared.width == 0,
                    direction: port.direction,
                    discipline: self.hoisted_discipline(child, &port.name),
                    child: path.into(),
                    supply: port.supply_sensitivity.clone(),
                    ground: port.ground_sensitivity.clone(),
                    span: identifier.span,
                });
                form = None;
            }
            let binding = match form {
                // A port that does not collapse keeps its own storage.
                None => {
                    if hoist.is_none() && port.direction == PortDirection::Input {
                        drive_open_input(
                            instance,
                            declared,
                            &own,
                            child.digital.input_default(&port.name),
                            unconnected,
                            &mut port_drivers,
                        )?;
                    }
                    Binding {
                        elaborated: own,
                        width: declared.width,
                        range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                        signed: declared.signedness.is_signed(),
                        is_variable,
                        is_input_port: port.direction == PortDirection::Input,
                    }
                }
                // An inout selection or concatenation joins normalized bits,
                // least significant first. No assignment feeds a resolved
                // net value back into the same net.
                Some(form @ (ConnectionForm::Select { .. } | ConnectionForm::Concat(..)))
                    if port.direction == PortDirection::Inout =>
                {
                    let mut join = InoutConnection {
                        port,
                        path,
                        own: &own,
                        width: declared.width,
                        next: 0,
                        aliases: &mut bit_aliases,
                    };
                    join.append(&form, &|name, span| {
                        self.lookup_connection(
                            name,
                            parent_scope,
                            parent_source,
                            path,
                            &port.name,
                            span,
                        )
                    })?;
                    Binding {
                        elaborated: own,
                        width: declared.width,
                        range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                        signed: declared.signedness.is_signed(),
                        is_variable,
                        is_input_port: false,
                    }
                }
                // Input/output selections keep their assignment semantics.
                Some(ConnectionForm::Select { name, select, span }) => {
                    let outer = self.lookup_connection(
                        name,
                        parent_scope,
                        parent_source,
                        path,
                        &port.name,
                        span,
                    )?;
                    let width = select.width(span)?;
                    if width != declared.width && declared.width == 0 {
                        return Err(semantic_error(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "port width conversion: port `{}` of instance `{path}` is \
                                 real and its connection is a {width}-bit select of `{}`",
                                port.name, outer.elaborated
                            )),
                            span,
                        ));
                    }
                    match port.direction {
                        PortDirection::Input => {
                            // The parent drives the port: `assign u1.a = bus[3];`
                            port_drivers.push(assignment(
                                DigitalLValue::Identifier {
                                    name: own.clone(),
                                    span,
                                },
                                select.expression(&outer.elaborated, span),
                                span,
                            ));
                        }
                        PortDirection::Output => {
                            if outer.is_variable && !variable_destination {
                                return Err(variable_connection_error(&outer, port, path, span));
                            }
                            if outer.is_input_port {
                                return Err(input_port_connection_error(
                                    &outer.elaborated,
                                    port,
                                    path,
                                    span,
                                ));
                            }
                            // The port drives some of the parent's bits:
                            // `assign bus[3] = u1.y;`
                            port_drivers.push(assignment(
                                select.lvalue(&outer.elaborated, span),
                                Expression::Identifier(Identifier {
                                    name: own.clone(),
                                    span,
                                }),
                                span,
                            ));
                        }
                        PortDirection::Inout => unreachable!("inout selections joined above"),
                    }
                    Binding {
                        elaborated: own,
                        width: declared.width,
                        range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                        signed: declared.signedness.is_signed(),
                        is_variable,
                        is_input_port: port.direction == PortDirection::Input,
                    }
                }
                // Section 12.3.9.2 drives an output's connection as an
                // assignment drives its target, a concatenation included:
                // `assign {carry, sum} = u1.y;`, truncated or extended.
                Some(form @ ConnectionForm::Concat(_, span)) => {
                    if port.direction != PortDirection::Output {
                        return Err(expression_connection_error(path, &port.name, span));
                    }
                    port_drivers.push(assignment(
                        form.lvalue(
                            &|name, span| {
                                self.lookup_connection(
                                    name,
                                    parent_scope,
                                    parent_source,
                                    path,
                                    &port.name,
                                    span,
                                )
                            },
                            path,
                            port,
                        )?,
                        Expression::Identifier(Identifier {
                            name: own.clone(),
                            span,
                        }),
                        span,
                    ));
                    Binding {
                        elaborated: own,
                        width: declared.width,
                        range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                        signed: declared.signedness.is_signed(),
                        is_variable,
                        is_input_port: false,
                    }
                }
                Some(ConnectionForm::Net(identifier)) => {
                    let span = identifier.span;
                    let outer = self.lookup_connection(
                        &identifier.name,
                        parent_scope,
                        parent_source,
                        path,
                        &port.name,
                        span,
                    )?;
                    let copy_user_net = parent_scope.connections.user_net_copy(
                        &identifier.name,
                        declared,
                        port.direction,
                        span,
                    )?;
                    let converts = outer.width != declared.width;
                    let timed = self.sdf
                        && declared.width != 0
                        && outer.width != 0
                        && port.direction != PortDirection::Inout;
                    if timed {
                        sdf_pins.push((
                            port.name.clone(),
                            outer.elaborated.clone(),
                            port.direction,
                        ));
                    }
                    if converts && (outer.width == 0 || declared.width == 0) {
                        return Err(semantic_error(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "port width conversion: port `{}` of instance `{path}` is {} \
                                 bits and `{}` is {} bits; a real value has no bits to \
                                 truncate or extend",
                                port.name, declared.width, outer.elaborated, outer.width
                            )),
                            span,
                        ));
                    }
                    if port.direction != PortDirection::Input {
                        if outer.is_variable && !variable_destination {
                            return Err(variable_connection_error(&outer, port, path, span));
                        }
                        if outer.is_input_port {
                            return Err(input_port_connection_error(
                                &outer.elaborated,
                                port,
                                path,
                                span,
                            ));
                        }
                    }

                    // A borrowed declaration has no storage to collapse into.
                    // Its ID becomes available only after all siblings exist.
                    let borrowed = crate::ast::is_reference_symbol(&identifier.name);
                    if borrowed && (declared.unpacked.is_some() || declared.width == 0) {
                        return Err(semantic_error(
                            SemanticErrorKind::UnsupportedFeature(
                                "only packed signals can connect a hierarchical member directly to a port".into(),
                            ),
                            span,
                        ));
                    }
                    if declared.unpacked.is_some() {
                        let actual = parent_scope
                            .connections
                            .array_dimensions(&identifier.name)
                            .ok_or_else(|| {
                                internal_error("array port lost its connection shape".into())
                            })?;
                        array_ports::bind(
                            declared,
                            port.direction,
                            own,
                            outer,
                            actual,
                            span,
                            &mut port_drivers,
                            &mut bit_aliases,
                        )?
                    } else if copy_user_net
                        || is_variable
                        || (outer.is_variable && variable_destination)
                    {
                        let (dest, source) = if port.direction == PortDirection::Input {
                            (&own, &outer.elaborated)
                        } else {
                            (&outer.elaborated, &own)
                        };
                        port_drivers.push(implicit_port_assignment(dest, source, span));
                        Binding {
                            elaborated: own,
                            width: declared.width,
                            range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                            signed: declared.signedness.is_signed(),
                            is_variable,
                            is_input_port: port.direction == PortDirection::Input,
                        }
                    } else if declared.width != 0
                        && (((timed || (outer.is_variable && sv_parent))
                            && port.direction == PortDirection::Input)
                            || borrowed
                            || converts
                            || declared.range.unwrap_or(super::VectorBounds::SCALAR) != outer.range
                            || declared.signedness.is_signed() != outer.signed)
                    {
                        // An SDF receiver can acquire a delay independently of
                        // every other input attached to the same outer net.
                        // Reusing the outer signal ID would make body selections
                        // and signed operations use the parent's declaration.
                        if port.direction == PortDirection::Input {
                            // Generated converter instances may bind directly to
                            // a differently shaped variable. Inputs copy its
                            // value; variables cannot join a wire's resolution.
                            // Section 12.3.9 reads a differently sized input as
                            // `assign port = net;`, so the copy also truncates
                            // or extends by the net's own signedness.
                            port_drivers.push(implicit_port_assignment(
                                &own,
                                &outer.elaborated,
                                span,
                            ));
                        } else if converts
                            && port.direction == PortDirection::Output
                            && !port.floating_output
                        {
                            // And a differently sized output as `assign net =
                            // port;`: a wider net's extra bits are driven 0.
                            // One the module only reads is coerced to inout
                            // (section 12.3.8) and joins below.
                            port_drivers.push(implicit_port_assignment(
                                &outer.elaborated,
                                &own,
                                span,
                            ));
                        } else {
                            // An inout joins the bits the two have in common,
                            // counted from the least significant; the wider
                            // side's other bits stay as their own drivers leave
                            // them.
                            for bit in 0..declared.width.min(outer.width) {
                                bit_aliases.push(super::digital::ElaboratedDigitalBitAlias {
                                    left: own.clone(),
                                    left_bit: bit,
                                    right: outer.elaborated.clone(),
                                    right_element: None,
                                    right_bit: bit,
                                    span,
                                });
                            }
                        }
                        Binding {
                            elaborated: own,
                            width: declared.width,
                            range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                            signed: declared.signedness.is_signed(),
                            is_variable: false,
                            is_input_port: outer.is_input_port
                                || port.direction == PortDirection::Input,
                        }
                    } else {
                        // Matching views can share storage as well as connectivity.
                        Binding {
                            elaborated: outer.elaborated,
                            width: outer.width,
                            range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                            signed: declared.signedness.is_signed(),
                            is_variable: outer.is_variable,
                            is_input_port: outer.is_input_port
                                || port.direction == PortDirection::Input,
                        }
                    }
                }
            };
            bindings.insert(port.name.clone(), binding);
        }

        let mut signals = Vec::with_capacity(child.digital.signals.len());
        let mut scope = Scope {
            constants: child.digital.constants.clone(),
            time_scale: child.digital.time_scale,
            ..Scope::default()
        };
        for declared in &child.digital.signals {
            if declared.is_const {
                scope.const_variables.insert(declared.name.clone());
            }
            let binding = bindings.get(&declared.name).cloned().unwrap_or(Binding {
                elaborated: element_binding_name(declared, &child.digital, path)?,
                width: declared.width,
                range: declared.range.unwrap_or(super::VectorBounds::SCALAR),
                signed: declared.signedness.is_signed(),
                is_variable: declared.class.is_variable(),
                is_input_port: child
                    .physical_nodes
                    .real_input_buses
                    .contains(&declared.name)
                    || declared.element_alias.as_ref().is_some_and(|alias| {
                        child.physical_nodes.real_input_buses.contains(&alias.array)
                    }),
            });
            let mut elaborated_declaration = declared.clone();
            if let Some(alias) = &mut elaborated_declaration.element_alias {
                alias.array = qualify(path, &alias.array);
            }
            signals.push(ElaboratedDigitalSignal {
                declared: elaborated_declaration,
                name: binding.elaborated.clone(),
            });
            scope.signals.insert(declared.name.clone(), binding);
        }
        for alias in &child.digital.bit_aliases {
            let mut alias = alias.clone();
            let qualify = |name: &SmolStr| -> CompileResult<SmolStr> {
                scope
                    .signals
                    .get(name)
                    .map(|binding| binding.elaborated.clone())
                    .ok_or_else(|| {
                        internal_error(format!("prepared wire alias '{path}.{name}' has no signal"))
                    })
            };
            alias.left = qualify(&alias.left)?;
            alias.right = qualify(&alias.right)?;
            bit_aliases.push(alias);
        }
        Ok((signals, scope, port_drivers, bit_aliases, sdf_pins))
    }
}

pub(super) fn specialize_module(
    analyzed: &AnalyzedFile,
    cache: &mut HashMap<SpecializationKey, std::sync::Arc<SpecializedModule>>,
    instance: &ModuleInstance,
    source: &Module,
    child: &AnalyzedModule,
    constants: &super::DigitalConstants,
    parent: Option<&Module>,
    time_scale: crate::time_scale::ModuleTimeScale,
    path: &str,
) -> CompileResult<(SpecializationKey, Option<std::sync::Arc<SpecializedModule>>)> {
    let occurrence = super::source_references::context::occurrence(source, path);
    if instance.parameters.is_empty() && instance.type_arguments.is_empty() && occurrence.is_none()
    {
        super::packages::type_parameters::require_actuals(instance, source)?;
        validate_parameter_ranges(source, path)?;
        return Ok((
            SpecializationKey {
                module: instance.module.clone(),
                overrides: Vec::new(),
                context: None,
            },
            None,
        ));
    }
    let mut overrides: Vec<_> =
        super::elaboration::bind_parameter_overrides(instance, child, path)?
            .into_iter()
            .collect();
    overrides.sort_by_key(|(index, _)| *index);
    let mut values = Vec::new();
    let mut key = Vec::new();
    let mut types = crate::semantic::packages::type_parameters::close(
        instance, parent, constants, source, &mut key,
    )?;
    let typed = crate::semantic::packages::type_parameters::pattern_target(
        source,
        &mut types,
        overrides.iter().map(|(_, value)| value),
    )?;
    for (index, expression) in overrides {
        let declaration = &source.parameters[index];
        let span = expression.span();
        let value = super::instance_parameters::close_instance_override(
            typed.as_ref().unwrap_or(source),
            index,
            &values,
            expression.clone(),
            constants,
            time_scale,
        )
        .map_err(|message| {
            parent
                .and_then(|parent| {
                    super::instance_parameters::override_operand_error(&expression, parent)
                })
                .unwrap_or_else(|| {
                    semantic_error(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "Parameter `{}` of instance `{path}`: {message}",
                            declaration.name
                        )),
                        span,
                    )
                })
        })?;
        let identity =
            super::instance_parameters::override_identity(&value).map_err(internal_error)?;
        key.push((index, identity));
        values.push((index, value));
    }
    let key = SpecializationKey {
        module: instance.module.clone(),
        overrides: key,
        context: occurrence.as_ref().map(|_| path.into()),
    };
    if let Some(specialized) = cache.get(&key) {
        return Ok((key, Some(specialized.clone())));
    }
    let has_occurrence = occurrence.is_some();
    let mut source = match occurrence.or(typed) {
        Some(concrete) => concrete,
        None => crate::semantic::packages::type_parameters::instantiate(source, types)?,
    };
    if !has_occurrence {
        for (index, value) in values {
            source.parameters[index].default = Some(value);
            source.parameters[index].is_given = true;
        }
        crate::semantic::packages::type_parameters::expand(&mut source)?;
    }
    validate_parameter_ranges(&source, path)?;
    let mut analyzer = analyzed.reanalysis();
    analyzer.disciplines = analyzed.disciplines.clone();
    analyzer.implicit_discrete_ports = super::interconnect::implicitly_discrete_ports_of(
        &analyzed.source,
        &source,
        &analyzed.disciplines,
    );
    analyzer.current_default_transition = child.default_transition;
    let mut analyzed = analyzer
        .analyze_module(&source, child.default_transition)
        .map_err(|cause| {
            crate::canonical_ir::digital_lower::with_scope_guards(
                cause,
                &source,
                analyzed.selected_root.as_deref().unwrap_or_default(),
                path,
            )
        })?;
    analyzed.default_discipline = child.default_discipline.clone();
    let specialized = std::sync::Arc::new(SpecializedModule { source, analyzed });
    cache.insert(key.clone(), specialized.clone());
    Ok((key, Some(specialized)))
}

/// Whether the module has continuous-domain content to flatten.
/// Match an instance's connections to the child's ports.
///
/// IEEE 1364-2005 sections 12.3.5 and 12.3.6 give the two forms, and section
/// 12.3.6 forbids mixing them in one instance.
/// The shapes a port connection may take.
///
/// IEEE 1364-2005 section 12.3.9 permits an arbitrary expression, and reads a
/// connection two ways depending on what it is. These are the two this compiler
/// can build something honest out of, and they take the two different readings:
/// a whole net collapses; selected inouts alias bits and other selections assign.
/// Computed input expressions have already become parent-side assignments.
/// Other unprepared connection forms are refused where they are written.
enum ConnectionForm<'a> {
    /// `.a(bus)` — the whole of a declared net.
    Net(&'a Identifier),
    /// `.a(bus[3])` or `.a(bus[7:4])` — some of a declared net's bits.
    Select {
        name: &'a SmolStr,
        select: Box<SelectBounds>,
        span: Span,
    },
    /// `.y({carry, sum[3:0]})`: a concatenation of the two forms above, which
    /// an output port drives as one assignment target.
    Concat(Vec<ConnectionForm<'a>>, Span),
}

struct InoutConnection<'a> {
    port: &'a crate::semantic::AnalyzedPort,
    path: &'a str,
    own: &'a SmolStr,
    width: u32,
    next: u32,
    aliases: &'a mut Vec<super::digital::ElaboratedDigitalBitAlias>,
}
impl InoutConnection<'_> {
    fn append(
        &mut self,
        form: &ConnectionForm<'_>,
        lookup: &dyn Fn(&SmolStr, Span) -> CompileResult<Binding>,
    ) -> CompileResult<()> {
        let (outer, coordinates, span) = match form {
            ConnectionForm::Concat(parts, _) => {
                for part in parts.iter().rev() {
                    self.append(part, lookup)?;
                }
                return Ok(());
            }
            ConnectionForm::Net(identifier) => {
                let outer = lookup(&identifier.name, identifier.span)?;
                let range = outer.range;
                (outer, range, identifier.span)
            }
            ConnectionForm::Select { name, select, span } => {
                (lookup(name, *span)?, select.coordinates(*span)?, *span)
            }
        };
        if outer.is_variable {
            return Err(variable_connection_error(
                &outer, self.port, self.path, span,
            ));
        }
        if outer.is_input_port {
            return Err(input_port_connection_error(
                &outer.elaborated,
                self.port,
                self.path,
                span,
            ));
        }
        if outer.width == 0
            || !outer.range.contains(coordinates.msb)
            || !outer.range.contains(coordinates.lsb)
            || (coordinates.msb != coordinates.lsb
                && (coordinates.msb > coordinates.lsb) != (outer.range.msb > outer.range.lsb))
        {
            return Err(semantic_error(
                SemanticErrorKind::InvalidContribution(format!(
                    "inout port '{}.{}' requires an in-range wire selection with the declared direction",
                    self.path, self.port.name
                )),
                span,
            ));
        }
        let offset = outer.range.position_of(coordinates.lsb) as u32;
        let count = coordinates.width().min(self.width - self.next);
        for bit in 0..count {
            self.aliases
                .push(super::digital::ElaboratedDigitalBitAlias {
                    left: self.own.clone(),
                    left_bit: self.next + bit,
                    right: outer.elaborated.clone(),
                    right_element: None,
                    right_bit: offset + bit,
                    span,
                });
        }
        self.next += count;
        Ok(())
    }
}

impl ConnectionForm<'_> {
    fn check_destination(&self, scope: &Scope) -> CompileResult<()> {
        let (symbol, span) = match self {
            Self::Net(id) => (&id.name, id.span),
            Self::Select { name, span, .. } => (*name, *span),
            Self::Concat(parts, _) => {
                return parts
                    .iter()
                    .try_for_each(|part| part.check_destination(scope));
            }
        };
        if scope.const_variables.contains(symbol) {
            return Err(semantic_error(
                SemanticErrorKind::InvalidContribution(format!(
                    "const variable `{symbol}` is read-only"
                )),
                span,
            ));
        }
        if let Some(path) = scope
            .modport_inputs
            .as_ref()
            .and_then(|inputs| inputs.get(symbol))
        {
            return Err(semantic_error(
                SemanticErrorKind::InvalidContribution(format!(
                    "modport input `{path}` is read-only"
                )),
                span,
            ));
        }
        Ok(())
    }

    /// The connection as an assignment target in the connecting scope's
    /// elaborated names, refusing a target an output port may not drive.
    fn lvalue(
        &self,
        lookup: &dyn Fn(&SmolStr, Span) -> CompileResult<Binding>,
        path: &str,
        port: &crate::semantic::AnalyzedPort,
    ) -> CompileResult<DigitalLValue> {
        let driven = |name: &SmolStr, span: Span| -> CompileResult<Binding> {
            let outer = lookup(name, span)?;
            if outer.is_variable {
                return Err(variable_connection_error(&outer, port, path, span));
            }
            if outer.is_input_port {
                return Err(input_port_connection_error(
                    &outer.elaborated,
                    port,
                    path,
                    span,
                ));
            }
            Ok(outer)
        };
        Ok(match self {
            Self::Net(identifier) => DigitalLValue::Identifier {
                name: driven(&identifier.name, identifier.span)?.elaborated,
                span: identifier.span,
            },
            Self::Select { name, select, span } => {
                select.lvalue(&driven(name, *span)?.elaborated, *span)
            }
            Self::Concat(elements, span) => DigitalLValue::Concat {
                elements: elements
                    .iter()
                    .map(|element| element.lvalue(lookup, path, port))
                    .collect::<CompileResult<_>>()?,
                span: *span,
            },
        })
    }
}

/// Which bits of a net a connection selects.
enum SelectBounds {
    Bit(Expression),
    Part { msb: Expression, lsb: Expression },
}

impl SelectBounds {
    fn coordinates(&self, span: Span) -> CompileResult<super::VectorBounds> {
        let bounds = match self {
            Self::Bit(index) => constant_bound(index).map(|index| (index, index)),
            Self::Part { msb, lsb } => constant_bound(msb).zip(constant_bound(lsb)),
        };
        let Some((msb, lsb)) = bounds else {
            return Err(semantic_error(SemanticErrorKind::UnsupportedFeature(
                "A part-select or bidirectional connection needs integer positions when the design \
                 is elaborated.".into()
            ), span));
        };
        let bounds = super::VectorBounds { msb, lsb };
        if bounds.width() > super::MAX_DIGITAL_VECTOR_WIDTH {
            return Err(semantic_error(
                SemanticErrorKind::UnsupportedFeature(
                    "The port selection is wider than a vector can be.".into(),
                ),
                span,
            ));
        }
        Ok(bounds)
    }

    fn width(&self, span: Span) -> CompileResult<u32> {
        match self {
            Self::Bit(_) => Ok(1),
            Self::Part { .. } => Ok(self.coordinates(span)?.width()),
        }
    }

    /// The select, rebuilt against the elaborated name of the net it reads.
    fn expression(&self, elaborated: &str, span: Span) -> Expression {
        match self {
            Self::Bit(index) => Expression::ArrayAccess(ArrayAccessExpr {
                normalized: false,
                packed: None,
                discrete_validity: None,
                array: SmolStr::from(elaborated),
                index: Box::new(index.clone()),
                span,
            }),
            Self::Part { msb, lsb } => {
                Expression::Digital(DigitalExpr::PartSelect(PartSelectExpr {
                    name: SmolStr::from(elaborated),
                    msb: Box::new(msb.clone()),
                    lsb: Box::new(lsb.clone()),
                    span,
                }))
            }
        }
    }

    /// The same select as an assignment target.
    fn lvalue(&self, elaborated: &str, span: Span) -> DigitalLValue {
        match self {
            Self::Bit(index) => DigitalLValue::BitSelect {
                name: SmolStr::from(elaborated),
                index: Box::new(index.clone()),
                span,
            },
            Self::Part { msb, lsb } => DigitalLValue::PartSelect {
                name: SmolStr::from(elaborated),
                msb: Box::new(msb.clone()),
                lsb: Box::new(lsb.clone()),
                span,
            },
        }
    }
}

/// Read one port connection's shape, refusing the forms with no elaborated
/// meaning.
fn connection_form<'a>(
    expression: &'a Expression,
    scope: &Scope,
    path: &str,
    port: &str,
) -> CompileResult<ConnectionForm<'a>> {
    let close = |value: &Expression| match crate::canonical_ir::digital_lower::elaboration_constant(
        value,
        &scope.constants,
        scope.time_scale,
    ) {
        Some(crate::numeric_literal::NumericLiteralValue::Integer(value)) => {
            super::exact_integer_expression(value, expression.span())
        }
        _ => value.clone(),
    };
    match expression {
        Expression::Identifier(identifier) => Ok(ConnectionForm::Net(identifier)),
        Expression::ArrayAccess(access) => Ok(ConnectionForm::Select {
            name: &access.array,
            select: Box::new(SelectBounds::Bit(close(&access.index))),
            span: access.span,
        }),
        Expression::Digital(DigitalExpr::PartSelect(select)) => Ok(ConnectionForm::Select {
            name: &select.name,
            select: Box::new(SelectBounds::Part {
                msb: close(&select.msb),
                lsb: close(&select.lsb),
            }),
            span: select.span,
        }),
        Expression::ArrayLiteral(concat) if !concat.assignment_pattern => {
            let mut elements = Vec::with_capacity(concat.elements.len());
            for element in &concat.elements {
                let crate::ast::ArrayLiteralElement::Value(value) = element else {
                    return Err(expression_connection_error(path, port, element.span()));
                };
                elements.push(connection_form(value, scope, path, port)?);
            }
            Ok(ConnectionForm::Concat(elements, concat.span))
        }
        other => Err(expression_connection_error(path, port, other.span())),
    }
}

fn expression_connection_error(path: &str, port: &str, span: Span) -> CompileError {
    semantic_error(
        SemanticErrorKind::UnsupportedFeature(format!(
            "port `{port}` of instance `{path}` is connected to an expression; IEEE 1364-2005 \
             section 12.3.9 permits one, and this compiler connects a port to a declared net, \
             a bit- or part-select of one, or an output or inout to a concatenation of those, so \
             name one of those"
        )),
        span,
    )
}

impl DigitalElaborator<'_> {
    /// The connecting scope's binding for a name a discrete port's connection
    /// reads.
    ///
    /// A name the scope has no discrete signal for is either undeclared, or a
    /// continuous net: one an analog port of another instance in the same
    /// module made electrical. The second is a discipline boundary inside the
    /// HDL design, where LRM 2.4 clause 7 would insert a connect module. A
    /// whole scalar net never reaches here (`bind_ports` links the port on the
    /// net's circuit node); a select or a concatenation of one does, and this
    /// says so, naming the net and both instances, rather than asking for a
    /// `wire` declaration the source already has.
    fn lookup_connection(
        &self,
        name: &SmolStr,
        scope: &Scope,
        parent_source: Option<&Module>,
        path: &str,
        port: &str,
        span: Span,
    ) -> CompileResult<Binding> {
        if let Some(binding) = scope.signals.get(name) {
            return Ok(binding.clone());
        }
        let message = if scope.connections.is_physical(name) {
            let analog = self
                .analog_port_on(name, scope, parent_source, path)
                .map(|(instance, analog_port)| {
                    format!("analog port `{analog_port}` of instance `{instance}`")
                })
                .unwrap_or_else(|| "an analog port".to_string());
            format!(
                "net `{name}` joins discrete port `{port}` of instance `{path}` and {analog}, a \
                 discipline boundary inside the HDL design; this compiler converts a discrete \
                 port on a continuous net inside a design (LRM 2.4 clause 7) when the port \
                 connects the whole of a scalar net, not a select of it or a concatenation. \
                 Connect `{port}` to a scalar net of its own"
            )
        } else {
            format!(
                "port `{port}` of instance `{path}` is connected to `{name}`, which is not a \
                 declared discrete-domain signal; this compiler does not create the implicit \
                 net of IEEE 1364-2005 section 4.5, so declare `{name}` with a `wire` \
                 declaration"
            )
        };
        Err(semantic_error(
            SemanticErrorKind::UnsupportedFeature(message),
            span,
        ))
    }

    /// The other instance, and its port, that connects a continuous `net` of
    /// the module enclosing `path` to an analog port.
    fn analog_port_on(
        &self,
        net: &str,
        scope: &Scope,
        parent_source: Option<&Module>,
        path: &str,
    ) -> Option<(String, SmolStr)> {
        let (parent_path, own) = path.rsplit_once('.').unwrap_or(("", path));
        parent_source?
            .instances
            .iter()
            .filter(|sibling| sibling.name != own)
            .find_map(|sibling| {
                let module = self
                    .connections
                    .modules
                    .get(&sibling.module)
                    .map(|module| &module.analyzed)
                    .or_else(|| self.analyzed.modules.get(&sibling.module))?;
                let sibling_path = qualify(parent_path, &sibling.name);
                let bound = super::node_vectors::bind_connections(
                    sibling,
                    module,
                    &scope.connections,
                    &sibling_path,
                )
                .ok()?;
                module
                    .ports
                    .iter()
                    .zip(bound)
                    .find(|(port, actual)| {
                        !module
                            .digital
                            .signals
                            .iter()
                            .any(|signal| signal.name == port.name)
                            && actual.as_ref().is_some_and(|actual| names_net(actual, net))
                    })
                    .map(|(port, _)| (sibling_path.to_string(), port.name.clone()))
            })
    }
}

/// Whether a port actual is `net` or a select of it.
fn names_net(actual: &Expression, net: &str) -> bool {
    match actual {
        Expression::Identifier(identifier) => identifier.name == net,
        Expression::ArrayAccess(access) => access.array == net,
        Expression::Digital(DigitalExpr::PartSelect(select)) => select.name == net,
        Expression::Digital(DigitalExpr::ArraySelect(select)) => select.name == net,
        _ => false,
    }
}

/// Coordinates already closed in their parent's typed constant scope.
fn constant_bound(expression: &Expression) -> Option<i64> {
    match crate::canonical_ir::digital_lower::elaboration_constant(
        expression,
        &super::DigitalConstants::default(),
        Default::default(),
    ) {
        Some(crate::numeric_literal::NumericLiteralValue::Integer(value)) => Some(value),
        _ => None,
    }
}

/// IEEE 1800-2017 23.3.2. An ordered hole uses the default. An explicit
/// .port() requests an unconnected input, which can still receive a pull.
fn drive_open_input(
    instance: &ModuleInstance,
    declared: &super::AnalyzedDigitalSignal,
    own: &SmolStr,
    default: Option<&[Expression]>,
    pull: Option<bool>,
    drivers: &mut Vec<AnalyzedContinuousAssign>,
) -> CompileResult<()> {
    use crate::ast::{Connection, NamedPortSyntax};
    let default = default.filter(|_| {
        !instance.connections.iter().any(|connection| {
            matches!(connection,
                Connection::Named {
                    syntax: NamedPortSyntax::Explicit, port, signal: None, ..
                } if *port == declared.name
            )
        })
    });
    let pulled;
    let values = match (default, pull) {
        (Some(words), _) => words,
        (None, Some(pull)) if declared.width != 0 => {
            pulled = pulled_value(declared.width, pull, instance.span)?;
            std::slice::from_ref(&pulled)
        }
        _ => return Ok(()),
    };
    let layout = declared
        .unpacked
        .map(|_| array_ports::layout(&declared.dimensions))
        .transpose()?;
    let count = layout.as_ref().map_or(1, |layout| layout.len());
    debug_assert_eq!(values.len(), if default.is_some() { count } else { 1 });
    for (slot, value) in values.iter().cycle().take(count).enumerate() {
        let name = match &layout {
            Some(layout) => crate::array_index::element_name(own, layout, slot).into(),
            None => own.clone(),
        };
        let span = value.span();
        drivers.push(assignment(
            DigitalLValue::Identifier { name, span },
            value.clone(),
            span,
        ));
    }
    Ok(())
}

/// A synthesized continuous assignment, in elaborated names.
///
/// Nothing about the resulting driver says it was synthesized, which is the
/// point: it lowers through exactly the path a source `assign` does, and the
/// net it drives resolves it against every other driver of that net.
fn assignment(target: DigitalLValue, value: Expression, span: Span) -> AnalyzedContinuousAssign {
    let name = target
        .written_names()
        .first()
        .map(|(name, _)| (*name).clone())
        .unwrap_or_default();
    AnalyzedContinuousAssign {
        target: name,
        assignment: ContinuousAssign {
            target,
            value,
            delay: None,
            strength: None,
            gate: None,
            span,
        },
        span,
    }
}

fn variable_connection_error(
    outer: &Binding,
    port: &crate::semantic::AnalyzedPort,
    path: &str,
    span: Span,
) -> CompileError {
    semantic_error(
        SemanticErrorKind::InvalidContribution(format!(
            "cannot contribute to `{}`, which is a variable connected to the `{}` port `{}` of \
             instance `{path}`; \
             IEEE 1364-2005 section 12.3.9.2 connects an output or inout port to a net",
            outer.elaborated,
            direction_keyword(port.direction),
            port.name
        )),
        span,
    )
}

pub(super) fn input_port_connection_error(
    net: &str,
    port: &crate::semantic::AnalyzedPort,
    path: &str,
    span: Span,
) -> CompileError {
    semantic_error(
        SemanticErrorKind::InvalidContribution(format!(
            "cannot contribute to `{}`, which the connecting module receives through an input \
             port and the `{}` port \
             `{}` of instance `{path}` would drive; IEEE 1364-2005 section 12.3.8 coerces an \
             input port driven inside its module to inout, and this compiler coerces one only \
             for a driver in the module's own statements, not for an instance's port",
            net,
            direction_keyword(port.direction),
            port.name
        )),
        span,
    )
}

/// An `input` port coerced to `inout` (IEEE 1364-2005 section 12.3.8) that a
/// continuous net would convert: the conversion an `input` port was given is
/// one way, and a coerced port drives both.
pub(super) fn coerced_boundary_error(
    port: &str,
    path: &str,
    net: &str,
    span: Span,
) -> CompileError {
    semantic_error(
        SemanticErrorKind::UnsupportedFeature(format!(
            "`input` port `{port}` of instance `{path}` is driven inside its module, which IEEE \
             1364-2005 section 12.3.8 coerces to inout, and connects continuous net `{net}`; a \
             coerced port on a mixed boundary needs a bidirectional converter, so declare the \
             port `inout`"
        )),
        span,
    )
}

/// The value `` `unconnected_drive pull0 `` or `pull1 `` drives into an
/// unconnected input port `width` bits wide: every bit 0 or every bit 1.
///
/// The pull strength itself is not modelled; nothing else can drive an input
/// port from inside its module, so the resolved value is the same.
fn pulled_value(width: u32, pull: bool, span: Span) -> CompileResult<Expression> {
    let bit = if pull { "1" } else { "0" };
    let spelling = format!("{width}'b{}", bit.repeat(width as usize));
    let value = crate::four_state::decode(&spelling).map_err(|message| {
        internal_error(format!(
            "unconnected_drive value {spelling} did not decode: {message}"
        ))
    })?;
    Ok(Expression::Digital(DigitalExpr::FourState(
        crate::ast::FourStateLit { value, span },
    )))
}

/// The implicit continuous assignment of a variable output port.
///
/// IEEE 1364-2005 section 12.3.9.2, written in elaborated names so that it
/// lowers through exactly the path a source `assign` does. Nothing about the
/// resulting driver says it was synthesized, which is the point: the net has a
/// driver, and it resolves with every other driver of that net.
fn implicit_port_assignment(net: &str, source: &str, span: Span) -> AnalyzedContinuousAssign {
    let target = SmolStr::from(net);
    AnalyzedContinuousAssign {
        target: target.clone(),
        assignment: ContinuousAssign {
            target: DigitalLValue::Identifier { name: target, span },
            value: Expression::Identifier(Identifier {
                name: SmolStr::from(source),
                span,
            }),
            delay: None,
            strength: None,
            gate: None,
            span,
        },
        span,
    }
}

/// The instance path of `leaf` below `prefix`.
fn qualify(prefix: &str, leaf: &str) -> SmolStr {
    if prefix.is_empty() {
        SmolStr::from(leaf)
    } else {
        SmolStr::from(format!("{prefix}.{leaf}"))
    }
}

const fn direction_keyword(direction: PortDirection) -> &'static str {
    match direction {
        PortDirection::Input => "input",
        PortDirection::Output => "output",
        PortDirection::Inout => "inout",
    }
}

fn semantic_error(kind: SemanticErrorKind, span: Span) -> CompileError {
    SemanticError::new(kind, span).into()
}

/// An instance of a module nothing defines. A `connectmodule` the source
/// declares is named as the unsupported construct it is rather than as a
/// missing module: Verilog-AMS lets a design instantiate one by name, and this
/// compiler does not.
pub(super) fn undefined_module(module: &str, analyzed: &AnalyzedFile) -> SemanticErrorKind {
    if analyzed.connect_rules.declares_connect_module(module) {
        SemanticErrorKind::UnsupportedFeature(format!(
            "`{module}` is a connectmodule, and instantiating a connect module by name inside \
             a design is not supported; connect modules are inserted at the deck's discipline \
             boundaries by the selected `connectrules`"
        ))
    } else {
        SemanticErrorKind::UndefinedModule(module.to_string())
    }
}

fn internal_error(message: String) -> CompileError {
    crate::error::CodeGenError::new(crate::error::CodeGenErrorKind::Internal(message)).into()
}

pub(super) fn require_parameter_values(source: &Module, path: &str) -> CompileResult<()> {
    if let Some(parameter) = source.missing_parameter_value() {
        return Err(semantic_error(
            SemanticErrorKind::InvalidExpression(format!(
                "parameter `{}` of `{path}` has no default and requires an override",
                parameter.name
            )),
            parameter.span,
        ));
    }
    Ok(())
}

/// Instance constraints see the final typed values, including dependent defaults.
fn validate_parameter_ranges(source: &Module, path: &str) -> CompileResult<()> {
    use crate::ast::{BinaryExpr, BinaryOp};
    require_parameter_values(source, path)?;
    let constants = super::DigitalConstants::from_module(source);
    for parameter in &source.parameters {
        // A string parameter's value sets are checked when its value closes.
        let Some(range) = parameter
            .range
            .as_ref()
            .filter(|_| parameter.param_type != crate::ast::ParamType::String)
        else {
            continue;
        };
        let violation = || {
            semantic_error(
                SemanticErrorKind::InvalidExpression(format!(
                    "parameter `{}` of instance `{path}` violates its declared range or has an indeterminate range value",
                    parameter.name
                )),
                parameter.span,
            )
        };
        // Use the digital evaluator for the comparisons, so wide integer
        // overrides and dependent endpoints keep their width and signedness.
        let compare = |left: &Expression, op, right: &Expression| {
            let comparison = Expression::Binary(BinaryExpr {
                op,
                left: Box::new(left.clone()),
                right: Box::new(right.clone()),
                span: parameter.span,
            });
            match crate::canonical_ir::digital_lower::selector_constant(
                &comparison,
                &constants,
                source.time_scale,
            ) {
                Some(crate::numeric_literal::NumericLiteralValue::Integer(bit @ (0 | 1))) => {
                    Ok(bit != 0)
                }
                _ => Err(violation()),
            }
        };
        let value = Expression::Identifier(Identifier {
            name: parameter.name.clone(),
            span: parameter.span,
        });
        // `from` clauses form a union. With no `from`, all values are
        // eligible until a scalar or interval exclusion removes them.
        let mut included = !range.bounds.iter().any(|bound| !bound.excluded);
        for bound in &range.bounds {
            if let (Some(lower), Some(upper)) = (&bound.lower, &bound.upper)
                && !compare(lower, BinaryOp::Lt, upper)?
            {
                return Err(violation());
            }
            let mut inside = true;
            if let Some(lower) = &bound.lower {
                let op = if bound.lower_inclusive {
                    BinaryOp::Ge
                } else {
                    BinaryOp::Gt
                };
                inside &= compare(&value, op, lower)?;
            }
            if let Some(upper) = &bound.upper {
                let op = if bound.upper_inclusive {
                    BinaryOp::Le
                } else {
                    BinaryOp::Lt
                };
                inside &= compare(&value, op, upper)?;
            }
            if inside && bound.excluded {
                return Err(violation());
            }
            included |= inside;
        }
        if !included {
            return Err(violation());
        }
        for excluded in &range.exclude {
            if compare(&value, BinaryOp::Eq, excluded)? {
                return Err(violation());
            }
        }
    }
    Ok(())
}
