//! Tasks and functions (IEEE 1364-2005 section 10, design P2 §4.1).
//!
//! Each routine of each module instance lowers to its own function. A static
//! routine keeps its arguments and variables in signals, which every
//! activation shares (section 10.2.1); an automatic one keeps them in the
//! activation's frame slots. A caller copies the inputs in through the call
//! and reads the outputs back after it: a task enable suspends the caller's
//! frame like a timing control, and a function call is an expression node.
use super::super::digital::{
    DigitalRoutine, DigitalRoutineId, DigitalRoutineKind, DigitalRoutineParam,
    DigitalRoutineStorage, DigitalScopeKind,
};
use super::*;
use crate::ast::{DigitalRoutineType, DigitalRoutineValueKind, DigitalTaskEnable, PortDirection};
use crate::semantic::AnalyzedDigitalRoutine;
use std::collections::BTreeMap;

/// The value a routine argument, result or variable holds.
#[derive(Debug, Clone, Copy)]
pub(super) struct RoutineShape {
    pub real: bool,
    pub two_state: bool,
    pub integer: bool,
    /// Whether the declaration has a range (a `reg` without one is scalar).
    pub packed: bool,
    pub bounds: VectorBounds,
    pub signed: bool,
}

impl ProcessLocal {
    pub(super) fn routine_shape(&self) -> RoutineShape {
        RoutineShape {
            real: self.real,
            two_state: self.two_state,
            integer: self.integer,
            packed: self.packed,
            bounds: self.bounds,
            signed: self.signed,
        }
    }
}

impl RoutineShape {
    pub(super) fn bits(bounds: VectorBounds, signed: bool, two_state: bool) -> Self {
        Self {
            real: false,
            two_state,
            integer: false,
            packed: true,
            bounds,
            signed,
        }
    }

    pub fn width(self) -> u32 {
        if self.real { 0 } else { self.bounds.width() }
    }

    pub fn value_type(self) -> CfgValueType {
        if self.real {
            CfgValueType::Real
        } else {
            CfgValueType::FourState {
                width: self.width(),
            }
        }
    }
}

/// What a call site needs of a routine.
#[derive(Debug, Clone)]
pub(super) struct RoutineSignature {
    generated_path: Option<std::sync::Arc<[SmolStr]>>,
    pub package_alias: bool,
    pub id: DigitalRoutineId,
    pub kind: DigitalRoutineKind,
    pub params: Vec<(PortDirection, RoutineShape)>,
    pub result: Option<RoutineShape>,
}

/// The routines a scope's bodies can call, by name.
pub(super) type RoutineTable = BTreeMap<SmolStr, RoutineSignature>;

/// The table of a body that can call no routine.
pub(super) static NO_ROUTINES: RoutineTable = BTreeMap::new();

