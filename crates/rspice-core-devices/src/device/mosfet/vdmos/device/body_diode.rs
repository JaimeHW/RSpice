//! What the body diode of a VDMOS carries and stores at a junction voltage.
//!
//! The card and the temperature settle most of the law for a whole run:
//! [`Vdmos::body_conduction`], [`Vdmos::body_limiter`] and
//! [`Vdmos::body_depletion`] work that part out, and what they return is
//! evaluated at as many voltages as are wanted. The voltage is that from the
//! diode's anode to its cathode, which a transistor that blocks makes
//! negative.

use super::*;

/// How far an exponent is followed either way, and `exp` of the lower end.
const FARTHEST_EXPONENT: Value = 120.0;
const LEAST_EXPONENTIAL: Value = 7.667648073722e-53;

/// `exp(argument)`, the argument held to [`FARTHEST_EXPONENT`] either way.
/// Most blocking junctions are beyond the lower end.
#[inline]
fn held_exponential(argument: Value) -> Value {
    if argument <= -FARTHEST_EXPONENT {
        LEAST_EXPONENTIAL
    } else {
        argument.clamp(-FARTHEST_EXPONENT, FARTHEST_EXPONENT).exp()
    }
}

/// The current of recombination in the depletion region.
#[derive(Debug, Clone, Copy)]
struct Recombination {
    saturation: Value,
    thermal: Value,
    potential: Value,
    grading: Value,
}

impl Recombination {
    /// The current at `vd`, and its slope.
    #[inline]
    fn at(&self, vd: Value) -> (Value, Value) {
        let evr = held_exponential(vd / self.thermal);
        let temp = 1.0 - vd / self.potential;
        let denominator = temp * temp + 0.001;
        let saturation = self.saturation * denominator.powf(0.5 * self.grading);
        let current = saturation * (evr - 1.0);
        let conductance = -current * self.grading * temp / (self.potential * denominator)
            + saturation * evr / self.thermal;
        (current, conductance)
    }
}

/// The breakdown of a junction: its current at `voltage` of reverse bias, and
/// the voltage over which that grows e-fold.
#[derive(Debug, Clone, Copy)]
struct Breakdown {
    voltage: Value,
    thermal: Value,
    current: Value,
}

impl Breakdown {
    #[inline]
    fn at(&self, vd: Value) -> Value {
        self.current * held_exponential(-(self.voltage + vd) / self.thermal)
    }
}

/// The current of the diode against its voltage.
#[derive(Debug, Clone, Copy)]
pub(super) struct BodyConduction {
    saturation: Value,
    /// `N` thermal voltages.
    thermal: Value,
    recombination: Option<Recombination>,
    breakdown: Option<Breakdown>,
    /// See [`Vdmos::d1_breakdown_from_ibv`].
    breakdown_from_ibv: bool,
    /// The knee of high injection, zero without one.
    knee: Value,
}

impl BodyConduction {
    /// The current at `vd`, and its slope.
    #[inline]
    pub(super) fn at(&self, vd: Value) -> (Value, Value) {
        let Self {
            saturation,
            thermal,
            ..
        } = *self;
        let (extra, extra_slope) = match &self.recombination {
            Some(recombination) => recombination.at(vd),
            None if saturation == 0.0 => return (0.0, 0.0),
            None => (0.0, 0.0),
        };
        if self.breakdown_from_ibv {
            // Both exponentials count at every bias.
            let evd = held_exponential(vd / thermal);
            let current = saturation * (evd - 1.0) + extra;
            let conductance = saturation * evd / thermal + extra_slope;
            let (current, conductance) = if vd > 0.0 {
                self.high_injection_corrected(current, conductance)
            } else {
                (current, conductance)
            };
            return match &self.breakdown {
                Some(breakdown) => {
                    let reverse = breakdown.at(vd);
                    (current - reverse, conductance + reverse / breakdown.thermal)
                }
                None => (current, conductance),
            };
        }
        if vd >= -3.0 * thermal {
            let evd = held_exponential(vd / thermal);
            let current = saturation * (evd - 1.0) + extra;
            let conductance = saturation * evd / thermal + extra_slope;
            self.high_injection_corrected(current, conductance)
        } else if let Some(breakdown) = &self.breakdown
            && vd < -breakdown.voltage
        {
            let reverse = breakdown.at(vd);
            (-reverse + extra, reverse / breakdown.thermal + extra_slope)
        } else {
            let arg = 3.0 * thermal / (vd * std::f64::consts::E);
            let arg3 = arg * arg * arg;
            (
                -saturation * (1.0 + arg3) + extra,
                saturation * 3.0 * arg3 / vd + extra_slope,
            )
        }
    }

