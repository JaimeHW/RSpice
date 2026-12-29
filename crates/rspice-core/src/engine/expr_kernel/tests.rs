//! The compiled kernels against the evaluators they stand in for, bit for
//! bit: the bytecode VM's raw value, `sdt` state and rounding bound, and the
//! derivative evaluator's value, abandonment, every Newton partial and its
//! derivative along a direction.

use super::install::{Refusal, Site, compiles_alone, compiles_alone_to, install};
use super::lower::{Derivatives, Entries, Entry, lower};
use super::set_behavioral_kernels;
use crate::abort_signal::NoAbort;
use crate::config::ExpressionDialect;
use crate::expr::behavioral_derivative::{
    BehavioralDerivativeContext, DerivativeTarget, eval_behavioral_expr_with_derivative,
    physical_event_derivatives,
};
use crate::expr::{
    AcceptedSdtState, BinaryOp, CompiledExpr, Context, Derivative, Expr, Function, Instruction,
    LogarithmDomain, LookupInterpolation, LookupTable, Partials, TimeDerivatives, UnaryOp, Vm,
    compile, compile_shared, normalize_expression_boundary,
};
use rspice_veriloga_runtime::spice_expr::{JetOp, JetTape};
use std::sync::Arc;

const DIALECTS: [ExpressionDialect; 2] = [ExpressionDialect::Ngspice, ExpressionDialect::Xyce];
const DOMAINS: [LogarithmDomain; 2] = [LogarithmDomain::Guarded, LogarithmDomain::Ieee];
const NODES: [&str; 3] = ["a", "b", "c"];
const BRANCHES: [&str; 2] = ["v1", "v2"];

/// Operand values that sit on an edge of some function: signed zeros,
/// infinities, NaN, the ends of the normal range, the tolerance and
/// saturation thresholds, the logarithm floor and the domain edges.
const EDGES: &[f64] = &[
    0.0,
    -0.0,
    1.0,
    -1.0,
    0.5,
    -0.5,
    2.0,
    -2.0,
    3.0,
    -3.0,
    0.25,
    1.0 / 3.0,
    1e-12,
    -1e-12,
    1e-13,
    1e-38,
    1e-300,
    -1e-300,
    1e300,
    -1e300,
    f64::MIN_POSITIVE,
    5e-324,
    f64::MAX,
    -f64::MAX,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
    20.0,
    -20.0,
    21.0,
    0.999_999_999_999,
    710.0,
    -710.0,
    1e154,
];

/// A xorshift stream: reproducible, and enough for operand coverage.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, count: usize) -> usize {
        (self.next() % count as u64) as usize
    }

    fn chance(&mut self, numerator: u64, denominator: u64) -> bool {
        self.next() % denominator < numerator
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// An edge one time in three, otherwise a value of either sign spread
    /// over a few decades around one, or a small one.
    fn value(&mut self) -> f64 {
        match self.below(6) {
            0 | 1 => EDGES[self.below(EDGES.len())],
            2 => (self.unit() - 0.5) * 10.0,
            3 => (self.unit() - 0.5) * 2.4,
            _ => {
                let magnitude = 10f64.powf(self.unit() * 12.0 - 6.0);
                if self.chance(1, 2) {
                    magnitude
                } else {
                    -magnitude
                }
            }
        }
    }

    fn input(&mut self) -> f64 {
        if self.chance(1, 8) {
            EDGES[self.below(EDGES.len())]
        } else {
            (self.unit() - 0.5) * 6.0
        }
    }
}

const UNARY: &[Function] = &[
    Function::Abs,
    Function::Sqrt,
    Function::Exp,
    Function::Log,
    Function::Ln,
    Function::Log10,
    Function::Sin,
    Function::Cos,
    Function::Tan,
    Function::Asin,
    Function::Acos,
    Function::Atan,
    Function::Sinh,
    Function::Cosh,
    Function::Tanh,
    Function::Asinh,
    Function::Acosh,
    Function::Atanh,
    Function::Trunc,
    Function::Floor,
    Function::Ceil,
    Function::Round,
    Function::Sqr,
    Function::Sign,
    Function::Uramp,
    Function::Stp,
    Function::Ustep,
    Function::U2,
    Function::Eq0,
    Function::Ne0,
    Function::Gt0,
    Function::Lt0,
    Function::Ge0,
    Function::Le0,
    Function::Sdt,
];

const BINARY: &[Function] = &[
    Function::Atan2,
    Function::Pwr,
    Function::Pwrs,
    Function::Pow,
    Function::HspiceSign,
    Function::Mod,
    Function::Wrap,
];

const BINARY_OPS: &[BinaryOp] = &[
    BinaryOp::Add,
    BinaryOp::Sub,
    BinaryOp::Mul,
    BinaryOp::Div,
    BinaryOp::Mod,
    BinaryOp::Pow,
    BinaryOp::Lt,
    BinaryOp::Le,
    BinaryOp::Gt,
    BinaryOp::Ge,
    BinaryOp::Eq,
    BinaryOp::Ne,
    BinaryOp::And,
    BinaryOp::Or,
];

/// Random expression trees over every construct the parser builds, with
/// the argument counts the parser leaves unchecked sometimes wrong.
struct Trees {
    rng: Rng,
}

impl Trees {
    fn leaf(&mut self) -> Expr {
        let rng = &mut self.rng;
        match rng.below(20) {
            0..=7 => Expr::Const(rng.value()),
            8..=12 => Expr::NodeVoltage(NODES[rng.below(NODES.len())].into()),
            13..=15 => Expr::BranchCurrent(BRANCHES[rng.below(BRANCHES.len())].into()),
            16 => Expr::Time,
            17 => [Expr::Frequency, Expr::Temperature][rng.below(2)].clone(),
            18 => [Expr::ThermalVoltage, Expr::Gmin][rng.below(2)].clone(),
            _ => Expr::Function {
                func: Function::SmallSig,
                args: Vec::new(),
            },
        }
    }

    /// Mostly the count a function takes, sometimes one off.
    fn count(&mut self, usual: usize) -> usize {
        match self.rng.below(16) {
            0 if usual > 0 => usual - 1,
            1 => usual + 1,
            _ => usual,
        }
    }

    fn args(&mut self, count: usize, depth: usize) -> Vec<Expr> {
        (0..count).map(|_| self.tree(depth)).collect()
    }

    fn function(&mut self, func: Function, count: usize, depth: usize) -> Expr {
        Expr::Function {
            func,
            args: self.args(count, depth),
        }
    }

    fn tree(&mut self, depth: usize) -> Expr {
        if depth == 0 || self.rng.chance(1, 4) {
            return self.leaf();
        }
        let depth = depth - 1;
        match self.rng.below(24) {
            0..=2 => Expr::Unary {
                op: [UnaryOp::Neg, UnaryOp::Not][self.rng.below(2)],
                operand: Box::new(self.tree(depth)),
            },
            3..=8 => Expr::Binary {
                op: BINARY_OPS[self.rng.below(BINARY_OPS.len())],
                left: Box::new(self.tree(depth)),
                right: Box::new(self.tree(depth)),
            },
            9..=13 => {
                let func = UNARY[self.rng.below(UNARY.len())];
                // The parser holds sdt to one argument.
                let count = if func == Function::Sdt {
                    1
                } else {
                    self.count(1)
                };
                self.function(func, count, depth)
            }
            14..=15 => {
                let func = BINARY[self.rng.below(BINARY.len())];
                let count = self.count(2);
                self.function(func, count, depth)
            }
            16 => {
                let count = if self.rng.chance(1, 8) {
                    [1, 4][self.rng.below(2)]
                } else {
                    2 + self.rng.below(2)
                };
                self.function(Function::Limit, count, depth)
            }
            17 => {
                let func = [Function::Min, Function::Max][self.rng.below(2)];
                let count = self.rng.below(5);
                self.function(func, count, depth)
            }
            18 => {
                let func = [Function::Table, Function::Pwl][self.rng.below(2)];
                let pairs = 1 + self.rng.below(4);
                let count = 1 + 2 * pairs + usize::from(self.rng.chance(1, 8));
                let mut args = vec![self.tree(depth)];
                // Knots mostly constant and ordered, as decks write them.
                let mut knot = self.rng.value().clamp(-4.0, 4.0);
                for index in 1..count {
                    args.push(if index % 2 == 1 && self.rng.chance(3, 4) {
                        knot += self.rng.unit() * 2.0;
                        Expr::Const(knot)
                    } else {
                        self.tree(depth.min(1))
                    });
                }
                Expr::Function { func, args }
            }
            19 => {
                let count = self.count(3);
                self.function(Function::If, count, depth)
            }
            20 => {
                let func = [Function::Rand, Function::Random, Function::White][self.rng.below(3)];
                let count = 1 + self.rng.below(2);
                self.function(func, count, depth)
            }
            21 => {
                let (func, low, high) = [
                    (Function::SpicePulse, 1, 7),
                    (Function::SpiceSin, 3, 6),
                    (Function::SpiceExp, 2, 6),
                    (Function::SpiceSffm, 2, 5),
                ][self.rng.below(4)];
                // Counts outside the waveform's range too: the parser
                // refuses them, but a program holding one reads 0.
                let count = (low + self.rng.below(high - low + 1) + self.rng.below(4)).max(2) - 2;
                self.function(func, count, depth.min(1))
            }
            22 => Expr::LookupTable {
                input: Box::new(self.tree(depth)),
                table: self.table(),
            },
            _ => Expr::Function {
                func: Function::TableFile,
                args: vec![Expr::StringLiteral("table.txt".into())],
            },
        }
    }

    fn table(&mut self) -> LookupTable {
        let count = 1 + self.rng.below(5);
        let mut x = self.rng.value().clamp(-3.0, 3.0);
        let points: Arc<[(f64, f64)]> = (0..count)
            .map(|_| {
                x += 0.1 + self.rng.unit();
                (x, self.rng.value())
            })
            .collect();
        let interpolation = if self.rng.chance(1, 2) {
            LookupInterpolation::Linear
        } else {
            LookupInterpolation::NaturalCubic {
                second_derivatives: (0..count).map(|_| self.rng.input()).collect(),
            }
        };
        LookupTable {
            points,
            interpolation,
            transient_breakpoints: false,
        }
    }
}

/// A random time expression over every construct the Taylor jets take: the
/// time, the context's fixed values and literals, and every operator, with
/// the same operand twice now and then, which the compiler reads once.
fn time_tree(rng: &mut Rng, depth: usize) -> Expr {
    if depth == 0 || rng.chance(1, 4) {
        return match rng.below(12) {
            0..=4 => Expr::Const(if rng.chance(1, 5) {
                EDGES[rng.below(EDGES.len())]
            } else {
                (rng.unit() - 0.5) * 5.0
            }),
            5..=8 => Expr::Time,
            9 => [Expr::Frequency, Expr::Temperature][rng.below(2)].clone(),
            10 => [Expr::ThermalVoltage, Expr::Gmin][rng.below(2)].clone(),
            _ => Expr::Function {
                func: Function::SmallSig,
                args: Vec::new(),
            },
        };
    }
    let depth = depth - 1;
    let operand = |rng: &mut Rng| Box::new(time_tree(rng, depth));
    match rng.below(12) {
        0 => Expr::Unary {
            op: UnaryOp::Neg,
            operand: operand(rng),
        },
        1..=4 => {
            let left = operand(rng);
            let right = if rng.chance(1, 6) {
                left.clone()
            } else {
                operand(rng)
            };
            Expr::Binary {
                op: [
                    BinaryOp::Add,
                    BinaryOp::Sub,
                    BinaryOp::Mul,
                    BinaryOp::Div,
                    BinaryOp::Pow,
                ][rng.below(5)],
                left,
                right,
            }
        }
        5..=9 => {
            let func = [
                Function::Abs,
                Function::Sqrt,
                Function::Exp,
                Function::Log,
                Function::Ln,
                Function::Log10,
                Function::Sin,
                Function::Cos,
                Function::Tan,
                Function::Asin,
                Function::Acos,
                Function::Atan,
                Function::Sinh,
                Function::Cosh,
                Function::Tanh,
                Function::Asinh,
                Function::Acosh,
                Function::Atanh,
                Function::Sqr,
            ][rng.below(19)];
            Expr::Function {
                func,
                args: vec![*operand(rng)],
            }
        }
        _ => {
            let func = [
                Function::Atan2,
                Function::Pwr,
                Function::Pwrs,
                Function::Pow,
            ][rng.below(4)];
            Expr::Function {
                func,
                args: vec![*operand(rng), *operand(rng)],
            }
        }
    }
}

