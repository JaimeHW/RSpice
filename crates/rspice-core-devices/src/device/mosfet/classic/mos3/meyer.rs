use super::*;
use crate::device::mosfet::dual::Dual3;

impl Mosfet {
    pub(in crate::device::mosfet::classic) fn mos3_meyer_state_dual(
        &self,
        gate: Dual3,
        drain: Dual3,
        bulk: Dual3,
    ) -> (Dual3, Dual3) {
        let (von, saturation, _) = self.mos3_bias_dual::<false>(gate, drain, bulk);
        (von, saturation)
    }

    /// Difference between the derivative of the DC current and the classic
    /// model's approximate small-signal slopes, in forward orientation.
    pub(in crate::device::mosfet::classic) fn mos3_dc_channel_correction(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> [Value; 3] {
        let p = self.polarity();
        let drain = p * vds;
        let (_, _, current) = self.mos3_bias_dual::<true>(
            Dual3::variable(p * vgs - drain.min(0.), 0),
            Dual3::variable(drain.abs(), 1),
            Dual3::variable(p * vbs - drain.min(0.), 2),
        );
        let held = self.mos3_state(vgs, vds, vbs);
        let [gm, gds, gmb] = current.derivative;
        [gm - held.gm, gds - held.gds, gmb - held.gmb]
    }

    /// Differentiate the same bias used by the Meyer charges. Only a DC
    /// tangent needs the channel current as well as onset and saturation.
    fn mos3_bias_dual<const CURRENT: bool>(
        &self,
        gate: Dual3,
        drain: Dual3,
        bulk: Dual3,
    ) -> (Dual3, Dual3, Dual3) {
        let zero = Dual3::constant(0.);
        let length = self.mos3_effective_length();
        let width = self.mos3_effective_width();
        let cox = self.cox.max(0.0);
        let oxide = cox * length * width;
        let phi = self.phi.max(1e-12);
        let sqrt_phi = phi.sqrt();
        let vbi = self.vto - self.polarity() * self.gamma * sqrt_phi;
        let eta = if cox > 0.0 {
            self.mos3_eta * 8.15e-22 / (cox * length.powi(3))
        } else {
            0.0
        };
        let (phibs, sqphbs) = if bulk.value <= 0.0 {
            let phibs = (phi - bulk).max_const(1e-18);
            (phibs, phibs.sqrt())
        } else {
            let sq = sqrt_phi / (1.0 + bulk / (phi + phi)).max_const(1e-12);
            (sq * sq, sq)
        };
        let xd = self.mos3_coeff_depletion_width();
        let fshort = if self.mos3_junction_depth > 0.0 && xd > 0.0 {
            let xj = self.mos3_junction_depth;
            let djonxj = self.ld / xj;
            let wponxj = xd * sqphbs / xj;
            let wconxj = 0.063_135_3 + 0.801_329_2 * wponxj - 0.011_107_77 * wponxj * wponxj;
            let argc = wponxj / (1.0 + wponxj).max_const(1e-12);
            let argb = (1.0 - argc * argc).max_const(0.0).sqrt();
            1.0 - xj / length * ((wconxj + djonxj) * argb - djonxj)
        } else {
            Dual3::constant(1.0)
        };
        let gamma = self.gamma * fshort;
        let fbodys = 0.5 * gamma / (sqphbs + sqphbs).max_const(1e-18);
        let fbody = fbodys + self.mos3_narrow_factor / width;
        // Preserve the Meyer evaluator's established summation order.
        let body_factor = if CURRENT {
            1.0 + fbody
        } else {
            1.0 + fbodys + self.mos3_narrow_factor / width
        };
        let onfbdy = 1.0 / body_factor.max_const(1e-12);
        let qbonco = gamma * sqphbs + self.mos3_narrow_factor * phibs / width;
        let vth = self.polarity() * vbi - eta * drain + qbonco;
        let mut von = vth;
        let mut xn = zero;
        if self.mos3_fast_surface_state_density != 0.0 && oxide > 0.0 {
            let csonco = self.physical_constants.electron_charge
                * self.mos3_fast_surface_state_density
                * 1e4
                * length
                * width
                / oxide;
            let cdonco = qbonco / (phibs + phibs).max_const(1e-18);
            xn = 1.0 + csonco + cdonco;
            von = vth + self.vt * xn;
        } else if gate.value <= von.value {
            return (von, zero, zero);
        }
        let overdrive = gate.max(von) - vth;
        let fgate = 1.0 / (1.0 + self.mos3_theta * overdrive).max_const(1e-12);
        let us = self.u0.max(0.0) * 1e-4 * fgate;
        let mut saturation = overdrive * onfbdy;
        let mut onvdsc = zero;
        if self.mos3_max_drift_velocity > 0.0 && us.value > 0.0 {
            let vdsc = length * self.mos3_max_drift_velocity / us;
            onvdsc = 1.0 / vdsc;
            saturation = saturation + vdsc - (saturation * saturation + vdsc * vdsc).sqrt();
        }
        if !saturation.value.is_finite() || saturation.value < 0.0 {
            saturation = Dual3::constant(0.0);
        }
        if !CURRENT {
            return (von, saturation, zero);
        }

        // mos3_forward_bias_scalar uses min(Vds, Vdsat) throughout the
        // channel law. Its bias dependence matters even in saturation.
        let vdsx = if drain.value <= saturation.value {
            drain
        } else {
            saturation
        };
        let beta = self.kp * width * (1. / length) * self.multiplicity;
        let norm = (overdrive - 0.5 * (1. + fbody) * vdsx) * vdsx;
        let fdrain = 1. / (1. + vdsx * onvdsc).max_const(1e-12);
        let current = beta * fgate * norm * fdrain;
        let mut current =
            self.mos3_shortened_current(current, drain, saturation, fdrain, onvdsc, length);
        if gate.value < von.value && xn.value > 0. {
            let exponent = (gate - von) / (self.vt * xn);
            let limited = if exponent.value.abs() > 80. {
                Dual3::constant(exponent.value.clamp(-80., 80.))
            } else {
                exponent
            };
            current = current * limited.exp();
        }
        (von, saturation, current)
    }

    /// Carry the DC derivative through each branch of
    /// mos3_apply_channel_length_modulation, including the length floor.
    fn mos3_shortened_current(
        &self,
        current: Dual3,
        drain: Dual3,
        saturation: Dual3,
        fdrain: Dual3,
        onvdsc: Dual3,
        length: Value,
    ) -> Dual3 {
        let alpha = self.mos3_alpha();
        let k = self.mos3_kappa;
        if alpha <= 0. || k <= 0. || saturation.value <= 0. {
            return current;
        }
        let mut delta = if drain.value <= saturation.value {
            if self.mos3_max_drift_velocity > 0.
                || self.body_junction_model
                    == super::super::MosBodyJunctionModel::XyceClassicLinearizedReverse
            {
                return current;
            }
            (k * alpha * saturation / 8.).sqrt() * (drain / saturation).powf(4.)
        } else if self.mos3_max_drift_velocity > 0. {
            if onvdsc.value <= 0. || fdrain.value == 1. || current.value == 0. {
                return current;
            }
            let gdsat = (current * (1. - fdrain) * onvdsc).max_const(1e-12);
            let a = 0.5 * (k * current / length / gdsat) * alpha;
            (a * a + k * alpha * (drain - saturation)).sqrt() - a
        } else {
            (k * alpha * (drain - saturation + saturation / 8.)).sqrt()
        };
        if !delta.value.is_finite() {
            return current;
        }
        if delta.value > 0.5 * length {
            delta = length - length * length / (4. * delta);
        }
        let fraction = delta / length;
        if fraction.value >= 1. {
            current
        } else {
            current / (1. - fraction)
        }
    }
}
