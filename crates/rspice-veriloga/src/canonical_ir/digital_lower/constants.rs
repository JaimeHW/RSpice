//! Resolve parameter values once, using the process expression rules.

use super::super::digital::DigitalInitialValue;
use super::*;
use crate::array_values::{ArrayType, ElementType};
use crate::ast::{ParamType, ParameterDecl};
use crate::canonical_ir::digital_eval::{
    ConstantScope, DigitalScalar, evaluate_constant_expression,
};
use std::collections::HashSet;

// A constant's bits alone cannot distinguish a scalar from a one-bit
// vector, or a two-state declaration from a known four-state value.
#[derive(Clone, Copy)]
pub(super) struct ConstantType {
    pub(super) signed: bool,
    pub(super) two_state: bool,
    pub(super) packed: bool,
}

impl ConstantType {
    pub(super) fn signal(signal: &DigitalSignal) -> Self {
        Self {
            signed: signal.signed,
            two_state: signal.kind.is_two_state(),
            packed: signal.width > 1 || signal.bounds.is_some(),
        }
    }
}

/// Canonical values stay in the lowering layer; semantic declarations keep
/// source expressions and never depend on the executable value representation.
#[derive(Clone, Default)]
pub(super) struct ResolvedConstants {
    pub(super) preparing: constant_functions::Preparing,
    pub(super) parameter_array_types: crate::ast::ParameterArrayTypes,
    pub(super) enums: crate::semantic::bits::EnumOrigins,
    pub static_words: HashSet<SmolStr>,
    pub layouts: HashMap<SmolStr, bits::Layout>,
    pub bits: HashMap<SmolStr, (FourStateValue, ConstantType)>,
    pub bounds: HashMap<SmolStr, VectorBounds>,
    integers: HashMap<SmolStr, i64>,
    reals: HashMap<SmolStr, f64>,
    pub(super) short_reals: HashSet<SmolStr>,
    non_finite_reals: HashMap<SmolStr, f64>,
    pub(super) language: SourceLanguage,
    /// The functions a constant expression may call (section 10.4.5).
    pub functions: crate::semantic::ConstantFunctions,
}

impl ResolvedConstants {
    // Read the packed constant once. Emit one word per destination in
    // declaration order without re-evaluating the full array for each word.
    pub(super) fn parameter_words(
        &self,
        name: &str,
        layout: &crate::array_index::UnpackedArrayLayout,
        element: crate::array_values::ElementType,
        two_state: bool,
    ) -> Result<Option<impl Iterator<Item = FourStateValue> + '_>, String> {
        let Some(ty) = self
            .parameter_array_types
            .as_ref()
            .and_then(|a| a.get(name))
        else {
            return Ok(None);
        };
        let source = crate::array_values::ElementType::Integral {
            width: ty.width,
            signed: ty.signed,
        };
        if element != source || two_state != ty.two_state {
            return Err(format!(
                "requires equivalent element types for array copy from parameter `{name}`"
            ));
        }
        if !layout
            .axes()
            .iter()
            .map(|axis| axis.len())
            .eq(ty.extents.iter().map(|&n| n as usize))
        {
            return Err(format!(
                "requires matching extents for array copy from parameter `{name}`"
            ));
        }
        let width = ty.width as usize;
        let Some((bits, _)) = self
            .bits
            .get(name)
            .filter(|(bits, _)| Some(bits.width() as usize) == layout.len().checked_mul(width))
        else {
            return Err(format!(
                "could not resolve the value of array parameter `{name}`"
            ));
        };
        let width = i64::from(ty.width);
        Ok(Some((0..layout.len()).rev().map(move |index| {
            let base = index as i64 * width;
            crate::canonical_ir::digital_value::part_select(bits, base + width - 1, base)
        })))
    }

    pub(super) fn initialize_local_const(
        &mut self,
        name: &SmolStr,
        value: &FourStateValue,
        source: &DigitalSignal,
    ) {
        // A static local can hide a parameter of the same name.
        self.integers.remove(name);
        self.reals.remove(name);
        self.short_reals.remove(name);
        self.non_finite_reals.remove(name);
        self.layouts.remove(name);
        if let Some((msb, lsb)) = source.bounds {
            self.bounds.insert(name.clone(), VectorBounds { msb, lsb });
        } else {
            self.bounds.remove(name);
        }
        self.bits
            .insert(name.clone(), (value.clone(), ConstantType::signal(source)));
    }

    pub fn contains(&self, name: &str) -> bool {
        self.bits.contains_key(name)
            || self.integers.contains_key(name)
            || self.reals.contains_key(name)
            || self.non_finite_reals.contains_key(name)
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        self.integers.get(name).copied()
    }
    pub fn real(&self, name: &str) -> Option<f64> {
        self.reals.get(name).copied()
    }
    pub fn non_finite_real(&self, name: &str) -> Option<f64> {
        self.non_finite_reals.get(name).copied()
    }
}

/// Evaluate a closed index expression with the same sizing, signedness and
/// four-state operations as an executable digital expression. Runtime names
/// must be excluded before constructing this isolated constant-only lowerer.
pub(super) fn scalar(
    expression: &Expression,
    resolved: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Option<crate::numeric_literal::NumericLiteralValue> {
    scalar_impl(
        expression,
        resolved,
        time_scale,
        None,
        Context::SELF_DETERMINED,
        None,
    )
}

/// An analog integer assignment widens packed arithmetic before evaluation.
/// Real operands retain their own domain until the checked storage conversion.
pub(crate) fn integer_assignment_constant(
    expression: &Expression,
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Option<crate::numeric_literal::NumericLiteralValue> {
    let (expression, _) = source.given.fold(expression).ok()?;
    let resolved = resolve(source, time_scale, &[], &[], &[], [expression.as_ref()]).ok()?;
    scalar_impl(
        &expression,
        &resolved,
        time_scale,
        None,
        Context {
            width: 32,
            signed: true,
        },
        None,
    )
}

#[derive(Clone, Copy)]
pub(super) enum QueryScope<'a> {
    Process(&'a ProcessLowerer<'a>),
    Analysis(&'a [Vec<crate::semantic::AnalyzedProcessLocal>]),
}

fn analyzed_local<'a>(
    scopes: &'a [Vec<crate::semantic::AnalyzedProcessLocal>],
    name: &str,
) -> Option<&'a crate::semantic::AnalyzedProcessLocal> {
    scopes
        .iter()
        .rev()
        .find_map(|scope| scope.iter().find(|local| local.name == name))
}

pub(super) fn analyzed_selector(
    expression: &Expression,
    resolved: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    scopes: &[Vec<crate::semantic::AnalyzedProcessLocal>],
) -> Option<crate::numeric_literal::NumericLiteralValue> {
    scalar_impl(
        expression,
        resolved,
        time_scale,
        None,
        Context::SELF_DETERMINED,
        (!scopes.is_empty()).then_some(QueryScope::Analysis(scopes)),
    )
}

/// Only a genuinely constant X/Z expression can denote an ignored target.
/// A runtime value, overflowing integer and invalid
/// constant expression all require their ordinary diagnostics.
pub(super) fn unknown_selector(
    expression: &Expression,
    resolved: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    scope: QueryScope<'_>,
) -> bool {
    matches!(
        constant_value(
            expression,
            resolved,
            time_scale,
            None,
            Context::SELF_DETERMINED,
            Some(scope),
        ),
        Some((DigitalScalar::FourState(value), _)) if value.has_unknown()
    )
}

/// A wait resumes only on a known true condition. An X/Z constant with
/// a known one is true, while a runtime value may still change later.
pub(super) fn constant_wait_blocked(scope: &ProcessLowerer<'_>, expr: &Expression) -> bool {
    let Some((value, _)) = constant_value(
        expr,
        scope.constants,
        scope.time_scale,
        None,
        Context::SELF_DETERMINED,
        Some(QueryScope::Process(scope)),
    ) else {
        return false;
    };
    match value {
        DigitalScalar::FourState(value) => {
            super::super::digital_value::truth(&value) != FourStateBit::One
        }
        DigitalScalar::Integer(value) => value == 0,
        DigitalScalar::Real(value) => value == 0.0,
        DigitalScalar::Effect => false,
    }
}

pub(super) fn scoped_index(
    scope: &ProcessLowerer<'_>,
    expression: &Expression,
    shapes: Option<&expressions::Shapes>,
) -> Option<i64> {
    match scalar_impl(
        expression,
        scope.constants,
        scope.time_scale,
        shapes,
        Context::SELF_DETERMINED,
        Some(QueryScope::Process(scope)),
    )? {
        crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
        crate::numeric_literal::NumericLiteralValue::Real(value) => {
            crate::semantic::SemanticAnalyzer::exact_const_i64(value)
        }
    }
}

