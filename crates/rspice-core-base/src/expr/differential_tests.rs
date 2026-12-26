//! The bytecode VM, the derivative evaluator and the `spice_expr` table agree
//! on every fixed-arity operation, argument by argument and bit for bit.
//!
//! Compiled expression kernels are held to the same comparison against the
//! VM and the derivative evaluator, so this is also where the places the two
//! evaluators themselves part ways are pinned: a kernel reproduces each
//! evaluator, including where they differ from each other.

use super::behavioral_derivative::{
    BehavioralDerivativeContext, DerivativeTarget, eval_behavioral_expr_with_derivative,
};
use super::{BinaryOp, CompiledExpr, Context, Expr, Function, UnaryOp, Vm, compile};
use crate::Value;
use crate::config::ExpressionDialect;
use rspice_veriloga_runtime::spice_expr::grid::{Points, edges, same_bits};
use rspice_veriloga_runtime::spice_expr::{LogarithmDomain, SpiceOp};
use std::collections::{BTreeMap, BTreeSet};

/// Random operand tuples per operation, beside the edge grid's cross product.
const RANDOM_POINTS: usize = 100_000;

/// One way an expression reaches an operation: its tree over `v(a)`, `v(b)`
/// and `v(c)`, and the dialect and logarithm domain it is evaluated in.
#[derive(Clone)]
struct Form {
    tree: Expr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
}

fn node(index: usize) -> Expr {
    Expr::NodeVoltage(["a", "b", "c"][index].to_string())
}

fn call(func: Function, arity: usize) -> Expr {
    Expr::Function {
        func,
        args: (0..arity).map(node).collect(),
    }
}

fn binary(op: BinaryOp) -> Expr {
    Expr::Binary {
        op,
        left: Box::new(node(0)),
        right: Box::new(node(1)),
    }
}

fn unary(op: UnaryOp) -> Expr {
    Expr::Unary {
        op,
        operand: Box::new(node(0)),
    }
}

