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

impl SystemFunction {
    pub(crate) fn is_object_query(&self) -> bool {
        matches!(
            self.name.as_str(),
            "$bits" | BITS_TYPE | super::PACKED_SUBARRAY
        ) || ArrayQuery::from_name(&self.name).is_some()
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
