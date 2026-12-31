//! Constant function calls (IEEE 1364-2005 section 10.4.5).
//!
//! A parameter, a range or an initializer may call a function of its own
//! module. The call runs at elaboration on the interpreter that runs
//! processes. The functions it reaches are lowered against the resolved
//! parameters and nothing else, so a body that reads a signal is refused, and
//! with every variable in a frame slot, so each call starts from fresh
//! variables whether the function is static or automatic. A system task in a
//! body is ignored (rule d).
use super::super::digital::{DigitalRoutine, DigitalScopeId};
use super::routines::{RoutineScope, RoutineTable, lower_routine, source_signatures};
use super::*;
use crate::ast::{DigitalLValue, DigitalRoutine as SourceRoutine};
use crate::semantic::AnalyzedDigitalRoutine;

/// The functions a constant expression reaches, lowered for elaboration.
#[derive(Default)]
pub(super) struct ConstantRoutines {
    pub table: RoutineTable,
    pub routines: Vec<DigitalRoutine>,
    /// Allocated only for calls reaching a generated function.
    pub generated: Vec<bool>,
}

/// A fixed-size query needs the function's type, even when its body would
/// not be legal in a constant expression (IEEE 1800-2017 20.6.2, 20.7).
#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub(super) enum Requirement {
    Signature,
    Body,
}

/// A bound can recursively require another function's type or body. Only
/// active elaboration stages participate in cycles. Calling a recursive
/// function at run time, or querying its result from its body, remains legal.
#[derive(Default)]
pub(super) struct Preparing {
    active: std::cell::RefCell<Vec<(SmolStr, Requirement)>>,
    signatures: std::cell::RefCell<RoutineTable>,
}

// A copy of the constants may be extended or shadowed independently.
impl Clone for Preparing {
    fn clone(&self) -> Self {
        Self::default()
    }
}

pub(super) struct Active<'a> {
    stack: &'a Preparing,
}

impl Preparing {
    pub(super) fn enter(&self, name: &SmolStr, need: Requirement) -> Option<Active<'_>> {
        let mut active = self.active.borrow_mut();
        if active
            .iter()
            .any(|(item, stage)| item == name && *stage == need)
        {
            return None;
        }
        active.push((name.clone(), need));
        Some(Active { stack: self })
    }
}

impl Active<'_> {
    // Multiple bounds can depend on the same function. Reuse completed
    // types only while an enclosing declaration borrows these constants.
    pub(super) fn signature(&self, name: &str) -> Option<routines::RoutineSignature> {
        self.stack.signatures.borrow().get(name).cloned()
    }

    pub(super) fn remember(&self, name: &SmolStr, signature: &routines::RoutineSignature) {
        if self.stack.active.borrow().len() > 1 {
            self.stack
                .signatures
                .borrow_mut()
                .insert(name.clone(), signature.clone());
        }
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut active = self.stack.active.borrow_mut();
        active.pop();
        if active.is_empty() {
            self.stack.signatures.borrow_mut().clear();
        }
    }
}

/// Preserve declaration order. A call may first be seen under a query and
/// later as an executable expression, including through another function.
pub(super) fn reachable<'f>(
    functions: &'f [SourceRoutine],
    roots: &[&Expression],
) -> Vec<(&'f SourceRoutine, Requirement)> {
    walk(functions, roots, true)
}

fn walk<'f>(
    functions: &'f [SourceRoutine],
    roots: &[&Expression],
    include_bounds: bool,
) -> Vec<(&'f SourceRoutine, Requirement)> {
    if functions.is_empty() {
        return Vec::new();
    }
    let mut reached = vec![None; functions.len()];
    let mut pending = Vec::new();
    for root in roots {
        mark_calls(functions, root, &mut reached, &mut pending);
    }
    while let Some((index, need)) = pending.pop() {
        if reached[index] != Some(need) {
            continue;
        }
        let mut expressions = Vec::new();
        if include_bounds {
            routine_expressions(&functions[index], need, &mut expressions);
        } else if need == Requirement::Body {
            body_expressions(&functions[index], false, &mut expressions);
        }
        for expression in expressions {
            mark_calls(functions, expression, &mut reached, &mut pending);
        }
    }
    functions
        .iter()
        .zip(reached)
        .filter_map(|(function, need)| Some((function, need?)))
        .collect()
}

