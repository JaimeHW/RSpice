//! Translations onto behavioural sources.
//!
//! A code model whose output is an algebraic function of its inputs becomes
//! one B source, named and connected as the A-card's output. Its expression
//! tree follows the code model's branches one for one, so its value is the
//! code model's, and its partials are the tree's own derivatives. The tree
//! is built here and handed to the build under the source's name, so it
//! reads the deck's nodes and branches by name whatever characters those
//! names hold; nothing is spelled as text and parsed back.

use super::*;
use crate::expr::{BinaryOp, Expr, Function};

fn constant(value: f64) -> Expr {
    Expr::Const(value)
}

fn binary(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    Expr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    }
}

/// `condition ? then : otherwise`.
fn choose(condition: Expr, then: Expr, otherwise: Expr) -> Expr {
    Expr::Function {
        func: Function::If,
        args: vec![condition, then, otherwise],
    }
}

/// `left + value`, or `left` itself for zero.
fn plus(left: Expr, value: f64) -> Expr {
    if value == 0.0 {
        left
    } else {
        left + constant(value)
    }
}

/// `value`, or the refusal naming what it is when it is not finite.
fn finite(owner: &str, model: &str, what: &str, value: f64) -> Result<f64, SimulationError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(SimulationError::Circuit(format!(
            "XSPICE instance '{owner}' ({model}): {what} is outside the double range"
        )))
    }
}

/// ngspice's `cm_smooth_corner`: the parabola tangent to the line of slope
/// `lower` through (x0, y0) at x0 − d and to the line of slope `upper` at
/// x0 + d. It is y0 + lower·(x − x0) + (upper − lower)·u²/(4d) with
/// u = x − x0 + d, which keeps its rounding near the corner wherever the
/// corner is.
fn corner(x: &Expr, x0: &Expr, y0: &Expr, d: &Expr, lower: f64, upper: f64) -> Expr {
    let u = x.clone() - x0.clone() + d.clone();
    let linear = if lower == 0.0 {
        y0.clone()
    } else {
        y0.clone() + constant(lower) * (x.clone() - x0.clone())
    };
    linear + constant(upper - lower) * u.clone() * u / (constant(4.0) * d.clone())
}

/// A plain-text rendering of `expression` for the element's record: what
/// the resistor-current and lead-meter passes scan for `I(name)`, and what a
/// reader of the flattened deck sees. The build compiles the tree itself.
fn describe(expression: &Expr) -> String {
    match expression {
        Expr::Const(value) if value.is_sign_negative() => format!("(-{:e})", -value),
        Expr::Const(value) => format!("{value:e}"),
        Expr::NodeVoltage(node) => format!("V({node})"),
        Expr::BranchCurrent(branch) => format!("I({branch})"),
        Expr::Binary { op, left, right } => {
            let symbol = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::Ge => ">=",
                BinaryOp::And => " && ",
                _ => return format!("{op:?}({}, {})", describe(left), describe(right)),
            };
            format!("({}{symbol}{})", describe(left), describe(right))
        }
        Expr::Function {
            func: Function::If,
            args,
        } => format!(
            "({} ? {} : {})",
            describe(&args[0]),
            describe(&args[1]),
            describe(&args[2])
        ),
        Expr::Unary { op, operand } => format!("({op:?} {})", describe(operand)),
        Expr::Function { func, args } => format!(
            "{func:?}({})",
            args.iter().map(describe).collect::<Vec<_>>().join(", ")
        ),
        Expr::Time => "time".to_string(),
        other => format!("{other:?}"),
    }
}

impl Emitter<'_> {
    /// The expression that reads `signal`.
    fn read(&mut self, signal: &Signal) -> Expr {
        match signal {
            Signal::Voltage { pos, neg } if neg == "0" => Expr::voltage(pos.clone()),
            Signal::Voltage { pos, neg } => Expr::voltage(pos.clone()) - Expr::voltage(neg.clone()),
            Signal::Branch(name) => Expr::current(name.clone()),
            Signal::SensedCurrent { .. } => match self.control(signal) {
                Control::Branch(sense) => Expr::current(sense),
                Control::Voltage(..) => unreachable!("a sensed current reads a branch"),
            },
        }
    }

    /// Drive `output` with `expression`: the principal element.
    fn drive_behavioral(&mut self, output: &Drive, expression: Expr) {
        let text = describe(&expression);
        let (pos, neg, kind) = match output {
            Drive::Voltage { pos, neg } => (
                pos,
                neg,
                ElementKind::BehavioralVoltage {
                    expression: text,
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                },
            ),
            Drive::Current { pos, neg } => (
                pos,
                neg,
                ElementKind::BehavioralCurrent {
                    expression: text,
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                },
            ),
        };
        let nodes = vec![pos.clone(), neg.clone()];
        self.push(
            self.owner.to_string(),
            nodes,
            kind,
            CodeModelTranslationRole::Principal,
        );
        self.expression = Some(expression);
    }
}

