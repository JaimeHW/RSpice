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
use crate::expr::{BinaryOp, Expr, Function, LookupTable};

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

/// `exp(argument)`.
fn exp(argument: Expr) -> Expr {
    Expr::Function {
        func: Function::Exp,
        args: vec![argument],
    }
}

/// `tanh(argument)`.
fn tanh(argument: Expr) -> Expr {
    Expr::Function {
        func: Function::Tanh,
        args: vec![argument],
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
            "Code-model instance '{owner}' ({model}): {what} is outside the double range"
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
        Expr::LookupTable { input, .. } => format!("table({})", describe(input)),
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
        let owner = self.owner.to_string();
        self.behavioral(
            owner,
            CodeModelTranslationRole::Principal,
            output,
            expression,
        );
    }

    /// A behavioural source named `name` that drives `output` with
    /// `expression`.
    fn behavioral(
        &mut self,
        name: String,
        role: CodeModelTranslationRole,
        output: &Drive,
        expression: Expr,
    ) {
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
        self.push(name.clone(), nodes, kind, role);
        self.expressions.push((name, expression));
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
    instance: &InstanceParameters,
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
    instance: &InstanceParameters,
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
    instance: &InstanceParameters,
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
    let expression = clamp(raw, low, high, range);
    emitter.drive_behavioral(&output, expression);
    Ok(())
}

/// `raw` held between `low` and `high`, rounded by ngspice's smooth corner
/// within `range` of each, as `limit` holds its output.
fn clamp(raw: Expr, low: f64, high: f64, range: f64) -> Expr {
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
    choose(
        binary(BinaryOp::Lt, raw.clone(), constant(low + range)),
        below,
        choose(
            binary(BinaryOp::Gt, raw.clone(), constant(high - range)),
            above,
            raw,
        ),
    )
}

/// [`clamp`]'s value at `raw`.
fn limited(raw: f64, low: f64, high: f64, range: f64) -> f64 {
    let corner_at = |edge: f64, lower: f64, upper: f64| {
        let u = raw - edge + range;
        edge + lower * (raw - edge) + (upper - lower) * u * u / (4.0 * range)
    };
    if raw < low + range {
        if range > 0.0 && raw > low - range {
            corner_at(low, 0.0, 1.0)
        } else {
            low
        }
    } else if raw > high - range {
        if range > 0.0 && raw < high + range {
            corner_at(high, 1.0, 0.0)
        } else {
            high
        }
    } else {
        raw
    }
}

/// climit's law: `raw` held between `low` and `high`, rounded by ngspice's
/// smooth corner within `limit_range` of each, or within that fraction of
/// their span with `fraction`; limits that leave no linear range give 0.
fn climit_law(raw: Expr, low: Expr, high: Expr, limit_range: f64, fraction: bool) -> Expr {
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
    choose(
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
    )
}

/// `climit`: `limit` with its limits read from inputs, cntl_lower +
/// lower_delta and cntl_upper − upper_delta, and its range a fraction of
/// their span with `fraction`. Limits that leave no linear range give 0, as
/// the code model does. The partials toward the controls are the tree's
/// own; ngspice's inside the corners are a smoothed step instead.
pub(super) fn translate_climit(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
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
    let expression = climit_law(
        raw,
        low,
        high,
        instance.param("limit_range"),
        instance.param("fraction") > 0.5,
    );
    emitter.drive_behavioral(&output, expression);
    Ok(())
}

/// A lookup's corner half-width as the code models clamp it.
fn input_domain(instance: &InstanceParameters) -> f64 {
    instance.param("input_domain").clamp(1.0e-12, 0.5)
}

/// The (x, y) points of two arrays the code model's `init` has checked are
/// as long as each other, finite and, but for core's, strictly increasing.
fn points(instance: &InstanceParameters, x: &str, y: &str) -> Vec<(f64, f64)> {
    let x = instance.real_vector_param(x).unwrap_or(&[]);
    let y = instance.real_vector_param(y).unwrap_or(&[]);
    x.iter().copied().zip(y.iter().copied()).collect()
}

/// ngspice's pwl law over the instance's table, for `pwl` and `pwlts`. A
/// table whose corners overlap runs, as ngspice runs it, and says so once.
fn pwl_table(
    owner: &str,
    model: &str,
    instance: &InstanceParameters,
) -> Result<LookupTable, SimulationError> {
    let points = points(instance, "x_array", "y_array");
    let domain = input_domain(instance);
    let law = LookupTable::smoothed_pwl(
        &points,
        domain,
        instance.param("fraction") > 0.5,
        instance.param("limit") > 0.5,
    )
    .map_err(|message| {
        SimulationError::Circuit(format!(
            "Code-model instance '{owner}' ({model}): {message}"
        ))
    })?;
    if law.breaks_half_rule
        && let Some(pair) = points
            .windows(2)
            .find(|pair| pair[1].0 - pair[0].0 < 0.999999999 * (2.0 * domain))
    {
        let (from, to) = (pair[0].0, pair[1].0);
        let stated = crate::log_scope::warn_line!(
            "{}",
            crate::notice::overlapping_corners_message(owner, domain, from, to)
        );
        crate::notice::record(
            crate::notice::EngineNotice::OverlappingCorners {
                element: owner.to_string(),
                input_domain: domain,
                from,
                to,
            },
            stated,
        );
    }
    Ok(law.table)
}

/// `pwl`: the smoothed piecewise-linear law of its input. Its AC is the
/// law's slope at the operating point.
pub(super) fn translate_pwl(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "pwl", "in", ports.input("in"))?;
    let output = ports.require(owner, "pwl", "out", ports.output("out"))?;
    let table = pwl_table(owner, "pwl", instance)?;
    let input = emitter.read(&input);
    emitter.drive_behavioral(
        &output,
        Expr::LookupTable {
            input: Box::new(input),
            table,
        },
    );
    Ok(())
}

