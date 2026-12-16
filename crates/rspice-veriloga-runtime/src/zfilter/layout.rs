//! Shared lazy definition and operand layout for VM, native, Wasm and offline models.

#[cfg(any(feature = "serde", test))]
use serde::{Deserialize, Serialize};

/// Stack layout of one Zi polynomial's lazy-freeze operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(Serialize, Deserialize))]
pub enum ZiPolynomialLayout {
    Coefficients { len: usize },
    Roots { len: usize },
}

impl ZiPolynomialLayout {
    pub fn checked_value_count(self) -> Option<usize> {
        match self {
            Self::Coefficients { len } => Some(len),
            Self::Roots { len } => len.checked_mul(2),
        }
    }

    pub fn value_count(self) -> usize {
        self.checked_value_count().unwrap_or(usize::MAX)
    }

    /// Number of `f64` coefficients this polynomial installs when its site
    /// freezes. A coefficient list installs its own length; `len` roots
    /// expand to a monic polynomial of `len + 1` coefficients. Both counts
    /// are syntactic, so a Zi filter's coefficient widths are fixed at
    /// compile time even though its values are per-instance.
    pub fn coefficient_count(self) -> usize {
        match self {
            Self::Coefficients { len } => len,
            Self::Roots { len } => len.saturating_add(1),
        }
    }

    pub fn definition_len(self) -> usize {
        match self {
            Self::Coefficients { len } | Self::Roots { len } => len,
        }
    }

    pub fn is_roots(self) -> bool {
        matches!(self, Self::Roots { .. })
    }
}

/// Runtime metadata shared by VM and native Zi helpers. Operand order is
/// numerator values, denominator values, period, first-transition time,
/// input/action, then dynamic transition time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(Serialize, Deserialize))]
pub struct ZiRuntimeLayout {
    pub filter_id: usize,
    pub numerator: ZiPolynomialLayout,
    pub denominator: ZiPolynomialLayout,
    pub direct_assignment: bool,
}

impl ZiRuntimeLayout {
    #[cfg(any(test, feature = "test-support"))]
    pub const fn unit_coefficients(filter_id: usize) -> Self {
        Self {
            filter_id,
            numerator: ZiPolynomialLayout::Coefficients { len: 1 },
            denominator: ZiPolynomialLayout::Coefficients { len: 1 },
            direct_assignment: false,
        }
    }

    pub fn checked_operand_count(self) -> Option<usize> {
        self.numerator
            .checked_value_count()?
            .checked_add(self.denominator.checked_value_count()?)?
            .checked_add(crate::zfilter::ZI_FIXED_RUNTIME_OPERANDS)
    }

    pub fn validate_operand_budget(self) -> Result<usize, crate::zfilter::ZiFilterError> {
        let numerator = self.numerator.checked_value_count().ok_or_else(|| {
            crate::zfilter::ZiFilterError::InvalidDefinition(
                "Zi numerator root scalar count overflows usize".into(),
            )
        })?;
        let denominator = self.denominator.checked_value_count().ok_or_else(|| {
            crate::zfilter::ZiFilterError::InvalidDefinition(
                "Zi denominator root scalar count overflows usize".into(),
            )
        })?;
        crate::zfilter::validate_zi_runtime_operand_budget("Zi filter", numerator, denominator)
    }

    pub fn operand_count(self) -> usize {
        self.checked_operand_count().unwrap_or(usize::MAX)
    }

    /// Pack the layout into the native helper's third machine-word argument.
    /// Native execution is 64-bit; limits are checked instead of truncating.
    pub fn native_descriptor(self) -> Option<usize> {
        const FIELD_MASK: usize = (1 << 14) - 1;
        self.validate_operand_budget().ok()?;
        if usize::BITS < 64
            || self.filter_id > u32::MAX as usize
            || self.numerator.definition_len() > FIELD_MASK
            || self.denominator.definition_len() > FIELD_MASK
        {
            return None;
        }
        let mut packed = self.filter_id as u64;
        packed |= (self.numerator.definition_len() as u64) << 32;
        packed |= u64::from(self.numerator.is_roots()) << 46;
        packed |= (self.denominator.definition_len() as u64) << 47;
        packed |= u64::from(self.denominator.is_roots()) << 61;
        packed |= u64::from(self.direct_assignment) << 62;
        usize::try_from(packed).ok()
    }

