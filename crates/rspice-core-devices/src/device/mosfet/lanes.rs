//! Numbers to write a transistor's equations in, so that one text serves one
//! transistor or several at a time.
//!
//! Each lane is worked out as a number alone is, to the last bit: the
//! operations are IEEE 754's, and none is fused with another.
//!
//! Functions on [`Lanes`] are always inlined and keep their arithmetic out of
//! closures. The compiler gives a closure to a function of its own, which
//! would not be compiled for the processor that its caller is.

use crate::Value;
use std::ops::{Add, BitAnd, BitOr, Div, Mul, Neg, Not, Sub};

/// What a [`Lanes::Mask`] can choose between, lane by lane.
#[doc(hidden)]
pub trait Choice<Mask: Copy>: Copy {
    /// `a` where `mask` holds, else `b`.
    fn select(mask: Mask, a: Self, b: Self) -> Self;
}

impl<Mask: Copy, A: Choice<Mask>, B: Choice<Mask>> Choice<Mask> for (A, B) {
    #[inline(always)]
    fn select(mask: Mask, a: Self, b: Self) -> Self {
        (A::select(mask, a.0, b.0), B::select(mask, a.1, b.1))
    }
}

impl<Mask: Copy, A: Choice<Mask>, const N: usize> Choice<Mask> for [A; N] {
    #[inline(always)]
    fn select(mask: Mask, a: Self, b: Self) -> Self {
        let mut chosen = b;
        for index in 0..N {
            chosen[index] = A::select(mask, a[index], b[index]);
        }
        chosen
    }
}

/// A number, or several side by side.
#[doc(hidden)]
pub trait Lanes:
    Choice<Self::Mask>
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + Div<Output = Self>
    + Neg<Output = Self>
{
    /// Whether something holds, for each lane.
    type Mask: Copy
        + BitAnd<Output = Self::Mask>
        + BitOr<Output = Self::Mask>
        + Not<Output = Self::Mask>;

    const COUNT: usize;

    /// `value` in every lane.
    fn all(value: Value) -> Self;
    /// What `of` gives for the number of each lane.
    fn from_lanes(of: impl FnMut(usize) -> Value) -> Self;
    fn lane(self, lane: usize) -> Value;

    fn abs(self) -> Self;
    fn sqrt(self) -> Self;
    /// The greater and the lesser of two numbers, neither of them undefined.
    fn max(self, other: Self) -> Self;
    fn min(self, other: Self) -> Self;
    /// The number where `mask` holds, else zero.
    fn kept_where(self, mask: Self::Mask) -> Self;
    /// The exponential where `mask` holds, else nothing.
    fn exp_where(self, mask: Self::Mask) -> Self;

    /// The comparisons `<`, `<=` and `==`, which an undefined number fails.
    fn below(self, other: Self) -> Self::Mask;
    fn at_most(self, other: Self) -> Self::Mask;
    fn equals(self, other: Self) -> Self::Mask;

    /// Whether `mask` holds in any lane.
    fn any(mask: Self::Mask) -> bool;

    #[inline(always)]
    fn is_finite(self) -> Self::Mask {
        self.abs().below(Self::all(Value::INFINITY))
    }
}

/// What `$a` gives where `$mask` holds, else what `$b` gives, in numbers of
/// type `$T`. A number alone has only the one it takes worked out, several
/// have both.
#[doc(hidden)]
#[macro_export]
macro_rules! choose {
    ($T:ty: $mask:expr, $a:expr, $b:expr $(,)?) => {{
        let mask = $mask;
        if <$T as $crate::device::mosfet::Lanes>::COUNT == 1 {
            if <$T as $crate::device::mosfet::Lanes>::any(mask) {
                $a
            } else {
                $b
            }
        } else {
            $crate::device::mosfet::Choice::select(mask, $a, $b)
        }
    }};
}

impl Choice<bool> for Value {
    #[inline(always)]
    fn select(mask: bool, a: Self, b: Self) -> Self {
        if mask { a } else { b }
    }
}

impl Lanes for Value {
    type Mask = bool;

    const COUNT: usize = 1;

    #[inline(always)]
    fn all(value: Value) -> Self {
        value
    }

    #[inline(always)]
    fn from_lanes(mut of: impl FnMut(usize) -> Value) -> Self {
        of(0)
    }

    #[inline(always)]
    fn lane(self, _lane: usize) -> Value {
        self
    }

    #[inline(always)]
    fn abs(self) -> Self {
        self.abs()
    }

