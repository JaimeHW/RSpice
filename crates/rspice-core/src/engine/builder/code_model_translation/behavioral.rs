//! Translations onto behavioural sources.
//!
//! A code model whose output is an algebraic function of its inputs becomes
//! one B source, named and connected as the A-card's output. Its expression
//! follows the code model's branches one for one, so its value is the code
//! model's, and its partials are the expression's own derivatives.
//!
//! The text means the same under every expression dialect: numbers are
//! written in full, and only arithmetic, comparisons, `&&`, `? :`, `V()` and
//! `I()` appear, never `^` or a logarithm.

use super::*;
use crate::expr::{Expr, parse_expression_strict};

/// `value` as an operand that reads back as the same double. Callers pass
/// finite values only.
fn number(value: f64) -> String {
    debug_assert!(value.is_finite(), "{value} has no literal");
    if value.is_sign_negative() {
        format!("(-{:e})", -value)
    } else {
        format!("{value:e}")
    }
}

/// `+value`, or nothing for zero.
fn plus(value: f64) -> String {
    if value == 0.0 {
        String::new()
    } else {
        format!("+{}", number(value))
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

/// Whether `probe(name)` reads back as `name` itself.
fn spells(probe: char, name: &str) -> bool {
    match parse_expression_strict(&format!("{probe}({name})")) {
        Ok(Expr::NodeVoltage(read) | Expr::BranchCurrent(read)) => read == name,
        _ => false,
    }
}

/// ngspice's `cm_smooth_corner`: the parabola tangent to the line of slope
/// `lower` through (x0, y0) at x0 − d and to the line of slope `upper` at
/// x0 + d. It is written y0 + lower·(x − x0) + (upper − lower)·u²/(4d) with
/// u = x − x0 + d, which keeps its rounding near the corner wherever the
/// corner is.
fn corner(x: &str, x0: &str, y0: &str, d: &str, lower: f64, upper: f64) -> String {
    let u = format!("({x}-{x0}+{d})");
    let linear = if lower == 0.0 {
        String::new()
    } else {
        format!("+{}*({x}-{x0})", number(lower))
    };
    format!("({y0}{linear}+{}*{u}*{u}/(4*{d}))", number(upper - lower))
}

impl Emitter<'_> {
    /// The expression that reads `signal`, or `None` when a name it needs is
    /// one no expression can spell. A deck node or branch whose name an
    /// expression cannot spell is read through a unity buffer onto a private
    /// node.
    fn read(&mut self, signal: &Signal) -> Option<String> {
        let kind = match signal {
            Signal::Voltage { pos, neg } => {
                if spells('V', pos) && (neg == "0" || spells('V', neg)) {
                    return Some(if neg == "0" {
                        format!("V({pos})")
                    } else {
                        format!("V({pos},{neg})")
                    });
                }
                ElementKind::Vcvs {
                    gain: 1.0,
                    gain_expr: None,
                    control_nodes: (pos.clone(), neg.clone()),
                }
            }
            Signal::Branch(name) => {
                if spells('I', name) {
                    return Some(format!("I({name})"));
                }
                ElementKind::Ccvs {
                    transresistance: 1.0,
                    transresistance_expr: None,
                    control_element: name.clone(),
                }
            }
            Signal::SensedCurrent { .. } => {
                let Control::Branch(sense) = self.control(signal) else {
                    return None;
                };
                return spells('I', &sense).then(|| format!("I({sense})"));
            }
        };
        let node = self.hidden_name("in");
        let buffer = self.hidden_name("buffer");
        self.push(
            buffer,
            vec![node.clone(), "0".to_string()],
            kind,
            CodeModelTranslationRole::Helper,
        );
        spells('V', &node).then(|| format!("V({node})"))
    }

    /// Drive `output` with `expression`: the principal element.
    fn drive_behavioral(&mut self, output: &Drive, expression: String) {
        let (pos, neg, kind) = match output {
            Drive::Voltage { pos, neg } => (
                pos,
                neg,
                ElementKind::BehavioralVoltage {
                    expression,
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
                    expression,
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
) -> Result<bool, SimulationError> {
    let owner = emitter.owner;
    let inputs = ports.require(owner, "mult", "in", ports.vector_input("in"))?;
    let output = ports.require(owner, "mult", "out", ports.output("out"))?;
    let in_gain = instance.real_vector_param("in_gain").unwrap_or(&[]);
    let in_offset = instance.real_vector_param("in_offset").unwrap_or(&[]);
    let mut scale = 1.0;
    let mut factors = Vec::with_capacity(inputs.len());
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
        let Some(read) = emitter.read(input) else {
            return Ok(false);
        };
        factors.push(format!("({read}{})", plus(offset)));
    }
    let scale = finite(
        owner,
        "mult",
        "the product of its gains",
        scale * instance.param("out_gain"),
    )?;
    let expression = format!(
        "{}*{}{}",
        factors.join("*"),
        number(scale),
        plus(instance.param("out_offset"))
    );
    emitter.drive_behavioral(&output, expression);
    Ok(true)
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
) -> Result<bool, SimulationError> {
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
    let (Some(num), Some(den)) = (emitter.read(&num), emitter.read(&den)) else {
        return Ok(false);
    };
    let n = format!(
        "(({num}{})*{})",
        plus(instance.param("num_offset")),
        number(instance.param("num_gain"))
    );
    let d = format!(
        "(({den}{})*{})",
        plus(instance.param("den_offset")),
        number(instance.param("den_gain"))
    );
    let (positive, negative) = if domain > 0.0 {
        let width = number(domain);
        (
            format!(
                "({d}>{} ? {} : {})",
                number(lower),
                corner(&d, &number(limit), &number(limit), &width, 0.0, 1.0),
                number(limit)
            ),
            format!(
                "({d}<{} ? {} : {})",
                number(-lower),
                corner(&d, &number(-limit), &number(-limit), &width, 0.0, 1.0),
                number(-limit)
            ),
        )
    } else {
        (number(limit), number(-limit))
    };
    let held = format!(
        "(({d}<{} && {d}>=0) ? {positive} : (({d}>{} && {d}<0) ? {negative} : {d}))",
        number(upper),
        number(-upper)
    );
    let expression = format!(
        "{n}*{}/{held}{}",
        number(instance.param("out_gain")),
        plus(instance.param("out_offset"))
    );
    emitter.drive_behavioral(&output, expression);
    Ok(true)
}

/// `limit`: out = gain·(in_offset + in), held between out_lower_limit and
/// out_upper_limit through ngspice's corners of half-width limit_range (a
/// fraction of the span with `fraction`). A range of zero or less leaves
/// hard limits at thresholds the range still moves.
pub(super) fn translate_limit(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &XspiceInstance,
) -> Result<bool, SimulationError> {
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
    let Some(read) = emitter.read(&input) else {
        return Ok(false);
    };
    let raw = format!(
        "({}*({}+{read}))",
        number(instance.param("gain")),
        number(instance.param("in_offset"))
    );
    let (low_text, high_text, width) = (number(low), number(high), number(range));
    let (below, above) = if range > 0.0 {
        (
            format!(
                "({raw}>{} ? {} : {low_text})",
                number(low - range),
                corner(&raw, &low_text, &low_text, &width, 0.0, 1.0)
            ),
            format!(
                "({raw}<{} ? {} : {high_text})",
                number(high + range),
                corner(&raw, &high_text, &high_text, &width, 1.0, 0.0)
            ),
        )
    } else {
        (low_text, high_text)
    };
    let expression = format!(
        "({raw}<{} ? {below} : ({raw}>{} ? {above} : {raw}))",
        number(low + range),
        number(high - range)
    );
    emitter.drive_behavioral(&output, expression);
    Ok(true)
}

/// `climit`: `limit` with its limits read from inputs, cntl_lower +
/// lower_delta and cntl_upper − upper_delta, and its range a fraction of
/// their span with `fraction`. Limits that leave no linear range give 0, as
/// the code model does. The partials toward the controls are the
/// expression's own; ngspice's inside the corners are an approximation.
pub(super) fn translate_climit(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &XspiceInstance,
) -> Result<bool, SimulationError> {
    let owner = emitter.owner;
    let input = ports.require(owner, "climit", "in", ports.input("in"))?;
    let upper = ports.require(owner, "climit", "cntl_upper", ports.input("cntl_upper"))?;
    let lower = ports.require(owner, "climit", "cntl_lower", ports.input("cntl_lower"))?;
    let output = ports.require(owner, "climit", "out", ports.output("out"))?;
    let (Some(input), Some(upper), Some(lower)) = (
        emitter.read(&input),
        emitter.read(&upper),
        emitter.read(&lower),
    ) else {
        return Ok(false);
    };
    let raw = format!(
        "({}*({}+{input}))",
        number(instance.param("gain")),
        number(instance.param("in_offset"))
    );
    let low = format!("({lower}{})", plus(instance.param("lower_delta")));
    let high = format!("({upper}-{})", number(instance.param("upper_delta")));
    let limit_range = instance.param("limit_range");
    let fraction = instance.param("fraction") > 0.5;
    let range = if fraction {
        format!("({}*({high}-{low}))", number(limit_range))
    } else {
        number(limit_range)
    };
    let threshold_upper = format!("({high}-{range})");
    let threshold_lower = format!("({low}+{range})");
    let (below, above) = if fraction || limit_range > 0.0 {
        let positive = if fraction {
            format!(" && {range}>0")
        } else {
            String::new()
        };
        (
            format!(
                "(({raw}>{low}-{range}{positive}) ? {} : {low})",
                corner(&raw, &low, &low, &range, 0.0, 1.0)
            ),
            format!(
                "(({raw}<{high}+{range}{positive}) ? {} : {high})",
                corner(&raw, &high, &high, &range, 1.0, 0.0)
            ),
        )
    } else {
        (low.clone(), high.clone())
    };
    let expression = format!(
        "({threshold_upper}<{threshold_lower} ? 0 : ({raw}<{threshold_lower} ? {below} : \
         ({raw}>{threshold_upper} ? {above} : {raw})))"
    );
    emitter.drive_behavioral(&output, expression);
    Ok(true)
}
