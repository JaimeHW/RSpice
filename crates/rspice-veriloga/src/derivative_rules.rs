//! A proof that a selected operand is locally independent of a particular
//! differentiation direction (or all directions in a packed row). A zero
//! numerical tangent is never such a proof: sqrt(x*x) has a cusp at zero.
//! Compare strictly even for inclusive source comparisons. At a tie a small
//! displacement can select the other arm and a singular factor must remain
//! visible. Every back end consumes the same proof before applying that factor.
//! Keep the proof local even on deep expressions and shared DAGs. Exhaustion
//! simply leaves the original (conservative) derivative in place.
pub(crate) const PROOF_BUDGET: usize = 64;

/// A raw @ can occur in an escaped source identifier. The space in each
/// compiler-only marker cannot, so even higher-order axes remain distinct.
pub(crate) const SHADOW_MARKER: &str = " @d";
pub(crate) const DDX_UPDATE_PREFIX: &str = "@ddx_update ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Relation {
    Less,
    Greater,
    Equal,
    Unequal,
}

/// A checked member selection, evaluated with the same runtime bounds
/// and rounding as the assignment. Only immutable indices may be replayed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Member<T> {
    pub index: T,
    pub lower: i64,
    pub len: u32,
    pub offset: u32,
}

/// A guard must compare the operands it read *before* the guarded write.
/// A saved Boolean alone cannot distinguish a strict selection from a tie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Guard<T> {
    pub relation: Relation,
    pub left: T,
    pub right: T,
}

/// Common view of Boolean syntax in the expression arena, HIR and SSA.
pub(crate) enum GuardExpr<T> {
    Not(T),
    Compare(Guard<T>),
    Branch(T, T, T),
    Literal(bool),
}

impl<T: Copy> Guard<T> {
    fn read(
        mut id: T,
        inspect: impl Fn(T) -> Option<GuardExpr<T>>,
    ) -> Option<(GuardExpr<T>, bool)> {
        let mut invert = false;
        for _ in 0..PROOF_BUDGET {
            match inspect(id)? {
                GuardExpr::Not(inner) => {
                    invert = !invert;
                    id = inner;
                }
                expr => return Some((expr, invert)),
            }
        }
        None
    }

    /// Account for both the !! introduced by lowering and user negations.
    pub(crate) fn boolean(id: T, inspect: impl Fn(T) -> Option<GuardExpr<T>>) -> Option<Self> {
        let (GuardExpr::Compare(g), invert) = Self::read(id, inspect)? else {
            return None;
        };
        Some(if invert { g.negated() } else { g })
    }

    fn negated(mut self) -> Self {
        self.relation = match self.relation {
            Relation::Greater => Relation::Less,
            Relation::Less => Relation::Greater,
            Relation::Equal => Relation::Unequal,
            Relation::Unequal => Relation::Equal,
        };
        self
    }

    /// At a tie in A, A && B is still locally false if B is strictly
    /// false. Likewise for A || B and true. Only compare leaves that are
    /// available on both paths. Never hoist an untaken expression.
    pub(crate) fn chain(
        self,
        yes: Condition<T>,
        no: Condition<T>,
        inspect: impl Fn(T) -> Option<GuardExpr<T>>,
        leaf: impl Fn(T) -> bool,
    ) -> Option<Flat<T>> {
        let boolean = |arm| match arm {
            Condition::Test(id) => match inspect(id)? {
                GuardExpr::Literal(v) => Some(v),
                _ => None,
            },
            _ => None,
        };
        let (first, mut skip, mut rest) = if let Some(v) = boolean(yes) {
            (self, v, no)
        } else {
            (self.negated(), boolean(no)?, yes)
        };
        // A chain is stable if one test strictly short-circuits it, or
        // every test strictly continues. Walk the nested tail only once.
        let mut any = first.strict(true);
        let mut all = first.strict(false);
        for _ in 0..PROOF_BUDGET {
            let (guard, tail) = match rest {
                Condition::Compare(g) => (g, None),
                Condition::Test(id) => {
                    let (expr, invert) = Self::read(id, &inspect)?;
                    skip ^= invert;
                    match expr {
                        GuardExpr::Branch(c, y, n) if matches!(inspect(y), Some(GuardExpr::Literal(v)) if v == skip) => {
                            (Self::boolean(c, &inspect)?, Some(n))
                        }
                        GuardExpr::Compare(g) => (g, None),
                        _ => return None,
                    }
                }
            };
            if !leaf(guard.left) || !leaf(guard.right) {
                return None;
            }
            let Some(tail) = tail else {
                return Some(
                    any.either(guard.strict(skip))
                        .either(all.both(guard.strict(!skip))),
                );
            };
            any = any.either(guard.strict(true));
            all = all.both(guard.strict(false));
            rest = Condition::Test(tail);
        }
        None
    }

    fn strict(self, truth: bool) -> Flat<T> {
        Flat::choice(self.relation, self.left, self.right, truth, !truth)
    }
}

