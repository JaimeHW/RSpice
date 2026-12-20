//! A time expression's Taylor coefficients with their arithmetic inline.
//!
//! [`TimeDerivatives`](crate::expr::TimeDerivatives) builds one jet of
//! Taylor coefficients per instruction in an extended-exponent arithmetic.
//! Every one of its operations has an ordinary case that is plain binary64
//! arithmetic: both operands regular, and the result a normal double, or a
//! zero of the kinds each operation names. This kernel computes the jets in
//! binary64 under exactly those conditions, every branch the walk takes on a
//! value taken here by selection, and raises its flag wherever a step leaves
//! the ordinary case or the walk would refuse. Where the flag stays down,
//! the derivatives are the walk's to the bit; where it rises, the caller
//! takes them from the jet steps, which run the walk's own rules.

use super::{Lowering, Node, Unsupported, variable};
use crate::config::ExpressionDialect;
use crate::expr::{
    Instruction, LOGARITHM_MIN_ARGUMENT, LogarithmDomain, XYCE_ATANH_EPSILON,
    XYCE_TANH_SATURATION_THRESHOLD,
};
use rspice_veriloga::spice_kernel::{Comparison, SpiceOp};
use rspice_veriloga_runtime::spice_expr::negative_base_sign;

/// Whether a jet is fixed in time: known when the kernel is built, or a
/// value it computes, 1 or 0.
#[derive(Clone, Copy)]
enum Fixed {
    Known(bool),
    Runtime(Node),
}

/// One instruction's jet: its coefficients, and whether it is fixed in time.
#[derive(Clone)]
struct Jet {
    coefficients: Vec<Node>,
    fixed: Fixed,
}

impl Jet {
    fn point(&self) -> Node {
        self.coefficients[0]
    }
}

/// The inline jets of one kernel.
struct Inline<'l, 'a> {
    low: &'l mut Lowering<'a>,
    /// Coefficients per jet: the order plus one.
    count: usize,
    /// 1 once a live step has left the ordinary path.
    flag: Node,
    /// 1 where the branch being built is the one the walk takes; `None` at
    /// the top, where every step is live.
    guard: Option<Node>,
}

impl Lowering<'_> {
    /// The Taylor kernel through `order`: the derivatives, the flag, and the
    /// VM's raw value.
    pub(super) fn taylor(&mut self, order: usize) -> Result<(Vec<Node>, Node, Node), Unsupported> {
        let refused = || Unsupported("time derivatives of a construct they refuse".into());
        if self.layout.nodes != 0 || self.layout.branches != 0 || self.layout.sdt != 0 {
            return Err(refused());
        }
        // Past 170! the factorial leaves binary64, as the walk's does not.
        if order > 170 {
            return Err(refused());
        }
        let flag = self.constant(0.0);
        let mut inline = Inline {
            low: self,
            count: order + 1,
            flag,
            guard: None,
        };
        let derivatives = inline.program()?;
        let flag = inline.flag;
        let value = self.vm()?;
        Ok((derivatives, flag, value))
    }
}

impl Inline<'_, '_> {
    // ---- nodes ----

    fn k(&mut self, value: f64) -> Node {
        self.low.constant(value)
    }

    fn known(&self, node: Node) -> Option<f64> {
        self.low.builder.constant_value(node)
    }

    fn add(&mut self, a: Node, b: Node) -> Node {
        self.low.builder.add(a, b)
    }

    fn sub(&mut self, a: Node, b: Node) -> Node {
        self.low.builder.subtract(a, b)
    }

    fn mul(&mut self, a: Node, b: Node) -> Node {
        self.low.builder.multiply(a, b)
    }

    fn div(&mut self, a: Node, b: Node) -> Node {
        self.low.builder.divide(a, b)
    }

    fn neg(&mut self, a: Node) -> Node {
        self.low.builder.negate(a)
    }

    fn abs(&mut self, a: Node) -> Node {
        self.low.builder.abs(a)
    }

    fn select(&mut self, condition: Node, then: Node, otherwise: Node) -> Node {
        if let Some(known) = self.known(condition) {
            return if known != 0.0 { then } else { otherwise };
        }
        if then == otherwise {
            return then;
        }
        self.low.builder.select(condition, then, otherwise)
    }

    fn compare(&mut self, comparison: Comparison, a: Node, b: Node) -> Node {
        self.low.compare(comparison, a, b)
    }

    fn compare_k(&mut self, comparison: Comparison, a: Node, b: f64) -> Node {
        self.low.compare_constant(comparison, a, b)
    }

    /// 1 where both are, otherwise 0.
    fn and(&mut self, a: Node, b: Node) -> Node {
        match (self.known(a), self.known(b)) {
            (Some(0.0), _) => a,
            (_, Some(0.0)) => b,
            (Some(_), _) => b,
            (_, Some(_)) => a,
            _ => {
                let zero = self.k(0.0);
                self.select(a, b, zero)
            }
        }
    }