/// `mult`: out = Π (in[i] + in_offset[i]) · Π in_gain[i] · out_gain +
/// out_offset. An authored `in_gain` or `in_offset` has the input's width
/// (the code model's `init` checks it); an empty one is the broadcast
/// default. The code model carries its product in an extended range; the
/// expression refuses gains whose product leaves the double range.
pub(super) fn translate_mult(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &XspiceInstance,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let inputs = ports.require(owner, "mult", "in", ports.vector_input("in"))?;
    let output = ports.require(owner, "mult", "out", ports.output("out"))?;
    let in_gain = instance.real_vector_param("in_gain").unwrap_or(&[]);
    let in_offset = instance.real_vector_param("in_offset").unwrap_or(&[]);
    let mut scale = 1.0;
    let mut product: Option<Expr> = None;
    for (index, input) in inputs.iter().enumerate() {
        let gain = finite(
            owner,
            "mult",
            &format!("in_gain[{index}]"),
            in_gain.get(index).copied().unwrap_or(1.0),
        )?;
        let offset = finite(
            owner,
            "mult",
            &format!("in_offset[{index}]"),
            in_offset.get(index).copied().unwrap_or(0.0),
        )?;
        scale *= gain;
        let factor = plus(emitter.read(input), offset);
        product = Some(match product {
            Some(product) => product * factor,
            None => factor,
        });
    }
    let scale = finite(
        owner,
        "mult",
        "the product of its gains",
        scale * instance.param("out_gain"),
    )?;
    let product = product.unwrap_or_else(|| constant(1.0));
    let expression = plus(product * constant(scale), instance.param("out_offset"));
    emitter.drive_behavioral(&output, expression);
    Ok(())
}

/// `divide`: out = out_gain·(num + num_offset)·num_gain / D + out_offset,
/// where D = (den + den_offset)·den_gain is held at least den_lower_limit
/// (itself at least 1e-10) from zero, through ngspice's corner of half-width
/// den_domain (a fraction of the limit with `fraction`) on either side.
/// ngspice's corner below zero has its slopes the other way round, so the
/// held denominator steps at −(limit ± domain); that is kept.
pub(super) fn translate_divide(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &XspiceInstance,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let num = ports.require(owner, "divide", "num", ports.input("num"))?;
    let den = ports.require(owner, "divide", "den", ports.input("den"))?;
    let output = ports.require(owner, "divide", "out", ports.output("out"))?;
    let limit = instance.param("den_lower_limit").max(1.0e-10);
    let domain = finite(
        owner,
        "divide",
        "den_domain times den_lower_limit",
        if instance.param("fraction") > 0.5 {
            instance.param("den_domain") * limit
        } else {
            instance.param("den_domain")
        },
    )?;
    let upper = finite(
        owner,
        "divide",
        "den_lower_limit + den_domain",
        limit + domain,
    )?;
    let lower = finite(
        owner,
        "divide",
        "den_lower_limit - den_domain",
        limit - domain,
    )?;
    let num = emitter.read(&num);
    let den = emitter.read(&den);
    let n = plus(num, instance.param("num_offset")) * constant(instance.param("num_gain"));
    let d = plus(den, instance.param("den_offset")) * constant(instance.param("den_gain"));
    let (positive, negative) = if domain > 0.0 {
        let width = constant(domain);
        let (at, at_negative) = (constant(limit), constant(-limit));
        (
            choose(
                binary(BinaryOp::Gt, d.clone(), constant(lower)),
                corner(&d, &at, &at, &width, 0.0, 1.0),
                at,
            ),
            choose(
                binary(BinaryOp::Lt, d.clone(), constant(-lower)),
                corner(&d, &at_negative, &at_negative, &width, 0.0, 1.0),
                at_negative,
            ),
        )
    } else {
        (constant(limit), constant(-limit))
    };
    let held = choose(
        binary(
            BinaryOp::And,
            binary(BinaryOp::Lt, d.clone(), constant(upper)),
            binary(BinaryOp::Ge, d.clone(), constant(0.0)),
        ),
        positive,
        choose(
            binary(
                BinaryOp::And,
                binary(BinaryOp::Gt, d.clone(), constant(-upper)),
                binary(BinaryOp::Lt, d.clone(), constant(0.0)),
            ),
            negative,
            d,
        ),
    );
    let expression = plus(
        n * constant(instance.param("out_gain")) / held,
        instance.param("out_offset"),
    );
    emitter.drive_behavioral(&output, expression);
    Ok(())
}

