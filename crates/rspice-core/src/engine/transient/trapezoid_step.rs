//! The two steps that end an alternation the trapezoid keeps.
//!
//! The trapezoid takes a charge's rate from the rate of the step before:
//! `rate = 2 * secant - rate before`. An error in that rate, as a corner in
//! the charge leaves one, changes its sign every step and never decays. A
//! module finds such an alternation in its own accepted history
//! (`VerilogADevice::ringing_ddt_slots`), but it cannot take the error out by
//! itself: the rate is a current that the balance of the circuit's nodes was
//! solved with. So the whole circuit leaves the trapezoid for two steps, and
//! every node keeps its charge.

use crate::Value;
use crate::numerics::integration::CompanionCoefficients;

/// The rule of a step that the trapezoidal method takes at order two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TrapezoidStep {
    /// The trapezoid.
    Plain,
    /// Gear's rule, which uses no rate of the step before.
    Gear,
    /// The mean of the two, on which the trapezoid can go on without
    /// alternating by what Gear's rate differs from its own
    /// ([`CompanionCoefficients::mean_of_gear2_and_trapezoidal`]).
    Mean,
}

impl TrapezoidStep {
    /// The rule of the step after an accepted one. A step at order one
    /// counts as [`Self::Plain`]: it uses no rate either, so it ends the
    /// alternation by itself.
    pub(super) fn after(self, rings: bool) -> Self {
        if rings {
            Self::Gear
        } else if self == Self::Gear {
            Self::Mean
        } else {
            Self::Plain
        }
    }

    /// The coefficients of a step that is not the trapezoid's.
    pub(super) fn coefficients(
        self,
        dt: Value,
        previous_dt: Value,
    ) -> Option<CompanionCoefficients> {
        match self {
            Self::Plain => None,
            Self::Gear => Some(CompanionCoefficients::gear2_variable_step(dt, previous_dt)),
            Self::Mean => Some(CompanionCoefficients::mean_of_gear2_and_trapezoidal(
                dt,
                previous_dt,
            )),
        }
    }

    /// Its name in a checkpoint.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Plain => "trapezoid",
            Self::Gear => "gear",
            Self::Mean => "mean",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        [Self::Plain, Self::Gear, Self::Mean]
            .into_iter()
            .find(|step| step.name() == name)
    }
}
