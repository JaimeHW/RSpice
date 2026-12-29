//! Source-level warnings for legal constructs that can silently change a model.

use super::function_effects::visit_targets;
use crate::ast::{
    AnalogStatement, Expression, FunctionDef, LValue, Module, ParamDirection, visit_expression,
};
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::HashSet;

/// Unnamed branches are shared even if their terminal order is reversed.
/// Only a later, unconditional flow consisting entirely of a noise source
/// is a clear hazard. In particular, the two arms of a switch are legal.
pub(super) fn warn_noise_replacing_potential(
    analyzer: &mut super::SemanticAnalyzer,
    module: &super::AnalyzedModule,
) {
    use super::{AnalogSiteGuard, SemanticWarningSite, flow_probes::BranchResolver};
    if module.noise_process_count == 0 || !module.contributions.iter().any(|c| !c.is_current) {
        return;
    }
    let resolver = BranchResolver {
        declared: &module.branches,
        grounds: &module.ground_nodes,
    };
    let mut voltages = std::collections::BTreeMap::new();
    for contribution in &module.contributions {
        if contribution.indirect || contribution.declared_branch.is_some() {
            continue;
        }
        let (key, p, n, _) = resolver.contribution(contribution);
        if !contribution.is_current {
            voltages.insert(key, contribution.span);
        } else if matches!(contribution.expression_guard, AnalogSiteGuard::None)
            && let Some(span) = voltages.remove(&key)
            && matches!(contribution.expression, Expression::NoiseSource(_))
        {
            analyzer.warn_listing(
                "VA-SEM-NOISE-REPLACES-POTENTIAL",
                format!("The noise current on ({p}, {n}) replaces any earlier voltage contribution on the same unnamed branch and contributes zero current in DC. Use a separate named branch for parallel noise"),
                contribution.span,
                vec![SemanticWarningSite { name: "earlier voltage contribution".into(), span }],
            );
        }
    }
}

/// Call `visit` on `statements` and every statement nested in them.
pub(super) fn each_statement(
    statements: &[AnalogStatement],
    visit: &mut impl FnMut(&AnalogStatement),
) {
    for statement in statements {
        visit(statement);
        match statement {
            AnalogStatement::Block(block) => each_statement(&block.statements, visit),
            AnalogStatement::Conditional(conditional) => {
                each_statement(std::slice::from_ref(&*conditional.then_branch), visit);
                if let Some(otherwise) = &conditional.else_branch {
                    each_statement(std::slice::from_ref(&**otherwise), visit);
                }
            }
            AnalogStatement::Case(case) => {
                for item in &case.items {
                    each_statement(std::slice::from_ref(&*item.statement), visit);
                }
                if let Some(default) = &case.default {
                    each_statement(std::slice::from_ref(&**default), visit);
                }
            }
            AnalogStatement::For(statement) => {
                each_statement(std::slice::from_ref(&*statement.body), visit);
            }
            AnalogStatement::While(statement) => {
                each_statement(std::slice::from_ref(&*statement.body), visit);
            }
            AnalogStatement::Repeat(statement) => {
                each_statement(std::slice::from_ref(&*statement.body), visit);
            }
            AnalogStatement::EventControl(statement) => {
                each_statement(std::slice::from_ref(&*statement.statement), visit);
            }
            _ => {}
        }
    }
}

/// Call `visit` on each expression `statement` itself evaluates, without the
/// statements nested in it.
pub(super) fn statement_expressions(
    statement: &AnalogStatement,
    visit: &mut impl FnMut(&Expression),
) {
    match statement {
        AnalogStatement::Assignment(assignment) => visit(&assignment.value),
        AnalogStatement::Contribution(contribution) => visit(&contribution.value),
        AnalogStatement::Conditional(conditional) => visit(&conditional.condition),
        AnalogStatement::Case(case) => {
            visit(&case.expr);
            case.items
                .iter()
                .flat_map(|item| &item.matches)
                .for_each(visit);
        }
        AnalogStatement::For(statement) => {
            visit(&statement.init);
            visit(&statement.condition);
            visit(&statement.update.value);
        }
        AnalogStatement::While(statement) => visit(&statement.condition),
        AnalogStatement::Repeat(statement) => visit(&statement.count),
        AnalogStatement::Call(call) => call.args.iter().for_each(visit),
        _ => {}
    }
}