    pub fn from_native_descriptor(packed: usize) -> Option<Self> {
        let packed = packed as u64;
        if usize::BITS < 64 || packed >> 63 != 0 {
            return None;
        }
        let numerator_len = ((packed >> 32) & ((1 << 14) - 1)) as usize;
        let denominator_len = ((packed >> 47) & ((1 << 14) - 1)) as usize;
        let layout = Self {
            filter_id: packed as u32 as usize,
            numerator: if (packed >> 46) & 1 == 0 {
                ZiPolynomialLayout::Coefficients { len: numerator_len }
            } else {
                ZiPolynomialLayout::Roots { len: numerator_len }
            },
            denominator: if (packed >> 61) & 1 == 0 {
                ZiPolynomialLayout::Coefficients {
                    len: denominator_len,
                }
            } else {
                ZiPolynomialLayout::Roots {
                    len: denominator_len,
                }
            },
            direct_assignment: (packed >> 62) & 1 != 0,
        };
        layout.validate_operand_budget().ok()?;
        Some(layout)
    }

    pub fn freeze_filter(
        self,
        operands: &[f64],
    ) -> Result<crate::zfilter::ZiFilter, crate::zfilter::ZiFilterError> {
        let operand_count = self.validate_operand_budget()?;
        if operands.len() != operand_count {
            return Err(crate::zfilter::ZiFilterError::InvalidDefinition(format!(
                "lazy Zi definition expected {} operands, got {}",
                operand_count,
                operands.len()
            )));
        }
        let numerator_values = self.numerator.checked_value_count().ok_or_else(|| {
            crate::zfilter::ZiFilterError::InvalidDefinition(
                "Zi numerator root scalar count overflows usize".into(),
            )
        })?;
        let denominator_values = self.denominator.checked_value_count().ok_or_else(|| {
            crate::zfilter::ZiFilterError::InvalidDefinition(
                "Zi denominator root scalar count overflows usize".into(),
            )
        })?;
        let numerator = freeze_zi_polynomial(self.numerator, &operands[..numerator_values])?;
        let denominator = freeze_zi_polynomial(
            self.denominator,
            &operands[numerator_values..numerator_values + denominator_values],
        )?;
        let period_index = numerator_values + denominator_values;
        let period = operands[period_index];
        let first_transition = operands[period_index + 1];
        crate::zfilter::ZiFilter::new_with_timing(numerator, denominator, period, first_transition)
    }
}

fn freeze_zi_polynomial(
    layout: ZiPolynomialLayout,
    values: &[f64],
) -> Result<Vec<f64>, crate::zfilter::ZiFilterError> {
    match layout {
        ZiPolynomialLayout::Coefficients { len } => {
            if values.len() != len {
                return Err(crate::zfilter::ZiFilterError::InvalidDefinition(format!(
                    "Zi coefficient definition expected {len} values, got {}",
                    values.len()
                )));
            }
            Ok(values.to_vec())
        }
        ZiPolynomialLayout::Roots { len } => {
            let scalar_count = len.checked_mul(2).ok_or_else(|| {
                crate::zfilter::ZiFilterError::InvalidDefinition(
                    "Zi root scalar count overflows usize".into(),
                )
            })?;
            if values.len() != scalar_count {
                return Err(crate::zfilter::ZiFilterError::InvalidDefinition(format!(
                    "Zi root definition expected {} scalar values, got {}",
                    scalar_count,
                    values.len()
                )));
            }
            crate::zfilter::z_roots_to_coefficients(
                &values
                    .chunks_exact(2)
                    .map(|pair| (pair[0], pair[1]))
                    .collect::<Vec<_>>(),
            )
            .map_err(crate::zfilter::ZiFilterError::InvalidDefinition)
        }
    }
}