/// semantic::capture_guard emits single-assignment condition snapshots.
/// Their saved truth values can be reused but still need a strict proof.
pub(crate) fn guard_snapshot(name: &str) -> bool {
    name.strip_prefix(crate::semantic::GUARD_PREFIX)
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Condition<T> {
    Compare(Guard<T>),
    Test(T),
}

/// Arithmetic shared by the reaching-definition and derivative proofs.
pub(crate) enum Arithmetic<T> {
    Add(T, T),
    Sub(T, T),
    Mul(T, T),
    Extreme(Relation, T, T),
    Number(f64),
    Neg(T),
}

/// Recognize three signed uses of one read. Pair equal and opposite gains
/// before adding the residual tangent so (x + k*x) - x retains k*dx even
/// when k is tiny. Keep all three differentiated terms: a nonfinite one
/// must still fail. The primal keeps its original evaluation order.
pub(crate) fn cancelling_terms<T: Copy>(
    left: T,
    right: T,
    subtract: bool,
    read: impl Fn(T) -> Option<Arithmetic<T>>,
    same: impl Fn(T, T) -> bool,
) -> Option<[(T, f64); 3]> {
    use Arithmetic::*;
    let sign = if subtract { -1.0 } else { 1.0 };
    // Inspect one nested sum, in either association. Do not flatten a
    // shared DAG or descend into the expression defining an SSA alias.
    for (sum, weight, other) in [(left, 1.0, (right, sign)), (right, sign, (left, 1.0))] {
        let (a, b) = match read(sum) {
            Some(Add(a, b)) => ((a, weight), (b, weight)),
            Some(Sub(a, b)) => ((a, weight), (b, -weight)),
            _ => continue,
        };
        let mut terms = [a, b, other];
        let signed = terms.map(|(id, w)| {
            // A merged residual row starts with zero plus its first write.
            let id = match read(id) {
                Some(Add(z, v)) if matches!(read(z), Some(Number(0.0))) => v,
                _ => id,
            };
            match read(id) {
                Some(Neg(v)) => (v, -w),
                _ => (id, w),
            }
        });
        let factors = signed.map(|(id, w)| {
            if let Some(Mul(a, b)) = read(id) {
                for (factor, input) in [(a, b), (b, a)] {
                    let k = match read(factor) {
                        Some(Number(k)) => k,
                        Some(Neg(v)) if let Some(Number(k)) = read(v) => -k,
                        _ => continue,
                    };
                    return Some((input, w * k));
                }
            }
            None
        });
        // A read can itself be a negation or product in SSA. Strip a
        // wrapper only if that exposes the common input in all three terms.
        for (base, _) in factors.into_iter().flatten() {
            let [Some(x), Some(y), Some(z)] = std::array::from_fn(|i| {
                let (id, w) = terms[i];
                if same(id, base) {
                    Some(w)
                } else if same(signed[i].0, base) {
                    Some(signed[i].1)
                } else {
                    factors[i].and_then(|(v, k)| same(v, base).then_some(k))
                }
            }) else {
                continue;
            };
            if x == -z {
                terms.swap(1, 2);
            } else if y == -z {
                terms.swap(0, 2);
            } else if x != -y {
                continue;
            }
            return Some(terms);
        }
    }
    None
}

/// A reaching definition. Capture the retained arm of a guarded write at
/// that write, even when lowering split an if/else into two assignments.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Selection<T> {
    Value(T),
    Comparison(Guard<T>),
    Branch(T, Condition<T>, Condition<T>, Condition<T>),
    ShortCircuit(T, Guard<T>, Guard<T>, bool, T, T),
    Product(T, T, [Option<(T, T)>; 2]),
    RepeatedAddend {
        residual: T,
        repeated: T,
        clamp: Option<(T, T)>,
    },
    Zero,
    Composed(T, Option<T>),
    Extreme(Relation, T, T),
    Indexed(Member<T>, T, Option<T>),
}

impl<T: Copy + Eq> Selection<T> {
    pub(crate) fn value(self) -> Option<T> {
        match self {
            Self::Value(id) => Some(id),
            _ => None,
        }
    }

    /// A replayed subscript also requires stability of the original
    /// expression on every axis. Check that in try_path before use.
    pub(crate) fn subscript(self) -> Option<T> {
        match self {
            Self::Branch(expr, ..) | Self::ShortCircuit(expr, ..) => Some(expr),
            _ => self.value(),
        }
    }