    /// 1 where either is, otherwise 0.
    fn or(&mut self, a: Node, b: Node) -> Node {
        match (self.known(a), self.known(b)) {
            (Some(x), _) if x != 0.0 => a,
            (_, Some(y)) if y != 0.0 => b,
            (Some(_), _) => b,
            (_, Some(_)) => a,
            _ => {
                let one = self.k(1.0);
                self.select(a, one, b)
            }
        }
    }

    fn not(&mut self, a: Node) -> Node {
        match self.known(a) {
            Some(x) => self.k(if x == 0.0 { 1.0 } else { 0.0 }),
            None => self.compare_k(Comparison::Equal, a, 0.0),
        }
    }

    fn is_zero(&mut self, a: Node) -> Node {
        match self.known(a) {
            Some(x) => self.k(if x == 0.0 { 1.0 } else { 0.0 }),
            None => self.compare_k(Comparison::Equal, a, 0.0),
        }
    }

    fn is_finite(&mut self, a: Node) -> Node {
        if let Some(x) = self.known(a) {
            return self.k(if x.is_finite() { 1.0 } else { 0.0 });
        }
        let magnitude = self.abs(a);
        self.compare_k(Comparison::Less, magnitude, f64::INFINITY)
    }

    fn is_normal(&mut self, a: Node) -> Node {
        if let Some(x) = self.known(a) {
            return self.k(if x.is_normal() { 1.0 } else { 0.0 });
        }
        let magnitude = self.abs(a);
        let above = self.compare_k(Comparison::GreaterEqual, magnitude, f64::MIN_POSITIVE);
        let finite = self.compare_k(Comparison::Less, magnitude, f64::INFINITY);
        self.and(above, finite)
    }

    /// `f64::max(a, b)` of two finite values.
    fn max(&mut self, a: Node, b: Node) -> Node {
        let larger = self.compare(Comparison::GreaterEqual, a, b);
        self.select(larger, a, b)
    }

    fn op(&mut self, op: SpiceOp, args: &[Node]) -> Node {
        self.low.op_of(op, args)
    }

    // ---- the flag ----

    /// Raise the flag where `condition` holds on the live branch.
    fn fail_if(&mut self, condition: Node) {
        let condition = match self.guard {
            Some(guard) => self.and(guard, condition),
            None => condition,
        };
        if self.known(condition) == Some(0.0) {
            return;
        }
        let flag = self.flag;
        self.flag = self.or(condition, flag);
    }

    /// Raise the flag where `condition` fails on the live branch.
    fn require(&mut self, condition: Node) {
        let failed = self.not(condition);
        self.fail_if(failed);
    }

    /// `build` on the branch live where `condition` holds.
    fn when<R>(&mut self, condition: Node, build: impl FnOnce(&mut Self) -> R) -> R {
        let outer = self.guard;
        self.guard = Some(match outer {
            Some(guard) => self.and(guard, condition),
            None => condition,
        });
        let result = build(self);
        self.guard = outer;
        result
    }

    /// The walk's choice between two jets: `then` where `condition` holds.
    fn choose(&mut self, condition: Node, then: &Jet, otherwise: &Jet) -> Jet {
        let coefficients = then
            .coefficients
            .iter()
            .zip(&otherwise.coefficients)
            .map(|(&a, &b)| self.select(condition, a, b))
            .collect();
        let fixed = match (then.fixed, otherwise.fixed) {
            (Fixed::Known(a), Fixed::Known(b)) if a == b => Fixed::Known(a),
            (a, b) => {
                let a = self.fixed_node(a);
                let b = self.fixed_node(b);
                Fixed::Runtime(self.select(condition, a, b))
            }
        };
        Jet {
            coefficients,
            fixed,
        }
    }

    fn fixed_node(&mut self, fixed: Fixed) -> Node {
        match fixed {
            Fixed::Known(value) => self.k(if value { 1.0 } else { 0.0 }),
            Fixed::Runtime(node) => node,
        }
    }

    fn fixed_and(&mut self, a: Fixed, b: Fixed) -> Fixed {
        match (a, b) {
            (Fixed::Known(false), _) | (_, Fixed::Known(false)) => Fixed::Known(false),
            (Fixed::Known(true), other) | (other, Fixed::Known(true)) => other,
            (Fixed::Runtime(a), Fixed::Runtime(b)) => Fixed::Runtime(self.and(a, b)),
        }
    }

    // ---- the extended arithmetic's ordinary cases ----

    /// `ScaledValue::plus` of regular finite values: the binary64 sum where
    /// it is finite.
    fn plus(&mut self, a: Node, b: Node) -> Node {
        let sum = self.add(a, b);
        let finite = self.is_finite(sum);
        self.require(finite);
        sum
    }

    /// [`Self::plus`] of `a` and `-b`, which IEEE subtraction is exactly.
    fn minus(&mut self, a: Node, b: Node) -> Node {
        let difference = self.sub(a, b);
        let finite = self.is_finite(difference);
        self.require(finite);
        difference
    }