/// A tape that applies nothing and counts the steps handed to it.
#[derive(Default)]
struct CountSteps(usize);

impl JetTape for CountSteps {
    fn apply(&mut self, _: JetOp, operands: &[f64]) -> f64 {
        self.0 += 1;
        operands[0]
    }
}

/// Equal doubles, any NaN equal to any other.
fn same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
}

fn same_history(a: &[AcceptedSdtState], b: &[AcceptedSdtState]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            same(a.time, b.time) && same(a.input, b.input) && same(a.integral, b.integral)
        })
}

/// [`same`] in `dialect`, where Xyce also publishes a NaN's sign.
fn same_in(dialect: ExpressionDialect, a: f64, b: f64) -> bool {
    same(
        normalize_expression_boundary(a, dialect),
        normalize_expression_boundary(b, dialect),
    ) && same(a, b)
}

/// A derivative as the kernel must reproduce it, its exponent included.
fn same_parts(dialect: ExpressionDialect, a: Derivative, b: Derivative) -> bool {
    let ([a, a_exponent], [b, b_exponent]) = (a.parts(), b.parts());
    same_in(dialect, a, b) && (a.is_nan() || a_exponent.to_bits() == b_exponent.to_bits())
}

/// The derivative evaluator's result as the kernel must reproduce it.
fn same_derivative(
    dialect: ExpressionDialect,
    a: Option<(f64, Derivative)>,
    b: Option<(f64, Derivative)>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((a, da)), Some((b, db))) => same_in(dialect, a, b) && same_parts(dialect, da, db),
        _ => false,
    }
}

/// One expression compiled for one dialect and domain, and its plain twin.
struct Case {
    source: Arc<Expr>,
    plain: Arc<CompiledExpr>,
    compiled: Arc<CompiledExpr>,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
}

/// Compile every tree for every dialect and domain in one batch.
fn cases(trees: Vec<Expr>) -> Vec<Case> {
    cases_with(trees, |_, _| {})
}

/// [`cases`], each program first changed by `edit`, given its tree's place.
fn cases_with(trees: Vec<Expr>, edit: impl Fn(usize, &mut CompiledExpr)) -> Vec<Case> {
    let mut cases = Vec::new();
    for (index, tree) in trees.into_iter().enumerate() {
        let source = Arc::new(tree);
        let mut plain = compile_shared(&source);
        edit(index, &mut plain);
        let plain = Arc::new(plain);
        for dialect in DIALECTS {
            for domain in DOMAINS {
                cases.push(Case {
                    source: Arc::clone(&source),
                    plain: Arc::clone(&plain),
                    compiled: Arc::new((*plain).clone()),
                    dialect,
                    domain,
                });
            }
        }
    }
    let mut programs = cases
        .iter()
        .map(|case| (Arc::clone(&case.compiled), case.dialect, case.domain))
        .collect::<Vec<_>>();
    let sites = programs
        .iter_mut()
        .map(|(program, dialect, domain)| {
            // An expression of node inputs alone also takes a derivative
            // along a direction, as an integral's equation does.
            let entries = if program.branch_map.is_empty() {
                Entries::BEHAVIORAL_SOURCE.with(Entries::DIRECTION)
            } else {
                Entries::BEHAVIORAL_SOURCE
            };
            Site {
                owner: "Behavioural source",
                name: "b1",
                program: program.into(),
                dialect: *dialect,
                domain: *domain,
                entries,
            }
        })
        .collect();
    // Across workers, so the shapes split among several images.
    install(sites, usize::MAX, 4).expect("every parsed expression compiles");
    for (case, (program, _, _)) in cases.iter_mut().zip(programs) {
        assert!(program.kernel().is_some());
        case.compiled = program;
    }
    cases
}

#[derive(Default, Debug)]
struct Tally {
    points: usize,
    computed: usize,
    abandoned: usize,
    /// Partials outside the ordinary doubles.
    wide: usize,
    /// Derivatives along a direction the kernel computed in the ordinary
    /// doubles, found abandoned, and computed outside them.
    directions: [usize; 3],
    /// Points whose value has a finite rounding bound.
    bounded: usize,
}

/// Hold `case`'s kernel to the evaluators at one random point.
fn check_point(case: &Case, rng: &mut Rng, small_signal: bool, tally: &mut Tally) {
    let mut plain = (*case.plain).clone();
    let mut compiled = (*case.compiled).clone();
    if small_signal {
        plain.enter_small_signal_analysis();
        compiled.enter_small_signal_analysis();
    }
    let nodes: Vec<f64> = (0..plain.node_map.len()).map(|_| rng.input()).collect();
    let branches: Vec<f64> = (0..plain.branch_map.len()).map(|_| rng.input()).collect();
    let time = match rng.below(4) {
        0 => 0.0,
        1 => rng.value(),
        _ => rng.unit() * 1e-3,
    };
    let frequency = rng.value();
    let temperature = rng.value();
    let gmin = rng.value();
    let history: Vec<AcceptedSdtState> = (0..plain.sdt_count)
        .map(|_| AcceptedSdtState {
            time: if rng.chance(1, 2) {
                rng.unit() * 1e-3
            } else {
                rng.value()
            },
            input: rng.value(),
            integral: rng.value(),
            ..Default::default()
        })
        .collect();
    let mut context = Context::transient(&nodes, &branches, time)
        .with_frequency(frequency)
        .with_temperature(temperature)
        .with_gmin(gmin)
        .with_expression_dialect(case.dialect);
    if case.domain == LogarithmDomain::Ieee {
        context = context.with_ieee_logarithm();
    }
    let describe = || {
        format!(
            "{:?} {:?} {:?} at nodes {nodes:?} branches {branches:?} time {time:e} \
             frequency {frequency:e} temperature {temperature:e} gmin {gmin:e} history {history:?}",
            case.source, case.dialect, case.domain
        )
    };

    // The VM: raw value and sdt state.
    let mut reference = Vm::new();
    reference.restore_sdt_history(&history);
    let expected = reference.execute_raw(&plain, &context);
    reference.accept_transient_step(time);
    let mut vm = Vm::new();
    vm.restore_sdt_history(&history);
    let actual = vm.execute_raw(&compiled, &context);
    vm.accept_transient_step(time);
    assert!(
        same_in(case.dialect, actual, expected),
        "value {actual} != {expected}: {}",
        describe()
    );
    let count = plain.sdt_count;
    assert!(
        same_history(
            &vm.accepted_sdt_history(count),
            &reference.accepted_sdt_history(count)
        ),
        "sdt state differs: {}",
        describe()
    );

    // The rounding bound: the companion's, and the VM's own walk's.
    let mut vm = Vm::new();
    vm.restore_sdt_history(&history);
    let bound = vm.rounding_bound(&compiled, &context);
    let walked = vm.rounding_bound(&plain, &context);
    assert_eq!(
        bound.map(f64::to_bits),
        walked.map(f64::to_bits),
        "rounding bound {bound:?} != {walked:?}: {}",
        describe()
    );
    tally.bounded += usize::from(bound.is_some());

    // The fused linearization: value, sdt state and every partial.
    let mut node_partials = vec![f64::NAN; plain.node_map.len()];
    let mut branch_partials = vec![f64::NAN; plain.branch_map.len()];
    let mut vm = Vm::new();
    vm.restore_sdt_history(&history);
    let linearized = vm
        .execute_linearized(
            &compiled,
            &context,
            &mut node_partials,
            &mut branch_partials,
        )
        .unwrap_or_else(|| panic!("the kernel declined its own context: {}", describe()));
    vm.accept_transient_step(time);
    assert!(
        same(
            linearized.value,
            normalize_expression_boundary(expected, case.dialect)
        ),
        "linearized value differs: {}",
        describe()
    );
    assert!(
        same_history(
            &vm.accepted_sdt_history(count),
            &reference.accepted_sdt_history(count)
        ),
        "linearized sdt state differs: {}",
        describe()
    );
    tally.points += 1;
    match linearized.partials {
        Partials::Computed => tally.computed += 1,
        Partials::Abandoned => tally.abandoned += 1,
    }

    let targets = (0..nodes.len())
        .map(DerivativeTarget::Node)
        .chain((0..branches.len()).map(DerivativeTarget::Branch));
    for (lane, target) in targets.enumerate() {
        let derivative_context = |program| BehavioralDerivativeContext {
            program,
            node_values: &nodes,
            branch_values: &branches,
            time,
            frequency,
            temperature,
            gmin,
            expression_dialect: case.dialect,
            logarithm_domain: case.domain,
            target,
        };
        let walked =
            eval_behavioral_expr_with_derivative(&case.source, &derivative_context(&plain));
        let hooked =
            eval_behavioral_expr_with_derivative(&case.source, &derivative_context(&compiled));
        assert!(
            same_derivative(case.dialect, hooked, walked),
            "derivative {hooked:?} != {walked:?} toward lane {lane}: {}",
            describe()
        );
        let partial = if lane < nodes.len() {
            node_partials[lane]
        } else {
            branch_partials[lane - nodes.len()]
        };
        match (linearized.partials, walked) {
            (Partials::Abandoned, None) => {}
            (Partials::Computed, Some((_, derivative))) => {
                tally.wide += usize::from(derivative.regular().is_none());
                let expected = derivative.binary64();
                assert!(
                    same_in(case.dialect, partial, expected),
                    "partial {partial} != {expected} toward lane {lane}: {}",
                    describe()
                );
            }
            (partials, walked) => panic!(
                "{partials:?} where the evaluator gives {walked:?} toward lane {lane}: {}",
                describe()
            ),
        }
    }

    // Along a direction: unit rates, and random ones with zeros and rates
    // outside the ordinary doubles among them.
    if !plain.branch_map.is_empty() {
        return;
    }
    let kernel = compiled.kernel().expect("installed");
    for unit in [None, Some(rng.below(nodes.len().max(1)))] {
        let seeds: Vec<Derivative> = (0..nodes.len())
            .map(|index| match unit {
                Some(lane) => Derivative::from(f64::from(index == lane)),
                None if rng.chance(1, 4) => Derivative::from(0.0),
                None if rng.chance(1, 8) => {
                    let scale = Derivative::from([1.0e300, 1.0e-300][rng.below(2)]);
                    Derivative::from(rng.input()) * scale * scale
                }
                None => Derivative::from(rng.input()),
            })
            .collect();
        let derivative_context = |program| BehavioralDerivativeContext {
            program,
            node_values: &nodes,
            branch_values: &[],
            time,
            frequency,
            temperature,
            gmin,
            expression_dialect: case.dialect,
            logarithm_domain: case.domain,
            target: DerivativeTarget::NodeDirection(&seeds),
        };
        let walked =
            eval_behavioral_expr_with_derivative(&case.source, &derivative_context(&plain));
        let computed = kernel
            .derivative(&derivative_context(&compiled))
            .unwrap_or_else(|| panic!("declined along {seeds:?}: {}", describe()));
        assert!(
            same_derivative(case.dialect, computed, walked),
            "derivative {computed:?} != {walked:?} along {seeds:?}: {}",
            describe()
        );
        let outcome = match computed {
            Some((_, derivative)) if derivative.regular().is_none() => 2,
            computed => usize::from(computed.is_none()),
        };
        tally.directions[outcome] += 1;
    }
}

