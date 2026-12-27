//! IEEE 1800-2017 20.7. All of these inspect the type of the first
//! argument. Only the optional dimension expression is evaluated.
use super::{BITS_TYPE, SystemFunction};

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
        matches!(self.name.as_str(), "$bits" | BITS_TYPE)
            || ArrayQuery::from_name(&self.name).is_some()
    }
}