    /// `ScaledValue::multiply` of regular finite values: the binary64
    /// product where it is normal or a factor is zero.
    fn times(&mut self, a: Node, b: Node) -> Node {
        let product = self.mul(a, b);
        let normal = self.is_normal(product);
        let a_zero = self.is_zero(a);
        let b_zero = self.is_zero(b);
        let zero_factor = self.or(a_zero, b_zero);
        let ordinary = self.or(normal, zero_factor);
        self.require(ordinary);
        product
    }

    /// `ScaledValue::divide` of regular finite values: the binary64
    /// quotient where it is normal, or zero over a nonzero divisor.
    fn over(&mut self, a: Node, b: Node) -> Node {
        let quotient = self.div(a, b);
        self.quotient(quotient, a, b)
    }

    fn quotient(&mut self, quotient: Node, a: Node, b: Node) -> Node {
        let normal = self.is_normal(quotient);
        let a_zero = self.is_zero(a);
        let b_zero = self.is_zero(b);
        let b_nonzero = self.not(b_zero);
        let zero = self.and(a_zero, b_nonzero);
        let ordinary = self.or(normal, zero);
        self.require(ordinary);
        quotient
    }

    /// `ScaledValue::sum_products_div` of regular finite terms: each
    /// product an ordinary double (normal, or zero from a zero factor), each
    /// running sum normal or zero, then the quotient as [`Self::over`]; no
    /// division where the divisor is exactly one.
    fn sum(&mut self, terms: &[(Node, Node)], divisor: Option<Node>) -> Node {
        let mut sum = None;
        for &(a, b) in terms {
            let product = self.mul(a, b);
            let zero_factor = matches!(self.known(a), Some(x) if x == 0.0)
                || matches!(self.known(b), Some(x) if x == 0.0);
            if !zero_factor {
                let normal = self.is_normal(product);
                let product_zero = self.is_zero(product);
                let a_zero = self.is_zero(a);
                let b_zero = self.is_zero(b);
                let factor = self.or(a_zero, b_zero);
                let zero = self.and(product_zero, factor);
                let ordinary = self.or(normal, zero);
                self.require(ordinary);
            }
            sum = Some(match sum {
                None => product,
                Some(sum) => {
                    let next = self.add(sum, product);
                    // A known zero product leaves a sum normal or zero so.
                    if !zero_factor {
                        let normal = self.is_normal(next);
                        let zero = self.is_zero(next);
                        let ordinary = self.or(normal, zero);
                        self.require(ordinary);
                    }
                    next
                }
            });
        }
        let sum = sum.expect("a sum of at least one term");
        match divisor {
            None => sum,
            Some(divisor) => self.over(sum, divisor),
        }
    }

    // ---- jets ----

    fn zero_jet(&mut self, point: Node, fixed: Fixed) -> Jet {
        let zero = self.k(0.0);
        let mut coefficients = vec![zero; self.count];
        coefficients[0] = point;
        Jet {
            coefficients,
            fixed,
        }
    }

    fn constant(&mut self, point: Node) -> Jet {
        self.zero_jet(point, Fixed::Known(true))
    }

    fn time(&mut self) -> Jet {
        let time = self.low.variable(variable::TIME);
        let mut jet = self.zero_jet(time, Fixed::Known(false));
        if self.count > 1 {
            jet.coefficients[1] = self.k(1.0);
        }
        jet
    }

    fn add_jets(&mut self, a: &Jet, b: &Jet, subtract: bool) -> Jet {
        let coefficients = (0..self.count)
            .map(|index| {
                let (x, y) = (a.coefficients[index], b.coefficients[index]);
                if subtract {
                    self.minus(x, y)
                } else {
                    self.plus(x, y)
                }
            })
            .collect();
        let fixed = self.fixed_and(a.fixed, b.fixed);
        Jet {
            coefficients,
            fixed,
        }
    }

    fn multiply(&mut self, a: &Jet, b: &Jet) -> Jet {
        let mut coefficients = Vec::with_capacity(self.count);
        coefficients.push(self.times(a.coefficients[0], b.coefficients[0]));
        for index in 1..self.count {
            let terms = (0..=index)
                .map(|term| (a.coefficients[term], b.coefficients[index - term]))
                .collect::<Vec<_>>();
            coefficients.push(self.sum(&terms, None));
        }
        let fixed = self.fixed_and(a.fixed, b.fixed);
        Jet {
            coefficients,
            fixed,
        }
    }

    fn divide(&mut self, a: &Jet, b: &Jet) -> Jet {
        let zero = self.is_zero(b.coefficients[0]);
        self.fail_if(zero);
        let mut coefficients = Vec::with_capacity(self.count);
        coefficients.push(self.over(a.coefficients[0], b.coefficients[0]));
        let one = self.k(1.0);
        for index in 1..self.count {
            let mut terms = Vec::with_capacity(index + 1);
            terms.push((a.coefficients[index], one));
            for term in 1..=index {
                let negated = self.neg(b.coefficients[term]);
                terms.push((negated, coefficients[index - term]));
            }
            let coefficient = self.sum(&terms, Some(b.coefficients[0]));
            coefficients.push(coefficient);
        }
        let fixed = self.fixed_and(a.fixed, b.fixed);
        Jet {
            coefficients,
            fixed,
        }
    }