/// Arithmetic on opposite-sign NaNs can select either operand's sign.
/// Xyce exposes it on both values and partials, including on an SDT trial.
#[test]
fn xyce_kernel_nan_signs_match_the_evaluators_without_advancing_history() {
    let trees = [
        "v(a)+v(b)",
        "v(a)*v(b)",
        "v(a)*v(c)-v(b)*v(c)",
        "v(a)%2",
        "mod(v(a),2)",
        "v(c)-sin(v(a))",
        "sdt(rand(time))+(v(a)+v(b))",
    ]
    .map(|text| crate::expr::parse_expression_strict(text).unwrap());
    for case in cases(trees.into())
        .iter()
        .filter(|c| c.dialect == ExpressionDialect::Xyce)
    {
        let boundary = |v| normalize_expression_boundary(v, case.dialect).to_bits();
        for nan in [f64::NAN, -f64::NAN] {
            let nodes = [nan, -nan, 0.0];
            let nodes = &nodes[..case.plain.node_map.len()];
            let mut context =
                Context::transient(nodes, &[], 0.5).with_expression_dialect(case.dialect);
            if case.domain == LogarithmDomain::Ieee {
                context = context.with_ieee_logarithm();
            }
            let mut reference = Vm::new();
            let expected = reference.execute(&case.plain, &context);
            reference.accept_transient_step(context.time);
            let mut vm = Vm::new();
            assert_eq!(vm.execute(&case.compiled, &context), expected);
            let mut partials = vec![0.0; nodes.len()];
            let fused = vm
                .execute_linearized(&case.compiled, &context, &mut partials, &mut [])
                .unwrap();
            assert_eq!(fused.value, expected);
            vm.accept_transient_step(context.time);
            let count = case.plain.sdt_count;
            assert_eq!(
                vm.accepted_sdt_history(count),
                reference.accepted_sdt_history(count)
            );

            if count != 0 {
                continue;
            }
            assert_eq!(fused.partials, Partials::Computed);
            for (index, partial) in partials.into_iter().enumerate() {
                let evaluate = |program| {
                    eval_behavioral_expr_with_derivative(
                        &case.source,
                        &BehavioralDerivativeContext {
                            program,
                            node_values: nodes,
                            branch_values: &[],
                            time: context.time,
                            frequency: context.frequency,
                            temperature: context.temperature,
                            gmin: context.gmin,
                            expression_dialect: case.dialect,
                            logarithm_domain: case.domain,
                            target: DerivativeTarget::Node(index),
                        },
                    )
                    .unwrap()
                    .1
                    .binary64()
                };
                let wanted = boundary(evaluate(&case.plain));
                assert_eq!(boundary(partial), wanted);
                assert_eq!(boundary(evaluate(&case.compiled)), wanted);
            }
        }
    }
}

/// A NaN is published with the sign Xyce 7.10 gives it, on the evaluators
/// and on a kernel alike: a sum, a difference or a product of two is the
/// first operand's.
#[test]
fn a_nan_is_published_with_the_sign_xyce_gives_it() {
    let expected = [
        ("v(a)+v(b)", -1e50),
        ("v(b)+v(a)", 1e50),
        ("v(a)*v(b)", -1e50),
        ("v(b)*v(a)", 1e50),
        ("v(a)-v(b)", -1e50),
        ("v(b)-v(a)", 1e50),
        ("-(v(a)+v(b))", 1e50),
        ("v(b)*v(c)+v(a)*v(c)", 1e50),
        ("v(c)*(v(a)*v(b))", -1e50),
    ];
    let trees = expected.map(|(text, _)| crate::expr::parse_expression_strict(text).unwrap());
    let cases = cases(trees.into());
    for (index, case) in cases.iter().enumerate() {
        let (text, sign) = expected[index / (DIALECTS.len() * DOMAINS.len())];
        if case.dialect != ExpressionDialect::Xyce {
            continue;
        }
        let mut nodes = vec![0.0; case.plain.node_map.len()];
        for (name, place) in &case.plain.node_map {
            nodes[*place] = match name.to_ascii_lowercase().as_str() {
                "a" => -f64::NAN,
                "b" => f64::NAN,
                _ => 2.0,
            };
        }
        let mut context = Context::dc(&nodes, &[]).with_expression_dialect(case.dialect);
        if case.domain == LogarithmDomain::Ieee {
            context = context.with_ieee_logarithm();
        }
        for program in [&case.plain, &case.compiled] {
            assert_eq!(Vm::new().execute(program, &context), sign, "{text}");
        }
    }
}

#[test]
fn random_expressions_match_the_vm_and_the_derivative_evaluator_bit_for_bit() {
    let mut trees = Trees {
        rng: Rng(0x5eed_0fb5_0bce),
    };
    let expressions = (0..2500).map(|_| trees.tree(6)).collect::<Vec<_>>();
    let cases = cases(expressions);
    let mut rng = Rng(0x0dd_ba11);
    let mut tally = Tally::default();
    for case in &cases {
        for point in 0..100 {
            check_point(case, &mut rng, point % 6 == 5, &mut tally);
        }
    }
    let extended = super::instance::EXTENDED_CALLS.take();
    eprintln!("{tally:?}, {extended} calls of an extended kernel");
    assert!(tally.computed > tally.points / 4, "{tally:?}");
    assert!(tally.directions[0] > tally.points / 4, "{tally:?}");
    // Few results are outside the ordinary range, but a step on the way to
    // many of them is.
    assert!(
        tally.wide > 0 && extended > tally.points / 200,
        "{extended}"
    );
    assert!(tally.directions[2] > tally.points / 200, "{tally:?}");
    assert!(tally.bounded > tally.points / 4, "{tally:?}");
}

/// The rounding companion of a behavioural source gives the bound the VM's
/// own walk gives, bit for bit, in every instruction family that has a rule
/// and in those that have none, at the points the VM's walk is checked on.
#[test]
fn the_rounding_companion_matches_the_vm_walk_bit_for_bit() {
    let expressions = [
        "5e7*v(a)-2.5e7*(abs(v(a)+1.6)-abs(v(a)-1.6))",
        "v(a)/v(b) + v(a)%v(b) - v(a)**v(b) + pow(v(a), 3) + pwr(v(a), 0.5) + pwrs(v(a), 1.5)",
        "sqrt(v(a)) + exp(v(b)) + ln(v(a)) + log(v(a)) + log10(v(b)) + sin(v(a))*cos(v(b))",
        "tan(v(a)) + asin(v(b)/4) + acos(v(b)/4) + atan(v(a)) + atan2(v(a), v(b))",
        "sinh(v(a)) + cosh(v(b)) + tanh(v(a)) + asinh(v(b)) + acosh(v(a)+2) + atanh(v(b)/4)",
        "floor(v(a)) + ceil(v(b)) + round(v(a)) + int(v(b)) + sqr(v(a)) + sgn(v(b)) + sign(v(a), v(b))",
        "uramp(v(a)) + stp(v(b)) + u(v(a)) + u2(v(b)) + min(v(a), v(b), 0.3) + max(v(a), v(b))",
        "limit(v(a), -0.5, 0.5) + (v(a) > v(b) ? v(a)*2 : v(b)/3) + (v(a) <= 1 && v(b) != 0)",
        "table(v(a), -1, 0, 0, 1, 2, 3) + pwl(v(b), 0, 0, 1, 2) + sdt(v(a))",
        "rand(v(a)) + time + temper",
        "sdt(v(a)*v(b)) + 3*sdt(v(a))",
        "idtmod(v(a)*v(b), -2.5+temper, 0.7, v(b)) + idtmod(v(a), 0.1, -1)",
    ];
    let trees = expressions
        .iter()
        .map(|expression| {
            crate::expr::parse_expression_strict(expression)
                .unwrap_or_else(|error| panic!("parse `{expression}` failed: {error}"))
        })
        .collect();
    let history = [
        AcceptedSdtState {
            time: 2.5e-7,
            input: 0.75,
            integral: -3.0e-7,
            ..Default::default()
        },
        AcceptedSdtState {
            time: 5.0e-7,
            input: -1.5,
            integral: 1.0e-6,
            ..Default::default()
        },
    ];
    let mut bounded = 0;
    for case in cases(trees) {
        for &(a, b) in &[(0.124, -1.7), (1.25, 0.5), (-0.75, 2.5), (0.0, 3.0)] {
            let voltages = [a, b];
            let mut context =
                Context::transient(&voltages, &[], 1.0e-6).with_expression_dialect(case.dialect);
            if case.domain == LogarithmDomain::Ieee {
                context = context.with_ieee_logarithm();
            }
            let mut vm = Vm::new();
            vm.restore_sdt_history(&history[..case.plain.sdt_count]);
            let bound = vm.rounding_bound(&case.compiled, &context);
            let walked = vm.rounding_bound(&case.plain, &context);
            assert_eq!(
                bound.map(f64::to_bits),
                walked.map(f64::to_bits),
                "{:?} in {:?} {:?} at ({a}, {b}): companion {bound:?}, walk {walked:?}",
                case.source,
                case.dialect,
                case.domain
            );
            bounded += usize::from(bound.is_some());
        }
    }
    assert!(bounded > 0);
}

/// A time expression's derivatives from its kernel's compiled steps are the
/// bytecode walk's, bit for bit, failures included, at every order, in
/// either logarithm domain whatever the kernel's own: a step per
/// instruction, and the VM's value.
#[test]
fn time_derivative_steps_match_the_bytecode_walk_bit_for_bit() {
    let mut rng = Rng(0x7a3c_51e9_d04b_2f68);
    let trees = (0..300).map(|_| time_tree(&mut rng, 4)).collect();
    // The compiler reads an operand twice only in a program specialized to
    // its context; a third of the programs end by reading their value again.
    let reread = |index: usize, program: &mut CompiledExpr| match index % 3 {
        1 => program
            .instructions
            .extend([Instruction::Dup, Instruction::Mul]),
        2 => program
            .instructions
            .extend([Instruction::Dup, Instruction::Neg, Instruction::Atan2]),
        _ => {}
    };
    let mut tally = [0_usize; 2];
    let mut copies = 0;
    for case in cases_with(trees, reread) {
        if !TimeDerivatives::supports(&case.plain) {
            continue;
        }
        copies += usize::from(
            case.plain
                .instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::Dup)),
        );
        let kernel = case.compiled.kernel().expect("installed");
        for &time in &[0.0, 0.37, -1.3, 2.0e-6, 12.5] {
            for domain in DOMAINS {
                let mut context = Context::transient(&[], &[], time)
                    .with_expression_dialect(case.dialect)
                    .with_temperature(41.5)
                    .with_frequency(2.5e3)
                    .with_gmin(3.0e-11);
                if domain == LogarithmDomain::Ieee {
                    context = context.with_ieee_logarithm();
                }
                let mut steps = CountSteps::default();
                let (status, raw) = kernel
                    .time_jets(&case.compiled, &context, &mut steps)
                    .expect("the steps compile");
                let walked = Vm::new().execute_raw(&case.plain, &context);
                assert_eq!(status, 0.0);
                assert_eq!(steps.0, case.plain.instructions.len());
                assert!(
                    same(raw, walked),
                    "{:?} in {:?} at t={time} ({domain:?}): kernel {raw}, VM {walked}",
                    case.source,
                    case.dialect
                );
                for order in [0, 1, 3, 8] {
                    let derivatives = |program: &CompiledExpr| {
                        TimeDerivatives::new(program, order, 1 << 24, &NoAbort)
                            .and_then(|plan| plan.evaluate(&context, &NoAbort))
                            .map(|values| values.iter().map(|value| value.to_bits()).collect())
                            .map_err(|error| format!("{error:?}"))
                    };
                    let stepped: Result<Vec<u64>, String> = derivatives(&case.compiled);
                    let walked = derivatives(&case.plain);
                    assert_eq!(
                        stepped, walked,
                        "{:?} in {:?} at t={time} ({domain:?}), order {order}",
                        case.source, case.dialect
                    );
                    tally[usize::from(walked.is_err())] += 1;
                }
            }
        }
    }
    eprintln!(
        "time derivatives: {} computed, {} refused, {copies} programs reading an operand twice",
        tally[0], tally[1]
    );
    assert!(tally[0] > 0 && tally[1] > 0 && copies > 0);
}

