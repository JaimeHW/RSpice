//! MESA/HFET channel current equations and current-model dispatch.

use super::*;

/// GATEMOD=1 gate-branch evaluation in the internal (polarity-folded)
/// frame: Schottky gate-source current/conductance and the thermally
/// self-consistent gate-drain current with its vgs/vds sensitivities
/// (the gate-drain branch carries no vgd conductance in this model).
#[derive(Debug, Clone, Copy)]
pub(super) struct Hfet1GateEval {
    pub cgs: Value,
    pub ggs: Value,
    pub cgd: Value,
    pub gmg: Value,
    pub gmd: Value,
}

/// Bias-independent MESA quantities shared by the channel and charge laws.
#[derive(Clone, Copy)]
pub(super) struct MesaChannel {
    pub vt: Value,
    pub eta: Value,
    pub vto: Value,
    pub mu: Value,
    pub rsi: Value,
    pub rt: Value,
    pub saturation_rsi: Value,
}

impl Jfet {
    fn mesa_resistance(&self, r: Value, temp: Value) -> Value {
        if r == 0.0 {
            return 0.0;
        }
        let dt = temp - self.params.tnom;
        let [tc1, tc2] = self.params.mesa_rtc;
        r * (1.0 + dt * (tc1 + dt * tc2))
    }

    /// External RD, RS, RG, RI and RF with optional absolute noise temperatures.
    /// At setup, validate the internal resistance and transport terms too.
    #[doc(hidden)]
    pub fn mesfet_series_terms(&self) -> Option<[(Value, Option<Value>); 5]> {
        let p = &self.params;
        let leads = [p.rd, p.rs, p.hfet_rg, p.hfet_ri, p.hfet_rf];
        if leads.iter().any(|&r| !r.is_finite() || r < 0.0) {
            return None;
        }
        if p.channel_model != JfetChannelModel::Hfet1 || !matches!(p.hfet_level, 2..=4) {
            return Some(leads.map(|r| (r, None)));
        }
        let (_, ts, td) = self.resolved_temperatures(self.analysis_temperature());
        let channel = self.mesa_channel(ts, td);
        if p.mesa_tmu <= 0.0
            || p.mesa_teta[0] == 0.0
            || !channel.vto.is_finite()
            || !channel.eta.is_finite()
            || !channel.mu.is_finite()
            || channel.mu <= 0.0
            || !self.mesa_ac_lambda(ts, None).is_finite()
        {
            return None;
        }
        let scale = |r, ri, temp| {
            let re = self.mesa_resistance(r, temp);
            let internal = self.mesa_resistance(ri, temp);
            let valid = |r, adjusted: Value| r == 0.0 || adjusted.is_finite() && adjusted > 0.0;
            (valid(r, re) && valid(ri, internal)).then_some(re)
        };
        Some([
            (scale(p.rd, p.hfet_rdi, td)?, self.instance_td),
            (scale(p.rs, p.hfet_rsi, ts)?, self.instance_ts),
            (scale(p.hfet_rg, 0.0, ts)?, self.instance_ts),
            (scale(p.hfet_ri, 0.0, ts)?, self.instance_ts),
            (scale(p.hfet_rf, 0.0, td)?, self.instance_td),
        ])
    }

    fn mesa_mobility(&self, ts: Value) -> Value {
        let p = &self.params;
        let [x0, x1, x2] = p.mesa_xtm;
        let [mu1, mu2] = p.mesa_mu_secondary;
        let scale = |mu: Value, ratio: Value, exponent: Value| {
            if mu == 0.0 || exponent == 0.0 {
                mu
            } else {
                mu * ratio.powf(exponent)
            }
        };
        let impurity = scale(p.hfet_mu, ts / p.mesa_tmu, x0);
        if mu1 == 0.0 && mu2 == 0.0 {
            return impurity;
        }
        let optical = scale(mu1, p.mesa_tmu / ts, x1) + scale(mu2, p.mesa_tmu / ts, x2);
        if optical <= 0.0 {
            return Value::NAN;
        }
        // Matthiessen's rule, avoiding the product of two mobilities.
        let (lo, hi) = if impurity < optical {
            (impurity, optical)
        } else {
            (optical, impurity)
        };
        lo / (1.0 + lo / hi)
    }

    pub(super) fn mesa_channel(&self, ts: Value, td: Value) -> MesaChannel {
        let p = &self.params;
        let rsi = self.mesa_resistance(p.hfet_rsi, ts);
        let rdi = self.mesa_resistance(p.hfet_rdi, td);
        MesaChannel {
            vt: self.thermal_voltage(ts).max(1e-12),
            eta: (p.eta * (1.0 + ts / p.mesa_teta[0]) + p.mesa_teta[1] / ts)
                .abs()
                .max(1e-12),
            mu: self.mesa_mobility(ts),
            vto: self.jfet_type.polarity() * p.vto - p.hfet_kvto * (ts - p.tnom),
            rsi,
            rt: rsi + rdi,
            // mesaload.c uses nominal RSI in the level-4 square root only.
            saturation_rsi: if self.ngspice_hfet { p.hfet_rsi } else { rsi },
        }
    }

    #[inline]
    pub(super) fn exp_limited(x: Value) -> Value {
        x.clamp(-80.0, 80.0).exp()
    }

    pub(super) fn mesa_level2_ids(
        &self,
        vgs: Value,
        vds: Value,
        channel: &MesaChannel,
        lambda: Value,
    ) -> Value {
        let q_electron = self.physical_constants.electron_charge;
        const EPSILONGAAS: Value = 12.244 * 8.85418e-12;

        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let (vt, eta, vto) = (channel.vt, channel.eta, channel.vto);
        let (rsi, rt) = (channel.rsi, channel.rt);
        let etavth = (eta * vt).max(1e-12);
        let d = p.hfet_di.max(1e-12);
        let nd = p.mesa_nd.max(1e-30);
        let vpo = q_electron * nd * d * d / (2.0 * EPSILONGAAS);
        let sigma = p.sigma0.max(0.0)
            / (1.0 + Self::exp_limited((vgs - vto - p.hfet_vsigmat) / p.hfet_vsigma.max(1e-12)));
        let vgt = (vgs - vto) + sigma * vds;

        let mu = (channel.mu + p.mesa_theta * vgt).max(1e-12);
        let vl = (p.hfet_vs.max(1e-12) / mu * l).max(1e-30);
        let beta_inst = 2.0 * EPSILONGAAS * p.hfet_vs.max(1e-12) * p.mesa_zeta.max(1e-12) * w / d;
        let beta = beta_inst / (vpo + 3.0 * vl).max(1e-30);

        let u = vgt / vt - 1.0;
        let t = (p.hfet_delta.max(1e-9).powi(2) + u * u).sqrt();
        let vgte = 0.5 * vt * (2.0 + u + t);
        let b = Self::exp_limited(-vgt / etavth);
        let n0 = (EPSILONGAAS * eta * vt / (q_electron * d)).max(1e-30);
        let sqrt1 = if vgte >= vpo {
            0.0
        } else {
            (1.0 - vgte / vpo.max(1e-30)).max(0.0).sqrt()
        };
        let q = (1.0 - sqrt1).max(1e-30);
        let denom = 1.0 / (nd * d * q).max(1e-30) + b / n0;
        let ns = 1.0 / denom.max(1e-30);
        if !ns.is_finite() || ns < 1e-38 {
            return 0.0;
        }

        let gchi0 = q_electron * w / l;
        let gchi = gchi0 * mu * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return 0.0;
        }

