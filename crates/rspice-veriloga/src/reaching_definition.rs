//! Reaching-definition snapshots for the values equations read.
//!
//! # The defect this closes
//!
//! A Verilog-AMS analog block is a *sequence* of statements (LRM 1800.2-2023
//! section 5), and a contribution reads the values in effect where it is
//! written. The MIR route does not execute it that way: [`crate::ir::DeviceIR`]
//! splits the block into an assignment pass and a set of equations, the runtime
//! runs the *whole* pass and only then evaluates the equations, and an equation
//! that reads a variable reads whatever the pass left in the slot.
//!
//! That is the same value the author wrote only while nothing reassigns the
//! variable after the contribution. A scratch variable reused further down the
//! block breaks it, and breaks it silently — the stamp is a different number,
//! not an error. `ekv3_302.00` writes
//!
//! ```verilog
//! tmp = M * 2.0 / rdsb_t;
//! I(bi, bsi) <+ V(bi, bsi) * tmp;
//! ```
//!
//! in `ekv3_extrinsic_rc.va` and reuses `tmp` in three files included after it,
//! so the substrate conductance was stamped from the last of those writes.
//!
//! # The repair
//!
//! Before derivative shadows are built, every equation read of a variable that
//! a later statement reassigns is redirected to a fresh *snapshot* variable,
//! and a copy into that snapshot is spliced into the assignment sequence at the
//! reading equation's own program point. The equation then reads the reaching
//! definition on every route, because every route runs the same assignment
//! sequence.
//!
//! Three properties make this the cheapest correct representation:
//!
//! * A snapshot is an ordinary [`VarDef`], so the VM, the three JITs and the
//!   fused stamp kernels consume one bytecode with no per-backend case, and
//!   `NativeRequiredStorage`/`RuntimeStateLayout` size it by counting
//!   variables exactly as they already do.
//! * The splice happens *before* `build_shadow_assignments`, so forward-mode AD
//!   differentiates the copy like any other assignment and the snapshot's
//!   derivative shadows are captured at the same point for free. Jacobian and
//!   noise-gain entries therefore reach the same definition the residual does,
//!   without this module knowing anything about derivatives.
//! * A model no equation reads a reassigned variable in is left untouched — no
//!   variable is allocated and no item is spliced — so its bytecode is
//!   byte-identical to the pre-repair compiler's.
//!
//! # Where the order comes from
//!
//! [`crate::semantic::AnalogSiteId`]s are minted from one monotonic counter
//! immediately before each analyzed statement and contribution is pushed, by
//! one ordered walk, and hierarchy elaboration rebases a child's onto the
//! flattened parent with the same base it appends the child's statements at.
//! Site order is therefore execution order, which is the only fact this module
//! needs. It is checked rather than assumed: [`insert_equation_snapshots`]
//! fails closed if the statement sites it is handed are not ascending.

use crate::error::{CodeGenError, CodeGenErrorKind, CompileResult};
use crate::ir::arena::{self, ExprArena, Heavy, Node};
use crate::ir::{
    ArrayDef, EquationSnapshotReads, IrAssignmentItem, NodeId, ReachingSnapshotCopy,
    ReachingSnapshotPlan, VarAssignment, VarDef,
};
use crate::semantic::AnalogSiteId;
use smol_str::SmolStr;
use std::collections::HashMap;

/// The separator every snapshot name carries.
///
/// It is the one the compiler already builds derivative-shadow names with, so
/// a snapshot cannot collide with a variable the author declared — and a
/// snapshot slot is identifiable in [`crate::codegen::CompiledModel`]'s
/// `variable_names` by nothing more than reading it. That is what surveys the
/// estate: a model with no `@snap` slot has no equation read the assignment
/// pass would have overwritten, and one that has them names the variable and
/// the slot in each.
pub(crate) const SNAPSHOT_MARKER: &str = " @snap";

#[derive(Clone)]
struct Snapshot {
    name: SmolStr,
    base: usize,
}