/// Every tree that reaches `op`, each in the dialect and domain that select
/// it. The match has no wildcard, so an operation cannot exist without one.
fn forms(op: SpiceOp) -> Vec<Form> {
    use ExpressionDialect::{Ngspice, Xyce};
    use LogarithmDomain::{Guarded, Ieee};
    let any = |tree: Expr| {
        [Ngspice, Xyce]
            .into_iter()
            .map(|dialect| Form {
                tree: tree.clone(),
                dialect,
                domain: Guarded,
            })
            .collect::<Vec<_>>()
    };
    let only = |tree: Expr, dialect, domain| Form {
        tree,
        dialect,
        domain,
    };
    match op {
        SpiceOp::Negate => any(unary(UnaryOp::Neg)),
        SpiceOp::Not => any(unary(UnaryOp::Not)),
        SpiceOp::Abs => any(call(Function::Abs, 1)),
        SpiceOp::Sqrt => any(call(Function::Sqrt, 1)),
        SpiceOp::Exp => any(call(Function::Exp, 1)),
        SpiceOp::LnGuarded | SpiceOp::LnIeee | SpiceOp::Log10Guarded | SpiceOp::Log10Ieee => {
            let domain = if matches!(op, SpiceOp::LnIeee | SpiceOp::Log10Ieee) {
                Ieee
            } else {
                Guarded
            };
            let (named, log_dialect) = if matches!(op, SpiceOp::LnGuarded | SpiceOp::LnIeee) {
                (Function::Ln, Ngspice)
            } else {
                (Function::Log10, Xyce)
            };
            let mut forms: Vec<Form> = [Ngspice, Xyce]
                .into_iter()
                .map(|dialect| only(call(named, 1), dialect, domain))
                .collect();
            forms.push(only(call(Function::Log, 1), log_dialect, domain));
            forms
        }
        SpiceOp::Sin => any(call(Function::Sin, 1)),
        SpiceOp::Cos => any(call(Function::Cos, 1)),
        SpiceOp::Tan => any(call(Function::Tan, 1)),
        SpiceOp::Asin => any(call(Function::Asin, 1)),
        SpiceOp::Acos => any(call(Function::Acos, 1)),
        SpiceOp::Atan => any(call(Function::Atan, 1)),
        SpiceOp::Sinh => any(call(Function::Sinh, 1)),
        SpiceOp::Cosh => any(call(Function::Cosh, 1)),
        SpiceOp::Tanh => vec![only(call(Function::Tanh, 1), Ngspice, Guarded)],
        SpiceOp::XyceTanh => vec![only(call(Function::Tanh, 1), Xyce, Guarded)],
        SpiceOp::Asinh => any(call(Function::Asinh, 1)),
        SpiceOp::Acosh => any(call(Function::Acosh, 1)),
        SpiceOp::Atanh => vec![only(call(Function::Atanh, 1), Ngspice, Guarded)],
        SpiceOp::XyceAtanh => vec![only(call(Function::Atanh, 1), Xyce, Guarded)],
        SpiceOp::Trunc => any(call(Function::Trunc, 1)),
        SpiceOp::Floor => any(call(Function::Floor, 1)),
        SpiceOp::Ceil => any(call(Function::Ceil, 1)),
        SpiceOp::Round => any(call(Function::Round, 1)),
        SpiceOp::Sqr => any(call(Function::Sqr, 1)),
        SpiceOp::Sign => any(call(Function::Sign, 1)),
        SpiceOp::Uramp => any(call(Function::Uramp, 1)),
        SpiceOp::Stp => any(call(Function::Stp, 1)),
        SpiceOp::Ustep => any(call(Function::Ustep, 1)),
        SpiceOp::U2 => any(call(Function::U2, 1)),
        SpiceOp::Eq0 => any(call(Function::Eq0, 1)),
        SpiceOp::Ne0 => any(call(Function::Ne0, 1)),
        SpiceOp::Gt0 => any(call(Function::Gt0, 1)),
        SpiceOp::Lt0 => any(call(Function::Lt0, 1)),
        SpiceOp::Ge0 => any(call(Function::Ge0, 1)),
        SpiceOp::Le0 => any(call(Function::Le0, 1)),
        SpiceOp::Add => any(binary(BinaryOp::Add)),
        SpiceOp::Subtract => any(binary(BinaryOp::Sub)),
        SpiceOp::Multiply => any(binary(BinaryOp::Mul)),
        SpiceOp::Divide => any(binary(BinaryOp::Div)),
        SpiceOp::Modulo => [any(binary(BinaryOp::Mod)), any(call(Function::Mod, 2))].concat(),
        SpiceOp::Pow => {
            let mut forms = [any(binary(BinaryOp::Pow)), any(call(Function::Pow, 2))].concat();
            forms.push(only(call(Function::Pwr, 2), Xyce, Guarded));
            forms
        }
        SpiceOp::Pwrs => {
            let mut forms = any(call(Function::Pwrs, 2));
            forms.push(only(call(Function::Pwr, 2), Ngspice, Guarded));
            forms
        }
        SpiceOp::Atan2 => any(call(Function::Atan2, 2)),
        SpiceOp::HspiceSign => any(call(Function::HspiceSign, 2)),
        SpiceOp::Less => any(binary(BinaryOp::Lt)),
        SpiceOp::LessEqual => any(binary(BinaryOp::Le)),
        SpiceOp::Greater => any(binary(BinaryOp::Gt)),
        SpiceOp::GreaterEqual => any(binary(BinaryOp::Ge)),
        SpiceOp::Equal => any(binary(BinaryOp::Eq)),
        SpiceOp::NotEqual => any(binary(BinaryOp::Ne)),
        SpiceOp::And => any(binary(BinaryOp::And)),
        SpiceOp::Or => any(binary(BinaryOp::Or)),
        SpiceOp::Min => any(call(Function::Min, 2)),
        SpiceOp::Max => any(call(Function::Max, 2)),
        SpiceOp::Limit => vec![only(call(Function::Limit, 3), Ngspice, Guarded)],
        SpiceOp::XyceLimit => vec![only(call(Function::Limit, 3), Xyce, Guarded)],
        SpiceOp::Rand => any(call(Function::Rand, 2)),
        SpiceOp::Random => any(call(Function::Random, 2)),
        SpiceOp::White => any(call(Function::White, 2)),
    }
}

/// The edge grid's cross product at `arity`, then seeded random tuples.
fn operands(arity: usize, seed: u64) -> impl Iterator<Item = Vec<Value>> {
    let edges = edges();
    let grid = (0..edges.len().pow(arity as u32)).map(move |mut index| {
        (0..arity)
            .map(|_| {
                let value = edges[index % edges.len()];
                index /= edges.len();
                value
            })
            .collect()
    });
    let mut points = Points::new(seed);
    let random =
        (0..RANDOM_POINTS).map(move |_| (0..arity).map(|_| points.next().unwrap()).collect());
    grid.chain(random)
}

/// The node voltages that put `operands` on `v(a)`, `v(b)` and `v(c)`.
fn voltages(program: &CompiledExpr, operands: &[Value]) -> Vec<Value> {
    let mut voltages = vec![0.0; program.node_map.len()];
    for (name, &index) in &program.node_map {
        let slot = ["a", "b", "c"]
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("unexpected node {name}"));
        voltages[index] = operands[slot];
    }
    voltages
}

fn context<'a>(voltages: &'a [Value], form: &Form) -> Context<'a> {
    let context = Context::dc(voltages, &[]).with_expression_dialect(form.dialect);
    match form.domain {
        LogarithmDomain::Guarded => context,
        LogarithmDomain::Ieee => context.with_ieee_logarithm(),
    }
}

#[test]
fn the_vm_evaluates_every_operation_as_the_table_does() {
    let mut points = 0usize;
    for (seed, &op) in SpiceOp::ALL.iter().enumerate() {
        for form in forms(op) {
            let program = compile(&form.tree);
            let mut vm = Vm::new();
            for operands in operands(op.arity(), seed as u64 + 1) {
                let voltages = voltages(&program, &operands);
                let vm_value = vm.execute_raw(&program, &context(&voltages, &form));
                let table = op.eval(&operands);
                assert!(
                    same_bits(vm_value, table),
                    "{op:?} ({:?}, {:?}) at {operands:?}: VM {vm_value:e}, table {table:e}",
                    form.dialect,
                    form.domain
                );
                points += 1;
            }
        }
    }
    assert!(points > SpiceOp::ALL.len() * RANDOM_POINTS);
}

