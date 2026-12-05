//! Junction diode, depletion-charge, and numerical primitive helpers.

use super::*;

impl Bjt {
    /// Current and its exact voltage derivative using VBIC 1.3 expLinA.
    /// Older families keep their existing junction law.
    pub(in crate::device::semiconductor::bjt) fn vbic_diode_iv(
        &self,
        isat: Value,
        v: Value,
        n: Value,
        limit: Value,
    ) -> (Value, Value) {
        if !self.vbic_13 {
            return self.diode_iv_with_is(isat, v, n);
        }
        if isat <= 0.0 {
            return (0.0, 0.0);
        }
        let nvt = n * self.vt;
        let (current, conductance) = Self::vbic_scaled_exp_lina(isat, v, nvt, limit);
        if v < limit && (v / nvt).abs() < 0.5 {
            (isat * (v / nvt).exp_m1(), conductance)
        } else {
            (current - isat, conductance)
        }
    }

    pub(in crate::device::semiconductor::bjt) fn vbic_scaled_exp_lina(
        isat: Value,
        v: Value,
        nvt: Value,
        limit: Value,
    ) -> (Value, Value) {
        let arg = v.min(limit) / nvt;
        // Combine the scale in log space only when exp(arg) would overflow
        // before multiplication by a small saturation current.
        let exponential_current = if arg > 700.0 {
            (isat.ln() + arg).exp()
        } else {
            isat * arg.exp()
        };
        let conductance = exponential_current / nvt;
        if v < limit {
            (exponential_current, conductance)
        } else {
            (exponential_current + conductance * (v - limit), conductance)
        }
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
        let limit = self.transport_conductance_limit(kind);
        if law.1 <= limit || !v.is_finite() {
            return law;
        }
        // Past the knee where the law's conductance reaches the limit, the
        // current runs on the law's tangent there. The knee comes from the
        // logarithm of the saturation current, so a bias whose exponential
        // overflows still finds it.
        let nvt = n * self.vt;
        let log_saturation = match self.legacy_current_scale(kind) {
            Some(scale) => {
                scale.mantissa.ln()
                    + Value::from(scale.binary_exponent) * std::f64::consts::LN_2
                    + scale.thermal_exponent
            }
            None => isat.ln(),
        };
        let knee = nvt * ((limit * nvt).ln() - log_saturation);
        // A knee at or below zero bias would take the junction's zero-bias
        // current off zero; LTspice does that (IS=1e20 draws -1e20 A at
        // 0 V), which needs IS above N*Vt*M/GMIN, 2.6e10 A by default.
        if !(knee.is_finite() && knee > 0.0 && knee < v) {
            return law;
        }
        let (current, _) = self.legacy_junction_law(kind, isat, knee, n);
        (current + limit * (v - knee), limit)
    }