/// Redirect every equation read of a later-reassigned variable to a snapshot.
///
/// `assignments` and `statement_sites` are index-aligned over the module's
/// top-level statements; `equations`, `equation_sites` and `equation_of`
/// likewise over its contribution statements, `equation_of` naming the
/// equation (the stamp index) each is a statement of, consecutive statements
/// of one equation together. Both `assignments` and `equations` are rewritten
/// in place. The plan's reads are an equation's: its statements' together,
/// which must read each variable at one definition.
/// Returns the plan a route that replays statements needs to place the copies
/// and resolve the redirected reads — empty for a module whose bytecode this
/// pass leaves byte-identical.
///
/// The plan's statement indices are into the sequence handed in here, which is
/// the sequence *before* the copies are spliced: they name the definition each
/// copy follows, so they stay meaningful for a route that never sees the
/// splice.
///
/// Called between contribution conversion and `build_shadow_assignments`; see
/// the module comment for why that window and no other.
pub(crate) fn insert_equation_snapshots(
    arena: &mut ExprArena,
    assignments: &mut Vec<IrAssignmentItem>,
    variables: &mut Vec<VarDef>,
    arrays: &mut Vec<ArrayDef>,
    statement_sites: &[AnalogSiteId],
    equations: &mut [NodeId],
    equation_sites: &[AnalogSiteId],
    equation_of: &[usize],
) -> CompileResult<ReachingSnapshotPlan> {
    if assignments.len() != statement_sites.len()
        || equations.len() != equation_sites.len()
        || equations.len() != equation_of.len()
    {
        return Err(internal(format!(
            "analog site alignment lost: {} statements against {} sites, \
             {} equations against {} sites and {} owners",
            assignments.len(),
            statement_sites.len(),
            equations.len(),
            equation_sites.len(),
            equation_of.len()
        )));
    }
    for pair in statement_sites.windows(2) {
        if pair[0] >= pair[1] {
            return Err(internal(format!(
                "analog statement sites are not in execution order: {} precedes {}",
                pair[0], pair[1]
            )));
        }
    }

    // Ascending write points per variable slot. `partition_point` over one of
    // these answers both questions this module asks: which definition reaches a
    // program point, and whether any definition follows it.
    let mut writes: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, item) in assignments.iter().enumerate() {
        record_writes(item, index, &mut writes);
    }
    if writes.is_empty() {
        return Ok(ReachingSnapshotPlan::default());
    }

    // Duplicate names resolve to the last slot, matching how the code
    // generator builds `variable_indices`; anything else would snapshot one
    // slot and rewrite a read of another.
    let mut slot_of_name: HashMap<SmolStr, usize> = HashMap::new();
    for (slot, variable) in variables.iter().enumerate() {
        slot_of_name.insert(variable.name.clone(), slot);
    }
    let array_runs: HashMap<SmolStr, usize> = arrays
        .iter()
        .enumerate()
        .map(|(id, array)| (array.name.clone(), id))
        .collect();

    // Keyed by the definition being captured, not by the equation reading it:
    // contributions that read one variable between the same pair of writes
    // share a slot, so a model with many equations over one scratch variable
    // pays for the values it snapshots rather than the reads it makes.
    let mut snapshots: HashMap<(SmolStr, Option<usize>), Snapshot> = HashMap::new();
    let mut splices: Vec<(usize, VarAssignment)> = Vec::new();
    let mut plan = ReachingSnapshotPlan::default();
    // The definition each variable a statement of a several-statement
    // equation reads reaches it at: its snapshot, or `None` for the last one.
    let shared = |statement: usize| {
        let owner = equation_of[statement];
        (statement > 0 && equation_of[statement - 1] == owner)
            || equation_of.get(statement + 1) == Some(&owner)
    };
    let mut definitions: HashMap<(usize, SmolStr), Option<SmolStr>> = HashMap::new();
    let mut read_at = |statement: usize, name: &SmolStr, snapshot: Option<&SmolStr>| {
        if !shared(statement) {
            return Ok(());
        }
        let owner = equation_of[statement];
        match definitions.entry((owner, name.clone())) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(snapshot.cloned());
                Ok(())
            }
            std::collections::hash_map::Entry::Occupied(entry)
                if entry.get().as_ref() == snapshot =>
            {
                Ok(())
            }
            std::collections::hash_map::Entry::Occupied(_) => Err(internal(format!(
                "equation {owner} reads '{name}' at two definitions in two of its statements"
            ))),
        }
    };

    for (equation, expr) in equations.iter_mut().enumerate() {
        // Statements before the contribution are exactly those minted earlier,
        // its own side-effect statements among them.
        let site = equation_sites[equation];
        let point = statement_sites.partition_point(|statement| *statement < site);

        let mut reads = variable_reads(arena, *expr);
        reads.sort_unstable();
        reads.dedup();

        let mut renames = HashMap::new();
        for name in reads {
            // A runtime index needs a contiguous run, including the unchanged
            // cells. Capture it after its most recent write, leaving selector
            // evaluation (and bounds checking) on the guarded read itself.
            let array = array_runs.get(&name).copied();
            let slots = if let Some(id) = array {
                let a = &arrays[id];
                a.base..a.base + a.len
            } else if let Some(&slot) = slot_of_name.get(&name) {
                slot..slot + 1
            } else {
                continue;
            };
            if !slots
                .clone()
                .any(|slot| reassigned_after(&writes, slot, point))
            {
                read_at(equation, &name, None)?;
                continue;
            }

            let reaching = slots
                .clone()
                .filter_map(|slot| reaching_write(&writes, slot, point))
                .max();
            let snapshot = snapshots
                .entry((name.clone(), reaching))
                .or_insert_with(|| {
                    let base = variables.len();
                    let snapshot: SmolStr = format!("{name}{SNAPSHOT_MARKER}{base}").into();
                    if let Some(id) = array {
                        arrays.push(ArrayDef {
                            name: snapshot.clone(),
                            base,
                            ..arrays[id].clone()
                        });
                    }
                    for slot in slots {
                        let source = &variables[slot].name;
                        let target = if array.is_some() {
                            format!("{snapshot}{}", &source[name.len()..]).into()
                        } else {
                            snapshot.clone()
                        };
                        let source = arena.intern(source);
                        plan.copies.push(ReachingSnapshotCopy {
                            definition_statement: reaching,
                            slot: variables.len(),
                        });
                        splices.push((
                            reaching.map_or(0, |index| index + 1),
                            VarAssignment {
                                occurrence_source: None,
                                var_index: variables.len(),
                                index: None,
                                expr: arena.push(Node::Var(source)),
                            },
                        ));
                        variables.push(VarDef {
                            name: target,
                            is_state: false,
                            evaluation_input: None,
                        });
                    }
                    Snapshot {
                        name: snapshot,
                        base,
                    }
                })
                .clone();
            read_at(equation, &name, Some(&snapshot.name))?;
            renames.insert(name, snapshot);
        }

        if !renames.is_empty() {
            let mut reads = renames
                .iter()
                .map(|(name, snapshot)| (name.clone(), snapshot.name.clone()))
                .collect::<Vec<_>>();
            // Ordered so the plan an equation carries is a function of the
            // module and not of a hash iteration.
            let equation = equation_of[equation];
            match plan.reads.last_mut() {
                Some(entry) if entry.equation == equation => {
                    entry.reads.extend(reads);
                    entry.reads.sort_unstable();
                    entry.reads.dedup();
                }
                _ => {
                    reads.sort_unstable();
                    plan.reads.push(EquationSnapshotReads { equation, reads });
                }
            }
            *expr = rename_variable_reads(arena, *expr, &renames);
        }
    }

    if splices.is_empty() {
        return Ok(ReachingSnapshotPlan::default());
    }

    // Merge once, so copying an array doesn't shift the entire tail per cell.
    splices.sort_by_key(|(point, _)| *point);
    let mut items = Vec::with_capacity(assignments.len() + splices.len());
    let mut original = assignments.drain(..);
    let mut consumed = 0;
    for (point, assignment) in splices {
        items.extend(original.by_ref().take(point - consumed));
        consumed = point;
        items.push(IrAssignmentItem::Assign(assignment));
    }
    items.extend(original);
    *assignments = items;
    Ok(plan)
}

