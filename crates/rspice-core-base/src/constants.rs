//! Centralized simulator constants for RSpice
//!
//! This module provides a single source of truth for all numerical constants,
//! tolerances, and limits used throughout the simulation engine. Centralizing
//! these values:
//!
//! - Eliminates magic numbers scattered throughout the codebase
//! - Makes tuning and calibration easier
//! - Ensures consistency across all analysis types
//! - Follows industry-standard SPICE simulator practices

use crate::Value;
use rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K;

//=============================================================================
// Numerical Tolerances
//=============================================================================

/// Default relative tolerance for convergence checking (dimensionless)
///
/// Similar to SPICE RELTOL parameter. Typical range: 1e-4 to 1e-2.
pub const RELTOL: Value = 1e-3;

/// Default current tolerance for convergence checking (amperes)
///
/// Similar to SPICE ITOL parameter.
pub const ITOL: Value = 1e-12;

/// Default charge tolerance (coulombs)
///
/// Similar to SPICE CHGTOL parameter.
pub const CHGTOL: Value = 1e-14;

/// Absolute flux-linkage tolerance for physical event conservation (weber-turns).
pub(crate) const EVENT_FLUX_ABSTOL: Value = 1e-24;

/// Default transient truncation tolerance factor.
///
/// Similar to SPICE TRTOL parameter.
pub const TRTOL: Value = 7.0;

/// Largest transistor terminal-voltage change allowed per accepted transient
/// step (volts).
///
/// Polynomial charge LTE estimates truncation error from divided differences
/// of sampled charges, so it is blind to waveform curvature that lies entirely
/// between samples: once the grid coarsens across a multi-volt excursion, the
/// lagged samples look smooth, the LTE stays loose, and the coarsening is
/// self-reinforcing (observed on the mosamp slew, where a single 100 ns
/// trapezoidal step accumulated a 1.25% solution error that the LTE accepted
/// — ngspice avoids this only by accident, through MOS2 Newton failures that
/// force sub-ns steps). Production simulators bound timesteps by signal
/// activity for exactly this reason (HSPICE's DVDT step algorithm, Spectre's
/// activity-based step selection). When any transistor terminal voltage moves
/// more than this bound across a candidate step, the step is rescaled
/// proportionally so per-step device excursions stay resolved. Every
/// transistor counts, whatever its model: the native families (bipolar,
/// classic MOS, JFET, BSIM3, BSIM4, BSIM-SOI, EKV, VDMOS) and each generated
/// compact model with a control terminal. A family left out keeps the
/// smeared edges the bound exists to prevent: while BSIM4 was, a 20-stage
/// BSIM4 inverter chain put its edges 76 ps late against a dense-step
/// reference. The compatibility dialects keep their simulators' own step
/// control: the ngspice dialect bounds bipolar transistors alone, and the
/// Xyce dialect's accepted-solution truncation does not use the bound.
pub const DEVICE_ACTIVITY_STEP_BOUND: Value = 0.4;

/// Default voltage tolerance (volts)
///
/// Similar to SPICE VNTOL parameter.
pub const VNTOL: Value = 1e-6;

/// Default simulator-wide voltage/error tolerance used by legacy solver APIs.
///
/// Prefer `VNTOL` in new code. This alias is kept so older public entry points
/// resolve to the same behavior as the engine defaults.
pub const ABSTOL: Value = VNTOL;

/// Default top-level simulator tolerance used by `SimulationConfig`.
pub const DEFAULT_TOLERANCE: Value = VNTOL;

//=============================================================================
// Newton-Raphson Iteration Control
//=============================================================================

/// Maximum Newton-Raphson iterations before declaring non-convergence
pub const MAX_NR_ITERATIONS: usize = 50;

/// Maximum Newton-Raphson iterations per transient timestep.
///
/// Matches the SPICE `ITL4` default used by ngspice.
pub const MAX_TRANSIENT_NR_ITERATIONS: usize = 10;

//=============================================================================
// Timestep Control
//=============================================================================

/// Preferred minimum timestep for transient analysis (seconds)
///
/// Prevents the adaptive controller from lingering at excessively small steps
/// in smooth regions while still allowing harder nonlinear recovery paths to
/// retreat below it when needed.
pub const MIN_TIMESTEP: Value = 1e-12;

/// Default transient timestep ceiling.
///
/// The core engine is unbounded unless a frontend or caller supplies a
/// finite maximum. Frontends that expose a product-level default (for
/// example 1 ms) pass it explicitly, so every finite value remains
/// distinguishable from the unset state.
pub const MAX_TIMESTEP: Value = Value::INFINITY;