/// `pwlts`: the pwl law of time. The operating point reads it at zero, AC
/// sees no input, and a transient run lands on each corner past zero; its
/// output is left out of the voltage truncation estimate, as the code
/// model's is.
pub(super) fn translate_pwlts(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let output = ports.require(owner, "pwlts", "out", ports.output("out"))?;
    let table = pwl_table(owner, "pwlts", instance)?;
    emitter.drive_behavioral(
        &output,
        Expr::LookupTable {
            input: Box::new(Expr::Time),
            table,
        },
    );
    Ok(())
}

/// `core` in its pwl mode: the current B(H)·area through its port, where
/// H = V/length and B is ngspice's core law over (h_array, b_array). Its
/// hysteresis mode has state and stays on the code-model host. A table the
/// code model has no answer for, not strictly increasing in H or, with an
/// absolute input_domain, with a segment shorter than two corners, is
/// refused by name where the code model gives 0.
pub(super) fn translate_core(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<bool, SimulationError> {
    // The code model's `init` has checked `mode` is an integer; it rounds
    // and clamps it to 1 (pwl) or 2 (hysteresis).
    if instance.param("mode").round() >= 2.0 {
        return Ok(false);
    }
    let owner = emitter.owner;
    let (pos, neg) = ports.require(owner, "core", "mc", ports.conductance("mc"))?;
    let table = LookupTable::smoothed_core(
        &points(instance, "h_array", "b_array"),
        input_domain(instance),
        instance.param("fraction") > 0.5,
    )
    .map_err(|message| {
        SimulationError::Circuit(format!("Code-model instance '{owner}' (core): {message}"))
    })?;
    let voltage = emitter.read(&Signal::Voltage {
        pos: pos.clone(),
        neg: neg.clone(),
    });
    let flux = Expr::LookupTable {
        input: Box::new(voltage / constant(instance.param("length"))),
        table,
    } * constant(instance.param("area"));
    emitter.drive_behavioral(&Drive::Current { pos, neg }, flux);
    Ok(true)
}

/// `aswitch`: a resistance between its output pair set by its control,
/// r_on·e^{ln(r_off/r_on)·(cntl_on − c)/(cntl_on − cntl_off)} with `log`, or
/// the line through (cntl_off, r_off) and (cntl_on, r_on) without. `limit`
/// holds it between r_on and r_off; otherwise it is held at least 1e-9 Ω.
/// r_on is at least 1e-3 Ω, and a control span under 1e-12 passes nothing,
/// as the code model has it. The partial toward the control is the law's
/// own: zero where `limit` holds the resistance, where the code model keeps
/// the unheld one. A resistance that overflows passes nothing, as ngspice's
/// does.
pub(super) fn translate_aswitch(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let control = ports.require(owner, "aswitch", "cntl_in", ports.input("cntl_in"))?;
    let (pos, neg) = ports.require(owner, "aswitch", "out", ports.conductance("out"))?;
    let output = Drive::Current {
        pos: pos.clone(),
        neg: neg.clone(),
    };
    let (cntl_on, cntl_off) = (instance.param("cntl_on"), instance.param("cntl_off"));
    let (r_on, r_off) = (instance.param("r_on").max(1.0e-3), instance.param("r_off"));
    let span = cntl_on - cntl_off;
    if span.abs() < 1.0e-12 {
        emitter.drive_behavioral(&output, constant(0.0));
        return Ok(());
    }
    let control = emitter.read(&control);
    let voltage = emitter.read(&Signal::Voltage { pos, neg });
    let resistance = if instance.param("log") > 0.5 {
        let rate = finite(
            owner,
            "aswitch",
            "ln(r_off/r_on)/(cntl_on - cntl_off)",
            (r_off / r_on).ln() / span,
        )?;
        constant(r_on) * exp(constant(rate) * (constant(cntl_on) - control))
    } else {
        let slope = finite(
            owner,
            "aswitch",
            "(r_on - r_off)/(cntl_on - cntl_off)",
            (r_on - r_off) / span,
        )?;
        let intercept = finite(
            owner,
            "aswitch",
            "(r_off·cntl_on - r_on·cntl_off)/(cntl_on - cntl_off)",
            (r_off * cntl_on - r_on * cntl_off) / span,
        )?;
        control * constant(slope) + constant(intercept)
    };
    let held = if instance.param("limit") > 0.5 {
        let floored = choose(
            binary(BinaryOp::Lt, resistance.clone(), constant(r_on)),
            constant(r_on),
            resistance,
        );
        choose(
            binary(BinaryOp::Gt, floored.clone(), constant(r_off)),
            constant(r_off),
            floored,
        )
    } else {
        choose(
            binary(BinaryOp::Le, resistance.clone(), constant(1.0e-9)),
            constant(1.0e-9),
            resistance,
        )
    };
    emitter.drive_behavioral(&output, voltage * (constant(1.0) / held));
    Ok(())
}

/// `zener`: the code model's law of the current through it in the voltage
/// across it, with its parameters clamped to the code model's limits.
/// `limit_switch` only steps the code model's Newton iterate toward the
/// answer, so the law alone carries it.
pub(super) fn translate_zener(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    const VT: f64 = 0.026;
    let owner = emitter.owner;
    let (pos, neg) = ports.require(owner, "zener", "z", ports.conductance("z"))?;
    let v_breakdown = instance.param("v_breakdown").clamp(1.0e-6, 1.0e6);
    let i_breakdown = instance.param("i_breakdown").max(1.0e-9);
    let r_breakdown = instance.param("r_breakdown").max(1.0e-12);
    let i_rev = instance.param("i_rev").max(1.0e-9);
    let i_sat = instance.param("i_sat").max(1.0e-15);
    let n_forward = instance.param("n_forward").clamp(0.1, 10.0);
    let v_1_2 = n_forward * VT * (n_forward * VT / 10.0).ln();
    let k = 1.0 / i_breakdown / r_breakdown;
    let v_2_3 = -v_breakdown + (10.0 / i_sat / r_breakdown).ln() / k;
    let v = emitter.read(&Signal::Voltage {
        pos: pos.clone(),
        neg: neg.clone(),
    });
    let forward =
        constant(i_sat) * (exp(v.clone() / constant(n_forward) / constant(VT)) - constant(1.0));
    let law = if v_2_3 < v_1_2 {
        let i0 = 1.0e-6;
        let v0 = -v_breakdown + (i_breakdown / i0).ln() / k;
        let ord_1_2 = i_sat * ((v_1_2 / n_forward / VT).exp() - 1.0);
        let a = i_sat / 10.0;
        let b = ord_1_2 - a * v_1_2;
        let c = a * v_2_3 + b + i0 * (-k * (v_2_3 - v0)).exp();
        for (what, value) in [
            ("its breakdown knee", v0),
            ("its middle segment", b),
            ("its breakdown offset", c),
        ] {
            finite(owner, "zener", what, value)?;
        }
        choose(
            binary(BinaryOp::Ge, v.clone(), constant(v_1_2)),
            forward,
            choose(
                binary(BinaryOp::Ge, v.clone(), constant(v_2_3)),
                constant(a) * v.clone() + constant(b),
                constant(-i0) * exp(constant(-k) * (v.clone() - constant(v0))) + constant(c),
            ),
        )
    } else {
        let i0 = i_breakdown / ((k * v_breakdown).exp() - 1.0);
        let slope1 = i_sat / n_forward / VT;
        let slope2 = i0 * k;
        let above = if slope2 - slope1 > 0.0 {
            forward + constant(slope2 - slope1) * v.clone()
        } else {
            forward
        };
        let reverse = constant(-i0) * (exp(constant(-k) * v.clone()) - constant(1.0));
        let below = if slope1 - slope2 > 0.0 {
            reverse + constant(slope1 - slope2) * v.clone()
        } else {
            reverse
        };
        choose(binary(BinaryOp::Ge, v.clone(), constant(0.0)), above, below)
    };
    let current = law + constant(i_rev / v_breakdown) * v;
    emitter.drive_behavioral(&Drive::Current { pos, neg }, current);
    Ok(())
}

/// `pswitch`: a resistance between its output pair set by its control
/// port's voltage, which also carries 1/r_cntl_in. Past cntl_on the
/// resistance is r_on, past cntl_off it is r_off, and between them it is
/// the code model's law: with `log`, e^{ln√(r_on·r_off) + c1·m − c3·m³} for
/// the control's place m in the span less ½, at least r_on; without, the
/// line through (cntl_off, r_off) and (cntl_on, r_on). The linear law is
/// held at least 1e-9 Ω. r_on is at least 1e-3 Ω and r_off at most 1e12 Ω,
/// and a span under 1e-12 is widened by a millivolt each way, as the code
/// model has them. The partial toward the control is the law's own, where
/// the code model's log law leaves out the 1/(cntl_on − cntl_off) factor.
pub(super) fn translate_pswitch(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let (cntl_pos, cntl_neg) =
        ports.require(owner, "pswitch", "cntl_in", ports.conductance("cntl_in"))?;
    let (pos, neg) = ports.require(owner, "pswitch", "out", ports.conductance("out"))?;
    let r_on = instance.param("r_on").max(1.0e-3);
    let r_off = instance.param("r_off").min(1.0e12);
    let (mut cntl_on, mut cntl_off) = (instance.param("cntl_on"), instance.param("cntl_off"));
    if (cntl_on - cntl_off).abs() < 1.0e-12 {
        cntl_on += 0.001;
        cntl_off -= 0.001;
    }
    let span = cntl_on - cntl_off;
    let control = emitter.read(&Signal::Voltage {
        pos: cntl_pos.clone(),
        neg: cntl_neg.clone(),
    });
    let voltage = emitter.read(&Signal::Voltage {
        pos: pos.clone(),
        neg: neg.clone(),
    });
    let past = |op, edge: f64| binary(op, control.clone(), constant(edge));
    let resistance = if instance.param("log") > 0.5 {
        let rising = cntl_on > cntl_off;
        let direction: f64 = if rising { 1.0 } else { -1.0 };
        let logmean = (r_on * r_off).sqrt().ln();
        let logratio = (r_on / r_off).ln();
        let c1 = 1.5 * logratio / direction;
        let c3 = 2.0 * logratio / direction.powi(3);
        let m = if rising {
            (control.clone() - constant(cntl_off)) / constant(span) - constant(0.5)
        } else {
            (constant(cntl_on) - control.clone()) / constant(span) - constant(0.5)
        };
        let law = exp(constant(logmean) + constant(c1) * m.clone()
            - constant(c3) * (m.clone() * m.clone() * m));
        let law = choose(
            binary(BinaryOp::Lt, law.clone(), constant(r_on)),
            constant(r_on),
            law,
        );
        let (on, off) = if rising {
            (BinaryOp::Gt, BinaryOp::Lt)
        } else {
            (BinaryOp::Lt, BinaryOp::Gt)
        };
        choose(
            past(on, cntl_on),
            constant(r_on),
            choose(past(off, cntl_off), constant(r_off), law),
        )
    } else {
        let slope = (r_on - r_off) / span;
        let intercept = (r_off * cntl_on - r_on * cntl_off) / span;
        let law = control.clone() * constant(slope) + constant(intercept);
        let (off, on) = if span >= 0.0 {
            (BinaryOp::Lt, BinaryOp::Gt)
        } else {
            (BinaryOp::Gt, BinaryOp::Lt)
        };
        let chosen = choose(
            past(off, cntl_off),
            constant(r_off),
            choose(past(on, cntl_on), constant(r_on), law),
        );
        choose(
            binary(BinaryOp::Le, chosen.clone(), constant(1.0e-9)),
            constant(1.0e-9),
            chosen,
        )
    };
    emitter.drive_behavioral(
        &Drive::Current { pos, neg },
        voltage * (constant(1.0) / resistance),
    );
    let input = emitter.hidden_name("input");
    emitter.push(
        input,
        vec![cntl_pos, cntl_neg],
        noiseless_resistor(instance.param("r_cntl_in")),
        CodeModelTranslationRole::Helper,
    );
    Ok(())
}

/// `sidiode`: the code model's piecewise law of the current through it in
/// the voltage across it: roff between the reverse and forward knees, ron
/// past the forward one and rrev (ron when zero) past the reverse one,
/// quadratic over epsilon and revepsilon, and approaching ilimit and
/// revilimit along a tanh when they are set. Parameters are clamped to the
/// code model's limits. The partial is the law's own, where the code model's
/// tanh regions take ron's or rrev's conductance times 1 − tanh².
pub(super) fn translate_sidiode(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let (pos, neg) = ports.require(owner, "sidiode", "ds", ports.conductance("ds"))?;
    let ron = instance.param("ron").max(1.0e-6);
    let roff = instance.param("roff").max(1.0e-12);
    let vfwd = instance.param("vfwd").max(0.0);
    let vrev = -instance.param("vrev").max(0.0);
    let ilimit = instance.param("ilimit").max(1.0e-15);
    let revilimit = -instance.param("revilimit").max(1.0e-15);
    let epsilon = instance.param("epsilon").max(0.0);
    let revepsilon = instance.param("revepsilon").max(0.0);
    let rrev = instance.param("rrev");
    let goff = 1.0 / roff;
    let gon = 1.0 / ron;
    let grev = if rrev == 0.0 { gon } else { 1.0 / rrev };
    let (va, vb, vc, vd) = (vrev - revepsilon, vrev, vfwd, vfwd + epsilon);
    let a1 = (revepsilon > 0.0).then(|| (goff - grev) / revepsilon);
    let b1 = (epsilon > 0.0).then(|| (gon - goff) / epsilon);
    let v = emitter.read(&Signal::Voltage {
        pos: pos.clone(),
        neg: neg.clone(),
    });
    let below = |edge: f64| binary(BinaryOp::Lt, v.clone(), constant(edge));
    let forward = if ilimit < 1.0e29 {
        let id = goff * vd + 0.5 * (vd - vc) * (vd - vc) * b1.unwrap_or(0.0);
        constant(ilimit - id) * tanh(constant(gon / ilimit) * (v.clone() - constant(vd)))
            + constant(id)
    } else {
        constant(vfwd * goff) + (v.clone() - constant(vfwd)) * constant(gon)
    };
    let forward = match b1 {
        Some(b1) => choose(
            below(vd),
            constant(0.5) * (v.clone() - constant(vc)) * (v.clone() - constant(vc)) * constant(b1)
                + v.clone() * constant(goff),
            forward,
        ),
        None => forward,
    };
    let off = choose(below(vc), v.clone() * constant(goff), forward);
    let off = match a1 {
        Some(a1) => choose(
            below(vb),
            constant(0.5) * (v.clone() - constant(vb)) * (v.clone() - constant(vb)) * constant(a1)
                + v.clone() * constant(goff),
            off,
        ),
        None => off,
    };
    let reverse = if revilimit > -1.0e29 {
        let ia = goff * va + 0.5 * (va - vb) * (va - vb) * a1.unwrap_or(0.0);
        constant(revilimit - ia) * tanh(constant(grev / revilimit) * (v.clone() - constant(va)))
            + constant(ia)
    } else {
        constant(vrev * goff) + (v.clone() - constant(vrev)) * constant(grev)
    };
    let current = choose(below(va), reverse, off);
    emitter.drive_behavioral(&Drive::Current { pos, neg }, current);
    Ok(())
}

/// SPICE2's NXTPWR: the exponents of the term after `powers` in the order
/// a POLY source lists its coefficients.
fn next_powers(powers: &mut [usize]) {
    let dimension = powers.len();
    if dimension == 1 {
        powers[0] += 1;
        return;
    }
    let mut k = dimension;
    while k > 0 && powers[k - 1] == 0 {
        k -= 1;
    }
    if k == 0 {
        powers[0] += 1;
        return;
    }
    if k != dimension {
        powers[k - 1] -= 1;
        powers[k] += 1;
        return;
    }
    if powers[..dimension - 1].iter().all(|power| *power == 0) {
        powers[0] = powers[dimension - 1] + 1;
        powers[dimension - 1] = 0;
        return;
    }
    let mut carried = 1;
    k = dimension;
    while powers[k - 2] < 1 {
        carried += powers[k - 1];
        powers[k - 1] = 0;
        k -= 1;
    }
    powers[k - 1] += carried;
    powers[k - 2] -= 1;
}

/// `spice2poly`: the SPICE2 polynomial of its inputs, coef[0] plus each
/// later coefficient times the product of the inputs raised to the powers
/// NXTPWR gives it, times m. The code model carries its products in an
/// extended range; a term that leaves the double range overflows here.
pub(super) fn translate_spice2poly(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let inputs = ports.require(owner, "spice2poly", "in", ports.vector_input("in"))?;
    let output = ports.require(owner, "spice2poly", "out", ports.output("out"))?;
    // `init` has refused a missing, short or non-finite coef and a
    // non-finite m, in the code model's words.
    let coef = instance.real_vector_param("coef").unwrap_or(&[]);
    let values: Vec<Expr> = inputs.iter().map(|input| emitter.read(input)).collect();
    let mut powers = vec![0; values.len()];
    let mut sum = constant(coef.first().copied().unwrap_or(0.0));
    for &coefficient in coef.iter().skip(1) {
        next_powers(&mut powers);
        if coefficient == 0.0 {
            continue;
        }
        let mut term = constant(coefficient);
        for (value, &power) in values.iter().zip(&powers) {
            for _ in 0..power {
                term = term * value.clone();
            }
        }
        sum = sum + term;
    }
    let multiplier = instance.param("m");
    if multiplier != 1.0 {
        sum = sum * constant(multiplier);
    }
    emitter.drive_behavioral(&output, sum);
    Ok(())
}

/// `held` in the small-signal analyses (AC, noise, S-parameters, stability,
/// pole-zero, distortion and sensitivity), where smallsig() reads 1 at the
/// operating point they linearize at as well, and `live` everywhere else.
fn small_signal(held: Expr, live: Expr) -> Expr {
    choose(
        Expr::Function {
            func: Function::SmallSig,
            args: Vec::new(),
        },
        held,
        live,
    )
}

/// The share of a held state's charging left at `distance` from the bound
/// it heads for: all of it from `width` away, falling in proportion to
/// none at the bound, and none past it.
fn fade(distance: Expr, width: f64) -> Expr {
    let ahead = choose(
        binary(BinaryOp::Gt, distance.clone(), constant(0.0)),
        if width > 0.0 {
            distance.clone() / constant(width)
        } else {
            constant(1.0)
        },
        constant(0.0),
    );
    if width > 0.0 {
        choose(
            binary(BinaryOp::Ge, distance, constant(width)),
            constant(1.0),
            ahead,
        )
    } else {
        ahead
    }
}

/// The limits of `int` and `d_dt`, the lower first as their code models
/// order them.
fn output_limits(instance: &InstanceParameters) -> (f64, f64) {
    let (lower, upper) = (
        instance.param("out_lower_limit"),
        instance.param("out_upper_limit"),
    );
    if lower <= upper {
        (lower, upper)
    } else {
        (upper, lower)
    }
}

/// `int`: a held state, a 1 F capacitor whose voltage starts at out_ic at
/// every operating point, charged by gain·(in + in_offset), and an output
/// that is the state held between the limits as `limit` holds it. ngspice
/// clamps its stored integral at a limit, so the output leaves a limit as
/// soon as the input turns back; the charging here fades to nothing across
/// limit_range below the upper limit while it rises, and above the lower
/// one while it falls, so the state stops at a limit and the output leaves
/// it as ngspice's does, up to the time the state takes to cross
/// limit_range. In the small-signal analyses the state charges at
/// gain·(in + in_offset) and the output follows it from its operating
/// point, so the answer is gain/s wherever the state is, as ngspice's is.
pub(super) fn translate_int(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "int", "in", ports.input("in"))?;
    let output = ports.require(owner, "int", "out", ports.output("out"))?;
    let (lower, upper) = output_limits(instance);
    let range = instance.param("limit_range");
    let state = emitter.hidden_name("state");
    let integrator = emitter.hidden_name("integrator");
    emitter.push(
        integrator,
        vec![state.clone(), "0".to_string()],
        ElementKind::Capacitor {
            value: 1.0,
            value_expr: None,
            initial_voltage: Some(instance.param("out_ic")),
            model: None,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        CodeModelTranslationRole::HeldState,
    );
    let level = Expr::voltage(state.clone());
    let rate =
        constant(instance.param("gain")) * plus(emitter.read(&input), instance.param("in_offset"));
    // The share of the rate that still charges the state: all of it clear
    // of a limit, falling to none at the limit it heads for.
    let share = |toward_upper: bool| {
        let distance = if toward_upper {
            constant(upper) - level.clone()
        } else {
            level.clone() - constant(lower)
        };
        fade(distance, range)
    };
    let charging = rate.clone()
        * choose(
            binary(BinaryOp::Gt, rate.clone(), constant(0.0)),
            share(true),
            share(false),
        );
    let feed = emitter.hidden_name("feed");
    emitter.behavioral(
        feed,
        CodeModelTranslationRole::Helper,
        &Drive::Current {
            pos: "0".to_string(),
            neg: state,
        },
        small_signal(rate, charging),
    );
    // The state sits at out_ic at every operating point.
    let initial = instance.param("out_ic");
    let held =
        constant(limited(initial, lower, upper, range)) + (level.clone() - constant(initial));
    emitter.drive_behavioral(
        &output,
        small_signal(held, clamp(level, lower, upper, range)),
    );
    Ok(())
}

/// `d_dt`: the input follows onto a private node across a 1 F capacitor,
/// whose current is its derivative, and the output is gain times that plus
/// out_offset, held between the limits as `limit` holds it. Its operating
/// point is the held zero without the offset, as ngspice's is, and in the
/// small-signal analyses the output follows the derivative from there, so
/// the answer is s·gain wherever the limits are, as ngspice's is.
pub(super) fn translate_d_dt(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "d_dt", "in", ports.input("in"))?;
    let output = ports.require(owner, "d_dt", "out", ports.output("out"))?;
    let (lower, upper) = output_limits(instance);
    let range = instance.param("limit_range");
    let follower = emitter.hidden_name("follow");
    let node = emitter.hidden_name("copy");
    let kind = match emitter.control(&input) {
        Control::Voltage(pos, neg) => ElementKind::Vcvs {
            gain: 1.0,
            gain_expr: None,
            control_nodes: (pos, neg),
        },
        Control::Branch(branch) => ElementKind::Ccvs {
            transresistance: 1.0,
            transresistance_expr: None,
            control_element: branch,
        },
    };
    emitter.push(
        follower.clone(),
        vec![node.clone(), "0".to_string()],
        kind,
        CodeModelTranslationRole::Helper,
    );
    let derivative = emitter.hidden_name("derivative");
    emitter.push(
        derivative,
        vec![node, "0".to_string()],
        ElementKind::Capacitor {
            value: 1.0,
            value_expr: None,
            initial_voltage: None,
            model: None,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        CodeModelTranslationRole::Helper,
    );
    // The follower supplies the capacitor's current, so its own current is
    // minus the derivative.
    let slope = constant(-instance.param("gain")) * Expr::current(follower);
    let offset = instance.param("out_offset");
    let raw = if offset == 0.0 {
        slope.clone()
    } else {
        slope.clone()
            + choose(
                binary(BinaryOp::Gt, Expr::Time, constant(0.0)),
                constant(offset),
                constant(0.0),
            )
    };
    let held = constant(limited(0.0, lower, upper, range)) + slope;
    emitter.drive_behavioral(&output, small_signal(held, clamp(raw, lower, upper, range)));
    Ok(())
}

/// `memristor`: a resistance between its port's nodes, held as a state, a
/// 1 F capacitor whose voltage is the resistance and starts at rinit at
/// every operating point. It moves at the code model's rate,
/// beta·v + ½(alpha − beta)(|v + vt| − |v − vt|), and stops at rmax while
/// it rises and at rmin while it falls. The code model stops it by
/// checking the last accepted value; here the rate fades out over the last
/// reltol·|bound| + vntol before each bound, the tolerance Newton already
/// holds the state's node to, so the state stops at its bound within what
/// Newton resolves. In the small-signal analyses the resistance holds its
/// operating-point value, rinit, as ngspice's does.
pub(super) fn translate_memristor(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
    newton: NewtonTolerance,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let (pos, neg) = ports.require(owner, "memristor", "memris", ports.conductance("memris"))?;
    let (rmin, rmax) = (instance.param("rmin"), instance.param("rmax"));
    let (alpha, beta, vt) = (
        instance.param("alpha"),
        instance.param("beta"),
        instance.param("vt"),
    );
    // The state is the resistance over |rmax|, a node quantity near one,
    // so its charging current stays within the circuit's own scale.
    let scale = if rmax != 0.0 { rmax.abs() } else { 1.0 };
    let state = emitter.hidden_name("state");
    let integrator = emitter.hidden_name("integrator");
    emitter.push(
        integrator,
        vec![state.clone(), "0".to_string()],
        ElementKind::Capacitor {
            value: 1.0,
            value_expr: None,
            initial_voltage: Some(instance.param("rinit") / scale),
            model: None,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        CodeModelTranslationRole::HeldState,
    );
    let held = Expr::voltage(state.clone());
    let resistance = constant(scale) * held.clone();
    let v = emitter.read(&Signal::Voltage {
        pos: pos.clone(),
        neg: neg.clone(),
    });
    let magnitude = |argument: Expr| Expr::Function {
        func: Function::Abs,
        args: vec![argument],
    };
    let rate = constant(beta) * v.clone()
        + constant(0.5 * (alpha - beta))
            * (magnitude(v.clone() + constant(vt)) - magnitude(v.clone() - constant(vt)));
    let charging = rate.clone()
        * choose(
            binary(BinaryOp::Gt, rate, constant(0.0)),
            fade(
                constant(rmax / scale) - held.clone(),
                newton.at(rmax / scale),
            ),
            fade(held - constant(rmin / scale), newton.at(rmin / scale)),
        );
    let feed = emitter.hidden_name("feed");
    emitter.behavioral(
        feed,
        CodeModelTranslationRole::Helper,
        &Drive::Current {
            pos: "0".to_string(),
            neg: state,
        },
        small_signal(constant(0.0), charging / constant(scale)),
    );
    // A step can carry the state a little past a bound before the charging
    // has faded; the circuit sees the resistance stopped there, as the code
    // model stops it.
    let seen = choose(
        binary(BinaryOp::Gt, resistance.clone(), constant(rmax)),
        constant(rmax),
        choose(
            binary(BinaryOp::Lt, resistance.clone(), constant(rmin)),
            constant(rmin),
            resistance,
        ),
    );
    emitter.drive_behavioral(&Drive::Current { pos, neg }, v / seen);
    Ok(())
}

/// ngspice's `cm_smooth_discontinuity`: `y_lower` below `x_lower`, `y_upper`
/// above `x_upper`, and between them two parabolas that meet with the
/// centre's slope halfway.
fn discontinuity(x: Expr, x_lower: f64, y_lower: f64, x_upper: f64, y_upper: f64) -> Expr {
    let x_center = (x_upper + x_lower) / 2.0;
    let y_center = (y_upper + y_lower) / 2.0;
    let center_slope = 2.0 * (y_upper - y_lower) / (x_upper - x_lower);
    let parabola = |a: f64, b: f64, c: f64| {
        constant(a) * x.clone() * x.clone() + constant(b) * x.clone() + constant(c)
    };
    let a = center_slope / (x_upper - x_lower);
    let b = center_slope - 2.0 * a * x_center;
    let rising = parabola(a, b, y_center - a * x_center * x_center - b * x_center);
    let a = -center_slope / (x_upper - x_lower);
    let b = -2.0 * a * x_upper;
    let settling = parabola(a, b, y_upper - a * x_upper * x_upper - b * x_upper);
    let below = |edge: f64| binary(BinaryOp::Lt, x.clone(), constant(edge));
    choose(
        below(x_lower),
        constant(y_lower),
        choose(
            below(x_center),
            rising,
            choose(below(x_upper), settling, constant(y_upper)),
        ),
    )
}

/// `ilimit`: the voltage climit's law gives from its input between its
/// supplies drives its output through r_out_source while it sources and
/// r_out_sink while it sinks, blended across r_out_domain, and the current
/// is held within i_limit_source and i_limit_sink, rounded across
/// i_source_range and i_sink_range. The supply it draws on carries that
/// current, fading to none across the same range as the output's current
/// turns. An unconnected supply sits at ±1e6 V and carries nothing. Its
/// parameters are clamped to the code model's limits. The partials toward
/// the input and supplies are the law's own, where the code model's
/// inside climit's corners are a smoothed step instead.
pub(super) fn translate_ilimit(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "ilimit", "in", ports.input("in"))?;
    let (out_pos, out_neg) = ports.require(owner, "ilimit", "out", ports.conductance("out"))?;
    let supply = |port: &str| -> Result<Option<(String, String)>, SimulationError> {
        match ports.connection(port) {
            Some((_, PortConnection::Null)) | None => Ok(None),
            Some(_) => ports
                .require(owner, "ilimit", port, ports.conductance(port))
                .map(Some),
        }
    };
    let (pos_pwr, neg_pwr) = (supply("pos_pwr")?, supply("neg_pwr")?);
    let r_out_source = instance.param("r_out_source").clamp(1.0e-9, 1.0e9);
    let r_out_sink = instance.param("r_out_sink").clamp(1.0e-9, 1.0e9);
    let i_limit_source = instance.param("i_limit_source").max(1.0e-12);
    let i_limit_sink = instance.param("i_limit_sink").max(1.0e-12);
    let v_pwr_range = instance.param("v_pwr_range").max(1.0e-15);
    let i_source_range = instance.param("i_source_range").max(1.0e-15);
    let i_sink_range = instance.param("i_sink_range").max(1.0e-15);
    let r_out_domain = instance.param("r_out_domain").max(1.0e-15);
    let input = emitter.read(&input);
    let mut level = |pair: &Option<(String, String)>, unconnected: f64| match pair {
        Some((pos, neg)) => emitter.read(&Signal::Voltage {
            pos: pos.clone(),
            neg: neg.clone(),
        }),
        None => constant(unconnected),
    };
    let upper = level(&pos_pwr, 1.0e6);
    let lower = level(&neg_pwr, -1.0e6);
    let vout = emitter.read(&Signal::Voltage {
        pos: out_pos.clone(),
        neg: out_neg.clone(),
    });
    let raw = constant(instance.param("gain")) * (constant(instance.param("in_offset")) + input);
    // The voltage the input asks for, and below the output's unlimited
    // current, each sit on a hidden node that every law after it reads, so
    // no law is copied into each place it is read.
    let node = |emitter: &mut Emitter<'_>, role: &'static str, expression: Expr| {
        let node = emitter.hidden_name(role);
        let name = emitter.hidden_name("set");
        emitter.behavioral(
            name,
            CodeModelTranslationRole::Helper,
            &Drive::Voltage {
                pos: node.clone(),
                neg: "0".to_string(),
            },
            expression,
        );
        Expr::voltage(node)
    };
    let veq = node(
        emitter,
        "level",
        climit_law(raw, lower, upper, v_pwr_range, false),
    );
    let drop = veq - vout;
    let r_out = if r_out_source == r_out_sink {
        constant(r_out_source)
    } else {
        discontinuity(
            drop.clone(),
            -r_out_domain,
            r_out_sink,
            r_out_domain,
            r_out_source,
        )
    };
    // The node holds the current times r_out_source, in volts.
    let current =
        node(emitter, "current", constant(r_out_source) * (drop / r_out)) / constant(r_out_source);
    let below = |edge: f64| binary(BinaryOp::Lt, current.clone(), constant(edge));
    let above = |edge: f64| binary(BinaryOp::Gt, current.clone(), constant(edge));
    let at = |x0: f64, y0: f64, d: f64, lower: f64, upper: f64| {
        corner(
            &current,
            &constant(x0),
            &constant(y0),
            &constant(d),
            lower,
            upper,
        )
    };
    // The output's current, held within its limits.
    let limited = choose(
        below(0.0),
        choose(
            below(-i_limit_sink + i_sink_range),
            choose(
                below(-i_limit_sink - i_sink_range),
                constant(-i_limit_sink),
                at(-i_limit_sink, -i_limit_sink, i_sink_range, 0.0, 1.0),
            ),
            current.clone(),
        ),
        choose(
            above(i_limit_source - i_source_range),
            choose(
                above(i_limit_source + i_source_range),
                constant(i_limit_source),
                at(i_limit_source, i_limit_source, i_source_range, 1.0, 0.0),
            ),
            current.clone(),
        ),
    );
    // What each supply carries: the output's current while it flows that
    // supply's way, faded to none across the range as it turns.
    let sinking = choose(
        below(0.0),
        choose(
            below(-i_limit_sink + i_sink_range),
            limited.clone(),
            choose(
                above(-2.0 * i_sink_range),
                at(-i_sink_range, 0.0, i_sink_range, 1.0, 0.0),
                current.clone(),
            ),
        ),
        constant(0.0),
    );
    let sourcing = choose(
        below(0.0),
        constant(0.0),
        choose(
            above(i_limit_source - i_source_range),
            limited.clone(),
            choose(
                below(2.0 * i_source_range),
                at(i_source_range, 0.0, i_source_range, 0.0, 1.0),
                current,
            ),
        ),
    );
    emitter.drive_behavioral(
        &Drive::Current {
            pos: out_pos,
            neg: out_neg,
        },
        -limited,
    );
    for (pair, carried, role) in [(pos_pwr, sourcing, "source"), (neg_pwr, sinking, "sink")] {
        if let Some((pos, neg)) = pair {
            let name = emitter.hidden_name(role);
            emitter.behavioral(
                name,
                CodeModelTranslationRole::Helper,
                &Drive::Current { pos, neg },
                carried,
            );
        }
    }
    Ok(())
}

/// `hyst`: the output follows one of two legs of its input, each a ramp
/// from out_lower_limit to out_upper_limit across in_high − in_low, rounded
/// by ngspice's corners of half-width input_domain (that fraction of
/// in_high − in_low with `fraction`): the rising leg starts at in_low + hyst,
/// the falling one at in_low − hyst. Each leg is the code model's own chain
/// of branches, compared as it compares them, so a negative input_domain or
/// a falling ramp runs as ngspice runs it.
///
/// The leg is a two-valued state, held by an ideal switch on the input. It
/// turns on, onto the falling leg, where the rising leg takes its last
/// branch, past max(in_low, in_high) + hyst + |input_domain|, and off, onto
/// the rising leg, where the falling leg takes its last, below
/// min(in_low, in_high) − hyst − |input_domain|; between the two it holds,
/// so an input that turns back inside the band stays on its leg. Past
/// either edge both legs give the same output, so a change of leg leaves
/// the output where it is. The switch carries 1 A from a private node, which
/// reads 1 V on the falling leg and 2 V on the rising one, and the output
/// reads which. The switch changes at the first accepted point past an
/// edge, as the code model does, and the transient does not date its change,
/// which moves nothing. The code model starts on the leg its first
/// evaluation picks, at the solver's first iterate of zero: the falling leg
/// where in_high + hyst + input_domain is not above zero. The switch starts
/// there.
pub(super) fn translate_hyst(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "hyst", "in", ports.input("in"))?;
    let output = ports.require(owner, "hyst", "out", ports.output("out"))?;
    let (in_low, in_high) = (instance.param("in_low"), instance.param("in_high"));
    let hyst = instance.param("hyst").max(0.0);
    let (lower, upper) = (
        instance.param("out_lower_limit"),
        instance.param("out_upper_limit"),
    );
    let domain = finite(
        owner,
        "hyst",
        "input_domain times in_high - in_low",
        if instance.param("fraction") > 0.5 {
            instance.param("input_domain") * (in_high - in_low)
        } else {
            instance.param("input_domain")
        },
    )?;
    let slope = finite(
        owner,
        "hyst",
        "the output span over in_high - in_low",
        (upper - lower) / (in_high - in_low),
    )?;
    let (rise_linear, rise_zero) = (in_low + hyst, in_high + hyst);
    let (fall_linear, fall_zero) = (in_high - hyst, in_low - hyst);
    let on = rise_linear.max(rise_zero) + domain.abs();
    let off = fall_linear.min(fall_zero) - domain.abs();
    for (what, value) in [
        ("in_low + hyst", rise_linear),
        ("in_high + hyst", rise_zero),
        ("in_high - hyst", fall_linear),
        ("in_low - hyst", fall_zero),
        ("the upper edge of its band", on),
        ("the lower edge of its band", off),
    ] {
        finite(owner, "hyst", what, value)?;
    }
    let (threshold, hysteresis) = switch_band(off, on).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Code-model instance '{owner}' (hyst): in_low and in_high leave its band no width a \
             switch holds"
        ))
    })?;

    let control = emitter.control(&input);
    let x = match &control {
        Control::Voltage(pos, neg) if neg == "0" => Expr::voltage(pos.clone()),
        Control::Voltage(pos, neg) => Expr::voltage(pos.clone()) - Expr::voltage(neg.clone()),
        Control::Branch(branch) => Expr::current(branch.clone()),
    };
    let leg = emitter.hidden_name("leg");
    let bias = emitter.hidden_name("bias");
    emitter.push(
        bias,
        vec!["0".to_string(), leg.clone()],
        ElementKind::CurrentSource(SourceSpec::Dc(1.0)),
        CodeModelTranslationRole::Helper,
    );
    let switch = emitter.hidden_name("switch");
    // The code model's first evaluation reads its input at zero.
    let initial_state = Some(if 0.0 < rise_zero + domain {
        crate::netlist::SwitchState::Off
    } else {
        crate::netlist::SwitchState::On
    });
    let kind = match control {
        Control::Voltage(pos, neg) => ElementKind::VSwitch {
            control_pos: pos,
            control_neg: neg,
            model: switch.clone(),
            initial_state,
        },
        Control::Branch(branch) => ElementKind::ISwitch {
            control_element: branch,
            model: switch.clone(),
            initial_state,
        },
    };
    emitter.push(
        switch.clone(),
        vec![leg.clone(), "0".to_string()],
        kind,
        CodeModelTranslationRole::Helper,
    );
    emitter.switches.push((
        switch,
        TranslatedSwitch {
            threshold,
            hysteresis,
        },
    ));

    let below = |at: f64| binary(BinaryOp::Le, x.clone(), constant(at));
    let above = |at: f64| binary(BinaryOp::Ge, x.clone(), constant(at));
    let ramp = |from: f64| plus((x.clone() - constant(from)) * constant(slope), lower);
    let width = constant(domain);
    // The code model rounds a corner only where input_domain is positive;
    // otherwise no input reaches one.
    let rounded = domain > 0.0;
    let corner_at = |at: f64, level: f64, before: f64, after: f64| {
        corner(&x, &constant(at), &constant(level), &width, before, after)
    };
    let top = if rounded {
        choose(
            below(rise_zero + domain),
            corner_at(rise_zero, upper, slope, 0.0),
            constant(upper),
        )
    } else {
        constant(upper)
    };
    let mut rising = choose(below(rise_zero - domain), ramp(rise_linear), top);
    if rounded {
        rising = choose(
            below(rise_linear + domain),
            corner_at(rise_linear, lower, 0.0, slope),
            rising,
        );
    }
    let rising = choose(below(rise_linear - domain), constant(lower), rising);
    let bottom = if rounded {
        choose(
            above(fall_zero - domain),
            corner_at(fall_zero, lower, 0.0, slope),
            constant(lower),
        )
    } else {
        constant(lower)
    };
    let mut falling = choose(above(fall_zero + domain), ramp(fall_zero), bottom);
    if rounded {
        falling = choose(
            above(fall_linear - domain),
            corner_at(fall_linear, upper, slope, 0.0),
            falling,
        );
    }
    let falling = choose(above(fall_linear + domain), constant(upper), falling);
    let on_falling_leg = binary(BinaryOp::Lt, Expr::voltage(leg), constant(1.5));
    emitter.drive_behavioral(&output, choose(on_falling_leg, falling, rising));
    Ok(())
}

/// The threshold and hysteresis of an ideal switch whose band runs from
/// `lower` to `upper`: the switch sums them into its band's edges, and of
/// the doubles nearest the midpoint and the half-width, a pair whose sum
/// and difference are the two edges to the bit is taken where there is one.
/// `None` when no positive half-width is left.
fn switch_band(lower: f64, upper: f64) -> Option<(f64, f64)> {
    let (threshold, hysteresis) = (upper / 2.0 + lower / 2.0, upper / 2.0 - lower / 2.0);
    let near = |value: f64| {
        let (mut up, mut down) = (value, value);
        let mut values = vec![value];
        for _ in 0..4 {
            up = up.next_up();
            down = down.next_down();
            values.extend([up, down]);
        }
        values
    };
    let exact = near(threshold).into_iter().find_map(|t| {
        near(hysteresis)
            .into_iter()
            .find(|&h| h > 0.0 && t + h == upper && t - h == lower)
            .map(|h| (t, h))
    });
    exact.or((hysteresis > 0.0).then_some((threshold, hysteresis)))
}
