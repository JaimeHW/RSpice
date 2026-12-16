//! Reproducible binary64 transcendental operations for Verilog execution.
//!
//! Rust's inherent transcendental methods can select the host C library,
//! a compiler intrinsic, or a target-specific implementation. One ulp in a
//! large branch current can dominate the residual after cancellation. Use the
//! same scalar algorithm for constant folding, execution and generated models.
//! The explicit prefix keeps method resolution independent of inherent methods.
//!
//! Basic IEEE operations (including square root) stay native. The scalar
//! kernels have no feature-selected multiply-add path and do not depend on
//! the host math library. Treat a dependency update as a numeric ABI change.

macro_rules! portable_math {
    ($($method:ident($($arg:ident: $ty:ty),*) -> $output:ty = $kernel:path;)*) => {
        /// Portable binary64 operations shared by compiled and interpreted models.
        pub trait PortableMath {
            $(fn $method(self, $($arg: $ty),*) -> $output;)*
        }

        impl PortableMath for f64 {
            $(
                #[inline]
                fn $method(self, $($arg: $ty),*) -> $output {
                    $kernel(self, $($arg),*)
                }
            )*
        }
    };
}

portable_math! {
    va_exp() -> f64 = fpmath::exp;
    va_exp_m1() -> f64 = fpmath::exp_m1;
    va_exp2() -> f64 = fpmath::exp2;
    va_ln() -> f64 = fpmath::ln;
    va_ln_1p() -> f64 = fpmath::ln_1p;
    va_log2() -> f64 = fpmath::log2;
    va_log10() -> f64 = fpmath::log10;
    va_powf(y: f64) -> f64 = powf;
    va_powi(n: i32) -> f64 = powi;
    va_cbrt() -> f64 = fpmath::cbrt;
    va_hypot(y: f64) -> f64 = fpmath::hypot;
    va_sin() -> f64 = fpmath::sin;
    va_cos() -> f64 = fpmath::cos;
    va_sin_cos() -> (f64, f64) = fpmath::sin_cos;
    va_tan() -> f64 = fpmath::tan;
    va_asin() -> f64 = fpmath::asin;
    va_acos() -> f64 = fpmath::acos;
    va_atan() -> f64 = fpmath::atan;
    va_atan2(x: f64) -> f64 = fpmath::atan2;
    va_sinh() -> f64 = fpmath::sinh;
    va_cosh() -> f64 = fpmath::cosh;
    va_tanh() -> f64 = fpmath::tanh;
    va_asinh() -> f64 = fpmath::asinh;
    va_acosh() -> f64 = fpmath::acosh;
    va_atanh() -> f64 = fpmath::atanh;
}

// Exact one-instruction cases also avoid the general kernel rounding just
// above or below a midpoint. Do not feed -0 or -infinity to sqrt: pow gives
// +0 or +infinity for those bases and a positive half exponent.
#[inline]
fn powf(x: f64, y: f64) -> f64 {
    // Many live powers in compact models use the exponent 0 or 1. Compare
    // exact integer keys to keep the common cases cheap, including y = -0.
    // Rotating the sign and exponent down makes all these constants small.
    // The full mantissa remains in the key, including for subnormals and NaNs.
    const fn key(y: f64) -> u64 {
        y.to_bits().rotate_left(12)
    }
    const ZERO: u64 = key(0.0);
    const NEG_ZERO: u64 = key(-0.0);
    const ONE: u64 = key(1.0);
    const NEG_ONE: u64 = key(-1.0);
    const HALF: u64 = key(0.5);
    const TWO: u64 = key(2.0);
    match key(y) {
        ONE => x,
        ZERO | NEG_ZERO => 1.0,
        HALF if x > 0.0 => x.sqrt(),
        TWO => x * x,
        NEG_ONE => 1.0 / x,
        _ => fpmath::pow(x, y),
    }
}