pub(super) fn shape(
    ty: &DigitalRoutineType,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Option<RoutineShape> {
    scoped_shape(ty, constants, time_scale, &[])
}

fn scoped_shape(
    ty: &DigitalRoutineType,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    scopes: &[Vec<crate::semantic::AnalyzedProcessLocal>],
) -> Option<RoutineShape> {
    Some(match ty.kind {
        DigitalRoutineValueKind::Real => RoutineShape {
            real: true,
            two_state: false,
            integer: false,
            packed: false,
            bounds: VectorBounds::SCALAR,
            signed: true,
        },
        DigitalRoutineValueKind::Integer => RoutineShape {
            real: false,
            two_state: false,
            integer: true,
            packed: true,
            bounds: INTEGER_BOUNDS,
            signed: true,
        },
        // Section 3.9: `time` is an unsigned 64-bit variable.
        DigitalRoutineValueKind::Time => RoutineShape {
            real: false,
            two_state: false,
            integer: false,
            packed: true,
            bounds: VectorBounds { msb: 63, lsb: 0 },
            signed: false,
        },
        DigitalRoutineValueKind::Reg | DigitalRoutineValueKind::Integral(_) => {
            let bounds = match &ty.range {
                None => VectorBounds::SCALAR,
                Some(range) => {
                    let bound = |expression| match constants::analyzed_selector(
                        expression, constants, time_scale, scopes,
                    )? {
                        crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
                        crate::numeric_literal::NumericLiteralValue::Real(value) => {
                            crate::semantic::SemanticAnalyzer::exact_const_i64(value)
                        }
                    };
                    VectorBounds {
                        msb: bound(&range.msb)?,
                        lsb: bound(&range.lsb)?,
                    }
                }
            };
            if bounds.width() > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH {
                return None;
            }
            RoutineShape {
                real: false,
                two_state: matches!(ty.kind, DigitalRoutineValueKind::Integral(t) if t.is_two_state()),
                integer: false,
                packed: ty.range.is_some(),
                bounds,
                signed: ty.signedness.is_signed(),
            }
        }
    })
}

/// Number the routines of one scope from `next` and type their arguments,
/// before any body is lowered: a body may call any routine of its scope,
/// itself included.
pub(super) fn signatures(
    routines: &[AnalyzedDigitalRoutine],
    next: &mut u32,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    diagnostics: &mut Vec<DigitalLoweringDiagnostic>,
) -> RoutineTable {
    module_signatures(routines, next, constants, time_scale, diagnostics, None)
}

pub(super) fn module_signatures(
    routines: &[AnalyzedDigitalRoutine],
    next: &mut u32,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    diagnostics: &mut Vec<DigitalLoweringDiagnostic>,
    packages: Option<&mut HashMap<SmolStr, DigitalRoutineId>>,
) -> RoutineTable {
    source_signatures(
        routines.iter().map(|analyzed| &analyzed.routine),
        next,
        constants,
        time_scale,
        diagnostics,
        packages,
    )
}

pub(super) fn source_signatures<'a>(
    routines: impl IntoIterator<Item = &'a crate::ast::DigitalRoutine>,
    next: &mut u32,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    diagnostics: &mut Vec<DigitalLoweringDiagnostic>,
    mut packages: Option<&mut HashMap<SmolStr, DigitalRoutineId>>,
) -> RoutineTable {
    let mut table = RoutineTable::new();
    for routine in routines {
        let Some(active) = constants
            .preparing
            .enter(&routine.name, constant_functions::Requirement::Signature)
        else {
            diagnostics.push(DigitalLoweringDiagnostic::refusal(
                format!(
                    "circular dependency in the declaration of function `{}`",
                    routine.name
                ),
                routine.span.into(),
            ));
            continue;
        };
        if let Some(mut signature) = active.signature(&routine.name) {
            // Only a nested constant expression uses a cached signature.
            // Its routine ids belong to the caller's own isolated table.
            debug_assert!(packages.is_none());
            signature.id = DigitalRoutineId(*next);
            *next += 1;
            table.insert(routine.name.clone(), signature);
            continue;
        }
        let mut params = Vec::with_capacity(routine.arguments.len());
        let mut formals = Vec::new();
        let keep_types = routine.language == SourceLanguage::SystemVerilog
            && routine.formal_declarations().any(|(_, scoped)| scoped);
        for (group, scoped) in routine.formal_declarations() {
            let scopes = if scoped {
                std::slice::from_ref(&formals)
            } else {
                &[]
            };
            let ty = &group[0].ty;
            let Some(shape) = scoped_shape(ty, constants, time_scale, scopes) else {
                diagnostics.push(DigitalLoweringDiagnostic::refusal(
                    format!(
                        "the range of argument `{}` must be a constant expression",
                        group[0].name
                    ),
                    group[0].span.into(),
                ));
                continue;
            };
            for arg in group {
                params.push((arg.direction, shape));
                if keep_types {
                    formals.push(crate::semantic::AnalyzedProcessLocal::routine_value(
                        &arg.name,
                        ty,
                        arg.span,
                        shape.packed.then_some(shape.bounds),
                        arg.dynamic_array,
                    ));
                }
            }
        }
        let result = match &routine.kind {
            crate::ast::DigitalRoutineKind::Task | crate::ast::DigitalRoutineKind::VoidFunction => {
                None
            }
            crate::ast::DigitalRoutineKind::Function(ty) => {
                match shape(ty, constants, time_scale) {
                    Some(shape) => Some(shape),
                    None => {
                        diagnostics.push(DigitalLoweringDiagnostic::refusal(
                            format!(
                                "the range of function `{}` must be a constant expression",
                                routine.name
                            ),
                            routine.span.into(),
                        ));
                        continue;
                    }
                }
            }
        };
        // Number definitions, not references. Constant evaluation and the
        // nettype resolver each build their own isolated routine table.
        let mut id = DigitalRoutineId(*next);
        let mut package_alias = false;
        if let (Some(packages), Some(origin)) = (packages.as_deref_mut(), &routine.package_origin) {
            if let Some(&first) = packages.get(origin) {
                id = first;
                package_alias = true;
            } else {
                packages.insert(origin.clone(), id);
            }
        }
        if !package_alias {
            *next += 1;
        }
        let signature = RoutineSignature {
            package_alias,
            generated_path: routine.generated_path.clone(),
            id,
            kind: match routine.kind {
                crate::ast::DigitalRoutineKind::Task => DigitalRoutineKind::Task,
                crate::ast::DigitalRoutineKind::VoidFunction => DigitalRoutineKind::VoidFunction,
                crate::ast::DigitalRoutineKind::Function(_) => DigitalRoutineKind::Function,
            },
            params,
            result,
        };
        if diagnostics.is_empty() {
            active.remember(&routine.name, &signature);
        }
        table.insert(routine.name.clone(), signature);
    }
    table
}

/// A dot inside an escaped name is data, not a scope separator. Only a
/// genuinely generated routine may match more than one path component.
fn routine_at<'a>(table: &'a RoutineTable, parts: &[SmolStr]) -> Option<&'a RoutineSignature> {
    let signature = match parts {
        [] => return None,
        [name] => table.get(name)?,
        _ => table.get(parts.join(".").as_str())?,
    };
    match signature.generated_path.as_deref() {
        None if parts.len() == 1 => Some(signature),
        Some(path) if parts == path => Some(signature),
        _ => None,
    }
}