    #[inline]
    fn high_injection_corrected(&self, current: Value, conductance: Value) -> (Value, Value) {
        let denominator = self.knee + current;
        if self.knee == 0.0 || denominator <= 0.0 {
            return (current, conductance);
        }

        let attenuation = (self.knee / denominator).sqrt();
        let corrected_conductance = attenuation * conductance * (1.0 - 0.5 * current / denominator);
        (attenuation * current, corrected_conductance)
    }
}

/// Where DEVpnjlim begins to hold a junction back, of the diode and, mirrored,
/// of its breakdown.
#[derive(Debug, Clone, Copy)]
pub(super) struct BodyLimiter {
    thermal: Value,
    critical: Value,
    breakdown: Option<(Breakdown, Value)>,
}

impl BodyLimiter {
    /// None for a junction without a saturation current, which is not
    /// limited.
    pub(super) fn of(conduction: &BodyConduction) -> Option<Self> {
        let BodyConduction {
            saturation,
            thermal,
            breakdown,
            ..
        } = *conduction;
        let critical = |thermal: Value, current: Value| {
            thermal * (thermal / (std::f64::consts::SQRT_2 * current)).ln()
        };
        if saturation <= 0.0 {
            return None;
        }
        Some(Self {
            thermal,
            critical: critical(thermal, saturation),
            breakdown: breakdown.map(|breakdown| {
                let current = breakdown.current.max(Value::MIN_POSITIVE);
                let critical = critical(breakdown.thermal, current).max(0.0);
                (breakdown, critical)
            }),
        })
    }

    /// DEVpnjlim on `vd` against the junction voltage of the previous iterate
    /// (vdmosload.c:786-800, N_DEV_VDMOS.C:2888-2902 alike), mirrored about
    /// the breakdown voltage when BV is given and the junction nears it.
    /// Before the first iterate the junction sits at vcrit, where MODEINITJCT
    /// seeds it.
    #[inline]
    pub(super) fn limited(&self, vd: Value, previous: Value) -> (Value, bool) {
        let vold = if previous.is_finite() {
            previous
        } else {
            self.critical
        };
        if let Some((breakdown, critical)) = &self.breakdown {
            let Breakdown {
                voltage, thermal, ..
            } = *breakdown;
            if vd < (10.0 * thermal - voltage).min(0.0) {
                let (mirrored, limited) =
                    Vdmos::dev_pnjlim(-(vd + voltage), -(vold + voltage), thermal, *critical);
                return (-(mirrored + voltage), limited);
            }
        }
        Vdmos::dev_pnjlim(vd, vold, self.thermal, self.critical)
    }
}

/// The charge of the depletion region against the diode's voltage.
#[derive(Debug, Clone, Copy)]
pub(super) struct BodyDepletion {
    /// At zero bias.
    capacitance: Value,
    potential: Value,
    grading: Value,
    /// Where the capacitance goes on along its tangent.
    corner: Value,
    /// The charge at the corner, and of that tangent its value at zero bias
    /// and its slope, once they have been worked out.
    beyond: Option<[Value; 3]>,
    /// `FC`.
    corner_part: Value,
}

impl BodyDepletion {
    /// This law with all of it worked out.
    pub(super) fn complete(self) -> Self {
        Self {
            beyond: Some(self.tangent()),
            ..self
        }
    }

    fn tangent(&self) -> [Value; 3] {
        let Self {
            capacitance,
            potential,
            grading,
            corner_part,
            ..
        } = *self;
        let beside = 1.0 - corner_part;
        let area = if (1.0 - grading).abs() < 1.0e-12 {
            -potential * beside.max(1.0e-18).ln()
        } else {
            potential * (1.0 - beside.powf(1.0 - grading)) / (1.0 - grading)
        };
        let scaled = capacitance / beside.powf(1.0 + grading).max(1.0e-18);
        [
            capacitance * area,
            scaled * (1.0 - corner_part * (1.0 + grading)),
            scaled * grading / potential,
        ]
    }

