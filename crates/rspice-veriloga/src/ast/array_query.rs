//! IEEE 1800-2017 20.7. All of these inspect the type of the first
//! argument. Only the optional dimension expression is evaluated.
use super::{
    BITS_TYPE, DigitalExpr, Expression, IndexedPartSelectExpr, PackedSelect, SystemFunction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrayQuery {
    Dimensions,
    UnpackedDimensions,
    Left,
    Right,
    Low,
    High,
    Increment,
    Size,
}

impl ArrayQuery {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "$dimensions" => Self::Dimensions,
            "$unpacked_dimensions" => Self::UnpackedDimensions,
            "$left" => Self::Left,
            "$right" => Self::Right,
            "$low" => Self::Low,
            "$high" => Self::High,
            "$increment" => Self::Increment,
            "$size" => Self::Size,
            _ => return None,
        })
    }

    pub(crate) fn accepts_dimension(self) -> bool {
        !matches!(self, Self::Dimensions | Self::UnpackedDimensions)
    }
}

impl Expression {
    /// Visit a query's conditional tree in source order. Conditions are
    /// ordinary expressions. Each result arm may be a fixed subarray.
    pub(crate) fn query_terms(&self) -> impl Iterator<Item = (&Self, bool)> {
        self.query_terms_by(std::convert::identity)
    }

    fn query_terms_by<'a>(
        &'a self,
        mut source: impl FnMut(&'a Self) -> &'a Self,
    ) -> impl Iterator<Item = (&'a Self, bool)> {
        let mut current = Some(self);
        let mut pending = Vec::new();
        std::iter::from_fn(move || {
            let term = source(current.take().or_else(|| pending.pop())?);
            if let Self::Conditional(branch) = term {
                current = Some(branch.then_expr.as_ref());
                pending.push(branch.else_expr.as_ref());
                Some((branch.condition.as_ref(), false))
            } else {
                Some((term, true))
            }
        })
    }

    pub(crate) fn query_arms(&self) -> impl Iterator<Item = &Self> {
        self.query_arms_by(std::convert::identity)
    }

    pub(crate) fn query_arms_by<'a>(
        &'a self,
        source: impl FnMut(&'a Self) -> &'a Self,
    ) -> impl Iterator<Item = &'a Self> {
        self.query_terms_by(source)
            .filter(|(_, arm)| *arm)
            .map(|(expr, _)| expr)
    }

    /// Follow the operand supplying packed dimensions. Flag shifts so
    /// the query can distinguish a shifted enum from an ordinary vector.
    pub(crate) fn dimension_operand(&self) -> Option<(&Self, bool)> {
        use super::{BinaryOp, UnaryOp};
        match self {
            Self::Unary(op) if matches!(op.op, UnaryOp::Pos | UnaryOp::Neg | UnaryOp::BitNot) => {
                Some((&op.operand, false))
            }
            Self::Binary(op) if matches!(op.op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Pow) => {
                Some((&op.left, !matches!(op.op, BinaryOp::Pow)))
            }
            Self::Digital(DigitalExpr::ArithmeticShiftRight(op)) => Some((&op.left, true)),
            _ => None,
        }
    }

    /// Visit just the leaves supplying packed dimensions, leaving predicates
    /// and other operands intact for type checking. The flag distinguishes
    /// an expression arm from a direct reference.
    pub(crate) fn visit_dimension_sources_mut(&mut self, mut visit: impl FnMut(&mut Self, bool)) {
        let mut pending = Vec::new();
        let mut current = Some((self, false));
        while let Some((mut source, mut inherited)) = current.take().or_else(|| pending.pop()) {
            while source.dimension_operand().is_some() {
                inherited = true;
                source = match source {
                    Self::Unary(op) => &mut op.operand,
                    Self::Binary(op) => &mut op.left,
                    Self::Digital(DigitalExpr::ArithmeticShiftRight(op)) => &mut op.left,
                    _ => break,
                };
            }
            match source {
                Self::Conditional(branch) => {
                    current = Some((branch.then_expr.as_mut(), true));
                    pending.push((branch.else_expr.as_mut(), true));
                }
                leaf => visit(leaf, inherited),
            }
        }
    }
}

impl SystemFunction {
    pub(crate) fn is_subarray(&self) -> bool {
        matches!(
            self.name.as_str(),
            super::PACKED_SUBARRAY | super::PARAMETER_SUBARRAY
        )
    }

    pub(crate) fn is_object_query(&self) -> bool {
        self.is_subarray()
            || matches!(self.name.as_str(), "$bits" | BITS_TYPE)
            || ArrayQuery::from_name(&self.name).is_some()
    }
}

/// A range selection is an unpacked slice when it consumes fewer indices
/// than the array's unpacked rank. Otherwise it selects packed bits.
pub(crate) enum RangeSelection<'a> {
    Fixed(&'a Expression, &'a Expression),
    Indexed(&'a IndexedPartSelectExpr),
}

impl DigitalExpr {
    pub(crate) fn range_selection(
        &self,
    ) -> Option<(&smol_str::SmolStr, usize, RangeSelection<'_>)> {
        match self {
            Self::PartSelect(s) => Some((&s.name, 0, RangeSelection::Fixed(&s.msb, &s.lsb))),
            Self::ArraySelect(s) => match &s.select {
                PackedSelect::Part { msb, lsb } => Some((
                    &s.name,
                    1 + s.additional_indices.len(),
                    RangeSelection::Fixed(msb, lsb),
                )),
                _ => None,
            },
            Self::IndexedPartSelect(s) if s.member.is_none() => {
                Some((&s.name, s.indices.len(), RangeSelection::Indexed(s)))
            }
            _ => None,
        }
    }
}