/// Where the derivative evaluator's own value is not the VM's.
///
/// A compiled kernel publishes the VM's value and differentiates along the
/// derivative evaluator's, so these are the places it must keep both.
fn walker_value_may_differ(op: SpiceOp, operands: &[Value]) -> bool {
    match op {
        // `min` and `max` keep the first of equal or unordered operands;
        // `f64::min`/`max` skip a NaN and may return either signed zero.
        SpiceOp::Min | SpiceOp::Max => {
            operands.iter().any(|value| value.is_nan()) || operands[0] == operands[1]
        }
        // `sign(x)·|x|^y` takes `+|x|` for a negative zero base where the VM
        // takes `(-0)^y`.
        SpiceOp::Pwrs => operands[0] == 0.0 && operands[0].is_sign_negative(),
        _ => false,
    }
}

/// Where the derivative evaluator abandons the derivative of an operation
/// the VM evaluates: a zero divisor, and `atan2` at the origin.
fn walker_may_abandon(op: SpiceOp, operands: &[Value]) -> bool {
    match op {
        SpiceOp::Divide | SpiceOp::Modulo => operands[1] == 0.0,
        SpiceOp::Atan2 => operands[0] == 0.0 && operands[1] == 0.0,
        _ => false,
    }
}

#[test]
fn physical_powers_use_the_same_square_for_the_value_and_the_cubic_slope() {
    // At this input Linux AArch64 pow(x, 2) rounded one ulp above x*x,
    // even after scaling the cubic slope into an extended derivative.
    let x = -0.938_188_020_158_822_2_f64;
    for (exponent, expected) in [(2.0, x * x), (3.0, 3.0 * (x * x))] {
        let tree = Expr::Binary {
            op: BinaryOp::Pow,
            left: Box::new(node(0)),
            right: Box::new(Expr::Const(exponent)),
        };
        let program = compile(&tree);
        let (value, slope) = eval_behavioral_expr_with_derivative(
            &tree,
            &BehavioralDerivativeContext {
                program: &program,
                node_values: &[x],
                branch_values: &[],
                time: 0.0,
                frequency: 0.0,
                temperature: 27.0,
                gmin: 1e-12,
                expression_dialect: ExpressionDialect::Xyce,
                logarithm_domain: LogarithmDomain::Ieee,
                target: DerivativeTarget::PhysicalNode(0),
            },
        )
        .unwrap();
        let actual = if exponent == 2.0 {
            value
        } else {
            slope.binary64()
        };
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
}

#[test]
fn the_derivative_evaluator_values_every_operation_as_the_vm_does() {
    let mut unexpected = BTreeMap::new();
    let mut departures = BTreeSet::new();
    for (seed, &op) in SpiceOp::ALL.iter().enumerate() {
        for form in forms(op) {
            let program = compile(&form.tree);
            let target = program
                .node_map
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("a"))
                .map(|(_, &index)| index)
                .expect("every form reads v(a)");
            let mut vm = Vm::new();
            for operands in operands(op.arity(), seed as u64 + 1) {
                let voltages = voltages(&program, &operands);
                let context = context(&voltages, &form);
                let vm_value = vm.execute_raw(&program, &context);
                let walked = eval_behavioral_expr_with_derivative(
                    &form.tree,
                    &BehavioralDerivativeContext {
                        program: &program,
                        node_values: &voltages,
                        branch_values: &[],
                        time: context.time,
                        frequency: context.frequency,
                        temperature: context.temperature,
                        gmin: context.gmin,
                        expression_dialect: form.dialect,
                        logarithm_domain: form.domain,
                        target: DerivativeTarget::Node(target),
                    },
                );
                let (departure, listed) = match walked {
                    Some((value, _)) if same_bits(value, vm_value) => continue,
                    None => ("abandoned", walker_may_abandon(op, &operands)),
                    Some(_) => ("value differs", walker_value_may_differ(op, &operands)),
                };
                if listed {
                    departures.insert((op, departure));
                } else {
                    unexpected
                        .entry((format!("{op:?}"), departure))
                        .or_insert_with(|| format!("{:?} at {operands:?}", form.dialect));
                }
            }
        }
    }
    assert!(
        unexpected.is_empty(),
        "the derivative evaluator departs from the VM: {unexpected:#?}"
    );
    // Every listed departure happens, so the lists say exactly where the two
    // evaluators part ways.
    assert_eq!(
        departures,
        BTreeSet::from([
            (SpiceOp::Divide, "abandoned"),
            (SpiceOp::Modulo, "abandoned"),
            (SpiceOp::Pwrs, "value differs"),
            (SpiceOp::Atan2, "abandoned"),
            (SpiceOp::Min, "value differs"),
            (SpiceOp::Max, "value differs"),
        ])
    );
}