/// The names `statements` may write: assignment targets, loop variables,
/// and every name passed to a call, which an output argument or a task such
/// as `$fscanf` can write. A list passed to one of `functions` that sets its
/// arguments writes the variables it lists.
pub(super) fn written_names(
    statements: &[AnalogStatement],
    functions: &[FunctionDef],
    written: &mut HashSet<SmolStr>,
) {
    let passed = |expression: &Expression, written: &mut HashSet<SmolStr>| {
        visit_expression(expression, &mut |expression| match expression {
            Expression::Call(call) => {
                written.extend(call.args.iter().filter_map(named));
                if let Some(function) = functions.iter().find(|known| known.name == call.name) {
                    for (argument, actual) in function.params.iter().zip(&call.args) {
                        if argument.direction != ParamDirection::Input {
                            visit_targets(actual, &mut |name| {
                                written.insert(name.clone());
                            });
                        }
                    }
                }
            }
            Expression::SystemFunction(call) => {
                written.extend(call.args.iter().filter_map(named));
            }
            _ => {}
        });
    };
    each_statement(statements, &mut |statement| {
        match statement {
            AnalogStatement::Assignment(assignment) => {
                written.insert(target_name(&assignment.target).clone());
            }
            AnalogStatement::For(statement) => {
                written.insert(statement.var.clone());
                written.insert(target_name(&statement.update.target).clone());
            }
            AnalogStatement::Call(call) => written.extend(call.args.iter().filter_map(named)),
            _ => {}
        }
        statement_expressions(statement, &mut |expression| passed(expression, written));
    });
}

fn named(expression: &Expression) -> Option<SmolStr> {
    match expression {
        Expression::Identifier(identifier) => Some(identifier.name.clone()),
        Expression::ArrayAccess(access) => Some(access.array.clone()),
        _ => None,
    }
}

fn target_name(target: &LValue) -> &SmolStr {
    match target {
        LValue::Variable { name, .. } | LValue::ArrayAccess { name, .. } => name,
    }
}

/// The first place `statements` read each name, in source order.
fn first_reads(statements: &[AnalogStatement]) -> Vec<(SmolStr, Span)> {
    let mut reads = Vec::new();
    let mut read = |expression: &Expression| {
        visit_expression(expression, &mut |expression| {
            if let Expression::Identifier(identifier) = expression {
                reads.push((identifier.name.clone(), identifier.span));
            }
        });
    };
    each_statement(statements, &mut |statement| match statement {
        AnalogStatement::Assignment(assignment) => read(&assignment.value),
        AnalogStatement::Contribution(contribution) => read(&contribution.value),
        AnalogStatement::Conditional(conditional) => read(&conditional.condition),
        AnalogStatement::Case(case) => read(&case.expr),
        AnalogStatement::While(statement) => read(&statement.condition),
        AnalogStatement::Repeat(statement) => read(&statement.count),
        _ => {}
    });
    reads.sort_by_key(|(_, span)| span.start);
    reads
}

/// The variables of `module` declared at module level without an initial
/// value, read in its analog code and never assigned there, each with its
/// first read. A module with digital processes is not read: they can write
/// what the analog code reads.
pub(super) fn never_assigned_variables(module: &Module) -> Vec<(SmolStr, Span)> {
    if !module.digital_processes.is_empty() {
        return Vec::new();
    }
    let blocks = [
        &module.analog_initial,
        &module.analog_block,
        &module.analog_final,
    ];
    let mut written = HashSet::new();
    for block in blocks.into_iter().flatten() {
        written_names(&block.statements, &module.functions, &mut written);
    }
    for function in &module.functions {
        written_names(&function.body.statements, &module.functions, &mut written);
    }
    let unassigned = module
        .variables
        .iter()
        .flat_map(|declaration| &declaration.items)
        .filter(|item| item.init.is_none() && !written.contains(&item.name))
        .map(|item| item.name.clone())
        .collect::<HashSet<_>>();
    let mut found = Vec::new();
    for block in blocks.into_iter().flatten() {
        for (name, span) in first_reads(&block.statements) {
            if unassigned.contains(&name) && !found.iter().any(|(seen, _)| *seen == name) {
                found.push((name, span));
            }
        }
    }
    found
}

/// Whether `function` assigns its result anywhere in its body.
pub(super) fn assigns_its_result(function: &FunctionDef) -> bool {
    let mut written = HashSet::new();
    written_names(&function.body.statements, &[], &mut written);
    written.contains(&function.name)
}