    fn scale(&mut self, value: &Jet, scale: Node) -> Jet {
        let coefficients = value
            .coefficients
            .iter()
            .map(|&coefficient| self.times(coefficient, scale))
            .collect();
        Jet {
            coefficients,
            fixed: value.fixed,
        }
    }

    fn scale_k(&mut self, value: &Jet, scale: f64) -> Jet {
        let scale = self.k(scale);
        self.scale(value, scale)
    }

    fn differentiated(&mut self, value: &Jet) -> Jet {
        let zero = self.k(0.0);
        let mut coefficients = vec![zero; self.count];
        for index in 1..self.count {
            let order = self.k(index as f64);
            coefficients[index - 1] = self.times(value.coefficients[index], order);
        }
        Jet {
            coefficients,
            fixed: value.fixed,
        }
    }

    fn integrated(&mut self, slope: &Jet, point: Node) -> Jet {
        let mut coefficients = Vec::with_capacity(self.count);
        coefficients.push(point);
        for index in 1..self.count {
            let order = self.k(index as f64);
            coefficients.push(self.over(slope.coefficients[index - 1], order));
        }
        // Fixed in time where the slope is and its own value is zero.
        let fixed = match slope.fixed {
            Fixed::Known(false) => Fixed::Known(false),
            fixed => {
                let zero = self.is_zero(slope.coefficients[0]);
                let zero = match self.known(zero) {
                    Some(known) => Fixed::Known(known != 0.0),
                    None => Fixed::Runtime(zero),
                };
                self.fixed_and(fixed, zero)
            }
        };
        Jet {
            coefficients,
            fixed,
        }
    }

    fn exponential(&mut self, a: &Jet) -> Jet {
        let point = self.op(SpiceOp::Exp, &[a.point()]);
        let normal = self.is_normal(point);
        self.require(normal);
        let mut coefficients = Vec::with_capacity(self.count);
        coefficients.push(point);
        for index in 1..self.count {
            let mut terms = Vec::with_capacity(index);
            for term in 0..index {
                let order = term + 1;
                let weight = self.k(order as f64);
                let scaled = self.times(a.coefficients[order], weight);
                terms.push((scaled, coefficients[index - order]));
            }
            let divisor = self.k(index as f64);
            let coefficient = self.sum(&terms, Some(divisor));
            coefficients.push(coefficient);
        }
        Jet {
            coefficients,
            fixed: a.fixed,
        }
    }

    /// The walk's `a.point().ln()` of a positive point, which
    /// [`LogarithmDomain::Ieee`]'s logarithm is from its least argument up.
    fn raw_ln(&mut self, point: Node) -> Node {
        let below = self.compare_k(Comparison::Less, point, LOGARITHM_MIN_ARGUMENT);
        self.fail_if(below);
        self.op(SpiceOp::ln(LogarithmDomain::Ieee), &[point])
    }

    fn logarithm(&mut self, a: &Jet) -> Jet {
        let positive = self.compare_k(Comparison::Greater, a.point(), 0.0);
        self.require(positive);
        let slope = self.differentiated(a);
        let slope = self.divide(&slope, a);
        let point = self.raw_ln(a.point());
        self.integrated(&slope, point)
    }

    fn square_root(&mut self, a: &Jet) -> Jet {
        let positive = self.compare_k(Comparison::Greater, a.point(), 0.0);
        self.require(positive);
        let point = self.low.builder.sqrt(a.point());
        let two = self.k(2.0);
        let divisor = self.times(two, point);
        let one = self.k(1.0);
        let mut coefficients = Vec::with_capacity(self.count);
        coefficients.push(point);
        for index in 1..self.count {
            let mut terms = Vec::with_capacity(index);
            terms.push((a.coefficients[index], one));
            for term in 1..index {
                let negated = self.neg(coefficients[term]);
                terms.push((negated, coefficients[index - term]));
            }
            let coefficient = self.sum(&terms, Some(divisor));
            coefficients.push(coefficient);
        }
        Jet {
            coefficients,
            fixed: a.fixed,
        }
    }

    fn sine_cosine(&mut self, a: &Jet, hyperbolic: bool) -> (Jet, Jet) {
        let (sine, cosine) = if hyperbolic {
            (SpiceOp::Sinh, SpiceOp::Cosh)
        } else {
            (SpiceOp::Sin, SpiceOp::Cos)
        };
        let sine = self.op(sine, &[a.point()]);
        let cosine = self.op(cosine, &[a.point()]);
        self.sine_cosine_at(a, hyperbolic, sine, cosine)
    }

