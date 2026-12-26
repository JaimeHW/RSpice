//! One equation per branch: the current contributions to a branch sum into
//! one contribution.
//!
//! A model may write a branch's current in several statements: twice in a
//! row, or once in each arm of an `if`, as EKV 2.6 writes its drain and
//! source charges in both arms of its operating-mode test. The flat copy of
//! each statement already carries its guard (`mode ? x : 0`), so the branch's
//! current is the sum of those copies. Compiling one equation of that sum,
//! rather than one per statement, takes the derivatives, the reactive
//! derivatives, the noise gains and the limiter correction once, stamps each
//! Jacobian entry once, and gives the branch one charge to integrate: the
//! shape a model gets by writing one statement per branch.
//!
//! The rewrite is made here, on the executable module, so the device IR, the
//! canonical HIR and the MIR all read the same contribution list and every
//! backend compiles the same equations. A merged contribution keeps its
//! statements as members ([`AnalyzedContribution::members`]): each is read
//! where it was written, at its own site, and the structured body keeps one
//! region per statement, each naming the merged contribution. The first
//! member's span names the equation in product messages.
//!
//! Merged together are the current contributions to one branch, as
//! [`BranchIdentity`] resolves it, a reversed one negated, under the same
//! instance-static activation: unguarded or guarded by a condition that reads
//! the bias, or guarded by the same condition. Never merged are a branch with
//! a potential or indirect contribution anywhere (which is every switch
//! branch), a branch whose flow the module reads, a branch on a state node,
//! and a contribution inside a run-time loop or an initialization block.
//! Two statements that read a variable a statement between them writes stay
//! in separate equations, so each equation reads each variable at one
//! definition.

use super::flow_probes::{BranchResolver, authored_noise_branches, signed, visit_expression};
use super::*;
use crate::branch_identity::BranchIdentity;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

type BranchKey = BranchIdentity<SmolStr>;

/// When a contribution's flat copy is active, as the device IR's guard peel
/// will find it.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Activation {
    /// On every evaluation the statement runs, or under a guard that reads
    /// the bias, which no instance holds fixed.
    Evaluated,
    /// Under a guard that may be fixed per instance, spelled out: two
    /// contributions share it only if they share the condition.
    Guard(String),
}

/// Merge every group of current contributions to one branch under one
/// activation into one contribution.
pub(crate) fn merge_branch_contributions(
    mut module: Cow<'_, AnalyzedModule>,
) -> Cow<'_, AnalyzedModule> {
    let groups = groups(&module);
    if groups.is_empty() {
        return module;
    }
    merge(module.to_mut(), &groups);
    module
}

