//! IEEE 1800-2017 20.9. Bit counts operate on the two storage planes in
//! parallel. Counts of zero are derived by complementing the set so padding
//! in a partial last word never contributes.
use super::{BitwiseOp, FourStateBit, FourStateValue, one_bit, truth};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BitQuery {
    CountBits,
    CountOnes,
    OneHot,
    OneHot0,
    IsUnknown,
}

impl BitQuery {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "$countbits" => Self::CountBits,
            "$countones" => Self::CountOnes,
            "$onehot" => Self::OneHot,
            "$onehot0" => Self::OneHot0,
            "$isunknown" => Self::IsUnknown,
            _ => return None,
        })
    }

    pub(crate) const fn width(self) -> u32 {
        match self {
            Self::CountBits | Self::CountOnes => 32,
            _ => 1,
        }
    }

    pub(crate) fn accepts(self, n: usize) -> bool {
        if self == Self::CountBits {
            n >= 2
        } else {
            n == 1
        }
    }

    pub(crate) fn control(bit: FourStateBit) -> u8 {
        match bit {
            FourStateBit::Zero => ZERO,
            FourStateBit::One => ONE,
            FourStateBit::Unknown => X,
            FourStateBit::HighImpedance => Z,
        }
    }

    pub(crate) fn evaluate(self, input: &FourStateValue, controls: u8) -> FourStateValue {
        let count = match self {
            Self::CountBits => count_bits(input, controls),
            Self::CountOnes => count_bits(input, ONE),
            Self::IsUnknown => u32::from(input.has_unknown()),
            Self::OneHot | Self::OneHot0 => {
                let mut seen = false;
                for (&a, &b) in input.aval().iter().zip(input.bval()) {
                    let ones = a & !b;
                    if ones != 0 {
                        if seen || !ones.is_power_of_two() {
                            return FourStateValue::zero(1);
                        }
                        seen = true;
                    }
                }
                u32::from(seen || self == Self::OneHot0)
            }
        };
        FourStateValue::from_narrow_planes(self.width(), u64::from(count), 0)
    }
}

const ZERO: u8 = 1;
const ONE: u8 = 2;
const X: u8 = 4;
const Z: u8 = 8;

/// IEEE 1364-2005 5.1.10. A known zero decides AND, and a known
/// one decides OR. Any remaining X or Z makes the result unknown.
pub(crate) fn reduction(op: BitwiseOp, value: &FourStateValue) -> Option<FourStateValue> {
    use FourStateBit::{One, Unknown, Zero};
    if !(1..=crate::semantic::MAX_DIGITAL_VECTOR_WIDTH).contains(&value.width()) {
        return None;
    }
    Some(one_bit(match op {
        BitwiseOp::Or => truth(value),
        BitwiseOp::And if count_bits(value, ZERO) != 0 => Zero,
        _ if value.has_unknown() => Unknown,
        BitwiseOp::And => One,
        BitwiseOp::Xor | BitwiseOp::Xnor => {
            let odd = count_bits(value, ONE) & 1 != 0;
            if odd ^ (op == BitwiseOp::Xnor) {
                One
            } else {
                Zero
            }
        }
    }))
}

fn count_bits(value: &FourStateValue, controls: u8) -> u32 {
    let complement = controls & ZERO != 0;
    let mask = if complement { controls ^ 15 } else { controls };
    let sum = |select: fn(u32, u32) -> u32| {
        value
            .aval()
            .iter()
            .zip(value.bval())
            .map(|(&a, &b)| select(a, b).count_ones())
            .sum::<u32>()
    };
    let count = match mask {
        0 => 0,
        ONE => sum(|a, b| a & !b),
        X => sum(|a, b| a & b),
        Z => sum(|a, b| !a & b),
        m if m == X | Z => sum(|_, b| b),
        m if m == ONE | X => sum(|a, _| a),
        m if m == ONE | Z => sum(|a, b| a ^ b),
        _ => sum(|a, b| a | b),
    };
    if complement {
        value.width() - count
    } else {
        count
    }
}