/// Resolve downward calls and upward references (IEEE 1364-2005 sections
/// 12.5-6). A generated routine is a qualified member of its enclosing
/// module. An instance owns a separate table and separate static storage.
pub(super) fn bind_hierarchical_names(
    digital: &AnalyzedDigital,
    root_name: &str,
    root: &mut RoutineTable,
    instances: &mut [RoutineTable],
) {
    let path_index: HashMap<&str, usize> = digital
        .instances
        .iter()
        .enumerate()
        .map(|(i, instance)| (instance.path.as_str(), i))
        .collect();
    let scopes = std::iter::once(("", &digital.routine_names)).chain(
        digital
            .instances
            .iter()
            .map(|instance| (instance.path.as_str(), &instance.routine_names)),
    );
    let resolve = |prefix: &str, segments: &[SmolStr]| -> Option<&RoutineSignature> {
        let (head, tail) = segments.split_first()?;
        let mut scope = prefix;
        loop {
            let current = path_index.get(scope).copied();
            let module = current.map_or(root_name, |i| digital.instances[i].module.as_str());
            let table = current.map_or(&*root, |i| &instances[i]);
            // Prefer a relative descent, then an explicit name of this
            // instance or its module. The closest enclosing scope wins.
            let qualifies = head == module
                || !scope.is_empty() && scope.rsplit('.').next() == Some(head.as_str());
            for parts in std::iter::once(segments).chain(qualifies.then_some(tail)) {
                if let Some(signature) = routine_at(table, parts) {
                    return Some(signature);
                }
                let mut path = scope.to_owned();
                for (i, part) in parts.iter().take(parts.len().saturating_sub(1)).enumerate() {
                    if !path.is_empty() {
                        path.push('.');
                    }
                    path.push_str(part);
                    if let Some(target) = path_index.get(path.as_str())
                        && let Some(signature) = routine_at(&instances[*target], &parts[i + 1..])
                    {
                        return Some(signature);
                    }
                }
            }
            if scope.is_empty() {
                return None;
            }
            scope = scope.rsplit_once('.').map_or("", |(parent, _)| parent);
        }
    };
    let mut bound = Vec::new();
    for (scope, (prefix, names)) in scopes.enumerate() {
        for (symbol, segments) in names {
            if let Some(signature) = resolve(prefix, segments) {
                bound.push((scope, symbol.clone(), signature.clone()));
            }
        }
    }
    for (scope, symbol, signature) in bound {
        let table = match scope {
            0 => &mut *root,
            scope => &mut instances[scope - 1],
        };
        table.insert(symbol, signature);
    }
}

/// A routine of another top-level module that this plan's hierarchical names
/// call (IEEE 1364-2005 section 12.5). The plan calls a stand-in of the same
/// signature, and linking the roots binds every call to the routine itself, so
/// a call runs there, in that module's scope and storage, as a local one does.
pub(super) struct StandIn {
    signature: RoutineSignature,
    arguments: Vec<SmolStr>,
    name: SmolStr,
    root: SmolStr,
    path: SmolStr,
    span: Span,
}

/// Give each scope's table the routines of other top-level modules that its
/// hierarchical names call: one stand-in per routine, however many scopes
/// name it, numbered from `next`, after every routine of this plan.
pub(super) fn bind_top_level_names(
    digital: &AnalyzedDigital,
    next: &mut u32,
    constants: &ResolvedConstants,
    root: &mut RoutineTable,
    instances: &mut [RoutineTable],
    diagnostics: &mut Vec<DigitalLoweringDiagnostic>,
) -> Vec<StandIn> {
    let mut stand_ins: Vec<StandIn> = Vec::new();
    let mut named: HashMap<(SmolStr, SmolStr), usize> = HashMap::new();
    let scopes = std::iter::once(&digital.top_level_references).chain(
        digital
            .instances
            .iter()
            .map(|instance| &instance.top_level_references),
    );
    for (scope, references) in scopes.enumerate() {
        for (symbol, reference) in references {
            let Some(routine) = &reference.routine else {
                continue;
            };
            let key = (reference.root.clone(), reference.path.clone());
            let index = match named.get(&key) {
                Some(&index) => index,
                None => {
                    // Its ranges are already closed, so no scope's constants
                    // change its shape.
                    let analyzed = AnalyzedDigitalRoutine {
                        routine: (**routine).clone(),
                        suspends: false,
                    };
                    let table = signatures(
                        std::slice::from_ref(&analyzed),
                        next,
                        constants,
                        digital.time_scale,
                        diagnostics,
                    );
                    let Some(signature) = table.into_values().next() else {
                        continue;
                    };
                    stand_ins.push(StandIn {
                        signature,
                        arguments: routine
                            .arguments
                            .iter()
                            .map(|argument| argument.name.clone())
                            .collect(),
                        name: format!("{}.{}", reference.root, reference.path).into(),
                        root: reference.root.clone(),
                        path: reference.path.clone(),
                        span: reference.span,
                    });
                    named.insert(key, stand_ins.len() - 1);
                    stand_ins.len() - 1
                }
            };
            let table = match scope {
                0 => &mut *root,
                scope => &mut instances[scope - 1],
            };
            table.insert(symbol.clone(), stand_ins[index].signature.clone());
        }
    }
    stand_ins
}

