//! The resolution functions of user-defined nettypes (IEEE 1800-2017 section 6.6.7).
//!
//! A resolution function is not one of the design's routines, so it is not
//! lowered as one. Nothing in a process calls it; the kernel enters it while
//! resolving a net, hands it the values of that net's drivers, and takes the
//! value it returns as the net's. That makes it a *pure* function of its
//! driver values, and it is lowered the way a constant function call is
//! (section 13.4.3): against no signals, no arrays and no parameters, with
//! every variable in a frame slot so each call starts from fresh ones. A body
//! that reads a net, writes anything, or suspends is refused here rather than
//! left to answer differently on different calls.
//!
//! The driver array is not an argument of the lowered function. Its one
//! argument is dropped before the body is lowered and its name is handed to
//! the lowerer instead, which turns `drivers[i]` into
//! [`CfgValueKind::DigitalResolverDriver`] and `drivers.size()` into
//! `DigitalResolverDriverCount`: the drivers of a net belong to the kernel,
//! which answers both at the call.
use super::super::digital::{DigitalRealResolver, DigitalRealResolverId, DigitalScopeId};
use super::routines::{RoutineScope, lower_routine, signatures};
use super::*;
use crate::ast::NettypeResolver;
use crate::semantic::AnalyzedDigitalRoutine;

/// A resolver is closed over its argument. Refuse ranges that would
/// require a caller's parameter environment instead of guessing a width.
pub(crate) fn matches_resolver_type(
    data: &crate::ast::SvPackedType,
    ty: &crate::ast::DigitalRoutineType,
) -> bool {
    if data.record != ty.record {
        return false;
    }
    let expected = crate::ast::DigitalRoutineType {
        record: None,
        named: None,
        kind: crate::ast::DigitalRoutineValueKind::Integral(data.integral),
        signedness: data.signedness,
        range: data.range.clone(),
    };
    let constants = ResolvedConstants::default();
    let shape = |ty| routines::shape(ty, &constants, Default::default());
    matches!((shape(&expected), shape(ty)), (Some(a), Some(b))
        if !b.real && a.two_state == b.two_state && a.packed == b.packed
            && a.bounds == b.bounds && a.signed == b.signed)
}

/// Lower every resolution function `scopes` name, and answer, for each
/// scope, where each of its nettypes' functions landed.
///
/// One entry per *function*, not per scope that uses it: a nettype declared
/// in a package resolves the same way wherever it is used, and a parent net
/// tied to a child's port of the same nettype has to carry the same identity
/// as that port, or the two read as nets of different kinds and the tie is
/// refused. So the same function, named the same way and written in the same
/// place, is lowered once and shared.
pub(super) fn lower_all<'s>(
    scopes: impl IntoIterator<Item = &'s [NettypeResolver]>,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<
    (Vec<DigitalRealResolver>, Vec<Vec<DigitalRealResolverId>>),
    Vec<DigitalLoweringDiagnostic>,
> {
    let mut lowered = Vec::new();
    let mut maps = Vec::new();
    let mut shared: HashMap<(SmolStr, crate::source::Span), DigitalRealResolverId> = HashMap::new();
    let mut diagnostics = Vec::new();
    for scope in scopes {
        let mut map = Vec::with_capacity(scope.len());
        for resolver in scope {
            let key = (resolver.name.clone(), resolver.function.span);
            if let Some(&id) = shared.get(&key) {
                map.push(id);
                continue;
            }
            // Recorded before the lowering, so a function the whole design
            // shares is refused once rather than once per use. The identity
            // a refused function took is never read: the plan is refused.
            let id = DigitalRealResolverId(lowered.len() as u32);
            shared.insert(key, id);
            map.push(id);
            match lower_one(id, resolver, time_scale) {
                Ok(resolver) => lowered.push(resolver),
                Err(refusals) => diagnostics.extend(refusals),
            }
        }
        maps.push(map);
    }
    if diagnostics.is_empty() {
        Ok((lowered, maps))
    } else {
        Err(diagnostics)
    }
}