/// The groups to merge, as flat indices with each member's orientation
/// against the first's, in source order.
fn groups(module: &AnalyzedModule) -> Vec<Vec<(usize, bool)>> {
    let resolver = BranchResolver {
        declared: &module.branches,
        grounds: &module.ground_nodes,
    };
    let mut excluded_sites = BTreeSet::new();
    excluded_region_sites(&module.body, false, &mut excluded_sites);
    let state_nodes: BTreeSet<&SmolStr> = module
        .internal_nodes
        .iter()
        .filter(|node| node.is_state)
        .map(|node| &node.name)
        .collect();

    // Branches whose current a merge would hide: those the solver owns a
    // current for, and those the module reads the flow of.
    let mut excluded_branches = BTreeSet::new();
    let mut read_ports = BTreeSet::new();
    for contribution in &module.contributions {
        if !contribution.is_current || contribution.indirect {
            excluded_branches.insert(resolver.contribution(contribution).0);
        }
    }
    let mut inspect = |expression: &Expression| {
        visit_expression(expression, &mut |expression| {
            let Expression::BranchAccess(access) = expression else {
                return;
            };
            if access.kind() != Some(crate::ast::AccessKind::Flow) {
                return;
            }
            match resolver.access(access) {
                Some((key, ..)) => {
                    excluded_branches.insert(key);
                }
                None => {
                    if let BranchAccess::Branch { name, .. } = access {
                        read_ports.insert(name.clone());
                    }
                }
            }
        });
    };
    for contribution in &module.contributions {
        inspect(&contribution.expression);
    }
    super::flow_probes::visit_statements(&module.statements, &mut inspect);

    let dynamic = bias_dependent_variables(&module.statements, BTreeSet::new());
    let writes = statement_writes(&module.statements);
    let mut grouped: BTreeMap<(BranchKey, Activation), Vec<(usize, f64)>> = BTreeMap::new();
    for (index, contribution) in module.contributions.iter().enumerate() {
        if !contribution.is_current
            || contribution.indirect
            || !contribution.members.is_empty()
            || excluded_sites.contains(&contribution.site)
        {
            continue;
        }
        let (key, pos, neg, sign) = resolver.contribution(contribution);
        if excluded_branches.contains(&key)
            || [&pos, &neg]
                .iter()
                .any(|node| state_nodes.contains(node) || read_ports.contains(*node))
        {
            continue;
        }
        let Some(activation) = activation(contribution, &dynamic) else {
            continue;
        };
        grouped
            .entry((key, activation))
            .or_default()
            .push((index, sign));
    }
    let mut groups: Vec<Vec<(usize, bool)>> = grouped
        .into_values()
        .filter(|members| members.len() > 1)
        .flat_map(|members| split_at_redefinitions(module, &writes, members))
        .filter(|members| members.len() > 1)
        .map(|members| {
            let first = members[0].1;
            members
                .into_iter()
                .map(|(index, sign)| (index, sign != first))
                .collect()
        })
        .collect();
    groups.sort_by_key(|members| members[0].0);
    groups
}

/// Each top-level statement's site and the variables it writes, a loop's or an
/// initialization block's at its own site, in execution order.
fn statement_writes(statements: &[AnalyzedStatement]) -> Vec<(AnalogSiteId, BTreeSet<SmolStr>)> {
    fn written(statements: &[AnalyzedStatement], out: &mut BTreeSet<SmolStr>) {
        for statement in statements {
            match statement {
                AnalyzedStatement::Assignment(assignment) => {
                    out.insert(assignment.target.clone());
                }
                AnalyzedStatement::Loop(loop_) => written(&loop_.body, out),
                AnalyzedStatement::Initialization { body, .. } => written(body, out),
                AnalyzedStatement::Task(_) => {}
            }
        }
    }
    statements
        .iter()
        .map(|statement| {
            let site = match statement {
                AnalyzedStatement::Assignment(assignment) => assignment.site,
                AnalyzedStatement::Loop(loop_) => loop_.site,
                AnalyzedStatement::Initialization { site, .. } => *site,
                AnalyzedStatement::Task(task) => AnalogSiteId(task.site),
            };
            let mut out = BTreeSet::new();
            written(std::slice::from_ref(statement), &mut out);
            (site, out)
        })
        .collect()
}

