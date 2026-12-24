//! Junction diode, depletion-charge, and numerical primitive helpers.

use super::*;

/// The conductance at which QSPICE runs a Gummel-Poon junction onto its
/// tangent, per unit of AREA*M (S).
const QSPICE_GP_JUNCTION_CONDUCTANCE_LIMIT: Value = 1000.0;

impl Bjt {
    /// Current and its exact voltage derivative for a VBIC junction diode.
    pub(in crate::device::semiconductor::bjt) fn vbic_diode_iv(
        &self,
        isat: Value,
        v: Value,
        n: Value,
    ) -> (Value, Value) {
        self.diode_iv_with_is(isat, v, n)
    }

    /// Get polarity multiplier (+1 for NPN, -1 for PNP)
    pub(in crate::device::semiconductor::bjt) fn polarity(&self) -> Value {
        match self.bjt_type {
            BjtType::Npn => 1.0,
            BjtType::Pnp => -1.0,
        }
    }

    pub(in crate::device::semiconductor::bjt) fn diode_iv_with_is(
        &self,
        isat: Value,
        v: Value,
        n: Value,
    ) -> (Value, Value) {
        let nvt = n * self.vt;
        if !isat.is_finite() || isat <= 0.0 || !v.is_finite() || !nvt.is_finite() || nvt <= 0.0 {
            return (0.0, 0.0);
        }

        if self.charge_model == BjtChargeModel::LegacyGummelPoon && v >= -3.0 * nvt {
            let argument = v / nvt;
            // Low-temperature GP junctions can exceed 80 thermal voltages
            // at ordinary currents. A numerical cap changes their physics;
            // combine the saturation current with exp before range checks.
            let exponential = crate::numerics::scaled_exp_product(&[isat], &[], argument);
            let current = if argument.abs() < Value::MIN_POSITIVE {
                // v/nVT can lose range before a large IS restores a finite
                // current. Here exp_m1(argument)/argument rounds to one.
                crate::numerics::scaled_exp_product(&[isat, v], &[nvt], 0.0)
            } else if argument.abs() < 0.5 {
                isat * argument.exp_m1()
            } else {
                exponential - isat
            };
            let conductance = if exponential.is_normal() {
                exponential / nvt
            } else {
                crate::numerics::scaled_exp_product(&[isat], &[nvt], argument)
            };
            return (current, conductance);
        }

        let v_forward = 80.0 * nvt;
        if v > v_forward {
            let exp_forward = (v_forward / nvt).exp();
            let current_forward = isat * (exp_forward - 1.0);
            let conductance_forward = isat * exp_forward / nvt;
            return (
                current_forward + conductance_forward * (v - v_forward),
                conductance_forward,
            );
        }

        // VBIC retains the exponential under reverse bias; the cubic
        // continuation below belongs only to the Gummel-Poon model.
        if self.charge_model == BjtChargeModel::Vbic || v >= -3.0 * nvt {
            let exp_v = (v / nvt).exp();
            return (isat * (exp_v - 1.0), isat * exp_v / nvt);
        }

        let arg = 3.0 * nvt / (v * std::f64::consts::E);
        let arg3 = arg * arg * arg;
        (-isat * (1.0 + arg3), isat * 3.0 * arg3 / v)
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn legacy_current_scale(
        &self,
        kind: LegacyCurrent,
    ) -> Option<LegacyCurrentScale> {
        self.legacy_junction_params
            .as_ref()?
            .current_scales
            .as_ref()?[kind as usize]
    }

    pub(in crate::device::semiconductor::bjt) fn legacy_junction_emission(
        &self,
        kind: LegacyCurrent,
        n: Value,
    ) -> Value {
        if !self.xyce_compatibility {
            self.legacy_junction_params
                .as_ref()
                .and_then(|junctions| junctions.temperature_parameters.as_ref())
                .map_or(n, |mapping| match kind {
                    LegacyCurrent::Forward => mapping.operating_emission[0],
                    LegacyCurrent::Reverse => mapping.operating_emission[1],
                    LegacyCurrent::BaseLeakage => mapping.operating_emission[2],
                    LegacyCurrent::CollectorLeakage => mapping.operating_emission[3],
                    LegacyCurrent::Substrate => mapping.operating_emission[4],
                    LegacyCurrent::CollectorIdealLeakage => n,
                })
        } else {
            n
        }
    }

    pub(in crate::device::semiconductor::bjt) fn legacy_junction_iv(
        &self,
        kind: LegacyCurrent,
        isat: Value,
        v: Value,
        n: Value,
    ) -> (Value, Value) {
        let n = self.legacy_junction_emission(kind, n);
        let law = self.legacy_junction_law(kind, isat, v, n);
        let Some(limit) = self.qspice_junction_conductance_limit(kind) else {
            return law;
        };
        if !(v.is_finite() && v > 0.0) {
            return law;
        }
        // Every current across the same junction shares one knee: where
        // their summed conductance reaches the limit.
        let members = self.qspice_junction_members(kind, isat, n);
        let mut conductance = law.1;
        for &(other, other_isat, other_n) in members.iter().flatten() {
            if other != kind {
                conductance += self.legacy_junction_law(other, other_isat, v, other_n).1;
            }
        }
        if conductance <= limit {
            return law;
        }
        let Some(knee) = self.qspice_junction_knee(&members, limit) else {
            return law;
        };
        // A knee at or below zero bias would take the junction's zero-bias
        // current off zero, which needs IS above N*Vt*1000*AREA*M.
        if !(knee > 0.0 && knee < v) {
            return law;
        }
        let (current, slope) = self.legacy_junction_law(kind, isat, knee, n);
        (current + slope * (v - knee), slope)
    }

    /// QSPICE's limit on a Gummel-Poon junction: the currents across the
    /// base-emitter junction (forward transport and the ISE leakage) and
    /// across the base-collector junction (reverse transport and the ISC
    /// leakage) stop steepening where their summed conductance reaches
    /// 1000 S times AREA*M, and run on their tangents from there. Bare-device
    /// sweeps to 6 V rise at exactly 1000 S whatever GMIN, IS, NF, NR or the
    /// temperature, at 10000 S with AREA=10 or M=10, and the leakage takes
    /// its share of the limit (1e-4 of it with ISE=1e-14, NE=1.5). The
    /// transport current reaches IKF's knee from its tangent, and the base
    /// current takes 1/BF and 1/BR of it. LTspice 17.2.4 limits transport
    /// alone at M/GMIN; ngspice and Xyce run the exponentials on, and the
    /// substrate junction runs on in every dialect.
    pub(in crate::device::semiconductor::bjt) fn qspice_junction_conductance_limit(
        &self,
        kind: LegacyCurrent,
    ) -> Option<Value> {
        if self.ngspice_compatibility
            || self.xyce_compatibility
            || self.charge_model != BjtChargeModel::LegacyGummelPoon
            || matches!(kind, LegacyCurrent::Substrate)
        {
            return None;
        }
        let limit = QSPICE_GP_JUNCTION_CONDUCTANCE_LIMIT * self.area * self.m;
        (limit.is_finite() && limit > 0.0).then_some(limit)
    }

    /// The currents across the junction `kind` crosses, each with its
    /// saturation current and emission coefficient; `kind` itself carries
    /// the values it is being evaluated with.
    fn qspice_junction_members(
        &self,
        kind: LegacyCurrent,
        isat: Value,
        n: Value,
    ) -> [Option<(LegacyCurrent, Value, Value)>; 3] {
        let member = |member: LegacyCurrent, member_isat: Value, member_n: Value| {
            if member == kind {
                return Some((kind, isat, n));
            }
            let present = member_isat.is_finite() && member_isat > 0.0
                || self.legacy_current_scale(member).is_some();
            present.then(|| {
                (
                    member,
                    member_isat,
                    self.legacy_junction_emission(member, member_n),
                )
            })
        };
        match kind {
            LegacyCurrent::Forward | LegacyCurrent::BaseLeakage => [
                member(LegacyCurrent::Forward, self.is, self.nf),
                member(LegacyCurrent::BaseLeakage, self.iben, self.nen),
                None,
            ],
            LegacyCurrent::Reverse
            | LegacyCurrent::CollectorIdealLeakage
            | LegacyCurrent::CollectorLeakage => [
                member(
                    LegacyCurrent::Reverse,
                    self.legacy_reverse_saturation_current(),
                    self.nr,
                ),
                member(LegacyCurrent::CollectorIdealLeakage, self.ibci, self.nci),
                member(LegacyCurrent::CollectorLeakage, self.ibcn, self.ncn),
            ],
            LegacyCurrent::Substrate => [None; 3],
        }
    }

    /// The forward bias at which the members' summed conductance reaches
    /// `limit`. Each conductance is `exp(ln(IS/(N*Vt)) + v/(N*Vt))`, taken in
    /// logarithms so a bias whose exponential overflows still finds it; the
    /// log of the sum is convex in `v`, so Newton's method from the lowest
    /// single-member knee falls onto it from above.
    fn qspice_junction_knee(
        &self,
        members: &[Option<(LegacyCurrent, Value, Value)>; 3],
        limit: Value,
    ) -> Option<Value> {
        let mut terms = [(0.0, 0.0); 3];
        let mut count = 0;
        for &(kind, isat, n) in members.iter().flatten() {
            let nvt = n * self.vt;
            let log_saturation = match self.legacy_current_scale(kind) {
                Some(scale) => {
                    scale.mantissa.ln()
                        + Value::from(scale.binary_exponent) * std::f64::consts::LN_2
                        + scale.thermal_exponent
                }
                None => isat.ln(),
            };
            let offset = log_saturation - nvt.ln();
            if !(nvt.is_finite() && nvt > 0.0 && offset.is_finite()) {
                continue;
            }
            terms[count] = (offset, 1.0 / nvt);
            count += 1;
        }
        let terms = &terms[..count];
        let log_limit = limit.ln();
        let mut knee = terms
            .iter()
            .map(|&(offset, slope)| (log_limit - offset) / slope)
            .fold(Value::INFINITY, Value::min);
        if terms.len() > 1 {
            for _ in 0..64 {
                let peak = terms
                    .iter()
                    .map(|&(offset, slope)| offset + slope * knee)
                    .fold(Value::NEG_INFINITY, Value::max);
                let (mut sum, mut weighted) = (0.0, 0.0);
                for &(offset, slope) in terms {
                    let weight = (offset + slope * knee - peak).exp();
                    sum += weight;
                    weighted += weight * slope;
                }
                let step = (peak + sum.ln() - log_limit) / (weighted / sum);
                knee -= step;
                let tolerance = 4.0 * Value::EPSILON * knee.abs();
                if step.abs().partial_cmp(&tolerance) != Some(std::cmp::Ordering::Greater) {
                    break;
                }
            }
        }
        knee.is_finite().then_some(knee)
    }

    fn legacy_junction_law(
        &self,
        kind: LegacyCurrent,
        isat: Value,
        v: Value,
        n: Value,
    ) -> (Value, Value) {
        let Some(scale) = self.legacy_current_scale(kind) else {
            return self.diode_iv_with_is(isat, v, n);
        };
        let nvt = n * self.vt;
        if !v.is_finite() || !nvt.is_finite() || nvt <= 0.0 {
            return (0.0, 0.0);
        }
        let evaluate = |factor, divisors: &[Value], exponent| {
            crate::numerics::scaled_exp_product_with_binary_scale(
                &[scale.mantissa, factor],
                divisors,
                exponent,
                scale.binary_exponent,
            )
        };
        if v >= -3.0 * nvt {
            let argument = v / nvt;
            // exp_m1 preserves tiny signed bias even for an overflowing IS.
            // At large positive bias combine exponents before rounding.
            if argument.abs() < Value::MIN_POSITIVE {
                return (
                    evaluate(v, &[nvt], scale.thermal_exponent),
                    evaluate(1.0, &[nvt], scale.thermal_exponent + argument),
                );
            }
            let (factor, exponent) = if argument <= 40.0 {
                (argument.exp_m1(), scale.thermal_exponent)
            } else {
                (1.0 - (-argument).exp(), scale.thermal_exponent + argument)
            };
            (
                evaluate(factor, &[], exponent),
                evaluate(1.0, &[nvt], scale.thermal_exponent + argument),
            )
        } else {
            let a = 3.0 * nvt / (v * std::f64::consts::E);
            let a3 = a * a * a;
            (
                evaluate(-(1.0 + a3), &[], scale.thermal_exponent),
                evaluate(3.0 * a3, &[v], scale.thermal_exponent),
            )
        }
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn depletion_charge_base(
        potential: Value,
        grading: Value,
        scaled_voltage: Value,
    ) -> Value {
        let phi = potential.max(1e-12);
        let exponent = 1.0 - grading;
        // ln(1 - v/phi) without forming 1 - v/phi: near zero bias that
        // difference rounds to the unit's ulp, which quantizes the charge at
        // about phi * EPSILON * C whatever the bias, and a companion
        // multiplies that quantum by 1/dt. The clamp keeps the 1e-18 floor
        // on 1 - v/phi.
        let ratio = -scaled_voltage / phi;
        let log_one_minus = if 1.0 + ratio > 1e-18 {
            ratio.ln_1p()
        } else {
            1e-18_f64.ln()
        };
        if exponent.abs() < 1e-12 {
            -phi * log_one_minus
        } else {
            -phi * (exponent * log_one_minus).exp_m1() / exponent
        }
    }

    pub(in crate::device::semiconductor::bjt) fn depletion_capacitance_factor(
        potential: Value,
        grading: Value,
        scaled_voltage: Value,
    ) -> Value {
        let phi = potential.max(1e-12);
        let one_minus = (1.0 - scaled_voltage / phi).max(1e-18);
        if (1.0 - grading).abs() < 1e-12 {
            1.0 / one_minus
        } else {
            one_minus.powf(-grading)
        }
    }

    pub(in crate::device::semiconductor::bjt) fn vbic_depletion_charge_and_derivative(
        &self,
        junction_voltage_eff: Value,
        potential: Value,
        grading: Value,
        forward_coeff: Value,
        smoothing: Value,
    ) -> (Value, Value) {
        let phi = potential.max(1e-12);
        let fc = forward_coeff.clamp(0.0, 0.999_999);

        if smoothing > 0.0 {
            let dv0 = -phi * fc;
            let mv0 = (dv0 * dv0 + 4.0 * smoothing * smoothing).sqrt();
            let vl0 = -0.5 * (dv0 + mv0);
            let q0 = -Self::depletion_charge_base(phi, grading, vl0);

            let dv = junction_voltage_eff + dv0;
            let mv = (dv * dv + 4.0 * smoothing * smoothing).sqrt();
            let dmv_dv = dv / mv.max(1e-18);
            let vl = 0.5 * (dv - mv) - dv0;
            let dvl_dv = 0.5 * (1.0 - dmv_dv);

            let qlo = -Self::depletion_charge_base(phi, grading, vl);
            let dqlo_dvl = Self::depletion_capacitance_factor(phi, grading, vl);
            let linear_gain = (1.0 - fc).max(1e-18).powf(-grading);
            let charge = qlo + linear_gain * (junction_voltage_eff - vl + vl0) - q0;
            let derivative = dqlo_dvl * dvl_dv + linear_gain * (1.0 - dvl_dv);
            return (charge, derivative.max(0.0));
        }

        let dv0 = -phi * fc;
        let dvh = junction_voltage_eff + dv0;
        if dvh > 0.0 {
            let one_minus_fc = (1.0 - fc).max(1e-18);
            let pwq = one_minus_fc.powf(-1.0 - grading);
            let qlo = Self::depletion_charge_base(phi, grading, phi * fc);
            let charge = qlo + dvh * (one_minus_fc + 0.5 * grading * dvh / phi) * pwq;
            let derivative = pwq * (one_minus_fc + grading * dvh / phi);
            return (charge, derivative.max(0.0));
        }

        let charge = Self::depletion_charge_base(phi, grading, junction_voltage_eff);
        let derivative = Self::depletion_capacitance_factor(phi, grading, junction_voltage_eff);
        (charge, derivative.max(0.0))
    }

    /// Normalized B-C depletion charge, intrinsic (Vbci) or parasitic (Vbep),
    /// and its voltage derivative.
    pub(in crate::device::semiconductor::bjt) fn vbic_bc_depletion_charge_and_derivative(
        &self,
        junction_voltage_eff: Value,
    ) -> (Value, Value) {
        self.vbic_depletion_charge_and_derivative(
            junction_voltage_eff,
            self.vjc.max(1e-12),
            self.mjc,
            self.fc,
            self.ajc,
        )
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn series_active(resistance: Value) -> bool {
        resistance.is_finite() && resistance > 0.0
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn guarded_series_resistance(
        &self,
        resistance: Value,
    ) -> Value {
        resistance.max(1e-12)
    }

    /// High-injection power and derivative with respect to its argument,
    /// with a numerical guard at zero.
    pub(in crate::device::semiconductor::bjt) fn vbic_high_injection_power(
        &self,
        argument: Value,
        exponent: Value,
    ) -> (Value, Value) {
        let floor = 1e-18;
        if argument > floor {
            let value = argument.powf(exponent);
            (value, exponent * value / argument)
        } else {
            (floor.powf(exponent), 0.0)
        }
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn limited_exp(arg: Value) -> (Value, Value) {
        let clamped = arg.clamp(-80.0, 80.0);
        let value = clamped.exp();
        let slope = if (arg - clamped).abs() < f64::EPSILON {
            value
        } else {
            0.0
        };
        (value, slope)
    }
}
