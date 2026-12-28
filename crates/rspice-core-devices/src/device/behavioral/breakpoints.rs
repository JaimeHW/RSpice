//! Bounded event scheduling in the behavioral evaluator's resolved environment.

use super::periodicity::{affine_time_coordinate, needs_time_features, polynomial_exponent};
use super::*;
use crate::abort_signal::AbortSignal;
use crate::expr::{
    LookupInterpolation, TimeEnclosure, TimeInterval, compile_time_expression, constant_value,
};
use crate::numerics::integration::{BreakpointManager, FormulaInstant};
use crate::resource::{ResourceKind, ResourceLimitError};
use std::collections::{BTreeMap, BTreeSet};

mod features;

#[derive(Debug, Error)]
#[doc(hidden)]
pub enum BehavioralBreakpointError {
    #[error("behavioral source-event collection was cancelled")]
    Aborted,
    #[error(transparent)]
    Resource(#[from] ResourceLimitError),
    #[error("behavioral source-event schedule is invalid: {0}")]
    Invalid(&'static str),
    /// The schedule's table could not be reserved: its size came from the
    /// source's own period and the run's window, and the allocator refused it.
    #[error(
        "Unable to allocate the behavioral source-event schedule: {bytes} bytes were needed: {source}"
    )]
    Allocation {
        bytes: usize,
        #[source]
        source: std::collections::TryReserveError,
    },
}

/// An affine clock, optionally reduced by floating remainder and transformed
/// again. Keeping the remainder explicit preserves negative-time semantics.
#[derive(Clone, Copy)]
struct TimeCoordinate {
    rate: Value,
    offset: Value,
    modulus: Option<Value>,
    scale: Value,
    shift: Value,
}

pub(super) fn has_exact_table_clock(input: &Expr, context: &Context<'_>) -> bool {
    TimeCoordinate::from_expr(input, context).is_some()
}

fn affine_preimage(value: Value, offset: Value, rate: Value) -> Value {
    let difference = value - offset;
    if difference.is_infinite() && value.is_finite() && offset.is_finite() {
        // Opposite finite endpoints can overflow before division even when
        // their time separation is ordinary (e.g. -1e308 to +1e308 at 1e308/s).
        ((0.5 * value - 0.5 * offset) / rate) * 2.0
    } else {
        difference / rate
    }
}