/// Append each stand-in to the plan's routines, whose ids it continues: it
/// takes its arguments in frame slots and returns at once, since linking
/// binds every call to it elsewhere. Returns what each stands for.
pub(super) fn push_stand_ins(
    stand_ins: Vec<StandIn>,
    scope: super::super::digital::DigitalScopeId,
    time_scale: crate::time_scale::ModuleTimeScale,
    routines: &mut Vec<DigitalRoutine>,
    diagnostics: &mut Vec<DigitalLoweringDiagnostic>,
) -> Vec<super::super::digital::DigitalExternalRoutine> {
    let mut external = Vec::with_capacity(stand_ins.len());
    for stand_in in stand_ins {
        let StandIn {
            signature,
            arguments,
            name,
            root,
            path,
            span,
        } = stand_in;
        if routines.len() != signature.id.index() {
            diagnostics.push(DigitalLoweringDiagnostic::invariant(
                format!("the stand-in for `{name}` does not follow the plan's routines"),
                span.into(),
            ));
            continue;
        }
        let mut builder = ProcessBuilder::new();
        let entry = builder.create_block();
        builder.seal_block(entry);
        builder.set_terminator(entry, CfgTerminator::Return);
        let function = match builder.finish(entry) {
            Ok(function) => function,
            Err(error) => {
                diagnostics.push(DigitalLoweringDiagnostic::invariant(
                    format!("the stand-in for `{name}` is an invalid graph: {error}"),
                    span.into(),
                ));
                continue;
            }
        };
        let mut frame_slots = Vec::new();
        let mut two_state_slots = Vec::new();
        let mut slot = |shape: RoutineShape| {
            extend_domains(
                &mut two_state_slots,
                frame_slots.len(),
                frame_slots.len() + 1,
                shape.two_state,
            );
            frame_slots.push(shape.value_type());
            DigitalRoutineStorage::Slot(frame_slots.len() as u32 - 1)
        };
        let params = arguments
            .into_iter()
            .zip(&signature.params)
            .map(|(argument, &(direction, shape))| DigitalRoutineParam {
                name: argument,
                direction,
                storage: slot(shape),
                value_type: shape.value_type(),
                signed: shape.signed,
                two_state: shape.two_state,
            })
            .collect();
        let result = signature.result.map(|shape| DigitalRoutineParam {
            name: name.clone(),
            direction: PortDirection::Output,
            storage: slot(shape),
            value_type: shape.value_type(),
            signed: shape.signed,
            two_state: shape.two_state,
        });
        routines.push(DigitalRoutine {
            id: signature.id,
            name,
            kind: signature.kind,
            automatic: true,
            function,
            params,
            result,
            frame_slots,
            two_state_slots,
            scope,
            time_scale,
            span: span.into(),
        });
        external.push(super::super::digital::DigitalExternalRoutine {
            routine: signature.id,
            root,
            name: path,
        });
    }
    external
}

fn extend_domains(domains: &mut Vec<bool>, start: usize, end: usize, two_state: bool) {
    if two_state || !domains.is_empty() {
        domains.resize(start, false);
        domains.resize(end, two_state);
    }
}

/// The signal a static routine variable lives in.
fn static_signal(
    signals: &mut Vec<DigitalSignal>,
    name: String,
    shape: RoutineShape,
    span: Span,
) -> DigitalSignalId {
    let mut storage_name = name;
    while signals.iter().any(|signal| signal.name == storage_name) {
        storage_name.insert(0, '$');
    }
    let id = DigitalSignalId::from(signals.len());
    signals.push(DigitalSignal {
        synthetic: true,
        local: None,
        initial_value: None,
        id,
        name: storage_name.into(),
        kind: if shape.real {
            DigitalSignalKind::Real(DigitalRealResolution::Single)
        } else if shape.two_state {
            DigitalSignalKind::TwoState
        } else {
            DigitalSignalKind::FourState
        },
        nettype: false,
        width: shape.width(),
        bounds: (!shape.real && shape.packed).then_some((shape.bounds.msb, shape.bounds.lsb)),
        signed: shape.signed,
        integer: shape.integer,
        procedurally_assignable: true,
        input_variable: false,
        sv_word: false,
        sv_layout: None,
        event: false,
        span: span.into(),
        origin: None,
    });
    id
}

/// Everything one scope's bodies are lowered against.
pub(super) struct RoutineScope<'a> {
    pub signals: &'a mut Vec<DigitalSignal>,
    pub declared_arrays: &'a mut Vec<super::super::digital::DigitalArray>,
    pub arrays: &'a HashMap<DigitalSignalId, super::super::digital::DigitalArray>,
    pub index: &'a HashMap<&'a str, DigitalSignalId>,
    pub array_names: &'a HashSet<SmolStr>,
    pub constants: &'a ResolvedConstants,
    pub analog_variables: &'a HashMap<SmolStr, AnalogVariable>,
    pub probes: &'a mut Vec<DigitalAnalogProbe>,
    pub time_scale: crate::time_scale::ModuleTimeScale,
    pub calls: &'a mut PlanCalls,
    pub scope: &'a ScopeFrame,
    pub routines: &'a RoutineTable,
    /// The prefix of the scope's elaborated signal names: empty for the
    /// root, `path.` for an instance.
    pub prefix: &'a str,
    /// Lower for a constant function call (section 10.4.5): every variable
    /// in a frame slot, and nothing that runs during simulation.
    pub constant: bool,
    /// The storage hierarchical references gave this scope's routine items,
    /// by `(routine, item)` (section 12.5); such an item lives there.
    pub local_storage: &'a HashMap<(SmolStr, SmolStr), DigitalSignalId>,
    /// The driver array of a nettype resolution function, when that is
    /// what is being lowered (section 6.6.7); see
    /// [`super::ProcessLowerer::driver_array`].
    pub driver_array: Option<(SmolStr, RoutineShape)>,
}