    fn sine_cosine_at(
        &mut self,
        a: &Jet,
        hyperbolic: bool,
        sine_point: Node,
        cosine_point: Node,
    ) -> (Jet, Jet) {
        let mut sine = vec![sine_point];
        let mut cosine = vec![cosine_point];
        for index in 1..self.count {
            let weighted = (0..index)
                .map(|term| {
                    let order = term + 1;
                    let weight = self.k(order as f64);
                    (order, self.times(a.coefficients[order], weight))
                })
                .collect::<Vec<_>>();
            let terms = weighted
                .iter()
                .map(|&(order, scaled)| (scaled, cosine[index - order]))
                .collect::<Vec<_>>();
            let divisor = self.k(index as f64);
            let next_sine = self.sum(&terms, Some(divisor));
            sine.push(next_sine);
            let terms = weighted
                .iter()
                .map(|&(order, scaled)| (scaled, sine[index - order]))
                .collect::<Vec<_>>();
            let divisor = self.k(if hyperbolic {
                index as f64
            } else {
                -(index as f64)
            });
            let next_cosine = self.sum(&terms, Some(divisor));
            cosine.push(next_cosine);
        }
        (
            Jet {
                coefficients: sine,
                fixed: a.fixed,
            },
            Jet {
                coefficients: cosine,
                fixed: a.fixed,
            },
        )
    }

    /// 1 where `value`'s first nonzero coefficient from `skip` on is
    /// negative, 0 where it is positive or there is none.
    fn sign_negative(&mut self, value: &Jet, skip: usize) -> Node {
        let mut negative = self.k(0.0);
        for &coefficient in value.coefficients[skip..].iter().rev() {
            let nonzero = self.compare_k(Comparison::NotEqual, coefficient, 0.0);
            let below = self.compare_k(Comparison::Less, coefficient, 0.0);
            negative = self.select(nonzero, below, negative);
        }
        negative
    }

    /// The walk's `use_point`: `point` replaces the value unless it is a
    /// zero where the value is not.
    fn use_point(&mut self, value: &mut Jet, point: Node) {
        let nonzero = self.compare_k(Comparison::NotEqual, point, 0.0);
        let zero = self.is_zero(value.coefficients[0]);
        let replace = self.or(nonzero, zero);
        value.coefficients[0] = self.select(replace, point, value.coefficients[0]);
    }

    fn integer_power(&mut self, a: &Jet, exponent: f64) -> Jet {
        if !exponent.is_finite() || exponent < 0.0 || exponent.fract() != 0.0 {
            let one = self.k(1.0);
            self.fail_if(one);
            let zero = self.k(0.0);
            return self.constant(zero);
        }
        let mut power = exponent;
        let mut base = a.clone();
        let one = self.k(1.0);
        let mut result = self.constant(one);
        while power >= 1.0 {
            if power.rem_euclid(2.0) == 1.0 {
                result = self.multiply(&result, &base);
            }
            power = (0.5 * power).floor();
            if power >= 1.0 {
                base = self.multiply(&base, &base);
            }
        }
        let exponent = self.k(exponent);
        let point = self.op(SpiceOp::Pow, &[a.point(), exponent]);
        self.use_point(&mut result, point);
        result
    }

    /// The exponent's value where the kernel knows it: a literal fixed in
    /// time. A computed exponent the walk would branch on is refused.
    fn known_exponent(&self, b: &Jet) -> Result<Option<f64>, Unsupported> {
        match b.fixed {
            Fixed::Known(false) => Ok(None),
            Fixed::Known(true) => match self.low.literals.get(&b.point()) {
                Some(&value) => Ok(Some(value)),
                None => Err(Unsupported(
                    "a time derivative of a power of a computed fixed exponent".into(),
                )),
            },
            Fixed::Runtime(_) => Err(Unsupported(
                "a time derivative of a power of an exponent fixed in time at some points".into(),
            )),
        }
    }

    fn power(&mut self, a: &Jet, b: &Jet) -> Result<Jet, Unsupported> {
        if let Some(exponent) = self.known_exponent(b)?
            && exponent.fract() == 0.0
        {
            if exponent >= 0.0 {
                return Ok(self.integer_power(a, exponent));
            }
            let one = self.k(1.0);
            let one = self.constant(one);
            let power = self.integer_power(a, -exponent);
            return Ok(self.divide(&one, &power));
        }
        let logarithm = self.logarithm(a);
        let product = self.multiply(b, &logarithm);
        let mut result = self.exponential(&product);
        let point = self.op(SpiceOp::Pow, &[a.point(), b.point()]);
        self.use_point(&mut result, point);
        Ok(result)
    }

    fn absolute(&mut self, a: &Jet) -> Jet {
        let negative = self.sign_negative(a, 0);
        let negated = self.when(negative, |this| this.scale_k(a, -1.0));
        self.choose(negative, &negated, a)
    }

