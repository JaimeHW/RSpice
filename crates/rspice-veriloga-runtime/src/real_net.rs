//! Four-state real nets. A stored word is an exact numeric bit pattern or
//! one of two reserved tags. The evaluator's real ABI transports those tags
//! through `$bitstoreal` / `$realtobits` without a floating-point operation.
//! An ordinary IEEE NaN or infinity is never classified as X or Z.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RealNetValue {
    Number(f64),
    Unknown,
    HighImpedance,
}

/// Compact storage shared by drivers and signals. Preserve signed zero for
/// bit observations. Direct sensitivity uses numerical equality instead.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RealSlot(u64);

impl RealSlot {
    pub const X: Self = Self(0x7ff8_5253_5043_0058);
    pub const Z: Self = Self(0x7ff8_5253_5043_005a);

    #[inline]
    pub const fn from_abi(value: f64) -> Self {
        Self(value.to_bits())
    }

    #[inline]
    pub const fn to_abi(self) -> f64 {
        f64::from_bits(self.0)
    }

    pub const fn to_bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn decode(self) -> RealNetValue {
        match self {
            Self::X => RealNetValue::Unknown,
            Self::Z => RealNetValue::HighImpedance,
            _ => RealNetValue::Number(self.to_abi()),
        }
    }

    #[inline]
    pub const fn state(self) -> Option<char> {
        match self {
            Self::X => Some('x'),
            Self::Z => Some('z'),
            _ => None,
        }
    }

    #[inline]
    pub fn same_value(a: f64, b: f64) -> bool {
        a == b || (a.to_bits() == b.to_bits() && Self::from_abi(a).state().is_some())
    }

    /// Xcelium 22.09 fourstate resolution. A second active driver also
    /// requests a warning when it agrees with the first one.
    pub fn resolve(values: impl IntoIterator<Item = Self>) -> (Self, bool) {
        let mut resolved = Self::Z;
        let mut multiple = false;
        for value in values {
            if value == Self::Z {
                continue;
            }
            if resolved == Self::Z {
                resolved = value;
            } else {
                multiple = true;
                if !Self::same_value(resolved.to_abi(), value.to_abi()) {
                    // A numeric failure must remain a number even on a
                    // contended net. Only the two reserved tags denote states.
                    if !value.to_abi().is_finite() && value != Self::X {
                        resolved = value;
                    } else if resolved.to_abi().is_finite() {
                        resolved = Self::X;
                    }
                }
            }
        }
        (resolved, multiple)
    }
}

#[test]
fn fourstate_truth_table_separates_numeric_failure_and_matches_signed_zeros() {
    use RealSlot as R;
    let a = R::from_abi(1.23);
    let b = R::from_abi(3.33);
    assert_eq!(R::resolve([]), (R::Z, false));
    for (left, right, answer, warn) in [
        (R::Z, R::Z, R::Z, false),
        (R::Z, a, a, false),
        (a, a, a, true),
        (a, b, R::X, true),
        (a, R::X, R::X, true),
        (R::Z, R::X, R::X, false),
        (R::X, R::X, R::X, true),
    ] {
        assert_eq!(R::resolve([left, right]), (answer, warn));
        assert_eq!(R::resolve([right, left]), (answer, warn));
    }
    let neg = R::from_abi(-0.0);
    assert_eq!(R::resolve([neg, R::from_abi(0.0)]), (neg, true));
    assert!(matches!(R::from_abi(f64::NAN).decode(),RealNetValue::Number(n) if n.is_nan()));
    assert!(!R::same_value(f64::NAN, f64::NAN));
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let fault = R::from_abi(number);
        for others in [[a, b], [R::X, a], [a, R::Z]] {
            assert_eq!(R::resolve([others[0], others[1], fault]), (fault, true));
            assert_eq!(R::resolve([fault, others[1], others[0]]), (fault, true));
        }
    }
}