/// Whether any statement at or after `point` writes `slot`.
fn reassigned_after(writes: &HashMap<usize, Vec<usize>>, slot: usize, point: usize) -> bool {
    writes
        .get(&slot)
        .and_then(|indices| indices.last())
        .is_some_and(|last| *last >= point)
}

/// The last statement before `point` that writes `slot`, if any.
fn reaching_write(writes: &HashMap<usize, Vec<usize>>, slot: usize, point: usize) -> Option<usize> {
    let indices = writes.get(&slot)?;
    let before = indices.partition_point(|index| *index < point);
    before.checked_sub(1).map(|last| indices[last])
}

/// Record every slot one top-level statement can write, loop bodies included.
///
/// A runtime-indexed write names an element only at runtime, so it counts as a
/// write to the whole declared run.
fn record_writes(item: &IrAssignmentItem, index: usize, out: &mut HashMap<usize, Vec<usize>>) {
    match item {
        IrAssignmentItem::Task(_) => {}
        IrAssignmentItem::Assign(assignment) => {
            let span = match &assignment.index {
                Some(target) => target.len,
                None => 1,
            };
            for slot in assignment.var_index..assignment.var_index + span {
                let indices = out.entry(slot).or_default();
                if indices.last() != Some(&index) {
                    indices.push(index);
                }
            }
        }
        IrAssignmentItem::Loop { body, .. } | IrAssignmentItem::Initialization { body, .. } => {
            for nested in body {
                record_writes(nested, index, out);
            }
        }
    }
}

