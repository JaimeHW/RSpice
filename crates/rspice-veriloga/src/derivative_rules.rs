//! A proof that a selected operand is locally independent of a particular
//! differentiation direction (or all directions in a packed row). A zero
//! numerical tangent is never such a proof: sqrt(x*x) has a cusp at zero.
//! Compare strictly even for inclusive source comparisons. At a tie a small
//! displacement can select the other arm and a singular factor must remain
//! visible. Every back end consumes the same proof before applying that factor.
//! Keep the proof local even on deep expressions and shared DAGs. Exhaustion
//! simply leaves the original (conservative) derivative in place.
pub(crate) const PROOF_BUDGET: usize = 64;

#[derive(Clone, Copy)]
pub(crate) enum Relation {
    Less,
    Greater,
    Equal,
    Unequal,
}

#[derive(Debug)]
pub(crate) enum Flat<T> {
    Never,
    Always,
    /// A predicate already computed along the incoming path.
    Predicate(T),
    Less(T, T),
    Unequal(T, T),
    Both(Box<Self>, Box<Self>),
    Select(T, Box<Self>, Box<Self>),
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

    /// Preserve the guard when either arm has its own local predicate.
    /// A predicate for an untaken arm must never be evaluated.
    pub(crate) fn branch(
        op: Relation,
        condition: T,
        left: T,
        right: T,
        yes: Self,
        no: Self,
    ) -> Self {
        if matches!(yes, Self::Always | Self::Never) && matches!(no, Self::Always | Self::Never) {
            Self::choice(op, left, right, yes.unconditional(), no.unconditional())
        } else {
            Self::Unequal(left, right).both(Self::Select(condition, Box::new(yes), Box::new(no)))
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
pub(crate) const TANH_SLOPE_LIMIT: f64 = 400.0;
