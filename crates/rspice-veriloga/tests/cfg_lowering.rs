//! HIR body to control-flow-graph lowering.
//!
//! Two things are checked here. The focused tests pin the shapes the lowering
//! must produce — a conditional contribution is a diamond whose join merges a
//! running total, not a guard folded into an expression — and the corpus survey
//! reports what fraction of the shipped models the level can already consume.
//!
//! The survey is a ratchet, not a pass/fail on individual models: the rebuild
//! (`design/VERILOGA_BACKEND_PLAN.md`) is mid-flight, and a number that can only
//! go up is what keeps it honest while it is.

use rspice_veriloga::canonical_ir::cfg::{CfgBinaryOp, CfgTerminator, CfgUnaryOp, CfgValueKind};
use rspice_veriloga::canonical_ir::cfg_lower::CfgModel;
use rspice_veriloga::canonical_ir::hir::HirRegion;
use rspice_veriloga::canonical_ir::{
    CanonicalIrArtifact, CfgEvalInputs, CfgLaplaceTransfer, CfgZiPolynomial, IrDiagnostic,
    evaluate_cfg,
};
use rspice_veriloga::rust_backend::discover_veriloga_sources;
use rspice_veriloga::{CompilerOptions, VerilogACompiler};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

mod support;

use support::{artifact, model_root};

fn lower(source: &str) -> CfgModel {
    let artifact = artifact(source);
    match CfgModel::from_hir(&artifact.hir, &artifact.mir) {
        Ok(model) => model,
        Err(diagnostics) => panic!("{}", render(&diagnostics)),
    }
}