    fn projected_power(
        &mut self,
        a: &Jet,
        b: &Jet,
        instruction: &Instruction,
    ) -> Result<Jet, Unsupported> {
        let xyce = self.low.dialect == ExpressionDialect::Xyce;
        let negative = self.sign_negative(a, 0);
        let absolute = self.absolute(a);
        let signed_magnitude = matches!(instruction, Instruction::Pwrs)
            || (!xyce && matches!(instruction, Instruction::Pwr));
        let exponent = self.known_exponent(b)?;
        let mut result = if signed_magnitude {
            let value = self.power(&absolute, b)?;
            let negated = self.when(negative, |this| this.scale_k(&value, -1.0));
            self.choose(negative, &negated, &value)
        } else if exponent.is_some_and(|exponent| exponent.fract() == 0.0) {
            self.power(a, b)?
        } else if let Some(exponent) = exponent {
            let sign = negative_base_sign(exponent);
            let negative_branch = self.when(negative, |this| {
                if sign == 0.0 {
                    let zero = this.k(0.0);
                    Ok(this.constant(zero))
                } else {
                    let value = this.power(&absolute, b)?;
                    Ok(this.scale_k(&value, sign))
                }
            })?;
            let positive = self.not(negative);
            let positive_branch = self.when(positive, |this| this.power(a, b))?;
            self.choose(negative, &negative_branch, &positive_branch)
        } else {
            // A time-varying exponent of a negative base takes a sign this
            // kernel does not compute.
            self.fail_if(negative);
            self.power(a, b)?
        };
        let op = match instruction {
            Instruction::Pwr => SpiceOp::pwr(self.low.dialect),
            Instruction::Pwrs => SpiceOp::Pwrs,
            _ => SpiceOp::Pow,
        };
        let point = self.op(op, &[a.point(), b.point()]);
        self.use_point(&mut result, point);
        Ok(result)
    }

    fn inverse_function(&mut self, a: &Jet, instruction: &Instruction) -> Jet {
        let xyce = self.low.dialect == ExpressionDialect::Xyce;
        let point = a.point();
        let op = match instruction {
            Instruction::Asin => SpiceOp::Asin,
            Instruction::Acos => SpiceOp::Acos,
            Instruction::Atan => SpiceOp::Atan,
            Instruction::Asinh => SpiceOp::Asinh,
            Instruction::Acosh => SpiceOp::Acosh,
            Instruction::Atanh if xyce => SpiceOp::XyceAtanh,
            _ => SpiceOp::Atanh,
        };
        let value = self.op(op, &[point]);
        let magnitude = self.abs(point);
        // Where the walk holds the value fixed: off the domain of asin and
        // acos, and past Xyce's atanh clamp.
        let held = match instruction {
            Instruction::Asin | Instruction::Acos => {
                Some(self.compare_k(Comparison::Greater, magnitude, 1.0))
            }
            Instruction::Atanh if xyce => {
                let limit = 1.0 - XYCE_ATANH_EPSILON;
                let at = self.compare_k(Comparison::Equal, magnitude, limit);
                self.fail_if(at);
                Some(self.compare_k(Comparison::Greater, magnitude, limit))
            }
            _ => None,
        };
        let live = match held {
            Some(held) => self.not(held),
            None => self.k(1.0),
        };
        let slope_jet = self.when(live, |this| {
            let wide = matches!(
                instruction,
                Instruction::Atan | Instruction::Asinh | Instruction::Acosh
            );
            let inverse = if wide {
                let one = this.k(1.0);
                let scale = this.max(magnitude, one);
                this.div(one, scale)
            } else {
                this.k(1.0)
            };
            let normalized = this.scale(a, inverse);
            let square = this.multiply(&normalized, &normalized);
            let one = this.k(1.0);
            let one = this.constant(one);
            let one = this.scale(&one, inverse);
            let one = this.scale(&one, inverse);
            let positive = matches!(instruction, Instruction::Atan | Instruction::Asinh);
            let quadratic = if matches!(instruction, Instruction::Acosh) {
                this.add_jets(&square, &one, true)
            } else {
                this.add_jets(&one, &square, !positive)
            };
            let denominator = if matches!(instruction, Instruction::Atan | Instruction::Atanh) {
                quadratic
            } else {
                this.square_root(&quadratic)
            };
            let numerator = this.differentiated(a);
            let mut numerator = this.scale(&numerator, inverse);
            if matches!(instruction, Instruction::Atan) {
                numerator = this.scale(&numerator, inverse);
            }
            let mut slope = this.divide(&numerator, &denominator);
            if matches!(instruction, Instruction::Acos) {
                slope = this.scale_k(&slope, -1.0);
            }
            this.integrated(&slope, value)
        });
        match held {
            Some(held) => {
                let fixed = self.constant(value);
                self.choose(held, &fixed, &slope_jet)
            }
            None => slope_jet,
        }
    }

    fn polar_angle(&mut self, y: &Jet, x: &Jet) -> Jet {
        let point = self.op(SpiceOp::Atan2, &[y.point(), x.point()]);
        let x_negative = self.compare_k(Comparison::Less, x.point(), 0.0);
        let y_zero = self.is_zero(y.point());
        let y_fixed = self.fixed_node(y.fixed);
        let y_moving = self.not(y_fixed);
        let refused = self.and(x_negative, y_zero);
        let refused = self.and(refused, y_moving);
        self.fail_if(refused);
        let x_magnitude = self.abs(x.point());
        let y_magnitude = self.abs(y.point());
        let scale = self.max(x_magnitude, y_magnitude);
        let one = self.k(1.0);
        let scale = self.max(scale, one);
        let inverse = self.div(one, scale);
        let x = self.scale(x, inverse);
        let y = self.scale(y, inverse);
        let dy = self.differentiated(&y);
        let dx = self.differentiated(&x);
        let left = self.multiply(&x, &dy);
        let right = self.multiply(&y, &dx);
        let numerator = self.add_jets(&left, &right, true);
        let xx = self.multiply(&x, &x);
        let yy = self.multiply(&y, &y);
        let denominator = self.add_jets(&xx, &yy, false);
        let slope = self.divide(&numerator, &denominator);
        self.integrated(&slope, point)
    }