/// A program an analysis specializes for itself gets a kernel for its value
/// on a host that compiles kernels, and it answers as the bytecode does; its
/// interval enclosures, from the compiled steps, are the walk's to the bit.
#[test]
fn analysis_programs_compile_and_enclose_as_the_walk_does() {
    super::install::register_analysis_kernels(1 << 26);
    let mut rng = Rng(0x2d6a_f190_4c3b_e875);
    let mut trees: Vec<Expr> = (0..300).map(|_| time_tree(&mut rng, 4)).collect();
    // A fold of `min` and `max` arguments, which the jet steps carry for
    // the enclosure alone.
    for _ in 0..40 {
        let count = 1 + rng.below(4);
        trees.push(Expr::Function {
            func: [Function::Min, Function::Max][rng.below(2)],
            args: (0..count).map(|_| time_tree(&mut rng, 3)).collect(),
        });
    }
    let intervals = [
        (0.0, 1.0e-6),
        (0.37, 0.38),
        (-1.3, -1.2),
        (2.0e-6, 3.0e-6),
        (12.5, 12.501),
        (0.0, 10.0),
        (0.999, 0.999),
    ];
    let bits = |bounds: Option<crate::expr::TimeBounds>| {
        bounds.map(|bounds| {
            [
                bounds.value.lower.to_bits(),
                bounds.value.upper.to_bits(),
                bounds.slope.lower.to_bits(),
                bounds.slope.upper.to_bits(),
                u64::from(bounds.continuous),
                u64::from(bounds.vm_monotone),
                bounds.interpolation_error(0.5).to_bits(),
                bounds.interpolation_error(1.0e-3).to_bits(),
            ]
        })
    };
    let mut enclosed = 0;
    for tree in &trees {
        for dialect in DIALECTS {
            for domain in DOMAINS {
                let mut context = Context::transient(&[], &[], 0.25)
                    .with_expression_dialect(dialect)
                    .with_temperature(41.5)
                    .with_frequency(2.5e3)
                    .with_gmin(3.0e-11);
                if domain == LogarithmDomain::Ieee {
                    context = context.with_ieee_logarithm();
                }
                let compiled = crate::expr::compile_time_expression(tree, &context);
                set_behavioral_kernels(false);
                let plain = crate::expr::compile_time_expression(tree, &context);
                set_behavioral_kernels(true);
                assert!(plain.kernel().is_none());
                if compiled.kernel().is_none() {
                    continue;
                }
                for time in [0.0, 0.37, -1.3, 2.0e-6, 12.5] {
                    let point = context.at_time(time);
                    assert_eq!(
                        Vm::new().execute_raw(&compiled, &point).to_bits(),
                        Vm::new().execute_raw(&plain, &point).to_bits(),
                        "{tree:?} in {dialect:?} ({domain:?}) at t={time}"
                    );
                }
                for stop in [1.0, 1.0e-3] {
                    let (Some(mut fast), Some(mut slow)) = (
                        crate::expr::TimeEnclosure::new(&compiled, stop),
                        crate::expr::TimeEnclosure::new(&plain, stop),
                    ) else {
                        continue;
                    };
                    for &(lower, upper) in &intervals {
                        let interval = crate::expr::TimeInterval { lower, upper };
                        let case = format!(
                            "{tree:?} in {dialect:?} ({domain:?}) over [{lower}, {upper}] to {stop}"
                        );
                        let walked = bits(slow.evaluate(interval, &context));
                        enclosed += usize::from(walked.is_some());
                        assert_eq!(bits(fast.evaluate(interval, &context)), walked, "{case}");
                        assert_eq!(
                            bits(fast.evaluate_centered(interval, &context)),
                            bits(slow.evaluate_centered(interval, &context)),
                            "centred: {case}"
                        );
                        for order in [1, 2] {
                            assert_eq!(
                                fast.regular_on(interval, &context, order, &NoAbort),
                                slow.regular_on(interval, &context, order, &NoAbort),
                                "regular to order {order}: {case}"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(enclosed > 1000, "{enclosed} enclosures");
}

/// The inline Taylor arithmetic gives the walk's derivatives to the bit, or
/// raises its flag and leaves them to the jet steps, which do; and it is the
/// path taken for most points, including every point of a periodic forcing
/// waveform.
#[test]
fn inline_time_derivatives_match_the_bytecode_walk_bit_for_bit() {
    let mut rng = Rng(0x51d2_8e07_c3a9_64fb);
    let mut trees: Vec<Expr> = (0..400).map(|_| time_tree(&mut rng, 4)).collect();
    let forcing = "0.51+0.15*sin(6283.185307179586*time+0.1)+0.2*cos(12566.370614359172*time)*sin(6283.185307179586*time+0.05)+0.05*tanh(sin(18849.55592153876*time))";
    trees.push(crate::expr::parse_expression_strict(forcing).unwrap());
    let forcing_tree = trees.last().cloned().unwrap();
    let mut tally = [0_usize; 3];
    for case in cases(trees) {
        if !TimeDerivatives::supports(&case.plain) {
            continue;
        }
        let kernel = case.compiled.kernel().expect("installed");
        for &time in &[0.0, -0.0, 0.37, -1.3, 2.0e-6, 12.5, 1.0e-4, 0.999] {
            for domain in DOMAINS {
                let mut context = Context::transient(&[], &[], time)
                    .with_expression_dialect(case.dialect)
                    .with_temperature(41.5)
                    .with_frequency(2.5e3)
                    .with_gmin(3.0e-11);
                if domain == LogarithmDomain::Ieee {
                    context = context.with_ieee_logarithm();
                }
                for order in [0, 1, 2, 3, 5, 8] {
                    let derivatives = |program: &CompiledExpr| {
                        TimeDerivatives::new(program, order, 1 << 24, &NoAbort)
                            .and_then(|plan| plan.evaluate(&context, &NoAbort))
                            .map(|values| values.iter().map(|value| value.to_bits()).collect())
                            .map_err(|error| format!("{error:?}"))
                    };
                    let compiled: Result<Vec<u64>, String> = derivatives(&case.compiled);
                    let walked = derivatives(&case.plain);
                    assert_eq!(
                        compiled, walked,
                        "{:?} in {:?} at t={time} ({domain:?}), order {order}",
                        case.source, case.dialect
                    );
                    let mut values = vec![0.0; order + 1];
                    let inline = kernel.time_taylor(&case.compiled, &context, &mut values);
                    let taken = matches!(inline, Some(Some(_)));
                    if *case.source == forcing_tree {
                        assert!(
                            taken,
                            "the forcing waveform at t={time} left the inline path"
                        );
                    }
                    tally[if taken {
                        0
                    } else if inline.is_some() {
                        1
                    } else {
                        2
                    }] += 1;
                }
            }
        }
    }
    eprintln!(
        "inline time derivatives: {} inline, {} off the ordinary path, {} without a kernel",
        tally[0], tally[1], tally[2]
    );
    assert!(tally[0] > tally[1] + tally[2]);
}

/// A time expression's inline derivatives compile on the first call in each
/// logarithm domain, once for every expression of the shape, and its jet
/// steps, which only an off-path point needs, not at all.
#[test]
fn time_derivative_steps_compile_once_per_domain() {
    let expressions = [
        "atan2(sinh(time*1.25), 2.5+cosh(time))*tanh(time-0.75)+pwr(time, 3.5)",
        "atan2(sinh(time*4.5), 0.5+cosh(time))*tanh(time-2.25)+pwr(time, 1.5)",
    ];
    let trees = expressions
        .iter()
        .map(|expression| crate::expr::parse_expression_strict(expression).unwrap())
        .collect();
    let cases = cases(trees)
        .into_iter()
        .filter(|case| case.dialect == ExpressionDialect::Ngspice)
        .collect::<Vec<_>>();
    let compiles = |entry, derivatives| {
        DOMAINS.map(|domain| {
            compiles_alone_to(
                &cases[0].compiled,
                ExpressionDialect::Ngspice,
                domain,
                entry,
                derivatives,
            )
        })
    };
    let (taylor, steps) = (Derivatives::Taylor(4), Derivatives::Ordinary);
    assert_eq!(compiles(Entry::Taylor, taylor), [0, 0]);
    for case in &cases {
        for domain in DOMAINS {
            let mut context = Context::transient(&[], &[], 0.25);
            if domain == LogarithmDomain::Ieee {
                context = context.with_ieee_logarithm();
            }
            let plan = TimeDerivatives::new(&case.compiled, 4, 1 << 20, &NoAbort).unwrap();
            plan.evaluate(&context, &NoAbort).unwrap();
        }
    }
    assert_eq!(compiles(Entry::Taylor, taylor), [1, 1]);
    assert_eq!(compiles(Entry::Jets, steps), [0, 0]);
}

/// A behavioural source's kernel compiles without its rounding companion:
/// the first rounding-bound call compiles it, once for all the workers that
/// ask at once, whether they share the source or each hold another of its
/// shape.
#[test]
fn the_rounding_companion_compiles_once_on_its_first_call() {
    // One shape: only the literals differ.
    let trees = [
        "v(a)*1.25+sin(v(b))*0.375-v(a)/(v(b)+2.5)",
        "v(a)*3.5+sin(v(b))*0.625-v(a)/(v(b)+4.75)",
    ]
    .iter()
    .map(|text| crate::expr::parse_expression_strict(text).expect("parses"))
    .collect();
    let cases = cases(trees);
    let (dialect, domain) = (cases[0].dialect, cases[0].domain);
    let [first, second] = [0, 1].map(|tree| {
        cases
            .iter()
            .filter(|case| case.dialect == dialect && case.domain == domain)
            .nth(tree)
            .expect("each tree in each dialect and domain")
    });
    let shape = |program: &CompiledExpr| {
        let lowered = lower(
            program,
            program.source().expect("its source tree"),
            dialect,
            domain,
            Entries::ROUNDING,
        )
        .expect("the companion lowers");
        let kernel = lowered.kernels[Entry::Rounding as usize]
            .as_ref()
            .expect("a companion");
        (kernel.shape().to_vec(), lowered.layout)
    };
    assert!(shape(&first.compiled) == shape(&second.compiled));
    assert_eq!(
        compiles_alone(&first.compiled, dialect, domain, Entry::Rounding),
        0,
        "the circuit's kernels compiled the companion"
    );

    let voltages = [0.3, 0.8];
    let mut context = Context::transient(&voltages, &[], 0.0).with_expression_dialect(dialect);
    if domain == LogarithmDomain::Ieee {
        context = context.with_ieee_logarithm();
    }
    let workers = 8;
    let start = std::sync::Barrier::new(workers);
    std::thread::scope(|scope| {
        for worker in 0..workers {
            let (case, start, context) = ([first, second][worker % 2], &start, &context);
            scope.spawn(move || {
                start.wait();
                let vm = Vm::new();
                let bound = vm.rounding_bound(&case.compiled, context);
                let walked = vm.rounding_bound(&case.plain, context);
                assert!(bound.is_some());
                assert_eq!(bound.map(f64::to_bits), walked.map(f64::to_bits));
            });
        }
    });
    assert_eq!(
        compiles_alone(&first.compiled, dialect, domain, Entry::Rounding),
        1
    );
}

/// A table of computed knots compiles whatever its size. One of more knots
/// than a call takes as operands reads them from the kernel's variables,
/// where the kernel stores each as it computes it; both agree with the
/// evaluators bit for bit.
#[test]
fn tables_of_many_computed_knots_match_the_evaluators_bit_for_bit() {
    let node = |name: &str| Expr::NodeVoltage(name.into());
    let binary = |op, left: Expr, right: Expr| Expr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    };
    // Ascending knots that move with v(b), every fifth a literal, and
    // values that alternate between literals and multiples of v(c).
    let table = |func, pairs: usize| {
        let step = 10.0 / pairs as f64;
        let mut args = vec![node("a")];
        for index in 0..pairs {
            let x = -5.0 + step * index as f64;
            args.push(if index % 5 == 0 {
                Expr::Const(x)
            } else {
                binary(
                    BinaryOp::Add,
                    Expr::Const(x),
                    binary(BinaryOp::Mul, Expr::Const(step * 1e-3), node("b")),
                )
            });
            args.push(if index % 2 == 0 {
                Expr::Const(index as f64 * 0.25)
            } else {
                binary(BinaryOp::Mul, Expr::Const(index as f64), node("c"))
            });
        }
        Expr::Function { func, args }
    };
    let trees = vec![
        table(Function::Table, 7),
        table(Function::Pwl, 8),
        table(Function::Table, 10_000),
        table(Function::Pwl, 10_000),
    ];
    // Seven pairs fit the operands; eight and more read the variables.
    for (tree, wide) in trees.iter().zip([false, true, true, true]) {
        let tree = Arc::new(tree.clone());
        let program = compile_shared(&tree);
        let lowered = super::lower::lower(
            &program,
            &tree,
            ExpressionDialect::Ngspice,
            LogarithmDomain::Ieee,
            Entries::SOURCE.with(Entries::DIRECTION),
        )
        .expect("lowers");
        assert_eq!(lowered.layout.scratch != [0; Entry::ALL.len()], wide);
    }
    let cases = cases(trees);
    let mut rng = Rng(0x007a_b1e5);
    let mut tally = Tally::default();
    for case in &cases {
        for point in 0..12 {
            check_point(case, &mut rng, point % 6 == 5, &mut tally);
        }
    }
    eprintln!("{tally:?}");
    assert!(tally.computed > tally.points / 2, "{tally:?}");
}

/// ngspice's smoothed pwl and core laws compile through the lookup helper
/// the evaluators call, so their kernels agree bit for bit across lines,
/// corners and the midpoints between overlapping corners.
#[test]
fn smoothed_lookups_match_the_evaluators_bit_for_bit() {
    let node = |name: &str| Expr::NodeVoltage(name.into());
    let binary = |op, left: Expr, right: Expr| Expr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    };
    let pwl = [(0.0, 0.0), (1.0, 1.0), (2.0, 1.5), (4.0, 0.5)];
    let core = [(-1000.0, -1.5), (-100.0, -1.2), (100.0, 1.2), (1000.0, 1.5)];
    let smoothed_pwl = |points: &[(f64, f64)], domain, fraction, limit| {
        LookupTable::smoothed_pwl(points, domain, fraction, limit)
            .expect("the table builds")
            .table
    };
    // Each table with the scale that spreads the inputs over it.
    let tables = [
        (smoothed_pwl(&pwl, 0.1, true, false), 1.5),
        (smoothed_pwl(&pwl, 0.1, true, true), 1.5),
        (smoothed_pwl(&pwl, 0.2, false, true), 1.5),
        (
            smoothed_pwl(&[(0.0, 0.0), (1.0, 1.0), (1.15, 0.0)], 0.1, false, true),
            0.4,
        ),
        (
            LookupTable::smoothed_core(&core, 0.1, true).expect("builds"),
            400.0,
        ),
        (
            LookupTable::smoothed_core(&core, 0.5, false).expect("builds"),
            400.0,
        ),
    ];
    let trees = tables
        .into_iter()
        .flat_map(|(table, scale)| {
            let input = binary(
                BinaryOp::Add,
                binary(BinaryOp::Mul, node("a"), Expr::Const(scale)),
                binary(BinaryOp::Mul, node("b"), Expr::Const(scale * 1e-3)),
            );
            let lookup = Expr::LookupTable {
                input: Box::new(input),
                table,
            };
            let outer = binary(BinaryOp::Mul, lookup.clone(), node("c"));
            [lookup, outer]
        })
        .collect::<Vec<_>>();
    let cases = cases(trees);
    let mut rng = Rng(0x5300_7400);
    let mut tally = Tally::default();
    for case in &cases {
        for point in 0..300 {
            check_point(case, &mut rng, point % 6 == 5, &mut tally);
        }
    }
    eprintln!("{tally:?}");
    assert!(tally.computed > tally.points / 2, "{tally:?}");
}

/// Whether `expr` reads a source waveform, whose derivative over time no
/// physical event solve takes.
fn reads_a_waveform(expr: &Expr) -> bool {
    match expr {
        Expr::Function { func, args } => {
            matches!(
                func,
                Function::SpicePulse
                    | Function::SpiceSin
                    | Function::SpiceExp
                    | Function::SpiceSffm
            ) || args.iter().any(reads_a_waveform)
        }
        Expr::Binary { left, right, .. } => reads_a_waveform(left) || reads_a_waveform(right),
        Expr::Unary { operand, .. } => reads_a_waveform(operand),
        Expr::LookupTable { input, .. } => reads_a_waveform(input),
        _ => false,
    }
}

/// The derivatives toward each event target as the kernel must reproduce
/// them.
fn same_physical(
    dialect: ExpressionDialect,
    a: &[Option<Derivative>],
    b: &[Option<Derivative>],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|pair| match pair {
            (None, None) => true,
            (Some(a), Some(b)) => same_parts(dialect, *a, *b),
            _ => false,
        })
}

#[derive(Default, Debug)]
struct PhysicalTally {
    points: usize,
    /// Derivatives computed, and abandoned, toward one target.
    computed: usize,
    abandoned: usize,
    /// Derivatives outside the ordinary doubles.
    wide: usize,
}

/// Hold `case`'s physical kernel to the derivative evaluator, target by
/// target, at one random point.
fn check_physical_point(case: &Case, rng: &mut Rng, tally: &mut PhysicalTally) {
    let nodes: Vec<f64> = (0..case.plain.node_map.len())
        .map(|_| rng.input())
        .collect();
    let branches: Vec<f64> = (0..case.plain.branch_map.len())
        .map(|_| rng.input())
        .collect();
    // Time tied with an input, or at zero, is where its own rules decide.
    let time = match rng.below(4) {
        0 => 0.0,
        1 => nodes.first().copied().unwrap_or(1.0),
        2 => rng.input(),
        _ => rng.unit() * 1e-3,
    };
    let (temperature, gmin) = (rng.value(), rng.value());
    let context = |program, target| BehavioralDerivativeContext {
        program,
        node_values: &nodes,
        branch_values: &branches,
        time,
        frequency: 0.0,
        temperature,
        gmin,
        expression_dialect: case.dialect,
        logarithm_domain: case.domain,
        target,
    };
    let expected = (0..nodes.len())
        .map(DerivativeTarget::PhysicalNode)
        .chain((0..branches.len()).map(DerivativeTarget::PhysicalBranch))
        .chain([DerivativeTarget::Time])
        .map(|target| {
            eval_behavioral_expr_with_derivative(&case.source, &context(&case.plain, target))
                .map(|(_, derivative)| derivative)
        })
        .collect::<Vec<_>>();
    let describe = || {
        format!(
            "{:?} {:?} {:?} at nodes {nodes:?} branches {branches:?} time {time:e} \
             temperature {temperature:e} gmin {gmin:e}",
            case.source, case.dialect, case.domain
        )
    };
    let kernel = case.compiled.kernel().expect("installed");
    let mut derivatives = vec![None; expected.len()];
    tally.points += 1;
    kernel
        .physical(
            &context(&case.compiled, DerivativeTarget::Time),
            &mut derivatives,
        )
        .unwrap_or_else(|| panic!("the physical kernel declined: {}", describe()));
    assert!(
        same_physical(case.dialect, &derivatives, &expected),
        "kernel {derivatives:?} != evaluator {expected:?}: {}",
        describe()
    );
    let wide = |derivative: &Derivative| derivative.regular().is_none();
    tally.computed += derivatives.iter().flatten().count();
    tally.abandoned += derivatives.iter().filter(|d| d.is_none()).count();
    tally.wide += derivatives.iter().flatten().filter(|d| wide(d)).count();
    // What the event solve calls gives the same, kernel or evaluator.
    let mut derivatives = vec![None; expected.len()];
    physical_event_derivatives(
        &case.source,
        &context(&case.compiled, DerivativeTarget::Time),
        &mut derivatives,
    );
    assert!(
        same_physical(case.dialect, &derivatives, &expected),
        "event derivatives {derivatives:?} != evaluator {expected:?}: {}",
        describe()
    );
}

/// A physical event solve's derivatives, toward every input as an event
/// coordinate and toward time, come from a kernel the first call compiles,
/// which agrees with the derivative evaluator target by target, bit for bit,
/// abandonment included: the power of a varying base, and time's own rules
/// at ties and kinks, among them.
#[test]
fn physical_event_derivatives_match_the_evaluator_bit_for_bit() {
    let mut trees = Trees {
        rng: Rng(0x0e7e_47d0),
    };
    let mut expressions = (0..1500)
        .map(|_| trees.tree(5))
        .filter(|tree| !reads_a_waveform(tree))
        .collect::<Vec<_>>();
    for text in [
        "v(a)**3*0.5+exp(v(b)*0.1)-time**2",
        "sin(v(a)*time)+cosh(v(b))/4+asinh(i(v1))",
        "(v(a)+time)**2-0.05*v(b)**2",
        "atan(v(a)-v(b))*sqr(time)+sinh(-v(a))*i(v2)**2",
        "v(a)**v(b)+v(a)**(v(b)*v(c))",
        "v(a)**0+(time-v(a))**1.5",
        "abs(v(a))+abs(time-v(a))+uramp(v(b))+uramp(time-v(a))",
        "min(v(a),v(b),time)+max(v(a)*2,v(b),time)",
        "if(v(a)-v(b),v(a)*time,v(b))+if(time-v(a),1,ln(v(b)))+if(v(a)>v(b),1,2)",
        "(v(a)<v(b))+(time>=v(a))+(v(a)>v(a)*1)+(time<=time)",
        // Slopes that leave the ordinary doubles, some to come back.
        "(v(a)*1e200)*(1e200*v(b))*1e-300",
        "(v(a)*1e-200)*(1e-200*time)*1e300",
        "exp(v(a)*400)*exp(v(b)*400)*time",
        "v(a)**3*1e300*(1e300*time)",
        "(v(a)-v(b))*1e250*(1e250*i(v1))+time",
    ] {
        expressions.push(crate::expr::parse_expression_strict(text).expect("parses"));
    }
    let cases = cases(expressions);
    let mut rng = Rng(0x0e7e_47d1);
    let mut tally = PhysicalTally::default();
    for case in &cases {
        assert!(
            super::install::compile_physical(&case.compiled, case.dialect, case.domain, usize::MAX)
                .is_some(),
            "no physical kernel for {:?}",
            case.source
        );
        for _ in 0..40 {
            check_physical_point(case, &mut rng, &mut tally);
        }
    }
    let extended = super::instance::EXTENDED_CALLS.take();
    eprintln!("{tally:?}, {extended} calls of an extended kernel");
    assert!(
        tally.wide > 0 && extended > tally.points / 200,
        "{extended}"
    );
    assert!(tally.computed > tally.abandoned / 4, "{tally:?}");
}

/// An expression keeps its kernel between analyses, and only that
/// expression: a literal's sign and `smallsig()`'s value tell two apart.
#[test]
fn an_expression_binds_its_kernel_once() {
    let kernel = |text: &str, small_signal: bool, cache_bytes: usize| {
        let tree = crate::expr::parse_expression_strict(text).expect("parses");
        let mut program = compile_shared(&Arc::new(tree));
        if small_signal {
            program.enter_small_signal_analysis();
        }
        super::install::compile_jets(
            &program,
            ExpressionDialect::Ngspice,
            LogarithmDomain::Guarded,
            cache_bytes,
        )
        .expect("the steps compile")
    };
    let keep = 1 << 24;
    let text = "3.25e-7*sin(time*1.75e8)+smallsig()";
    let first = kernel(text, false, keep);
    assert!(Arc::ptr_eq(&first, &kernel(text, false, keep)));
    for (other, small_signal) in [
        ("3.25e-7*sin(time*1.75e8)+smallsig()", true),
        ("3.5e-7*sin(time*1.75e8)+smallsig()", false),
        ("3.25e-7*cos(time*1.75e8)+smallsig()", false),
    ] {
        assert!(!Arc::ptr_eq(&first, &kernel(other, small_signal, keep)));
    }
    let signed = |zero: f64| {
        let tree = Expr::Binary {
            op: BinaryOp::Mul,
            left: Box::new(Expr::Const(zero)),
            right: Box::new(Expr::Time),
        };
        super::install::compile_jets(
            &compile_shared(&Arc::new(tree)),
            ExpressionDialect::Ngspice,
            LogarithmDomain::Guarded,
            keep,
        )
        .expect("the steps compile")
    };
    assert!(Arc::ptr_eq(&signed(-0.0), &signed(-0.0)));
    assert!(!Arc::ptr_eq(&signed(0.0), &signed(-0.0)));
    assert!(
        !Arc::ptr_eq(&kernel(text, false, 0), &kernel(text, false, 0)),
        "a cache budget of nothing keeps nothing"
    );
    let mut kept: Vec<Arc<super::instance::InstalledKernel>> = Vec::new();
    for dialect in DIALECTS {
        for domain in DOMAINS {
            let tree = crate::expr::parse_expression_strict(text).expect("parses");
            let program = compile_shared(&Arc::new(tree));
            let jets = super::install::compile_jets(&program, dialect, domain, keep);
            kept.push(jets.expect("the steps compile"));
            for order in [2, 3] {
                let taylor = super::install::compile_taylor(&program, dialect, domain, order, keep);
                kept.push(taylor.expect("the derivatives compile"));
            }
        }
    }
    for (index, kernel) in kept.iter().enumerate() {
        assert!(
            kept[..index]
                .iter()
                .all(|other| !Arc::ptr_eq(kernel, other))
        );
    }
}

/// A deck run again with another parameter, temperature, `gmin` or dialect,
/// the kernels of the runs before it still kept, answers as it does on the
/// interpreter, bit for bit.
#[test]
fn a_kept_kernel_never_answers_for_another_parameter_temperature_or_option() {
    let run = |(level, celsius, gmin, dialect): (f64, f64, f64, ExpressionDialect)| {
        let deck = format!(
            "line with loads of time
.param level={level}
.temp {celsius}
.options gmin={gmin}
V1 s 0 PWL(0 0 1n 1 4n 1 5n 0.5)
R1 s near 50
T1 near 0 far 0 Z0=50 TD=2n
R2 far 0 1k
BT t 0 V={{level*sin(2*pi*1.1e8*time)+temper*1e-3*cos(time*1e8)+gmin*1e9*time*1e8+0.1*log(2+time*1e8)}}
RT t m 101
CT m 0 C={{1p*(1+level*sin(2*pi*1e8*time)+temper*1e-3)}}
RM m far 10k
.end
"
        );
        let mut netlist = crate::netlist::Netlist::parse(&deck).expect("deck parses");
        netlist.params.set_expression_dialect(dialect);
        let result = crate::engine::Engine::default()
            .run_tran(&netlist, 12e-9, 0.1e-9)
            .expect("transient runs");
        let mut waves = vec![result.time.clone()];
        waves.extend(result.voltages.iter().cloned());
        waves.extend(result.branch_currents.iter().cloned());
        bits(&waves)
    };
    let [ngspice, xyce] = DIALECTS;
    let first = (0.3, 27.0, 1e-12, ngspice);
    let runs = [
        first,
        (0.35, 27.0, 1e-12, ngspice),
        (0.3, 85.0, 1e-12, ngspice),
        (0.3, 27.0, 1e-10, ngspice),
        (0.3, 27.0, 1e-12, xyce),
        first,
    ];
    let (compiled, interpreted, installed) = with_and_without_kernels(|| runs.map(&run).to_vec());
    assert!(
        installed.contains(&("Time derivative", Entries::only(Entry::Jets))),
        "{installed:?}"
    );
    for (index, (compiled, interpreted)) in compiled.iter().zip(&interpreted).enumerate() {
        assert_eq!(compiled, interpreted, "{:?}", runs[index]);
    }
    for index in 1..runs.len() - 1 {
        assert_ne!(interpreted[index], interpreted[0], "{:?}", runs[index]);
    }
    assert_eq!(compiled[0], compiled[runs.len() - 1]);
}

/// Programs the compiler never emits, run through the bytecode lowering:
/// instructions short of operands, counts out of range, and stray values.
#[test]
fn malformed_bytecode_matches_the_vm() {
    let mut rng = Rng(0xbad_c0de);
    let source = Arc::new(Expr::Const(0.0));
    let mut programs = Vec::new();
    for _ in 0..3000 {
        let mut program = compile_shared(&source);
        program.sdt_count = 2;
        program.instructions = (0..1 + rng.below(12))
            .map(|_| random_instruction(&mut rng))
            .collect();
        programs.push(program);
    }
    let plain = programs.clone();
    let mut compiled = programs
        .into_iter()
        .map(|program| (Arc::new(program), DIALECTS[rng.below(2)]))
        .collect::<Vec<_>>();
    let sites = compiled
        .iter_mut()
        .map(|(program, dialect)| Site {
            owner: "Behavioural source",
            name: "b1",
            program: program.into(),
            dialect: *dialect,
            domain: LogarithmDomain::Ieee,
            entries: Entries::SOURCE,
        })
        .collect();
    install(sites, usize::MAX, 1).expect("malformed bytecode compiles");
    let nodes = [0.25, -1.5, 3.0];
    let branches = [1e-3, -2.0];
    for ((program, dialect), plain) in compiled.iter().zip(&plain) {
        for _ in 0..4 {
            let time = [0.0, 1e-4, rng.value()][rng.below(3)];
            let context = Context::transient(&nodes, &branches, time)
                .with_temperature(rng.value())
                .with_expression_dialect(*dialect)
                .with_ieee_logarithm();
            let history = [AcceptedSdtState {
                time: 5e-5,
                input: rng.value(),
                integral: rng.value(),
                ..Default::default()
            }; 2];
            let mut reference = Vm::new();
            reference.restore_sdt_history(&history);
            let expected = reference.execute_raw(plain, &context);
            reference.accept_transient_step(time);
            let mut vm = Vm::new();
            vm.restore_sdt_history(&history);
            let actual = vm.execute_raw(program, &context);
            vm.accept_transient_step(time);
            assert!(
                same(actual, expected),
                "{actual} != {expected} for {:?}",
                plain.instructions
            );
            assert!(
                same_history(
                    &vm.accepted_sdt_history(2),
                    &reference.accepted_sdt_history(2)
                ),
                "sdt state differs for {:?}",
                plain.instructions
            );
        }
    }
}

fn random_instruction(rng: &mut Rng) -> Instruction {
    use Instruction as I;
    let simple = [
        I::PushTime,
        I::Dup,
        I::PushFreq,
        I::PushTemperature,
        I::PushThermalVoltage,
        I::PushGmin,
        I::Add,
        I::Sub,
        I::Mul,
        I::Div,
        I::Pow,
        I::FunctionPow,
        I::Lt,
        I::Eq,
        I::And,
        I::Or,
        I::Neg,
        I::Not,
        I::Abs,
        I::Sqrt,
        I::Log,
        I::Tanh,
        I::Atanh,
        I::Atan2,
        I::Round,
        I::Sign,
        I::HspiceSign,
        I::Uramp,
        I::Ustep,
        I::U2,
        I::Pwr,
        I::Pwrs,
        I::Mod,
        I::Wrap,
        I::IfElse,
    ];
    match rng.below(12) {
        0..=2 => I::PushConst(rng.value()),
        3 => [I::LoadVoltage(rng.below(3)), I::LoadCurrent(rng.below(2))][rng.below(2)].clone(),
        4 => [I::Min(rng.below(4)), I::Max(rng.below(4))][rng.below(2)].clone(),
        5 => I::Limit(rng.below(5)),
        6 => [I::Table(rng.below(7)), I::Pwl(rng.below(7))][rng.below(2)].clone(),
        7 => I::SeededRandom(
            [Function::Rand, Function::Random, Function::White][rng.below(3)],
            rng.below(4),
        ),
        8 => [I::Sdt(rng.below(2)), I::LookupTable(rng.below(2))][rng.below(2)].clone(),
        9 => [
            I::SpicePulse(rng.below(10)),
            I::SpiceSin(rng.below(10)),
            I::SpiceExp(rng.below(10)),
            I::SpiceSffm(rng.below(10)),
        ][rng.below(4)]
        .clone(),
        _ => simple[rng.below(simple.len())].clone(),
    }
}

/// The kernel install refuses what it cannot compile rather than leave the
/// interpreter in its place; no expression the parser builds reaches this.
#[test]
fn an_expression_without_a_kernel_is_refused_by_name() {
    let mut without_source = Arc::new(compile(&Expr::Const(1.0)));
    let refused = install(
        vec![Site {
            owner: "Behavioural source",
            name: "b_no_tree",
            program: (&mut without_source).into(),
            dialect: ExpressionDialect::Ngspice,
            domain: LogarithmDomain::Ieee,
            entries: Entries::SOURCE,
        }],
        usize::MAX,
        1,
    )
    .expect_err("a program without its source tree has nothing to lower");
    assert!(matches!(refused, Refusal::Site(_, name, _) if name == "b_no_tree"));

    let source = Arc::new(Expr::Const(0.0));
    let mut program = compile_shared(&source);
    program.instructions = vec![Instruction::PushTime, Instruction::Sdt(0)];
    let mut program = Arc::new(program);
    let refused = install(
        vec![Site {
            owner: "Behavioural source",
            name: "b_sdt",
            program: (&mut program).into(),
            dialect: ExpressionDialect::Ngspice,
            domain: LogarithmDomain::Ieee,
            entries: Entries::SOURCE,
        }],
        usize::MAX,
        1,
    )
    .expect_err("an sdt occurrence without integral state has no compiled form");
    assert!(matches!(refused, Refusal::Site(_, name, _) if name == "b_sdt"));
}

/// Expressions that differ only in their literals lower to one shape, and
/// keep their literals apart.
#[test]
fn expressions_differing_only_in_literals_share_a_shape() {
    let lowered = ["v(a)*2.5+exp(v(b)/0.026)", "v(a)*3.5+exp(v(b)/0.025)"].map(|text| {
        let source = Arc::new(crate::expr::parse_expression_strict(text).expect("parses"));
        let program = compile_shared(&source);
        super::lower::lower(
            &program,
            &source,
            ExpressionDialect::Ngspice,
            LogarithmDomain::Ieee,
            Entries::SOURCE,
        )
        .expect("lowers")
    });
    for entry in [Entry::Value, Entry::Linearize] {
        let shape = |lowered: &super::lower::Lowered| {
            lowered.kernels[entry as usize]
                .as_ref()
                .expect("lowered")
                .shape()
                .to_vec()
        };
        assert_eq!(shape(&lowered[0]), shape(&lowered[1]));
    }
    assert_ne!(lowered[0].pool, lowered[1].pool);
}

/// Whole decks give the same output, bit for bit, with every behavioural
/// source on its kernel and with every one on the interpreter.
#[test]
fn decks_answer_identically_with_and_without_kernels() {
    let deck = "compiled behavioural sources
V1 in 0 SIN(0 2 1k)
R1 in a 1k
C1 a 0 1u
B1 b 0 V=tanh(v(a)*3)+limit(v(in),-1,1)*0.2+table(v(a),-1,-0.5,0,0,1,0.5)
R2 b 0 1k
B2 a 0 I=1m*(exp(min(v(a)/0.05,40))-1)*1e-9+if(v(in)>0, pwr(v(in),1.5), -sqrt(abs(v(in))))*1e-4
B3 c 0 V=sdt(v(in))*1e3+atan2(v(b),v(a)+1e-3)+uramp(v(in)-0.5)
R3 c 0 1k
B4 d 0 V=pwl(time,0,0,1m,1,2m,0)+i(V1)*10+log(1+abs(v(b)))
R4 d 0 1k
.tran 10u 3m
.end
";
    for dialect in DIALECTS {
        let mut netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
        netlist.params.set_expression_dialect(dialect);
        let run = |enabled: bool| {
            set_behavioral_kernels(enabled);
            let result = crate::engine::Engine::default().run_tran(&netlist, 3e-3, 10e-6);
            set_behavioral_kernels(true);
            result.expect("transient runs")
        };
        let compiled = run(true);
        let interpreted = run(false);
        assert_eq!(compiled.time.len(), interpreted.time.len(), "{dialect:?}");
        let bits = |values: &[Vec<f64>]| {
            values
                .iter()
                .map(|wave| wave.iter().map(|v| v.to_bits()).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            compiled
                .time
                .iter()
                .map(|t| t.to_bits())
                .collect::<Vec<_>>(),
            interpreted
                .time
                .iter()
                .map(|t| t.to_bits())
                .collect::<Vec<_>>(),
            "{dialect:?}"
        );
        assert_eq!(
            bits(&compiled.voltages),
            bits(&interpreted.voltages),
            "{dialect:?}"
        );
        assert_eq!(
            bits(&compiled.branch_currents),
            bits(&interpreted.branch_currents),
            "{dialect:?}"
        );
    }
}

/// Run `run` with every behavioural kernel and with none, and return both
/// results with the owners and entries the first run installed kernels for.
fn with_and_without_kernels<R>(run: impl Fn() -> R) -> (R, R, Vec<(&'static str, Entries)>) {
    super::install::take_installed();
    set_behavioral_kernels(true);
    let compiled = run();
    let installed = super::install::take_installed();
    set_behavioral_kernels(false);
    let interpreted = run();
    set_behavioral_kernels(true);
    (compiled, interpreted, installed)
}

/// A divider whose `4k7` stands in a value, a braced expression, a source's
/// expression and a subcircuit reads 4.7k in an LTspice deck, and 4k in one
/// of no named program: 10 V over 4.7k and 5.3k leaves 5.3 V.
#[test]
fn digits_after_a_scale_letter_solve_as_ltspice_solves_them() {
    let deck = "t\n.options rspice_source=ltspice\nV1 in 0 10\nR1 in a 4k7\nR2 a 0 5K3\n\
                R3 in b {1*4k7}\nR4 b 0 {5k3}\nB1 c 0 V=V(a)*4k7/4700\nR5 c 0 1k\n\
                X1 in d S\nR6 d 0 5300\n.subckt S p q\nR1 p q {2*k}\n.param k={4k7/2}\n.ends\n\
                .end\n";
    let netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
    let op = crate::engine::Engine::default()
        .run_dc_op(&netlist)
        .expect("bias solves");
    for node in ["a", "b", "c", "d"] {
        let index = op
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("no node {node}"));
        let voltage = op.node_voltages[index];
        assert!((voltage - 5.3).abs() < 1e-6, "V({node}) = {voltage}");
    }
}

/// At 250 mV Xyce sees a true XOR operand and LTspice sees a false
/// one. Neither XOR contributes a small-signal slope. Squaring contributes
/// twice the bias, including in LTspice E VALUE, which reads caret as power.
#[test]
fn dialect_operators_match_in_dc_and_ac_with_and_without_kernels() {
    use crate::config::SpiceDialect;
    use crate::netlist::{Netlist, NetlistParseOptions};
    let square = (0.0625, 0.5);
    let low = (0.0, 0.0);
    let high = (1.0, 0.0);
    for (source, dialect, caret, controlled, pwr) in [
        (
            "",
            Some(SpiceDialect::Ngspice),
            square,
            square,
            (-0.0625, -0.5),
        ),
        ("", Some(SpiceDialect::Xyce), low, low, square),
        (".options rspice_source=ltspice", None, high, square, square),
    ] {
        let deck = format!(
            "dialect operators
{source}
Vin in 0 0.25 AC 1
Bcaret logic 0 V={{V(in)^2}}
Evalue controlled 0 VALUE={{V(in)^2}}
Bsquare square 0 V={{V(in)**2}}
Bmagnitude magnitude 0 V={{pwr(-V(in),2)}}
R1 logic 0 1k
R2 controlled 0 1k
R3 square 0 1k
R4 magnitude 0 1k
.end
"
        );
        let netlist = Netlist::parse_with_options(
            &deck,
            NetlistParseOptions {
                spice_dialect: dialect,
                expression_dialect: if dialect == Some(SpiceDialect::Xyce) {
                    ExpressionDialect::Xyce
                } else {
                    ExpressionDialect::Ngspice
                },
                ..Default::default()
            },
        )
        .expect("deck parses");
        let (compiled, interpreted, installed) = with_and_without_kernels(|| {
            let engine = crate::engine::Engine::default();
            let op = engine.run_dc_op(&netlist).expect("bias solves");
            let ac = engine.run_ac(&netlist, &[1e3]).expect("AC solves");
            (op, ac)
        });
        assert!(
            installed.contains(&("Behavioural source", Entries::BEHAVIORAL_SOURCE)),
            "no source kernel installed: {installed:?}"
        );
        for (node, (bias, gain)) in [
            ("logic", caret),
            ("controlled", controlled),
            ("square", square),
            ("magnitude", pwr),
        ] {
            let position = |names: &[String]| {
                names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(node))
                    .unwrap_or_else(|| panic!("node {node} missing"))
            };
            let read = |op: &crate::solver::SimulationResult,
                        ac: &crate::analysis::ac::AcResult| {
                let dc = op.node_voltages[position(&op.node_names)];
                let v = ac.voltages[position(&ac.node_names)];
                assert!(
                    (dc - bias).abs() < 1e-12 && (v.re - gain).abs() < 1e-12 && v.im.abs() < 1e-12,
                    "{source} {dialect:?} {node}: dc={dc}, ac={v}, expected {bias} and {gain}"
                );
                [dc.to_bits(), v.re.to_bits(), v.im.to_bits()]
            };
            assert_eq!(
                read(&compiled.0, &compiled.1[0]),
                read(&interpreted.0, &interpreted.1[0]),
                "{source} {dialect:?} {node}",
            );
        }
    }
}

/// Every bit of `values`.
fn bits(values: &[Vec<f64>]) -> Vec<Vec<u64>> {
    values
        .iter()
        .map(|wave| wave.iter().map(|v| v.to_bits()).collect())
        .collect()
}

/// A transient deck of capacitances that read the solution, an expression
/// switch, a state machine and integrals in sources and capacitances gives
/// the same output, bit for bit, on its kernels and on the interpreter, and
/// every one of them gets its kernels.
#[test]
fn capacitors_switches_machines_and_integrals_answer_identically_with_and_without_kernels() {
    let deck = "compiled capacitors, switches, machines and integrals
V1 in 0 SIN(0 2 1k)
R1 in a 1k
C1 a 0 C={1u*(1+0.5*tanh(v(b)))}
B1 b 0 V=sdt(v(in))*1e3+0.2*v(a)
R2 b 0 1k
C2 b c C={1n*(1+abs(sdt(v(a)))*1e2)}
R3 c 0 10k
SW1 in d SW OFF CONTROL={v(a)*2+i(V1)*1e3}
.MODEL SW SWITCH (ON=1 ONH=0.6 OFF=0 OFFH=0.3 RON=10 ROFF=1e6)
R4 d 0 1k
R5 e 0 1k
.mach 1u
.rule * S1 V(a) > .5
.rule S1 S0 V(a) < -.5
.state S0 0
.state S1 1
.output (e) state*2+V(b)
.endmach
.tran 10u 3m
.end
";
    let netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        crate::engine::Engine::default()
            .run_tran(&netlist, 3e-3, 10e-6)
            .expect("transient runs")
    });
    for (owner, entries) in [
        ("Behavioural source", Entries::BEHAVIORAL_SOURCE),
        ("Behavioural source", Entries::DIRECTION),
        ("Capacitor", Entries::SOURCE),
        ("Capacitor", Entries::DIRECTION),
        ("Switch", Entries::SOURCE),
        ("State machine", Entries::VALUE),
    ] {
        assert!(
            installed.contains(&(owner, entries)),
            "{owner} {entries:?} in {installed:?}"
        );
    }
    assert_eq!(
        bits(std::slice::from_ref(&compiled.time)),
        bits(std::slice::from_ref(&interpreted.time))
    );
    assert_eq!(bits(&compiled.voltages), bits(&interpreted.voltages));
    assert_eq!(
        bits(&compiled.branch_currents),
        bits(&interpreted.branch_currents)
    );
}

/// A transmission line's physical events differentiate the smooth
/// behavioural sources around it through the physical kernel each source
/// compiles at its first event, and the run gives the same output.
#[test]
fn physical_events_answer_identically_with_and_without_kernels() {
    let deck = "line with behavioural loads
V1 s 0 PWL(0 0 1n 1 4n 1 5n 0.5)
R1 s near 50
T1 near 0 far 0 Z0=50 TD=2n
B1 far 0 I={1m*v(far)+0.2m*v(far)**3}
R2 far 0 1k
B2 x 0 V={(v(far)+time*1e8)**2*0.1-sinh(v(near))*0.01}
R3 x 0 1k
.tran 0.1n 20n
.end
";
    let netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        crate::engine::Engine::default()
            .run_tran(&netlist, 20e-9, 0.1e-9)
            .expect("transient runs")
    });
    assert!(
        installed.contains(&("Physical event", Entries::only(Entry::Physical))),
        "{installed:?}"
    );
    assert_eq!(
        bits(std::slice::from_ref(&compiled.time)),
        bits(std::slice::from_ref(&interpreted.time))
    );
    assert_eq!(bits(&compiled.voltages), bits(&interpreted.voltages));
    assert_eq!(
        bits(&compiled.branch_currents),
        bits(&interpreted.branch_currents)
    );
}