impl TimeCoordinate {
    fn from_expr(expr: &Expr, context: &Context<'_>) -> Option<Self> {
        if let Some((rate, offset)) = affine_time_coordinate(expr, context) {
            return Some(Self {
                rate,
                offset,
                modulus: None,
                scale: 1.0,
                shift: 0.0,
            });
        }
        let transformed = |input: &Expr, scale: Value, shift: Value| {
            let mut coordinate = Self::from_expr(input, context)?;
            coordinate.scale *= scale;
            coordinate.shift = coordinate.shift * scale + shift;
            (coordinate.scale.is_finite() && coordinate.shift.is_finite()).then_some(coordinate)
        };
        let modulo = |input: &Expr, divisor: &Expr| {
            let mut coordinate = Self::from_expr(input, context)?;
            let modulus = constant_value(divisor, context)?.abs();
            if coordinate.modulus.is_some() || modulus == 0.0 {
                return None;
            }
            coordinate.offset = coordinate.offset * coordinate.scale + coordinate.shift;
            coordinate.rate *= coordinate.scale;
            coordinate.modulus = Some(modulus);
            coordinate.scale = 1.0;
            coordinate.shift = 0.0;
            Some(coordinate)
        };
        match expr {
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => transformed(operand, -1.0, 0.0),
            Expr::Binary {
                op: BinaryOp::Mod,
                left,
                right,
            } => modulo(left, right),
            Expr::Function {
                func: Function::Mod,
                args,
            } if args.len() == 2 => modulo(&args[0], &args[1]),
            Expr::Binary { op, left, right } => {
                if let Some(value) = constant_value(right, context) {
                    match op {
                        BinaryOp::Add => transformed(left, 1.0, value),
                        BinaryOp::Sub => transformed(left, 1.0, -value),
                        BinaryOp::Mul => transformed(left, value, 0.0),
                        BinaryOp::Div if value != 0.0 => transformed(left, 1.0 / value, 0.0),
                        _ => None,
                    }
                } else if let Some(value) = constant_value(left, context) {
                    match op {
                        BinaryOp::Add => transformed(right, 1.0, value),
                        BinaryOp::Sub => transformed(right, -1.0, value),
                        BinaryOp::Mul => transformed(right, value, 0.0),
                        _ => None,
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn visit(
        &self,
        target: Value,
        schedule: &mut EventSchedule<'_>,
    ) -> Result<(), BehavioralBreakpointError> {
        if self.rate == 0.0 || self.scale == 0.0 {
            return Ok(());
        }
        let target = affine_preimage(target, self.shift, self.scale);
        let Some(modulus) = self.modulus else {
            let end = self.rate.mul_add(schedule.tstop, self.offset);
            if target < self.offset.min(end) || target > self.offset.max(end) {
                return Ok(());
            }
            return schedule.add(affine_preimage(target, self.offset, self.rate));
        };
        // Floating remainder has the dividend's sign and never reaches either
        // modulus endpoint. Both one-sided endpoints are covered by resets.
        if target <= -modulus || target >= modulus {
            return Ok(());
        }
        schedule.periodic_coordinate(self.rate, self.offset, target, modulus, true, 0.0)
    }
}

struct EventSchedule<'a> {
    tstop: Value,
    abort: &'a dyn AbortSignal,
    max_values: usize,
    physical_corners: bool,
    /// What the instants now being derived are.
    kind: FormulaInstant,
    /// Whether every operation around the part of the formula being searched
    /// has its own corners derived ([`derives_own_corners`]).
    enclosing_corners_derived: bool,
    // Nonnegative finite event times have the same bit and numeric ordering.
    // One ordered union avoids quadratic Vec insertion for interleaved clocks.
    events: BTreeMap<u64, FormulaInstant>,
}

impl EventSchedule<'_> {
    fn periodic_coordinate(
        &mut self,
        rate: Value,
        offset: Value,
        target: Value,
        modulus: Value,
        signed_remainder: bool,
        time_start: Value,
    ) -> Result<(), BehavioralBreakpointError> {
        if rate == 0.0 || time_start > self.tstop {
            return Ok(());
        }
        let end = rate.mul_add(self.tstop, offset);
        let start = rate.mul_add(time_start, offset);
        let mut first = ((start.min(end) - target) / modulus).ceil() - 1.0;
        let mut last = ((start.max(end) - target) / modulus).floor() + 1.0;
        if signed_remainder && target > 0.0 {
            first = first.max(0.0);
        }
        if signed_remainder && target < 0.0 {
            last = last.min(0.0);
        }
        if !first.is_finite()
            || !last.is_finite()
            || first.abs().max(last.abs()) >= (1_u64 << 53) as Value
        {
            return Err(BehavioralBreakpointError::Invalid(
                "periodic clock cycle indices are not representable",
            ));
        }
        let count = (last - first + 1.0).max(0.0);
        self.reserve_cycles(count)?;
        for index in 0..count as usize {
            self.poll()?;
            let coordinate = modulus.mul_add(first + index as Value, target);
            if coordinate < start.min(end) || coordinate > start.max(end) {
                continue;
            }
            self.add(affine_preimage(coordinate, offset, rate))?;
        }
        Ok(())
    }
    fn poll(&self) -> Result<(), BehavioralBreakpointError> {
        if self.abort.is_aborted() {
            Err(BehavioralBreakpointError::Aborted)
        } else {
            Ok(())
        }
    }

    /// Refuse, before enumerating it, a periodic clock with more cycles than
    /// the event policy holds or than the allocator can table. Every cycle
    /// inside the window adds a distinct time, and the count includes one
    /// padding index at each end; times shared with other sources are not
    /// counted, so the per-event check stays authoritative for the union.
    /// Nothing else bounds the count: the schedule spans as many periods as
    /// the run does.
    fn reserve_cycles(&self, cycles: Value) -> Result<(), BehavioralBreakpointError> {
        // A float-to-integer cast saturates, so an unbounded count is refused.
        let cycles = if cycles.is_nan() { 0 } else { cycles as usize };
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            cycles.saturating_sub(2),
            self.max_values,
        )?;
        // Ask the allocator for the table before filling it, so a schedule
        // this machine cannot hold is a typed failure, not an abort.
        let mut table: Vec<u64> = Vec::new();
        table
            .try_reserve_exact(cycles)
            .map_err(|source| BehavioralBreakpointError::Allocation {
                bytes: cycles.saturating_mul(std::mem::size_of::<u64>()),
                source,
            })
    }

    fn add(&mut self, time: Value) -> Result<(), BehavioralBreakpointError> {
        self.add_as(self.kind, time)
    }

    /// Add `time`, which is a corner if any part of the formula has one there.
    fn add_as(
        &mut self,
        kind: FormulaInstant,
        time: Value,
    ) -> Result<(), BehavioralBreakpointError> {
        self.poll()?;
        if !time.is_finite() {
            return Err(BehavioralBreakpointError::Invalid(
                "an event time is not finite",
            ));
        }
        if (0.0..=self.tstop).contains(&time) {
            let bits = if time == 0.0 { 0 } else { time.to_bits() };
            let held = self.events.entry(bits).or_insert(kind);
            *held = kind.max(*held);
            ResourceLimitError::ensure(
                ResourceKind::ResultValues,
                self.events.len(),
                self.max_values,
            )?;
        }
        Ok(())
    }

    fn repeat(
        &mut self,
        first: Value,
        period: Option<Value>,
    ) -> Result<(), BehavioralBreakpointError> {
        let Some(period) = period else {
            return self.add(first);
        };
        let first = if first < 0.0 {
            first.rem_euclid(period)
        } else {
            first
        };
        self.reserve_cycles((self.tstop - first) / period)?;
        let mut previous = None;
        for cycle in 0usize.. {
            self.poll()?;
            let time = period.mul_add(cycle as Value, first);
            if time > self.tstop {
                return Ok(());
            }
            if previous.is_some_and(|previous| time <= previous) {
                return Err(BehavioralBreakpointError::Invalid(
                    "pulse period cannot advance the event clock",
                ));
            }
            self.add(time)?;
            previous = Some(time);
        }
        unreachable!("the cycle loop returns past the stop time")
    }

    fn table(
        &mut self,
        input: &Expr,
        points: impl IntoIterator<Item = (Value, Value)>,
        context: &Context<'_>,
    ) -> Result<(), BehavioralBreakpointError> {
        let events =
            crate::numerics::pwl_event_points(points, !self.physical_corners).map(|(knot, _)| knot);
        self.knots(input, events, context)
    }

    /// Land on each of `knots` of a table that `input`, a clock, reads.
    fn knots(
        &mut self,
        input: &Expr,
        knots: impl IntoIterator<Item = Value>,
        context: &Context<'_>,
    ) -> Result<(), BehavioralBreakpointError> {
        let Some(coordinate) = TimeCoordinate::from_expr(input, context) else {
            return Ok(());
        };
        for knot in knots {
            self.poll()?;
            coordinate.visit(knot, self)?;
        }
        if coordinate.modulus.is_some() {
            // The remainder resets even when no table knot lies at zero.
            coordinate.visit(coordinate.shift, self)?;
        }
        Ok(())
    }

    /// Add the times `expr` names. Returns whether every corner of it is one
    /// of them, so that a time one of its smooth operations names is a sample.
    fn expression(
        &mut self,
        expr: &Expr,
        context: &Context<'_>,
        features: bool,
    ) -> Result<bool, BehavioralBreakpointError> {
        self.poll()?;
        let own = features && derives_own_corners(expr, context);
        let derived =
            self.within(own, |schedule| schedule.operands(expr, context, features))? && own;
        if features {
            self.temporal_features(expr, context, derived)?;
        }
        Ok(derived)
    }

    /// Search an operand of an operation whose own corners are `derived`.
    fn within<T>(
        &mut self,
        derived: bool,
        search: impl FnOnce(&mut Self) -> Result<T, BehavioralBreakpointError>,
    ) -> Result<T, BehavioralBreakpointError> {
        let enclosing = self.enclosing_corners_derived;
        self.enclosing_corners_derived &= derived;
        let found = search(self);
        self.enclosing_corners_derived = enclosing;
        found
    }

    /// Add the times of a waveform or table `expr`, then those its operands
    /// name. Returns whether every corner of the operands is one of them.
    fn operands(
        &mut self,
        expr: &Expr,
        context: &Context<'_>,
        features: bool,
    ) -> Result<bool, BehavioralBreakpointError> {
        let mut derived = true;
        match expr {
            Expr::Function { func, args } => {
                match func {
                    Function::Table | Function::Pwl if !args.is_empty() => {
                        let points = args[1..].chunks_exact(2).filter_map(|pair| {
                            Some((
                                constant_value(&pair[0], context)?,
                                constant_value(&pair[1], context).unwrap_or(Value::NAN),
                            ))
                        });
                        self.table(&args[0], points, context)?;
                    }
                    Function::SpicePulse | Function::SpiceSin | Function::SpiceExp => {
                        let values = args
                            .iter()
                            .map(|arg| constant_value(arg, context))
                            .collect::<Option<Vec<_>>>();
                        if let Some(values) = values {
                            match func {
                                Function::SpicePulse if (1..=7).contains(&values.len()) => {
                                    let [v1, v2, delay, rise, fall, width, period] =
                                        crate::expr::spice_waveform_parameters(&values);
                                    if v1 != v2 {
                                        let period = (period > 0.0).then_some(period);
                                        for offset in [0.0, rise, rise + width, rise + width + fall]
                                        {
                                            if offset >= 0.0
                                                && period.is_none_or(|period| offset < period)
                                            {
                                                self.repeat(delay + offset, period)?;
                                            }
                                        }
                                    }
                                }
                                Function::SpiceSin if (3..=6).contains(&values.len()) => {
                                    let [_, _, _, delay, _, _] =
                                        crate::expr::spice_waveform_parameters(&values);
                                    self.add(delay)?;
                                }
                                Function::SpiceExp if (2..=6).contains(&values.len()) => {
                                    let [_, _, delay1, _, delay2, _] =
                                        crate::expr::spice_exp_parameters(&values);
                                    self.add(delay1)?;
                                    self.add(delay2)?;
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                for arg in args {
                    derived &= self.expression(arg, context, features)?;
                }
            }
            Expr::Unary { operand, .. } => derived = self.expression(operand, context, features)?,
            Expr::Binary { op, left, right } => {
                derived = self.expression(left, context, features)?;
                // A quotient has a pole where its divisor is zero.
                let defined = !features || *op != BinaryOp::Div || !self.may_vanish(right, context);
                derived &= self.within(defined, |schedule| {
                    schedule.expression(right, context, features)
                })?;
            }
            Expr::LookupTable { input, table } => {
                if let LookupInterpolation::Smoothed(law) = &table.interpolation {
                    // pwlts lands on each corner's edges and its point.
                    self.knots(input, law.breakpoints().iter().copied(), context)?;
                } else if table.transient_breakpoints {
                    self.table(input, table.points.iter().copied(), context)?;
                }
                derived = self.expression(input, context, features)?;
            }
            _ => {}
        }
        Ok(derived)
    }

    /// Whether `divisor`, where it depends on time alone, can be zero before
    /// the stop time. One that reads the circuit has its zeros where the
    /// solution puts them, at no time its formula names.
    fn may_vanish(&self, divisor: &Expr, context: &Context<'_>) -> bool {
        let program = compile_time_expression(divisor, context);
        let window = TimeInterval {
            lower: 0.0,
            upper: self.tstop,
        };
        TimeEnclosure::new(&program, self.tstop).is_some_and(|mut bounds| {
            bounds
                .evaluate(window, context)
                .is_none_or(|domain| domain.value.contains(0.0))
        })
    }
}

/// Whether the corners an operation adds to smooth operands are all among the
/// times the search finds.
///
/// Where they are not, as for `floor` or `limit`, a time the operand names may
/// be the operation's own step or change of slope, so it stays a corner.
fn derives_own_corners(expr: &Expr, context: &Context<'_>) -> bool {
    let derived = match expr {
        Expr::Unary { op, operand } => *op == UnaryOp::Neg || is_condition(operand),
        Expr::Binary { op, left, right } => match op {
            BinaryOp::And | BinaryOp::Or => is_condition(left) && is_condition(right),
            BinaryOp::Pow => polynomial_exponent(Function::Pow, right, context).is_some(),
            BinaryOp::Mod => false,
            _ => true,
        },
        Expr::LookupTable { input, table } => {
            (table.transient_breakpoints
                || matches!(table.interpolation, LookupInterpolation::Smoothed(_)))
                && has_exact_table_clock(input, context)
        }
        Expr::Function { func, args } => match func {
            Function::Abs
            | Function::Sqrt
            | Function::Exp
            | Function::Log
            | Function::Ln
            | Function::Log10
            | Function::Sin
            | Function::Cos
            | Function::Tan
            | Function::Asin
            | Function::Acos
            | Function::Atan
            | Function::Atan2
            | Function::Sinh
            | Function::Cosh
            | Function::Tanh
            | Function::Asinh
            | Function::Acosh
            | Function::Atanh
            | Function::Sqr
            | Function::Min
            | Function::Max
            | Function::Sign
            | Function::Uramp
            | Function::Stp
            | Function::Ustep
            | Function::Eq0
            | Function::Ne0
            | Function::Gt0
            | Function::Lt0
            | Function::Ge0
            | Function::Le0
            | Function::Sdt => true,
            // Its wraps are the solution's, at no time the formula names.
            Function::IdtMod => true,
            Function::Pow | Function::Pwr | Function::Pwrs => args
                .get(1)
                .is_some_and(|exponent| polynomial_exponent(*func, exponent, context).is_some()),
            Function::If => args.first().is_some_and(is_condition),
            Function::Table | Function::Pwl => args
                .first()
                .is_some_and(|input| has_exact_table_clock(input, context)),
            Function::SpicePulse
            | Function::SpiceSin
            | Function::SpiceExp
            | Function::SpiceSffm => args
                .iter()
                .all(|arg| constant_value(arg, context).is_some()),
            _ => false,
        },
        _ => true,
    };
    derived || constant_value(expr, context).is_some()
}

/// Whether `expr` is a truth value that changes only where one of its
/// comparisons does. The sign of an ordinary value is a comparison with zero
/// the search does not derive.
fn is_condition(expr: &Expr) -> bool {
    match expr {
        Expr::Unary {
            op: UnaryOp::Not,
            operand,
        } => is_condition(operand),
        Expr::Binary { op, left, right } => match op {
            BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge
            | BinaryOp::Eq
            | BinaryOp::Ne => true,
            BinaryOp::And | BinaryOp::Or => is_condition(left) && is_condition(right),
            _ => false,
        },
        _ => false,
    }
}

impl BehavioralSources {
    /// The single-input view of the affine comparison visitor.
    #[doc(hidden)]
    pub fn visit_voltage_thresholds(&self, mut emit: impl FnMut(usize, Value, bool)) {
        self.visit_affine_voltage_thresholds(|terms, level, inclusive| {
            if let &[(node, weight)] = terms
                && weight != 0.0
                && (level / weight).is_finite()
            {
                emit(node, level / weight, inclusive ^ (weight < 0.0));
            }
        });
    }

    /// Visit each affine voltage comparison or knot, including those under
    /// an inactive IF. The sum of the weighted voltage inputs is compared to
    /// the level. The flag says whether equality belongs on the high side.
    /// The circuit determines which of these voltages are known before Newton.
    #[doc(hidden)]
    pub fn visit_affine_voltage_thresholds(
        &self,
        mut emit: impl FnMut(&[(usize, Value)], Value, bool),
    ) {
        self.visit_affine_voltage_groups(|terms, levels| {
            for (level, inclusive) in levels {
                emit(terms, level, inclusive);
            }
        });
    }

    /// Resolve a table's control once, before reading any of its knots.
    /// A control the circuit cannot predict leaves the iterator untouched.
    #[doc(hidden)]
    pub fn visit_affine_voltage_groups(
        &self,
        mut group: impl FnMut(&[(usize, Value)], &mut dyn Iterator<Item = (Value, bool)>),
    ) {
        // Accumulate the voltage terms of scale * expr and return the
        // constant part. Do not linearize a dynamic multiplier or divisor.
        fn affine(
            expr: &Expr,
            context: &Context<'_>,
            scale: Value,
            resolve: &impl Fn(&str) -> Option<Option<usize>>,
            terms: &mut Vec<(usize, Value)>,
        ) -> Option<Value> {
            if !scale.is_finite() {
                return None;
            }
            match expr {
                Expr::NodeVoltage(name) => {
                    if let Some(node) = resolve(name)? {
                        terms.push((node, scale));
                    }
                    Some(0.0)
                }
                Expr::Const(v) => Some(v * scale),
                Expr::Unary {
                    op: UnaryOp::Neg,
                    operand,
                } => affine(operand, context, -scale, resolve, terms),
                Expr::Binary { op, left, right } => match op {
                    BinaryOp::Add | BinaryOp::Sub => {
                        let sign = if *op == BinaryOp::Sub { -scale } else { scale };
                        Some(
                            affine(left, context, scale, resolve, terms)?
                                + affine(right, context, sign, resolve, terms)?,
                        )
                    }
                    BinaryOp::Mul => {
                        if let Some(v) = constant_value(left, context) {
                            affine(right, context, scale * v, resolve, terms)
                        } else {
                            affine(
                                left,
                                context,
                                scale * constant_value(right, context)?,
                                resolve,
                                terms,
                            )
                        }
                    }
                    BinaryOp::Div => {
                        let v = constant_value(right, context)?;
                        if v == 0.0 {
                            return None;
                        }
                        affine(left, context, scale / v, resolve, terms)
                    }
                    _ => Some(scale * constant_value(expr, context)?),
                },
                _ => Some(scale * constant_value(expr, context)?),
            }
        }
        // A magnitude comparison with a fixed bound has up to two affine
        // preimages. Only a real square has the same root on both sides
        // of zero; PWR and PWRS can preserve the sign in some dialects.
        fn magnitude<'a>(expr: &'a Expr, context: &Context<'_>) -> Option<(&'a Expr, Function)> {
            match expr {
                Expr::Function { func, args } => match (*func, args.as_slice()) {
                    (Function::Abs | Function::Sqr, [input]) => Some((input, *func)),
                    (Function::Pow | Function::Pwr, [input, exponent])
                        if polynomial_exponent(*func, exponent, context) == Some(2.0) =>
                    {
                        Some((input, Function::Sqr))
                    }
                    _ => None,
                },
                Expr::Binary {
                    op: BinaryOp::Pow,
                    left,
                    right,
                } if polynomial_exponent(Function::Pow, right, context) == Some(2.0) => {
                    Some((left, Function::Sqr))
                }
                Expr::Binary {
                    op: BinaryOp::Mul,
                    left,
                    right,
                } if left == right => Some((left, Function::Sqr)),
                _ => None,
            }
        }
        fn magnitude_levels(
            func: Function,
            offset: Value,
            level: Value,
            inclusive: bool,
        ) -> impl Iterator<Item = (Value, bool)> {
            let root = if func == Function::Sqr {
                level.sqrt()
            } else {
                level
            };
            // The rounded root can fall just inside or outside the window.
            // Test the source arithmetic before bracketing its transition.
            // The decreasing branch reverses which side owns equality.
            [(-root - offset, true), (root - offset, false)]
                .into_iter()
                .filter_map(move |(value, decreasing)| {
                    if level < 0.0 || (level == 0.0 && inclusive) || !value.is_finite() {
                        return None;
                    }
                    let x = value + offset;
                    let actual = if func == Function::Sqr {
                        x * x
                    } else {
                        x.abs()
                    };
                    let high = actual > level || (actual == level && inclusive);
                    Some((value, high ^ decreasing))
                })
        }
        enum Boundary<'a> {
            Comparison(BinaryOp, &'a Expr, &'a Expr),
            Table(&'a Expr, &'a crate::expr::LookupTable),
        }
        fn visit(expr: &Expr, inspect: &mut impl FnMut(Boundary<'_>)) {
            let mut test = |op, a: &Expr, b: &Expr| inspect(Boundary::Comparison(op, a, b));
            match expr {
                Expr::Binary { op, left, right } => {
                    if matches!(
                        op,
                        BinaryOp::Lt
                            | BinaryOp::Le
                            | BinaryOp::Gt
                            | BinaryOp::Ge
                            | BinaryOp::Eq
                            | BinaryOp::Ne
                    ) {
                        test(*op, left, right);
                    }
                    visit(left, inspect);
                    visit(right, inspect);
                }
                Expr::Unary { operand, .. } => visit(operand, inspect),
                Expr::LookupTable { input, table } => {
                    if table.transient_breakpoints
                        || matches!(table.interpolation, LookupInterpolation::Smoothed(_))
                    {
                        inspect(Boundary::Table(input, table));
                    }
                    visit(input, inspect);
                }
                Expr::Function { func, args } => {
                    // These functions compare their inputs even when no
                    // explicit comparison appears in the expression.
                    let zero = &Expr::Const(0.0);
                    match (func, args.as_slice()) {
                        (Function::Gt0 | Function::Le0 | Function::Uramp, [x]) => {
                            test(BinaryOp::Gt, x, zero);
                        }
                        (Function::Ge0 | Function::Lt0, [x]) => test(BinaryOp::Ge, x, zero),
                        (Function::Stp, [x]) => {
                            test(BinaryOp::Gt, x, &Expr::Const(EXPR_ZERO_TOLERANCE));
                        }
                        (Function::Eq0 | Function::Ne0, [x]) => test(BinaryOp::Eq, x, zero),
                        (Function::Sign | Function::Ustep, [x])
                        | (Function::HspiceSign, [_, x]) => {
                            // Equality is a third value. Bracket both
                            // entering and leaving a plateau at zero.
                            test(BinaryOp::Ge, x, zero);
                            test(BinaryOp::Gt, x, zero);
                        }
                        (Function::U2, [x]) => {
                            test(BinaryOp::Ge, x, zero);
                            test(BinaryOp::Ge, x, &Expr::Const(1.0));
                        }
                        (Function::Limit, [x, lo, hi]) => {
                            test(BinaryOp::Ge, x, lo);
                            test(BinaryOp::Ge, x, hi);
                        }
                        (Function::Min | Function::Max, [a, b]) => test(BinaryOp::Ge, a, b),
                        (Function::Pwl | Function::Table, [x, points @ ..]) => {
                            for pair in points.chunks_exact(2) {
                                // A magnitude touches a knot at zero without
                                // ever falling below it. Its peak still matters.
                                test(BinaryOp::Gt, x, &pair[0]);
                            }
                        }
                        _ => {}
                    }
                    for arg in args {
                        visit(arg, inspect);
                    }
                }
                _ => {}
            }
        }
        let mut terms = Vec::new();
        let mut inspect = |expr: &Expr,
                           program: &CompiledExpr,
                           bindings: &[Option<usize>],
                           context: Context<'_>| {
            if program.node_map.is_empty() {
                return;
            }
            let resolve = |name: &str| bindings.get(*program.node_map.get(name)?).copied();
            visit(expr, &mut |boundary| {
                terms.clear();
                let (op, left, right) = match boundary {
                    Boundary::Comparison(op, left, right) => (op, left, right),
                    Boundary::Table(input, table) => {
                        let magnitude = magnitude(input, &context);
                        let base = magnitude.map_or(input, |(x, _)| x);
                        let Some(offset) = affine(base, &context, 1.0, &resolve, &mut terms) else {
                            return;
                        };
                        if terms.is_empty() || !offset.is_finite() {
                            return;
                        }
                        let mut knots = |xs: &mut dyn Iterator<Item = Value>| {
                            if let Some((_, func)) = magnitude {
                                group(
                                    &terms,
                                    &mut xs.flat_map(|x| magnitude_levels(func, offset, x, false)),
                                );
                            } else {
                                group(
                                    &terms,
                                    &mut xs
                                        .map(|x| x - offset)
                                        .filter(|v| v.is_finite())
                                        .map(|v| (v, true)),
                                );
                            }
                        };
                        if let LookupInterpolation::Smoothed(law) = &table.interpolation {
                            knots(&mut law.breakpoints().iter().copied());
                        } else {
                            knots(&mut table.points.iter().map(|&(x, _)| x));
                        }
                        return;
                    }
                };
                let mut emit = |terms: &[(usize, Value)], level, inclusive| {
                    group(terms, &mut std::iter::once((level, inclusive)));
                };
                for (expr, bound, reversed) in [(left, right, false), (right, left, true)] {
                    let Some((input, func)) = magnitude(expr, &context) else {
                        continue;
                    };
                    let Some(bound) = constant_value(bound, &context) else {
                        continue;
                    };
                    let Some(offset) = affine(input, &context, 1.0, &resolve, &mut terms) else {
                        return;
                    };
                    if terms.is_empty() || !offset.is_finite() {
                        return;
                    }
                    let mut cross = |level: Value, inclusive: bool| {
                        for (value, high) in magnitude_levels(func, offset, level, inclusive) {
                            emit(&terms, value, high);
                        }
                    };
                    if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                        cross(bound - EXPR_ZERO_TOLERANCE, false);
                        cross(bound + EXPR_ZERO_TOLERANCE, true);
                    } else {
                        cross(bound, matches!(op, BinaryOp::Lt | BinaryOp::Ge) ^ reversed);
                    }
                    return;
                }
                let Some(a) = affine(left, &context, 1.0, &resolve, &mut terms) else {
                    return;
                };
                let Some(b) = affine(right, &context, -1.0, &resolve, &mut terms) else {
                    return;
                };
                let level = -(a + b);
                if terms.is_empty() || !level.is_finite() {
                    return;
                }
                if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                    // Landing on an equality plateau and leaving it may
                    // both change the result, with opposite inclusivity.
                    emit(&terms, level - EXPR_ZERO_TOLERANCE, false);
                    emit(&terms, level + EXPR_ZERO_TOLERANCE, true);
                } else {
                    emit(&terms, level, matches!(op, BinaryOp::Lt | BinaryOp::Ge));
                }
            });
        };

        for source in &self.voltage_sources {
            inspect(
                &source.ast,
                &source.program,
                &source.node_bindings,
                source.periodicity_context(),
            );
        }
        for source in &self.current_sources {
            inspect(
                &source.ast,
                &source.program,
                &source.node_bindings,
                source.periodicity_context(),
            );
        }
    }

    #[doc(hidden)]
    pub fn collect_transient_breakpoints(
        &self,
        tstop: Value,
        breakpoints: &mut BreakpointManager,
        abort: &dyn AbortSignal,
        max_values: usize,
        physical_corners: bool,
    ) -> Result<(), BehavioralBreakpointError> {
        collect_expression_breakpoints(
            self.voltage_sources
                .iter()
                .map(|source| (&*source.ast, source.periodicity_context()))
                .chain(
                    self.current_sources
                        .iter()
                        .map(|source| (&*source.ast, source.periodicity_context())),
                ),
            tstop,
            breakpoints,
            abort,
            max_values,
            physical_corners,
        )
    }
}

#[doc(hidden)]
pub fn collect_expression_breakpoints<'a>(
    expressions: impl Iterator<Item = (&'a Expr, Context<'a>)>,
    tstop: Value,
    breakpoints: &mut BreakpointManager,
    abort: &dyn AbortSignal,
    max_values: usize,
    physical_corners: bool,
) -> Result<(), BehavioralBreakpointError> {
    if abort.is_aborted() {
        return Err(BehavioralBreakpointError::Aborted);
    }
    let mut expressions = expressions.peekable();
    if expressions.peek().is_none() {
        return Ok(());
    }
    let mut events = BTreeMap::new();
    for (index, time) in breakpoints.times().to_vec().into_iter().enumerate() {
        if index.is_multiple_of(256) && abort.is_aborted() {
            return Err(BehavioralBreakpointError::Aborted);
        }
        let bits = if time == 0.0 { 0 } else { time.to_bits() };
        events.insert(bits, breakpoints.formula_instant(time));
    }
    let mut schedule = EventSchedule {
        tstop,
        events,
        abort,
        max_values,
        physical_corners,
        kind: FormulaInstant::Corner,
        enclosing_corners_derived: true,
    };
    schedule.poll()?;
    for (expression, context) in expressions {
        schedule.source_expression(expression, &context)?;
    }
    schedule.poll()?;
    breakpoints.extend_formula_instants(
        schedule
            .events
            .into_iter()
            .map(|(bits, kind)| (Value::from_bits(bits), kind)),
    );
    Ok(())
}

#[cfg(test)]
pub(super) fn expression_transient_breakpoints(expr: &Expr, tstop: Value) -> Vec<Value> {
    let mut schedule = EventSchedule {
        tstop,
        abort: &crate::abort_signal::NoAbort,
        max_values: usize::MAX,
        physical_corners: false,
        kind: FormulaInstant::Corner,
        enclosing_corners_derived: true,
        events: BTreeMap::new(),
    };
    schedule
        .expression(expr, &Context::transient(&[], &[], 0.0), false)
        .unwrap();
    schedule.events.into_keys().map(Value::from_bits).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::{CountingAbort, NoAbort};

    fn sources(expression: &str) -> BehavioralSources {
        let mut sources = BehavioralSources::new();
        sources
            .voltage_sources
            .push(BehavioralVoltageSource::new("B1".to_owned(), 1, 0, 1, expression).unwrap());
        sources
    }

    fn collect(
        sources: &BehavioralSources,
        stop: Value,
        limit: usize,
        physical: bool,
    ) -> Result<Vec<Value>, BehavioralBreakpointError> {
        let mut manager = BreakpointManager::new_with_tolerance(Value::from_bits(1));
        sources.collect_transient_breakpoints(stop, &mut manager, &NoAbort, limit, physical)?;
        Ok(manager.times().to_vec())
    }

    fn contains(times: &[Value], target: Value) -> bool {
        times
            .iter()
            .any(|&time| (time - target).abs() <= 16.0 * Value::EPSILON * target.abs())
    }

    #[test]
    fn stationary_modulated_phase_retains_samples_within_the_event_budget() {
        // At 2 and 6 us the modulation cancels the carrier slope, and the
        // phase reaches a whole turn with a cubic stationary crossing.
        let wave = sources("sin(2*pi*500k*time+2*sin(2*pi*250k*time))");
        let times = collect(&wave, 10e-6, 128, false).unwrap();
        for t in [2e-6, 6e-6] {
            assert!(contains(&times, t), "{times:?}");
        }
    }

    /// Each time of `sources` in microseconds and whether it is a corner.
    fn corners_of(sources: &BehavioralSources, stop: Value) -> Vec<(Value, bool)> {
        let mut manager = BreakpointManager::new_with_tolerance(1.0e-18);
        sources
            .collect_transient_breakpoints(stop, &mut manager, &NoAbort, usize::MAX, false)
            .unwrap();
        let times = manager.times().to_vec();
        times
            .into_iter()
            .map(|time| {
                let corner = manager.formula_instant(time) == FormulaInstant::Corner;
                ((time * 1e9).round() / 1e3, corner)
            })
            .collect()
    }

    /// The turning points and zeros of a smooth formula are samples. A time
    /// where any part of it steps or turns is a corner, and so is every time
    /// inside an operation whose own corners the search cannot name.
    #[test]
    fn a_formula_names_its_corners_apart_from_the_samples_of_its_smooth_parts() {
        let wave = "sin(2*pi*1meg*time)";
        let decay = "exp(-time*1meg)";
        let quarters = [0.0, 0.25, 0.5, 0.75];
        let samples = |corners: &[Value]| {
            let mut times = quarters.to_vec();
            times.extend(corners);
            times.sort_by(Value::total_cmp);
            times.dedup();
            times
                .into_iter()
                .map(|time| (time, corners.contains(&time)))
                .collect::<Vec<_>>()
        };
        for (expression, corners) in [
            (format!("{decay}*{wave}"), &[][..]),
            (format!("pow(1.5+{wave},2)*{decay}"), &[]),
            (format!("{decay}*{wave}/(1.5+{wave})"), &[]),
            (format!("sqr(1.5+{wave})*{decay}"), &[]),
            (format!("floor(3.7)*{decay}*{wave}"), &[]),
            (format!("limit(v(a),-1,1)*{decay}*{wave}"), &[]),
            (format!("if(time<0.3u,1,0.5)*{wave}*{decay}"), &[0.3]),
            (
                format!("if(!(time<0.3u)&&(time<0.6u),1,2)*{wave}*{decay}"),
                &[0.3, 0.6],
            ),
            (
                format!("pwl(time,0,0,0.25u,1,0.4u,0)*{wave}"),
                &[0.0, 0.25, 0.4],
            ),
            (
                format!("spice_pulse(0,1,0.1u,0.1u,0.1u,0.3u)*{wave}"),
                &[0.1, 0.2, 0.5, 0.6],
            ),
            (format!("abs({wave})*{decay}"), &[0.0, 0.5]),
            (format!("max(-0.5,{wave})*{decay}"), &[0.583]),
            (format!("asin({wave})*{decay}"), &[0.25, 0.75]),
            // The search names no corner of these, so each time may be one.
            (format!("limit({wave},-0.25,0.25)*{decay}"), &quarters),
            (format!("pwr(1.5+{wave},2)*{decay}"), &quarters),
            (format!("if({wave},1,2)*{decay}"), &quarters),
            (format!("(2+round({wave}))*{decay}"), &quarters),
        ] {
            let found = corners_of(&sources(&expression), 0.9e-6);
            assert_eq!(found, samples(corners), "{expression}");
        }
    }

    /// One schedule serves every formula of a circuit, and collecting another
    /// device's formulas into it keeps what the first ones are.
    #[test]
    fn a_corner_of_one_formula_is_a_corner_of_the_schedule_they_share() {
        let smooth = "exp(-time*1meg)*sin(2*pi*1meg*time)";
        let step = "exp(-time*1meg)*abs(sin(2*pi*1meg*time))";
        let expected = [(0.0, true), (0.25, false), (0.5, true), (0.75, false)];
        for order in [[smooth, step], [step, smooth]] {
            let mut both = sources(order[0]);
            both.voltage_sources
                .extend(sources(order[1]).voltage_sources);
            assert_eq!(corners_of(&both, 0.9e-6), expected);

            let mut manager = BreakpointManager::new_with_tolerance(1.0e-18);
            for formula in order {
                sources(formula)
                    .collect_transient_breakpoints(0.9e-6, &mut manager, &NoAbort, 64, false)
                    .unwrap();
            }
            let times = manager.times().to_vec();
            let corners = times
                .iter()
                .map(|&time| manager.formula_instant(time) == FormulaInstant::Corner);
            assert!(corners.eq(expected.map(|(_, corner)| corner)), "{times:?}");
        }
    }

    /// A pwlts translation, a smoothed pwl law of time, lands on each
    /// corner's edges and its point where the lower edge is past zero, as
    /// the code model does, and keeps its output out of the voltage LTE.
    #[test]
    fn a_smoothed_pwl_of_time_lands_on_each_corner_past_zero() {
        let points = [(0.0, 0.0), (1e-3, 1.0), (2e-3, 1.5), (4e-3, 0.5)];
        let pwl = crate::expr::LookupTable::smoothed_pwl(&points, 0.1, true, false).unwrap();
        let source = BehavioralVoltageSource::from_expression(
            "B1".to_owned(),
            1,
            0,
            1,
            Expr::LookupTable {
                input: Box::new(Expr::Time),
                table: pwl.table,
            },
        );
        assert!(source.transient_voltage_lte_excluded);
        let mut sources = BehavioralSources::new();
        sources.voltage_sources.push(source);
        let events = collect(&sources, 5e-3, 64, false).unwrap();
        // d is 0.1 of the shorter neighbouring segment: 1e-4 at 1 ms and
        // 2 ms, 2e-4 at 4 ms; the corner at 0 starts before zero.
        for time in [
            0.9e-3, 1e-3, 1.1e-3, 1.9e-3, 2e-3, 2.1e-3, 3.8e-3, 4e-3, 4.2e-3,
        ] {
            assert!(contains(&events, time), "{events:?} lacks {time}");
        }
        assert!(events.iter().all(|&time| time > 0.0), "{events:?}");
    }

    #[test]
    fn affine_modulo_forms_schedule_the_same_small_scale_knots() {
        for scale in [1e-6, 1e-18, 1e-30] {
            for coordinate in [
                format!("time%{scale:e}"),
                format!("mod(time,{scale:e})"),
                format!("mod(time/{scale:e},1)*{scale:e}"),
            ] {
                let expression = format!("table({coordinate},0,0,{:e},1,{scale:e},0)", scale * 0.3);
                let events = collect(&sources(&expression), 2.5 * scale, 16, false).unwrap();
                for phase in [0.0, 0.3, 1.0, 1.3, 2.0, 2.3] {
                    assert!(
                        contains(&events, phase * scale),
                        "{expression}: {events:?}, phase={phase}"
                    );
                }
                assert_eq!(events.len(), 6, "{expression}: {events:?}");
            }
        }
    }

    #[test]
    fn source_features_find_extrema_at_extreme_clock_scales() {
        for period in [1e-30, 1.0, 1e308] {
            for direction in [-1.0, 1.0] {
                let rate = direction * std::f64::consts::TAU / period;
                let expression = format!("exp(-10000*(1-cos({rate:e}*time+0.1)))");
                let source = sources(&expression);
                let events = collect(&source, period, 16, true).unwrap();
                assert_eq!(events, collect(&source, period, 16, false).unwrap());
                for cycle in -2..=2 {
                    let peak = (f64::from(cycle) * std::f64::consts::TAU - 0.1) / rate;
                    if (0.0..=period).contains(&peak) {
                        assert!(
                            contains(&events, peak),
                            "{expression}: missing {peak:e}: {events:?}"
                        );
                    }
                }
                assert!(events.len() < 10);
            }
        }
    }

    #[test]
    fn logarithm_floor_corners_and_hidden_input_jumps_share_transient_features() {
        for stop in [1e-30, 1.0, 1e300] {
            for function in ["ln", "log10", "log"] {
                let source = sources(&format!("{function}(1e-38*(4*(time/{stop:e})-2))"));
                let events = collect(&source, stop, 16, true).unwrap();
                assert!(contains(&events, 0.75 * stop), "{function}: {events:?}");
                assert_eq!(events, collect(&source, stop, 16, false).unwrap());

                let plateau = sources(&format!("{function}(-2+pwrs(time/{stop:e}-0.5,0))"));
                assert!(collect(&plateau, stop, 16, true).unwrap().is_empty());
                assert!(collect(&plateau, stop, 16, false).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn square_root_floor_and_absolute_corners_preserve_shared_source_events() {
        for stop in [1e-30, 1.0, 1e300] {
            for function in ["sqrt", "abs"] {
                let source = sources(&format!("{function}(time/{stop:e}-0.3)"));
                let events = collect(&source, stop, 16, true).unwrap();
                assert!(contains(&events, 0.3 * stop), "{function}: {events:?}");
                assert_eq!(events, collect(&source, stop, 16, false).unwrap());
            }
            let plateau = sources(&format!("sqrt(-2+pwrs(time/{stop:e}-0.5,0))"));
            assert!(collect(&plateau, stop, 16, true).unwrap().is_empty());
            assert!(collect(&plateau, stop, 16, false).unwrap().is_empty());
        }
    }

    #[test]
    fn nary_extrema_find_active_corners_and_remove_clamped_intersections() {
        for stop in [1e-30, 1.0, 1e300] {
            for (function, plateau) in [("min", 0.3), ("max", 0.7)] {
                let source = sources(&format!(
                    "{function}(time/{stop:e},1-time/{stop:e},{plateau})"
                ));
                let events = collect(&source, stop, 16, true).unwrap();
                assert!(contains(&events, 0.3 * stop), "{function}: {events:?}");
                assert!(contains(&events, 0.7 * stop), "{function}: {events:?}");
                assert!(
                    !contains(&events, 0.5 * stop),
                    "the clamped intersection is inactive: {events:?}"
                );
                assert_eq!(events, collect(&source, stop, 16, false).unwrap());
            }
        }
    }

    #[test]
    fn hyperbolic_feature_levels_and_domain_corners_share_transient_clocks() {
        type Scalar = fn(Value) -> Value;
        let functions: [(&str, Scalar); 7] = [
            ("atan", Value::atan),
            ("sinh", Value::sinh),
            ("cosh", Value::cosh),
            ("tanh", Value::tanh),
            ("asinh", Value::asinh),
            ("acosh", Value::acosh),
            ("atanh", Value::atanh),
        ];
        for stop in [1e-30, 1.0, 1e300] {
            for (name, function) in functions {
                let offset = if name == "acosh" { 1.0 } else { -0.5 };
                let level = function(offset + 0.3);
                let source = sources(&format!(
                    "exp(-1000*({name}({offset}+time/{stop:e})-{level:e})^2)"
                ));
                let events = collect(&source, stop, 32, true).unwrap();
                assert!(contains(&events, 0.3 * stop), "{name}: {events:?}");
                assert_eq!(events, collect(&source, stop, 32, false).unwrap());
                if name == "cosh" {
                    assert!(
                        contains(&events, 0.7 * stop),
                        "the other cosh branch: {events:?}"
                    );
                }
            }
            let mut source = sources(&format!("atanh(4*time/{stop:e}-2)"));
            source.voltage_sources[0].set_expression_dialect(ExpressionDialect::Xyce);
            let events = collect(&source, stop, 32, true).unwrap();
            let limit = 1.0 - crate::expr::XYCE_ATANH_EPSILON;
            for corner in [(2.0 - limit) / 4.0, (2.0 + limit) / 4.0] {
                assert!(contains(&events, corner * stop), "Xyce atanh: {events:?}");
            }
            assert_eq!(events, collect(&source, stop, 32, false).unwrap());
        }
    }

    #[test]
    fn circular_levels_clamps_poles_and_polar_seams_share_transient_features() {
        for stop in [1e-30, 1.0, 1e300] {
            for (function, target) in [
                ("asin", 0.3_f64.asin()),
                ("acos", 0.3_f64.acos()),
                ("tan", 0.3_f64.tan()),
            ] {
                let source = sources(&format!(
                    "exp(-1000*({function}(2*time/{stop:e}-1)-{target:e})^2)"
                ));
                let events = collect(&source, stop, 32, true).unwrap();
                assert!(contains(&events, 0.65 * stop), "{function}: {events:?}");
                assert_eq!(events, collect(&source, stop, 32, false).unwrap());
            }
            for squared in [false, true] {
                let phase = if squared {
                    format!("2*pi*(time/{stop:e})^2")
                } else {
                    format!("2*pi*time/{stop:e}")
                };
                let source = sources(&format!("tan({phase})"));
                let events = collect(&source, stop, 32, true).unwrap();
                for fraction in [0.25_f64, 0.75] {
                    let expected = (if squared { fraction.sqrt() } else { fraction }) * stop;
                    assert!(contains(&events, expected), "{phase}: {events:?}");
                }
                assert_eq!(events, collect(&source, stop, 32, false).unwrap());
            }
            for expression in [
                format!("atan2(time/{stop:e}-0.5,-1)"),
                format!("atan2(0*(time/{stop:e}-0.5),-1)"),
            ] {
                let source = sources(&expression);
                let events = collect(&source, stop, 32, true).unwrap();
                assert!(contains(&events, 0.5 * stop), "{expression}: {events:?}");
                assert_eq!(events, collect(&source, stop, 32, false).unwrap());
            }
        }
    }

    #[test]
    fn extrema_cusp_levels_are_found_between_representable_timestamps() {
        for stop in [1e-30, 1.0, 1e300] {
            for function in ["min", "max"] {
                let phase = format!("2*pi*(time/{stop:e})+0.1");
                let source = sources(&format!(
                    "exp(-10000*{function}(cos({phase}),-cos({phase}))^2)"
                ));
                let events = collect(&source, stop, 64, true).unwrap();
                for cycle in [0.25, 0.75] {
                    let peak = (cycle - 0.1 / std::f64::consts::TAU) * stop;
                    assert!(contains(&events, peak), "{function}: {events:?}");
                }
                assert_eq!(events, collect(&source, stop, 64, false).unwrap());
            }
        }
    }

    #[test]
    fn extrema_crossings_do_not_overflow_finite_opposing_operands() {
        for stop in [1e-30, 1.0, 1e300] {
            for function in ["min", "max"] {
                let operand = format!("1e308*(2*(time/{stop:e})-1)");
                let source = sources(&format!("{function}({operand},-({operand}))"));
                let events = collect(&source, stop, 32, true).unwrap();
                assert!(contains(&events, 0.5 * stop), "{function}: {events:?}");
                assert_eq!(events, collect(&source, stop, 32, false).unwrap());
            }
        }
    }

    #[test]
    fn extrema_crossings_are_cancellable_and_preserve_failed_collection() {
        // The search has no instruction count: the run's abort hook, which
        // Stop and timeouts reach, ends it, and a cancelled search leaves
        // no partial schedule.
        for expression in [
            "max(sin(8*pi*time),cos(6*pi*time),0.5*sin(2*pi*time))",
            "sqr(max(sin(8*pi*time),cos(6*pi*time),sin(2*pi*time)))",
        ] {
            let mut manager = BreakpointManager::new();
            manager.add(0.173);
            let error = sources(expression)
                .collect_transient_breakpoints(
                    1.0,
                    &mut manager,
                    &CountingAbort::new(64),
                    1024,
                    true,
                )
                .unwrap_err();
            assert!(
                matches!(error, BehavioralBreakpointError::Aborted),
                "{expression}: {error}"
            );
            assert_eq!(manager.times(), &[0.173], "{expression}");
        }

        let args = (0..1500)
            .map(|index| format!("sin(time+{index})"))
            .collect::<Vec<_>>()
            .join(",");
        let source = sources(&format!("max({args})"));
        let mut manager = BreakpointManager::new();
        manager.add(0.173);
        // 1500 operands are 1,124,250 branch pairs; each is examined, and
        // the event policy, not a pair count, ends this schedule.
        let error = source
            .collect_transient_breakpoints(1.0, &mut manager, &NoAbort, 1024, true)
            .unwrap_err();
        assert!(
            matches!(error, BehavioralBreakpointError::Resource(_)),
            "{error}"
        );
        assert_eq!(manager.times(), &[0.173]);

        let repeated = std::iter::repeat_n("time", 1500)
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            collect(&sources(&format!("max({repeated})")), 1.0, 16, true)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pss_switching_events_bracket_the_actual_vm_boundary() {
        for (expression, transitions) in [
            ("if(cos(6*pi*time+0.1)>0.9999,1,0)", 6),
            ("if(spice_sin(0,1,3,0,0,90)>0.9999,1,0)", 6),
            ("if(spice_sin(0,1,3,0.25,0,90)>0.9999,1,0)", 5),
            ("eq0(cos(6*pi*time+0.1)-0.4)", 12),
            ("if(2*cos(6*pi*time+0.1)+1>2.9998,1,0)", 6),
            ("if(cos(-6*pi*time+0.1)^2>0.9999,1,0)", 12),
        ] {
            let mut source = sources(expression);
            let events = collect(&source, 1.0, 128, true).unwrap();
            let actual = events
                .windows(2)
                .filter(|pair| {
                    pair[0].next_up() == pair[1]
                        && source.voltage_sources[0].evaluate(&[], pair[0]).unwrap()
                            != source.voltage_sources[0].evaluate(&[], pair[1]).unwrap()
                })
                .count();
            assert_eq!(actual, transitions, "{expression}: {events:?}");
        }
    }

    #[test]
    fn pss_feature_enumeration_obeys_cancellation_and_resource_bounds() {
        let source = sources("exp(-10000*(1-cos(6*pi*time+0.1)))");
        assert!(matches!(
            collect(&source, 1.0, 5, true),
            Err(BehavioralBreakpointError::Resource(_))
        ));
        let mut manager = BreakpointManager::new();
        assert!(matches!(
            source.collect_transient_breakpoints(
                1.0,
                &mut manager,
                &CountingAbort::new(20),
                128,
                true,
            ),
            Err(BehavioralBreakpointError::Aborted)
        ));
        assert!(manager.times().is_empty());
        // 1.6e11 clock cycles: the event policy refuses them before one is
        // enumerated.
        assert!(matches!(
            collect(&sources("exp(cos(1e12*time))"), 1.0, 25_000_000, true),
            Err(BehavioralBreakpointError::Resource(_))
        ));
    }

    #[test]
    fn combined_clock_zeros_and_switching_levels_are_isolated() {
        for scale in [1e-30, 1.0, 1e300] {
            let phase = format!("6*pi*(time/{scale:e})+0.1");
            let coordinate = format!("cos({phase})+0.5*cos(2*({phase}))-0.25");
            let source = sources(&format!("exp(-1000000*({coordinate})^2)"));
            let events = collect(&source, scale, 256, true).unwrap();
            for cycle in 0..=3 {
                for angle in [-std::f64::consts::FRAC_PI_3, std::f64::consts::FRAC_PI_3] {
                    let time = ((std::f64::consts::TAU * cycle as Value + angle - 0.1)
                        / (6.0 * std::f64::consts::PI))
                        * scale;
                    if time >= 0.0 && time <= scale {
                        assert!(contains(&events, time), "missing {time:e}: {events:?}");
                    }
                }
            }
            let mut switching = sources(&format!("abs({coordinate})<0.001"));
            let events = collect(&switching, scale, 256, true).unwrap();
            let changes = events
                .windows(2)
                .filter(|pair| {
                    pair[0].next_up() == pair[1]
                        && switching.voltage_sources[0].evaluate(&[], pair[0]).unwrap()
                            != switching.voltage_sources[0].evaluate(&[], pair[1]).unwrap()
                })
                .count();
            assert_eq!(changes, 12, "scale={scale:e}: {events:?}");
        }
    }

    #[test]
    fn bounded_quotient_and_power_coordinates_retain_poles() {
        for scale in [1e-30, 1.0, 1e300] {
            let phase = format!("6*pi*(time/{scale:e})+0.1");
            for expression in [
                format!("atan(1/cos({phase}))"),
                format!("atan(sin({phase})/cos({phase}))"),
                format!("tanh(tan({phase})^2)"),
            ] {
                let events = collect(&sources(&expression), scale, 512, true).unwrap();
                for index in 0..6 {
                    let time = ((index as Value + 0.5) * std::f64::consts::PI - 0.1)
                        / (6.0 * std::f64::consts::PI)
                        * scale;
                    assert!(events.iter().any(|event|
                        (event - time).abs() <= 32.0 * Value::EPSILON * time.abs()),
                        "{expression}: missing internal pole {time:e}: {events:?}");
                }
            }
        }
    }

    #[test]
    fn regular_quotient_domains_are_subdivided_before_isolating_features() {
        for scale in [1e-30, 1.0, 1e300] {
            let phase = format!("6*pi*(time/{scale:e})+0.1");
            for (denominator, gain) in [
                (format!("sqr(sin({phase}))+sqr(cos({phase}))"), 1.0),
                (format!("sin({phase})^2+cos({phase})^2"), 1.0),
                (format!("sin({phase})^2+cos({phase})^2"), 1e-310),
                (format!("pow(sin({phase}),2)+pow(cos({phase}),2)"), 1e300),
            ] {
                let coordinate = format!(
                    "({gain:e}*(cos({phase})+0.5*cos(2*({phase}))))/({gain:e}*({denominator}))-0.25"
                );
                let events = collect(
                    &sources(&format!("exp(-1000000*({coordinate})^2)")),
                    scale,
                    512,
                    true,
                )
                .unwrap();
                for cycle in 0..=3 {
                    for angle in [-std::f64::consts::FRAC_PI_3, std::f64::consts::FRAC_PI_3] {
                        let time = (std::f64::consts::TAU * cycle as Value + angle - 0.1)
                            / (6.0 * std::f64::consts::PI)
                            * scale;
                        if (0.0..=scale).contains(&time) {
                            // Subnormal operand multiplication quantizes the
                            // VM coordinate before division. Bound that input
                            // quantization separately from clock rounding.
                            let quantization = if gain < Value::MIN_POSITIVE {
                                (gain.next_up() - gain) / gain * scale
                            } else {
                                0.0
                            };
                            assert!(
                                events.iter().any(|event| (event - time).abs()
                                    <= quantization + 16.0 * Value::EPSILON * time.abs()),
                                "gain={gain:e}: missing quotient root {time:e}: {events:?}"
                            );
                        }
                    }
                }
                let mut switching = sources(&format!("abs({coordinate})<0.001"));
                let events = collect(&switching, scale, 512, true).unwrap();
                let transitions = events
                    .windows(2)
                    .filter(|pair| {
                        pair[0].next_up() == pair[1]
                            && switching.voltage_sources[0].evaluate(&[], pair[0]).unwrap()
                                != switching.voltage_sources[0].evaluate(&[], pair[1]).unwrap()
                    })
                    .count();
                assert_eq!(transitions, 12, "scale={scale:e}: {events:?}");

                let events = collect(
                    &sources(&format!(
                        "cos(({gain:e}*({phase}))/({gain:e}*({denominator})))"
                    )),
                    scale,
                    512,
                    true,
                )
                .unwrap();
                for index in 1..=6 {
                    let time = (index as Value * std::f64::consts::PI - 0.1)
                        / (6.0 * std::f64::consts::PI)
                        * scale;
                    assert!(
                        events
                            .iter()
                            .any(|event| ((event - time) / scale).abs() < 1e-6),
                        "missing quotient phase extremum {time:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn power_branch_transitions_and_varying_exponents_supply_features() {
        for expression in [
            "pow(time,2)>0.25",
            "pwr(time-0.5,0)+0.1*sin(time)",
            "pwrs(time-0.5,0)+0.1*sin(time)",
        ] {
            let mut source = sources(expression);
            let events = collect(&source, 1.0, 128, true)
                .unwrap_or_else(|error| panic!("{expression}: {error}"));
            assert!(
                events.windows(2).any(|pair| pair[0].next_up() == pair[1]
                    && source.voltage_sources[0].evaluate(&[], pair[0]).unwrap()
                        != source.voltage_sources[0].evaluate(&[], pair[1]).unwrap()),
                "{expression}: {events:?}"
            );
            assert!(contains(&events, 0.5), "{expression}: {events:?}");
        }
        for expression in ["2^(sin(6*pi*time)+1)-2", "pow(cos(6*pi*time),2)-0.25"] {
            // A sharp envelope requires geometry even when the inner
            // coordinate itself has a known finite harmonic band.
            let events = collect(
                &sources(&format!("exp(-10000*({expression})^2)")),
                1.0,
                256,
                true,
            )
            .unwrap();
            for index in 1..6 {
                let time = if expression.starts_with('2') {
                    index as Value / 6.0
                } else {
                    (index as Value / 2.0 + 1.0 / 6.0) / 3.0
                };
                assert!(
                    contains(&events, time),
                    "{expression}: missing {time:e}: {events:?}"
                );
            }
        }
    }

    #[test]
    fn source_plateaus_discard_inactive_geometry_and_preserve_gaussian_peaks() {
        for gain in [1.0_f64, 1e-310] {
            let phase = "2*pi*64meg*time+0.1";
            let expression = format!(
                "exp(-1000000*(({gain:e}*(cos({phase})+0.5*cos(2*({phase}))))/({gain:e}*(sin({phase})^2+cos({phase})^2))-0.25)^2)"
            );
            let source = sources(&expression);
            let events = collect(&source, 1e-6, 10000, true).unwrap();
            let rate = std::f64::consts::TAU * 64e6;
            // The numerator-zero and peak phases are the closest distinct
            // structural features. Rounded subnormal numerator zeros must
            // not insert neighboring clocks where the final exp is zero.
            let separation =
                ((0.5 * (3.0_f64.sqrt() - 1.0)).acos() - std::f64::consts::FRAC_PI_3) / rate;
            assert!(
                events
                    .windows(2)
                    .all(|pair| pair[1] - pair[0] > 0.5 * separation)
            );
            for cycle in 0..64 {
                for phase in [
                    std::f64::consts::FRAC_PI_3,
                    5.0 * std::f64::consts::FRAC_PI_3,
                ] {
                    let peak = (std::f64::consts::TAU * cycle as Value + phase - 0.1) / rate;
                    let quantization = (gain.next_up() - gain) / gain / rate;
                    assert!(
                        events.iter().any(|&time| (time - peak).abs()
                            <= 16.0 * Value::EPSILON * 1e-6 + quantization),
                        "gain={gain:e}, missing peak={peak:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn source_plateau_pruning_preserves_foreign_clocks_and_real_power_jumps() {
        let mut source = sources("exp(-1000+pwrs(time-0.5,0))");
        assert!(collect(&source, 1.0, 32, true).unwrap().is_empty());
        source.voltage_sources.push(
            BehavioralVoltageSource::new("B2".to_owned(), 2, 0, 2, "table(time,0,0,0.5,1,1,0)")
                .unwrap(),
        );
        let sentinel = 0.25;
        let mut manager = BreakpointManager::new_with_tolerance(Value::from_bits(1));
        manager.extend([sentinel]);
        source
            .collect_transient_breakpoints(1.0, &mut manager, &NoAbort, 32, true)
            .unwrap();
        assert_eq!(manager.times(), &[0.0, sentinel, 0.5, 1.0]);
        let events = collect(&sources("exp(pwrs(time-0.5,0))"), 1.0, 32, true).unwrap();
        assert!(events.contains(&0.5));
        assert!(
            events
                .iter()
                .any(|&time| time < 0.5 && time.next_up() == 0.5)
        );
    }

    #[test]
    fn uncertain_domains_keep_work_limits_and_vm_zero_division() {
        let coordinate = "sin(time)/(sqr(sin(time))+sqr(cos(time)))";
        assert!(
            collect(
                &sources(&format!("({coordinate})-({coordinate})")),
                8.0,
                256,
                true
            )
            .is_ok()
        );
        assert!(collect(&sources("sin(time)/0"), 8.0, 256, true).is_ok());
        // Internal pole geometry is available independently of whether the
        // completed physical source can obtain a finite bound.
        assert!(collect(&sources("sin(time)/(time-0.5)"), 1.0, 256, true).is_ok());
        assert!(matches!(
            collect(&sources("sin(time)/(1e-300*time)"), 1.0, 256, true),
            Err(BehavioralBreakpointError::Invalid(_) | BehavioralBreakpointError::Resource(_))
        ));
        let source = sources(&format!("cos(time/({coordinate}))"));
        let mut manager = BreakpointManager::new();
        assert!(matches!(
            source.collect_transient_breakpoints(
                1.0,
                &mut manager,
                &CountingAbort::new(10),
                256,
                true
            ),
            Err(BehavioralBreakpointError::Aborted)
        ));
        assert!(manager.times().is_empty());
    }

    #[test]
    fn combined_feature_isolation_is_bounded_and_does_not_enumerate_constant_zeros() {
        let source = sources("exp(-10000*(cos(6*pi*time)+0.5*cos(12*pi*time)-0.25)^2)");
        let mut manager = BreakpointManager::new();
        let abort = CountingAbort::new(100);
        assert!(matches!(
            source.collect_transient_breakpoints(1.0, &mut manager, &abort, 256, true),
            Err(BehavioralBreakpointError::Aborted)
        ));
        assert!(manager.times().is_empty());
        assert!(matches!(
            collect(&source, 1.0, 3, true),
            Err(BehavioralBreakpointError::Resource(_))
        ));
        assert!(
            collect(
                &sources("exp(cos(6*pi*time)-cos(6*pi*time))"),
                1.0,
                64,
                true
            )
            .is_ok()
        );
        // The search ends at the event policy: a 1.6e11-cycle combined
        // clock stops at its 65th isolated feature.
        assert!(matches!(
            collect(
                &sources("exp(cos(1e12*time)+sin(1e12*time))"),
                1.0,
                64,
                true
            ),
            Err(BehavioralBreakpointError::Resource(_))
        ));
    }

    #[test]
    fn multiple_roots_and_nonlinear_phases_remain_bounded_features() {
        for (index, expression) in [
            "exp(-10000*(cos(6*pi*time)+cos(12*pi*time)-2)^2)",
            "exp(-10000*(cos(6*pi*time)+sin(6*pi*time)-sqrt(2))^2)",
            "exp(-10000*(cos(6*pi*time+0.2*sin(6*pi*time))-0.25)^2)",
        ]
        .into_iter()
        .enumerate()
        {
            let events = collect(&sources(expression), 1.0, 512, true)
                .unwrap_or_else(|error| panic!("{expression}: {error}"));
            assert!(!events.is_empty(), "{expression}");
            if index == 1 {
                for cycle in 0..3 {
                    let peak = (cycle as Value + 0.125) / 3.0;
                    assert!(
                        events
                            .iter()
                            .any(|time| (time - peak).abs() <= 8.0 * Value::EPSILON.sqrt()),
                        "missing tangential peak {peak}: {events:?}"
                    );
                }
            } else if index == 2 {
                for sign in [-1.0, 1.0] {
                    let target = (sign * 0.25_f64.acos()).rem_euclid(std::f64::consts::TAU);
                    let mut root = target;
                    for _ in 0..10 {
                        root -= (root + 0.2 * root.sin() - target) / (1.0 + 0.2 * root.cos());
                    }
                    for cycle in 0..3 {
                        let time = (root + std::f64::consts::TAU * cycle as Value)
                            / (6.0 * std::f64::consts::PI);
                        assert!(
                            contains(&events, time),
                            "missing phase root {time}: {events:?}"
                        );
                    }
                }
            }
        }
        let mut source = sources("cos(6*pi*time)>0.5*cos(12*pi*time)+0.5");
        let events = collect(&source, 1.0, 512, true).unwrap();
        let changes = events
            .windows(2)
            .filter(|pair| {
                pair[0].next_up() == pair[1]
                    && source.voltage_sources[0].evaluate(&[], pair[0]).unwrap()
                        != source.voltage_sources[0].evaluate(&[], pair[1]).unwrap()
            })
            .count();
        assert_eq!(changes, 12, "{events:?}");
    }

    #[test]
    fn affine_events_ignore_distant_knots_without_overflowing_finite_preimages() {
        for expression in [
            "table(time*1e-300,0,0,1e300,1)",
            "table(-time*1e-300,-1e300,1,0,0)",
        ] {
            assert_eq!(collect(&sources(expression), 1.0, 2, false).unwrap(), [0.0]);
        }
        let events = collect(
            &sources("table(1e308*(time-1),-1e308,0,0,1,1e308,0)"),
            2.0,
            3,
            false,
        )
        .unwrap();
        assert_eq!(events, [0.0, 1.0, 2.0]);
    }

    #[test]
    fn modulo_events_follow_signed_remainder_on_both_sides_of_zero() {
        let events = collect(
            &sources("table((time-40n)%120n,-120n,0,-20n,1,0,0,60n,1,120n,0)"),
            300e-9,
            20,
            false,
        )
        .unwrap();
        for target in [20e-9, 40e-9, 100e-9, 160e-9, 220e-9, 280e-9] {
            assert!(contains(&events, target), "missing {target:e}: {events:?}");
        }
        assert!(
            !contains(&events, 140e-9),
            "a positive dividend cannot have negative remainder"
        );
    }

    #[test]
    fn scaled_modulo_periodicity_requires_a_clock_that_keeps_its_sign() {
        for (coordinate, periodic) in [
            ("mod(time*1e12,1e6)", true),
            ("(-time*1e12)%-1e6", true),
            ("mod(time+0.25u,1u)", true),
            ("mod(-time-0.25u,1u)", true),
            ("mod(time-0.25u,1u)", false),
            ("mod(-time+0.25u,1u)", false),
        ] {
            let source = sources(coordinate);
            assert_eq!(
                source.voltage_sources[0].has_periodic_time_dependence(1e-6, false),
                periodic,
                "{coordinate}"
            );
        }
    }

    #[test]
    fn source_events_use_resolved_temperature_and_implicit_waveform_defaults() {
        let mut thermal = sources("table(time%120n,0,0,temper*1n,1,120n,0)");
        thermal.voltage_sources[0].set_temperature(60.0);
        let events = collect(&thermal, 200e-9, 16, false).unwrap();
        assert!(
            contains(&events, 60e-9) && contains(&events, 180e-9),
            "{events:?}"
        );
        for (expression, expected) in [
            ("spice_pulse(0,1,0,1n,2n)", vec![0.0, 1e-9, 3e-9]),
            ("spice_pulse(0,1,0,-1n,1n,3n)", vec![0.0, 2e-9, 3e-9]),
            ("spice_exp(0,1,2n,1n)", vec![2e-9]),
        ] {
            let events = collect(&sources(expression), 10e-9, 16, false).unwrap();
            assert_eq!(events.len(), expected.len(), "{expression}: {events:?}");
            assert!(
                expected.iter().all(|&time| contains(&events, time)),
                "{expression}: {events:?}"
            );
        }
    }

    #[test]
    fn only_physical_corner_mode_discards_redundant_flat_knots() {
        let source = sources("table(time,0,0,1e-300,0,0.25,0,0.5,1,1,0)");
        let authored = collect(&source, 1.0, 5, false).unwrap();
        let physical = collect(&source, 1.0, 4, true).unwrap();
        assert_eq!(authored, vec![0.0, 1e-300, 0.25, 0.5, 1.0]);
        assert_eq!(physical, vec![0.0, 0.25, 0.5, 1.0]);
    }

    #[test]
    fn event_schedules_enforce_union_limits_cancellation_and_enumeration_bounds() {
        let mut repeated = sources("table(time%1,0,0,0.5,1,1,0)");
        repeated
            .voltage_sources
            .push(repeated.voltage_sources[0].clone());
        assert_eq!(
            collect(&repeated, 2.0, 5, false).unwrap(),
            vec![0.0, 0.5, 1.0, 1.5, 2.0]
        );
        assert!(matches!(
            collect(&repeated, 2.0, 4, false),
            Err(BehavioralBreakpointError::Resource(_))
        ));
        let mut manager = BreakpointManager::new();
        assert!(matches!(
            repeated.collect_transient_breakpoints(
                2.0,
                &mut manager,
                &CountingAbort::new(0),
                5,
                false
            ),
            Err(BehavioralBreakpointError::Aborted)
        ));
        assert!(manager.times().is_empty());
        // 2.5e11 cycles: refused up front by the event policy, before one is
        // enumerated.
        for expression in [
            "table(time%1p,0,0,0.5p,1,1p,0)",
            "spice_pulse(0,1,0,1p,1p,1p,4p)",
        ] {
            assert!(
                matches!(
                    collect(&sources(expression), 1.0, 25_000_000, false),
                    Err(BehavioralBreakpointError::Resource(_))
                ),
                "{expression}"
            );
        }
        // With no policy, a table no address space holds is the allocator's
        // typed refusal: 1e15 cycles are 8 PB.
        for expression in [
            "table(time%1f,0,0,0.5f,1,1f,0)",
            "spice_pulse(0,1,0,0.25f,0.25f,0.25f,1f)",
        ] {
            assert!(
                matches!(
                    collect(&sources(expression), 1.0, usize::MAX, false),
                    Err(BehavioralBreakpointError::Allocation { .. })
                ),
                "{expression}"
            );
        }
    }

    /// A behavioural pulse spans as many periods as the run does: 1.05
    /// million 500 ns cycles, past the old million-cycle refusal, schedule
    /// all four edges of the last cycle.
    #[test]
    fn a_behavioral_pulse_past_a_million_cycles_schedules_its_last_cycle() {
        let times = collect(
            &sources("spice_pulse(0,1,0,1n,1n,248n,500n)"),
            0.525,
            25_000_000,
            false,
        )
        .expect("1.05 million cycles fit the event policy");
        let last = 1_049_999.0 * 500.0e-9;
        for offset in [0.0, 1.0e-9, 249.0e-9, 250.0e-9] {
            assert!(
                contains(&times, last + offset),
                "last cycle edge +{offset:e}"
            );
        }
    }
}