    /// LTspice's limit on a Gummel-Poon transport junction: the forward and
    /// reverse transport exponentials stop steepening at `M / GMIN` and run
    /// on their tangent from there. LTspice 17.2.4 shows it on bare-device
    /// sweeps to 6 V: the collector current's slope is exactly 1e12 S at the
    /// default GMIN, 1e9 S at GMIN=1e-9 and 1e13 S at M=10, while AREA=10
    /// leaves it at 1e12 S and only moves the knee. Its leakage currents
    /// (ISE, ISC) carry no limit, and neither do ngspice's or Xyce's.
    #[inline]
    fn transport_conductance_limit(&self, kind: LegacyCurrent) -> Value {
        if self.ngspice_compatibility
            || self.xyce_compatibility
            || self.charge_model != BjtChargeModel::LegacyGummelPoon
            || !matches!(kind, LegacyCurrent::Forward | LegacyCurrent::Reverse)
            || self.junction_gmin <= 0.0
        {
            return Value::INFINITY;
        }
        self.m / self.junction_gmin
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
    /// and its voltage derivative. VBIC 1.3 holds the capacitance constant
    /// past the reach-through voltage VRT (vbic_1p3.va `qjrt_z`): regionally
    /// for AJC <= 0, and through an ART-smoothed blend for AJC > 0.
    pub(in crate::device::semiconductor::bjt) fn vbic_bc_depletion_charge_and_derivative(
        &self,
        junction_voltage_eff: Value,
    ) -> (Value, Value) {
        let (phi, grading, smoothing) = (self.vjc.max(1e-12), self.mjc, self.ajc);
        let reach_through = self.vbic_13 && self.vrt > 0.0;
        if !reach_through || (smoothing > 0.0 && self.art <= 0.0) {
            return self.vbic_depletion_charge_and_derivative(
                junction_voltage_eff,
                phi,
                grading,
                self.fc,
                smoothing,
            );
        }
        let vrt = self.vrt;
        let fc = self.fc.clamp(0.0, 0.999_999);
        // Constant capacitance beyond reach-through, relative to zero bias.
        let c_reach = (1.0 + vrt / phi).powf(-grading);

        if smoothing <= 0.0 {
            if junction_voltage_eff - phi * fc > 0.0 || junction_voltage_eff >= -vrt {
                return self.vbic_depletion_charge_and_derivative(
                    junction_voltage_eff,
                    phi,
                    grading,
                    self.fc,
                    smoothing,
                );
            }
            let charge = Self::depletion_charge_base(phi, grading, -vrt)
                + (junction_voltage_eff + vrt) * c_reach;
            return (charge, c_reach);
        }

        let dv0 = -phi * fc;
        let span = vrt - dv0;
        let aj2 = 4.0 * smoothing * smoothing;
        let art2 = 4.0 * self.art * self.art;
        // vnl maps the normalized voltage onto (-1, 1): -1 past reach-through,
        // +1 past the forward linearization point.
        let limited = |vn: Value| {
            let lower = ((vn - 1.0) * (vn - 1.0) + aj2).sqrt();
            let upper = ((vn + 1.0) * (vn + 1.0) + art2).sqrt();
            let sum = lower + upper;
            let vnl = 2.0 * vn / sum;
            let dvnl_dvn =
                2.0 / sum - 2.0 * vn * ((vn - 1.0) / lower + (vn + 1.0) / upper) / (sum * sum);
            (vnl, dvnl_dvn)
        };
        let (vnl0, _) = limited((vrt + dv0) / span);
        let vl0 = 0.5 * (vnl0 * span - vrt - dv0);
        let qlo0 = Self::depletion_charge_base(phi, grading, vl0);

        let (vnl, dvnl_dvn) = limited((2.0 * junction_voltage_eff + vrt + dv0) / span);
        let dvnl_dv = dvnl_dvn * 2.0 / span;
        let vl = 0.5 * (vnl * span - vrt - dv0);
        let dvl_dv = 0.5 * span * dvnl_dv;
        let qlo = Self::depletion_charge_base(phi, grading, vl);
        let dqlo_dvl = Self::depletion_capacitance_factor(phi, grading, vl);

        let c_max = (1.0 - fc).max(1e-18).powf(-grading);
        let select = 0.5 * (vnl + 1.0);
        let c_blend = (1.0 - select) * c_reach + select * c_max;
        let dc_blend_dv = (c_max - c_reach) * 0.5 * dvnl_dv;
        let linear = junction_voltage_eff - vl + vl0;
        let charge = linear * c_blend + qlo - qlo0;
        let derivative = (1.0 - dvl_dv) * c_blend + linear * dc_blend_dv + dqlo_dvl * dvl_dv;
        (charge, derivative.max(0.0))
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn series_active(resistance: Value) -> bool {
        resistance.is_finite() && resistance > 0.0
    }

    /// The VBIC 1.3 physical floor is already applied before M scaling;
    /// a second numerical floor here would corrupt large parallel instances.
    #[inline]
    pub(in crate::device::semiconductor::bjt) fn guarded_series_resistance(
        &self,
        resistance: Value,
    ) -> Value {
        if self.vbic_13 {
            resistance
        } else {
            resistance.max(1e-12)
        }
    }

    /// High-injection power and derivative with respect to its argument.
    /// VBIC 1.3 specifies a 1e-8 floor in both qb and qbp; the derivative
    /// of the floored contribution is zero. Retain the older model's
    /// numerical guard without applying the 1.3 floor to that family.
    pub(in crate::device::semiconductor::bjt) fn vbic_high_injection_power(
        &self,
        argument: Value,
        exponent: Value,
    ) -> (Value, Value) {
        let floor = if self.vbic_13 { 1e-8 } else { 1e-18 };
        if argument > floor {
            let value = argument.powf(exponent);
            (value, exponent * value / argument)
        } else {
            (floor.powf(exponent), 0.0)
        }
    }

    #[inline]
    pub(in crate::device::semiconductor::bjt) fn vbic_general_exp(
        &self,
        arg: Value,
    ) -> (Value, Value) {
        if !self.vbic_13 {
            return Self::limited_exp(arg);
        }
        let limit = self.vbic_maxexp.ln();
        if arg < limit {
            let value = arg.exp();
            (value, value)
        } else {
            (self.vbic_maxexp * (1.0 + arg - limit), self.vbic_maxexp)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn vbic13_pnjmaxi_preserves_zero_and_subnormal_saturation_currents() {
        for isat in [0.0, 1e-40, 1e-320] {
            let bjt = Bjt::new_npn("q".into(), 1, 2, 0).with_params(&HashMap::from([
                ("LEVEL".into(), 11.0),
                ("IS".into(), isat),
                ("PNJMAXI".into(), 1e-6),
            ]));
            let voltage = bjt.vbic_junction_limits.ifi + bjt.vt;
            let state = bjt.vbic_transport_charge_state(voltage, 0.0);
            if isat == 0.0 {
                assert_eq!((state.ifi, state.gfi), (0.0, 0.0));
                continue;
            }
            // One thermal voltage past the 1uA transition, the continued
            // current is 2uA, even when exp(V/VT) alone would overflow.
            assert!((state.ifi - 2e-6).abs() < 1e-17, "IS={isat}: {}", state.ifi);
            assert!((state.gfi * bjt.vt - 1e-6).abs() < 1e-17);
            let h = 1e-6;
            let fd = (bjt.vbic_transport_charge_state(voltage + h, 0.0).ifi
                - bjt.vbic_transport_charge_state(voltage - h, 0.0).ifi)
                / (2.0 * h);
            assert!((fd - state.gfi).abs() < 1e-8 * state.gfi);
        }
    }
}