        let a = 2.0 * beta * vgte;
        let f = (1.0 + 2.0 * a * rsi).sqrt();
        let d_term = 1.0 + a * rsi + f;
        let e_term = 1.0 + p.mesa_tc * vgte;
        let isata = a * vgte / (d_term * e_term).max(1e-30);
        let isatb0 = q_electron * n0 * vt * w / l;
        let isatb = isatb0 * mu * Self::exp_limited(vgt / etavth);
        let isat = if (isata + isatb).abs() > 1e-30 {
            isata * isatb / (isata + isatb)
        } else {
            0.0
        };
        let vsate = (isat / gch).abs().max(1e-30);
        let m = (p.hfet_m + p.mesa_alpha * vgte).max(1e-9);
        let g = (vds / vsate).max(0.0).powf(m);
        let h = (1.0 + g).powf(1.0 / m);
        let ids = gch * vds * (1.0 + lambda * vds) / h;
        if ids.is_finite() { ids } else { 0.0 }
    }

    pub(super) fn mesa_level2_linearization_forward(
        &self,
        vgs: Value,
        vds: Value,
        channel: &MesaChannel,
        lambda: Value,
    ) -> MesaLevel2Linearization {
        let q_electron = self.physical_constants.electron_charge;
        const EPSILONGAAS: Value = 12.244 * 8.85418e-12;

        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let d = p.hfet_di.max(1e-12);
        let nd = p.mesa_nd.max(1e-30);
        let vpo = q_electron * nd * d * d / (2.0 * EPSILONGAAS);
        let (vt, eta, vto) = (channel.vt, channel.eta, channel.vto);
        let (rsi, rt) = (channel.rsi, channel.rt);
        let etavth = (eta * vt).max(1e-12);
        let vsigma = p.hfet_vsigma.max(1e-12);

        let vgt0 = vgs - vto;
        let s = Self::exp_limited((vgt0 - p.hfet_vsigmat) / vsigma);
        let sigma = p.sigma0.max(0.0) / (1.0 + s);
        let vgt = vgt0 + sigma * vds;
        let mu = (channel.mu + p.mesa_theta * vgt).max(1e-12);
        let vl = (p.hfet_vs.max(1e-12) / mu * l).max(1e-30);
        let beta_num = 2.0 * EPSILONGAAS * p.hfet_vs.max(1e-12) * p.mesa_zeta.max(1e-12) * w / d;
        let beta = beta_num / (vpo + 3.0 * vl).max(1e-30);

        let u = vgt / vt - 1.0;
        let t = (p.hfet_delta.max(1e-9).powi(2) + u * u).sqrt();
        let vgte = 0.5 * vt * (2.0 + u + t);
        let b = Self::exp_limited(-vgt / etavth);

        let sqrt1 = if vgte > vpo {
            0.0
        } else {
            (1.0 - vgte / vpo.max(1e-30)).max(0.0).sqrt()
        };
        let q = (1.0 - sqrt1).max(1e-30);
        let n0 = (EPSILONGAAS * eta * vt / (q_electron * d)).max(1e-30);
        let ns = 1.0 / (1.0 / (nd * d * q).max(1e-30) + b / n0);
        if !ns.is_finite() || ns < 1e-38 {
            return MesaLevel2Linearization::zero();
        }

        let gchi0 = q_electron * w / l;
        let gchi = gchi0 * mu * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return MesaLevel2Linearization::zero();
        }

        let a = 2.0 * beta * vgte;
        let f = (1.0 + 2.0 * a * rsi).sqrt();
        let d_term = 1.0 + a * rsi + f;
        let e_term = 1.0 + p.mesa_tc * vgte;
        let isata = a * vgte / (d_term * e_term).max(1e-30);
        let isatb0 = q_electron * n0 * vt * w / l;
        let isatb = isatb0 * mu * Self::exp_limited(vgt / etavth);
        let isat_sum = (isata + isatb).max(1e-30);
        let isat = isata * isatb / isat_sum;
        let vsate = (isat / gch).abs().max(1e-30);
        let m = (p.hfet_m + p.mesa_alpha * vgte).max(1e-9);
        let g = (vds / vsate).max(0.0).powf(m);
        let h = (1.0 + g).powf(1.0 / m);

        let delidgch0 = vds / h;
        let delidgch = delidgch0 * (1.0 + lambda * vds);
        let ids = gch * delidgch;

        let delgchgchi = 1.0 / (1.0 + gchi * rt).powi(2);
        let delgchins = gchi0 * mu;
        let delnsvgt = ns * ns * (1.0 / n0) / etavth * b;
        let delnsvgte = if sqrt1 == 0.0 {
            0.0
        } else {
            0.5 * ns * ns / (vpo.max(1e-30) * nd * d * sqrt1 * q * q)
        };
        let delvgtevgt = 0.5 * (1.0 + u / t.max(1e-30));
        let delidvds0 = gch / h;
        let delidvds1 = if vds != 0.0 {
            ids * (vds / vsate).powf(m - 1.0) / (vsate * (1.0 + g))
        } else {
            0.0
        };
        let delidvds = delidvds0 * (1.0 + 2.0 * lambda * vds) - delidvds1;
        let delidvsate = ids * g / (vsate * (1.0 + g));
        let delvsateisat = 1.0 / gch;
        let isat_sq = isat_sum * isat_sum;
        let delisatisata = isatb * isatb / isat_sq;
        let v_term = 1.0 + 1.0 / f;
        let ddevgte = 2.0 * beta * rsi * v_term * e_term + d_term * p.mesa_tc;
        let denom = (d_term * d_term * e_term * e_term).max(1e-30);
        let delisatavgte = (2.0 * a * d_term * e_term - a * vgte * ddevgte) / denom;
        let delisatabeta =
            2.0 * vgte * vgte * (d_term * e_term - a * e_term * rsi * v_term) / denom;
        let delisatisatb = isata * isata / isat_sq;
        let delvsategch = -vsate / gch;
        let dvgtvgs = 1.0 - p.sigma0.max(0.0) * vds * s / (vsigma * (1.0 + s).powi(2));
        let theta_term = gchi0 * ns * p.mesa_theta;
        let dgchivgt = delgchins * (delnsvgte * delvgtevgt + delnsvgt) + theta_term;
        let dvgtevds = delvgtevgt * sigma;
        let dgchivds = delgchins * (delnsvgte * dvgtevds + delnsvgt * sigma) + theta_term * sigma;
        let beta_theta_term =
            delisatabeta * 3.0 * beta * vl * p.mesa_theta / (mu * (vpo + 3.0 * vl).max(1e-30));
        let disatavgt = delisatavgte * delvgtevgt + beta_theta_term;
        let disatavds = delisatavgte * dvgtevds + beta_theta_term * sigma;
        let disatbvgt = isatb / etavth + isatb / mu * p.mesa_theta;
        let p_term = delgchgchi * dgchivgt;
        let w_term = delgchgchi * dgchivds;
        let dvsatevgt = delvsateisat * (delisatisata * disatavgt + delisatisatb * disatbvgt)
            + delvsategch * p_term;
        let dvsatevds = delvsateisat
            * (delisatisata * disatavds + delisatisatb * disatbvgt * sigma)
            + delvsategch * w_term;

        let (gmmadd, gdsmadd) = if p.mesa_alpha != 0.0 && vds != 0.0 {
            let gmmadd = ids
                * ((1.0 + g).ln() / (m * m) - g * (vds / vsate).ln() / (m * (1.0 + g)))
                * p.mesa_alpha
                * delvgtevgt;
            (gmmadd, gmmadd * sigma)
        } else {
            (0.0, 0.0)
        };

        let gm1 = delidvsate * dvsatevgt;
        let gm = (delidgch * p_term + gm1 + gmmadd) * dvgtvgs;
        let gds0 = delidvsate * dvsatevds + delidgch * w_term + gdsmadd;
        let gds = delidvds + gds0;

        MesaLevel2Linearization {
            ids: if ids.is_finite() { ids } else { 0.0 },
            gm: if gm.is_finite() { gm } else { 0.0 },
            gds: if gds.is_finite() { gds } else { 0.0 },
            vds,
            delidgch0,
            delidvds0,
            delidvds1,
            gm0: p_term,
            gm1,
            gm2: dvgtvgs,
            gds0,
        }
    }

    pub(super) fn mesa_level3_ids(
        &self,
        vgs: Value,
        vds: Value,
        channel: &MesaChannel,
        lambda: Value,
    ) -> Value {
        let q_electron = self.physical_constants.electron_charge;
        const EPSILONGAAS: Value = 12.244 * 8.85418e-12;

        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let (vt, eta, vto) = (channel.vt, channel.eta, channel.vto);
        let (rsi, rt) = (channel.rsi, channel.rt);
        let etavth = (eta * vt).max(1e-12);
        let du = p.mesa_du.max(1e-12);
        let th = p.mesa_th.max(1e-12);
        let ndelta = p.mesa_ndelta.max(1e-30);
        let ndu = p.mesa_ndu.max(1e-30);
        let vpou = q_electron * ndu * du * du / (2.0 * EPSILONGAAS);
        let vpod = q_electron * ndelta * th * (2.0 * du + th) / (2.0 * EPSILONGAAS);
        let vpo = vpou + vpod;

        let sigma = p.sigma0.max(0.0)
            / (1.0 + Self::exp_limited((vgs - vto - p.hfet_vsigmat) / p.hfet_vsigma.max(1e-12)));
        let vgt = (vgs - vto) + sigma * vds;
        let t = vgt / vt - 1.0;
        let q = (p.hfet_delta.max(1e-9).powi(2) + t * t).sqrt();
        let vgte = 0.5 * vt * (2.0 + t + q);
        let a = 2.0 * p.beta.max(1e-30) * vgte;

        let nsa = if vgt > vpod {
            if vgte > vpo {
                ndelta * th + ndu * du
            } else {
                let r = ((vpo - vgte) / vpou.max(1e-30)).max(0.0).sqrt();
                ndelta * th + ndu * du * (1.0 - r)
            }
        } else if vpod - vgte < 0.0 {
            ndelta * th * (1.0 - du / th)
        } else {
            let r = (1.0 + ndu / ndelta * (vpod - vgte) / vpou.max(1e-30))
                .max(0.0)
                .sqrt();
            ndelta * th * (1.0 - du / th * (r - 1.0))
        };

        let b = Self::exp_limited(vgt / etavth);
        let nsb0 = (EPSILONGAAS * eta * vt / (q_electron * (du + th))).max(1e-30);
        let nsb = nsb0 * b;
        let ns = if (nsa + nsb).abs() > 1e-30 {
            nsa * nsb / (nsa + nsb)
        } else {
            0.0
        };
        if !ns.is_finite() || ns < 1e-38 {
            return 0.0;
        }

        let gchi0 = q_electron * w / l * channel.mu.max(1e-12);
        let gchi = gchi0 * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return 0.0;
        }

        let f = (1.0 + 2.0 * a * rsi).sqrt();
        let d_term = 1.0 + a * rsi + f;
        let e_term = 1.0 + p.mesa_tc * vgte;
        let isata = a * vgte / (d_term * e_term).max(1e-30);
        let n0 = (EPSILONGAAS * eta * vt / (q_electron * du)).max(1e-30);
        let isatb0 = q_electron * n0 * vt * w / l;
        let isatb = isatb0 * b;
        let isat = if (isata + isatb).abs() > 1e-30 {
            isata * isatb / (isata + isatb)
        } else {
            0.0
        };
        let vsate = (isat / gch).abs().max(1e-30);
        let m = p.hfet_m.max(1e-9);
        let g = (vds / vsate).max(0.0).powf(m);
        let h = (1.0 + g).powf(1.0 / m);
        let ids = gch * vds * (1.0 + lambda * vds) / h;
        if ids.is_finite() { ids } else { 0.0 }
    }

    pub(super) fn mesa_level4_ids(
        &self,
        vgs: Value,
        vds: Value,
        channel: &MesaChannel,
        lambda: Value,
    ) -> Value {
        let q_electron = self.physical_constants.electron_charge;

        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let (vt, eta, vto) = (channel.vt, channel.eta, channel.vto);
        let (rsi, rt) = (channel.rsi, channel.rt);
        let etavth = (eta * vt).max(1e-12);
        let d0 = p.hfet_di.max(1e-12);
        let sigma = p.sigma0.max(0.0)
            / (1.0 + Self::exp_limited((vgs - vto - p.hfet_vsigmat) / p.hfet_vsigma.max(1e-12)));
        let vgt = (vgs - vto) + sigma * vds;
        let u = 0.5 * vgt / vt - 1.0;
        let t = (p.hfet_delta.max(1e-9).powi(2) + u * u).sqrt();
        let vgte = vt * (2.0 + u + t);
        let b = Self::exp_limited(vgt / etavth);
        let n0 = (p.hfet_epsi.max(1e-30) * eta * vt / (2.0 * q_electron * d0)).max(1e-30);
        let nsm = 2.0 * n0 * (1.0 + 0.5 * b).ln();
        if !nsm.is_finite() || nsm < 1e-38 {
            return 0.0;
        }

        let c = (nsm / p.hfet_nmax.max(1e-30))
            .max(0.0)
            .powf(p.hfet_gamma.max(1e-9));
        let q = (1.0 + c).powf(1.0 / p.hfet_gamma.max(1e-9));
        let ns = nsm / q;
        let gchi0 = q_electron * w * channel.mu.max(1e-12) / l;
        let gchi = gchi0 * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return 0.0;
        }

        let gchim = gchi0 * nsm;
        let vl = (p.hfet_vs.max(1e-12) / channel.mu.max(1e-12) * l).max(1e-30);
        let h = (1.0 + 2.0 * gchim * channel.saturation_rsi + vgte * vgte / (vl * vl)).sqrt();
        let p_denom = 1.0 + gchim * rsi + h;
        let isatm = gchim * vgte / p_denom.max(1e-30);
        let imax = (q_electron * p.hfet_nmax.max(1e-12) * p.hfet_vs.max(1e-12) * w).max(1e-30);
        let g = (isatm / imax).max(0.0).powf(p.hfet_gamma.max(1e-9));
        let isat = isatm / (1.0 + g).powf(1.0 / p.hfet_gamma.max(1e-9));
        let vsate = (isat / gch).abs().max(1e-30);
        let d = (vds / vsate).max(0.0).powf(p.hfet_m.max(1e-9));
        let e = (1.0 + d).powf(1.0 / p.hfet_m.max(1e-9));
        let ids = gch * vds * (1.0 + lambda * vds) / e;
        if ids.is_finite() { ids } else { 0.0 }
    }

    pub(super) fn mesa_ids_external(
        &self,
        vgs: Value,
        vds: Value,
        channel: &MesaChannel,
        force_inverse: bool,
        lambda: Value,
    ) -> Value {
        let pol = self.jfet_type.polarity();

        let mut vgs_int = pol * vgs;
        let mut vds_int = pol * vds;
        let mut inverse = false;
        if vds_int < 0.0 {
            vgs_int -= vds_int;
            vds_int = -vds_int;
            inverse = true;
        }
        if force_inverse && !inverse {
            // ngspice MESA legacy inverse latch forces subsequent devices down
            // the inverse-control path (use Vgd as channel control) while
            // keeping |Vds| for the core model equation.
            vgs_int -= vds_int;
            inverse = true;
        }

        let mut ids_int = match self.params.hfet_level {
            2 => self.mesa_level2_ids(vgs_int, vds_int, channel, lambda),
            3 => self.mesa_level3_ids(vgs_int, vds_int, channel, lambda),
            _ => self.mesa_level4_ids(vgs_int, vds_int, channel, lambda),
        };
        if inverse {
            ids_int = -ids_int;
        }
        pol * ids_int
    }

    pub(super) fn calculate_mesa_level(
        &self,
        vgs: Value,
        vds: Value,
        (ts, td): (Value, Value),
        force_inverse: bool,
        frequency_hz: Option<Value>,
    ) -> (Value, Value, Value) {
        let level = self.params.hfet_level;
        let thermal = self.mesa_channel(ts, td);
        let pol = self.jfet_type.polarity();
        let (ids, gm, gds) = if level == 2 && !force_inverse && pol * vds >= 0.0 {
            // Level 2 linearizes the DC channel before applying AC dispersion.
            let channel = self.mesa_level2_linearization_forward(
                pol * vgs,
                pol * vds,
                &thermal,
                self.mesa_ac_lambda(ts, None),
            );
            let (ids_int, gm, gds) = match frequency_hz {
                Some(_) => {
                    let (gm, gds) = channel.ac_conductances(self.mesa_ac_lambda(ts, frequency_hz));
                    (channel.ids, gm, gds)
                }
                None => channel.dc_terms(),
            };
            (pol * ids_int, gm, gds)
        } else {
            let lambda = self.mesa_ac_lambda(ts, frequency_hz);
            let current = |gs, ds| self.mesa_ids_external(gs, ds, &thermal, force_inverse, lambda);
            let ids = current(vgs, vds);
            let dvgs = (1e-8_f64).max(1e-6 * (1.0 + vgs.abs()));
            let dvds = (1e-8_f64).max(1e-6 * (1.0 + vds.abs()));
            let gm = (current(vgs + dvgs, vds) - current(vgs - dvgs, vds)) / (2.0 * dvgs);
            let gds = (current(vgs, vds + dvds) - current(vgs, vds - dvds)) / (2.0 * dvds);
            (
                if ids.is_finite() { ids } else { 0.0 },
                if gm.is_finite() { gm } else { 0.0 },
                if gds.is_finite() { gds } else { 0.0 },
            )
        };
        (self.m * ids, self.m * gm, self.m * gds)
    }

    pub(super) fn mesa_level2_capacitances_mode(
        &self,
        vgs: Value,
        vgd: Value,
        channel: &MesaChannel,
        force_inverse: bool,
    ) -> (Value, Value) {
        let q_electron = self.physical_constants.electron_charge;
        const EPSILONGAAS: Value = 12.244 * 8.85418e-12;

        let pol = self.jfet_type.polarity();
        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let (vt, eta, vto) = (channel.vt, channel.eta, channel.vto);
        let (rsi, rt) = (channel.rsi, channel.rt);
        let etavth = (eta * vt).max(1e-12);

        let vgs_int = pol * vgs;
        let vgd_int = pol * vgd;
        let mut vds_int = vgs_int - vgd_int;
        let mut vgsch = vgs_int;
        let mut inverse = false;
        if vds_int < 0.0 {
            inverse = true;
            vds_int = -vds_int;
            vgsch = vgd_int;
        }
        if force_inverse && !inverse {
            inverse = true;
            vgsch = vgd_int;
        }

        let vgt0 = vgsch - vto;
        let sigma = p.sigma0.max(0.0)
            / (1.0 + Self::exp_limited((vgt0 - p.hfet_vsigmat) / p.hfet_vsigma.max(1e-12)));
        let vgt = vgt0 + sigma * vds_int;

        let mu = (channel.mu + p.mesa_theta * vgt).max(1e-12);
        let d = p.hfet_di.max(1e-12);
        let nd = p.mesa_nd.max(1e-30);
        let vpo = q_electron * nd * d * d / (2.0 * EPSILONGAAS);
        let vl = (p.hfet_vs.max(1e-12) / mu * l).max(1e-30);
        let beta_inst = 2.0 * EPSILONGAAS * p.hfet_vs.max(1e-12) * p.mesa_zeta.max(1e-12) * w / d;
        let beta = beta_inst / (vpo + 3.0 * vl).max(1e-30);

        let u = vgt / vt - 1.0;
        let t = (p.hfet_delta.max(1e-9).powi(2) + u * u).sqrt();
        let vgte = 0.5 * vt * (2.0 + u + t);
        let b = Self::exp_limited(-vgt / etavth);
        let n0 = (EPSILONGAAS * eta * vt / (q_electron * d)).max(1e-30);
        let sqrt1 = if vgte >= vpo {
            0.0
        } else {
            (1.0 - vgte / vpo.max(1e-30)).max(0.0).sqrt()
        };
        let q = (1.0 - sqrt1).max(1e-30);
        let denom = 1.0 / (nd * d * q).max(1e-30) + b / n0;
        let ns = 1.0 / denom.max(1e-30);
        if !ns.is_finite() || ns < 1e-38 {
            let cf = 0.5 * EPSILONGAAS * w;
            return (cf, cf);
        }

        let gchi0 = q_electron * w / l;
        let gchi = gchi0 * mu * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            let cf = 0.5 * EPSILONGAAS * w;
            return (cf, cf);
        }

        let a = 2.0 * beta * vgte;
        let f = (1.0 + 2.0 * a * rsi).sqrt();
        let d_term = 1.0 + a * rsi + f;
        let e_term = 1.0 + p.mesa_tc * vgte;
        let isata = a * vgte / (d_term * e_term).max(1e-30);
        let isatb0 = q_electron * n0 * vt * w / l;
        let isatb = isatb0 * mu * Self::exp_limited(vgt / etavth);
        let isat = if (isata + isatb).abs() > 1e-30 {
            isata * isatb / (isata + isatb)
        } else {
            0.0
        };
        let vsate = (isat / gch).abs().max(1e-30);
        let vdse = vds_int
            * (1.0 + (vds_int / vsate).max(0.0).powf(p.hfet_mc.max(1e-9)))
                .powf(-1.0 / p.hfet_mc.max(1e-9));

        let cf = 0.5 * EPSILONGAAS * w;
        let temp_sqrt = if vgt > vpo {
            0.0
        } else {
            (1.0 - vgt / vpo.max(1e-30)).max(0.0).sqrt()
        };
        let cgc = w * l * EPSILONGAAS / ((temp_sqrt + b).max(1e-30)) / d;
        let c1_denom = (2.0 * vsate - vdse).max(1e-30);
        let c1 = ((vsate - vdse) / c1_denom).powi(2);
        let mut capgs = cf + (2.0 / 3.0) * cgc * (1.0 - c1);
        let c2 = (vsate / c1_denom).powi(2);
        let mut capgd = cf + (2.0 / 3.0) * cgc * (1.0 - c2);
        if inverse {
            std::mem::swap(&mut capgs, &mut capgd);
        }
        (
            if capgs.is_finite() {
                capgs.max(1e-18)
            } else {
                cf.max(1e-18)
            },
            if capgd.is_finite() {
                capgd.max(1e-18)
            } else {
                cf.max(1e-18)
            },
        )
    }

    /// Calculate HFET1-compatible channel current and Jacobian.
    ///
    /// Equations are ported from ngspice HFET1 (`hfetload.c` / `hfettemp.c`)
    /// for DC small-signal terms (`Ids`, `gm`, `gds`).
    pub(super) fn calculate_hfet1(
        &self,
        vgs: Value,
        vds: Value,
        temp: Value,
    ) -> (Value, Value, Value) {
        let (ids, gm, gds, _) = self.calculate_hfet1_core(vgs, vds, temp);
        (ids, gm, gds)
    }

    /// HFET1 GATEMOD=1 channel + gate evaluation; see
    /// [`Jfet::calculate_hfet1_core`].
    pub(super) fn calculate_hfet1_gatemod(
        &self,
        vgs: Value,
        vds: Value,
        temp: Value,
    ) -> (Value, Value, Value, Option<Hfet1GateEval>) {
        self.calculate_hfet1_core(vgs, vds, temp)
    }

    /// Current and charge use the same HFET temperature corrections. Both
    /// levels scale lambda, mobility and threshold. Only HFET2 has KNMAX.
    pub(super) fn hfet_channel_terms(&self, temp_k: Value) -> (Value, Value, Value, Value) {
        let p = &self.params;
        let delta = temp_k - p.tnom.max(1.0);
        let nmax = if p.hfet_level == 6 {
            p.hfet_nmax - p.hfet_knmax * delta
        } else {
            p.hfet_nmax
        };
        (
            p.lambda + p.hfet_klambda * delta,
            (p.hfet_mu - p.hfet_kmu * delta).max(1e-12),
            nmax.max(1e-12),
            self.jfet_type.polarity() * p.vto - p.hfet_kvto * delta,
        )
    }

    /// HFET mobile sheet density and its slope with respect to gate overdrive.
    /// The optional second density participates in both current and charge.
    pub(super) fn hfet_sheet_density(
        &self,
        vgt: Value,
        vto: Value,
        vt: Value,
        n0: Value,
        etavth: Value,
    ) -> (Value, Value) {
        let p = &self.params;
        let b = Self::exp_limited(vgt / etavth);
        let nsn = 2.0 * n0 * (1.0 + 0.5 * b).ln();
        let slope = n0 / etavth / (1.0 / b + 0.5);
        if !(p.hfet_eta2.is_finite()
            && p.hfet_eta2 > 0.0
            && p.hfet_d2.is_finite()
            && p.hfet_d2 > 0.0)
        {
            return (nsn, slope);
        }
        let eta2 = p.hfet_eta2.max(1e-12);
        let eta2_vt = (eta2 * vt).max(1e-30);
        let n02 = p.hfet_epsi.max(1e-30) * eta2 * vt
            / (2.0 * self.physical_constants.electron_charge * p.hfet_d2.max(1e-12));
        // ngspice HFET1 sets the default VT2 after folding VTO's polarity.
        // HFET2 uses the original card value instead.
        let vt2 = if p.hfet_vt2.is_finite() {
            p.hfet_vt2
        } else if p.hfet_level == 6 {
            p.vto
        } else {
            self.jfet_type.polarity() * p.vto
        };
        let nsc = n02 * Self::exp_limited((vgt + vto - vt2) / eta2_vt);
        let sum = (nsn + nsc).max(1e-30);
        (
            nsn * nsc / sum,
            nsc * (nsc * slope + nsn * nsn / eta2_vt) / (sum * sum),
        )
    }

    /// HFET1 channel evaluation, optionally with the GATEMOD=1 thermal
    /// gate model (hfetload.c hfeta, `gatemod != 0` sections). The gate
    /// branch values are returned in the internal (polarity-folded)
    /// frame, like `hfet_gate_branch`; with GATEMOD=1 the A1/A2
    /// correction currents are already folded into the channel terms.
    pub(super) fn calculate_hfet1_core(
        &self,
        vgs: Value,
        vds: Value,
        temp: Value,
    ) -> (Value, Value, Value, Option<Hfet1GateEval>) {
        let q_electron = self.physical_constants.electron_charge;
        let pol = self.jfet_type.polarity();
        let p = &self.params;

        let vgs_int = pol * vgs;
        let mut vds_int = pol * vds;
        let mut inverse = false;
        if vds_int < 0.0 {
            // ngspice HFET level-5 evaluates reverse Vds by flipping channel
            // current sign while keeping the controlling gate branch on Vgs.
            vds_int = -vds_int;
            inverse = true;
        }

        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            p.tnom.max(1.0)
        };
        let vt = self.thermal_voltage(temp_k).max(1e-6);
        let eta = p.eta.abs().max(1e-9);
        let etavth = (eta * vt).max(1e-12);

        let (lambda, mu, nmax, vto) = self.hfet_channel_terms(temp_k);
        let vs = p.hfet_vs.max(1e-12);
        let l = self.length.max(1e-12);
        let w = self.width.max(1e-12);
        let di = p.hfet_di.max(1e-12);
        let deltad = p.hfet_deltad.max(0.0);
        let gamma = p.hfet_gamma.max(1e-9);
        let m = p.hfet_m.max(1e-9);
        let sigma0 = p.sigma0.max(0.0);
        let vsigma = p.hfet_vsigma.max(1e-12);
        let vsigmat = p.hfet_vsigmat;
        let rsi = p.hfet_rsi.max(0.0);
        let rdi = p.hfet_rdi.max(0.0);
        let rt = rsi + rdi;

        let n0 = p.hfet_epsi.max(1e-30) * eta * vt / (2.0 * q_electron * (di + deltad).max(1e-30));
        let gchi0 = q_electron * w * mu / l;
        let imax = (q_electron * nmax * vs * w).max(1e-30);
        let vl = (vs / mu * l).max(1e-30);

        let vgt0 = vgs_int - vto;
        let s = ((vgt0 - vsigmat) / vsigma).clamp(-80.0, 80.0).exp();
        let sigma = sigma0 / (1.0 + s);
        let vgt = vgt0 + sigma * vds_int;
        let u = 0.5 * vgt / vt - 1.0;
        let delta = p.hfet_delta.max(1e-9);
        let t = (delta * delta + u * u).sqrt();
        let vgte = vt * (2.0 + u + t);
        let (nsm, delnsmvgt) = self.hfet_sheet_density(vgt, vto, vt, n0, etavth);
        if !nsm.is_finite() || nsm < 1e-38 {
            return (0.0, 0.0, 0.0, None);
        }

        let c = (nsm / nmax).max(0.0).powf(gamma);
        let q = (1.0 + c).powf(1.0 / gamma);
        let ns = nsm / q;
        let gchi = gchi0 * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return (0.0, 0.0, 0.0, None);
        }

        let gchim = gchi0 * nsm;
        let h = (1.0 + 2.0 * gchim * rsi + vgte * vgte / (vl * vl)).sqrt();
        let p_denom = 1.0 + gchim * rsi + h;
        if !p_denom.is_finite() || p_denom <= 0.0 {
            return (0.0, 0.0, 0.0, None);
        }

        let isatm = gchim * vgte / p_denom;
        let g = (isatm / imax).max(0.0).powf(gamma);
        let isat = isatm / (1.0 + g).powf(1.0 / gamma);
        if !isat.is_finite() {
            return (0.0, 0.0, 0.0, None);
        }

        let vsate = (isat / gch).abs().max(1e-30);
        let d = (vds_int / vsate).max(0.0).powf(m);
        let e = (1.0 + d).powf(1.0 / m);
        let delidgch = vds_int * (1.0 + lambda * vds_int) / e;
        let ids_fwd = gch * delidgch;

        let delidvsate = ids_fwd * d / (vsate * (1.0 + d));
        let dmd = if vds_int <= 0.0 {
            0.0
        } else {
            (vds_int / vsate).powf(m - 1.0)
        };
        let delidvds =
            gch * (1.0 + 2.0 * lambda * vds_int) / e - ids_fwd * dmd / (vsate * (1.0 + d));

        let a = 1.0 + gchi * rt;
        let delgchgchi = 1.0 / (a * a);
        let delgchins = gchi0;
        let delnsnsm = ns / nsm * (1.0 - c / (1.0 + c));
        let delvgtevgt = 0.5 * (1.0 + u / t.max(1e-30));
        let delvsateisat = 1.0 / gch;
        let delisatisatm = isat / isatm.max(1e-30) * (1.0 - g / (1.0 + g));
        let delisatmvgte =
            gchim * (p_denom - vgte * vgte / (vl * vl * h.max(1e-30))) / (p_denom * p_denom);
        let delvsategch = -vsate / gch;
        let delisatmgchim =
            vgte * (p_denom - gchim * rsi * (1.0 + 1.0 / h.max(1e-30))) / (p_denom * p_denom);
        let delvgtvgs = 1.0 - vds_int * sigma0 / vsigma * s / ((1.0 + s) * (1.0 + s));
        let p_chain = delgchgchi * delgchins * delnsnsm * delnsmvgt;
        let delvsatevgt = delvsateisat
            * delisatisatm
            * (delisatmvgte * delvgtevgt + delisatmgchim * gchi0 * delnsmvgt)
            + delvsategch * p_chain;
        let g_total = delidgch * p_chain + delidvsate * delvsatevgt;
        let mut ids_fwd = ids_fwd;
        let mut gm_fwd = g_total * delvgtvgs;
        let mut gds_fwd = delidvds + g_total * sigma;

        // GATEMOD=1: thermally self-consistent gate model
        // (hfetload.c hfeta, gatemod != 0 sections), evaluated at the
        // internal forward bias like the C reference.
        let gate = if self.params.hfet_gatemod {
            let astar = p.mesa_astar.max(0.0);
            let iso = astar * w * l / 2.0;
            let phib = p.hfet_phib.max(0.0);
            let k_boltzmann = self.physical_constants.boltzmann;
            let temp_dev = temp_k;
            let csat = iso * temp_dev * temp_dev * (-phib / (k_boltzmann * temp_dev)).exp();
            let gmin = self.junction_gmin.max(0.0);

            // Gate-drain branch with channel-temperature feedback.
            let ck1 = p.hfet_ck1;
            let ck2 = p.hfet_ck2;
            let cm1 = p.hfet_cm1;
            let cm2 = p.hfet_cm2;
            let mt1 = p.hfet_mt1.max(1e-9);
            let mt2 = p.hfet_mt2.max(1e-9);
            let talpha = p.hfet_talpha;
            let m2d = p.hfet_m2d.max(1e-12);
            let m2s = p.hfet_m2s.max(1e-12);
            let koverq = k_boltzmann / self.physical_constants.electron_charge;

            let vkneet = (ck1 * vsate + ck2).max(1e-30);
            let vmax_t = (cm1 * vsate + cm2).max(1e-30);
            let a = (vds_int / vmax_t).max(0.0).powf(mt2);
            let b_fold = (1.0 + a).powf(1.0 / mt2);
            let vdse_t = vds_int / b_fold;
            let c_knee = (vdse_t / vkneet).max(0.0).powf(mt1);
            let d_knee = (1.0 + c_knee).powf(1.0 / mt1);
            let td = temp_dev + talpha * vdse_t * vdse_t / d_knee;
            let e_th = koverq * td * m2d;
            let p_th = phib / (k_boltzmann * td);
            let f_th = (-p_th).exp();
            let q_th = (vgs_int - vdse_t) / e_th;
            let g_th = q_th.clamp(-700.0, 700.0).exp();
            let h_th = iso * td * td * f_th * g_th;
            let cgd = h_th - csat;

            let delcgdvgs = h_th / e_th;
            let delcgdtd = h_th * (p_th - q_th + 2.0) / td;
            let deltdvdse = talpha * vdse_t * (2.0 - c_knee / (1.0 + c_knee)) / d_knee;
            let deltdvkneet = (td - temp_dev) * c_knee / ((1.0 + c_knee) * vkneet);
            let delvdsevmax = vdse_t * a / ((1.0 + a) * vmax_t);
            let delvdsevds = (1.0 - a / (1.0 + a)) / b_fold;
            let chain_g = delvsatevgt * delvgtvgs;
            let dvdsevgs = delvdsevmax * cm1 * chain_g;
            let dtdvgs = deltdvdse * dvdsevgs + deltdvkneet * ck1 * chain_g;
            // The exponential contains Vgs - Vdse. hfetload.c omits the
            // Vdse dependence in the direct (constant temperature) term.
            let slope = if self.ngspice_hfet {
                1.0
            } else {
                1.0 - dvdsevgs
            };
            let gmg = delcgdvgs * slope + delcgdtd * dtdvgs;
            let chain_d = delvsatevgt * sigma;
            let dvdsevds_t = delvdsevds + delvdsevmax * cm1 * chain_d;
            let dtdvds = deltdvdse * dvdsevds_t + deltdvkneet * ck1 * chain_d;
            let gmd = -delcgdvgs * dvdsevds_t + delcgdtd * dtdvds;

            // Gate-source Schottky branch.
            let vtn = (vt * m2s).max(1e-30);
            let (cgs_g, ggs_g) = if vgs_int <= -5.0 * vt {
                let ggs_g = -csat / vgs_int + gmin;
                // Reverse saturation contributes a constant current.
                (
                    ggs_g * vgs_int,
                    if self.ngspice_hfet { ggs_g } else { gmin },
                )
            } else {
                let evgs = (vgs_int / vtn).clamp(-700.0, 700.0).exp();
                (
                    csat * (evgs - 1.0) + gmin * vgs_int,
                    csat * evgs / vtn + gmin,
                )
            };

            // A1/A2 correction currents folded into the channel.
            let a1 = p.hfet_a1;
            let a2 = p.hfet_a2;
            if a1 != 0.0 || a2 != 0.0 {
                let mv1 = p.hfet_mv1.max(1e-9);
                let cm3 = p.hfet_cm3;
                let vmax_c = (cm3 * vsate).max(1e-30);
                let a_c = (vds_int / vmax_c).max(0.0).powf(mv1);
                let b_c = (1.0 + a_c).powf(1.0 / mv1);
                let vdse_c = vds_int / b_c;
                let delvdsevmax_c = vdse_c * a_c / ((1.0 + a_c) * vmax_c);
                let delvdsevds_c = (1.0 - a_c / (1.0 + a_c)) / b_c;
                let dvdsevgs_c = delvdsevmax_c * cm3 * delvsatevgt * delvgtvgs;
                let dvdsevds_c = delvdsevds_c + delvdsevmax_c * cm3 * delvsatevgt * sigma;
                let c_corr = vgte * vdse_c;
                let d_corr = 1.0 + a2 * c_corr;
                let e_corr = vdse_c * delvgtevgt;
                let f_corr = a2 * cgd;
                ids_fwd += a1 * (d_corr * cgd - cgs_g);
                gds_fwd += a1 * (d_corr * gmd + f_corr * (vgte * dvdsevds_c + e_corr * sigma));
                gm_fwd +=
                    a1 * (d_corr * gmg + f_corr * (vgte * dvdsevgs_c + e_corr * delvgtvgs) - ggs_g);
            }

            // Apply M after the nonlinear gate and channel corrections.
            Some(Hfet1GateEval {
                cgs: self.m * cgs_g,
                ggs: self.m * ggs_g,
                cgd: self.m * cgd,
                gmg: self.m * gmg,
                gmd: self.m
                    * if inverse && !self.ngspice_hfet {
                        -gmd
                    } else {
                        gmd
                    },
            })
        } else {
            None
        };

        let (mut ids, mut gm, mut gds) = if inverse {
            // Ids = -I(Vgs, -Vds), so gm changes sign and gds does not.
            (
                -ids_fwd,
                if self.ngspice_hfet { gm_fwd } else { -gm_fwd },
                gds_fwd,
            )
        } else {
            (ids_fwd, gm_fwd, gds_fwd)
        };

        if !ids.is_finite() {
            ids = 0.0;
        }
        if !gm.is_finite() {
            gm = 0.0;
        }
        if !gds.is_finite() {
            gds = 0.0;
        }

        (self.m * pol * ids, self.m * gm, self.m * gds, gate)
    }

    /// Calculate drain current and conductances
    ///
    /// Returns (Ids, gm, gds) where:
    /// - Ids: drain-source current
    /// - gm: transconductance dIds/dVgs
    /// - gds: output conductance dIds/dVds
    pub fn calculate(&self, vgs: Value, vds: Value, temp: Value) -> (Value, Value, Value) {
        let (temp_common, ts, td) = self.resolved_temperatures(temp);
        match self.params.channel_model {
            JfetChannelModel::ShichmanHodges => {
                self.calculate_shichman_hodges(vgs, vds, temp_common)
            }
            JfetChannelModel::XyceSydney => {
                self.calculate_xyce_sydney_level1(vgs, vds, temp_common)
            }
            // The level-2 operating-point paths take the ambient temperature.
            JfetChannelModel::XyceModifiedShockley => {
                let vgd = vgs - vds;
                let terms = self.xyce_jfet2_operating_terms(vgs, vds, vgd, temp);
                (terms.ids, terms.gm, terms.gds)
            }
            JfetChannelModel::ParkerSkellern => {
                let vgd = vgs - vds;
                let terms = self.jfet2_operating_terms(vgs, vds, vgd, temp);
                (terms.ids, terms.gm, terms.gds)
            }
            JfetChannelModel::LegacyMesfet => self.calculate_legacy_mesfet(vgs, vds),
            JfetChannelModel::Hfet1 => match self.params.hfet_level {
                2..=4 => self.calculate_mesa_level(vgs, vds, (ts, td), false, None),
                _ => self.calculate_hfet1(vgs, vds, temp_common),
            },
        }
    }
}