    /// Capture operands at the assignment, including the strict zero arm
    /// of a nested max(local,0). A prior Extreme already contains the old
    /// operands and must never be rebound through the current locals.
    pub(crate) fn arithmetic(
        expr: T,
        op: Arithmetic<T>,
        read: impl Fn(T) -> Option<Arithmetic<T>>,
        previous: impl Fn(T) -> Option<Self>,
        same: impl Fn(T, T) -> bool,
    ) -> Self {
        use Arithmetic::*;
        let snapshot = |id| previous(id).and_then(Self::value).unwrap_or(id);
        let zero = |id| matches!(read(id), Some(Number(0.0)));
        let capture = |id| match read(id) {
            Some(Add(a, b) | Sub(a, b)) if zero(b) => snapshot(a),
            Some(Add(a, b)) if zero(a) => snapshot(b),
            _ => snapshot(id),
        };
        let extreme = |id| {
            if let Some(Self::Extreme(op, a, b)) = previous(id) {
                return Some((op, a, b));
            }
            let Extreme(op, x, y) = read(id)? else {
                return None;
            };
            let (a, b) = (capture(x), capture(y));
            ((x, y) != (a, b)).then_some((op, a, b))
        };
        let clamp = |id| {
            let (op, a, b) = extreme(id)?;
            let (v, z) = if zero(a) {
                (b, a)
            } else if zero(b) {
                (a, b)
            } else {
                return None;
            };
            Some(if op == Relation::Greater {
                (v, z)
            } else {
                (z, v)
            })
        };
        let cancelled = |id| match read(id) {
            Some(Sub(a, b)) if same(a, b) => Some(previous(a).is_some()),
            _ if matches!(previous(id), Some(Self::Zero)) => Some(true),
            _ => None,
        };
        match op {
            Number(_) => Self::Value(expr),
            Neg(arg) => Self::composed(expr, arg, None, snapshot),
            Extreme(op, x, y) => {
                let (a, b) = (snapshot(x), snapshot(y));
                if (a, b) == (x, y) {
                    Self::Value(expr)
                } else {
                    Self::Extreme(op, a, b)
                }
            }
            Mul(left, right) => {
                let clamps = [clamp(left), clamp(right)];
                let (a, b) = (capture(left), capture(right));
                if (a, b) == (left, right) && clamps == [None, None] {
                    Self::Value(expr)
                } else {
                    Self::Product(a, b, clamps)
                }
            }
            Sub(a, b) if same(a, b) && previous(a).is_some() => Self::Zero,
            Sub(left, right)
                if let Some(Add(a, b)) = read(left)
                    && let Some(x) = repeated_addend(a, b, right, &same) =>
            {
                let (residual, repeated) = (snapshot(x), snapshot(right));
                let clamp = clamp(x);
                if (residual, repeated) == (x, right)
                    && clamp.is_none()
                    && previous(right).is_none()
                {
                    Self::Value(expr)
                } else {
                    Self::RepeatedAddend {
                        residual,
                        repeated,
                        clamp,
                    }
                }
            }
            Add(a, b)
                if let Some((x, mutable)) = cancelled(a)
                    .map(|m| (b, m))
                    .or_else(|| cancelled(b).map(|m| (a, m))) =>
            {
                if let Some((op, l, r)) = extreme(x) {
                    Self::Extreme(op, l, r)
                } else if mutable {
                    Self::Composed(snapshot(x), None)
                } else {
                    // Keep a replayable expression available to later writes.
                    Self::composed(expr, a, Some(b), snapshot)
                }
            }
            Add(a, b) | Sub(a, b) => Self::composed(expr, a, Some(b), snapshot),
        }
    }

    pub(crate) fn composed(expr: T, a: T, b: Option<T>, snapshot: impl Fn(T) -> T) -> Self {
        let operands = (snapshot(a), b.map(snapshot));
        if operands == (a, b) {
            Self::Value(expr)
        } else {
            Self::Composed(operands.0, operands.1)
        }
    }

    /// Semantic lowering represents A && B as !A ? 0 : !!B, and
    /// A || B as A ? 1 : !!B. Keep both comparisons at the write.
    pub(crate) fn short_circuit(
        expr: T,
        first: T,
        skip: bool,
        last: T,
        arms: [T; 2],
        not: impl Fn(T) -> Option<T>,
        compare: impl Fn(T) -> Option<Guard<T>>,
    ) -> Option<Self> {
        let first = if skip { first } else { not(first)? };
        let second = not(not(last)?)?;
        Some(Self::ShortCircuit(
            expr,
            compare(first)?,
            compare(second)?,
            skip,
            arms[0],
            arms[1],
        ))
    }

    pub(crate) fn guarded(
        expr: T,
        condition: Condition<T>,
        negated: bool,
        written: Condition<T>,
        retained: Condition<T>,
        prior: Option<Self>,
    ) -> Self {
        let old = match prior {
            Some(Self::Value(id)) => Condition::Test(id),
            Some(Self::Branch(_, c, y, n)) if c == condition => {
                if negated {
                    y
                } else {
                    n
                }
            }
            _ => retained,
        };
        if negated {
            Self::Branch(expr, condition, old, written)
        } else {
            Self::Branch(expr, condition, written, old)
        }
    }