    fn hyperbolic_tangent(&mut self, a: &Jet) -> Jet {
        let point = a.point();
        let magnitude = self.abs(point);
        let raw = self.op(SpiceOp::Tanh, &[point]);
        let small = self.compare_k(Comparison::LessEqual, magnitude, 1.0);
        let near = self.when(small, |this| {
            let (sinh, cosh) = this.sine_cosine(a, true);
            let mut result = this.divide(&sinh, &cosh);
            result.coefficients[0] = raw;
            result
        });
        let large = self.not(small);
        let far = self.when(large, |this| {
            let negative = this.compare_k(Comparison::Less, point, 0.0);
            // Xyce holds the value at its sign past the saturation threshold,
            // and reads the jet's sign at the threshold itself.
            let saturated = if this.low.dialect == ExpressionDialect::Xyce {
                let at =
                    this.compare_k(Comparison::Equal, magnitude, XYCE_TANH_SATURATION_THRESHOLD);
                this.fail_if(at);
                this.compare_k(
                    Comparison::Greater,
                    magnitude,
                    XYCE_TANH_SATURATION_THRESHOLD,
                )
            } else {
                this.k(0.0)
            };
            let unsaturated = this.not(saturated);
            let decaying = this.when(unsaturated, |this| {
                let factor = this.low.select_constants(negative, 2.0, -2.0);
                let scaled = this.scale(a, factor);
                let exponential = this.exponential(&scaled);
                let one = this.k(1.0);
                let one = this.constant(one);
                let numerator = this.add_jets(&one, &exponential, true);
                let denominator = this.add_jets(&one, &exponential, false);
                let result = this.divide(&numerator, &denominator);
                let negated = this.when(negative, |this| this.scale_k(&result, -1.0));
                let mut result = this.choose(negative, &negated, &result);
                result.coefficients[0] = raw;
                result
            });
            let signum = this.low.select_constants(negative, -1.0, 1.0);
            let held = this.constant(signum);
            this.choose(saturated, &held, &decaying)
        });
        self.choose(small, &near, &far)
    }

    // ---- instructions ----

    /// The jet of operator `instruction` over operands no operand of which
    /// is fixed in time everywhere: the walk's rule for it.
    fn rule(
        &mut self,
        instruction: &Instruction,
        a: &Jet,
        b: Option<&Jet>,
    ) -> Result<Jet, Unsupported> {
        let refused = || Unsupported("time derivatives of a construct they refuse".into());
        if let Some(b) = b {
            return match instruction {
                Instruction::Add => Ok(self.add_jets(a, b, false)),
                Instruction::Sub => Ok(self.add_jets(a, b, true)),
                Instruction::Mul => Ok(self.multiply(a, b)),
                Instruction::Div => Ok(self.divide(a, b)),
                Instruction::Atan2 => Ok(self.polar_angle(a, b)),
                Instruction::Pow
                | Instruction::FunctionPow
                | Instruction::Pwr
                | Instruction::Pwrs => self.projected_power(a, b, instruction),
                _ => Err(refused()),
            };
        }
        Ok(match instruction {
            Instruction::Neg => self.scale_k(a, -1.0),
            Instruction::Abs => self.absolute(a),
            Instruction::Sqr => self.multiply(a, a),
            Instruction::Sqrt => {
                let negative = self.compare_k(Comparison::Less, a.point(), 0.0);
                let zero = self.is_zero(a.point());
                let fixed = self.fixed_node(a.fixed);
                let fixed_zero = self.and(zero, fixed);
                let held = self.or(negative, fixed_zero);
                let live = self.not(held);
                let root = self.when(live, |this| this.square_root(a));
                let zero = self.k(0.0);
                let held_jet = self.constant(zero);
                self.choose(held, &held_jet, &root)
            }
            Instruction::Exp => self.exponential(a),
            Instruction::Ln | Instruction::Log | Instruction::Log10 => {
                let base10 = matches!(instruction, Instruction::Log10)
                    || (matches!(instruction, Instruction::Log)
                        && self.low.dialect == ExpressionDialect::Xyce);
                let at_least =
                    self.compare_k(Comparison::GreaterEqual, a.point(), LOGARITHM_MIN_ARGUMENT);
                let floor = self.k(LOGARITHM_MIN_ARGUMENT);
                let point = self.select(at_least, a.point(), floor);
                let op = if base10 {
                    SpiceOp::log10(LogarithmDomain::Guarded)
                } else {
                    SpiceOp::ln(LogarithmDomain::Guarded)
                };
                let value = self.op(op, &[point]);
                let below = self.compare_k(Comparison::Less, a.point(), LOGARITHM_MIN_ARGUMENT);
                let at = self.compare_k(Comparison::Equal, a.point(), LOGARITHM_MIN_ARGUMENT);
                // At the least argument the walk reads the jet's sign.
                self.fail_if(at);
                let fixed = self.fixed_node(a.fixed);
                let held = self.or(below, fixed);
                let live = self.not(held);
                let rule = self.when(live, |this| {
                    let mut result = this.logarithm(a);
                    if base10 {
                        result = this.scale_k(&result, 1.0 / std::f64::consts::LN_10);
                    }
                    result.coefficients[0] = value;
                    result
                });
                let held_jet = self.constant(value);
                self.choose(held, &held_jet, &rule)
            }
            Instruction::Sin => self.sine_cosine(a, false).0,
            Instruction::Cos => self.sine_cosine(a, false).1,
            Instruction::Tan => {
                let (sine, cosine) = self.sine_cosine(a, false);
                let mut value = self.divide(&sine, &cosine);
                value.coefficients[0] = self.op(SpiceOp::Tan, &[a.point()]);
                value
            }
            Instruction::Sinh => self.sine_cosine(a, true).0,
            Instruction::Cosh => self.sine_cosine(a, true).1,
            Instruction::Tanh => self.hyperbolic_tangent(a),
            Instruction::Asin
            | Instruction::Acos
            | Instruction::Atan
            | Instruction::Asinh
            | Instruction::Acosh
            | Instruction::Atanh => self.inverse_function(a, instruction),
            _ => return Err(refused()),
        })
    }