#[cfg(test)]
mod hfet1_tests {
    use super::*;

    #[test]
    fn hfet1_linear_region_current_matches_ngspice46() {
        // Oracle: ngspice-46 .op on `nmf(level=5 gatemod=0 vto=0.1)`,
        // z1 l=1u w=20u, vgs=0.4, vds=0.05 -> vd#branch = -2.68269e-4.
        let mut jfet = Jfet::njf("z1", 1, 2, 3).enable_hfet_model();
        jfet.params.vto = 0.1;
        let (ids, gm, gds) = jfet.calculate(0.4, 0.05, 300.15);
        assert!(
            (ids - 2.68269e-4).abs() <= 2.68269e-4 * 1.0e-3,
            "ids={ids:e} expected 2.68269e-4 (gm={gm:e} gds={gds:e})"
        );
    }

    #[test]
    fn hfet1_schottky_conductance_tracks_the_gate_leakage_approximation() {
        let mut jfet = Jfet::njf("z1", 1, 2, 3).enable_hfet_model();
        jfet.width = 20e-6;
        jfet.params.hfet_ggr = 0.0;
        for resistance in [0.0, 90.0] {
            jfet.params.hfet_rgs = resistance;
            let branch = |v| jfet.gate_junctions(v, 0.0, 300.15);
            for v in [0.0, 0.3, 0.45, 0.6] {
                let slope = (branch(v + 1e-6).0 - branch(v - 1e-6).0) / 2e-6;
                let g = branch(v).2;
                assert!(
                    (g - slope).abs() < 1e-15 + 1e-6 * slope.abs(),
                    "RGS={resistance} V={v}: {g} vs {slope}"
                );
            }
            for v in [-50.0, -0.342, -0.341, 50.0] {
                let (i, _, g, _) = branch(v);
                assert!(i.is_finite() && g.is_finite());
            }
        }
    }