    /// Apply the same reaching-definition and budget rules to the VM and
    /// postfix HIR. A comparison in either arm (including !!b in a && b)
    /// must use the operands it saw, even if a local was overwritten later.
    pub(crate) fn try_path<A: Copy, E>(
        self,
        axis: Option<A>,
        budget: &mut usize,
        chain: impl Fn(Guard<T>, Condition<T>, Condition<T>) -> Option<Flat<T>>,
        leaf: impl Fn(T) -> bool,
        stable: impl Fn(T, &mut usize) -> Result<bool, E>,
        visit: impl Fn(T, Option<A>, &mut usize) -> Result<Flat<T>, E>,
    ) -> Result<Flat<T>, E> {
        let operand = |id, axis, budget: &mut usize| {
            if stable(id, budget)? {
                visit(id, axis, budget)
            } else {
                Ok(Flat::Never)
            }
        };
        let guard_ok = |g: Guard<T>, budget: &mut usize| {
            Ok(stable(g.left, budget)? && stable(g.right, budget)?)
        };
        let mut arm = |arm| match arm {
            Condition::Test(id) => operand(id, axis, budget),
            Condition::Compare(g) if guard_ok(g, budget)? => Ok(Flat::Unequal(g.left, g.right)),
            Condition::Compare(_) => Ok(Flat::Never),
        };
        Ok(match self {
            Self::Value(v) => operand(v, axis, budget)?,
            Self::Comparison(g) => arm(Condition::Compare(g))?,
            Self::ShortCircuit(_, first, second, skip, yes, no) => {
                if !guard_ok(first, budget)? || !guard_ok(second, budget)? {
                    return Ok(Flat::Never);
                }
                let short = operand(if skip { yes } else { no }, axis, budget)?;
                let same = if short.unconditional() && leaf(second.left) && leaf(second.right) {
                    second.strict(skip)
                } else {
                    Flat::Never
                };
                let right = Flat::branch(
                    second,
                    operand(yes, axis, budget)?,
                    operand(no, axis, budget)?,
                );
                let proof = if skip {
                    Flat::branch(first, short, right)
                } else {
                    Flat::branch(first, right, short)
                };
                proof.either(same)
            }
            Self::Zero => Flat::Always,
            Self::RepeatedAddend {
                residual,
                repeated,
                clamp,
            } => {
                let proof =
                    Flat::subtraction(residual, repeated, true, |v| operand(v, axis, budget))?;
                if let Some((x, y)) = clamp
                    && stable(x, budget)?
                    && stable(y, budget)?
                {
                    proof.either(Flat::Less(x, y))
                } else {
                    proof
                }
            }
            Self::Product(a, b, clamps) => {
                let mut proof = Flat::try_product(a, b, axis, |v, dir| operand(v, dir, budget))?;
                for (x, y) in clamps.into_iter().flatten() {
                    if stable(x, budget)? && stable(y, budget)? {
                        proof = proof.either(Flat::Less(x, y));
                    }
                }
                proof
            }
            Self::Composed(a, b) => {
                let left = operand(a, axis, budget)?;
                match b {
                    None => left,
                    Some(b) => left.both(operand(b, axis, budget)?),
                }
            }
            Self::Branch(_, Condition::Test(c), y, n) => {
                Flat::selected(c, arm(Condition::Test(c))?, arm(y)?, arm(n)?)
            }
            Self::Branch(_, Condition::Compare(g), y, n) => {
                let (yes, no) = (arm(y)?, arm(n)?);
                if !guard_ok(g, budget)? {
                    return Ok(Flat::Never);
                }
                chain(g, y, n).unwrap_or_else(|| Flat::branch(g, yes, no))
            }
            Self::Extreme(op, a, b) if stable(a, budget)? && stable(b, budget)? => {
                Flat::extreme(op, a, b, visit(a, axis, budget)?, visit(b, axis, budget)?)
            }
            Self::Extreme(..) => Flat::Never,
            Self::Indexed(member, value, old) => {
                operand(member.index, None, budget)?.both(Flat::indexed(
                    member,
                    operand(value, axis, budget)?,
                    old.map(|v| operand(v, axis, budget))
                        .transpose()?
                        .unwrap_or(Flat::Never),
                ))
            }
        })
    }
}

fn repeated_addend<T: Copy>(a: T, b: T, repeated: T, same: impl Fn(T, T) -> bool) -> Option<T> {
    if same(b, repeated) {
        Some(a)
    } else if same(a, repeated) {
        Some(b)
    } else {
        None
    }
}

#[derive(Debug)]
pub(crate) enum Flat<T> {
    Never,
    Always,
    /// A predicate already computed along the incoming path.
    Predicate(T),
    Zero(T),
    Less(T, T),
    Unequal(T, T),
    Both(Box<Self>, Box<Self>),
    Select(Box<Self>, Box<Self>, Box<Self>),
    Indexed(Member<T>, Box<Self>, Box<Self>),
    Either(Box<Self>, Box<Self>),
}

impl<T> Flat<T> {
    pub(crate) fn unconditional(&self) -> bool {
        matches!(self, Self::Always)
    }

    pub(crate) fn both(self, other: Self) -> Self {
        match (self, other) {
            (Self::Never, _) | (_, Self::Never) => Self::Never,
            (Self::Always, x) | (x, Self::Always) => x,
            (x, y) => Self::Both(Box::new(x), Box::new(y)),
        }
    }

    pub(crate) fn indexed(member: Member<T>, yes: Self, no: Self) -> Self {
        match (yes, no) {
            (Self::Never, Self::Never) => Self::Never,
            (Self::Always, Self::Always) => Self::Always,
            (a, b) => Self::Indexed(member, Box::new(a), Box::new(b)),
        }
    }

    pub(crate) fn either(self, other: Self) -> Self {
        match (self, other) {
            (Self::Always, _) | (_, Self::Always) => Self::Always,
            (Self::Never, x) | (x, Self::Never) => x,
            (a, b) => Self::Either(Box::new(a), Box::new(b)),
        }
    }

    /// Prove a repeated read cancels without rewriting the arithmetic.
    /// In (x + y) - y the rounded sum can lose x. A moving y is safe
    /// only where x is locally zero, even when the result itself is zero.
    pub(crate) fn difference<E>(
        left: T,
        right: T,
        sum: Option<(T, T)>,
        same: impl Fn(T, T) -> bool,
        visit: impl FnMut(T) -> Result<Self, E>,
    ) -> Result<Self, E>
    where
        T: Copy,
    {
        if same(left, right) {
            return Ok(Self::Always);
        }
        let residual = sum.and_then(|(a, b)| repeated_addend(a, b, right, same));
        Self::subtraction(residual.unwrap_or(left), right, residual.is_some(), visit)
    }