/// Every variable an equation reads, operator operands included.
///
/// The walk this reaches through — [`arena::operator_operands`] — is the one
/// this module used to own: the generic walks treat every event and noise node
/// as a leaf because an operator's operands are compiled into programs of their
/// own rather than into the expression holding it, and those programs are
/// evaluated with the equation all the same, so they read the same definitions
/// and must be captured the same way.
fn variable_reads(arena: &ExprArena, expr: NodeId) -> Vec<SmolStr> {
    /// One generic walk, queueing the operand programs it stops at.
    ///
    /// The operands are queued as ids now rather than by value: on the arena an
    /// operator's magnitude is a four-byte name for a program the walk has not
    /// entered, so the queue costs nothing and the copy the boxed walk made is
    /// gone.
    fn scan(arena: &ExprArena, expr: NodeId, reads: &mut Vec<SmolStr>, queue: &mut Vec<NodeId>) {
        arena::visit(arena, expr, &mut |node| {
            match *node {
                Node::Var(name) => reads.push(arena.name(name).clone()),
                Node::VarIndexed { payload, .. } | Node::VarPackedIndexed { payload, .. } => {
                    reads.push(arena.name(arena.indexed(payload).array).clone());
                }
                _ => {}
            }
            queue.extend(arena::operator_operands(arena, node));
        });
    }

    let mut reads = Vec::new();
    let mut queue = Vec::new();
    scan(arena, expr, &mut reads, &mut queue);
    while !queue.is_empty() {
        for operand in std::mem::take(&mut queue) {
            scan(arena, operand, &mut reads, &mut queue);
        }
    }
    reads
}