    #[inline(always)]
    fn sqrt(self) -> Self {
        self.sqrt()
    }

    #[inline(always)]
    fn max(self, other: Self) -> Self {
        self.max(other)
    }

    #[inline(always)]
    fn min(self, other: Self) -> Self {
        self.min(other)
    }

    #[inline(always)]
    fn kept_where(self, mask: bool) -> Self {
        if mask { self } else { 0.0 }
    }

    #[inline(always)]
    fn exp_where(self, mask: bool) -> Self {
        if mask { self.exp() } else { 0.0 }
    }

    #[inline(always)]
    fn below(self, other: Self) -> bool {
        self < other
    }

    #[inline(always)]
    fn at_most(self, other: Self) -> bool {
        self <= other
    }

    #[inline(always)]
    fn equals(self, other: Self) -> bool {
        self == other
    }

    #[inline(always)]
    fn any(mask: bool) -> bool {
        mask
    }
}

#[cfg(target_arch = "x86_64")]
#[doc(hidden)]
pub use four::{Four, FourMask};

/// Four numbers in one register of a processor with AVX2.
///
/// Only code that runs once the processor is known to have AVX2 may make or
/// use one. The functions are all inlined into such code, which is compiled
/// for AVX2.
#[cfg(target_arch = "x86_64")]
mod four {
    use super::{Choice, Lanes};
    use crate::Value;
    use std::arch::x86_64::{
        __m256d, _CMP_EQ_OQ, _CMP_LE_OQ, _CMP_LT_OQ, _mm256_add_pd, _mm256_and_pd,
        _mm256_andnot_pd, _mm256_castsi256_pd, _mm256_cmp_pd, _mm256_div_pd, _mm256_loadu_pd,
        _mm256_max_pd, _mm256_min_pd, _mm256_movemask_pd, _mm256_mul_pd, _mm256_or_pd,
        _mm256_permute2f128_pd, _mm256_set1_epi64x, _mm256_set1_pd, _mm256_sqrt_pd,
        _mm256_storeu_pd, _mm256_sub_pd, _mm256_unpackhi_pd, _mm256_unpacklo_pd, _mm256_xor_pd,
    };
    use std::ops::{Add, BitAnd, BitOr, Div, Mul, Neg, Not, Sub};

    #[derive(Clone, Copy)]
    #[doc(hidden)]
    pub struct Four(__m256d);

    /// All the bits of a lane, or none.
    #[derive(Clone, Copy)]
    #[doc(hidden)]
    pub struct FourMask(__m256d);

    // SAFETY, of every intrinsic below: the caller has found AVX2 on the
    // processor, as the module says.

    impl Four {
        #[inline(always)]
        pub fn new(values: [Value; 4]) -> Self {
            // SAFETY: the array has the four numbers the load reads.
            unsafe { Self(_mm256_loadu_pd(values.as_ptr())) }
        }

        #[inline(always)]
        pub fn to_array(self) -> [Value; 4] {
            let mut values = [0.0; 4];
            // SAFETY: the array has room for the four numbers.
            unsafe { _mm256_storeu_pd(values.as_mut_ptr(), self.0) };
            values
        }

        /// The number of each lane that `mask` holds for, else zero.
        #[inline(always)]
        pub fn mask(values: [bool; 4]) -> FourMask {
            Self::new(values.map(|holds| Value::from(u8::from(holds)))).equals(Self::all(1.0))
        }

        /// The first lanes of the four, then their second ones, and so on.
        #[inline(always)]
        pub fn transposed([a, b, c, d]: [Self; 4]) -> [Self; 4] {
            unsafe {
                let (ab, ab_odd) = (_mm256_unpacklo_pd(a.0, b.0), _mm256_unpackhi_pd(a.0, b.0));
                let (cd, cd_odd) = (_mm256_unpacklo_pd(c.0, d.0), _mm256_unpackhi_pd(c.0, d.0));
                [
                    Self(_mm256_permute2f128_pd::<0x20>(ab, cd)),
                    Self(_mm256_permute2f128_pd::<0x20>(ab_odd, cd_odd)),
                    Self(_mm256_permute2f128_pd::<0x31>(ab, cd)),
                    Self(_mm256_permute2f128_pd::<0x31>(ab_odd, cd_odd)),
                ]
            }
        }
    }

    impl FourMask {
        #[inline(always)]
        fn bits(self) -> i32 {
            unsafe { _mm256_movemask_pd(self.0) }
        }