/// Lower one resolution function under the identity `id`.
fn lower_one(
    id: DigitalRealResolverId,
    resolver: &NettypeResolver,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<DigitalRealResolver, Vec<DigitalLoweringDiagnostic>> {
    let drivers = resolver.drivers().clone();
    // The driver array is read through the kernel, so the lowered function
    // takes no argument at all; dropping it here is what keeps its name from
    // becoming a variable the body could assign.
    let mut source = resolver.function.clone();
    source.arguments.clear();
    // Fresh variables per call, as a constant function's are: a resolution
    // function may be entered again while settling the same net, and one
    // that kept its locals between calls would answer from the last call's.
    source.automatic = true;
    let analyzed = AnalyzedDigitalRoutine {
        routine: source,
        suspends: false,
    };
    let name = resolver.name.clone();
    let refuse = |diagnostics: Vec<DigitalLoweringDiagnostic>| {
        let mut diagnostics = diagnostics;
        for diagnostic in &mut diagnostics {
            diagnostic.diagnostic.message = format!(
                "the resolution function `{name}` of a nettype: {}",
                diagnostic.diagnostic.message
            );
        }
        diagnostics
    };

    let constants = ResolvedConstants::default();
    let mut diagnostics = Vec::new();
    let table = signatures(
        std::slice::from_ref(&analyzed),
        &mut 0,
        &constants,
        time_scale,
        &mut diagnostics,
    );
    if !diagnostics.is_empty() {
        return Err(refuse(diagnostics));
    }
    let shape = table[&analyzed.routine.name]
        .result
        .expect("checked resolution function");
    let mut signals = Vec::new();
    let mut probes = Vec::new();
    let arrays = HashMap::new();
    let index = HashMap::new();
    let array_names = HashSet::new();
    let analog_variables = HashMap::new();
    let mut calls = PlanCalls {
        disabled: std::sync::Arc::new(super::disable::disabled_names(std::iter::once(
            &analyzed.routine.body,
        ))),
        ..PlanCalls::default()
    };
    let scope = ScopeFrame {
        id: DigitalScopeId(0),
        path: SmolStr::default(),
        module: SmolStr::default(),
        cell: SmolStr::default(),
        name: SmolStr::default(),
        time_scale,
    };
    let routine = lower_routine(
        &analyzed,
        RoutineScope {
            declared_arrays: &mut Vec::new(),
            signals: &mut signals,
            arrays: &arrays,
            index: &index,
            array_names: &array_names,
            constants: &constants,
            analog_variables: &analog_variables,
            probes: &mut probes,
            time_scale,
            calls: &mut calls,
            scope: &scope,
            routines: &table,
            prefix: "",
            constant: true,
            local_storage: &HashMap::new(),
            driver_array: Some((drivers, shape)),
        },
    )
    .map_err(refuse)?;

    // Everything the body reached for that a net's resolution cannot carry.
    // The kernel enters this function with the values of the net's drivers
    // and nothing else: no scope to print from, no storage of the design's,
    // no analog operand. Each is named rather than quietly dropped, so a
    // library written for a tool that allows it hears what is missing.
    //
    // Its own blocks are not in that list: a `begin ... end` body declares a
    // scope, and those travel with the resolver for its routines to name.
    //
    // Preserve the legacy real resolver's treatment of debug tasks.
    // Integral resolvers reject tasks in system_task_statement. Neither
    // can reach a host call while the kernel is committing a drive.
    let missing = if !calls.sites.is_empty() {
        Some("a system function")
    } else if !calls.pending_disables.is_empty() {
        Some("a `disable` of a block outside its own")
    } else if !calls.observers.is_empty() {
        Some("a value-change observer")
    } else if !calls.overrides.is_empty() {
        Some("a parameter override")
    } else if !probes.is_empty() {
        Some("an analog operand")
    } else if !signals.is_empty() {
        Some("storage of the design's own")
    } else {
        None
    };
    if let Some(missing) = missing {
        return Err(refuse(vec![DigitalLoweringDiagnostic::refusal(
            format!(
                "it uses {missing}, which resolving a net cannot reach; a resolution function \
                 is entered with the values of the net's drivers and nothing else, so its body \
                 may use those, its own variables and its parameters"
            ),
            resolver.span.into(),
        )]));
    }
    // The entry function is the call itself. Written as a call rather than as
    // the body inlined, so that the body keeps the one lowering every routine
    // gets — its result variable, its early returns and its loops included.
    let mut builder = ProcessBuilder::new();
    let entry = builder.create_block();
    builder.seal_block(entry);
    let call = builder.push(
        entry,
        shape.value_type(),
        CfgValueKind::DigitalCall {
            routine: routine.id,
            args: Vec::new(),
        },
    );
    builder.set_terminator(entry, CfgTerminator::Return);
    let (function, outputs) = builder
        .finish_with_outputs(entry, &[call])
        .map_err(|error| {
            refuse(vec![DigitalLoweringDiagnostic::invariant(
                format!("its call failed validation: {error:?}"),
                resolver.span.into(),
            )])
        })?;
    Ok(DigitalRealResolver {
        id,
        record: match &resolver.function.kind {
            crate::ast::DigitalRoutineKind::Function(ty) => ty.record.clone(),
            _ => None,
        },
        name: resolver.name.clone(),
        function,
        result: outputs[0],
        scopes: calls.scopes,
        routines: vec![routine],
        span: resolver.span.into(),
    })
}