/// Minimum timestep immediately after a breakpoint (seconds)
///
/// Used to restart the integrator after discontinuities.
pub const MIN_STEP_AFTER_BREAKPOINT: Value = 1e-12;

//=============================================================================
// Matrix and Solver Constants
//=============================================================================

/// Default GMIN (minimum conductance to ground)
///
/// Added to diagonal elements for numerical stability. Prevents floating nodes.
/// Similar to SPICE GMIN parameter. Typical range: 1e-12 to 1e-9.
pub const GMIN: Value = 1e-12;

//=============================================================================
// Source Stepping Constants
//=============================================================================

/// Initial source stepping factor (0 to 1)
pub const SOURCE_STEP_INITIAL: Value = 0.1;

/// Source step increase factor on successful convergence
pub const SOURCE_STEP_FACTOR: Value = 2.0;

/// Minimum source stepping factor before giving up
pub const SOURCE_STEP_MIN: Value = 0.001;

/// Maximum source stepping iterations
pub const SOURCE_MAX_STEPS: usize = 20;

//=============================================================================
// Temperature Constants
//=============================================================================

/// Reference temperature in Kelvin (27°C = 300.15K).
///
/// SPICE convention (ngspice `REFTEMP`, const.h) is 27°C exactly. Using
/// 300.0K here while TNOM defaults to 27°C would impose a spurious −0.15K
/// offset from nominal on every default-temperature simulation, shifting
/// every junction by ~0.3mV and skewing regenerative switching thresholds.
pub const TEMP_REFERENCE: Value = 300.15;

/// Boltzmann constant (J/K): the exact SI value, CODATA 2018.
pub const K_BOLTZMANN: Value = 1.380649e-23;

/// Elementary charge (C): the exact SI value, CODATA 2018.
pub const Q_ELECTRON: Value = 1.602176634e-19;

/// Thermal voltage at reference temperature (kT/q)
pub const VT_REFERENCE: Value = TEMP_REFERENCE * THERMAL_VOLTAGE_PER_K;

/// Boltzmann's constant and the elementary charge as one simulator carries
/// them, and the thermal voltage per kelvin they make.
///
/// Every simulator froze its own pair. Each one's was measured from the
/// forward drop of a diode (IS=1e-14, N=1) at 1 mA with TNOM equal to TEMP at
/// −40, 27 and 127 °C, which gives k/q and confirms 273.15, and from the
/// thermal noise of a 1 kΩ resistor, which gives k:
///
/// | simulator      | k/q (V/K)        | k (J/K)        | pair        |
/// |----------------|------------------|----------------|-------------|
/// | QSPICE         | 8.6173332619e-5  | 1.380649e-23   | CODATA 2018 |
/// | LTspice 26.1.1 | 8.6173423010e-5  | 1.3806503e-23  | CODATA 1998 |
/// | ngspice-46     | 8.6173303370e-5  | 1.38064852e-23 | CODATA 2014 |
/// | Xyce 7.10      | 8.6170869178e-5  | 1.3806226e-23  | SPICE3      |
///
/// The pairs part in the fifth digit of kT/q and every junction
/// exponentiates it: a diode's 0.655 V drop at 27 °C moves by 0.2 µV between
/// QSPICE and ngspice and by 19 µV between QSPICE and Xyce. Which pair a
/// device reads is therefore a dialect decision, made once by
/// [`PhysicalConstants::for_dialect`]. A compact model that defines its own
/// constants (BSIM's `KboQ`, VBIC's pair, a Verilog-A `constants.vams`) keeps
/// them in every dialect, as every simulator that runs it does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicalConstants {
    /// Boltzmann's constant (J/K).
    pub boltzmann: Value,
    /// The elementary charge (C).
    pub electron_charge: Value,
    /// k/q (V/K).
    pub thermal_voltage_per_kelvin: Value,
}

impl PhysicalConstants {
    /// The exact SI pair, CODATA 2018, as QSPICE carries it. Its k/q is the
    /// ratio rounded once, [`THERMAL_VOLTAGE_PER_K`], the value `$vt` reads.
    pub const CODATA_2018: Self = Self {
        boltzmann: K_BOLTZMANN,
        electron_charge: Q_ELECTRON,
        thermal_voltage_per_kelvin: THERMAL_VOLTAGE_PER_K,
    };

    /// The CODATA 2014 pair of ngspice-46's `const.h` (`CONSTboltz`,
    /// `CHARGE`), which its device temperature equations and `nevalsrc.c`
    /// read.
    pub const NGSPICE_46: Self = Self::pair(1.38064852e-23, 1.6021766208e-19);