/// Split a group where a statement between two of its members writes a
/// variable both read. An equation reads each variable at one definition: the
/// native routes resolve an equation's reads of a reassigned variable to one
/// snapshot by name, so members reading it at different definitions stay in
/// different equations.
fn split_at_redefinitions(
    module: &AnalyzedModule,
    writes: &[(AnalogSiteId, BTreeSet<SmolStr>)],
    members: Vec<(usize, f64)>,
) -> Vec<Vec<(usize, f64)>> {
    let reads = |index: usize| {
        let mut out = BTreeSet::new();
        visit_expression(
            &module.contributions[index].expression,
            &mut |expression| match expression {
                Expression::Identifier(identifier) => {
                    out.insert(identifier.name.clone());
                }
                Expression::ArrayAccess(access) => {
                    out.insert(access.array.clone());
                }
                _ => {}
            },
        );
        out
    };
    let mut runs = Vec::new();
    let mut run: Vec<(usize, f64, BTreeSet<SmolStr>)> = Vec::new();
    for (index, sign) in members {
        let site = module.contributions[index].site;
        let read = reads(index);
        let redefined = run.iter().any(|(earlier, _, earlier_reads)| {
            let from = module.contributions[*earlier].site;
            let start = writes.partition_point(|(statement, _)| *statement < from);
            let end = writes.partition_point(|(statement, _)| *statement < site);
            writes[start..end.max(start)].iter().any(|(_, written)| {
                written.iter().any(|name| {
                    (read.contains(name) && earlier_reads.contains(name))
                        // A runtime-indexed write names the entire array. A
                        // fixed-index read instead names its flattened slot.
                        || (module.arrays.contains_key(name)
                            && read.intersection(earlier_reads).any(|element| {
                                element.strip_prefix(name.as_str()).is_some_and(|tail| tail.starts_with('['))
                            }))
                })
            })
        });
        if redefined {
            runs.push(
                run.drain(..)
                    .map(|(index, sign, _)| (index, sign))
                    .collect(),
            );
        }
        run.push((index, sign, read));
    }
    runs.push(
        run.into_iter()
            .map(|(index, sign, _)| (index, sign))
            .collect(),
    );
    runs
}

/// The activation the device IR's guard peel will find on a contribution's
/// flat copy, or `None` for a shape this pass does not merge.
fn activation(
    contribution: &AnalyzedContribution,
    dynamic: &BTreeSet<SmolStr>,
) -> Option<Activation> {
    match contribution.expression_guard {
        AnalogSiteGuard::None => Some(Activation::Evaluated),
        AnalogSiteGuard::Conjunction => None,
        AnalogSiteGuard::Select => match &contribution.expression {
            Expression::Conditional(conditional) if matches!(&*conditional.else_expr, Expression::Number(zero) if zero.value == 0.0) => {
                if reads_bias(&conditional.condition, dynamic) {
                    Some(Activation::Evaluated)
                } else {
                    spell(&conditional.condition).map(Activation::Guard)
                }
            }
            // No zero fallback: the peel leaves the guard in the value.
            _ => Some(Activation::Evaluated),
        },
    }
}

/// Whether `expression` reads the bias, the time or an operator's state, or a
/// variable computed from one: a value no instance holds fixed.
pub(super) fn reads_bias(expression: &Expression, dynamic: &BTreeSet<SmolStr>) -> bool {
    fn step_event(args: &[Expression]) -> bool {
        args.iter().any(|arg| {
            matches!(arg, Expression::StringLit(s)
                if matches!(s.value.as_str(), "__rspice_initial_step" | "__rspice_final_step"))
        })
    }
    let mut found = false;
    visit_expression(expression, &mut |expression| {
        if found {
            return;
        }
        found |= match expression {
            Expression::BranchAccess(_)
            | Expression::AnalogOperator(_)
            | Expression::NoiseSource(_) => true,
            // Some operators, including ddt, reach this pass as ordinary
            // calls. Their state can change even with constant operands.
            Expression::Call(call) => match call.name.as_str() {
                "analysis" => step_event(&call.args),
                "ddx" | "cross" | "above" | "timer" | "white_noise" | "flicker_noise"
                | "noise_table" | "noise_table_log" => true,
                name => stateful_analog_operator_call_name(name).is_some(),
            },
            // Match the static leaves accepted by the IR guard peel. In
            // particular, $simparam is a runtime query, unlike $param_given.
            Expression::SystemFunction(function) => match function.name.as_str() {
                "$temperature" | "$mfactor" | "$param_given" | "$port_connected" | "$vt"
                | "$thermal_vt" => false,
                "analysis" => step_event(&function.args),
                _ => true,
            },
            Expression::Identifier(identifier) => dynamic.contains(&identifier.name),
            Expression::ArrayAccess(access) => dynamic.contains(&access.array),
            _ => false,
        };
    });
    found
}