/// Physical events that sample behavioural sources and a capacitance of time
/// alone take their time derivatives from the compiled steps, and answer the
/// same.
#[test]
fn physical_events_of_time_expressions_answer_identically_with_and_without_kernels() {
    let deck = "line with loads of time
V1 s 0 PWL(0 0 1n 1 4n 1 5n 0.5 9n 0.5 10n 1.2)
R1 s near 50
T1 near 0 far 0 Z0=50 TD=2n
B1 far 0 I={1m*v(far)+0.2m*v(far)**3}
R2 far 0 1k
BT t 0 V={0.5+0.3*sin(2*pi*1.1e8*time+0.2)*exp(-time*1e7)+0.1*atan(time*1e9)}
RT t m 101
CT m 0 C={1p*(1+0.5*sin(2*pi*1e8*time))}
RM m far 10k
.end
";
    let netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        crate::engine::Engine::default()
            .run_tran(&netlist, 20e-9, 0.1e-9)
            .expect("transient runs")
    });
    assert!(
        installed.contains(&("Time derivative", Entries::only(Entry::Jets))),
        "{installed:?}"
    );
    assert_eq!(
        bits(std::slice::from_ref(&compiled.time)),
        bits(std::slice::from_ref(&interpreted.time))
    );
    assert_eq!(bits(&compiled.voltages), bits(&interpreted.voltages));
    assert_eq!(
        bits(&compiled.branch_currents),
        bits(&interpreted.branch_currents)
    );
}