    fn subtraction<E>(
        left: T,
        right: T,
        repeated: bool,
        mut visit: impl FnMut(T) -> Result<Self, E>,
    ) -> Result<Self, E>
    where
        T: Copy,
    {
        let a = visit(left)?;
        if matches!(a, Self::Never) {
            return Ok(a);
        }
        let b = visit(right)?;
        Ok(a.both(if repeated {
            b.either(Self::Zero(left))
        } else {
            b
        }))
    }

    /// If both factors are constant on this axis, so is their product.
    /// To suppress a *moving* factor, the zero factor must instead be
    /// locally constant on all axes, including in scalar differentiation.
    /// Otherwise both partials of sqrt(x*y) could disappear at (0,0).
    pub(crate) fn try_product<A: Copy, E>(
        left: T,
        right: T,
        axis: Option<A>,
        mut visit: impl FnMut(T, Option<A>) -> Result<Self, E>,
    ) -> Result<Self, E>
    where
        T: Copy + PartialEq,
    {
        // A shared operand needs only one proof, even when its value is
        // zero. A moving square at zero still has no such proof.
        if left == right {
            return visit(left, axis);
        }
        let directional = if axis.is_some() {
            match (visit(left, axis)?, visit(right, axis)?) {
                (Self::Always, Self::Always) => return Ok(Self::Always),
                (Self::Never, Self::Never) => return Ok(Self::Never),
                (Self::Never, _) => return Ok(visit(right, None)?.both(Self::Zero(right))),
                (_, Self::Never) => return Ok(visit(left, None)?.both(Self::Zero(left))),
                (a, b) => a.both(b),
            }
        } else {
            Self::Never
        };
        Ok(
            directional.either(match (visit(left, None)?, visit(right, None)?) {
                (Self::Never, b) => b.both(Self::Zero(right)),
                (a, Self::Never) => a.both(Self::Zero(left)),
                (Self::Always, b) => b.either(Self::Zero(left)),
                (a, Self::Always) => a.either(Self::Zero(right)),
                // Duplicate only a single comparison, never a proof tree.
                (a, Self::Less(x, y)) => a
                    .both(Self::Less(x, y).either(Self::Zero(left)))
                    .either(Self::Less(x, y).both(Self::Zero(right))),
                (Self::Less(x, y), b) => b
                    .both(Self::Less(x, y).either(Self::Zero(right)))
                    .either(Self::Less(x, y).both(Self::Zero(left))),
                (a, b) => a.both(b),
            }),
        )
    }

    pub(crate) fn product<A: Copy>(
        left: T,
        right: T,
        axis: Option<A>,
        mut visit: impl FnMut(T, Option<A>) -> Self,
    ) -> Self
    where
        T: Copy + PartialEq,
    {
        let Ok(proof) = Self::try_product(left, right, axis, |id, dir| {
            Ok::<_, std::convert::Infallible>(visit(id, dir))
        });
        proof
    }

    pub(crate) fn selected(test: T, stable: Self, yes: Self, no: Self) -> Self {
        match (&yes, &no) {
            (Self::Never, Self::Never) => Self::Never,
            (Self::Always, Self::Always) => stable,
            _ => stable.both(Self::Select(
                Box::new(Self::Predicate(test)),
                Box::new(yes),
                Box::new(no),
            )),
        }
    }

    /// Both min/max operands are evaluated. A nested constant arm can
    /// therefore use both existing values, with strict comparisons at ties.
    pub(crate) fn extreme(op: Relation, left: T, right: T, a: Self, b: Self) -> Self
    where
        T: Copy,
    {
        if a.unconditional() && b.unconditional() {
            return Self::Always;
        }
        Self::choice(op, left, right, true, false)
            .both(a)
            .either(Self::choice(op, left, right, false, true).both(b))
    }

    /// Preserve the guard when either arm has its own local predicate.
    /// A predicate for an untaken arm must never be evaluated.
    pub(crate) fn branch(guard: Guard<T>, yes: Self, no: Self) -> Self
    where
        T: Copy,
    {
        let Guard {
            relation,
            left,
            right,
        } = guard;
        if matches!(yes, Self::Always | Self::Never) && matches!(no, Self::Always | Self::Never) {
            Self::choice(
                relation,
                left,
                right,
                yes.unconditional(),
                no.unconditional(),
            )
        } else {
            // The strict comparison is equivalent to the source condition
            // away from ties, and uses only the captured operands.
            let taken = Self::choice(relation, left, right, true, false);
            Self::Unequal(left, right).both(Self::Select(
                Box::new(taken),
                Box::new(yes),
                Box::new(no),
            ))
        }
    }

    pub(crate) fn choice(
        op: Relation,
        left: T,
        right: T,
        then_flat: bool,
        else_flat: bool,
    ) -> Self {
        match (op, then_flat, else_flat) {
            (_, false, false) => Self::Never,
            (_, true, true) | (Relation::Unequal, true, _) | (Relation::Equal, _, true) => {
                Self::Unequal(left, right)
            }
            (Relation::Less, true, _) | (Relation::Greater, _, true) => Self::Less(left, right),
            (Relation::Greater, true, _) | (Relation::Less, _, true) => Self::Less(right, left),
            _ => Self::Never,
        }
    }
}

// tanh'(x) = (1 / cosh(x))². Above |x|=400 even the mathematical
// slope rounds to zero in binary64. Saturate the argument there to keep
// cosh, sinh and higher derivatives finite, and square *after* inversion.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) const TANH_SLOPE_LIMIT: f64 = 400.0;