/// Replace the named variable reads with their snapshots, operator operands
/// included.
///
/// A pure rewrite, so it may share: an unchanged subtree keeps its id and a
/// renamed one is appended once per path. The heavy operators are rebuilt by
/// hand because [`arena::rewrite`] treats them as leaves for the same reason
/// the boxed `map_expr` did — their operands are separate programs — and this
/// pass is exactly the one that has to reach them.
fn rename_variable_reads(
    arena: &mut ExprArena,
    expr: NodeId,
    renames: &HashMap<SmolStr, Snapshot>,
) -> NodeId {
    fn rename_optional(
        arena: &mut ExprArena,
        operand: Option<NodeId>,
        renames: &HashMap<SmolStr, Snapshot>,
    ) -> Option<NodeId> {
        operand.map(|operand| rename_variable_reads(arena, operand, renames))
    }

    arena::rewrite(arena, expr, &mut |arena, node| match node {
        Node::Var(name) => {
            let snapshot = renames.get(arena.name(name))?;
            let snapshot = arena.intern(&snapshot.name);
            Some(Node::Var(snapshot))
        }
        Node::VarIndexed { payload, index } | Node::VarPackedIndexed { payload, index, .. } => {
            let mut read = *arena.indexed(payload);
            let snapshot = renames.get(arena.name(read.array))?;
            read.array = arena.intern(&snapshot.name);
            read.base = snapshot.base;
            let payload = arena.push_indexed(read);
            let index = rename_variable_reads(arena, index, renames);
            Some(if let Node::VarPackedIndexed { bit, .. } = node {
                let bit = rename_variable_reads(arena, bit, renames);
                Node::VarPackedIndexed {
                    payload,
                    index,
                    bit,
                }
            } else {
                Node::VarIndexed { payload, index }
            })
        }
        Node::LastCrossing { expr, direction } => {
            let expr = rename_variable_reads(arena, expr, renames);
            let direction = rename_optional(arena, direction, renames);
            Some(Node::LastCrossing { expr, direction })
        }
        Node::Heavy(_, id) => {
            let heavy = arena.heavy(id).clone();
            let renamed = match heavy {
                Heavy::WhiteNoise { site, power, name } => Heavy::WhiteNoise {
                    site,
                    power: rename_variable_reads(arena, power, renames),
                    name,
                },
                Heavy::FlickerNoise {
                    site,
                    power,
                    exponent,
                    name,
                } => Heavy::FlickerNoise {
                    site,
                    power: rename_variable_reads(arena, power, renames),
                    exponent: rename_variable_reads(arena, exponent, renames),
                    name,
                },
                Heavy::Cross {
                    expr,
                    direction,
                    time_tol,
                    expr_tol,
                    enable,
                } => Heavy::Cross {
                    expr: rename_variable_reads(arena, expr, renames),
                    direction: rename_optional(arena, direction, renames),
                    time_tol: rename_optional(arena, time_tol, renames),
                    expr_tol: rename_optional(arena, expr_tol, renames),
                    enable: rename_optional(arena, enable, renames),
                },
                Heavy::Above {
                    expr,
                    time_tol,
                    expr_tol,
                    enable,
                } => Heavy::Above {
                    expr: rename_variable_reads(arena, expr, renames),
                    time_tol: rename_optional(arena, time_tol, renames),
                    expr_tol: rename_optional(arena, expr_tol, renames),
                    enable: rename_optional(arena, enable, renames),
                },
                Heavy::Timer {
                    start_time,
                    period,
                    time_tol,
                    enable,
                } => Heavy::Timer {
                    start_time: rename_variable_reads(arena, start_time, renames),
                    period: rename_optional(arena, period, renames),
                    time_tol: rename_optional(arena, time_tol, renames),
                    enable: rename_optional(arena, enable, renames),
                },
                // Every other heavy operator is descended into by `rewrite`
                // itself, exactly as `map_expr` descended into it.
                _ => return None,
            };
            // `push_heavy` writes the side-table entry *and* a node for it, and
            // the replacement this closure returns is pushed again — one
            // redundant node per renamed operator, which is `resolve_ddx`'s
            // arrangement and for the same reason: the closure hands back a
            // node, not an id.
            let pushed = arena.push_heavy(renamed);
            Some(*arena.node(pushed))
        }
        _ => None,
    })
}

fn internal(message: String) -> crate::error::CompileError {
    CodeGenError::new(CodeGenErrorKind::Internal(message)).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompilerOptions, VerilogACompiler};

    /// The snapshot slots one module allocated, as the estate survey reads
    /// them: the compiled artifact names them, so nothing has to be exported
    /// for a census to find them.
    fn snapshot_slots(source: &str) -> Vec<String> {
        let model = VerilogACompiler::new(CompilerOptions::default())
            .compile(source)
            .expect("compilation failed");
        model
            .variable_names
            .iter()
            .filter(|name| name.contains(SNAPSHOT_MARKER))
            .map(|name| name.to_string())
            .collect()
    }

    /// The shape `ekv3_302.00` has: a scratch variable read by a contribution
    /// and written again below it.
    const REUSED_AFTER_READ: &str = r#"
`include "disciplines.vams"
module reuse(p, n);
    inout p, n;
    electrical p, n;
    real tmp;
    analog begin
        tmp = 2.0;
        I(p, n) <+ V(p, n) * tmp;
        tmp = 1000.0;
        I(p, n) <+ tmp * 0.0;
    end
endmodule
"#;

    /// The same module with the reuse spelled as a second variable, which is
    /// what the author would have written and what the repair compiles to
    /// exactly what it always did.
    const NO_REUSE: &str = r#"
`include "disciplines.vams"
module reuse(p, n);
    inout p, n;
    electrical p, n;
    real tmp;
    real other;
    analog begin
        tmp = 2.0;
        I(p, n) <+ V(p, n) * tmp;
        other = 1000.0;
        I(p, n) <+ other * 0.0;
    end
