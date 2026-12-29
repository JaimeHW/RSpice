//! Exact storage conversions for the shortreal bit functions (IEEE 1800-2017 20.5).
//! All finite binary32 values widen exactly to the existing real slot.
//! Widen NaNs by moving the payload explicitly. A hardware conversion can
//! quiet a signaling NaN or discard payload bits on some targets.

const EXP32: u32 = 0x7f80_0000;
const EXP64: u64 = 0x7ff0_0000_0000_0000;
const PAYLOAD: u32 = 0x007f_ffff;
const SHIFT: u32 = f64::MANTISSA_DIGITS - f32::MANTISSA_DIGITS;

#[inline]
pub(crate) fn decode(bits: u32) -> f64 {
    if bits & 0x7fff_ffff > EXP32 {
        let sign = u64::from(bits >> 31) << 63;
        let payload = u64::from(bits & PAYLOAD) << SHIFT;
        f64::from_bits(sign | EXP64 | payload)
    } else {
        f64::from(f32::from_bits(bits))
    }
}

#[inline]
pub(crate) fn encode(value: f64) -> u32 {
    let bits = value.to_bits();
    if bits & 0x7fff_ffff_ffff_ffff > EXP64 {
        let sign = ((bits >> 63) as u32) << 31;
        let payload = (bits >> SHIFT) as u32 & PAYLOAD;
        // Never turn a NaN with only low payload bits into infinity.
        sign | EXP32 | if payload == 0 { 0x0040_0000 } else { payload }
    } else {
        (value as f32).to_bits()
    }
}

/// Converting via f64 loses rounding information just beyond half an ULP.
/// The magnitude of every finite binary32 integer fits in u128. Check the
/// remaining words for sign extension without allocating a wide integer.
#[inline]
pub(crate) fn from_integer(value: &super::FourStateValue, signed: bool) -> u32 {
    let negative = signed && value.sign_bit() == super::FourStateBit::One;
    let width = value.width();
    let mut low = 0u128;
    for (i, (&a, &b)) in value.aval().iter().zip(value.bval()).enumerate() {
        let word = a & !b;
        if i < 4 {
            low |= u128::from(word) << (i * 32);
        } else {
            let used = (width - i as u32 * 32).min(32);
            let extension = if negative { u32::MAX >> (32 - used) } else { 0 };
            if word != extension {
                return if negative {
                    f32::NEG_INFINITY
                } else {
                    f32::INFINITY
                }
                .to_bits();
            }
        }
    }
    if !negative {
        return (low as f32).to_bits();
    }
    let magnitude = if width < 128 {
        (1u128 << width) - low
    } else if low == 0 {
        return f32::NEG_INFINITY.to_bits();
    } else {
        low.wrapping_neg()
    };
    (-(magnitude as f32)).to_bits()
}

pub(crate) fn arithmetic(op: super::RealArithmeticOp, left: f64, right: f64) -> f64 {
    use super::RealArithmeticOp::*;
    let (a, b) = (left as f32, right as f32);
    f64::from(match op {
        Add => a + b,
        Sub => a - b,
        Mul => a * b,
        Div => a / b,
        Mod => a % b,
        Pow => a.powf(b),
    })
}