/// A periodic steady state forced by behavioural sources of time alone
/// differentiates them by their compiled steps, and solves the same.
#[test]
fn periodic_forcing_answers_identically_with_and_without_kernels() {
    let deck = "Behavioural forcing
B1 in 0 V=0.7+sin(2*pi*1e3*time+0.3)+0.2*cos(4*pi*1e3*time)
R1 in 0 4
Cin in 0 0.3u
H1 out 0 B1 2
Cout out 0 0.2u
Rout out 0 1k
.end
";
    let netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        let config = crate::analysis::pss::PssConfig::new(1e3)
            .with_harmonics(8)
            .with_tstab(0.0);
        crate::engine::Engine::default()
            .run_pss(&netlist, config)
            .expect("steady state solves")
    });
    assert!(
        installed.contains(&("Time derivative", Entries::only(Entry::Jets))),
        "{installed:?}"
    );
    assert_eq!(format!("{compiled:?}"), format!("{interpreted:?}"));
}

/// Harmonic balance of chained integrals, which it solves through their
/// equations' derivatives along a direction, gives the same spectra.
#[test]
fn periodic_integrals_answer_identically_with_and_without_kernels() {
    let rate = 1e3;
    let omega = std::f64::consts::TAU * rate;
    let netlist = crate::netlist::Netlist::parse(&format!(
        "Chained integrals\nItest 0 input SIN(0 1m {rate})\n\
         Rinput input 0 1k\nBnonlinear input 0 I=.001*v(input)^3\n\
         BA first 0 V={omega}*sdt(v(input))\nRa first 0 1k\n\
         BB second 0 V={omega}*sdt((2*v(first)-v(first)^2)*sin(2*pi*{rate}*time))\n\
         Rb second 0 1k\n.options hbint tahb=0\n.end\n"
    ))
    .expect("deck parses");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        let config = crate::analysis::HbConfig::new(rate)
            .with_harmonics(4)
            .with_collocation_points(33);
        crate::engine::Engine::default()
            .run_hb(&netlist, config)
            .expect("harmonic balance solves")
    });
    assert!(
        installed.contains(&("Behavioural source", Entries::DIRECTION)),
        "{installed:?}"
    );
    assert_eq!(
        format!("{:?}", compiled.result.spectral_voltages),
        format!("{:?}", interpreted.result.spectral_voltages)
    );
}