endmodule
"#;

    #[test]
    fn a_variable_written_below_the_equation_that_reads_it_is_snapshotted() {
        let slots = snapshot_slots(REUSED_AFTER_READ);
        assert_eq!(
            slots.len(),
            1,
            "one reaching definition to capture: {slots:?}"
        );
        assert!(
            slots[0].starts_with("tmp @snap"),
            "the snapshot names the variable it captures: {slots:?}"
        );
    }

    /// The property that keeps every unaffected model's bytecode — and so the
    /// machine-code identity census — exactly where it was: a module with no
    /// equation read of a reassigned variable allocates nothing.
    #[test]
    fn a_module_without_reuse_allocates_no_snapshot_slot() {
        assert!(snapshot_slots(NO_REUSE).is_empty());
    }

    /// Two contributions between the same pair of writes read one definition,
    /// so they share one slot rather than each minting its own.
    #[test]
    fn equations_sharing_a_reaching_definition_share_one_snapshot() {
        let slots = snapshot_slots(
            r#"
`include "disciplines.vams"
module reuse(p, n);
    inout p, n;
    electrical p, n;
    real tmp;
    analog begin
        tmp = 2.0;
        I(p, n) <+ V(p, n) * tmp;
        I(p, n) <+ V(p, n) * tmp * 2.0;
        tmp = 1000.0;
        I(p, n) <+ tmp * 0.0;
    end
endmodule
"#,
        );
        assert_eq!(slots.len(), 1, "{slots:?}");
    }

    /// Writes on either side of a contribution are two definitions, and the
    /// contribution below the second reads the second.
    #[test]
    fn a_second_definition_read_below_it_gets_its_own_snapshot() {
        let slots = snapshot_slots(
            r#"
`include "disciplines.vams"
module reuse(p, n);
    inout p, n;
    electrical p, n;
    real tmp;
    analog begin
        tmp = 2.0;
        I(p, n) <+ V(p, n) * tmp;
        tmp = 3.0;
        I(p, n) <+ V(p, n) * tmp;
        tmp = 1000.0;
    end
endmodule
"#,
        );
        assert_eq!(slots.len(), 2, "{slots:?}");
    }

    /// A write the author guarded is still a write: the analyzer folds the
    /// guard into `guard ? value : previous`, so the slot is assigned on every
    /// evaluation and the equation above it must not read the result.
    #[test]
    fn a_reassignment_inside_a_conditional_is_snapshotted() {
        let slots = snapshot_slots(
            r#"
`include "disciplines.vams"
module reuse(p, n);
    inout p, n;
    electrical p, n;
    real tmp;
    analog begin
        tmp = 2.0;
        I(p, n) <+ V(p, n) * tmp;
        if (V(p, n) > 0.5) begin
            tmp = 1000.0;
        end
        I(p, n) <+ tmp * 0.0;
    end
endmodule
"#,
        );
        assert_eq!(slots.len(), 1, "{slots:?}");
    }

    /// A write inside a runtime-bounded loop reaches the equations below the
    /// loop and none above it, and the loop is one statement in the sequence
    /// the snapshot is spliced into.
    #[test]
    fn a_reassignment_inside_a_runtime_loop_is_snapshotted() {
        let slots = snapshot_slots(
            r#"
`include "disciplines.vams"
module reuse(p, n);
    inout p, n;
    electrical p, n;
    parameter integer count = 3;
    real tmp;
    integer i;
    analog begin
        tmp = 2.0;
        I(p, n) <+ V(p, n) * tmp;
        i = 0;
        while (i < count) begin
            tmp = tmp + 1.0;
            i = i + 1;
        end
        I(p, n) <+ tmp * 0.0;
    end
endmodule
"#,
        );
        assert_eq!(slots.len(), 1, "{slots:?}");
    }

    /// Site order is the only fact this pass takes on trust, so it is checked.
    #[test]
    fn statement_sites_out_of_execution_order_fail_closed() {
        let arena = &mut ExprArena::new();
        let mut assignments = [1.0, 2.0]
            .map(|value| {
                let expr = arena.push(Node::Const(value));
                IrAssignmentItem::Assign(VarAssignment {
                    occurrence_source: None,
                    var_index: 0,
                    index: None,
                    expr,
                })
            })
            .to_vec();
        let mut variables = vec![VarDef {
            name: "tmp".into(),
            is_state: false,
            evaluation_input: None,
        }];
        let mut equations = {
            let name = arena.intern("tmp");
            vec![arena.push(Node::Var(name))]
        };
        let error = insert_equation_snapshots(
            arena,
            &mut assignments,
            &mut variables,
            &mut Vec::new(),
            &[AnalogSiteId(4), AnalogSiteId(1)],
            &mut equations,
            &[AnalogSiteId(2)],
            &[0],
        )
        .expect_err("descending statement sites are refused");
        assert!(error.to_string().contains("execution order"), "{error}");
    }
}