/// At b<1 the reduced power can overflow at a positive subnormal base
/// even when the incoming tangent makes the result ordinary. Keep u^b
/// and divide the scaled product by u. At b>=1 use u^(b-1) directly,
/// preserving zero bias and derivatives of powers that round to zero.
/// Runtime exponents use the same comparison in both expression IRs.
pub(crate) fn power_uses_ratio(b: f64) -> bool {
    b < 1.0
}

/// Only split literal scales small enough that any subnormal half sum
/// already has zero final magnitude. For two finite tangents a and b,
/// (a + b)/2 always fits. The power-of-two shift preserves the ordinary
/// multiply rounding and permits exact recovery of an overflowing sum.
pub(crate) fn split_sum_scale(scale: f64) -> Option<f64> {
    (scale != 0.0 && scale.abs() < f64::EPSILON / 4.0).then_some(2.0 * scale)
}

/// Fold a small literal into an adjacent tangent product's checked
/// division. A subnormal literal may need a residual factor: division
/// by MAX is safe for the product of any two finite operands.
pub(crate) struct ScaledProduct<T> {
    a: T,
    b: T,
    extra: Option<T>,
    divisor: f64,
    tail: f64,
}

impl<T: Copy> ScaledProduct<T> {
    pub(crate) fn applies(scale: f64) -> bool {
        scale != 0. && scale.abs() < 1.
    }

    pub(crate) fn match_tangent(
        scale: f64,
        tangent: T,
        product: impl Fn(T) -> Option<(T, T)>,
        exponent: Option<f64>,
    ) -> Option<Self> {
        if !Self::applies(scale) {
            return None;
        }
        let (mut a, mut b) = product(tangent)?;
        let mut extra = None;
        // A split power ends with a unit or one remaining base factor.
        // In both cases the preceding product needs the exterior scale.
        if let Some(e) = exponent
            && e >= 2.
            && let Some(pair) = product(a)
        {
            if e >= 4. && e % 2. == 0. {
                extra = Some(b);
            }
            (a, b) = pair;
        }
        let inverse = scale.recip();
        let (divisor, tail) = if inverse.is_finite() {
            (inverse, 1.)
        } else {
            (f64::MAX, scale * f64::MAX)
        };
        Some(Self {
            a,
            b,
            extra,
            divisor,
            tail,
        })
    }

    pub(crate) fn factors(self, mut emit: impl FnMut(Factor<T>) -> T) -> (T, T, T, Option<T>) {
        use Factor::*;
        let divisor = emit(Constant(self.divisor));
        let Some(extra) = self.extra else {
            return (
                self.a,
                self.b,
                divisor,
                (self.tail != 1.).then(|| emit(Constant(self.tail))),
            );
        };
        // Apply a remaining base larger than one before division. Smaller
        // bases stay outside to avoid underflow before a large tangent.
        let one = emit(Constant(1.));
        let abs = emit(Abs(extra));
        let small = emit(Lt(abs, one));
        let pre = emit(Select(small, one, extra));
        let factor = emit(Mul(self.b, pre));
        let post = emit(Select(small, extra, one));
        let post = if self.tail == 1. {
            post
        } else {
            let tail = emit(Constant(self.tail));
            emit(Mul(post, tail))
        };
        (self.a, factor, divisor, Some(post))
    }
}

/// Scalar operations shared by the expression IR and the two CFG AD builders.
/// Split factors are returned in multiplication order: apply the first to
/// the incoming tangent before forming a potentially unrepresentable product.
pub(crate) enum Factor<T> {
    Constant(f64),
    Abs(T),
    Exp(T),
    Sinh(T),
    Cosh(T),
    Floor(T),
    Pow(T, T),
    Add(T, T),
    Mul(T, T),
    Div(T, T),
    Lt(T, T),
    Select(T, T, T),
}

pub(crate) const ANGLE_BOOST: f64 = (1u64 << 54) as f64;

/// For atan2, divide the cross product by (y*yn + x*xn) and the
/// maximum coordinate magnitude. Below two, put that magnitude inside
/// SumProductsDiv so its numerator cannot underflow before division.
/// At a large radius reserve one bit for the sum of two projections.
/// If doubling the dot would overflow, the shorter coordinate is already
/// negligible relative to the longer one and needs no such headroom.
pub(crate) fn angle_factors<T: Copy>(
    scale: T,
    raw: [T; 2],
    weights: [T; 2],
    yn: T,
    xn: T,
    mut emit: impl FnMut(Factor<T>) -> T,
) -> (T, T, T, T) {
    use Factor::*;
    let one = emit(Constant(1.0));
    let min = emit(Constant(f64::MIN_POSITIVE));
    let lift = emit(Constant(ANGLE_BOOST));
    let subnormal = emit(Lt(scale, min));
    let boost = emit(Select(subnormal, lift, one));
    // Dividing a subnormal coordinate by (say) 0.75 rounds it before
    // its large tangent arrives. Below 2^-54 the quotient is normal.
    let threshold = emit(Constant(1.0 / ANGLE_BOOST));
    let tiny = emit(Lt(scale, threshold));
    let below_one = emit(Lt(scale, one));
    let mut weight = |raw, normalized| {
        let unscaled = emit(Select(below_one, raw, normalized));
        emit(Select(tiny, normalized, unscaled))
    };
    let y = weight(raw[0], weights[0]);
    let x = weight(raw[1], weights[1]);
    let yy = emit(Mul(y, yn));
    let xx = emit(Mul(x, xn));
    let dot = emit(Add(yy, xx));
    let two = emit(Constant(2.0));
    let half = emit(Constant(0.5));
    let limit = emit(Constant(f64::MAX / 2.));
    let room = emit(Lt(dot, limit));
    let small = emit(Lt(scale, two));
    let cap = emit(Select(room, two, one));
    let reciprocal = emit(Select(room, half, one));
    let inner = emit(Select(small, scale, cap));
    let outer = emit(Mul(scale, reciprocal));
    let outer = emit(Select(small, one, outer));
    let inner = emit(Mul(inner, boost));
    (
        emit(Mul(y, boost)),
        emit(Mul(x, boost)),
        emit(Mul(dot, inner)),
        outer,
    )
}