fn mark_calls(
    functions: &[SourceRoutine],
    expression: &Expression,
    reached: &mut [Option<Requirement>],
    pending: &mut Vec<(usize, Requirement)>,
) {
    use Requirement::{Body, Signature};
    let mut nested = Vec::new();
    let mut next = Some((expression, Body));
    while let Some((root, need)) = next {
        crate::ast::visit_expression_while(root, &mut |node| {
            if let Expression::SystemFunction(call) = node {
                if call.name == crate::ast::BITS_TYPE {
                    nested.extend(call.args.iter().map(|bound| (bound, Body)));
                    return false;
                }
                if (call.is_object_query() || call.name == crate::ast::PACKED_SUBARRAY)
                    && let Some((operand, rest)) = call.args.split_first()
                {
                    nested.push((operand, Signature));
                    nested.extend(rest.iter().map(|arg| (arg, need)));
                    return false;
                }
            }
            if need == Signature && split_width_operands(node, &mut nested) {
                return false;
            }
            if let Expression::Call(call) = node
                && !call.resolved_builtin
                && let Some(index) = functions
                    .iter()
                    .position(|function| function.name == call.name)
                && reached[index] < Some(need)
            {
                reached[index] = Some(need);
                pending.push((index, need));
            }
            true
        });
        next = nested.pop();
    }
}

/// Sizes, ranges and replication counts need constant values even when
/// the data bits of the enclosing operand are never read.
fn split_width_operands<'a>(
    expression: &'a Expression,
    nested: &mut Vec<(&'a Expression, Requirement)>,
) -> bool {
    use crate::ast::{DigitalExpr, IntegralCastTarget, PackedSelect};
    use Requirement::{Body, Signature};
    match expression {
        Expression::ArrayLiteral(literal) => {
            let mut items: Vec<_> = literal.elements.iter().collect();
            while let Some(item) = items.pop() {
                match item {
                    ArrayLiteralElement::Value(value) => nested.push((value, Signature)),
                    ArrayLiteralElement::Replication(rep) => {
                        nested.push((&rep.count, Body));
                        items.extend(&rep.elements);
                    }
                }
            }
        }
        Expression::Digital(DigitalExpr::IntegralCast(cast)) => {
            if let IntegralCastTarget::Width(width) = &cast.target {
                nested.push((width, Body));
            }
            nested.push((&cast.operand, Signature));
        }
        Expression::Digital(DigitalExpr::PartSelect(part)) => {
            nested.extend([(part.msb.as_ref(), Body), (part.lsb.as_ref(), Body)]);
        }
        Expression::Digital(DigitalExpr::IndexedPartSelect(part)) => {
            nested.extend(part.indices.iter().map(|index| (index, Signature)));
            nested.extend(part.dynamic_origin().map(|index| (index, Signature)));
            nested.push((&part.base, Signature));
            nested.push((&part.width, Body));
        }
        Expression::Digital(DigitalExpr::ArraySelect(array)) => {
            let PackedSelect::Part { msb, lsb } = &array.select else {
                return false;
            };
            nested.push((&array.index, Signature));
            nested.extend(
                array
                    .additional_indices
                    .iter()
                    .map(|index| (index, Signature)),
            );
            nested.extend([(msb.as_ref(), Body), (lsb.as_ref(), Body)]);
        }
        _ => return false,
    }
    true
}

pub(super) fn routine_expressions<'a>(
    routine: &'a SourceRoutine,
    need: Requirement,
    out: &mut Vec<&'a Expression>,
) {
    let result = match &routine.kind {
        crate::ast::DigitalRoutineKind::Function(ty) => Some(ty.as_ref()),
        crate::ast::DigitalRoutineKind::Task | crate::ast::DigitalRoutineKind::VoidFunction => None,
    };
    for range in routine
        .arguments
        .iter()
        .map(|argument| &argument.ty)
        .chain(result)
        .filter_map(|ty| ty.range.as_ref())
    {
        out.extend([&range.msb, &range.lsb]);
    }
    if need == Requirement::Body {
        body_expressions(routine, true, out);
    }
}