/// Lower one routine of a scope.
pub(super) fn lower_routine(
    analyzed: &AnalyzedDigitalRoutine,
    scope: RoutineScope<'_>,
) -> Result<DigitalRoutine, Vec<DigitalLoweringDiagnostic>> {
    let routine = &analyzed.routine;
    let Some(signature) = scope.routines.get(&routine.name).cloned() else {
        // Its signature was refused, and that refusal is already reported.
        return Err(Vec::new());
    };
    let RoutineScope {
        signals,
        declared_arrays,
        arrays,
        index,
        array_names,
        constants,
        analog_variables,
        probes,
        time_scale,
        calls,
        scope,
        routines,
        prefix,
        constant,
        local_storage,
        driver_array,
    } = scope;
    let mut lowerer = ProcessLowerer {
        calls: calls.tables_for(Some(scope)),
        analog_local_inputs: HashMap::new(),
        process: None,
        routines,
        local_arrays: Vec::new(),
        constant_expression: constant,
        sv_visible_through: (routine.language == SourceLanguage::SystemVerilog).then_some(u32::MAX),
        time_scale,
        signals,
        arrays,
        index,
        array_names,
        constants,
        analog_variables,
        probes,
        builder: ProcessBuilder::new(),
        diagnostics: Vec::new(),
        locals: Vec::new(),
        scopes: Vec::new(),
        static_scopes: HashMap::new(),
        static_local_count: 0,
        block_path: Vec::new(),
        named_locals: Vec::new(),
        driver_array,
    };
    let kind = if routine.is_function() {
        DigitalScopeKind::Function
    } else {
        DigitalScopeKind::Task
    };
    let routine_scope = lowerer.enter_scope(&routine.name, kind);
    let entry = lowerer.builder.create_block();
    lowerer.builder.seal_block(entry);

    // The arguments, the function's result and the routine's variables form
    // the outermost declarative region of the body (section 10.2.1).
    lowerer.scopes.push(Vec::new());
    let mut params = Vec::with_capacity(routine.arguments.len());
    for (argument, (_, shape)) in routine.arguments.iter().zip(&signature.params) {
        let local = lowerer.declare_routine_local(entry, &argument.name, *shape, argument.span);
        params.push((argument.name.clone(), argument.direction, local, *shape));
    }
    let result = signature.result.map(|shape| {
        (
            routine.name.clone(),
            lowerer.declare_routine_local(entry, &routine.name, shape, routine.span),
            shape,
        )
    });
    let variables = crate::ast::DigitalBlock {
        name: None,
        variables: routine.variables.clone(),
        digital_variables: routine.digital_variables.clone(),
        statements: Vec::new(),
        span: routine.span,
    };
    lowerer.declare_block_locals(entry, &variables);
    lowerer.initialize_static_locals(entry, &routine.body);
    lowerer.static_local_count = lowerer.locals.len();

    // Every named variable of the body, at any depth, moves to the routine's
    // storage before any statement is lowered.
    let mut frame_slots = Vec::new();
    let mut two_state_slots = Vec::new();
    let path = format!("{prefix}{}", routine.name);
    // An item a hierarchical reference names keeps the storage the reference
    // gave it; the routine's outermost declaration of the name is the item.
    let mut referenced = HashSet::new();
    for id in 0..lowerer.locals.len() {
        let local = &lowerer.locals[id];
        let Some(name) = local.name.clone() else {
            continue;
        };
        if local.shared.is_some() {
            continue;
        }
        let shape = local.routine_shape();
        if routine.automatic
            || constant
            || local.loop_index
            || local.const_lifetime == Some(crate::ast::ConstLifetime::Automatic)
        {
            let count = local
                .frame_array
                .as_deref()
                .map_or(1, |array| array.layout.len());
            let Some(end) = frame_slots
                .len()
                .checked_add(count)
                .filter(|end| u32::try_from(*end).is_ok())
            else {
                lowerer.error("automatic variables exceed frame slot capacity", local.span);
                continue;
            };
            lowerer.locals[id].slot = Some(frame_slots.len() as u32);
            if let Some(array) = &mut lowerer.locals[id].frame_array {
                array.whole_values = routine.language == crate::ast::SourceLanguage::SystemVerilog;
            }
            extend_domains(
                &mut two_state_slots,
                frame_slots.len(),
                end,
                shape.two_state,
            );
            frame_slots.resize(end, shape.value_type());
        } else if local.frame_array.is_some() {
            let array = lowerer.locals[id]
                .frame_array
                .take()
                .expect("declared array");
            lowerer.store_array(DigitalLocalId::from(id), *array, None, &path);
        } else {
            let span = local.span;
            let signal = match local_storage
                .get(&(routine.name.clone(), name.clone()))
                .filter(|_| referenced.insert(name.clone()))
            {
                Some(&signal) => {
                    let storage = &lowerer.signals[usize::from(signal)];
                    if storage.width != shape.width()
                        || storage.kind.is_real() != shape.real
                        || storage.kind.is_two_state() != shape.two_state
                        || storage.signed != shape.signed
                    {
                        lowerer.invariant(
                            "a routine item's referenced storage differs from its declaration",
                            span,
                        );
                    }
                    signal
                }
                None => static_signal(lowerer.signals, format!("{path}.{name}"), shape, span),
            };
            lowerer.locals[id].shared = Some(signal);
        }
    }
    let storage = |lowerer: &ProcessLowerer<'_>, local: DigitalLocalId| {
        let local = &lowerer.locals[usize::from(local)];
        match (local.shared, local.slot) {
            (Some(signal), _) => DigitalRoutineStorage::Signal(signal),
            (None, Some(slot)) => DigitalRoutineStorage::Slot(slot),
            (None, None) => unreachable!("every routine variable has storage"),
        }
    };
    let params: Vec<_> = params
        .into_iter()
        .map(|(name, direction, local, shape)| DigitalRoutineParam {
            name,
            direction,
            storage: storage(&lowerer, local),
            value_type: shape.value_type(),
            signed: shape.signed,
            two_state: shape.two_state,
        })
        .collect();
    let result_local = result.as_ref().map(|(_, local, _)| *local);
    let result = result.map(|(name, local, shape)| DigitalRoutineParam {
        name,
        direction: PortDirection::Output,
        storage: storage(&lowerer, local),
        value_type: shape.value_type(),
        signed: shape.signed,
        two_state: shape.two_state,
    });

    lowerer.calls.threads.routine = Some(super::disable::RoutineExit {
        routine: signature.id,
        function: routine.is_function(),
        automatic_blocks: routine.automatic && routine.language == SourceLanguage::SystemVerilog,
        result: result_local,
        exit: None,
    });
    lowerer.initialize_block_locals(entry, &variables, true);
    let exit = lowerer.statement(entry, &routine.body);
    // A task that disables itself returns from here, as its end does.
    match lowerer
        .calls
        .threads
        .routine
        .take()
        .and_then(|routine| routine.exit)
    {
        Some(ret) => {
            lowerer.builder.set_terminator(
                exit,
                CfgTerminator::Jump {
                    target: ret,
                    args: Vec::new(),
                },
            );
            lowerer.builder.set_terminator(ret, CfgTerminator::Return);
        }
        None => lowerer.builder.set_terminator(exit, CfgTerminator::Return),
    }
    lowerer.scopes.pop();
    lowerer.leave_named_scope();
    lowerer.builder.seal_all_blocks();
    if !lowerer.diagnostics.is_empty() {
        return Err(lowerer.diagnostics);
    }
    let Some(routine_scope) = routine_scope else {
        return Err(vec![DigitalLoweringDiagnostic::invariant(
            "a routine was lowered outside any module scope",
            routine.span.into(),
        )]);
    };
    calls.absorb(
        lowerer.calls,
        super::disable::DisableOwner::Routine(signature.id),
    );
    let function = lowerer.builder.finish(entry).map_err(|error| {
        vec![DigitalLoweringDiagnostic::invariant(
            format!(
                "lowering `{}` produced an invalid graph: {error}",
                routine.name
            ),
            routine.span.into(),
        )]
    })?;
    declared_arrays.extend(lowerer.local_arrays);
    Ok(DigitalRoutine {
        id: signature.id,
        name: routine.name.clone(),
        kind: signature.kind,
        automatic: routine.automatic || constant,
        function,
        params,
        result,
        frame_slots,
        two_state_slots,
        scope: routine_scope,
        time_scale,
        span: routine.span.into(),
    })
}