        #[inline(always)]
        pub fn to_array(self) -> [bool; 4] {
            let bits = self.bits();
            std::array::from_fn(|lane| bits & (1 << lane) != 0)
        }
    }

    impl Choice<FourMask> for Four {
        #[inline(always)]
        fn select(mask: FourMask, a: Self, b: Self) -> Self {
            unsafe {
                let a = _mm256_and_pd(mask.0, a.0);
                Self(_mm256_or_pd(a, _mm256_andnot_pd(mask.0, b.0)))
            }
        }
    }

    impl Lanes for Four {
        type Mask = FourMask;

        const COUNT: usize = 4;

        #[inline(always)]
        fn all(value: Value) -> Self {
            unsafe { Self(_mm256_set1_pd(value)) }
        }

        #[inline(always)]
        fn from_lanes(of: impl FnMut(usize) -> Value) -> Self {
            Self::new(std::array::from_fn(of))
        }

        #[inline(always)]
        fn lane(self, lane: usize) -> Value {
            self.to_array()[lane]
        }

        #[inline(always)]
        fn abs(self) -> Self {
            unsafe { Self(_mm256_andnot_pd(_mm256_set1_pd(-0.0), self.0)) }
        }

        #[inline(always)]
        fn sqrt(self) -> Self {
            unsafe { Self(_mm256_sqrt_pd(self.0)) }
        }

        #[inline(always)]
        fn max(self, other: Self) -> Self {
            // Of two zeros the instruction gives the second operand, the
            // function the first.
            unsafe { Self(_mm256_max_pd(other.0, self.0)) }
        }

        #[inline(always)]
        fn min(self, other: Self) -> Self {
            unsafe { Self(_mm256_min_pd(other.0, self.0)) }
        }

        #[inline(always)]
        fn kept_where(self, mask: FourMask) -> Self {
            unsafe { Self(_mm256_and_pd(mask.0, self.0)) }
        }

        #[inline(always)]
        fn exp_where(self, mask: FourMask) -> Self {
            let mut bits = mask.bits();
            if bits == 0 {
                return Self::all(0.0);
            }
            let exponents = self.to_array();
            let mut values = [0.0; 4];
            while bits != 0 {
                let lane = bits.trailing_zeros() as usize;
                values[lane] = exponents[lane].exp();
                bits &= bits - 1;
            }
            Self::new(values)
        }

        #[inline(always)]
        fn below(self, other: Self) -> FourMask {
            unsafe { FourMask(_mm256_cmp_pd::<_CMP_LT_OQ>(self.0, other.0)) }
        }

        #[inline(always)]
        fn at_most(self, other: Self) -> FourMask {
            unsafe { FourMask(_mm256_cmp_pd::<_CMP_LE_OQ>(self.0, other.0)) }
        }

        #[inline(always)]
        fn equals(self, other: Self) -> FourMask {
            unsafe { FourMask(_mm256_cmp_pd::<_CMP_EQ_OQ>(self.0, other.0)) }
        }

        #[inline(always)]
        fn any(mask: FourMask) -> bool {
            mask.bits() != 0
        }
    }

    impl Add for Four {
        type Output = Self;

        #[inline(always)]
        fn add(self, other: Self) -> Self {
            unsafe { Self(_mm256_add_pd(self.0, other.0)) }
        }
    }

    impl Sub for Four {
        type Output = Self;

        #[inline(always)]
        fn sub(self, other: Self) -> Self {
            unsafe { Self(_mm256_sub_pd(self.0, other.0)) }
        }
    }

    impl Mul for Four {
        type Output = Self;

        #[inline(always)]
        fn mul(self, other: Self) -> Self {
            unsafe { Self(_mm256_mul_pd(self.0, other.0)) }
        }
    }

    impl Div for Four {
        type Output = Self;

        #[inline(always)]
        fn div(self, other: Self) -> Self {
            unsafe { Self(_mm256_div_pd(self.0, other.0)) }
        }
    }

    impl Neg for Four {
        type Output = Self;

        #[inline(always)]
        fn neg(self) -> Self {
            unsafe { Self(_mm256_xor_pd(self.0, _mm256_set1_pd(-0.0))) }
        }
    }

    impl BitAnd for FourMask {
        type Output = Self;

        #[inline(always)]
        fn bitand(self, other: Self) -> Self {
            unsafe { Self(_mm256_and_pd(self.0, other.0)) }
        }
    }

    impl BitOr for FourMask {
        type Output = Self;