    /// The jet of operator `instruction` over `operands`: the VM's value
    /// where every operand is fixed in time, otherwise the walk's rule.
    fn operator(
        &mut self,
        instruction: &Instruction,
        operands: &[Jet],
    ) -> Result<Jet, Unsupported> {
        let refused = || Unsupported("time derivatives of a construct they refuse".into());
        let op = self.low.instruction_op(instruction).ok_or_else(refused)?;
        let mut fixed = Fixed::Known(true);
        for operand in operands {
            fixed = self.fixed_and(fixed, operand.fixed);
        }
        let fold = |this: &mut Self| {
            let points = operands.iter().map(Jet::point).collect::<Vec<_>>();
            let point = this.op(op, &points);
            this.constant(point)
        };
        let (a, b) = (&operands[0], operands.get(1));
        Ok(match fixed {
            Fixed::Known(true) => fold(self),
            Fixed::Known(false) => self.rule(instruction, a, b)?,
            Fixed::Runtime(condition) => {
                let folded = self.when(condition, fold);
                let moving = self.not(condition);
                let ruled = self.when(moving, |this| this.rule(instruction, a, b))?;
                self.choose(condition, &folded, &ruled)
            }
        })
    }

    /// The jets of the whole program, then the derivatives its last gives.
    fn program(&mut self) -> Result<Vec<Node>, Unsupported> {
        let refused = || Unsupported("time derivatives of a construct they refuse".into());
        let program = self.low.program;
        let mut stack: Vec<Jet> = Vec::new();
        for (index, instruction) in program.instructions.iter().enumerate() {
            let value = match instruction {
                Instruction::PushConst(value) => {
                    let point = if program.small_signal_constants.contains(&index) {
                        self.low.variable(variable::SMALL_SIGNAL)
                    } else {
                        self.low.literal(*value)
                    };
                    self.constant(point)
                }
                Instruction::PushTime => self.time(),
                Instruction::PushFreq => {
                    let point = self.low.variable(variable::FREQUENCY);
                    self.constant(point)
                }
                Instruction::PushTemperature => {
                    let point = self.low.variable(variable::TEMPERATURE);
                    self.constant(point)
                }
                Instruction::PushThermalVoltage => {
                    let point = self.low.variable(variable::THERMAL_VOLTAGE);
                    self.constant(point)
                }
                Instruction::PushGmin => {
                    let point = self.low.variable(variable::GMIN);
                    self.constant(point)
                }
                Instruction::Dup => stack.last().cloned().ok_or_else(refused)?,
                _ => {
                    let arity = crate::expr::TimeDerivatives::step(instruction)
                        .ok_or_else(refused)?
                        .arity();
                    if stack.len() < arity {
                        return Err(refused());
                    }
                    let operands = stack.split_off(stack.len() - arity);
                    self.operator(instruction, &operands)?
                }
            };
            // The walk refuses a value that is not finite.
            let finite = self.is_finite(value.point());
            self.require(finite);
            stack.push(value);
        }
        let jet = stack.pop().ok_or_else(refused)?;
        let mut factorial = 1.0_f64;
        let mut derivatives = Vec::with_capacity(self.count);
        for (index, &coefficient) in jet.coefficients.iter().enumerate() {
            if index != 0 {
                factorial *= index as f64;
            }
            let factorial = self.k(factorial);
            derivatives.push(self.times(coefficient, factorial));
        }
        Ok(derivatives)
    }
}