fn scalar_impl(
    expression: &Expression,
    resolved: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    shapes: Option<&expressions::Shapes>,
    context: Context,
    scope: Option<QueryScope<'_>>,
) -> Option<crate::numeric_literal::NumericLiteralValue> {
    let (value, signed) = constant_value(expression, resolved, time_scale, shapes, context, scope)?;
    use crate::numeric_literal::NumericLiteralValue::{Integer, Real};
    match value {
        DigitalScalar::FourState(value) => value.bit_index(signed).map(Integer),
        DigitalScalar::Integer(value) => Some(Integer(i64::from(value))),
        DigitalScalar::Real(value) => Some(Real(value)),
        DigitalScalar::Effect => None,
    }
}

/// Keep the authored width and sign for consumers, such as module path
/// delays, whose range differs from that of a signed index.
pub(super) fn constant_value(
    expression: &Expression,
    resolved: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    shapes: Option<&expressions::Shapes>,
    context: Context,
    scope: Option<QueryScope<'_>>,
) -> Option<(DigitalScalar, bool)> {
    let mut reads = BTreeSet::new();
    let queries = collect_reads(expression, &mut reads, false);
    if reads.iter().any(|name| {
        scope.is_some_and(|scope| match scope {
            QueryScope::Process(scope) => {
                scope.lookup_local(name).is_some() || scope.index.contains_key(name.as_str())
            }
            QueryScope::Analysis(scopes) => analyzed_local(scopes, name).is_some(),
        }) || (name != "inf"
            && !resolved.bits.contains_key(name.as_str())
            && resolved.integer(name).is_none()
            && resolved.real(name).is_none()
            && resolved.non_finite_real(name).is_none()
            // A cast target names a type. The operand's reads still have to
            // be constants and lowering checks the use of the type itself.
            && resolved.layouts.get(name.as_str()).is_none_or(|layout| layout.named.is_none()))
    }) {
        return None;
    }
    let functions = constant_functions::lower(&[expression], resolved, time_scale).ok()?;
    let empty_index = HashMap::new();
    let empty_analog = HashMap::new();
    let empty_arrays = HashMap::new();
    let empty_array_names = HashSet::new();
    let mut probes = Vec::new();
    let mut signals = Vec::new();
    let mut lowerer = ProcessLowerer {
        calls: Default::default(),
        analog_local_inputs: HashMap::new(),
        process: None,
        routines: &functions.table,
        local_arrays: Vec::new(),
        constant_expression: true,
        sv_visible_through: None,
        time_scale,
        signals: &mut signals,
        arrays: &empty_arrays,
        array_names: &empty_array_names,
        index: &empty_index,
        constants: resolved,
        analog_variables: &empty_analog,
        probes: &mut probes,
        builder: ProcessBuilder::new(),
        diagnostics: Vec::new(),
        locals: Vec::new(),
        scopes: Vec::new(),
        static_scopes: HashMap::new(),
        static_local_count: 0,
        block_path: Vec::new(),
        named_locals: Vec::new(),
        driver_array: None,
    };
    let entry = lowerer.builder.create_block();
    lowerer.builder.seal_block(entry);
    if queries {
        // Only unevaluated operands can refer to locals at this point.
        match scope {
            Some(QueryScope::Process(scope))
                if scope.sv_visible_through.is_some() && !scope.locals.is_empty() =>
            {
                bind_expression_locals(&mut lowerer, entry, expression, scope, false);
            }
            Some(QueryScope::Analysis(scopes)) => {
                bind_analyzed_types(&mut lowerer, entry, expression, scopes)?
            }
            _ => {}
        }
    }
    let prepared;
    let shapes = match shapes {
        Some(shapes) => shapes,
        None => {
            prepared = expressions::shapes(&lowerer, expression);
            &prepared
        }
    };
    let shape = shapes.get(expression);
    let signed = shape.signed;
    let mode = if shape.real {
        expressions::value_mode(shape)
    } else {
        expressions::Mode::Bits(context)
    };
    let value = expressions::lower_prepared(&mut lowerer, entry, expression, mode, shapes);
    lowerer.builder.set_terminator(entry, CfgTerminator::Return);
    if !lowerer.diagnostics.is_empty() {
        return None;
    }
    let (function, outputs) = lowerer.builder.finish_with_outputs(entry, &[value]).ok()?;
    let value = evaluate_constant_expression(
        function,
        outputs[0],
        expression.span().into(),
        functions.routines,
        ConstantScope {
            generated: &functions.generated,
            ..Default::default()
        },
    )
    .ok()?;
    Some((value, signed))
}

fn required_parameters<'a>(
    processes: &[AnalyzedDigitalProcess],
    assignments: &[crate::semantic::AnalyzedContinuousAssign],
    routines: &[crate::semantic::AnalyzedDigitalRoutine],
    source: &DigitalConstants,
    initializers: impl IntoIterator<Item = &'a Expression>,
) -> BTreeSet<String> {
    let mut required = BTreeSet::new();
    for initializer in initializers {
        collect_expression_reads(initializer, &mut required);
        // Isolated parameter expressions and overrides have no analyzed
        // routine bodies below to supply the calls' free parameter names.
        if routines.is_empty() && !source.functions.is_empty() {
            constant_function_reads(initializer, &source.functions, &mut required);
        }
    }
    for process in processes {
        collect_parameters(
            &process.body,
            &BTreeSet::new(),
            source.language == SourceLanguage::SystemVerilog,
            &mut required,
        );
    }
    for routine in routines {
        collect_routine_parameters(
            &routine.routine,
            constant_functions::Requirement::Body,
            &mut required,
        );
    }
    for assignment in assignments {
        collect_expression_reads(&assignment.assignment.value, &mut required);
        collect_lvalue_index_reads(&assignment.assignment.target, &mut required);
        for value in assignment
            .assignment
            .delay
            .iter()
            .flat_map(|delay| &delay.values)
        {
            collect_expression_reads(value, &mut required);
        }
    }
    required
}

/// Parameters whose values or supplied state have entered immutable content.
#[derive(Default)]
pub(crate) struct ElaborationDependencies {
    pub values: HashMap<SmolStr, Option<f64>>,
    pub given: HashSet<SmolStr>,
}

pub(super) fn digital_dependencies<'a>(
    digital: &AnalyzedDigital,
    shapes: impl IntoIterator<Item = &'a Expression>,
) -> Result<ElaborationDependencies, String> {
    let mut required = required_parameters(
        &digital.processes,
        &digital.continuous_assigns,
        &digital.routines,
        &digital.constants,
        digital
            .signals
            .iter()
            .flat_map(AnalyzedDigitalSignal::elaboration_expressions)
            .chain(digital.paths.iter().flat_map(|path| &path.delays)),
    );
    let mut given = HashSet::new();
    for expression in shapes {
        let (folded, reads) = digital.constants.given.fold(expression)?;
        constant_reads(&folded, &digital.constants.functions, &mut required);
        given.extend(reads);
    }
    dependencies(&digital.constants, digital.time_scale, required, given)
}

pub(super) fn expression_dependencies<'a>(
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    expressions: impl IntoIterator<Item = &'a Expression>,
) -> Result<ElaborationDependencies, String> {
    let mut required = BTreeSet::new();
    let mut given = HashSet::new();
    for expression in expressions {
        let (folded, reads) = source.given.fold(expression)?;
        constant_reads(&folded, &source.functions, &mut required);
        given.extend(reads);
    }
    dependencies(source, time_scale, required, given)
}

fn dependencies(
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    required: BTreeSet<String>,
    mut given: HashSet<SmolStr>,
) -> Result<ElaborationDependencies, String> {
    let definitions: HashMap<_, _> = source
        .definitions
        .iter()
        .map(|value| (value.name.as_str(), value))
        .collect();
    let mut pending: Vec<_> = required.into_iter().collect();
    let mut visited = HashSet::new();
    let mut identifiers = Vec::new();
    while let Some(name) = pending.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let Some(declaration) = definitions.get(name.as_str()) else {
            continue;
        };
        identifiers.push(Expression::Identifier(crate::ast::Identifier {
            name: declaration.name.clone(),
            span: declaration.span,
        }));
        let mut expressions: Vec<_> = declaration.default.iter().collect();
        if let Some(range) = &declaration.packed_range {
            expressions.extend([&range.msb, &range.lsb]);
        }
        for expression in expressions {
            let (folded, reads) = source.given.fold(expression)?;
            given.extend(reads);
            let mut reads = BTreeSet::new();
            constant_reads(&folded, &source.functions, &mut reads);
            pending.extend(reads);
        }
    }
    let resolved = resolve(source, time_scale, &[], &[], &[], &identifiers)
        .map_err(|errors| errors[0].diagnostic.message.clone())?;
    let values = identifiers
        .iter()
        .filter_map(|expression| {
            let Expression::Identifier(identifier) = expression else {
                unreachable!()
            };
            // Only a standalone IEEE unit can keep the complete payload
            // exclusively in the immutable digital plan. A mixed parameter
            // must still be expressible in an analog elaboration slot.
            if resolved.language == SourceLanguage::Verilog2005
                && resolved.non_finite_real(&identifier.name).is_some()
            {
                return None;
            }
            let value = scalar(expression, &resolved, time_scale)
                .and_then(|value| value.as_exact_f64("elaboration dependency").ok())
                .filter(|value| value.is_finite());
            Some((identifier.name.clone(), value))
        })
        .collect();
    Ok(ElaborationDependencies { values, given })
}