        #[inline(always)]
        fn bitor(self, other: Self) -> Self {
            unsafe { Self(_mm256_or_pd(self.0, other.0)) }
        }
    }

    impl Not for FourMask {
        type Output = Self;

        #[inline(always)]
        fn not(self) -> Self {
            unsafe {
                let ones = _mm256_castsi256_pd(_mm256_set1_epi64x(-1));
                Self(_mm256_xor_pd(self.0, ones))
            }
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    /// Everything a lane does is what a number alone does, signs of zero and
    /// undefined numbers included.
    #[test]
    fn four_lanes_work_out_what_each_number_does_alone() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            eprintln!("Skipping MOSFET lane comparison because the host lacks AVX2");
            return;
        }
        let special = [
            0.0,
            -0.0,
            1.5,
            -2.25,
            1e-310,
            1e300,
            Value::INFINITY,
            Value::NAN,
        ];
        let bits = |values: [Value; 4]| {
            values.map(|value| {
                if value.is_nan() {
                    None
                } else {
                    Some(value.to_bits())
                }
            })
        };
        for shift in 0..special.len() {
            for start in 0..special.len() {
                let a: [Value; 4] = std::array::from_fn(|lane| special[(start + lane) % 8]);
                let b: [Value; 4] = std::array::from_fn(|lane| special[(start + shift + lane) % 8]);
                let (x, y) = (Four::new(a), Four::new(b));
                let pairs = |of: fn(Value, Value) -> Value| -> [Value; 4] {
                    std::array::from_fn(|lane| of(a[lane], b[lane]))
                };
                assert_eq!(bits((x + y).to_array()), bits(pairs(|a, b| a + b)));
                assert_eq!(bits((x - y).to_array()), bits(pairs(|a, b| a - b)));
                assert_eq!(bits((x * y).to_array()), bits(pairs(|a, b| a * b)));
                assert_eq!(bits((x / y).to_array()), bits(pairs(|a, b| a / b)));
                assert_eq!(bits((-x).to_array()), bits(a.map(|a| -a)));
                assert_eq!(bits(x.abs().to_array()), bits(a.map(Value::abs)));
                assert_eq!(bits(x.sqrt().to_array()), bits(a.map(Value::sqrt)));
                if a.iter().chain(&b).all(|value| !value.is_nan()) {
                    // Either zero is the greater of two.
                    let positive = |values: [Value; 4]| bits(values.map(|value| value + 0.0));
                    assert_eq!(positive(x.max(y).to_array()), positive(pairs(Value::max)));
                    assert_eq!(positive(x.min(y).to_array()), positive(pairs(Value::min)));
                }
                let holds = |of: fn(Value, Value) -> bool| -> [bool; 4] {
                    std::array::from_fn(|lane| of(a[lane], b[lane]))
                };
                let below = x.below(y);
                assert_eq!(below.to_array(), holds(|a, b| a < b));
                assert_eq!(
                    (!below).to_array(),
                    holds(|a, b| !matches!(a.partial_cmp(&b), Some(std::cmp::Ordering::Less)))
                );
                assert_eq!(x.at_most(y).to_array(), holds(|a, b| a <= b));
                assert_eq!(x.equals(y).to_array(), holds(|a, b| a == b));
                assert_eq!(x.is_finite().to_array(), a.map(Value::is_finite));
                assert_eq!(Four::any(below), holds(|a, b| a < b).contains(&true));
                assert_eq!(
                    bits(Four::select(below, x, y).to_array()),
                    bits(pairs(|a, b| if a < b { a } else { b }))
                );
                assert_eq!(
                    bits(x.kept_where(below).to_array()),
                    bits(pairs(|a, b| if a < b { a } else { 0.0 }))
                );
                let small = x.abs().below(Four::all(3.0));
                assert_eq!(
                    bits(x.exp_where(small).to_array()),
                    bits(a.map(|a| if a.abs() < 3.0 { a.exp() } else { 0.0 }))
                );
                assert_eq!(
                    Four::mask([true, false, false, true]).to_array(),
                    [true, false, false, true]
                );
            }
        }
        let rows: [[Value; 4]; 4] =
            std::array::from_fn(|row| std::array::from_fn(|column| (4 * row + column) as Value));
        let columns = Four::transposed(rows.map(Four::new)).map(Four::to_array);
        for (row, values) in rows.iter().enumerate() {
            for (column, value) in values.iter().enumerate() {
                assert_eq!(columns[column][row], *value);
            }
        }
    }
}