/// The variables some assignment computes from the bias, directly or through
/// another such variable, or inside a loop whose condition does.
pub(super) fn bias_dependent_variables(
    statements: &[AnalyzedStatement],
    mut dynamic: BTreeSet<SmolStr>,
) -> BTreeSet<SmolStr> {
    fn sweep(
        statements: &[AnalyzedStatement],
        enclosing: bool,
        dynamic: &mut BTreeSet<SmolStr>,
        changed: &mut bool,
    ) {
        for statement in statements {
            match statement {
                AnalyzedStatement::Assignment(assignment) => {
                    if dynamic.contains(&assignment.target) {
                        continue;
                    }
                    if enclosing
                        || reads_bias(&assignment.expression, dynamic)
                        || assignment
                            .index
                            .as_ref()
                            .is_some_and(|index| reads_bias(index, dynamic))
                    {
                        dynamic.insert(assignment.target.clone());
                        *changed = true;
                    }
                }
                AnalyzedStatement::Loop(loop_) => {
                    let enclosing = enclosing || reads_bias(&loop_.condition, dynamic);
                    sweep(&loop_.body, enclosing, dynamic, changed);
                }
                AnalyzedStatement::Initialization { body, .. } => {
                    sweep(body, enclosing, dynamic, changed)
                }
                AnalyzedStatement::Task(_) => {}
            }
        }
    }
    loop {
        let mut changed = false;
        sweep(statements, false, &mut dynamic, &mut changed);
        if !changed {
            return dynamic;
        }
    }
}

/// A guard condition spelled out, for the shapes guards take: snapshot
/// variables, literals and their logic. `None` for anything else.
fn spell(expression: &Expression) -> Option<String> {
    Some(match expression {
        Expression::Identifier(identifier) => identifier.name.to_string(),
        Expression::Number(number) => format!("#{:x}", number.value.to_bits()),
        Expression::Unary(unary) => format!("{:?}({})", unary.op, spell(&unary.operand)?),
        Expression::Binary(binary) => format!(
            "({}{:?}{})",
            spell(&binary.left)?,
            binary.op,
            spell(&binary.right)?
        ),
        _ => return None,
    })
}

/// The sites of the contributions inside a run-time loop or an
/// initialization block.
fn excluded_region_sites(
    regions: &[AnalyzedRegion],
    inside: bool,
    out: &mut BTreeSet<AnalogSiteId>,
) {
    for region in regions {
        match region {
            AnalyzedRegion::Contribution(contribution) if inside => {
                out.insert(contribution.site);
            }
            AnalyzedRegion::Conditional {
                then_body,
                else_body,
                ..
            } => {
                excluded_region_sites(then_body, inside, out);
                excluded_region_sites(else_body, inside, out);
            }
            AnalyzedRegion::Loop { body, .. } | AnalyzedRegion::Initialization { body, .. } => {
                excluded_region_sites(body, true, out)
            }
            AnalyzedRegion::Contribution(_)
            | AnalyzedRegion::Assignment(_)
            | AnalyzedRegion::Task(_) => {}
        }
    }
}

/// Every structured contribution, for a rewrite.
fn region_contributions_mut<'a>(
    regions: &'a mut [AnalyzedRegion],
    out: &mut Vec<&'a mut AnalyzedContribution>,
) {
    for region in regions {
        match region {
            AnalyzedRegion::Contribution(contribution) => out.push(contribution),
            AnalyzedRegion::Conditional {
                then_body,
                else_body,
                ..
            } => {
                region_contributions_mut(then_body, out);
                region_contributions_mut(else_body, out);
            }
            AnalyzedRegion::Loop { body, .. } | AnalyzedRegion::Initialization { body, .. } => {
                region_contributions_mut(body, out)
            }
            AnalyzedRegion::Assignment(_) | AnalyzedRegion::Task(_) => {}
        }
    }
}