/// Packed rows share a primal exp(x) across every direction. Keep the
/// extra transcendental off the ordinary path even on eager back ends.
#[inline]
pub(crate) fn exp_tail(x: f64, primal: f64) -> f64 {
    use rspice_veriloga_runtime::PortableMath;
    if x < -709.0 {
        (x + 709.).va_exp()
    } else {
        primal
    }
}

/// In a scalar ddx expression the exponential itself will be
/// differentiated again. Shift its large positive tail and the checked
/// divisor together, so the inner exp'(x) * dx need not overflow before
/// the outer division. The literal divisor has magnitude in [1, MAX].
pub(crate) fn scaled_exp_pair<T: Copy>(
    argument: T,
    divisor: T,
    mut emit: impl FnMut(Factor<T>) -> T,
) -> (T, T) {
    use Factor::*;
    let threshold = emit(Constant(512.));
    let large = emit(Lt(threshold, argument));
    let shift = emit(Constant(-512.));
    let zero = emit(Constant(0.));
    let delta = emit(Select(large, shift, zero));
    let shifted = emit(Add(argument, delta));
    let decay = emit(Constant(4.377491037053051e-223)); // exp(-512)
    let one = emit(Constant(1.));
    let scale = emit(Select(large, decay, one));
    (emit(Exp(shifted)), emit(Mul(divisor, scale)))
}

/// The same range reduction for both tails using the hyperbolic
/// addition formulas. tanh(512) rounds to one in binary64, so the
/// shifted factor is (sinh(y) ± cosh(y)) times cosh(512), or vice versa.
/// Shift the argument before evaluation, including on eager routes.
pub(crate) fn scaled_hyperbolic_pair<T: Copy>(
    argument: T,
    cosh: bool,
    divisor: T,
    mut emit: impl FnMut(Factor<T>) -> T,
) -> (T, T) {
    use Factor::*;
    let threshold = emit(Constant(512.));
    let zero = emit(Constant(0.));
    let one = emit(Constant(1.));
    let minus = emit(Constant(-1.));
    let magnitude = emit(Abs(argument));
    let large = emit(Lt(threshold, magnitude));
    let negative = emit(Lt(argument, zero));
    let sign = emit(Select(negative, minus, one));
    let offset = emit(Constant(-512.));
    let offset = emit(Mul(offset, sign));
    let delta = emit(Select(large, offset, zero));
    let y = emit(Add(argument, delta));
    let (s, c) = (emit(Sinh(y)), emit(Cosh(y)));
    let (base, other) = if cosh { (c, s) } else { (s, c) };
    let correction = emit(Mul(sign, other));
    let adjusted = emit(Add(base, correction));
    let factor = emit(Select(large, adjusted, base));
    let decay = emit(Constant(8.754982074106102e-223)); // 1/cosh(512)
    let scale = emit(Select(large, decay, one));
    (factor, emit(Mul(divisor, scale)))
}

/// Return factors for dx*exp(x). Shift only the tail. In particular, never
/// multiply a large dx by exp(+shift) or evaluate a positive shifted exponent
/// on an inactive path. Keeping the shift constant also preserves curvature.
pub(crate) fn exp_factors<T: Copy>(x: T, mut emit: impl FnMut(Factor<T>) -> T) -> (T, T) {
    use Factor::*;
    let threshold = emit(Constant(-709.0));
    let tiny = emit(Lt(x, threshold));
    let shift = emit(Constant(709.0));
    let zero = emit(Constant(0.0));
    let delta = emit(Select(tiny, shift, zero));
    let argument = emit(Add(x, delta));
    let one = emit(Constant(1.0));
    let decay = emit(Constant(1.216780750623423e-308)); // exp(-709)
    let scale = emit(Select(tiny, decay, one));
    (scale, emit(Exp(argument)))
}

pub(crate) enum QuotientInput {
    Primal,
    /// The quotient itself will be differentiated again, but the
    /// numerator has no independent AC component.
    Static,
    /// The numerator may contain an operator derivative.
    Tangent,
}