#[inline]
fn powi(x: f64, n: i32) -> f64 {
    // The full i32 range is exactly representable. This keeps a generated
    // literal exponent on the same kernel as a parameter of equal value.
    if x == 2.0 {
        fpmath::scalbn(1.0, n)
    } else {
        powf(x, f64::from(n))
    }
}

#[cfg(test)]
mod tests {
    use super::PortableMath;

    #[test]
    fn finite_extremes_and_psp_residual_match_binary64_references() {
        // Rounded from independent 256-bit MPFR evaluations on exact f64 inputs.
        // PSPNQS102VA subtracts two nearly equal terms at this argument.
        let x = f64::from_bits(0x4047_1878_1449_0972);
        assert_eq!(x.va_exp().to_bits(), 0x4418_eddf_46ba_9208);
        assert_eq!(80.0_f64.va_exp().to_bits(), 0x4725_5779_b984_f3eb);
        assert_eq!(1e308_f64.va_asinh().to_bits(), 0x4086_2f1d_6695_e8ec);
        assert_eq!(1e-200_f64.va_asinh().to_bits(), 0x1668_7e92_154e_f7ac);
        let large = f64::from_bits(0x7fe0_39f8_62a3_7084);
        assert_eq!(large.va_acosh().to_bits(), 0x4086_2e5f_c726_d7d7);
        let near_one = 1.0_f64.next_down();
        assert_eq!(near_one.va_atanh().to_bits(), 0x4032_b708_8723_20e2);
        assert_eq!((-near_one).va_atanh().to_bits(), 0xc032_b708_8723_20e2);
        assert_eq!(1e308_f64.va_sin().to_bits(), 0x3fdd_0472_b6b4_d936);
        assert_eq!(1e308_f64.va_cos().to_bits(), 0xbfec_859a_523f_f229);
        assert_eq!(f64::from_bits(1).va_ln().to_bits(), 0xc087_4385_446d_71c3);
    }

    #[test]
    fn power_shortcuts_match_only_the_exact_exponent() {
        for x in [
            f64::NEG_INFINITY,
            -2.,
            -0.,
            0.,
            f64::from_bits(1),
            0.75,
            1.,
            3.,
            f64::MAX,
            f64::INFINITY,
            f64::NAN,
        ] {
            for y in [0., -0.] {
                assert_eq!(x.va_powf(y), 1.0);
            }
            for y in [0.0_f64, 0.5, -1., 1., 2.] {
                for adjacent in [y.next_down(), y.next_up(), -y.next_up(), f64::NAN] {
                    let expected = fpmath::pow(x, adjacent);
                    let actual = x.va_powf(adjacent);
                    if expected.is_nan() {
                        assert!(actual.is_nan());
                    } else {
                        assert_eq!(actual.to_bits(), expected.to_bits(), "{x}^{adjacent}");
                    }
                }
            }
        }
    }

    #[test]
    fn power_rounding_sign_and_domain() {
        let near_one = 1.0_f64.next_down();
        assert_eq!(near_one.va_powf(0.5), near_one);
        assert_eq!(near_one.va_powf(-1.0), 1.0_f64.next_up());
        assert_eq!((-0.0_f64).va_powf(0.5).to_bits(), 0);
        assert_eq!((-0.0_f64).va_powf(-1.0), f64::NEG_INFINITY);
        assert_eq!((-0.0_f64).va_powf(2.0).to_bits(), 0);
        assert_eq!(f64::NEG_INFINITY.va_powf(0.5), f64::INFINITY);
        assert!((-1.0_f64).va_powf(0.5).is_nan());
        assert_eq!(f64::NAN.va_powf(0.0), 1.0);
        assert_eq!((-2.0_f64).va_powi(3), -8.0);
        assert_eq!(2.0_f64.va_powi(-1074).to_bits(), 1);
        assert_eq!(2.0_f64.va_powi(i32::MIN), 0.0);
        assert_eq!(2.0_f64.va_powi(i32::MAX), f64::INFINITY);
    }
}