fn body_expressions<'a>(
    routine: &'a SourceRoutine,
    include_bounds: bool,
    out: &mut Vec<&'a Expression>,
) {
    variable_expressions(
        &routine.variables,
        &routine.digital_variables,
        include_bounds,
        out,
    );
    statement_expressions(&routine.body, include_bounds, out);
}

fn variable_expressions<'a>(
    variables: &'a [crate::ast::VariableDecl],
    digital_variables: &'a [crate::ast::DigitalVariableDecl],
    include_bounds: bool,
    out: &mut Vec<&'a Expression>,
) {
    for item in variables.iter().flat_map(|declaration| &declaration.items) {
        out.extend(&item.init);
        if include_bounds {
            for dimension in &item.dimensions {
                out.extend([&dimension.start, &dimension.end]);
            }
        }
    }
    for declaration in digital_variables {
        if include_bounds && let Some(range) = &declaration.range {
            out.extend([&range.msb, &range.lsb]);
        }
        for item in &declaration.items {
            out.extend(&item.init);
            if include_bounds {
                for dimension in &item.dimensions {
                    out.extend([&dimension.start, &dimension.end]);
                }
            }
        }
    }
}

fn statement_expressions<'a>(
    statement: &'a DigitalStatement,
    include_bounds: bool,
    out: &mut Vec<&'a Expression>,
) {
    match statement {
        DigitalStatement::Block(block) | DigitalStatement::Fork(block) => {
            variable_expressions(
                &block.variables,
                &block.digital_variables,
                include_bounds,
                out,
            );
            for statement in &block.statements {
                statement_expressions(statement, include_bounds, out);
            }
        }
        DigitalStatement::BlockingAssign(assign) | DigitalStatement::NonblockingAssign(assign) => {
            out.push(&assign.value);
            lvalue_expressions(&assign.target, out);
        }
        DigitalStatement::Conditional(conditional) => {
            out.push(&conditional.condition);
            statement_expressions(&conditional.then_branch, include_bounds, out);
            if let Some(branch) = &conditional.else_branch {
                statement_expressions(branch, include_bounds, out);
            }
        }
        DigitalStatement::Case(case) => {
            out.push(&case.selector);
            for item in &case.items {
                out.extend(&item.labels);
                statement_expressions(&item.statement, include_bounds, out);
            }
            if let Some(default) = &case.default {
                statement_expressions(default, include_bounds, out);
            }
        }
        DigitalStatement::For(statement) => {
            for assign in statement.init.iter().chain(&*statement.update) {
                out.push(&assign.value);
                lvalue_expressions(&assign.target, out);
            }
            out.push(&statement.condition);
            statement_expressions(&statement.body, include_bounds, out);
        }
        DigitalStatement::While(statement) => {
            out.push(&statement.condition);
            statement_expressions(&statement.body, include_bounds, out);
        }
        DigitalStatement::Repeat(statement) => {
            out.push(&statement.count);
            statement_expressions(&statement.body, include_bounds, out);
        }
        DigitalStatement::Forever(statement) => {
            statement_expressions(&statement.body, include_bounds, out)
        }
        DigitalStatement::Timing(timing) => {
            if let Some(statement) = &timing.statement {
                statement_expressions(statement, include_bounds, out);
            }
        }
        DigitalStatement::Wait(wait) => {
            out.push(&wait.condition);
            if let Some(statement) = &wait.statement {
                statement_expressions(statement, include_bounds, out);
            }
        }
        DigitalStatement::SystemTask(task) => out.extend(&task.args),
        DigitalStatement::TaskEnable(enable) => out.extend(&enable.args),
        DigitalStatement::EventTrigger(trigger) => lvalue_expressions(&trigger.target, out),
        DigitalStatement::ProceduralContinuous(statement) => {
            lvalue_expressions(&statement.target, out);
            out.extend(&statement.value);
        }
        DigitalStatement::Jump(crate::ast::DigitalJump::Return(Some(value)), _) => out.push(value),
        DigitalStatement::Jump(..) | DigitalStatement::Disable(_) | DigitalStatement::Null(_) => {}
    }
}