/// `limit`: out = gain·(in_offset + in), held between out_lower_limit and
/// out_upper_limit through ngspice's corners of half-width limit_range (a
/// fraction of the span with `fraction`). A range of zero or less leaves
/// hard limits at thresholds the range still moves.
pub(super) fn translate_limit(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &XspiceInstance,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "limit", "in", ports.input("in"))?;
    let output = ports.require(owner, "limit", "out", ports.output("out"))?;
    let (low, high) = (
        instance.param("out_lower_limit"),
        instance.param("out_upper_limit"),
    );
    let range = finite(
        owner,
        "limit",
        "limit_range times the output span",
        if instance.param("fraction") > 0.5 {
            instance.param("limit_range") * (high - low)
        } else {
            instance.param("limit_range")
        },
    )?;
    let thresholds = [
        ("out_lower_limit - limit_range", low - range),
        ("out_lower_limit + limit_range", low + range),
        ("out_upper_limit - limit_range", high - range),
        ("out_upper_limit + limit_range", high + range),
    ];
    for (what, value) in thresholds {
        finite(owner, "limit", what, value)?;
    }
    let read = emitter.read(&input);
    let raw = constant(instance.param("gain")) * (constant(instance.param("in_offset")) + read);
    let (low_value, high_value, width) = (constant(low), constant(high), constant(range));
    let (below, above) = if range > 0.0 {
        (
            choose(
                binary(BinaryOp::Gt, raw.clone(), constant(low - range)),
                corner(&raw, &low_value, &low_value, &width, 0.0, 1.0),
                low_value,
            ),
            choose(
                binary(BinaryOp::Lt, raw.clone(), constant(high + range)),
                corner(&raw, &high_value, &high_value, &width, 1.0, 0.0),
                high_value,
            ),
        )
    } else {
        (low_value, high_value)
    };
    let expression = choose(
        binary(BinaryOp::Lt, raw.clone(), constant(low + range)),
        below,
        choose(
            binary(BinaryOp::Gt, raw.clone(), constant(high - range)),
            above,
            raw,
        ),
    );
    emitter.drive_behavioral(&output, expression);
    Ok(())
}

/// `climit`: `limit` with its limits read from inputs, cntl_lower +
/// lower_delta and cntl_upper − upper_delta, and its range a fraction of
/// their span with `fraction`. Limits that leave no linear range give 0, as
/// the code model does. The partials toward the controls are the tree's
/// own; ngspice's inside the corners are a smoothed step instead.
pub(super) fn translate_climit(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &XspiceInstance,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "climit", "in", ports.input("in"))?;
    let upper = ports.require(owner, "climit", "cntl_upper", ports.input("cntl_upper"))?;
    let lower = ports.require(owner, "climit", "cntl_lower", ports.input("cntl_lower"))?;
    let output = ports.require(owner, "climit", "out", ports.output("out"))?;
    let input = emitter.read(&input);
    let upper = emitter.read(&upper);
    let lower = emitter.read(&lower);
    let raw = constant(instance.param("gain")) * (constant(instance.param("in_offset")) + input);
    let low = plus(lower, instance.param("lower_delta"));
    let high = upper - constant(instance.param("upper_delta"));
    let limit_range = instance.param("limit_range");
    let fraction = instance.param("fraction") > 0.5;
    let range = if fraction {
        constant(limit_range) * (high.clone() - low.clone())
    } else {
        constant(limit_range)
    };
    let threshold_upper = high.clone() - range.clone();
    let threshold_lower = low.clone() + range.clone();
    let (below, above) = if fraction || limit_range > 0.0 {
        // With `fraction` the range is read, and a span of zero or less has
        // no corner.
        let guarded = |condition: Expr| {
            if fraction {
                binary(
                    BinaryOp::And,
                    condition,
                    binary(BinaryOp::Gt, range.clone(), constant(0.0)),
                )
            } else {
                condition
            }
        };
        (
            choose(
                guarded(binary(
                    BinaryOp::Gt,
                    raw.clone(),
                    low.clone() - range.clone(),
                )),
                corner(&raw, &low, &low, &range, 0.0, 1.0),
                low.clone(),
            ),
            choose(
                guarded(binary(
                    BinaryOp::Lt,
                    raw.clone(),
                    high.clone() + range.clone(),
                )),
                corner(&raw, &high, &high, &range, 1.0, 0.0),
                high.clone(),
            ),
        )
    } else {
        (low, high)
    };
    let expression = choose(
        binary(
            BinaryOp::Lt,
            threshold_upper.clone(),
            threshold_lower.clone(),
        ),
        constant(0.0),
        choose(
            binary(BinaryOp::Lt, raw.clone(), threshold_lower),
            below,
            choose(
                binary(BinaryOp::Gt, raw.clone(), threshold_upper),
                above,
                raw,
            ),
        ),
    );
    emitter.drive_behavioral(&output, expression);
    Ok(())
}