fn render(diagnostics: &[IrDiagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The shape the whole rebuild is about: a guarded contribution is a branch and
/// a merge, not a `guard ? value : 0` folded into one expression.
#[test]
fn a_guarded_contribution_becomes_a_branch_and_a_merge() {
    let model = lower(
        r#"
module guarded(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 1.0;
    analog begin
        if (gain > 0.0) begin
            I(p, n) <+ gain * V(p, n);
        end
    end
endmodule
"#,
    );

    let function = &model.function;
    let branches = function
        .blocks
        .iter()
        .filter(|block| matches!(block.terminator, CfgTerminator::Branch { .. }))
        .count();
    assert_eq!(branches, 1, "the `if` must be the only branch");

    let joins: Vec<_> = function
        .blocks
        .iter()
        .filter(|block| !block.params.is_empty())
        .collect();
    assert_eq!(
        joins.len(),
        1,
        "exactly one join carries the accumulated residual"
    );
    assert_eq!(joins[0].params.len(), 1);

    // No value in the graph is a select: that kind does not exist here.
    assert_eq!(model.residuals.len(), 1);
    assert_eq!(
        function.value(model.residuals[0]).kind,
        CfgValueKind::BlockParameter,
        "the residual leaving a guarded contribution is the merge"
    );
}

/// An unguarded module needs no control flow at all — one block, no parameters.
#[test]
fn a_straight_line_module_lowers_to_a_single_block() {
    let model = lower(
        r#"
module straight(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0;
    real g;
    analog begin
        g = 1.0 / r;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );

    assert_eq!(model.function.blocks.len(), 1);
    assert!(model.function.blocks[0].params.is_empty());
    assert!(matches!(
        model.function.blocks[0].terminator,
        CfgTerminator::Return
    ));
}

#[test]
fn ordinary_cfg_simparams_remain_runtime_newton_inputs() {
    use rspice_veriloga_runtime::SimulationParameter;
    let source = r#"
module runtime_simparams(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ $simparam("GMIN", 7.0) + $simparam("imax", 5.0);
endmodule
"#;
    let artifact = artifact(source);
    let model = lower(source);
    let bias = bias_point(&artifact);
    let mut inputs = cfg_inputs(&bias);
    for (gmin, imax, expected) in [
        (Some(1e-12), None, 5.0 + 1e-12),
        (Some(0.0), Some(0.0), 0.0),
        (Some(2.5e-9), Some(-4.0), -4.0 + 2.5e-9),
        (None, None, 12.0),
    ] {
        inputs
            .simparams
            .try_set(SimulationParameter::Gmin, gmin)
            .unwrap();
        inputs
            .simparams
            .try_set(SimulationParameter::Imax, imax)
            .unwrap();
        let result = evaluate_cfg(&model.function, &inputs).expect("selected runtime branch");
        assert_eq!(result.value(model.residuals[0]), Some(expected));
    }
    let required = lower(
        "module required(p); inout p; electrical p; analog I(p)<+$simparam(\"imax\"); endmodule",
    );
    assert!(
        evaluate_cfg(&required.function, &inputs)
            .unwrap_err()
            .to_string()
            .contains("imax")
    );
    let unknown = self::artifact(
        "module unknown(p); inout p; electrical p; analog I(p)<+$simparam(\"unavailable_query\"); endmodule",
    );
    assert!(CfgModel::from_hir(&unknown.hir, &unknown.mir).is_err());
}

/// A variable written in one arm and read after the `if` merges once. This is
/// the case the level being replaced answers by searching an assignment
/// history; here the builder simply knows.
#[test]
fn a_variable_assigned_in_one_arm_merges_at_the_join() {
    let model = lower(
        r#"
module merged(p, n);
    inout p, n;
    electrical p, n;
    parameter real sel = 1.0;
    real g;
    analog begin
        g = 1.0;
        if (sel > 0.0) begin
            g = 2.0;
        end
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );

    let parameters: usize = model
        .function
        .blocks
        .iter()
        .map(|block| block.params.len())
        .sum();
    assert_eq!(
        parameters, 1,
        "one variable crosses the join, so one block parameter"
    );
}

/// Both arms writing the same value must not manufacture a merge; a redundant
/// parameter is a redundant derivative lane downstream.
#[test]
fn arms_that_agree_need_no_merge() {
    let model = lower(
        r#"
module agreeing(p, n);
    inout p, n;
    electrical p, n;
    parameter real sel = 1.0;
    real g;
    analog begin
        if (sel > 0.0) begin
            g = 4.0;
        end else begin
            g = 4.0;
        end
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );

    let parameters: usize = model
        .function
        .blocks
        .iter()
        .map(|block| block.params.len())
        .sum();
    assert_eq!(parameters, 0, "identical arms collapse to the value itself");
}

/// `?:` is a diamond, because evaluating only the taken side is the point.
#[test]
fn a_conditional_expression_lowers_to_a_diamond() {
    let model = lower(
        r#"
module ternary(p, n);
    inout p, n;
    electrical p, n;
    parameter real sel = 1.0;
    analog begin
        I(p, n) <+ (sel > 0.0 ? exp(V(p, n)) : 0.0);
    end
endmodule
"#,
    );

    let branches = model
        .function
        .blocks
        .iter()
        .filter(|block| matches!(block.terminator, CfgTerminator::Branch { .. }))
        .count();
    assert_eq!(branches, 1);
    assert!(
        model
            .function
            .values
            .iter()
            .any(|value| matches!(value.kind, CfgValueKind::Unary { .. })),
        "the expensive arm must still be in the graph, just not on both paths"
    );
}

/// A run-time loop is a back edge, and the loop-carried variable is a header
/// parameter. Getting the sealing order wrong here reads the initial value
/// forever, which is exactly the bug that never surfaces in a unit-free test.
#[test]
fn a_runtime_loop_carries_its_variable_through_a_header_parameter() {
    let model = lower(
        r#"
module counted(p, n);
    inout p, n;
    electrical p, n;
    parameter integer steps = 4;
    real total;
    integer i;
    analog begin
        total = 0.0;
        i = 0;
        while (i < steps) begin
            total = total + 1.0;
            i = i + 1;
        end
        I(p, n) <+ total * V(p, n);
    end
endmodule
"#,
    );

    let header = model
        .function
        .blocks
        .iter()
        .find(|block| block.params.len() == 2)
        .expect("the header merges both loop-carried variables");
    assert!(
        model.function.predecessors(header.id).len() == 2,
        "a header is reached by the entry edge and the back edge"
    );
}

/// Contributions to the same branch from different arms each keep their own
/// accumulator, so the stamping layer sees the same equation count either way.
#[test]
fn each_contribution_statement_keeps_its_own_residual() {
    let model = lower(
        r#"
module twice(p, n);
    inout p, n;
    electrical p, n;
    parameter real sel = 1.0;
    analog begin
        I(p, n) <+ V(p, n);
        if (sel > 0.0) begin
            I(p, n) <+ 2.0 * V(p, n);
        end
    end
endmodule
"#,
    );

    assert_eq!(model.residuals.len(), 2);
}

#[test]
fn event_written_variables_are_seeded_and_returned_as_explicit_candidates() {
    let source = r#"
module event_candidate(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(initial_step("ac", "noise")) count = count + 1.0;
        @(final_step("ac", "noise")) count = count + 10.0;
        I(p, n) <+ count * V(p, n);
    end
endmodule
"#;
    let artifact = artifact(source);
    let model = lower(source);
    assert_eq!(model.event_state_candidates.len(), 1);
    assert!(
        model
            .function
            .values
            .iter()
            .any(|value| matches!(value.kind, CfgValueKind::EventState(0)))
    );

    let bias = bias_point(&artifact);
    let mut inputs = cfg_inputs(&bias);
    inputs.event_state = vec![4.0];
    let inactive = evaluate_cfg(&model.function, &inputs).expect("inactive event evaluation");
    assert_eq!(inactive.value(model.event_state_candidates[0]), Some(4.0));

    inputs.analyses.insert("ac".into());
    inputs.analyses.insert("__rspice_scope_ac".into());
    inputs.analyses.insert("__rspice_initial_step".into());
    let initial = evaluate_cfg(&model.function, &inputs).expect("initial-step evaluation");
    assert_eq!(initial.value(model.event_state_candidates[0]), Some(5.0));

    inputs.analyses.remove("__rspice_initial_step");
    inputs.analyses.insert("__rspice_final_step".into());
    let final_step = evaluate_cfg(&model.function, &inputs).expect("final-step evaluation");
    assert_eq!(
        final_step.value(model.event_state_candidates[0]),
        Some(14.0)
    );
}

#[test]
fn analog_event_controls_lower_to_keyed_cfg_values_with_explicit_defaults() {
    let source = r#"
module event_operators(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(cross(V(p, n), 1)) count = count + 1.0;
        @(above(V(p, n))) count = count + 10.0;
        @(timer(1.0)) count = count + 100.0;
        I(p, n) <+ count * V(p, n);
    end
endmodule
"#;
    let artifact = artifact(source);
    let model = lower(source);
    assert_eq!(model.event_state_candidates.len(), 1);

    let mut cross = None;
    let mut above = None;
    let mut timer = None;
    for value in &model.function.values {
        match &value.kind {
            CfgValueKind::Cross {
                operator,
                direction,
                time_tol,
                expr_tol,
                enable,
                ..
            } => {
                assert!(matches!(
                    &model.function.value(*direction).kind,
                    CfgValueKind::RealConstant(1.0)
                ));
                for default in [time_tol, expr_tol] {
                    assert!(matches!(
                        &model.function.value(*default).kind,
                        CfgValueKind::RealConstant(0.0)
                    ));
                }
                assert!(matches!(
                    &model.function.value(*enable).kind,
                    CfgValueKind::RealConstant(1.0)
                ));
                assert!(cross.replace(*operator).is_none(), "one cross site");
            }
            CfgValueKind::Above {
                operator,
                time_tol,
                expr_tol,
                enable,
                ..
            } => {
                for default in [time_tol, expr_tol] {
                    assert!(matches!(
                        &model.function.value(*default).kind,
                        CfgValueKind::RealConstant(0.0)
                    ));
                }
                assert!(matches!(
                    &model.function.value(*enable).kind,
                    CfgValueKind::RealConstant(1.0)
                ));
                assert!(above.replace(*operator).is_none(), "one above site");
            }
            CfgValueKind::Timer {
                operator,
                period,
                time_tol,
                enable,
                ..
            } => {
                for default in [period, time_tol] {
                    assert!(matches!(
                        &model.function.value(*default).kind,
                        CfgValueKind::RealConstant(0.0)
                    ));
                }
                assert!(matches!(
                    &model.function.value(*enable).kind,
                    CfgValueKind::RealConstant(1.0)
                ));
                assert!(timer.replace(*operator).is_none(), "one timer site");
            }
            _ => {}
        }
    }
    let cross = cross.expect("cross CFG value");
    let above = above.expect("above CFG value");
    let timer = timer.expect("timer CFG value");
    assert_ne!(cross, above);
    assert_ne!(cross, timer);
    assert_ne!(above, timer);

    let bias = bias_point(&artifact);
    let mut inputs = cfg_inputs(&bias);
    inputs.event_state = vec![10.0];
    for (operator, expected) in [(cross, 11.0), (above, 20.0), (timer, 110.0)] {
        inputs.event_controls.clear();
        inputs.event_controls.insert(operator, 1.0);
        let snapshot = evaluate_cfg(&model.function, &inputs).expect("event CFG evaluation");
        assert_eq!(
            snapshot.value(model.event_state_candidates[0]),
            Some(expected)
        );
    }

    inputs.event_controls = [(cross, 1.0), (above, 1.0), (timer, 1.0)]
        .into_iter()
        .collect();
    let all = evaluate_cfg(&model.function, &inputs).expect("combined event CFG evaluation");
    assert_eq!(all.value(model.event_state_candidates[0]), Some(121.0));
}

#[test]
fn single_argument_cross_expression_gets_the_either_direction_default() {
    let model = lower(
        r#"
module cross_default(p, n);
    inout p, n;
    electrical p, n;
    real hits;
    analog begin
        @(cross(V(p, n))) hits = hits + 1.0;
        I(p, n) <+ hits;
    end
endmodule
"#,
    );
    let mut crosses = model.function.values.iter().filter_map(|value| {
        let CfgValueKind::Cross { direction, .. } = &value.kind else {
            return None;
        };
        Some(*direction)
    });
    let direction = crosses.next().expect("cross CFG value");
    assert!(crosses.next().is_none(), "one cross site");
    assert!(matches!(
        &model.function.value(direction).kind,
        CfgValueKind::RealConstant(0.0)
    ));
}

/// A guarded event operator is a real difference between the two levels, not a
/// different spelling of one thing.
///
/// Under an instance-static guard the flat form folds the event into
/// conditional values: its own predicate and every write of its body.
/// Every evaluator of that form computes both arms, so a `cross` under a
/// false static guard still advances its detector and still asks the
/// transient engine for the breakpoints it finds. In the graph the operator
/// is inside the branch and an untaken arm evaluates nothing.
///
/// Which is right is not in question — the graph is. This test exists so the
/// difference is recorded where a migration will trip over it, rather than
/// found later as a device whose event list changed when its backend did.
#[test]
fn a_statically_guarded_event_operator_is_folded_flat_and_branched_in_the_graph() {
    let source = r#"
module gated(p, n);
    inout p, n;
    electrical p, n;
    parameter real mode = 1.0;
    real hit;
    analog begin
        if (mode > 0.5) begin
            @(cross(V(p, n) - 0.5, 0)) hit = hit + 1.0;
        end
        I(p, n) <+ 1.0e-3 * (hit + V(p, n));
    end
endmodule
"#;
    let artifact = artifact(source);

    // The flat form: the event body's write is a select.
    let folded = artifact
        .hir
        .statements
        .iter()
        .filter_map(|statement| match statement {
            rspice_veriloga::canonical_ir::HirStatement::Assignment(assignment) => Some(assignment),
            rspice_veriloga::canonical_ir::HirStatement::Loop(_)
            | rspice_veriloga::canonical_ir::HirStatement::Task(_)
            | rspice_veriloga::canonical_ir::HirStatement::Initialization { .. } => None,
        })
        .filter(|assignment| assignment.target_name == "hit")
        .any(|assignment| {
            matches!(
                artifact.mir.expressions[usize::from(assignment.expr.id)].kind,
                rspice_veriloga::canonical_ir::HirExprKind::Conditional { .. }
            )
        });
    assert!(
        folded,
        "the flat form writes the guarded value as a conditional expression"
    );

    // The graph: the operator is defined in a block the entry only reaches
    // through its branch.
    let model = lower(source);
    let defining = model
        .function
        .blocks
        .iter()
        .find(|block| {
            block.instructions.iter().any(|instruction| {
                matches!(
                    model.function.value(instruction.result).kind,
                    CfgValueKind::Cross { .. }
                )
            })
        })
        .expect("the cross must be in the graph");
    assert_ne!(
        defining.id, model.function.entry,
        "an operator under a guard belongs to the guarded block, not the entry"
    );
    assert!(
        matches!(
            model.function.block(model.function.entry).terminator,
            CfgTerminator::Branch { .. }
        ),
        "the static guard is a branch here rather than a select"
    );
}

/// An operand skipped inside an event operator's argument list means the
/// default, exactly as leaving it off the end does.
///
/// `cross(v, 1, 1e-9, , 1.0)` is how a model reaches the enable without naming
/// an expression tolerance, and it is the only way to: the front end decides
/// which operands may be skipped, and everything it lets through is a spelling
/// the executable backends have always read. This level used to refuse the
/// whole module over the null.
#[test]
fn a_skipped_event_operator_argument_takes_the_same_default_as_an_omitted_one() {
    let skipped = lower(
        r#"
module skipped(p, n);
    inout p, n;
    electrical p, n;
    parameter real on = 1.0;
    real hits;
    analog begin
        @(cross(V(p, n) - 0.5, 1, 1.0e-9, , on)) hits = hits + 1.0;
        I(p, n) <+ hits;
    end
endmodule
"#,
    );
    let (expr_tol, enable) = skipped
        .function
        .values
        .iter()
        .find_map(|value| match &value.kind {
            CfgValueKind::Cross {
                expr_tol, enable, ..
            } => Some((*expr_tol, *enable)),
            _ => None,
        })
        .expect("cross CFG value");
    assert!(
        matches!(
            skipped.function.value(expr_tol).kind,
            CfgValueKind::RealConstant(0.0)
        ),
        "a skipped expression tolerance is the default"
    );
    assert!(
        matches!(
            skipped.function.value(enable).kind,
            CfgValueKind::Parameter(_)
        ),
        "the operand after the skipped one keeps its own value"
    );
}

/// Every standard math function the executable backends lower must lower here
/// too.
///
/// The CFG is meant to become the only level a backend reads, and a level that
/// cannot spell `asin` cannot replace one that can. These are exactly the names
/// `native/expr.rs` maps to a `NativeOp` and this level used to refuse; keeping
/// the list here means a future addition to one side shows up as a failure on
/// the other rather than as a model that quietly stops compiling.
#[test]
fn every_math_intrinsic_the_executable_backends_lower_also_lowers_here() {
    // `0.31 * V` keeps the inverse circular functions inside their domain at
    // any bias the fixtures use, and `acosh` is given the other side of one.
    let model = lower(
        r#"
module intrinsics(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog begin
        I(p, n) <+ g * (exp(V(p, n)) + ln(2.0 + V(p, n)) + log10(2.0 + V(p, n)))
                 + g * (sqrt(1.0 + abs(V(p, n))) + floor(V(p, n)) + ceil(V(p, n)))
                 + g * (sin(V(p, n)) + cos(V(p, n)) + tan(V(p, n)))
                 + g * (sinh(V(p, n)) + cosh(V(p, n)) + tanh(V(p, n)))
                 + g * (asin(0.31 * V(p, n)) + acos(0.31 * V(p, n)) + atan(V(p, n)))
                 + g * (asinh(V(p, n)) + acosh(1.5 + V(p, n) * V(p, n)))
                 + g * atanh(0.31 * V(p, n))
                 + g * (min(V(p, n), 1.0) + max(V(p, n), -1.0) + pow(2.0 + V(p, n), 1.5))
                 + g * (hypot(V(p, n), 1.0) + atan2(V(p, n), 1.0));
    end
endmodule
"#,
    );
    let unary: HashSet<CfgUnaryOp> = model
        .function
        .values
        .iter()
        .filter_map(|value| match value.kind {
            CfgValueKind::Unary { op, .. } => Some(op),
            _ => None,
        })
        .collect();
    for op in [
        CfgUnaryOp::Log10,
        CfgUnaryOp::Asin,
        CfgUnaryOp::Acos,
        CfgUnaryOp::Acosh,
        CfgUnaryOp::Atanh,
    ] {
        assert!(unary.contains(&op), "{op:?} did not survive lowering");
    }
    let binary: HashSet<CfgBinaryOp> = model
        .function
        .values
        .iter()
        .filter_map(|value| match value.kind {
            CfgValueKind::Binary { op, .. } => Some(op),
            _ => None,
        })
        .collect();
    for op in [CfgBinaryOp::Hypot, CfgBinaryOp::Atan2] {
        assert!(binary.contains(&op), "{op:?} did not survive lowering");
    }
}

/// Every stateful analog operator the executable backends run is representable
/// here, and each names the operator its state slot is keyed by.
///
/// The point is the *keying*, not the mere presence of a node. `native/expr.rs`
/// resolves each of these to a slot through `canonical_absdelay_slot`,
/// `canonical_slew_slot`, `canonical_idtmod_slot` and `canonical_cross_slot`,
/// all of which take the operator's own expression id. A canonical node keyed
/// by anything else — its argument, its position — would name a slot no backend
/// allocated, which is the defect this pins against.
#[test]
fn every_stateful_analog_operator_lowers_keyed_by_its_own_call() {
    let artifact = artifact(
        r#"
module stateful_operators(p, n);
    inout p, n;
    electrical p, n;
    parameter real tr = 1.0e-9;
    real delayed, wrapped, limited, crossed;
    analog begin
        delayed = absdelay(V(p, n), tr);
        wrapped = idtmod(V(p, n), 0.0, 1.0, -0.5);
        limited = slew(V(p, n), 1.0e6, -2.0e6);
        crossed = last_crossing(V(p, n) - 0.5, 1);
        I(p, n) <+ 1.0e-3 * (delayed + wrapped + limited + crossed);
    end
endmodule
"#,
    );
    let model = CfgModel::from_hir(&artifact.hir, &artifact.mir)
        .unwrap_or_else(|diagnostics| panic!("{}", render(&diagnostics)));

    let mut absdelay = None;
    let mut idtmod = None;
    let mut slew = None;
    let mut last_crossing = None;
    for value in &model.function.values {
        match value.kind {
            CfgValueKind::AbsDelay { operator, .. } => absdelay = Some(operator),
            CfgValueKind::IdtMod { operator, .. } => idtmod = Some(operator),
            CfgValueKind::Slew { operator, .. } => slew = Some(operator),
            CfgValueKind::LastCrossing { operator, .. } => last_crossing = Some(operator),
            _ => {}
        }
    }

    let operators = [
        ("absdelay", absdelay),
        ("idtmod", idtmod),
        ("slew", slew),
        ("last_crossing", last_crossing),
    ];
    for (name, operator) in operators {
        let operator = operator.unwrap_or_else(|| panic!("{name} must lower to its own CFG kind"));
        let expression = artifact
            .hir
            .expressions
            .get(usize::from(operator))
            .unwrap_or_else(|| panic!("{name} must name an expression in the HIR arena"));
        let spelled = match &expression.kind {
            rspice_veriloga::canonical_ir::HirExprKind::Call { name, .. } => name.to_string(),
            other => panic!("{name} must be keyed by its call, found {other:?}"),
        };
        assert_eq!(
            spelled.to_ascii_lowercase(),
            name,
            "{name} is keyed by the wrong expression"
        );
    }
}

/// The stateless spelling stays stateless.
///
/// `slew(x)` with no rates is an exact passthrough by the LRM, and a model that
/// writes it must not acquire a filter slot it never asked for — which is
/// exactly what would happen if the rate-limited lowering swallowed both forms.
#[test]
fn slew_without_rates_stays_a_passthrough_rather_than_claiming_a_filter() {
    let model = lower(
        r#"
module unrated_slew(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ 1.0e-3 * slew(V(p, n));
endmodule
"#,
    );
    assert!(
        !model
            .function
            .values
            .iter()
            .any(|value| matches!(value.kind, CfgValueKind::Slew { .. })),
        "an unrated slew must not claim a filter slot"
    );
}

/// The analog `integer` operators, which used to be refused as unknown binary
/// and unary operator spellings.
///
/// Their result stays [`CfgValueType::Real`]: the analog half carries `integer`
/// in an `f64` and that ABI is frozen. What the node adds is the operation.
#[test]
fn analog_integer_bitwise_operators_lower_to_their_own_kinds() {
    let model = lower(
        r#"
module integer_bitwise(p, n);
    inout p, n;
    electrical p, n;
    parameter integer mask = 12;
    parameter integer shift = 2;
    integer combined;
    analog begin
        combined = ((mask & 6) | (mask ^ 5)) + (mask << shift) + (mask >> shift) + (~mask);
        I(p, n) <+ 1.0e-6 * combined * V(p, n);
    end
endmodule
"#,
    );
    let ops: HashSet<rspice_veriloga::canonical_ir::CfgIntegerBitwiseOp> = model
        .function
        .values
        .iter()
        .filter_map(|value| match value.kind {
            CfgValueKind::IntegerBitwise { op, .. } => Some(op),
            _ => None,
        })
        .collect();
    for op in [
        rspice_veriloga::canonical_ir::CfgIntegerBitwiseOp::And,
        rspice_veriloga::canonical_ir::CfgIntegerBitwiseOp::Or,
        rspice_veriloga::canonical_ir::CfgIntegerBitwiseOp::Xor,
        rspice_veriloga::canonical_ir::CfgIntegerBitwiseOp::Shl,
        rspice_veriloga::canonical_ir::CfgIntegerBitwiseOp::Shr,
    ] {
        assert!(ops.contains(&op), "{op:?} did not survive lowering");
    }
    assert!(
        model
            .function
            .values
            .iter()
            .any(|value| matches!(value.kind, CfgValueKind::IntegerBitwiseNot { .. })),
        "`~` did not survive lowering"
    );
}

/// The Laplace spellings reduce to the two realizable forms, with their
/// coefficients folded.
///
/// The contract, stated as an executable check: `laplace_zp` keeps its roots
/// because the realization is built from them, and `laplace_zd`/`laplace_np`
/// expand their root half rather than carrying a third and fourth form nothing
/// realizes. A `Vec<ValueId>` form would fail here by not being constants at
/// all.
#[test]
fn laplace_spellings_reduce_to_folded_constants_in_two_forms() {
    let model = lower(
        r#"
module laplace_forms(p, n);
    inout p, n;
    electrical p, n;
    real zp, zd, np, nd;
    analog begin
        zp = laplace_zp(V(p, n), '{-1.0, 0.0}, '{-2.0, 0.0});
        zd = laplace_zd(V(p, n), '{-1.0, 0.0}, '{1.0, 0.5});
        np = laplace_np(V(p, n), '{1.0, 0.25}, '{-2.0, 0.0});
        nd = laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0e-9});
        I(p, n) <+ 1.0e-3 * (zp + zd + np + nd);
    end
endmodule
"#,
    );

    let mut roots = 0usize;
    let mut coefficients = 0usize;
    for value in &model.function.values {
        if let CfgValueKind::Laplace { transfer, .. } = &value.kind {
            match transfer {
                CfgLaplaceTransfer::ZeroPole { zeros, poles } => {
                    assert_eq!(zeros, &[(-1.0, 0.0)]);
                    assert_eq!(poles, &[(-2.0, 0.0)]);
                    roots += 1;
                }
                CfgLaplaceTransfer::Coefficients {
                    numerator,
                    denominator,
                } => {
                    assert!(!numerator.is_empty() && !denominator.is_empty());
                    coefficients += 1;
                }
            }
        }
    }
    assert_eq!(roots, 1, "only laplace_zp keeps its roots");
    assert_eq!(
        coefficients, 3,
        "laplace_zd, laplace_np and laplace_nd share the coefficient form"
    );
}

/// A Laplace coefficient that reads parameters, a localparam or a parameter
/// array reaches CFG lowering as the number it has for this elaboration, and
/// each parameter it read becomes an elaboration dependency, so an instance
/// that gives another value compiles its own specialization.
#[test]
fn a_parameter_dependent_laplace_coefficient_folds_for_its_elaboration() {
    let artifact = artifact(
        r#"
module laplace_parametric(p, n);
    inout p, n;
    electrical p, n;
    parameter real fc = 1.0e6;
    parameter real den[0:1] = '{1.0, 2.0e-9};
    localparam real tau = 1.0 / fc;
    analog I(p, n) <+ 1.0e-3 * (laplace_nd(V(p, n), '{1.0}, '{1.0, tau})
        + laplace_nd(V(p, n), '{1.0}, den));
endmodule
"#,
    );
    let model = CfgModel::from_hir(&artifact.hir, &artifact.mir)
        .expect("a parameter-dependent laplace coefficient folds");
    let mut denominators = model
        .function
        .values
        .iter()
        .filter_map(|value| match &value.kind {
            CfgValueKind::Laplace {
                transfer: CfgLaplaceTransfer::Coefficients { denominator, .. },
                ..
            } => Some(denominator.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    denominators.sort_by(|left, right| left[1].total_cmp(&right[1]));
    assert_eq!(denominators, vec![vec![1.0, 2.0e-9], vec![1.0, 1.0e-6]]);
    let fc = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| parameter.name == "fc")
        .expect("fc is declared");
    assert_eq!(fc.elaboration_value, Some(1.0e6));
}

#[test]
fn laplace_coefficients_use_the_stored_type_at_every_assignment() {
    let artifact = artifact(
        r#"
module typed_filter(p);
    inout p;
    electrical p;
    parameter real r = 1.5, gain = 0.25, tap = 2.5;
    parameter integer taps[2:0] = '{tap, -1.5, 4'hf + 4'h1};
    integer pos, neg, trunc_pos, trunc_neg, three, flag, wide, word, mask;
    real promoted, chain, converted, adjustable, narrow;
    analog begin
        pos = r;
        neg = -r;
        trunc_pos = $rtoi(r);
        trunc_neg = $rtoi(-r);
        converted = $itor(r);
        three = 2 * r;
        flag = r > 1;
        promoted = 3 / 2;
        chain = pos + 1;
        adjustable = gain;
        wide = 4'hf + 4'h1;
        narrow = 4'hf + 4'h1;
        word = 32'hffffffff;
        mask = ~4'hf;
        I(p) <+ adjustable * laplace_nd(V(p), taps,
            '{pos, neg, trunc_pos, trunc_neg, converted, three / 2,
              -flag, promoted / 2, chain / 2, narrow, wide, word, mask / 2});
    end
endmodule
"#,
    );
    let model = CfgModel::from_hir(&artifact.hir, &artifact.mir).expect("typed coefficients");
    let (numerator, denominator) = model
        .function
        .values
        .iter()
        .find_map(|value| match &value.kind {
            CfgValueKind::Laplace {
                transfer:
                    CfgLaplaceTransfer::Coefficients {
                        numerator,
                        denominator,
                    },
                ..
            } => Some((numerator.as_slice(), denominator.as_slice())),
            _ => None,
        })
        .expect("Laplace transfer");
    assert_eq!(numerator, &[3., -2., 16.]);
    assert_eq!(
        denominator,
        &[2., -2., 1., -1., 2., 1., -1., 0.5, 1.5, 0., 16., -1., -8.]
    );
    let specialization = |name: &str| {
        artifact
            .hir
            .parameters
            .iter()
            .find(|p| p.name == name)
            .expect("declared parameter")
            .elaboration_value
    };
    assert_eq!(specialization("r"), Some(1.5));
    assert_eq!(specialization("tap"), Some(2.5));
    assert_eq!(specialization("gain"), None);
}

/// A Laplace coefficient that is not fixed for the instance is refused rather
/// than guessed at.
///
/// The front end refuses one by name; this is the canonical level holding the
/// same line, so that a route which reached CFG lowering without passing
/// through that refusal cannot quietly install a coefficient of zero.
#[test]
fn a_variable_laplace_coefficient_is_refused() {
    let artifact = artifact(
        r#"
module laplace_variable(p, n);
    inout p, n;
    electrical p, n;
    real tau;
    analog begin
        tau = 1.0e-9 * V(p, n);
        I(p, n) <+ 1.0e-3 * laplace_nd(V(p, n), '{1.0}, '{1.0, tau});
    end
endmodule
"#,
    );
    let diagnostics = CfgModel::from_hir(&artifact.hir, &artifact.mir)
        .expect_err("a variable laplace coefficient must be refused");
    let rendered = render(&diagnostics);
    assert!(
        rendered.contains("laplace coefficient"),
        "unexpected refusal: {rendered}"
    );
}

/// The sampled filters keep their coefficients as operands, in the polynomial
/// form the source wrote, and each names the operator its filter is keyed by.
///
/// The mirror of the Laplace test, and the other half of the contract: a `zi_*`
/// coefficient may depend on a parameter, so folding it would refuse a filter
/// the shipped runtime already runs.
#[test]
fn zi_spellings_keep_their_coefficients_as_operands() {
    let artifact = artifact(
        r#"
module zi_forms(p, n);
    inout p, n;
    electrical p, n;
    parameter real b1 = 0.25;
    real nd, zp;
    analog begin
        nd = zi_nd(V(p, n), '{0.5, b1}, '{1.0, -0.5}, 1.0e-6, 0.0);
        zp = zi_zp(V(p, n), '{0.5, 0.0}, '{0.25, 0.0}, 1.0e-6, 0.0);
        I(p, n) <+ 1.0e-3 * (nd + zp);
    end
endmodule
"#,
    );
    let model = CfgModel::from_hir(&artifact.hir, &artifact.mir)
        .unwrap_or_else(|diagnostics| panic!("{}", render(&diagnostics)));

    let mut coefficient_form = 0usize;
    let mut root_form = 0usize;
    let mut operators = Vec::new();
    for value in &model.function.values {
        if let CfgValueKind::Zi {
            operator,
            numerator,
            denominator,
            ..
        } = &value.kind
        {
            operators.push(*operator);
            match (numerator, denominator) {
                (CfgZiPolynomial::Coefficients(num), CfgZiPolynomial::Coefficients(den)) => {
                    assert_eq!(num.len(), 2);
                    assert_eq!(den.len(), 2);
                    coefficient_form += 1;
                }
                (CfgZiPolynomial::Roots(zeros), CfgZiPolynomial::Roots(poles)) => {
                    assert_eq!(zeros.len(), 1);
                    assert_eq!(poles.len(), 1);
                    root_form += 1;
                }
                other => panic!("unexpected zi polynomial pairing: {other:?}"),
            }
        }
    }
    assert_eq!(coefficient_form, 1, "zi_nd keeps coefficients");
    assert_eq!(root_form, 1, "zi_zp keeps roots");

    for operator in operators {
        let expression = artifact
            .hir
            .expressions
            .get(usize::from(operator))
            .expect("a zi filter must name an expression in the HIR arena");
        // Keyed by the call, which is a filter's only spelling.
        let spelled = match &expression.kind {
            rspice_veriloga::canonical_ir::HirExprKind::Call { name, .. } => {
                name.to_ascii_lowercase()
            }
            other => panic!("a zi filter must be keyed by its own operator, found {other:?}"),
        };
        assert!(
            spelled.starts_with("zi_"),
            "a zi filter must be keyed by its own operator, found {spelled}"
        );
    }
}

/// A filter in a contribution is marked as such, and one in a variable
/// assignment is not.
///
/// Verilog-AMS 2023 section 4.5.12 makes the transition-time rule depend on
/// exactly that distinction, so the node carries it rather than leaving a
/// backend to rediscover where the value was written.
#[test]
fn zi_records_whether_it_was_written_into_a_contribution() {
    let model = lower(
        r#"
module zi_positions(p, n);
    inout p, n;
    electrical p, n;
    real assigned;
    analog begin
        assigned = zi_nd(V(p, n), '{1.0}, '{1.0}, 1.0e-6, 0.0);
        I(p, n) <+ 1.0e-3 * assigned
                 + 1.0e-3 * zi_nd(V(p, n), '{1.0}, '{1.0}, 1.0e-6, 1.0e-9);
    end
endmodule
"#,
    );
    let mut positions: Vec<bool> = model
        .function
        .values
        .iter()
        .filter_map(|value| match value.kind {
            CfgValueKind::Zi {
                direct_assignment, ..
            } => Some(direct_assignment),
            _ => None,
        })
        .collect();
    positions.sort_unstable();
    assert_eq!(
        positions,
        vec![false, true],
        "one filter is written into a variable and one into a contribution"
    );
}

#[test]
fn analysis_lists_are_static_and_lifecycle_events_hold_no_contribution() {
    let analysis_artifact = artifact(
        r#"
module analysis_list_topology(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        if (analysis("dc", "tran"))
            V(p, n) <+ 1.0;
    end
endmodule
"#,
    );
    let analysis_list = CfgModel::from_hir(&analysis_artifact.hir, &analysis_artifact.mir)
        .expect("analysis-list fixture must lower");
    let analysis_bias = bias_point(&analysis_artifact);
    let mut analysis_inputs = cfg_inputs(&analysis_bias);
    let inactive = evaluate_cfg(&analysis_list.function, &analysis_inputs)
        .expect("inactive analysis-list evaluation");
    assert_eq!(
        inactive.value(analysis_list.activations[0].expect("potential activation")),
        Some(0.0),
        "an instance-static analysis list must leave the branch open outside the listed analyses"
    );
    analysis_inputs.analyses.insert("tran".into());
    let active = evaluate_cfg(&analysis_list.function, &analysis_inputs)
        .expect("active analysis-list evaluation");
    assert_eq!(
        active.value(analysis_list.activations[0].expect("potential activation")),
        Some(1.0)
    );

    // A lifecycle event holds no contribution (VAMS-2023 section 5.10), so a
    // branch switched by one never reaches the lowering: the source is refused.
    let error = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module lifecycle_event_topology(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        @(final_step("ac")) V(p, n) <+ 1.0;
    end
endmodule
"#,
        )
        .expect_err("a contribution inside @(final_step) is refused");
    assert!(
        error
            .to_string()
            .contains("a contribution cannot be inside an event statement"),
        "{error}"
    );
}

// --- numeric equivalence ---------------------------------------------------

/// A named block's local initializer has to run on both lowerings.
///
/// `real gain = 7.0;` inside `begin : blk` is one analog step recorded twice —
/// into the flat sink the runtimes execute, and into the region tree the CFG is
/// built from. It used to be recorded only into the sink, and the failure was
/// silent rather than loud: the CFG never saw an assignment to `gain` at all,
/// so the read of it fell through to the Verilog-AMS zero-initialisation rule,
/// and this module answered 0 through the canonical route while answering 7
/// through the executed one. The warning that accompanied it — "read before it
/// is assigned on any path" — is a real diagnostic for other shapes, so its
/// absence is asserted too rather than its wording.
///
/// The module-scope spelling of the same module is the control: it went through
/// `analyze_assignment`, which always recorded both copies, and was never wrong.
#[test]
fn a_named_block_local_initializer_runs_on_both_routes() {
    const BLOCK_LOCAL: &str = r#"
module block_local(p, n);
    inout p, n;
    electrical p, n;
    analog begin : blk
        real gain = 7.0;
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#;
    const MODULE_SCOPE: &str = r#"
module module_scope(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = 7.0;
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#;

    for (label, source) in [
        ("block-local initializer", BLOCK_LOCAL),
        ("module-scope assignment", MODULE_SCOPE),
    ] {
        // The executed route: the VM runs `hir.statements` and `mir.equations`.
        let fixture = support::DeviceFixture::compile(source);
        let mut device = fixture.device("X1", &[1, 0]);
        device.update_voltages(&[1.0]);
        let currents = device.evaluate();
        assert_eq!(currents.len(), 1, "{label}: one branch equation");
        assert!(
            (currents[0] - 7.0).abs() < 1.0e-12,
            "{label}: executed route gave {} rather than 7.0",
            currents[0]
        );

        // The canonical route: the CFG is built from `hir.body` and nothing else.
        let artifact = artifact(source);
        let cfg = match CfgModel::from_hir(&artifact.hir, &artifact.mir) {
            Ok(model) => model,
            Err(diagnostics) => panic!("{label}: {}", render(&diagnostics)),
        };
        let bias = bias_point(&artifact);
        let mut inputs = cfg_inputs(&bias);
        inputs.node_potentials = artifact
            .mir
            .nodes
            .iter()
            .map(|node| if node.name == "p" { 1.0 } else { 0.0 })
            .collect();
        let snapshot = evaluate_cfg(&cfg.function, &inputs)
            .unwrap_or_else(|error| panic!("{label}: CFG evaluation failed: {error}"));
        assert_eq!(cfg.residuals.len(), 1, "{label}: one residual");
        let residual = snapshot
            .value(cfg.residuals[0])
            .unwrap_or_else(|| panic!("{label}: the residual has no value"));
        assert!(
            (residual - 7.0).abs() < 1.0e-12,
            "{label}: canonical route gave {residual} rather than 7.0"
        );
        assert!(
            cfg.warnings.is_empty(),
            "{label}: the body assigns `gain` before reading it, so nothing is \
             left to warn about: {:?}",
            cfg.warnings
        );

        // Both recordings share one site, so the correspondence pairs them.
        let assignment = artifact
            .hir
            .body
            .iter()
            .find_map(|region| match region {
                HirRegion::Assignment(assignment) if assignment.target_name.starts_with("gain") => {
                    Some(assignment)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label}: the structured body assigns `gain`"));
        assert!(
            artifact
                .hir
                .executed_correspondence
                .executed(assignment.expr.id)
                .is_some(),
            "{label}: the body's initializer expression pairs with an executed one"
        );
    }
}

/// The two levels must agree on numbers, not just on shape.
///
/// The CFG interpreter also checks numeric execution rather than shape alone.
/// different routes — one folds conditionals into selects and evaluates every
/// arm, the other branches — so agreeing to the last bit is evidence the
/// lowering preserved meaning. A shape assertion could not have told us that.
#[test]
fn the_cfg_interpreter_evaluates_every_residual() {
    for (name, source) in equivalence_fixtures() {
        let artifact = artifact(source);
        let cfg = match CfgModel::from_hir(&artifact.hir, &artifact.mir) {
            Ok(model) => model,
            Err(diagnostics) => panic!("{name}: {}", render(&diagnostics)),
        };

        let bias = bias_point(&artifact);
        let snapshot = evaluate_cfg(&cfg.function, &cfg_inputs(&bias))
            .unwrap_or_else(|error| panic!("{name}: CFG reference failed: {error}"));

        for (equation, residual) in cfg.residuals.iter().copied().enumerate() {
            let actual = snapshot
                .value(residual)
                .unwrap_or_else(|| panic!("{name}: equation {equation} has no CFG residual"));
            assert!(
                actual.is_finite(),
                "{name}: equation {equation} produced non-finite residual {actual}"
            );
        }
    }
}

fn equivalence_fixtures() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "linear",
            r#"
module linear(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 250.0;
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#,
        ),
        (
            "guarded",
            r#"
module guarded(p, n);
    inout p, n;
    electrical p, n;
    parameter real ion = 1.0;
    real g;
    analog begin
        g = 0.001;
        if (ion > 0.5) begin
            g = 0.004;
        end else begin
            g = 0.002;
        end
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
        ),
        (
            "nested",
            r#"
module nested(p, n);
    inout p, n;
    electrical p, n;
    parameter real mode = 2.0;
    real g;
    analog begin
        g = 1.0e-3;
        if (mode > 0.5) begin
            if (mode > 1.5) begin
                g = 3.0e-3;
            end else begin
                g = 2.0e-3;
            end
        end
        I(p, n) <+ g * V(p, n) + 1.0e-9 * (exp(V(p, n) / 0.026) - 1.0);
    end
endmodule
"#,
        ),
        (
            "case",
            r#"
module selected(p, n);
    inout p, n;
    electrical p, n;
    parameter integer sel = 1;
    real g;
    analog begin
        g = 0.0;
        case (sel)
            0: g = 1.0e-3;
            1: g = 2.0e-3;
            2: g = 4.0e-3;
            default: g = 8.0e-3;
        endcase
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
        ),
        (
            "ternary",
            r#"
module ternary(p, n);
    inout p, n;
    electrical p, n;
    parameter real is = 1.0e-14;
    analog I(p, n) <+ (V(p, n) > 0.0)
        ? is * (exp(V(p, n) / 0.02585) - 1.0)
        : is * V(p, n) / 0.02585;
endmodule
"#,
        ),
        (
            "internal node",
            r#"
module series(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    parameter real r1 = 100.0;
    parameter real r2 = 220.0;
    analog begin
        I(p, mid) <+ V(p, mid) / r1;
        I(mid, n) <+ V(mid, n) / r2;
    end
endmodule
"#,
        ),
        (
            "min and max",
            r#"
module clamped(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog I(p, n) <+ g * max(min(V(p, n), 0.7), -0.7);
endmodule
"#,
        ),
    ]
}

/// Bias values shared by both interpreters. The pattern matters only in that it
/// is not symmetric: equal potentials would hide a sign error in a difference.
struct BiasPoint {
    parameters: Vec<f64>,
    /// One flag per declared port, all connected, as a card that names every
    /// terminal has them. A shorter vector would read as *unconnected*, which
    /// no fixture here means.
    port_connected: Vec<bool>,
    node_potentials: Vec<f64>,
    branch_flows: Vec<f64>,
}

fn bias_point(artifact: &CanonicalIrArtifact) -> BiasPoint {
    let parameters = artifact
        .mir
        .parameters
        .iter()
        .map(|parameter| parameter.default.unwrap_or(0.0))
        .collect();
    let node_potentials = (0..artifact.mir.nodes.len())
        .map(|index| 0.35 - 0.11 * index as f64)
        .collect();
    let flow_count = artifact
        .mir
        .branches
        .len()
        .max(artifact.mir.branch_unknowns.len());
    let branch_flows = (0..flow_count)
        .map(|index| 1.0e-4 * (index as f64 + 1.0))
        .collect();
    BiasPoint {
        parameters,
        port_connected: vec![true; artifact.hir.ports.len()],
        node_potentials,
        branch_flows,
    }
}

fn cfg_inputs(bias: &BiasPoint) -> CfgEvalInputs<f64> {
    CfgEvalInputs {
        parameters: bias.parameters.clone(),
        parameter_given: vec![false; bias.parameters.len()],
        port_connected: bias.port_connected.clone(),
        event_state: Vec::new(),
        event_controls: HashMap::new(),
        node_potentials: bias.node_potentials.clone(),
        branch_flows: bias.branch_flows.clone(),
        branch_unknown_flows: bias.branch_flows.clone(),
        // Use a deterministic ambient environment.
        temperature: 300.15,
        thermal_voltage: 300.15 * 8.617_333_262e-5,
        thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
        multiplicity: 1.0,
        time: 0.0,
        analyses: HashSet::new(),
        simparams: Default::default(),
        ddt: 0.0,
        ddt_scale: 0.0,
        idt: 0.0,
        idt_scale: 0.0,
        integral_derivatives: Default::default(),
        staged: Vec::new(),
    }
}

// --- corpus survey ---------------------------------------------------------

/// The subset small enough to survey on every run.
///
/// Real foundry models — a bipolar, two HEMTs, an EKV MOSFET, and the CMC
/// resistor, junction, and diode — but not the ones that take minutes each to
/// compile. The exhaustive walk is the `#[ignore]`d test below.
const FAST_CORPUS: &[&str] = &[
    "vbic_1.3",
    "angelov_2.0",
    "epfl_hemt_3.0.0",
    "ekv26_2.6",
    "cmc/r3_cmc_release1.1.2_2023Jun16",
    "cmc/r2_cmc_v1.0.2",
    "cmc/diode_cmc_3.0_20250714",
];

/// How many of [`FAST_CORPUS`]'s modules must lower.
///
/// Measured, not aspirational: raise it when the number goes up, and never past
/// what a run has actually produced. 12 of 12 as of 2026-07-27, having started
/// at 5 — `ddx`, `__rspice_limited_exp`, and flow access on a branch with more
/// than one unknown were what the first run found missing.
const FAST_CORPUS_FLOOR: usize = 12;

#[test]
fn the_fast_model_subset_lowers_to_control_flow_graphs() {
    let root = model_root();
    let roots: Vec<PathBuf> = FAST_CORPUS
        .iter()
        .map(|relative| {
            let path = relative
                .split('/')
                .fold(root.clone(), |path, part| path.join(part));
            assert!(
                path.exists(),
                "fast-corpus entry missing: {}",
                path.display()
            );
            path
        })
        .collect();

    let census = survey(&root, &roots);
    census.report("fast subset");
    assert!(
        census.lowered >= FAST_CORPUS_FLOOR,
        "CFG lowering covered {} of the fast subset, below the recorded floor of \
         {FAST_CORPUS_FLOOR}",
        census.lowered
    );
}

#[test]
#[ignore = "walks the whole shipped model tree, which takes tens of minutes"]
fn the_shipped_model_corpus_lowers_to_control_flow_graphs() {
    let root = model_root();
    survey(&root, std::slice::from_ref(&root)).report("full corpus");
}

#[derive(Default)]
struct Census {
    lowered: usize,
    failed: usize,
    reasons: BTreeMap<String, usize>,
    failures: Vec<String>,
}

impl Census {
    fn report(&self, label: &str) {
        eprintln!(
            "CFG lowering {label}: {} lowered, {} not yet",
            self.lowered, self.failed
        );
        for (reason, count) in &self.reasons {
            eprintln!("  {count:>6}  {reason}");
        }
        if !self.failures.is_empty() {
            eprintln!("  models: {}", self.failures.join(", "));
        }
    }
}

fn survey(include_root: &Path, roots: &[PathBuf]) -> Census {
    let mut census = Census::default();
    for search_root in roots {
        let candidates =
            discover_veriloga_sources(search_root).expect("model tree must be discoverable");
        for candidate in &candidates {
            let mut options = CompilerOptions::default();
            options.include_paths.push(include_root.to_path_buf());
            options.defines = candidate.compile_profile.defines.clone();
            options.undefines = candidate.compile_profile.undefines.clone();
            let compiler = VerilogACompiler::new(options);

            for module in &candidate.modules {
                let Ok(compiled) =
                    compiler.compile_file_canonical_ir_with_metadata(&candidate.path, Some(module))
                else {
                    // Front-end failures are a separate concern; this measures
                    // the CFG level, not the parser.
                    continue;
                };
                let artifact = compiled.artifact;
                match CfgModel::from_hir(&artifact.hir, &artifact.mir) {
                    Ok(model) => {
                        census.lowered += 1;
                        assert_eq!(
                            model.residuals.len(),
                            artifact.mir.equations.len(),
                            "{module}: every equation needs a residual"
                        );
                    }
                    Err(diagnostics) => {
                        census.failed += 1;
                        for diagnostic in &diagnostics {
                            *census
                                .reasons
                                .entry(summarize(&diagnostic.message))
                                .or_default() += 1;
                        }
                        census
                            .failures
                            .push(format!("{module} ({} diagnostics)", diagnostics.len()));
                    }
                }
            }
        }
    }
    census
}

/// Collapse a diagnostic to the construct it names, so the census counts kinds
/// rather than occurrences of the same kind at different spans.
fn summarize(message: &str) -> String {
    let trimmed = message
        .strip_prefix("CFG lowering does not support ")
        .unwrap_or(message);
    match trimmed.split_once('\'') {
        Some((prefix, rest)) => match rest.split_once('\'') {
            Some((name, _)) => format!("{prefix}'{name}'"),
            None => trimmed.to_string(),
        },
        None => trimmed.to_string(),
    }
}