impl ProcessLowerer<'_> {
    /// `wait (condition) statement` (IEEE 1364-2005 section 9.7.6): go on at
    /// once when the condition is true, otherwise wait for its value to change
    /// and test it again. An `x` or `z` condition is not true.
    pub(super) fn wait_statement(
        &mut self,
        block: BlockId,
        wait: &crate::ast::DigitalWaitStatement,
    ) -> BlockId {
        if self.calls.icarus_extensions && constants::constant_wait_blocked(self, &wait.condition) {
            self.compatibility_warning(
                wait.span,
                "wait expression is constant false.\nThe statement will block permanently.",
            );
        }
        let header = self.builder.create_block();
        self.builder.set_terminator(
            block,
            CfgTerminator::Jump {
                target: header,
                args: Vec::new(),
            },
        );
        let condition = self.condition(header, &wait.condition);
        let waiting = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_terminator(
            header,
            CfgTerminator::Branch {
                condition,
                then_target: done,
                then_args: Vec::new(),
                else_target: waiting,
                else_args: Vec::new(),
            },
        );
        self.builder.seal_block(waiting);
        self.builder.seal_block(done);
        let control = crate::ast::TimingControl::Event(crate::ast::EventControl {
            repeat: None,
            sensitivity: crate::ast::Sensitivity::Explicit(vec![crate::ast::EventTerm {
                edge: None,
                signal: wait.condition.clone(),
                span: wait.condition.span(),
            }]),
            span: wait.span,
        });
        let resume = self.wait(waiting, &control, None, &mut []);
        self.builder.set_terminator(
            resume,
            CfgTerminator::Jump {
                target: header,
                args: Vec::new(),
            },
        );
        self.builder.seal_block(header);
        match &wait.statement {
            Some(statement) => self.statement(done, statement),
            None => done,
        }
    }

    /// `fork ... join` (section 9.8.2): each statement is a branch block that
    /// ends its thread with `Return`, and the forking thread waits at the
    /// join. A branch reads and writes its parent's variables through
    /// storage, which is why a process with a `fork` keeps every named
    /// variable in signals.
    pub(super) fn fork_statement(
        &mut self,
        block: BlockId,
        fork: &crate::ast::DigitalBlock,
    ) -> BlockId {
        let Some(scope) = self.static_scopes.get(&fork.span).cloned() else {
            self.invariant("fork block has no prepared declaration scope", fork.span);
            return block;
        };
        let block = self.enter_block_locals(block, fork, scope);
        let named = fork.name.as_ref().map(|name| {
            let scope = self.enter_scope(name, DigitalScopeKind::Block);
            (scope.is_some(), self.open_unwind(scope, name, true))
        });
        // A branch is a thread of its own. A disabled block around the fork,
        // or the fork itself, is left by unwinding the forking thread, which
        // ends the branches, so no branch tests for it or jumps out of it.
        let around = self.hide_unwinding();
        let mut branches = Vec::with_capacity(fork.statements.len());
        for statement in &fork.statements {
            let entry = self.builder.create_block();
            self.builder.seal_block(entry);
            let exit = self.statement(entry, statement);
            self.builder.set_terminator(exit, CfgTerminator::Return);
            branches.push(entry);
        }
        self.restore_unwinding(around);
        let mut join = self.suspend(block, DigitalWait::Fork { branches }, &mut []);
        if let Some((entered, unwinds)) = named {
            if unwinds {
                join = self.close_unwind(join);
            }
            if entered {
                self.leave_named_scope();
            }
        }
        self.scopes.pop();
        join
    }

    /// `-> event` (section 9.7.3). A named event is a one-bit variable that
    /// starts at 0, so toggling it is a value change that wakes every process
    /// waiting on `@event`, now, in the active region.
    pub(super) fn event_trigger(
        &mut self,
        block: BlockId,
        trigger: &crate::ast::DigitalEventTrigger,
    ) -> BlockId {
        let source = match &trigger.target {
            DigitalLValue::Identifier { name, span } => {
                Expression::Identifier(crate::ast::Identifier {
                    name: name.clone(),
                    span: *span,
                })
            }
            DigitalLValue::ArraySelect(access) => {
                Expression::Digital(crate::ast::DigitalExpr::ArraySelect(access.clone()))
            }
            _ => {
                self.error(
                    "`->` names an event or an element of an event array",
                    trigger.span,
                );
                return block;
            }
        };
        let current = self.expression(block, &source);
        let width = self.value_width(current);
        // Local slots start at X. Case comparison makes the first trigger
        // observable even there, then alternates 0 and 1 on each trigger.
        let zero = self.builder.push(
            block,
            CfgValueType::FourState { width },
            CfgValueKind::FourStateConstant(super::FourStateValue::zero(width)),
        );
        let toggled = self.builder.push(
            block,
            CfgValueType::FourState { width: 1 },
            CfgValueKind::DigitalCaseMatch {
                selector: current,
                label: zero,
                kind: super::DigitalCaseMatch::Exact,
                signed: false,
            },
        );
        self.write(block, &trigger.target, toggled, false);
        block
    }

    /// Declare an argument or a function's result as a local of `shape`.
    fn declare_routine_local(
        &mut self,
        block: BlockId,
        name: &SmolStr,
        shape: RoutineShape,
        span: Span,
    ) -> DigitalLocalId {
        let local = if shape.real {
            self.declare_real_local(block, Some(name.clone()), span, None)
        } else {
            self.declare_local(block, Some(name.clone()), shape, span, None)
        };
        let declared = &mut self.locals[usize::from(local)];
        declared.integer = shape.integer;
        declared.packed = shape.packed;
        local
    }

    /// The routine a call names, when it names one of this scope's.
    pub(super) fn user_routine(&self, name: &str) -> Option<&RoutineSignature> {
        self.routines.get(name)
    }

    /// The function a call expression names, unless the front end resolved
    /// it to a built-in.
    pub(super) fn user_function(&self, call: &crate::ast::CallExpr) -> Option<&RoutineSignature> {
        (!call.resolved_builtin)
            .then(|| self.user_routine(&call.name))
            .flatten()
            .filter(|signature| signature.kind == DigitalRoutineKind::Function)
    }

    /// One input argument, converted to the argument's type the way an
    /// assignment converts (section 10.2.2).
    fn routine_argument(
        &mut self,
        block: BlockId,
        shape: RoutineShape,
        argument: &Expression,
    ) -> ValueId {
        if shape.real {
            return self.real_expression(block, argument);
        }
        // The assignment context widens the operands; the argument itself
        // then truncates or zero-fills to its declared width (section 5.2.1).
        let value = self.assigned_value(
            block,
            argument,
            AssignmentSize {
                width: shape.width(),
                packed: shape.packed,
            },
        );
        if self.value_width(value) == shape.width() {
            value
        } else {
            self.resize(block, value, shape.width(), false)
        }
    }

    /// Ordinary selectors are resolved again on copy-out. A call or
    /// update in an index must run only once, even if a task suspends.
    fn output_argument(
        &mut self,
        block: BlockId,
        direction: PortDirection,
        shape: RoutineShape,
        argument: &Expression,
        target: &mut DigitalLValue,
    ) -> Option<ValueId> {
        let capture = !matches!(
            target,
            DigitalLValue::Identifier { .. } | DigitalLValue::PartSelect { .. }
        ) && indexed_updates::selector_may_have_effects(argument);
        if capture {
            self.capture_output_selectors(block, target);
        }
        if direction != PortDirection::Inout {
            return None;
        }
        if !capture {
            return Some(self.routine_argument(block, shape, argument));
        }
        let read = target.read_with_view(argument);
        Some(self.routine_argument(block, shape, &read))
    }

    /// A user function call (section 10.4.3), typed by the function's result.
    pub(super) fn function_call_value(
        &mut self,
        block: BlockId,
        call: &crate::ast::CallExpr,
    ) -> ValueId {
        let Some(signature) = self.user_function(call).cloned() else {
            self.invariant("a function call names no function", call.span);
            return self.unknown(1);
        };
        self.lower_function_call(block, &signature, &call.name, &call.args, call.span)
    }

    /// Void functions use the same synchronous call and copy-out path,
    /// with an effect token in place of a readable return value.
    fn lower_function_call(
        &mut self,
        block: BlockId,
        signature: &RoutineSignature,
        name: &SmolStr,
        actuals: &[Expression],
        span: Span,
    ) -> ValueId {
        let width = signature.result.map_or(1, |r| r.width().max(1));
        if actuals.len() != signature.params.len() {
            self.error(
                format!(
                    "function `{}` takes {} argument(s)",
                    name,
                    signature.params.len()
                ),
                span,
            );
            return self.unknown(width);
        }
        // IEEE 1800-2017 section 13.4 permits copy-out on a procedural
        // function call. Keep any captured indices alive until copy-back.
        let mut args = Vec::with_capacity(actuals.len());
        let mut outputs = Vec::new();
        for ((direction, shape), argument) in signature.params.iter().zip(actuals) {
            if *direction == PortDirection::Input {
                args.push(self.routine_argument(block, *shape, argument));
                continue;
            }
            if self.constant_expression || self.calls.observing || self.calls.stack.is_empty() {
                self.error(format!("function `{}` with output or inout arguments requires a procedural context",name),span);
                return self.unknown(width);
            }
            let Some(mut target) =
                crate::semantic::digital_routines::expression_as_lvalue(argument)
            else {
                self.error(
                    "an output or inout argument must name variable storage",
                    argument.span(),
                );
                if !outputs.is_empty() {
                    self.scopes.pop();
                }
                return self.unknown(width);
            };
            if outputs.is_empty() {
                self.scopes.push(Vec::new());
            }
            args.extend(self.output_argument(block, *direction, *shape, argument, &mut target));
            outputs.push((*shape, target, argument.is_real_member()));
        }
        let returned = self.builder.push(
            block,
            signature
                .result
                .map_or(CfgValueType::Effect, RoutineShape::value_type),
            CfgValueKind::DigitalCall {
                routine: signature.id,
                args,
            },
        );
        if !outputs.is_empty() {
            self.copy_back(block, &outputs);
            self.scopes.pop();
        }
        returned
    }

    /// A task enable (section 10.2.2): copy the inputs in, suspend the frame
    /// until the task ends, and copy the outputs back if it completed.
    pub(super) fn task_enable(&mut self, block: BlockId, enable: &DigitalTaskEnable) -> BlockId {
        let Some(signature) = self
            .user_routine(&enable.name)
            .filter(|signature| signature.kind != DigitalRoutineKind::Function)
            .cloned()
        else {
            // Report the failed source lookup without exposing parser symbols.
            let message = if crate::ast::is_reference_symbol(&enable.name) {
                "the hierarchical task name does not resolve to a task in this design (IEEE 1364-2005 sections 12.5 and 12.6)".to_owned()
            } else {
                format!("`{}` is not a task of this scope", enable.name)
            };
            self.error(message, enable.span);
            return block;
        };
        if signature.kind == DigitalRoutineKind::VoidFunction {
            self.lower_function_call(block, &signature, &enable.name, &enable.args, enable.span);
            return block;
        }
        if enable.args.len() != signature.params.len() {
            self.error(
                format!(
                    "task `{}` takes {} argument(s)",
                    enable.name,
                    signature.params.len()
                ),
                enable.span,
            );
            return block;
        }
        let mut args = Vec::new();
        let mut outputs = Vec::new();
        for ((direction, shape), argument) in signature.params.iter().zip(&enable.args) {
            if *direction == PortDirection::Input {
                args.push(self.routine_argument(block, *shape, argument));
                continue;
            }
            let Some(mut target) =
                crate::semantic::digital_routines::expression_as_lvalue(argument)
            else {
                self.error(
                    "an output or inout argument must be a variable or a select of one",
                    argument.span(),
                );
                if !outputs.is_empty() {
                    self.scopes.pop();
                }
                return block;
            };
            // suspend carries in-scope locals into the resume block.
            if outputs.is_empty() {
                self.scopes.push(Vec::new());
            }
            args.extend(self.output_argument(block, *direction, *shape, argument, &mut target));
            outputs.push((*shape, target, argument.is_real_member()));
        }
        let ret = self.suspend(
            block,
            DigitalWait::Call {
                routine: signature.id,
                args,
            },
            &mut [],
        );
        if outputs.is_empty() {
            return ret;
        }
        // Section 10.3 leaves a disabled task's outputs unspecified; RSpice
        // copies nothing back (design P2 §4.1).
        let completed = self.builder.push(
            ret,
            CfgValueType::FourState { width: 1 },
            CfgValueKind::DigitalRoutineCompleted,
        );
        let copy = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.set_terminator(
            ret,
            CfgTerminator::Branch {
                condition: completed,
                then_target: copy,
                then_args: Vec::new(),
                else_target: join,
                else_args: Vec::new(),
            },
        );
        self.builder.seal_block(copy);
        self.copy_back(copy, &outputs);
        self.scopes.pop();
        self.builder.set_terminator(
            copy,
            CfgTerminator::Jump {
                target: join,
                args: Vec::new(),
            },
        );
        self.builder.seal_block(join);
        join
    }

    /// The return buffer belongs to the most recent completed routine.
    /// Snapshot it into SSA before writing any target. Evaluating a task
    /// target can itself call another function with output arguments.
    fn copy_back(&mut self, copy: BlockId, outputs: &[(RoutineShape, DigitalLValue, bool)]) {
        let values: Vec<_> = outputs
            .iter()
            .enumerate()
            .map(|(index, (shape, ..))| {
                self.builder.push(
                    copy,
                    shape.value_type(),
                    CfgValueKind::DigitalRoutineOutput {
                        index: index as u32,
                    },
                )
            })
            .collect();
        for ((shape, target, real_member), value) in outputs.iter().zip(values) {
            let target_real = *real_member || self.lvalue_is_real(target);
            let value = if shape.real == target_real {
                value
            } else if shape.real {
                let width = self.lvalue_width(target);
                self.builder.push(
                    copy,
                    CfgValueType::FourState { width },
                    CfgValueKind::DigitalRealToInteger {
                        input: value,
                        width,
                    },
                )
            } else {
                self.builder.push(
                    copy,
                    CfgValueType::Real,
                    CfgValueKind::DigitalIntegerToReal {
                        input: value,
                        signed: shape.signed,
                    },
                )
            };
            let value = if shape.real || target_real {
                value
            } else {
                let width = self.lvalue_width(target);
                self.resize(copy, value, width, shape.signed)
            };
            self.write_storage_view(copy, target, value, *real_member);
        }
    }
}