fn lvalue_expressions<'a>(target: &'a DigitalLValue, out: &mut Vec<&'a Expression>) {
    match target {
        DigitalLValue::Identifier { .. } => {}
        DigitalLValue::BitSelect { index, .. } => out.push(index),
        DigitalLValue::PartSelect { msb, lsb, .. } => out.extend([&**msb, &**lsb]),
        DigitalLValue::ArraySelect(select) => out.extend(select.children()),
        DigitalLValue::IndexedPartSelect(select) => out.extend(select.children()),
        DigitalLValue::Concat { elements, .. } => {
            for element in elements {
                lvalue_expressions(element, out);
            }
        }
    }
}

/// Lower the functions `roots` reach against the resolved parameters.
pub(super) fn lower(
    roots: &[&Expression],
    constants: &ResolvedConstants,
    time_scale: crate::time_scale::ModuleTimeScale,
) -> Result<ConstantRoutines, Vec<DigitalLoweringDiagnostic>> {
    // Include declaration bounds during dependency discovery only. Building
    // each signature already resolves its bounds in their own scope. Also
    // lowering their transitive callees here doubles work at every level.
    let reached = walk(&constants.functions, roots, false);
    if reached.is_empty() {
        return Ok(ConstantRoutines::default());
    }
    let bodies = reached
        .iter()
        .filter_map(|&(routine, need)| (need == Requirement::Body).then_some(routine));
    if let Some(function) = bodies.clone().find(|f| {
        f.arguments
            .iter()
            .any(|a| a.direction != crate::ast::PortDirection::Input)
    }) {
        return Err(vec![DigitalLoweringDiagnostic::refusal(
            format!(
                "constant calls require input arguments only, but `{}` has an output or inout",
                function.name
            ),
            function.span.into(),
        )]);
    }
    // Number executable bodies first. Query-only entries need no IR, no
    // activation slots and no clone of the source statements.
    let signatures = reached
        .iter()
        .filter_map(|&(routine, need)| (need == Requirement::Signature).then_some(routine));
    let mut diagnostics = Vec::new();
    let table = source_signatures(
        bodies.clone().chain(signatures),
        &mut 0,
        constants,
        time_scale,
        &mut diagnostics,
        None,
    );
    let analyzed: Vec<_> = bodies
        .map(|routine| AnalyzedDigitalRoutine {
            routine: routine.clone(),
            suspends: false,
        })
        .collect();
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    let mut signals = Vec::new();
    let mut probes = Vec::new();
    let arrays = HashMap::new();
    let index = HashMap::new();
    let array_names = HashSet::new();
    let analog_variables = HashMap::new();
    let mut calls = PlanCalls {
        disabled: std::sync::Arc::new(super::disable::disabled_names(
            analyzed.iter().map(|routine| &routine.routine.body),
        )),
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
    let mut routines = Vec::with_capacity(analyzed.len());
    let mut generated = Vec::new();
    for routine in &analyzed {
        let name = &routine.routine.name;
        let Some(_active) = constants.preparing.enter(name, Requirement::Body) else {
            return Err(vec![DigitalLoweringDiagnostic::refusal(
                format!("circular dependency while preparing constant function `{name}`"),
                routine.routine.span.into(),
            )]);
        };
        if routine.routine.generated_path.is_some() {
            generated.resize(routines.len() + 1, false);
            generated[routines.len()] = true;
        }
        routines.push(lower_routine(
            routine,
            RoutineScope {
                declared_arrays: &mut Vec::new(),
                signals: &mut signals,
                arrays: &arrays,
                index: &index,
                array_names: &array_names,
                constants,
                analog_variables: &analog_variables,
                probes: &mut probes,
                time_scale,
                calls: &mut calls,
                scope: &scope,
                routines: &table,
                prefix: "",
                constant: true,
                local_storage: &HashMap::new(),
                driver_array: None,
            },
        )?);
    }
    Ok(ConstantRoutines {
        table,
        routines,
        generated,
    })
}