    /// The charge at `vd`, and the capacitance.
    #[inline]
    pub(super) fn at(&self, vd: Value) -> (Value, Value) {
        let Self {
            capacitance,
            potential,
            grading,
            corner,
            ..
        } = *self;
        if capacitance == 0.0 {
            return (0.0, 0.0);
        }
        if vd >= corner {
            let [at_corner, level, rise] = self.beyond.unwrap_or_else(|| self.tangent());
            let charge =
                at_corner + (level * (vd - corner) + 0.5 * rise * (vd * vd - corner * corner));
            return (charge, (level + rise * vd).max(0.0));
        }

        // The capacitance is the power -grading of 1 - vd/potential, and the
        // charge the integral of that. A companion divides the charge's
        // absolute error by the step, so that near zero bias neither may take
        // that small difference from a value rounded beside one.
        const LEAST: Value = 1.0e-18;
        let ratio = vd / potential;
        let base = 1.0 - ratio;
        let (base, below_one) = if base > LEAST {
            (base, ratio)
        } else {
            (LEAST, 1.0 - LEAST)
        };
        if grading == 0.5 {
            let root = base.sqrt();
            let charge = 2.0 * potential * below_one / (1.0 + root);
            return (capacitance * charge, capacitance / root);
        }
        let logarithm = if base > LEAST {
            (-ratio).ln_1p()
        } else {
            base.ln()
        };
        let exponent = 1.0 - grading;
        if exponent.abs() < 1.0e-12 {
            let charge = -potential * logarithm;
            return (
                capacitance * charge,
                capacitance * (-grading * logarithm).exp(),
            );
        }
        let growth = (exponent * logarithm).exp_m1();
        (
            capacitance * (-potential * growth / exponent),
            capacitance * ((1.0 + growth) / base),
        )
    }
}

impl Vdmos {
    /// The current of the body diode.
    #[inline]
    pub(super) fn body_conduction(&self) -> BodyConduction {
        let thermal_voltage = self.d1_thermal_voltage();
        let saturation = self.d1_temperature_adjusted_saturation_current(thermal_voltage);
        let recombination = self.d1_isr.max(0.0);
        BodyConduction {
            saturation,
            thermal: (self.d1_n.max(1.0e-12) * thermal_voltage).max(1.0e-12),
            recombination: (recombination > 0.0).then(|| Recombination {
                saturation: recombination,
                thermal: (self.d1_nr.max(1.0e-12) * thermal_voltage).max(1.0e-12),
                potential: self.d1_temperature_adjusted_junction_potential(),
                grading: self.d1_m,
            }),
            breakdown: self
                .d1_effective_breakdown_voltage(saturation, thermal_voltage)
                .map(|voltage| Breakdown {
                    voltage,
                    thermal: self.d1_breakdown_thermal_voltage(thermal_voltage),
                    current: if self.d1_breakdown_from_ibv {
                        self.d1_ibv.max(0.0)
                    } else {
                        saturation
                    },
                }),
            breakdown_from_ibv: self.d1_breakdown_from_ibv,
            knee: self.d1_ikf.max(0.0),
        }
    }

    /// The Newton limiter of the body diode, where its junction is limited.
    pub(super) fn body_limiter(&self, conduction: &BodyConduction) -> Option<BodyLimiter> {
        (self.voltage_limiting && self.d1_current_enabled)
            .then(|| BodyLimiter::of(conduction))
            .flatten()
    }

    /// The charge of the body diode's depletion region.
    #[inline]
    pub(super) fn body_depletion(&self) -> BodyDepletion {
        let (potential, capacitance) = self.d1_temperature_adjusted_junction_terms();
        let potential = potential.max(1.0e-12);
        let corner_part = self.d1_fc.clamp(0.0, 0.999_999_999_999);
        BodyDepletion {
            capacitance: capacitance.max(0.0),
            potential,
            grading: self.d1_m,
            corner: corner_part * potential,
            beyond: None,
            corner_part,
        }
    }
}