/// A quasi-periodic solve compiles the expressions its lift rewrites, and
/// gives the same spectra.
#[test]
fn quasi_periodic_lifts_answer_identically_with_and_without_kernels() {
    use crate::analysis::quasi_periodic::QuasiPeriodicSampling;
    let netlist = crate::netlist::Netlist::parse(
        "Behavioural clocks\n\
         rnoise noise 0 1k\nitest 0 noise dc 1m\n\
         bvol out 0 v=(1+sin(2*pi*1k*time)*cos(2*pi*1414.213562373095*time))*v(noise)\n\
         rload out 0 1k\nbcur sink 0 i=i(bvol)\nrsink sink 0 1k\n\
         cvar sink 0 C={1n*(1+0.1*sin(2*pi*1k*time))}\n.end\n",
    )
    .expect("deck parses");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        let mut config =
            crate::engine::QpssConfig::new(vec![1e3, 1e3 * std::f64::consts::SQRT_2], vec![1, 1]);
        config.grid.sampling = QuasiPeriodicSampling::Exact(vec![8, 8]);
        crate::engine::Engine::default()
            .run_qpss(&netlist, config)
            .expect("quasi-periodic steady state solves")
    });
    // Built once, then lifted: the lift's own programs get kernels too.
    let lifted = installed
        .iter()
        .filter(|site| **site == ("Behavioural source", Entries::BEHAVIORAL_SOURCE))
        .count();
    assert!(lifted > 2, "{installed:?}");
    assert!(
        installed.contains(&("Capacitor", Entries::DIRECTION)),
        "{installed:?}"
    );
    assert_eq!(
        format!("{:?}", compiled.spectra()),
        format!("{:?}", interpreted.spectra())
    );
}