pub(super) fn resolve<'a>(
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    processes: &[AnalyzedDigitalProcess],
    assignments: &[crate::semantic::AnalyzedContinuousAssign],
    routines: &[crate::semantic::AnalyzedDigitalRoutine],
    initializers: impl IntoIterator<Item = &'a Expression>,
) -> Result<ResolvedConstants, Vec<DigitalLoweringDiagnostic>> {
    let required = required_parameters(processes, assignments, routines, source, initializers);
    let definitions = definitions(source);
    let mut resolved = seeded(source);
    resolve_names(
        source,
        &definitions,
        time_scale,
        required,
        &mut resolved,
        &mut HashSet::new(),
    )?;
    Ok(resolved)
}

/// Every parameter `source` declares with its value, for a design that dumps
/// them (IEEE 1364-2005 section 18.2.3.8), resolved as [`resolve`] resolves
/// the ones a process reads. A declaration with no digital constant value is
/// left out.
pub(super) fn dumped(
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Vec<(SmolStr, super::super::digital::DigitalParameterValue)> {
    use super::super::digital::DigitalParameterValue;
    let definitions = definitions(source);
    let mut resolved = seeded(source);
    let mut finished = HashSet::new();
    let mut dumped = Vec::new();
    for declaration in &source.definitions {
        let name = declaration.name.as_str();
        if resolve_names(
            source,
            &definitions,
            time_scale,
            BTreeSet::from([name.to_owned()]),
            &mut resolved,
            &mut finished,
        )
        .is_err()
        {
            continue;
        }
        let value = if let Some(&real) = resolved.reals.get(name) {
            DigitalParameterValue::Real(real)
        } else if let Some((bits, _)) = resolved.bits.get(name) {
            DigitalParameterValue::FourState(bits.clone())
        } else {
            continue;
        };
        dumped.push((declaration.name.clone(), value));
    }
    dumped
}

fn definitions(source: &DigitalConstants) -> HashMap<&str, &ParameterDecl> {
    source
        .definitions
        .iter()
        .map(|value| (value.name.as_str(), value))
        .collect()
}

fn seeded(source: &DigitalConstants) -> ResolvedConstants {
    ResolvedConstants {
        preparing: Default::default(),
        parameter_array_types: source.parameter_array_types.clone(),
        static_words: HashSet::new(),
        enums: source.objects.enums.clone(),
        layouts: HashMap::new(),
        bits: HashMap::new(),
        bounds: HashMap::new(),
        integers: source.integers.clone(),
        reals: source.reals.clone(),
        short_reals: HashSet::new(),
        non_finite_reals: source.non_finite_reals.clone(),
        language: source.language,
        functions: source.functions.clone(),
    }
}

/// Resolve `required` and what each depends on into `resolved`, skipping the
/// names in `finished`, which gains every name resolved.
fn resolve_names(
    source: &DigitalConstants,
    definitions: &HashMap<&str, &ParameterDecl>,
    time_scale: crate::time_scale::ModuleTimeScale,
    required: BTreeSet<String>,
    resolved: &mut ResolvedConstants,
    finished: &mut HashSet<String>,
) -> Result<(), Vec<DigitalLoweringDiagnostic>> {
    let mut active = HashSet::new();
    let mut pending: Vec<_> = required
        .into_iter()
        .rev()
        .map(|name| (name, false))
        .collect();
    while let Some((name, ready)) = pending.pop() {
        if finished.contains(&name) {
            continue;
        }
        let Some(declaration) = definitions.get(name.as_str()).copied() else {
            let Some(object) = source.objects.get(&name) else {
                continue;
            };
            if ready {
                let layout = object.layout(resolved, time_scale).ok_or_else(|| {
                    vec![DigitalLoweringDiagnostic::refusal(
                        format!("`$bits` requires constant bounded dimensions for `{name}`"),
                        object.span.into(),
                    )]
                })?;
                resolved.layouts.insert(name.as_str().into(), layout);
                active.remove(&name);
                finished.insert(name);
            } else {
                if !active.insert(name.clone()) {
                    return Err(vec![DigitalLoweringDiagnostic::refusal(
                        format!("The dimensions of `{name}` depend on themselves through `$bits`"),
                        object.span.into(),
                    )]);
                }
                pending.push((name, true));
                let mut dependencies = BTreeSet::new();
                for bound in object.bounds() {
                    constant_reads(bound, &source.functions, &mut dependencies);
                }
                pending.extend(dependencies.into_iter().rev().map(|name| (name, false)));
            }
            continue;
        };
        let declaration = source.given.declaration(declaration).map_err(|message| {
            vec![DigitalLoweringDiagnostic::refusal(
                message,
                declaration.span.into(),
            )]
        })?;
        if ready {
            resolve_one(
                &name,
                &declaration,
                resolved,
                time_scale,
                source.icarus_parameter_widths,
            )?;
            active.remove(&name);
            finished.insert(name);
            continue;
        }
        if !active.insert(name.clone()) {
            return Err(vec![DigitalLoweringDiagnostic::refusal(
                format!("The value of parameter `{name}` depends on itself; break the loop"),
                declaration.span.into(),
            )]);
        }
        pending.push((name, true));
        let mut dependencies = BTreeSet::new();
        if let Some(expression) = &declaration.default {
            constant_reads(expression, &source.functions, &mut dependencies);
        }
        if let Some(range) = &declaration.packed_range {
            constant_reads(&range.msb, &source.functions, &mut dependencies);
            constant_reads(&range.lsb, &source.functions, &mut dependencies);
        }
        pending.extend(dependencies.into_iter().rev().map(|name| (name, false)));
    }
    Ok(())
}

/// Typed assignment evidence; numeric defaults still retain executable expressions.
pub(crate) struct ParameterAssignment {
    pub numeric_type: ParamType,
    pub value: Option<Expression>,
    pub bounds: Option<VectorBounds>,
}

pub(super) fn parameter_assignments(
    declarations: &[&ParameterDecl],
    given: &crate::semantic::parameter_given::GivenParameters,
    functions: &crate::semantic::ConstantFunctions,
    objects: crate::semantic::bits::ObjectTypes,
    parameter_array_types: crate::ast::ParameterArrayTypes,
    time_scale: crate::time_scale::ModuleTimeScale,
    icarus_parameter_widths: bool,
) -> Result<Vec<ParameterAssignment>, Vec<DigitalLoweringDiagnostic>> {
    let prepared = declarations
        .iter()
        .map(|declaration| {
            given.declaration(declaration).map_err(|message| {
                vec![DigitalLoweringDiagnostic::refusal(
                    message,
                    declaration.span.into(),
                )]
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let declarations: Vec<_> = prepared.iter().map(|value| value.as_ref()).collect();
    let mut unavailable = HashSet::new();
    let source = DigitalConstants {
        icarus_parameter_widths,
        objects,
        parameter_array_types,
        definitions: declarations.iter().map(|value| (*value).clone()).collect(),
        given: given.clone(),
        functions: functions.clone(),
        ..Default::default()
    };
    let mut resolved = seeded(&source);
    let mut by_name = None;
    let mut finished = HashSet::new();
    let mut result = Vec::with_capacity(declarations.len());
    for declaration in declarations {
        let mut reads = BTreeSet::new();
        if let Some(expression) = &declaration.default {
            constant_reads(expression, functions, &mut reads);
        }
        if let Some(range) = &declaration.packed_range {
            constant_reads(&range.msb, functions, &mut reads);
            constant_reads(&range.lsb, functions, &mut reads);
        }
        let packed = declaration.packed_range.is_some() || declaration.signedness.is_some();
        if reads.iter().any(|name| source.objects.get(name).is_some()) {
            resolve_names(
                &source,
                by_name.get_or_insert_with(|| definitions(&source)),
                time_scale,
                reads
                    .iter()
                    .filter(|name| source.objects.get(name).is_some())
                    .cloned()
                    .collect(),
                &mut resolved,
                &mut finished,
            )?;
        }
        let can_resolve = declaration.dimensions.is_empty()
            && declaration.param_type != ParamType::String
            && !reads.iter().any(|name| unavailable.contains(name.as_str()));
        let mut resolved_value = can_resolve
            && resolve_one(
                &declaration.name,
                declaration,
                &mut resolved,
                time_scale,
                icarus_parameter_widths,
            )
            .is_ok();
        if packed && !resolved_value {
            // A packed bound can refer to a later parameter. The shared graph
            // resolver handles that dependency and diagnoses cycles; default
            // initializer ordering is checked separately by semantic analysis.
            let root = Expression::Identifier(crate::ast::Identifier {
                name: declaration.name.clone(),
                span: declaration.span,
            });
            let complete = resolve(&source, time_scale, &[], &[], &[], [&root])?;
            resolved.layouts.extend(complete.layouts);
            resolved.bits.extend(complete.bits);
            resolved.bounds.extend(complete.bounds);
            resolved.integers.extend(complete.integers);
            resolved.reals.extend(complete.reals);
            resolved.short_reals.extend(complete.short_reals);
            resolved.non_finite_reals.extend(complete.non_finite_reals);
            resolved_value = true;
        }
        if !resolved_value {
            unavailable.insert(declaration.name.clone());
        }
        let inferred = if resolved_value
            && resolved
                .bits
                .get(&declaration.name)
                .is_some_and(|(value, ty)| value.width() == 32 && ty.signed)
        {
            ParamType::Integer
        } else {
            ParamType::Real
        };
        result.push(ParameterAssignment {
            numeric_type: if declaration.type_is_explicit {
                declaration.param_type
            } else {
                inferred
            },
            value: resolved_value
                .then(|| resolved_literal(&declaration.name, &resolved, declaration.span).ok())
                .flatten(),
            bounds: resolved.bounds.get(&declaration.name).copied(),
        });
    }
    Ok(result)
}

/// Constants have no destination write to perform the final truncation or
/// zero padding. `assigned_value` has already sign-extended any narrow signed
/// RHS, including a signed function result.
fn fixed_assignment(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    expression: &Expression,
    size: AssignmentSize,
) -> ValueId {
    let value = lowerer.assigned_value(block, expression, size);
    lowerer.resize(block, value, size.width, false)
}

mod enums;
pub(crate) use enums::validate_enums;

/// Icarus 13 grows + and - by one bit and * to the sum of its operand
/// widths when inferring a parameter. Propagate the outer width through
/// the existing expression lowering. An explicit type or range, casts,
/// comparisons and other self-determined subexpressions remain boundaries.
fn inferred_arithmetic_width(root: &Expression, shapes: &expressions::Shapes) -> Option<u32> {
    use crate::ast::BinaryOp::{Add, Mul, Sub};
    let arithmetic = |expr: &Expression| matches!(expr,Expression::Binary(binary) if matches!(binary.op,Add|Sub|Mul));
    if !arithmetic(root) {
        return None;
    }
    let mut pending = vec![(root, false)];
    let mut widths: Vec<u32> = Vec::new();
    while let Some((expr, visited)) = pending.pop() {
        if let Expression::Binary(binary) = expr
            && arithmetic(expr)
        {
            if !visited {
                pending.push((expr, true));
                pending.push((&binary.right, false));
                pending.push((&binary.left, false));
                continue;
            }
            let right = widths.pop()?;
            let left = widths.pop()?;
            widths.push(if binary.op == Mul {
                left.saturating_add(right)
            } else {
                left.max(right).saturating_add(1)
            });
        } else {
            widths.push(shapes.get(expr).width);
        }
    }
    widths.pop()
}

fn resolve_one(
    name: &str,
    declaration: &ParameterDecl,
    resolved: &mut ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    icarus_parameter_widths: bool,
) -> Result<(), Vec<DigitalLoweringDiagnostic>> {
    let refuse = |detail| {
        vec![DigitalLoweringDiagnostic::refusal(
            detail,
            declaration.span.into(),
        )]
    };
    let Some(expression) = declaration.default.as_ref() else {
        return Err(refuse(format!("Parameter `{name}` needs a default value")));
    };
    let parameter_diagnostics = |mut diagnostics: Vec<DigitalLoweringDiagnostic>| {
        for diagnostic in &mut diagnostics {
            diagnostic.diagnostic.message =
                format!("parameter `{name}`: {}", diagnostic.diagnostic.message);
        }
        diagnostics
    };
    let functions = constant_functions::lower(&[expression], resolved, time_scale)
        .map_err(parameter_diagnostics)?;
    let empty_index = HashMap::new();
    let empty_analog = HashMap::new();
    let empty_arrays = HashMap::new();
    let empty_array_names = HashSet::new();
    let mut probes = Vec::new();
    let mut signals = Vec::new();
    let mut lowerer = ProcessLowerer {
        calls: Default::default(),
        analog_local_inputs: HashMap::new(),
        process: None,
        routines: &functions.table,
        local_arrays: Vec::new(),
        constant_expression: true,
        sv_visible_through: None,
        time_scale,
        signals: &mut signals,
        arrays: &empty_arrays,
        array_names: &empty_array_names,
        index: &empty_index,
        constants: resolved,
        analog_variables: &empty_analog,
        probes: &mut probes,
        builder: ProcessBuilder::new(),
        diagnostics: Vec::new(),
        locals: Vec::new(),
        scopes: Vec::new(),
        static_scopes: HashMap::new(),
        static_local_count: 0,
        block_path: Vec::new(),
        named_locals: Vec::new(),
        driver_array: None,
    };
    let entry = lowerer.builder.create_block();
    lowerer.builder.seal_block(entry);
    let bounds = declaration
        .packed_range
        .as_ref()
        .map(|range| {
            let integer_bound =
                |expression: &Expression| match scalar(expression, resolved, time_scale) {
                    Some(crate::numeric_literal::NumericLiteralValue::Integer(value)) => Ok(value),
                    _ => Err(refuse(format!(
                        "The packed bounds of parameter `{name}` must be constant integers"
                    ))),
                };
            let bounds = VectorBounds {
                msb: integer_bound(&range.msb)?,
                lsb: integer_bound(&range.lsb)?,
            };
            if bounds.width() > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH {
                return Err(refuse(format!(
                    "Parameter `{name}` is wider than a vector can be; declare it with fewer bits"
                )));
            }
            Ok(bounds)
        })
        .transpose()?;
    let integer = declaration.type_is_explicit && declaration.param_type == ParamType::Integer;
    let width = bounds
        .map(VectorBounds::width)
        .or_else(|| integer.then_some(32));
    let packed = !declaration.scalar_integral();
    let (value, inferred_signed, short) = if let Some(width) = width {
        (
            fixed_assignment(
                &mut lowerer,
                entry,
                expression,
                AssignmentSize { width, packed },
            ),
            false,
            false,
        )
    } else {
        let shapes = expressions::shapes(&lowerer, expression);
        let shape = shapes.get(expression);
        let mode = if declaration.type_is_explicit && declaration.param_type == ParamType::Real {
            expressions::Mode::Real
        } else if icarus_parameter_widths
            && !shape.real
            && !declaration.type_is_explicit
            && let Some(width) = inferred_arithmetic_width(expression, &shapes)
        {
            if width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH {
                return Err(refuse(format!(
                    "Inferred parameter `{name}` exceeds the digital vector width limit"
                )));
            }
            expressions::Mode::Bits(Context {
                width,
                signed: true,
            })
        } else {
            expressions::value_mode(shape)
        };
        let value = expressions::lower_prepared(&mut lowerer, entry, expression, mode, &shapes);
        (
            value,
            shape.signed,
            matches!(mode, expressions::Mode::ShortReal),
        )
    };
    let signed = integer
        || declaration.signedness.map_or(inferred_signed, |signing| {
            signing == crate::ast::Signedness::Signed
        });
    lowerer.builder.set_terminator(entry, CfgTerminator::Return);
    if !lowerer.diagnostics.is_empty() {
        return Err(parameter_diagnostics(lowerer.diagnostics));
    }
    let (function, outputs) = lowerer
        .builder
        .finish_with_outputs(entry, &[value])
        .map_err(|error| {
            refuse(format!(
                "RSpice could not check the value of parameter `{name}` ({error:?}); this is a \
                 fault in RSpice, please report it with this file"
            ))
        })?;
    let value = evaluate_constant_expression(
        function,
        outputs[0],
        declaration.span.into(),
        functions.routines,
        ConstantScope {
            generated: &functions.generated,
            ..Default::default()
        },
    )
    .map_err(|error| {
        refuse(format!(
            "The value of parameter `{name}` cannot be computed when the design is elaborated: \
             {error}"
        ))
    })?;
    resolved.bounds.remove(name);
    if let Some(bounds) = bounds {
        resolved.bounds.insert(name.into(), bounds);
    }
    resolved.integers.remove(name);
    resolved.reals.remove(name);
    resolved.short_reals.remove(name);
    resolved.non_finite_reals.remove(name);
    let ty = ConstantType {
        signed,
        two_state: declaration.sv_integral.is_some_and(|ty| ty.is_two_state()),
        packed,
    };
    match value {
        DigitalScalar::FourState(mut value) => {
            if ty.two_state {
                value.coerce_two_state();
            }
            if let Some(integer) = value
                .to_integer(signed)
                .and_then(|value| i64::try_from(value).ok())
            {
                resolved.integers.insert(name.into(), integer);
            }
            resolved.bits.insert(name.into(), (value, ty));
        }
        DigitalScalar::Integer(value) => {
            resolved.integers.insert(name.into(), i64::from(value));
            resolved.bits.insert(
                name.into(),
                (
                    FourStateValue::from_integer(32, i128::from(value)),
                    ConstantType { signed: true, ..ty },
                ),
            );
        }
        DigitalScalar::Real(value) => {
            if short {
                resolved.short_reals.insert(name.into());
            }
            if value.is_finite() {
                resolved.reals.insert(name.into(), value);
                if let Some(integer) = crate::array_index::checked_rounded_i64(value)
                    .ok()
                    .filter(|_| value.fract() == 0.0)
                {
                    resolved.integers.insert(name.into(), integer);
                }
            } else {
                resolved.non_finite_reals.insert(name.into(), value);
            }
        }
        DigitalScalar::Effect => {
            return Err(refuse(format!(
                "The value of parameter `{name}` is a call that gives no value; write an \
                 expression that computes one"
            )));
        }
    }
    Ok(())
}

/// Produce one initial value per storage cell, in increasing logical-index order.
pub(super) fn initializers(
    signal: &AnalyzedDigitalSignal,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<Vec<Option<DigitalInitialValue>>, Vec<DigitalLoweringDiagnostic>> {
    let Some(bounds) = signal.unpacked else {
        return Ok(vec![initializer(signal, constants, time_scale)?]);
    };
    let len = bounds.width() as usize;
    // The parser supplies a single initial toggle level for a named
    // event. Each unpacked element needs its own occurrence history.
    if matches!(
        signal.class,
        crate::semantic::DigitalSignalClass::Variable(crate::ast::DigitalVariableKind::Event)
    ) {
        return Ok(vec![initializer(signal, constants, time_scale)?; len]);
    }
    let Some(expression) = &signal.initializer else {
        return Ok(vec![None; len]);
    };
    let axes: Vec<_> = signal
        .dimensions
        .iter()
        .map(|axis| (axis.msb, axis.lsb))
        .collect();
    let layout =
        crate::array_index::UnpackedArrayLayout::new(&axes, 65536).expect("analyzed array layout");
    let element = if signal.class.is_real() {
        ElementType::Real
    } else {
        ElementType::Integral {
            width: signal.width,
            signed: signal.signedness.is_signed(),
        }
    };
    ArrayInitializer {
        name: &signal.name,
        target: &ArrayType { layout, element },
        packed: signal.range.is_some(),
        two_state: signal.class.is_two_state(),
    }
    .values(expression, constants, time_scale, None)
}

pub(super) struct ArrayInitializer<'a> {
    pub name: &'a str,
    pub target: &'a ArrayType,
    pub packed: bool,
    pub two_state: bool,
}

impl ArrayInitializer<'_> {
    pub(super) fn values(
        &self,
        expression: &Expression,
        constants: &ResolvedConstants,
        time_scale: crate::time_scale::ModuleTimeScale,
        scope: Option<&ProcessLowerer<'_>>,
    ) -> Result<Vec<Option<DigitalInitialValue>>, Vec<DigitalLoweringDiagnostic>> {
        let layout = &self.target.layout;
        let size = AssignmentSize {
            width: match self.target.element {
                ElementType::Real => 0,
                ElementType::Integral { width, .. } => width,
                ElementType::String => unreachable!("digital array initializer"),
            },
            packed: self.packed,
        };
        let predicate = |test: &Expression| {
            let value = static_expression(
                self.name,
                StaticTarget::Condition,
                test,
                test.span(),
                constants,
                time_scale,
                scope,
            )?;
            let DigitalInitialValue::FourState(bits) = value else {
                unreachable!("a branch condition is one bit")
            };
            Ok(bits.bit(0))
        };
        let operand = |value: &Expression| {
            let refuse = |detail: String| {
                vec![DigitalLoweringDiagnostic::refusal(
                    format!("The initial value of `{}` {detail}", self.name),
                    value.span().into(),
                )]
            };
            let mut values = vec![None; layout.len()];
            let mut store = |i, word| {
                let slot = layout.declaration_slot(i).expect("initializer element");
                values[slot] = Some(word);
            };
            if let Expression::Identifier(id) = value {
                if let Some(scope) = scope
                    && scope.lookup_local(&id.name).is_some()
                {
                    let source = scope.array_value_type(&id.name).ok_or_else(|| {
                        refuse(format!("requires an unpacked array for `{}`", id.name))
                    })?;
                    self.target.check_copy_from(&source).map_err(refuse)?;
                    if self.two_state != scope.two_state_name(&id.name) {
                        return Err(refuse(
                            "requires equivalent two-state or four-state element types".into(),
                        ));
                    }
                    let invalid = || {
                        refuse(format!(
                            "requires an initialized static array for `{}`",
                            id.name
                        ))
                    };
                    let source_array = scope.digital_array(&id.name).ok_or_else(invalid)?;
                    for i in 0..layout.len() {
                        let offset = source.layout.declaration_slot(i).expect("equivalent array");
                        let word = scope.signals[usize::from(source_array.base) + offset]
                            .initial_value
                            .as_ref()
                            .ok_or_else(invalid)?;
                        store(i, word.clone());
                    }
                    return Ok(values);
                }
                if let Some(words) = constants
                    .parameter_words(&id.name, layout, self.target.element, self.two_state)
                    .map_err(refuse)?
                {
                    for (i, word) in words.enumerate() {
                        store(i, DigitalInitialValue::FourState(word));
                    }
                    return Ok(values);
                }
            }
            let mut repeated = false;
            let elements = crate::array_values::initializer_elements(value, layout, |count| {
                repeated = true;
                if let Some(scope) = scope {
                    return scope.array_pattern_count(count);
                }
                match scalar(count, constants, time_scale)? {
                    crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
                    crate::numeric_literal::NumericLiteralValue::Real(_) => None,
                }
            })
            .map_err(refuse)?;
            // Replicated leaves share their AST node. Each has the same target
            // and static scope here. Reuse the first converted word without
            // retaining any expressions or caching procedural evaluations.
            let mut first = HashMap::new();
            for (i, item) in elements.into_iter().enumerate() {
                let slot = layout.declaration_slot(i).expect("initializer element");
                if repeated {
                    let previous = *first.entry(std::ptr::from_ref(item)).or_insert(slot);
                    if previous != slot {
                        values[slot] = values[previous].clone();
                        continue;
                    }
                }
                let mut word = static_initializer(
                    self.name,
                    size,
                    item,
                    item.span(),
                    constants,
                    time_scale,
                    scope,
                )?;
                if self.two_state
                    && let DigitalInitialValue::FourState(bits) = &mut word
                {
                    bits.coerce_two_state();
                }
                values[slot] = Some(word);
            }
            Ok(values)
        };
        fold_array_choices(expression, predicate, operand, |selected, other| {
            // Both operands are in destination storage order. Reversing any
            // axis preserves the contiguous extent of each outer element.
            let stride = layout.axes()[0].stride();
            let default = match self.target.element {
                ElementType::Real => DigitalInitialValue::Real(0.0),
                _ => DigitalInitialValue::FourState(FourStateValue::splat(
                    size.width,
                    if self.two_state {
                        FourStateBit::Zero
                    } else {
                        FourStateBit::Unknown
                    },
                )),
            };
            for (a, b) in selected
                .chunks_exact_mut(stride)
                .zip(other.chunks_exact(stride))
            {
                if a != b || a.iter().any(|value| {
                    matches!(value, Some(DigitalInitialValue::FourState(bits)) if bits.has_unknown())
                }) {
                    a.fill(Some(default.clone()));
                }
            }
        })
    }
}

/// Module variable declarations require constant expressions (VAMS-2023 A.2.2).
/// Use the same typed expression evaluator as parameters, with the declared
/// assignment type, so rounding, overflow and four-state bits are preserved.
pub(super) fn initializer(
    signal: &AnalyzedDigitalSignal,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<Option<DigitalInitialValue>, Vec<DigitalLoweringDiagnostic>> {
    let Some(expression) = &signal.initializer else {
        return Ok(None);
    };
    static_initializer(
        &signal.name,
        AssignmentSize {
            width: signal.width,
            packed: signal.range.is_some(),
        },
        expression,
        signal.span,
        constants,
        time_scale,
        None,
    )
    .map(Some)
}

/// Semantic select checks need lexical shapes, never the values of
/// runtime locals. Keep them off the module's constant table, which also
/// types the bodies of functions called by this expression.
fn bind_analyzed_types(
    lowerer: &mut ProcessLowerer<'_>,
    entry: BlockId,
    expression: &Expression,
    scopes: &[Vec<crate::semantic::AnalyzedProcessLocal>],
) -> Option<()> {
    use crate::semantic::ProcessLocalKind;
    let mut names = BTreeSet::new();
    collect_expression_reads(expression, &mut names);
    lowerer.sv_visible_through = Some(u32::MAX);
    lowerer.scopes.push(Vec::new());
    for name in names {
        let Some(local) = analyzed_local(scopes, &name) else {
            continue;
        };
        if local.dynamic_array
            || matches!(
                local.kind,
                ProcessLocalKind::String | ProcessLocalKind::Event
            )
        {
            return None;
        }
        let name = Some(local.name.clone());
        let id = if local.kind == ProcessLocalKind::Real {
            lowerer.declare_real_local(entry, name, local.span, None)
        } else {
            let integer = local.kind == ProcessLocalKind::Integer;
            let shape = routines::RoutineShape {
                real: false,
                two_state: false,
                integer,
                signed: integer,
                packed: integer || local.range.is_some(),
                bounds: if integer {
                    INTEGER_BOUNDS
                } else {
                    local.range.unwrap_or(VectorBounds::SCALAR)
                },
            };
            lowerer.declare_local(entry, name, shape, local.span, None)
        };
        if let Some(bounds) = local.unpacked {
            let dimensions: Vec<_> = local.dimensions.iter().map(|d| (d.msb, d.lsb)).collect();
            let layout = crate::array_index::UnpackedArrayLayout::new(
                &dimensions,
                crate::semantic::max_array_elements(),
            )
            .ok()?;
            lowerer.locals[usize::from(id)].frame_array =
                Some(Box::new(local_arrays::RoutineArray {
                    whole_values: true,
                    layout,
                    dimensions,
                    bounds,
                }));
        }
    }
    Some(())
}

/// Bind the shapes of directly referenced locals for type queries. Only a
/// static routine initializer also sees initial storage values. Called
/// functions still see their own declaring module's constants.
fn bind_expression_locals(
    lowerer: &mut ProcessLowerer<'_>,
    entry: BlockId,
    expression: &Expression,
    scope: &ProcessLowerer<'_>,
    initial_values: bool,
) {
    lowerer.sv_visible_through = scope.sv_visible_through;
    let mut names = BTreeSet::new();
    collect_expression_reads(expression, &mut names);
    lowerer.scopes.push(Vec::new());
    for name in names {
        let Some(local) = scope.lookup_local(&name) else {
            continue;
        };
        let local = &scope.locals[usize::from(local)];
        let initial = local
            .shared
            .filter(|_| initial_values && local.array.is_none())
            .and_then(|signal| scope.signals[usize::from(signal)].initial_value.as_ref())
            .map(|value| match value {
                DigitalInitialValue::Real(value) => lowerer.real_constant(*value),
                DigitalInitialValue::FourState(bits) => lowerer.builder.push_leaf(
                    CfgValueType::FourState {
                        width: bits.width(),
                    },
                    CfgValueKind::FourStateConstant(bits.clone()),
                ),
            })
            .or_else(|| {
                let bits = local.static_const.as_deref()?;
                Some(lowerer.builder.push_leaf(
                    CfgValueType::FourState {
                        width: bits.width(),
                    },
                    CfgValueKind::FourStateConstant(bits.clone()),
                ))
            });
        let id = if local.real {
            lowerer.declare_real_local(entry, local.name.clone(), local.span, initial)
        } else {
            lowerer.declare_local(
                entry,
                local.name.clone(),
                local.routine_shape(),
                local.span,
                initial,
            )
        };
        lowerer.locals[usize::from(id)].const_lifetime = local.const_lifetime;
        if let Some((bounds, _)) = local.array {
            let array = scope
                .array_declaration(&name)
                .expect("static array declaration");
            // Retain the element store only for declaration assignments.
            // Shape queries still bind without access to any stored value.
            if initial_values {
                lowerer.locals[usize::from(id)].array = local.array;
            }
            lowerer.locals[usize::from(id)].frame_array =
                Some(Box::new(local_arrays::RoutineArray {
                    whole_values: true,
                    layout: array.layout().expect("checked array dimensions"),
                    dimensions: array.declared_dimensions().to_vec(),
                    bounds,
                }));
        } else if let Some(array) = &local.frame_array {
            lowerer.locals[usize::from(id)].frame_array = Some(array.clone());
        }
    }
}

pub(super) fn static_initializer(
    name: &str,
    size: AssignmentSize,
    expression: &Expression,
    span: Span,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    scope: Option<&ProcessLowerer<'_>>,
) -> Result<DigitalInitialValue, Vec<DigitalLoweringDiagnostic>> {
    static_expression(
        name,
        StaticTarget::Word(size),
        expression,
        span,
        constants,
        time_scale,
        scope,
    )
}

enum StaticTarget {
    Word(AssignmentSize),
    Condition,
}

fn static_expression(
    name: &str,
    target: StaticTarget,
    expression: &Expression,
    span: Span,
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    scope: Option<&ProcessLowerer<'_>>,
) -> Result<DigitalInitialValue, Vec<DigitalLoweringDiagnostic>> {
    let width = match target {
        StaticTarget::Word(size) => size.width,
        StaticTarget::Condition => 1,
    };
    let real = width == 0;
    let refuse = |detail: String| {
        vec![DigitalLoweringDiagnostic::refusal(
            format!("The initial value of `{name}` {detail}"),
            span.into(),
        )]
    };
    let functions = constant_functions::lower(&[expression], constants, time_scale)?;
    let empty_index = HashMap::new();
    let empty_analog = HashMap::new();
    let empty_arrays = HashMap::new();
    let empty_array_names = HashSet::new();
    let mut probes = Vec::new();
    let mut signals = Vec::new();
    let mut lowerer = ProcessLowerer {
        calls: Default::default(),
        analog_local_inputs: HashMap::new(),
        process: None,
        routines: &functions.table,
        local_arrays: Vec::new(),
        constant_expression: true,
        sv_visible_through: None,
        time_scale,
        signals: &mut signals,
        arrays: &empty_arrays,
        array_names: &empty_array_names,
        index: &empty_index,
        constants,
        analog_variables: &empty_analog,
        probes: &mut probes,
        builder: ProcessBuilder::new(),
        diagnostics: Vec::new(),
        locals: Vec::new(),
        scopes: Vec::new(),
        static_scopes: HashMap::new(),
        static_local_count: 0,
        block_path: Vec::new(),
        named_locals: Vec::new(),
        driver_array: None,
    };
    let entry = lowerer.builder.create_block();
    lowerer.builder.seal_block(entry);
    if let Some(scope) = scope {
        bind_expression_locals(&mut lowerer, entry, expression, scope, true);
    }
    let value = match target {
        StaticTarget::Condition => lowerer.condition(entry, expression),
        StaticTarget::Word(_) if real => lowerer.real_expression(entry, expression),
        StaticTarget::Word(size) => fixed_assignment(&mut lowerer, entry, expression, size),
    };
    lowerer.builder.set_terminator(entry, CfgTerminator::Return);
    if !lowerer.diagnostics.is_empty() {
        return Err(lowerer.diagnostics);
    }
    let (function, outputs) = lowerer
        .builder
        .finish_with_outputs(entry, &[value])
        .map_err(|error| {
            refuse(format!(
                "could not be checked ({error:?}); this is a fault in \
                                         RSpice, please report it with this file"
            ))
        })?;
    let value = evaluate_constant_expression(
        function,
        outputs[0],
        span.into(),
        functions.routines,
        ConstantScope {
            initial_signals: scope.map_or(&[][..], |scope| scope.signals.as_slice()),
            ..Default::default()
        },
    )
    .map_err(|error| refuse(format!("cannot be computed: {error}")))?;
    Ok(match value {
        DigitalScalar::FourState(value) if !real => DigitalInitialValue::FourState(value),
        DigitalScalar::Integer(value) if !real => {
            DigitalInitialValue::FourState(FourStateValue::from_integer(width, i128::from(value)))
        }
        DigitalScalar::Real(value) if real && value.is_finite() => DigitalInitialValue::Real(value),
        _ => {
            return Err(refuse(
                "must be a finite number for a real variable, or a constant integer for a vector"
                    .into(),
            ));
        }
    })
}

// Implicit sensitivity excludes declaration initializers and event expressions.
// Parameter resolution must inspect both, and respect lexical shadowing.
fn collect_parameters(
    statement: &DigitalStatement,
    locals: &BTreeSet<String>,
    sv: bool,
    reads: &mut BTreeSet<String>,
) {
    let expression =
        |value: &Expression, reads: &mut BTreeSet<String>| collect_visible(value, locals, reads);
    let timing = |control: &TimingControl, reads: &mut BTreeSet<String>| match control {
        TimingControl::Delay(delay) => expression(&delay.value, reads),
        TimingControl::Event(event) => {
            if let Some(count) = &event.repeat {
                expression(count, reads);
            }
            if let crate::ast::Sensitivity::Explicit(terms) = &event.sensitivity {
                for term in terms {
                    expression(&term.signal, reads);
                }
            }
        }
    };
    match statement {
        DigitalStatement::Jump(crate::ast::DigitalJump::Return(Some(value)), _) => {
            expression(value, reads);
        }
        DigitalStatement::Jump(..) | DigitalStatement::Null(_) | DigitalStatement::Disable(_) => {}
        DigitalStatement::TaskEnable(enable) => {
            for argument in &enable.args {
                expression(argument, reads);
            }
        }
        DigitalStatement::EventTrigger(trigger) => {
            let mut names = BTreeSet::new();
            collect_lvalue_index_reads(&trigger.target, &mut names);
            reads.extend(names.into_iter().filter(|name| !locals.contains(name)));
        }
        DigitalStatement::ProceduralContinuous(statement) => {
            let mut names = BTreeSet::new();
            collect_lvalue_index_reads(&statement.target, &mut names);
            reads.extend(names.into_iter().filter(|name| !locals.contains(name)));
            if let Some(value) = &statement.value {
                expression(value, reads);
            }
        }
        DigitalStatement::Wait(wait) => {
            expression(&wait.condition, reads);
            if let Some(inner) = &wait.statement {
                collect_parameters(inner, locals, sv, reads);
            }
        }
        DigitalStatement::SystemTask(task) => {
            for argument in &task.args {
                expression(argument, reads);
            }
        }
        DigitalStatement::Block(block) | DigitalStatement::Fork(block) => {
            let locals = collect_declarations(
                &block.variables,
                &block.digital_variables,
                locals.clone(),
                sv,
                reads,
            );
            for child in &block.statements {
                collect_parameters(child, &locals, sv, reads);
            }
        }
        DigitalStatement::BlockingAssign(assign) | DigitalStatement::NonblockingAssign(assign) => {
            expression(&assign.value, reads);
            let mut names = BTreeSet::new();
            collect_lvalue_index_reads(&assign.target, &mut names);
            reads.extend(names.into_iter().filter(|name| !locals.contains(name)));
            if let Some(control) = &assign.timing {
                timing(control, reads);
            }
        }
        DigitalStatement::Conditional(branch) => {
            expression(&branch.condition, reads);
            collect_parameters(&branch.then_branch, locals, sv, reads);
            if let Some(branch) = &branch.else_branch {
                collect_parameters(branch, locals, sv, reads);
            }
        }
        DigitalStatement::Case(case) => {
            expression(&case.selector, reads);
            for item in &case.items {
                for label in &item.labels {
                    expression(label, reads);
                }
                collect_parameters(&item.statement, locals, sv, reads);
            }
            if let Some(branch) = &case.default {
                collect_parameters(branch, locals, sv, reads);
            }
        }
        DigitalStatement::For(loop_) => {
            for assignment in loop_.init.iter().chain(&*loop_.update) {
                collect_parameters(
                    &DigitalStatement::BlockingAssign(assignment.clone()),
                    locals,
                    sv,
                    reads,
                );
            }
            expression(&loop_.condition, reads);
            collect_parameters(&loop_.body, locals, sv, reads);
        }
        DigitalStatement::While(loop_) => {
            expression(&loop_.condition, reads);
            collect_parameters(&loop_.body, locals, sv, reads);
        }
        DigitalStatement::Repeat(loop_) => {
            expression(&loop_.count, reads);
            collect_parameters(&loop_.body, locals, sv, reads);
        }
        DigitalStatement::Forever(loop_) => collect_parameters(&loop_.body, locals, sv, reads),
        DigitalStatement::Timing(wait) => {
            timing(&wait.control, reads);
            if let Some(body) = &wait.statement {
                collect_parameters(body, locals, sv, reads);
            }
        }
    }
}

fn collect_routine_parameters(
    routine: &crate::ast::DigitalRoutine,
    need: constant_functions::Requirement,
    reads: &mut BTreeSet<String>,
) {
    if let crate::ast::DigitalRoutineKind::Function(ty) = &routine.kind
        && let Some(range) = &ty.range
    {
        collect_expression_reads(&range.msb, reads);
        collect_expression_reads(&range.lsb, reads);
    }
    let mut locals = BTreeSet::new();
    for (group, scoped) in routine.formal_declarations() {
        if let Some(range) = &group[0].ty.range {
            for bound in [&range.msb, &range.lsb] {
                if scoped {
                    collect_visible(bound, &locals, reads);
                } else {
                    collect_expression_reads(bound, reads);
                }
            }
        }
        locals.extend(group.iter().map(|arg| arg.name.to_string()));
    }
    if need == constant_functions::Requirement::Signature {
        return;
    }
    locals.insert(routine.name.to_string());
    let sv = routine.language == SourceLanguage::SystemVerilog;
    let locals = collect_declarations(
        &routine.variables,
        &routine.digital_variables,
        locals,
        sv,
        reads,
    );
    collect_parameters(&routine.body, &locals, sv, reads);
}

fn collect_declarations(
    variables: &[crate::ast::VariableDecl],
    digital_variables: &[crate::ast::DigitalVariableDecl],
    mut locals: BTreeSet<String>,
    sv: bool,
    reads: &mut BTreeSet<String>,
) -> BTreeSet<String> {
    use crate::semantic::BlockDeclaration;

    // A packed range belongs to the entire declaration. Unpacked bounds
    // belong to each name and can refer to earlier names in the same list.
    for group in BlockDeclaration::ordered(variables, digital_variables, sv) {
        if let BlockDeclaration::Packed(declaration) = &group
            && let Some(range) = &declaration.range
        {
            for bound in [&range.msb, &range.lsb] {
                if sv && declaration.inherited_bounds() {
                    collect_expression_reads(bound, reads);
                } else {
                    collect_visible(bound, &locals, reads);
                }
            }
        }
        let mut visit =
            |name: &str, dimensions: &[crate::ast::ArrayDimension], init: &Option<Expression>| {
                for dimension in dimensions {
                    collect_visible(&dimension.start, &locals, reads);
                    collect_visible(&dimension.end, &locals, reads);
                }
                if sv {
                    locals.insert(name.to_owned());
                    if let Some(value) = init {
                        collect_visible(value, &locals, reads);
                    }
                }
            };
        match group {
            BlockDeclaration::Numeric(d) => {
                for item in &d.items {
                    visit(&item.name, &item.dimensions, &item.init);
                }
            }
            BlockDeclaration::Packed(d) => {
                for item in &d.items {
                    visit(&item.name, &item.dimensions, &item.init);
                }
            }
        }
    }
    if !sv {
        // Older dialects resolve bounds outside the block, then make the
        // entire block visible to declaration assignments.
        let items = variables
            .iter()
            .flat_map(|d| &d.items)
            .map(|item| (&item.name, &item.init))
            .chain(
                digital_variables
                    .iter()
                    .flat_map(|d| &d.items)
                    .map(|item| (&item.name, &item.init)),
            );
        locals.extend(items.clone().map(|(name, _)| name.to_string()));
        for value in items.filter_map(|(_, init)| init.as_ref()) {
            collect_visible(value, &locals, reads);
        }
    }
    locals
}

fn collect_visible(value: &Expression, locals: &BTreeSet<String>, reads: &mut BTreeSet<String>) {
    if locals.is_empty() {
        collect_expression_reads(value, reads);
        return;
    }
    let mut names = BTreeSet::new();
    collect_expression_reads(value, &mut names);
    reads.extend(names.into_iter().filter(|name| !locals.contains(name)));
}

/// The names a constant expression reads, with the parameters read by the
/// functions it calls (section 10.4.5 e: they must be resolved first).
fn constant_reads(
    expression: &Expression,
    functions: &[crate::ast::DigitalRoutine],
    reads: &mut BTreeSet<String>,
) {
    collect_expression_reads(expression, reads);
    constant_function_reads(expression, functions, reads);
}

/// Free names in the function bodies reached by an expression, excluding
/// arguments and other local declarations shadowing module parameters.
pub(crate) fn constant_function_reads(
    expression: &Expression,
    functions: &[crate::ast::DigitalRoutine],
    reads: &mut BTreeSet<String>,
) {
    for (function, need) in constant_functions::reachable(functions, &[expression]) {
        collect_routine_parameters(function, need, reads);
    }
}

/// Close an instance override in its parent's scope using the child's declared
/// assignment type. Only source expressions cross back into elaboration.
fn diagnostic(errors: Vec<DigitalLoweringDiagnostic>) -> String {
    errors
        .into_iter()
        .map(|e| e.diagnostic.message)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Parameter arrays occupy one immutable bit vector. For an ambiguous
/// predicate IEEE 1800 11.4.11 compares whole outer elements, unlike a
/// packed conditional which would preserve individual matching bits.
// Validate both operands, including an unselected one. Only an ambiguous
// choice needs an element-by-element merge. Keep nested choices off the
// native stack, as for process expressions.
fn fold_array_choices<T, E>(
    value: &Expression,
    predicate: impl Fn(&Expression) -> Result<FourStateBit, E>,
    operand: impl Fn(&Expression) -> Result<T, E>,
    merge: impl Fn(&mut T, T),
) -> Result<T, E> {
    if !matches!(value, Expression::Conditional(_)) {
        return operand(value);
    }
    enum Work<'a> {
        Eval(&'a Expression),
        Merge(FourStateBit),
    }
    let mut work = vec![Work::Eval(value)];
    let mut values = Vec::new();
    while let Some(item) = work.pop() {
        match item {
            Work::Eval(Expression::Conditional(branch)) => {
                work.push(Work::Merge(predicate(&branch.condition)?));
                work.push(Work::Eval(&branch.else_expr));
                work.push(Work::Eval(&branch.then_expr));
            }
            Work::Eval(expr) => values.push(operand(expr)?),
            Work::Merge(condition) => {
                let alternate = values.pop().expect("second array branch");
                let selected = values.last_mut().expect("first array branch");
                match condition {
                    FourStateBit::One => {}
                    FourStateBit::Zero => *selected = alternate,
                    FourStateBit::Unknown | FourStateBit::HighImpedance => {
                        merge(selected, alternate)
                    }
                }
            }
        }
    }
    Ok(values.pop().expect("array result"))
}

pub(crate) fn array_parameter_choice(
    value: &Expression,
    source: &DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
    width: u32,
    stride: u32,
    two_state: bool,
) -> Result<Expression, String> {
    let (value, _) = source.given.fold(value)?;
    let resolved = resolve(source, time, &[], &[], &[], [&*value]).map_err(diagnostic)?;
    let eval = |expr: &Expression| {
        constant_value(expr, &resolved, time, None, Context::SELF_DETERMINED, None)
            .map(|(v, _)| v)
            .ok_or("a parameter array choice needs constant operands")
    };
    let bits = fold_array_choices(
        &value,
        |test| -> Result<_, String> {
            Ok(match eval(test)? {
                DigitalScalar::FourState(v) => crate::canonical_ir::digital_value::truth(&v),
                DigitalScalar::Integer(0) | DigitalScalar::Real(0.0) => FourStateBit::Zero,
                DigitalScalar::Integer(_) | DigitalScalar::Real(_) => FourStateBit::One,
                DigitalScalar::Effect => {
                    return Err("a parameter array predicate must be constant".into());
                }
            })
        },
        |expr| {
            let DigitalScalar::FourState(mut bits) = eval(expr)? else {
                return Err("expected an integral parameter array value".into());
            };
            if bits.width() != width {
                return Err("a parameter array choice has mismatched storage widths".into());
            }
            if two_state {
                bits.coerce_two_state();
            }
            Ok(bits)
        },
        |selected, alternate| {
            if *selected == alternate && !selected.has_unknown() {
                return;
            }
            let default = if two_state {
                FourStateBit::Zero
            } else {
                FourStateBit::Unknown
            };
            for start in (0..width).step_by(stride as usize) {
                let row = start..start + stride;
                // Array equality uses ==. X or Z cannot establish
                // equality even when both encodings are identical.
                if row.clone().any(|i| {
                    let bit = selected.bit(i);
                    matches!(bit, FourStateBit::Unknown | FourStateBit::HighImpedance)
                        || bit != alternate.bit(i)
                }) {
                    for i in row {
                        selected.set_bit(i, default);
                    }
                }
            }
        },
    )?;
    packed_literal(&bits, false, value.span())
}

pub(super) fn override_literal(
    declaration: &ParameterDecl,
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<Expression, String> {
    let declaration = source.given.declaration(declaration)?;
    let declaration = declaration.as_ref();
    let expression = declaration
        .default
        .as_ref()
        .ok_or("missing override expression")?;
    if declaration.param_type == ParamType::String {
        return Err(
            "string digital parameter overrides require additional constant lowering".into(),
        );
    }
    let mut required = vec![expression];
    if let Some(range) = &declaration.packed_range {
        required.extend([&range.msb, &range.lsb]);
    }
    let mut resolved = resolve(source, time_scale, &[], &[], &[], required).map_err(diagnostic)?;
    if !declaration.dimensions.is_empty() {
        let Expression::ArrayLiteral(pattern) = expression else {
            return Err("array parameter overrides require an assignment pattern".into());
        };
        if !pattern.assignment_pattern {
            return Err("array parameter overrides require an assignment pattern".into());
        }
        let mut element = declaration.clone();
        element.dimensions.clear();
        element.default = None;
        return close_override_pattern(expression, &element, &mut resolved, time_scale, 0);
    }
    // This name cannot shadow an operand: the expression is evaluated before
    // resolve_one publishes its result in the constant environment.
    let name = "$rspice_override";
    resolve_one(
        name,
        declaration,
        &mut resolved,
        time_scale,
        source.icarus_parameter_widths,
    )
    .map_err(diagnostic)?;
    resolved_literal(name, &resolved, declaration.span)
}

/// Resolve every leaf in the parent's constant environment. Keep pattern
/// topology and replication until the child's effective bounds are available;
/// this avoids assigning elements using the child's unspecialized shape.
fn close_override_pattern(
    expression: &Expression,
    element: &ParameterDecl,
    resolved: &mut ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    depth: usize,
) -> Result<Expression, String> {
    if depth >= crate::array_values::MAX_REPLICATION_NESTING {
        return Err("array override pattern exceeds the supported nesting depth".into());
    }
    if let Expression::ArrayLiteral(pattern) = expression
        && pattern.assignment_pattern
    {
        let mut pattern = pattern.clone();
        close_override_elements(
            &mut pattern.elements,
            element,
            resolved,
            time_scale,
            depth + 1,
        )?;
        return Ok(Expression::ArrayLiteral(pattern));
    }
    let mut leaf = element.clone();
    leaf.default = Some(expression.clone());
    // This key cannot collide with an authored or escaped source identifier.
    let name = "\0rspice_override_element";
    resolved.bits.remove(name);
    // A typed array pattern assigns to the declared element width.
    resolve_one(name, &leaf, resolved, time_scale, false).map_err(diagnostic)?;
    // Numeric integer arrays use the analog numeric declaration contract.
    // The assignment has already rounded/truncated in the typed evaluator;
    // retain its exact integer spelling for subsequent numeric analysis.
    if element.param_type == ParamType::Integer
        && element.type_is_explicit
        && let Some(value) = resolved.integer(name)
    {
        return Ok(Expression::Number(crate::ast::NumberLit {
            value: value as f64,
            raw: value.to_string().into(),
            span: expression.span(),
        }));
    }
    resolved_literal(name, resolved, expression.span())
}

fn close_override_elements(
    elements: &mut [crate::ast::ArrayLiteralElement],
    element: &ParameterDecl,
    resolved: &mut ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
    depth: usize,
) -> Result<(), String> {
    use crate::ast::ArrayLiteralElement;
    if depth >= crate::array_values::MAX_REPLICATION_NESTING {
        return Err("array override pattern exceeds the supported nesting depth".into());
    }
    for item in elements {
        match item {
            ArrayLiteralElement::Value(value) => {
                *value = close_override_pattern(value, element, resolved, time_scale, depth)?;
            }
            ArrayLiteralElement::Replication(replication) => {
                let Some(crate::numeric_literal::NumericLiteralValue::Integer(count)) =
                    scalar(&replication.count, resolved, time_scale)
                else {
                    return Err(
                        "array override replication count must be an integer constant expression"
                            .into(),
                    );
                };
                if count < 0 {
                    return Err("array override replication count must be non-negative".into());
                }
                *replication.count = Expression::Number(crate::ast::NumberLit {
                    value: count as f64,
                    raw: count.to_string().into(),
                    span: replication.count.span(),
                });
                close_override_elements(
                    &mut replication.elements,
                    element,
                    resolved,
                    time_scale,
                    depth + 1,
                )?;
            }
        }
    }
    Ok(())
}

/// Close a default in its defining module, before the instance is connected.
/// Reuse declaration sizing and unpacked-array storage order for every word.
pub(crate) fn input_default(
    signal: &AnalyzedDigitalSignal,
    expression: &Expression,
    source: &DigitalConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<Vec<Expression>, String> {
    let (expression, _) = source.given.fold(expression)?;
    let span = expression.span();
    let constants =
        resolve(source, time_scale, &[], &[], &[], [&*expression]).map_err(diagnostic)?;
    let mut port = signal.clone();
    port.initializer = Some(expression.into_owned());
    initializers(&port, &constants, time_scale)
        .map_err(diagnostic)?
        .into_iter()
        .map(|element| match element {
            Some(DigitalInitialValue::FourState(value)) => {
                packed_literal(&value, signal.signedness.is_signed(), span)
            }
            Some(DigitalInitialValue::Real(value)) => Ok(real_literal(value, span)),
            None => Err("input default is missing an element".into()),
        })
        .collect()
}

fn resolved_literal(
    name: &str,
    resolved: &ResolvedConstants,
    span: crate::source::Span,
) -> Result<Expression, String> {
    if let Some((value, ty)) = resolved.bits.get(name) {
        return packed_literal(value, ty.signed, span);
    }
    let value = resolved
        .real(name)
        .ok_or("non-finite parameter overrides require non-finite real execution")?;
    Ok(real_literal(value, span))
}

fn packed_literal(
    value: &FourStateValue,
    signed: bool,
    span: crate::source::Span,
) -> Result<Expression, String> {
    let raw = format!(
        "{}'{}b{}",
        value.width(),
        if signed { "s" } else { "" },
        value.spelling()
    );
    let literal = crate::four_state::decode(&raw).map_err(|error| error.to_string())?;
    Ok(Expression::Digital(crate::ast::DigitalExpr::FourState(
        crate::ast::FourStateLit {
            value: literal,
            span,
        },
    )))
}

fn real_literal(value: f64, span: crate::source::Span) -> Expression {
    Expression::Number(crate::ast::NumberLit {
        value,
        raw: format!("{value:e}").into(),
        span,
    })
}