/// In (dl - (l/r)*dr)/r the coefficient l/r may already be zero. Shift
/// 768 exponent bits from dr into l before division when the quotient is
/// subnormal. A still smaller quotient cannot give a representable contribution
/// after the final division by r. Normal quotients retain their rounding.
/// The third result optionally weights both dl and the final divisor.
pub(crate) fn quotient_factors<T: Copy>(
    left: T,
    right: T,
    cached: Option<T>,
    input: QuotientInput,
    mut emit: impl FnMut(Factor<T>) -> T,
) -> (T, T, Option<T>) {
    use Factor::*;
    let min = emit(Constant(f64::MIN_POSITIVE));
    let (magnitude, bound) = if let Some(q) = cached {
        (emit(Abs(q)), min)
    } else {
        let a = emit(Abs(left));
        let b = emit(Abs(right));
        (a, emit(Mul(min, b)))
    };
    // An exactly zero numerator needs no correction. Its higher derivatives
    // may have ordinary magnitudes even here. Shifting them by 768 bits at
    // each level can overflow or erase a representable product. A nonzero
    // numerator whose quotient rounded to zero still needs the shift.
    let cutoff = if !matches!(input, QuotientInput::Primal) {
        let a = if cached.is_some() {
            emit(Abs(left))
        } else {
            magnitude
        };
        let zero = emit(Constant(0.));
        let nonzero = emit(Lt(zero, a));
        emit(Select(nonzero, bound, zero))
    } else {
        bound
    };
    // A dynamic numerator can be subnormal at bias and large at AC.
    // Shifting its two factors in opposite directions can discard dr(0)
    // or overflow l(s). When r*r fits, keep both products in the fused
    // (dl*r - l*dr)/(r*r) operation instead. Since l is nonzero here,
    // a subnormal quotient already implies |r| >= 2^-52.
    let (tiny, fused) = if matches!(input, QuotientInput::Tangent) {
        let limit = emit(Constant(f64::from_bits((1023 + 511) << 52)));
        let denominator = emit(Abs(right));
        let large = emit(Lt(limit, denominator));
        let zero = emit(Constant(0.));
        let shift = emit(Select(large, cutoff, zero));
        let fuse = emit(Select(large, zero, cutoff));
        (emit(Lt(magnitude, shift)), Some(emit(Lt(magnitude, fuse))))
    } else {
        (emit(Lt(magnitude, cutoff)), None)
    };
    let up = emit(Constant(f64::from_bits((1023 + 768) << 52)));
    let down = emit(Constant(f64::from_bits((1023 - 768) << 52)));
    let one = emit(Constant(1.0));
    let scale = emit(Select(tiny, up, one));
    let inverse = emit(Select(tiny, down, one));
    let numerator = emit(Mul(left, scale));
    let scaled = emit(Div(numerator, right));
    // Rust can inline the one-use correction into the tiny arm. Eager
    // back ends instead emit only the scaled quotient, with no extra divide.
    let quotient = match cached {
        Some(q) => emit(Select(tiny, scaled, q)),
        None => scaled,
    };
    if let Some(fused) = fused {
        let weight = emit(Select(fused, right, one));
        (inverse, emit(Select(fused, left, quotient)), Some(weight))
    } else {
        (inverse, quotient, None)
    }
}

/// Split a^r where r is the exponent of the base term (usually b-1).
/// One power suffices. For a negative base use an integral half and
/// supply the remaining factor of a for odd integer powers. Keep r<=1
/// intact so that the ratio and zero-bias rules retain their domains.
pub(crate) fn power_factors<T: Copy>(
    base: T,
    exponent: T,
    literal: Option<f64>,
    mut emit: impl FnMut(Factor<T>) -> T,
) -> (T, T, T) {
    use Factor::*;
    if let Some(r) = literal {
        if r <= 1.0 {
            let one = emit(Constant(1.0));
            return (one, emit(Pow(base, exponent)), one);
        }
        let odd = r % 2.0 == 1.0;
        let k = if odd { (r - 1.0) * 0.5 } else { r * 0.5 };
        let h = if k == 1.0 {
            base
        } else {
            let half = emit(Constant(k));
            emit(Pow(base, half))
        };
        return (h, h, if odd { base } else { emit(Constant(1.0)) });
    }
    let zero = emit(Constant(0.0));
    let one = emit(Constant(1.0));
    let half = emit(Constant(0.5));
    let split = emit(Lt(one, exponent));
    let negative = emit(Lt(base, zero));
    let k = emit(Mul(half, exponent));
    let whole = emit(Floor(k));
    let signed_half = emit(Select(negative, whole, k));
    let reduced = emit(Select(split, signed_half, exponent));
    let h = emit(Pow(base, reduced));
    let odd = emit(Lt(signed_half, k));
    let extra = emit(Select(odd, base, one));
    let first = emit(Select(split, h, one));
    let extra = emit(Select(split, extra, one));
    (first, h, extra)
}

/// Scalar ddx will itself be differentiated. Distribute very large gains
/// over both halves so that the next product rule can stay finite too.
pub(crate) fn balance_power<T: Copy>(
    d: T,
    first: T,
    second: T,
    mut emit: impl FnMut(Factor<T>) -> T,
) -> (T, T) {
    use Factor::*;
    let one = emit(Constant(1.0));
    let limit = emit(Constant(f64::from_bits((1023 + 512) << 52)));
    let gain = emit(Abs(d));
    let large = emit(Lt(limit, gain));
    let scale = emit(Select(large, limit, one));
    let magnitude = emit(Abs(first));
    let small = emit(Lt(magnitude, one));
    let scale = emit(Select(small, scale, one));
    let reduced = emit(Div(d, scale));
    (emit(Mul(reduced, first)), emit(Mul(scale, second)))
}