/// An OTA's noise densities written as expressions of the frequency compile
/// when the noise analysis collects them, and give the same noise.
#[test]
fn noise_densities_answer_identically_with_and_without_kernels() {
    let netlist = crate::netlist::Netlist::parse(
        "* en of freq under a flicker corner
V1 in 0 0 AC 1
A1 0 in 0 0 0 0 out 0 OTA G=1m Iout=20u Vhigh=10 Vlow=-10 Rout=10k en=10n*(1+freq/1k)+1n*v(in) enk=100 in=1p*sqrt(1+freq/1meg)
.end
",
    )
    .expect("deck parses");
    let frequencies = [1.0, 10.0, 1e3, 1e5];
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        crate::engine::Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "V1",
                &frequencies,
                300.15,
                &crate::abort_signal::NoAbort,
            )
            .expect("noise solves")
    });
    let densities = installed
        .iter()
        .filter(|site| **site == ("Noise source", Entries::VALUE))
        .count();
    assert_eq!(densities, 2, "{installed:?}");
    assert_eq!(format!("{compiled:?}"), format!("{interpreted:?}"));
}

/// How many of `installed` are conductances AC or noise reads of a resistor:
/// those compiled with their partials, and those for their value alone.
fn conductances(installed: &[(&'static str, Entries)]) -> (usize, usize) {
    let count = |entries| {
        installed
            .iter()
            .filter(|site| **site == ("Resistor", entries))
            .count()
    };
    (count(Entries::SOURCE), count(Entries::VALUE))
}

/// The noise at `out` of `netlist` from `V1`, at `frequencies`.
fn noise_at_out(netlist: &crate::netlist::Netlist, frequencies: &[f64]) -> String {
    let noise = crate::engine::Engine::default()
        .run_noise_named_with_input_source_and_abort(
            netlist,
            "out",
            None,
            "V1",
            frequencies,
            300.15,
            &NoAbort,
        )
        .expect("noise solves");
    format!("{noise:?}")
}

/// The conductance of a resistor whose value is an expression compiles when
/// an analysis that reads it starts, and only those it reads: AC the ones
/// `AC=` keeps the partials of, noise also the value of those whose thermal
/// noise follows the expression. An operating point and a transient compile
/// none. Every answer is the interpreter's, bit for bit.
#[test]
fn a_resistors_conductance_compiles_with_the_analysis_that_reads_it() {
    type Answers<'a> = &'a dyn Fn() -> String;
    let netlist = crate::netlist::Netlist::parse(
        "* small-signal conductances
V1 in 0 0.7 AC 1 SIN(0.7 0.1 1meg)
R1 in out {1k*(1+v(in)^2)*exp(v(out)/3)} AC=2k
R2 out 0 {2k*(1+freq/1k)/(1+v(in))}
R3 out 0 {3k*(1+smallsig()*v(out)^2)} AC=4k
C1 out 0 1p
.end
",
    )
    .expect("deck parses");
    let frequencies = [1.0, 1e3, 1e5];
    let engine = crate::engine::Engine::default;
    let runs: [(&str, (usize, usize), Answers<'_>); 4] = [
        ("operating point", (0, 0), &|| {
            let point = engine().run_dc_op(&netlist).expect("it solves");
            format!("{:?}", point.node_voltages)
        }),
        ("transient", (0, 0), &|| {
            let wave = engine().run_tran(&netlist, 2e-6, 1e-7).expect("it runs");
            format!("{:?} {:?}", wave.time, wave.voltages)
        }),
        ("AC", (2, 0), &|| {
            format!("{:?}", engine().run_ac(&netlist, &frequencies).expect("AC"))
        }),
        ("noise", (2, 1), &|| noise_at_out(&netlist, &frequencies)),
    ];
    for (analysis, expected, run) in runs {
        let (compiled, interpreted, installed) = with_and_without_kernels(run);
        assert_eq!(
            conductances(&installed),
            expected,
            "{analysis}: {installed:?}"
        );
        assert_eq!(compiled, interpreted, "{analysis}");
    }
}

/// Transient noise and the noise and PAC of a periodic orbit read a
/// resistor's conductance too: each compiles it, and answers as the
/// interpreter does, bit for bit.
#[test]
fn noise_in_time_and_on_an_orbit_compiles_a_resistors_conductance() {
    use crate::analysis::{PacConfig, PacSweepType, PssConfig};
    use crate::engine::{Engine, PnoiseOutputVoltage};
    use crate::netlist::Netlist;

    let transient = Netlist::parse(
        "* device noise in a transient
V1 in 0 SIN(0.7 0.1 1meg)
R1 in out {1k*(1+v(in)^2)*exp(v(out)/3)}
R2 out 0 {2k/(1+v(in))}
C1 out 0 1p
.tran 1n 1u NOISEFMAX=100meg NOISESEED=7
.end
",
    )
    .expect("the transient deck parses");
    let switched = Netlist::parse(
        "* a switch held closed, with resistors that follow the output
V1 in 0 DC 0 SIN(0.2 0.1 1meg) AC 1
VCTL ctl 0 1.8
S1 in out ctl 0 swc
R1 out 0 {10k*(1+v(out)^2)} AC=20k
R2 out 0 {20k*(1+v(out)^2)}
C1 out 0 1n
.model swc sw vt=0.9 vh=0.1 ron=1k roff=1e12
.end
",
    )
    .expect("the switched deck parses");
    let oscillator = Netlist::parse(
        "* a tank that a cubic source keeps ringing, started by a short pulse
L1 osc 0 1u
C1 osc 0 1u
R1 osc 0 {1k*(1+0.01*v(osc)^2)}
B1 osc 0 I=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)
I1 0 osc PULSE(0 1 10u 10n 10n 1u 1)
.end
",
    )
    .expect("the oscillator deck parses");

    let runs: [(&str, &dyn Fn() -> String); 3] = [
        ("transient noise", &|| {
            let wave = Engine::default()
                .run_tran(&transient, 1e-6, 1e-8)
                .expect("the noisy transient runs");
            format!("{:?} {:?}", wave.time, wave.voltages)
        }),
        ("PAC and PNOISE", &|| {
            let config = PssConfig::new(1e6).with_points_per_period(64);
            let point = Engine::default()
                .run_pss_operating_point_with_abort(&switched, config, &NoAbort)
                .expect("the switched orbit solves");
            assert!(point.is_event_orbit(), "a switch circuit is event-shot");
            let config = PacConfig::new()
                .with_sweep(1e3, 1e5, 1)
                .with_sweep_type(PacSweepType::Decade)
                .with_sidebands(-1, 1)
                .with_input_source("V1")
                .with_output_node("out");
            let pac = Engine::default()
                .run_pac_from_pss_with_abort(&switched, config, &point, &NoAbort)
                .expect("PAC runs");
            let noise = Engine::default()
                .run_pnoise_from_pss_with_abort(
                    &switched,
                    &[1e3, 1e5],
                    "out",
                    None,
                    None,
                    7,
                    &point,
                    &NoAbort,
                )
                .expect("PNOISE runs");
            format!("{:?} {noise:?}", pac.result)
        }),
        ("oscillator noise", &|| {
            let config = PssConfig::autonomous()
                .with_period_guess(6.3e-6)
                .with_tstab_periods(12)
                .with_points_per_period(64)
                .with_max_iterations(60);
            let point = Engine::default()
                .run_pss_operating_point_with_abort(&oscillator, config.clone(), &NoAbort)
                .expect("the oscillator's orbit solves");
            let output = PnoiseOutputVoltage {
                node: "osc",
                reference: None,
            };
            let noise = Engine::default()
                .run_pnoise_oscillator_from_pss_with_abort(
                    &oscillator,
                    config,
                    &[1e4],
                    output,
                    &point,
                    &NoAbort,
                )
                .expect("oscillator noise runs");
            format!("{noise:?}")
        }),
    ];
    for (analysis, run) in runs {
        let (compiled, interpreted, installed) = with_and_without_kernels(run);
        assert_ne!(
            conductances(&installed),
            (0, 0),
            "{analysis}: {installed:?}"
        );
        assert_eq!(compiled, interpreted, "{analysis}");
    }
}

/// A `.STEP` over AC and noise, and an AC sensitivity, change a value a
/// resistor's conductance reads: each run answers as a deck written with
/// that value does on the interpreter, never as the run before it.
#[test]
fn a_changed_value_reaches_a_resistors_compiled_conductance() {
    use crate::engine::Engine;
    use crate::netlist::Netlist;
    let deck = |value: &str| {
        Netlist::parse(&format!(
            "* a value the conductances read
.param rv={value}
V1 in 0 0.7 AC 1
R1 in out {{rv*(1+v(in)^2)*exp(v(out)/3)}} AC=2k
R2 out 0 {{2*rv*(1+v(out)^2)}}
.step param rv list 1k 1.5k 2.7k
.end
"
        ))
        .expect("deck parses")
    };
    let frequencies = [1.0, 1e5];
    let answers = |netlist: &Netlist| {
        let ac = Engine::default().run_ac(netlist, &frequencies).expect("AC");
        format!("{ac:?} {}", noise_at_out(netlist, &frequencies))
    };
    let netlist = deck("1k");
    let step = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            crate::netlist::AnalysisCommand::Step(step) => Some(step.clone()),
            _ => None,
        })
        .expect("the deck steps");
    let runs = Engine::default()
        .step_netlists_for_command(&netlist, &step, &[1e3, 1.5e3, 2.7e3])
        .expect("the step expands");
    let stepped: Vec<String> = runs.iter().map(|(_, run)| answers(run)).collect();
    set_behavioral_kernels(false);
    let written: Vec<String> = ["1k", "1.5k", "2.7k"].map(|v| answers(&deck(v))).into();
    set_behavioral_kernels(true);
    assert_eq!(stepped, written);
    assert!(written[0] != written[1] && written[1] != written[2]);

    let out = Engine::default()
        .build_circuit(&netlist)
        .expect("the circuit builds")
        .get_node_by_name("out")
        .expect("the output exists");
    let (compiled, interpreted, installed) = with_and_without_kernels(|| {
        Engine::default()
            .run_sensitivity_ac(&netlist, out, "rv", 1e3, &frequencies, None)
            .expect("the sensitivity solves")
    });
    assert_ne!(conductances(&installed), (0, 0), "{installed:?}");
    assert_eq!(bits(std::slice::from_ref(&compiled)), bits(&[interpreted]));
    assert!(compiled.iter().all(|slope| *slope != 0.0), "{compiled:?}");
}