    /// The SPICE3 pair of Xyce 7.10's `N_DEV_Const.h` (`CONSTboltz`,
    /// `CONSTQ`).
    pub const XYCE_7_10: Self = Self::pair(1.3806226e-23, 1.6021918e-19);

    /// The pair `vbic_1p3.va` defines for itself, which ngspice's
    /// `vbictemp.c` and Xyce's generated VBIC 1.3 read alike.
    #[doc(hidden)]
    pub const VBIC_1_3: Self = Self::pair(1.380662e-23, 1.602189e-19);

    const fn pair(boltzmann: Value, electron_charge: Value) -> Self {
        Self {
            boltzmann,
            electron_charge,
            thermal_voltage_per_kelvin: boltzmann / electron_charge,
        }
    }

    /// The pair a device reads under `dialect`: QSPICE's for the
    /// best-available dialect, ngspice's and Xyce's for theirs.
    #[must_use]
    pub const fn for_dialect(dialect: crate::config::SpiceDialect) -> Self {
        match dialect {
            crate::config::SpiceDialect::BestAvailable => Self::CODATA_2018,
            crate::config::SpiceDialect::Ngspice => Self::NGSPICE_46,
            crate::config::SpiceDialect::Xyce => Self::XYCE_7_10,
        }
    }

    /// The thermal voltage kT/q at `kelvin`.
    #[inline]
    #[must_use]
    pub fn thermal_voltage(self, kelvin: Value) -> Value {
        kelvin * self.thermal_voltage_per_kelvin
    }
}

impl Default for PhysicalConstants {
    fn default() -> Self {
        Self::CODATA_2018
    }
}

/// Celsius-to-Kelvin offset (K).
pub const KELVIN_OFFSET: Value = 273.15;

/// Convert Celsius to Kelvin.
///
/// SPICE decks state temperatures in Celsius (`.TEMP`, `TNOM`, `.OPTIONS
/// TEMP`) while every device equation works in Kelvin, so this conversion
/// sits on the boundary between parsing and evaluation and is called from
/// the parser, the builder, the device models and the expression VM alike.
/// It lives here, with the other physical constants, rather than in an
/// analysis module those layers would otherwise have to reach up into.
#[inline]
pub fn celsius_to_kelvin(celsius: Value) -> Value {
    celsius + KELVIN_OFFSET
}

/// Convert Kelvin to Celsius.
#[inline]
pub fn kelvin_to_celsius(kelvin: Value) -> Value {
    kelvin - KELVIN_OFFSET
}

//=============================================================================
// Numerical Safety
//=============================================================================

/// Maximum exponential argument to prevent overflow
///
/// exp(709) ≈ 1e308 (near f64 max), so we clamp below this.
pub const MAX_EXP_ARG: Value = 700.0;

/// Small value to avoid division by zero
pub const EPSILON: Value = 1e-30;

//=============================================================================
// Convenience Functions
//=============================================================================

/// Calculate thermal voltage at a given temperature
#[inline]
pub fn thermal_voltage(temp_kelvin: Value) -> Value {
    temp_kelvin * THERMAL_VOLTAGE_PER_K
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpiceDialect;

    /// Each dialect reads its oracle's pair, and each pair's k/q is the one
    /// that oracle's diode drop gives (IS=1e-14, N=1, 1 mA, TNOM=TEMP at
    /// -40, 27 and 127 C). The GMIN beside the junction moves the drop by
    /// about 3e-11 of k/q, so the pairs are told apart to 1e-10; the nearest
    /// two, CODATA 2018 and 2014, differ by 3.4e-7.
    #[test]
    fn each_dialect_reads_the_pair_its_oracle_measures() {
        assert_eq!(
            PhysicalConstants::for_dialect(SpiceDialect::BestAvailable),
            PhysicalConstants::CODATA_2018
        );
        assert_eq!(
            PhysicalConstants::for_dialect(SpiceDialect::Ngspice),
            PhysicalConstants::NGSPICE_46
        );
        assert_eq!(
            PhysicalConstants::for_dialect(SpiceDialect::Xyce),
            PhysicalConstants::XYCE_7_10
        );
        for (constants, measured) in [
            (PhysicalConstants::CODATA_2018, 8.6173332619e-5),
            (PhysicalConstants::NGSPICE_46, 8.6173303370e-5),
            (PhysicalConstants::XYCE_7_10, 8.6170869178e-5),
        ] {
            let k_over_q = constants.thermal_voltage_per_kelvin;
            assert!((k_over_q / measured - 1.0).abs() < 1e-10, "{k_over_q:e}");
        }
        assert_eq!(
            PhysicalConstants::CODATA_2018.thermal_voltage(TEMP_REFERENCE),
            VT_REFERENCE
        );
    }
}