fn merge(module: &mut AnalyzedModule, groups: &[Vec<(usize, bool)>]) {
    // A reversed member is written on the first member's branch, negated; its
    // noise sources keep the name of the branch the model writes them on.
    let reversed: BTreeSet<AnalogSiteId> = groups
        .iter()
        .flatten()
        .filter(|(_, reversed)| *reversed)
        .map(|(index, _)| module.contributions[*index].site)
        .collect();
    if !reversed.is_empty() {
        let resolver = BranchResolver {
            declared: &module.branches,
            grounds: &module.ground_nodes,
        };
        let authored = authored_noise_branches(module, &resolver, |site| reversed.contains(&site));
        for (process, branch) in authored {
            module.noise_branches.entry(process).or_insert(branch);
        }
    }

    // Each member's branch as the first member writes it, by site.
    let mut relabel: BTreeMap<AnalogSiteId, (SmolStr, Option<SmolStr>, bool)> = BTreeMap::new();
    for members in groups {
        let first = &module.contributions[members[0].0];
        for &(index, reversed) in members {
            relabel.insert(
                module.contributions[index].site,
                (
                    first.branch.clone(),
                    first.declared_branch.clone(),
                    reversed,
                ),
            );
        }
    }
    let mut regions = Vec::new();
    region_contributions_mut(&mut module.body, &mut regions);
    for region in regions {
        if let Some((branch, declared_branch, reversed)) = relabel.get(&region.site) {
            region.branch = branch.clone();
            region.declared_branch = declared_branch.clone();
            if *reversed {
                region.expression = signed(
                    std::mem::replace(
                        &mut region.expression,
                        SemanticAnalyzer::number_expr(0.0, region.span),
                    ),
                    -1.0,
                );
            }
        }
    }

    let mut slots: Vec<Option<AnalyzedContribution>> = std::mem::take(&mut module.contributions)
        .into_iter()
        .map(Some)
        .collect();
    let mut merged: BTreeMap<usize, AnalyzedContribution> = BTreeMap::new();
    for group in groups {
        let members: Vec<AnalyzedContribution> = group
            .iter()
            .map(|&(index, _)| {
                let mut member = slots[index].take().expect("a contribution joins one group");
                let (branch, declared_branch, reversed) = &relabel[&member.site];
                member.branch = branch.clone();
                member.declared_branch = declared_branch.clone();
                if *reversed {
                    negate_flat(&mut member);
                }
                member
            })
            .collect();
        let first = &members[0];
        // A branch's current is real; a sum of statements one of which is
        // written as an integer is still the real current.
        let expr_type = if members
            .iter()
            .all(|member| member.expr_type == first.expr_type)
        {
            first.expr_type
        } else {
            ValueType::Real
        };
        let expression = members
            .iter()
            .map(|member| member.expression.clone())
            .reduce(|sum, term| SemanticAnalyzer::binary_expr(BinaryOp::Add, sum, term))
            .expect("a group has members");
        merged.insert(
            group[0].0,
            AnalyzedContribution {
                branch: first.branch.clone(),
                declared_branch: first.declared_branch.clone(),
                is_current: true,
                indirect: false,
                equation_abstol: None,
                expression,
                site: first.site,
                expression_guard: AnalogSiteGuard::None,
                expr_type,
                span: first.span,
                members,
            },
        );
    }
    module.contributions = slots
        .into_iter()
        .enumerate()
        .filter_map(|(index, slot)| slot.or_else(|| merged.remove(&index)))
        .collect();
}

/// Negate a flat copy's value, leaving a guard's zero fallback the literal
/// the device IR's guard peel looks for.
fn negate_flat(contribution: &mut AnalyzedContribution) {
    let span = contribution.span;
    let negate = |expression: &mut Expression| {
        *expression = signed(
            std::mem::replace(expression, SemanticAnalyzer::number_expr(0.0, span)),
            -1.0,
        );
    };
    match (contribution.expression_guard, &mut contribution.expression) {
        (AnalogSiteGuard::Select, Expression::Conditional(conditional)) => {
            negate(&mut conditional.then_expr)
        }
        (_, expression) => negate(expression),
    }
}
