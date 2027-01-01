//! What a transient leaves undecided when it ended before its stop time.

use crate::calculator::ast::{BinaryOp, CalculatorExpr, UnaryOp};
use crate::calculator::catalogue::{self, ArgumentDefault, MeasureGroup};
use crate::number_format::fmt_si_significant;

/// A transient that ended before its stop time because its results had no
/// more room, and which of its checks read past the last row it kept.
///
/// Such a check has not held: the part it reads on was never solved. One that
/// is broken in the part that was solved stays broken.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutShort {
    /// The time of the last row kept.
    pub last_time: f64,
    /// The time the transient was to reach.
    pub stop_time: f64,
    /// The `.MEAS` cards that read on, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub measurements: Vec<String>,
    /// The `.ASSERT` reports that do, by their place among the run's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assertions: Vec<usize>,
}

impl CutShort {
    /// Why such a check is not decided, to stand inside a sentence;
    /// [`sentence`] says it alone.
    #[must_use]
    pub fn reason(&self) -> String {
        format!(
            "the transient stopped at {} of {}, because its results had no more room",
            fmt_si_significant(self.last_time, "s", 4),
            fmt_si_significant(self.stop_time, "s", 4),
        )
    }

    /// Whether the `.MEAS` card `name` reads past the last row kept.
    #[must_use]
    pub fn leaves_measurement_open(&self, name: &str) -> bool {
        self.measurements
            .iter()
            .any(|open| open.eq_ignore_ascii_case(name))
    }

    /// Whether the plan output `expression` reads past the last row kept.
    /// `found` says that it gave a number over the rows there are.
    #[must_use]
    pub fn leaves_output_open(&self, expression: &str, found: bool) -> bool {
        crate::calculator::spice_parser::try_parse(expression)
            .is_ok_and(|expression| self.leaves_open(&expression, found))
    }

    /// [`Self::leaves_output_open`] of an expression that was read already.
    #[must_use]
    pub fn leaves_open(&self, expression: &CalculatorExpr, found: bool) -> bool {
        !is_settled(expression, found, self.last_time)
    }
}

/// `reason`, a [`CutShort::reason`], as a sentence of its own.
#[must_use]
pub fn sentence(reason: &str) -> String {
    let mut letters = reason.chars();
    letters.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), letters.as_str())
    })
}

/// Why a value is not decided, as the line under the pointer says it, from a
/// [`CutShort::reason`].
#[must_use]
pub fn note(reason: &str) -> String {
    format!("Not decided: {reason}.")
}

/// `number`, which the run did not go far enough to decide, marked with the
/// word Verify says of it. The word stands first, so the number keeps its
/// place in a column set to the right.
#[must_use]
pub fn undecided(number: &str) -> String {
    format!("not decided \u{b7} {number}")
}

/// The measurements that end at an event they find: once found, nothing later
/// moves it, as long as no level is taken from the whole trace.
const EVENTS: [&str; 8] = [
    "cross",
    "rise",
    "fall",
    "slewRate",
    "delay",
    "pulseWidth",
    "period",
    "frequency",
];

/// Whether `expression` reads nothing after `last_time`.
fn is_settled(expression: &CalculatorExpr, found: bool, last_time: f64) -> bool {
    let settled = |expression: &CalculatorExpr| is_settled(expression, found, last_time);
    match expression {
        CalculatorExpr::Number(_)
        | CalculatorExpr::Keyword(_)
        | CalculatorExpr::Constant(_)
        | CalculatorExpr::WaveformRef { .. } => true,
        CalculatorExpr::UnaryOp { operand, .. } => settled(operand),
        CalculatorExpr::BinaryOp { left, right, .. } => settled(left) && settled(right),
        CalculatorExpr::FunctionCall { name, args } => {
            if !args.iter().all(settled) {
                return false;
            }
            let Some(measure) = catalogue::find(name) else {
                return true;
            };
            if measure.name == "yval" {
                return found
                    || args
                        .get(1)
                        .and_then(constant)
                        .is_some_and(|at| at <= last_time);
            }
            if EVENTS.contains(&measure.name) {
                return found
                    && measure
                        .arguments
                        .iter()
                        .skip(args.len())
                        .all(|omitted| !matches!(omitted.default, ArgumentDefault::Derived(_)));
            }
            matches!(measure.group, MeasureGroup::Levels | MeasureGroup::Spectrum)
                && args
                    .get(2)
                    .and_then(constant)
                    .is_some_and(|to| to <= last_time)
        }
    }
}

/// The number an argument is, when it is written as one.
fn constant(expression: &CalculatorExpr) -> Option<f64> {
    match expression {
        CalculatorExpr::Number(value) => Some(*value),
        CalculatorExpr::UnaryOp {
            op: UnaryOp::Neg,
            operand,
        } => constant(operand).map(|value| -value),
        CalculatorExpr::BinaryOp { op, left, right } => {
            let (left, right) = (constant(left)?, constant(right)?);
            match op {
                BinaryOp::Add => Some(left + right),
                BinaryOp::Sub => Some(left - right),
                BinaryOp::Mul => Some(left * right),
                BinaryOp::Div => Some(left / right),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::CutShort;

    #[test]
    fn an_output_is_open_when_it_reads_past_the_last_row() {
        let cut = CutShort {
            last_time: 3.0e-3,
            stop_time: 10.0e-3,
            measurements: Vec::new(),
            assertions: Vec::new(),
        };
        for (expression, found, open) in [
            ("max(V(out))", true, true),
            ("max(V(out), 0, 2m)", true, false),
            ("max(V(out), 0, 5m)", true, true),
            ("pp(V(out), 1m, 1m+1m)*2", true, false),
            ("yval(V(out), 1m)", true, false),
            ("yval(V(out), 5m)", false, true),
            ("cross(V(out), 0.5)", true, false),
            ("cross(V(out), 0.5)", false, true),
            ("cross(V(out), 0.5*max(V(out)))", true, true),
            ("period(V(clk), 4, 0.5)", true, false),
            ("period(V(clk))", true, true),
            ("overshoot(V(out))", true, true),
            ("V(out)", false, false),
        ] {
            assert_eq!(
                cut.leaves_output_open(expression, found),
                open,
                "{expression}"
            );
        }
    }
}