    #[test]
    fn hfet1_gatemod_internals_match_the_gdb_oracle() {
        // gdb on the ngspice debug build, break hfetload.c:736 running the
        // gatemod=1 pin deck (20u/1u, vto=0.1, a1=0.1, a2=0.01): at the
        // iterate vgs=0.6, vds=0.8 the reference computes
        // csat=1.4497771298665816e-10 (= ISO*T^2*exp(-PHIB/kT), ISO=4e-7),
        // cgd=1.2943481726683374e-7, gmg=1.8446754447778568e-6,
        // gmd=2.4718887023647735e-8 (all pre-correction).
        let mut jfet = Jfet::njf("z1", 1, 2, 3).enable_hfet_model();
        jfet.set_ngspice_hfet_compatibility(true);
        jfet.params.vto = 0.1;
        jfet.params.hfet_gatemod = true;
        jfet.params.hfet_a1 = 0.1;
        jfet.params.hfet_a2 = 0.01;

        let (_, _, _, gate) = jfet.calculate_hfet1_gatemod(0.6, 0.8, 300.15);
        let gate = gate.expect("gatemod evaluation present");

        let assert_close = |actual: Value, expected: Value, what: &str| {
            assert!(
                (actual - expected).abs() <= expected.abs() * 1.0e-5,
                "{what}: actual={actual:e} expected={expected:e}"
            );
        };
        assert_close(gate.cgd, 1.2943481726683374e-7, "cgd");
        assert_close(gate.gmg, 1.8446754447778568e-6, "gmg");
        assert_close(gate.gmd, 2.4718887023647735e-8, "gmd");
    }

    #[test]
    fn hfet1_operating_terms_match_the_raw_channel_current() {
        // Same oracle point through the full stamping wrapper: the channel
        // term must agree with calculate(); the engine-level 399uA on this
        // deck has to come from somewhere downstream.
        let mut jfet = Jfet::njf("z1", 1, 2, 3).enable_hfet_model();
        jfet.params.vto = 0.1;
        let (ids, _gm, _gds, igs, igd, _ggs, _ggd, vds_linear, _gmg, _gmd) =
            jfet.compute_operating_terms(0.4, 0.05, 0.35);
        assert!(
            (ids - 2.68269e-4).abs() <= 2.68269e-4 * 1.0e-3,
            "ids={ids:e} expected 2.68269e-4 (igs={igs:e} igd={igd:e} vds_linear={vds_linear})"
        );
        assert_eq!(vds_linear, 0.05);
    }
}
