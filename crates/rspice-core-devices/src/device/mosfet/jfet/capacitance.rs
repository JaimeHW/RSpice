//! JFET charge, capacitance, noise, and small-signal AC helpers.

use super::*;

impl Jfet {
    pub(super) fn mesa_level3_capacitances_mode(
        &self,
        vgs: Value,
        vgd: Value,
        temp: Value,
        force_inverse: bool,
    ) -> (Value, Value) {
        let q_electron = self.physical_constants.electron_charge;
        const EPSILONGAAS: Value = 12.244 * 8.85418e-12;

        let pol = self.jfet_type.polarity();
        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            p.tnom.max(1.0)
        };
        let vt = self.thermal_voltage(temp_k).max(1e-12);
        let eta = p.eta.abs().max(1e-12);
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

        let vto = pol * p.vto;
        let vgt0 = vgsch - vto;
        let sigma = p.sigma0.max(0.0)
            / (1.0 + Self::exp_limited((vgt0 - p.hfet_vsigmat) / p.hfet_vsigma.max(1e-12)));
        let vgt = vgt0 + sigma * vds_int;
        let t = vgt / vt - 1.0;
        let q_term = (p.hfet_delta.max(1e-9).powi(2) + t * t).sqrt();
        let vgte = 0.5 * vt * (2.0 + t + q_term);
        let a = 2.0 * p.beta.max(1e-30) * vgte;

        let du = p.mesa_du.max(1e-12);
        let th = p.mesa_th.max(1e-12);
        let ndelta = p.mesa_ndelta.max(1e-30);
        let ndu = p.mesa_ndu.max(1e-30);
        let vpou = q_electron * ndu * du * du / (2.0 * EPSILONGAAS);
        let vpod = q_electron * ndelta * th * (2.0 * du + th) / (2.0 * EPSILONGAAS);
        let vpo = vpou + vpod;

        let (nsa, ca) = if vgt > vpod {
            if vgte > vpo {
                (ndelta * th + ndu * du, EPSILONGAAS / du)
            } else {
                let r = ((vpo - vgte) / vpou.max(1e-30)).max(0.0).sqrt().max(1e-30);
                (ndelta * th + ndu * du * (1.0 - r), EPSILONGAAS / (du * r))
            }
        } else if vpod - vgte < 0.0 {
            (ndelta * th * (1.0 - du / th), EPSILONGAAS / du)
        } else {
            let r = (1.0 + ndu / ndelta * (vpod - vgte) / vpou.max(1e-30))
                .max(0.0)
                .sqrt()
                .max(1e-30);
            (
                ndelta * th * (1.0 - du / th * (r - 1.0)),
                EPSILONGAAS / (du * r),
            )
        };

        let b = Self::exp_limited(vgt / etavth);
        let cb = EPSILONGAAS / (du + th).max(1e-30) * b;
        let nsb0 = (EPSILONGAAS * eta * vt / (q_electron * (du + th).max(1e-30))).max(1e-30);
        let nsb = nsb0 * b;
        let ns = if (nsa + nsb).abs() > 1e-30 {
            nsa * nsb / (nsa + nsb)
        } else {
            0.0
        };

        let cf = 0.5 * EPSILONGAAS * w;
        if !ns.is_finite()
            || ns < 1e-38
            || !ca.is_finite()
            || !cb.is_finite()
            || ca <= 0.0
            || cb <= 0.0
        {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let rt = p.hfet_rsi.max(0.0) + p.hfet_rdi.max(0.0);
        let gchi0 = q_electron * w * p.hfet_mu.max(1e-12) / l;
        let gchi = gchi0 * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let f = (1.0 + 2.0 * a * p.hfet_rsi.max(0.0)).sqrt();
        let d_term = 1.0 + a * p.hfet_rsi.max(0.0) + f;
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
        let vdse = vds_int
            * (1.0 + (vds_int / vsate).max(0.0).powf(p.hfet_mc.max(1e-9)))
                .powf(-1.0 / p.hfet_mc.max(1e-9));
        let cgc = w * l * ca * cb / (ca + cb).max(1e-30);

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

    pub(super) fn mesa_level4_capacitances_mode(
        &self,
        vgs: Value,
        vgd: Value,
        temp: Value,
        force_inverse: bool,
    ) -> (Value, Value) {
        let q_electron = self.physical_constants.electron_charge;

        let pol = self.jfet_type.polarity();
        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            p.tnom.max(1.0)
        };
        let vt = self.thermal_voltage(temp_k).max(1e-12);
        let eta = p.eta.abs().max(1e-12);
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

        let vto = pol * p.vto;
        let vgt0 = vgsch - vto;
        let sigma = p.sigma0.max(0.0)
            / (1.0 + Self::exp_limited((vgt0 - p.hfet_vsigmat) / p.hfet_vsigma.max(1e-12)));
        let vgt = vgt0 + sigma * vds_int;
        let u = 0.5 * vgt / vt - 1.0;
        let t = (p.hfet_delta.max(1e-9).powi(2) + u * u).sqrt();
        let vgte = vt * (2.0 + u + t);
        let b = Self::exp_limited(vgt / etavth);

        let epsi = p.hfet_epsi.max(1e-30);
        let d0 = p.hfet_di.max(1e-12);
        let n0 = (epsi * eta * vt / (2.0 * q_electron * d0)).max(1e-30);
        let nsm = 2.0 * n0 * (1.0 + 0.5 * b).ln();
        let cf = 0.5 * epsi * w;
        if !nsm.is_finite() || nsm < 1e-38 {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let gamma = p.hfet_gamma.max(1e-9);
        let comp = (nsm / p.hfet_nmax.max(1e-30)).max(0.0).powf(gamma);
        let ns = nsm / (1.0 + comp).powf(1.0 / gamma);
        let mu = p.hfet_mu.max(1e-12);
        let gchi0 = q_electron * w * mu / l;
        let gchi = gchi0 * ns;
        let rt = p.hfet_rsi.max(0.0) + p.hfet_rdi.max(0.0);
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let gchim = gchi0 * nsm;
        let vl = (p.hfet_vs.max(1e-12) / mu * l).max(1e-30);
        let h = (1.0 + 2.0 * gchim * p.hfet_rsi.max(0.0) + vgte * vgte / (vl * vl)).sqrt();
        let p_denom = 1.0 + gchim * p.hfet_rsi.max(0.0) + h;
        let isatm = gchim * vgte / p_denom.max(1e-30);
        let imax = (q_electron * p.hfet_nmax.max(1e-12) * p.hfet_vs.max(1e-12) * w).max(1e-30);
        let g = (isatm / imax).max(0.0).powf(gamma);
        let isat = isatm / (1.0 + g).powf(1.0 / gamma);
        let vsate = (isat / gch).abs().max(1e-30);
        let vdse = vds_int
            * (1.0 + (vds_int / vsate).max(0.0).powf(p.hfet_mc.max(1e-9)))
                .powf(-1.0 / p.hfet_mc.max(1e-9));

        let cas = p.mesa_cas.max(1e-12);
        let cbs = p.mesa_cbs.max(1e-12);
        let cgcm_denom = d0 / (cas * epsi).max(1e-30)
            + etavth / (cbs * q_electron * n0).max(1e-30) * Self::exp_limited(-vgt / etavth);
        let cgcm = 1.0 / cgcm_denom.max(1e-30);
        let cgc = w * l * cgcm / (1.0 + comp).powf(1.0 + 1.0 / gamma);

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

    /// Calculate gate junction current (reverse-biased diodes)
    ///
    /// Returns (Igs, Igd) - gate-source and gate-drain junction currents
    pub fn gate_current(&self, vgs: Value, vgd: Value, temp: Value) -> (Value, Value) {
        let (igs, igd, _, _) = self.gate_junctions(vgs, vgd, temp);
        (igs, igd)
    }

    /// The gate-source and gate-drain currents whose shot noise the gate
    /// junctions carry: [`Self::gate_current`] without the GMIN shunt the
    /// solver lays across each junction. That shunt is a convergence aid, not
    /// a barrier carriers cross, so its current carries no shot noise; on a
    /// reverse-biased gate it is typically far larger than the junction's own
    /// leakage, and counting it would overstate the gate's current noise by
    /// the same factor.
    #[doc(hidden)]
    pub fn gate_shot_noise_currents(&self, vgs: Value, vgd: Value, temp: Value) -> (Value, Value) {
        if self.junction_gmin == 0.0 {
            return self.gate_current(vgs, vgd, temp);
        }
        let mut junctions = self.clone();
        junctions.set_junction_gmin(0.0);
        junctions.gate_current(vgs, vgd, temp)
    }

    /// Thermal-noise temperature offset in kelvin. An explicit instance TEMP
    /// is an absolute temperature and therefore outranks DTEMP; without TEMP,
    /// DTEMP offsets the analysis temperature. TNOM affects parameter scaling,
    /// not the physical source temperature.
    pub fn noise_temperature_offset(&self, _analysis_temp_k: Value, _tnom_c: Value) -> Value {
        if self.instance_temp.is_some() {
            0.0
        } else {
            self.instance_dtemp
        }
    }

    /// Return the flicker-noise coefficients `(KF, AF, EF)`.
    ///
    /// jfetnoi.c uses `m·KF·max(|cd|, 1e-38)^AF / f` without geometry
    /// normalization. The collector validates authored controls and applies M.
    /// EF is the native frequency-law extension; KF=0 disables the source.
    pub fn flicker_noise_coefficients(&self) -> Option<(Value, Value, Value)> {
        if self.params.kf == 0.0 {
            return None;
        }

        Some((self.params.kf, self.params.af, self.params.ef))
    }

    /// Calculate gate junction currents and conductances.
    ///
    /// Returned currents are defined in external terminal orientation:
    /// - `igs`: current from gate to source
    /// - `igd`: current from gate to drain
    pub(super) fn gate_junctions(
        &self,
        vgs: Value,
        vgd: Value,
        temp: Value,
    ) -> (Value, Value, Value, Value) {
        let (temp_common, temp_source, temp_drain) = self.resolved_temperatures(temp);
        let pol = self.jfet_type.polarity();
        let vgs_int = pol * vgs;
        let vgd_int = pol * vgd;

        if matches!(self.params.channel_model, JfetChannelModel::ParkerSkellern) {
            return self.jfet2_gate_junctions(vgs, vgd, temp_common);
        }
        if matches!(
            self.params.channel_model,
            JfetChannelModel::XyceModifiedShockley
        ) {
            return self.xyce_jfet2_gate_junctions(vgs, vgd, temp_common);
        }
        if matches!(self.params.channel_model, JfetChannelModel::XyceSydney) {
            let terms = self.xyce_jfet1_temperature_terms_at(temp_common);
            let (igs_internal, ggs) = self.xyce_jfet1_junction_terms(vgs_int, terms);
            let (igd_internal, ggd) = self.xyce_jfet1_junction_terms(vgd_int, terms);
            return (pol * igs_internal, pol * igd_internal, ggs, ggd);
        }

        if matches!(self.params.channel_model, JfetChannelModel::Hfet1) {
            // GATEMOD=1 gate currents are produced by the channel
            // evaluation (calculate_hfet1_core) and never reach this
            // diode/leakage path; see compute_operating_terms.
            let (igs_int, ggs, igd_int, ggd) = if self.params.hfet_level == 6 {
                let (igs_int, ggs) = self.hfet2_gate_branch(vgs_int, temp_source);
                let (igd_int, ggd) = self.hfet2_gate_branch(vgd_int, temp_drain);
                (igs_int, ggs, igd_int, ggd)
            } else if self.params.hfet_level >= 2 && self.params.hfet_level < 5 {
                let (igs_int, ggs) = self.mesa_gate_branch(vgs_int, temp_source);
                let (igd_int, ggd) = self.mesa_gate_branch(vgd_int, temp_drain);
                (igs_int, ggs, igd_int, ggd)
            } else {
                let (igs_int, ggs) = self.hfet_gate_branch(
                    vgs_int,
                    temp_source,
                    HfetGateDiodePair {
                        is1: self.params.hfet_js1s,
                        is2: self.params.hfet_js2s,
                        m1: self.params.hfet_m1s,
                        m2: self.params.hfet_m2s,
                    },
                    self.params.hfet_rgs,
                );
                let (igd_int, ggd) = self.hfet_gate_branch(
                    vgd_int,
                    temp_drain,
                    HfetGateDiodePair {
                        is1: self.params.hfet_js1d,
                        is2: self.params.hfet_js2d,
                        m1: self.params.hfet_m1d,
                        m2: self.params.hfet_m2d,
                    },
                    self.params.hfet_rgd,
                );
                (igs_int, ggs, igd_int, ggd)
            };
            return (pol * igs_int, pol * igd_int, ggs, ggd);
        }

        let mut igs = pol * self.junction_diode_current(vgs_int, temp_common);
        let mut igd = pol * self.junction_diode_current(vgd_int, temp_common);
        let mut ggs = self.junction_diode_conductance(vgs_int, temp_common);
        let mut ggd = self.junction_diode_conductance(vgd_int, temp_common);
        let leak = self.qspice_gate_gmin();
        if leak > 0.0 {
            if vgs_int >= vgd_int {
                igs += pol * leak * vgs_int;
                ggs += leak;
            } else {
                igd += pol * leak * vgd_int;
                ggd += leak;
            }
        }
        (igs, igd, ggs, ggd)
    }

    pub(super) fn hfet1_capacitances(&self, vgs: Value, vgd: Value, temp: Value) -> (Value, Value) {
        let q_electron = self.physical_constants.electron_charge;

        let pol = self.jfet_type.polarity();
        let p = &self.params;
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        let epsi = p.hfet_epsi.max(1e-30);
        let cf = if self.params.hfet_level == 6 {
            p.hfet_cf.max(0.0)
        } else {
            0.5 * epsi * w
        };

        let vgs_int = pol * vgs;
        let vgd_int = pol * vgd;
        let vgs_eff = vgs_int;
        let mut vds_int = vgs_int - vgd_int;
        let mut inverse = false;
        if vds_int < 0.0 {
            // Match ngspice HFET1 load path: evaluate with |Vds| while keeping
            // channel control on Vgs, then swap terminal caps in inverse mode.
            vds_int = -vds_int;
            inverse = true;
        }

        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            p.tnom.max(1.0)
        };
        let vt = self.thermal_voltage(temp_k).max(1e-12);
        let eta = p.eta.abs().max(1e-9);
        let etavth = (eta * vt).max(1e-12);

        let tdiff = temp_k - p.tnom.max(1.0);
        let use_hfet2_temp = p.hfet_level == 6;
        let mu = if use_hfet2_temp {
            p.hfet_mu - p.hfet_kmu * tdiff
        } else {
            p.hfet_mu
        }
        .max(1e-12);
        let vs = p.hfet_vs.max(1e-12);
        let di = p.hfet_di.max(1e-12);
        let deltad = p.hfet_deltad.max(0.0);
        let nmax = if use_hfet2_temp {
            p.hfet_nmax - p.hfet_knmax * tdiff
        } else {
            p.hfet_nmax
        }
        .max(1e-12);
        let nominal_nmax = p.hfet_nmax.max(1e-12);
        let gamma = p.hfet_gamma.max(1e-9);
        let sigma0 = p.sigma0.max(0.0);
        let vsigma = p.hfet_vsigma.max(1e-12);
        let vsigmat = p.hfet_vsigmat;
        let rsi = p.hfet_rsi.max(0.0);
        let rdi = p.hfet_rdi.max(0.0);
        let rt = rsi + rdi;

        let nominal_vto = pol * p.vto;
        let vto = if use_hfet2_temp {
            nominal_vto - p.hfet_kvto * tdiff
        } else {
            nominal_vto
        };
        let n0 = epsi * eta * vt / (2.0 * q_electron * (di + deltad).max(1e-30));
        let gchi0 = q_electron * w * mu / l;
        let imax = (q_electron * nmax * vs * w).max(1e-30);
        let vl = (vs / mu * l).max(1e-30);

        let vgt0 = vgs_eff - vto;
        let s = ((vgt0 - vsigmat) / vsigma).clamp(-80.0, 80.0).exp();
        let sigma = sigma0 / (1.0 + s);
        let vgt = vgt0 + sigma * vds_int;
        let u = 0.5 * vgt / vt - 1.0;
        let t = (p.hfet_delta.max(1e-9).powi(2) + u * u).sqrt();
        let vgte = vt * (2.0 + u + t);
        let b = (vgt / etavth).clamp(-80.0, 80.0).exp();
        let nsn = 2.0 * n0 * (1.0 + 0.5 * b).ln();
        let eta2_d2_given = p.hfet_eta2.is_finite()
            && p.hfet_eta2 > 0.0
            && p.hfet_d2.is_finite()
            && p.hfet_d2 > 0.0;
        let nsm = if p.hfet_level == 6 && eta2_d2_given {
            let eta2 = p.hfet_eta2.max(1e-12);
            let d2 = p.hfet_d2.max(1e-12);
            let n02 = epsi * eta2 * vt / (2.0 * q_electron * d2);
            let vt2 = if p.hfet_vt2.is_finite() {
                p.hfet_vt2
            } else {
                p.vto
            };
            let nsc = n02
                * ((vgt + vto - vt2) / (eta2 * vt).max(1e-30))
                    .clamp(-80.0, 80.0)
                    .exp();
            nsn * nsc / (nsn + nsc).max(1e-30)
        } else {
            nsn
        };
        if !nsm.is_finite() || nsm < 1.0e-38 {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let c = (nsm / nmax).max(0.0).powf(gamma);
        let q = (1.0 + c).powf(1.0 / gamma);
        let ns = nsm / q;
        let gchi = gchi0 * ns;
        let gch = gchi / (1.0 + gchi * rt);
        if !gch.is_finite() || gch <= 0.0 {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let gchim = gchi0 * nsm;
        let h = (1.0 + 2.0 * gchim * rsi + vgte * vgte / (vl * vl)).sqrt();
        let p_denom = 1.0 + gchim * rsi + h;
        if !p_denom.is_finite() || p_denom <= 0.0 {
            return (cf.max(1e-18), cf.max(1e-18));
        }

        let isatm = gchim * vgte / p_denom;
        let g = (isatm / imax).max(0.0).powf(gamma);
        let isat = isatm / (1.0 + g).powf(1.0 / gamma);
        if !isat.is_finite() {
            return (cf.max(1e-18), cf.max(1e-18));
        }
        let vsate = (isat / gch).abs().max(1e-30);

        let delnsnsm = ns / nsm * (1.0 - c / (1.0 + c));
        let delnsnvgt = n0 / etavth / (1.0 / b + 0.5);
        let delnsmvgt = if p.hfet_level == 6 && eta2_d2_given {
            let eta2 = p.hfet_eta2.max(1e-12);
            let d2 = p.hfet_d2.max(1e-12);
            let n02 = epsi * eta2 * vt / (2.0 * q_electron * d2);
            let vt2 = if p.hfet_vt2.is_finite() {
                p.hfet_vt2
            } else {
                p.vto
            };
            let nsc = n02
                * ((vgt + vto - vt2) / (eta2 * vt).max(1e-30))
                    .clamp(-80.0, 80.0)
                    .exp();
            let denom = (nsc + nsn).max(1e-30);
            nsc * (nsc * delnsnvgt + nsn * nsn / (eta2 * vt).max(1e-30)) / (denom * denom)
        } else {
            delnsnvgt
        };
        let delvgtvgs = 1.0 - vds_int * sigma0 / vsigma * s / ((1.0 + s) * (1.0 + s));

        let eta1 = p.hfet_eta1.max(1e-9);
        let d1 = p.hfet_d1.max(1e-12);
        let temp_eta1 = (eta1 * vt).max(1e-18);
        let vt1 = if p.hfet_vt1.is_finite() {
            p.hfet_vt1
        } else {
            nominal_vto + q_electron * nominal_nmax * di / epsi
        };
        let cg1 = 1.0
            / (d1 / epsi + temp_eta1 * Self::exp_limited(-(vgs_eff - vt1) / temp_eta1)).max(1e-30);
        let mut cgc = w * l * (q_electron * delnsnsm * delnsmvgt * delvgtvgs + cg1);
        if !cgc.is_finite() || cgc < 0.0 {
            cgc = 0.0;
        }

        let mc = p.hfet_mc.max(1e-9);
        let vdse = vds_int * (1.0 + (vds_int / vsate).max(0.0).powf(mc)).powf(-1.0 / mc);
        let c1_denom = (2.0 * vsate - vdse).max(1e-30);
        let a_gs = ((vsate - vdse) / c1_denom).powi(2);
        let pcap = p.hfet_p + (1.0 - p.hfet_p) * Self::exp_limited(-vds_int / vsate);
        let mut capgs = cf + (4.0 / 3.0) * cgc * (1.0 - a_gs) / (1.0 + pcap);

        let a_gd = (vsate / c1_denom).powi(2);
        let mut capgd = cf + (4.0 / 3.0) * pcap * cgc * (1.0 - a_gd) / (1.0 + pcap);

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

    /// Transient capacitances for the active JFET/MESFET model.
    ///
    /// Inputs are external branch voltages (`vgs = Vg - Vs`, `vgd = Vg - Vd`).
    pub fn transient_capacitances(&self, vgs: Value, vgd: Value, temp: Value) -> (Value, Value) {
        let (temp_common, temp_source, _) = self.resolved_temperatures(temp);
        let (mut cgs, mut cgd) = match self.params.channel_model {
            JfetChannelModel::ShichmanHodges => {
                let charge = self.classic_gate_charge_state(vgs, vgd, temp);
                (charge.cgs, charge.cgd)
            }
            JfetChannelModel::LegacyMesfet => {
                let pol = self.jfet_type.polarity();
                self.capacitances(pol * vgs, pol * vgd)
            }
            JfetChannelModel::XyceSydney => {
                let charge = self.xyce_jfet1_charge_state(vgs, vgd, temp);
                (charge.cgs, charge.cgd)
            }
            JfetChannelModel::XyceModifiedShockley => {
                let charge = self.xyce_jfet2_charge_state(vgs, vgd, temp);
                (charge.cgs, charge.cgd)
            }
            JfetChannelModel::ParkerSkellern => self.jfet2_capacitances(vgs, vgd, temp),
            JfetChannelModel::Hfet1 => match self.params.hfet_level {
                2..=4 => {
                    let pol = self.jfet_type.polarity();
                    let vds_int = pol * (vgs - vgd);
                    let local_inverse = vds_int < 0.0;
                    let force_inverse = self.hfet_legacy_inverse_active && !local_inverse;
                    match self.params.hfet_level {
                        2 => {
                            self.mesa_level2_capacitances_mode(vgs, vgd, temp_source, force_inverse)
                        }
                        3 => {
                            self.mesa_level3_capacitances_mode(vgs, vgd, temp_source, force_inverse)
                        }
                        _ => {
                            self.mesa_level4_capacitances_mode(vgs, vgd, temp_source, force_inverse)
                        }
                    }
                }
                _ => self.hfet1_capacitances(vgs, vgd, temp_common),
            },
        };
        if self.hfet_legacy_inverse_active
            && matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && self.params.hfet_level >= 5
        {
            // ngspice HFET keeps a legacy inverse latch across instances and applies
            // one effective cap swap when that latch is active. Local inverse mode
            // (vds_int < 0) is already handled inside hfet*_capacitances(), so only
            // swap here for forward-oriented instances to avoid a double swap.
            let pol = self.jfet_type.polarity();
            let vds_int = pol * (vgs - vgd);
            let local_inverse = vds_int < 0.0;
            if !local_inverse {
                std::mem::swap(&mut cgs, &mut cgd);
            }
        }
        (cgs, cgd)
    }

    #[doc(hidden)]
    pub fn ac_capacitances(&self, vgs: Value, vgd: Value, temp: Value) -> (Value, Value, Value) {
        let cds = if matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && self.params.hfet_level >= 5
        {
            self.params.hfet_cds.max(0.0)
        } else {
            0.0
        };

        match self.params.channel_model {
            JfetChannelModel::ShichmanHodges => {
                let charge = self.classic_gate_charge_state(vgs, vgd, temp);
                (charge.cgs, charge.cgd, cds)
            }
            JfetChannelModel::LegacyMesfet => {
                let pol = self.jfet_type.polarity();
                let (cgs, cgd) = self.capacitances(pol * vgs, pol * vgd);
                (cgs, cgd, cds)
            }
            JfetChannelModel::XyceSydney => {
                let charge = self.xyce_jfet1_charge_state(vgs, vgd, temp);
                (charge.cgs, charge.cgd, cds)
            }
            JfetChannelModel::XyceModifiedShockley => {
                let charge = self.xyce_jfet2_charge_state(vgs, vgd, temp);
                (charge.cgs, charge.cgd, cds)
            }
            JfetChannelModel::ParkerSkellern => {
                let (cgs, cgd) = self.jfet2_capacitances(vgs, vgd, temp);
                (cgs, cgd, self.jfet2_drain_source_capacitance())
            }
            JfetChannelModel::Hfet1 => {
                let (cgs, cgd) = self.transient_capacitances(vgs, vgd, temp);
                (cgs, cgd, cds)
            }
        }
    }

    #[doc(hidden)]
    pub fn transient_drain_source_capacitance(&self) -> Value {
        if matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && self.params.hfet_level >= 5
        {
            self.params.hfet_cds.max(0.0)
        } else if matches!(self.params.channel_model, JfetChannelModel::ParkerSkellern) {
            self.jfet2_drain_source_capacitance()
        } else {
            0.0
        }
    }

    pub(super) fn ac_real_terms_at_frequency_with_terminals(
        &self,
        vgs: Value,
        vds: Value,
        vgd: Value,
        frequency_hz: Value,
        external_vd: Value,
        external_vs: Value,
    ) -> Result<(Value, Value, Value, Value), JfetAcError> {
        let (temp_common, temp_source, _) = self.resolved_temperatures(self.analysis_temperature());
        // GATEMOD=1's gmg/gmd are deliberately not part of the AC stamp:
        // ngspice's hfetacl.c omits them too (only ggd/ggs/gm/gds appear),
        // so dropping them here is reference-exact.
        let (ids_base, gm_base, gds_base, _, igd_base, ggs, ggd, _, _gmg, _gmd) =
            self.compute_operating_terms_with_terminals(vgs, vds, vgd, external_vd, external_vs);
        let (ggs, ggd) = self.without_qspice_gate_gmin(vgs, vgd, ggs, ggd);

        let (gm, gds) = match self.params.channel_model {
            JfetChannelModel::ShichmanHodges
            | JfetChannelModel::XyceSydney
            | JfetChannelModel::XyceModifiedShockley
            | JfetChannelModel::LegacyMesfet => (gm_base, gds_base),
            JfetChannelModel::ParkerSkellern => {
                let cd_base = ids_base - igd_base;
                let (gm, _, gds, _) = self.jfet2_ac_feedback_terms(
                    vgs,
                    vds,
                    cd_base,
                    frequency_hz,
                    gm_base,
                    gds_base,
                )?;
                (gm, gds)
            }
            JfetChannelModel::Hfet1 => match self.params.hfet_level {
                2..=4 => {
                    let force_inverse = self.hfet_legacy_inverse_active && vds >= 0.0;
                    if self.params.hfet_level == 2 && !force_inverse {
                        let pol = self.jfet_type.polarity();
                        let vto = pol * self.params.vto;
                        let vgs_int = pol * vgs;
                        let vds_int = pol * vds;
                        if vds_int >= 0.0 {
                            let lambda = self.mesa_ac_lambda(temp_source, Some(frequency_hz));
                            let (gm, gds) = self.mesa_level2_ac_conductances_forward(
                                vgs_int,
                                vds_int,
                                temp_source,
                                vto,
                                lambda,
                            );
                            (gm, gds)
                        } else {
                            let (_, gm, gds) = self.calculate_mesa_level_ac(
                                vgs,
                                vds,
                                temp_source,
                                self.params.hfet_level,
                                force_inverse,
                                frequency_hz,
                            );
                            (gm, gds)
                        }
                    } else {
                        let (_, gm, gds) = self.calculate_mesa_level_ac(
                            vgs,
                            vds,
                            temp_source,
                            self.params.hfet_level,
                            force_inverse,
                            frequency_hz,
                        );
                        (gm, gds)
                    }
                }
                5.. => (
                    gm_base,
                    gds_base * self.hfet_ac_gds_scale(temp_common, frequency_hz),
                ),
                _ => (gm_base, gds_base),
            },
        };

        for (quantity, value) in [
            ("AC transconductance", gm),
            ("AC output conductance", gds),
            ("AC gate-source conductance", ggs),
            ("AC gate-drain conductance", ggd),
        ] {
            if !value.is_finite() {
                return Err(JfetAcError::NonFiniteValue { quantity, value });
            }
        }
        Ok((gm, gds, ggs, ggd))
    }

    #[doc(hidden)]
    pub fn ac_imag_feedback_terms_at_frequency(
        &self,
        voltages: &[Value],
        frequency_hz: Value,
    ) -> Result<Option<(Value, Value)>, JfetAcError> {
        if !matches!(self.params.channel_model, JfetChannelModel::ParkerSkellern) {
            return Ok(None);
        }

        let vd = Self::node_voltage(voltages, self.drain);
        let vg = Self::node_voltage(voltages, self.gate);
        let vs = Self::node_voltage(voltages, self.source);
        let vgs = vg - vs;
        let vgd = vg - vd;
        let vds = vgs - vgd;
        let (ids_base, gm_base, gds_base, _, igd_base, _, _, _, _, _) =
            self.compute_operating_terms(vgs, vds, vgd);
        let cd_base = ids_base - igd_base;
        let (_, xgm, _, xgds) =
            self.jfet2_ac_feedback_terms(vgs, vds, cd_base, frequency_hz, gm_base, gds_base)?;
        Ok(Some((xgm, xgds)))
    }

    #[doc(hidden)]
    pub fn stamp_small_signal_ac(
        &self,
        voltages: &[Value],
        frequency_hz: Value,
        matrix: &mut impl MatrixStamper,
    ) -> Result<(), JfetAcError> {
        // AC is linearized at the accepted operating-point solution. Newton
        // limiter/bypass state may legitimately lag that solution by one
        // iteration and must not perturb the small-signal Jacobian.
        let vd = Self::node_voltage(voltages, self.drain);
        let vg = Self::node_voltage(voltages, self.gate);
        let vs = Self::node_voltage(voltages, self.source);
        let vgs = vg - vs;
        let vgd = vg - vd;
        let vds = vgs - vgd;
        let (external_vd, external_vs) = self.external_terminal_voltages(voltages);
        let (gm, gds, ggs, ggd) = self.ac_real_terms_at_frequency_with_terminals(
            vgs,
            vds,
            vgd,
            frequency_hz,
            external_vd,
            external_vs,
        )?;

        let nodes = [self.drain, self.gate, self.source];
        let jacobian = Self::terminal_jacobian(nodes, gm, gds, ggs, ggd, 0.0, 0.0);
        for (row, &node) in nodes.iter().enumerate() {
            for (column, &other) in nodes.iter().enumerate() {
                matrix.stamp(node, other, jacobian[row][column]);
            }
        }
        Ok(())
    }

    /// Electrical coordinates for the classic model's conservative charges.
    /// Tied terminals and explicitly absent junction capacitances carry no
    /// independent charge; other JFET-family models need their own adapters.
    #[doc(hidden)]
    pub fn classic_charge_storage_nodes(&self) -> [Option<(NodeId, NodeId)>; 2] {
        if self.params.channel_model != JfetChannelModel::ShichmanHodges
            || self.junction_scale() == 0.0
        {
            return [None; 2];
        }
        [
            (self.gate != self.source && self.params.cgs != 0.0)
                .then_some((self.gate, self.source)),
            (self.gate != self.drain && self.params.cgd != 0.0).then_some((self.gate, self.drain)),
        ]
    }

    /// Calculate nominal junction capacitances (without temperature mapping).
    ///
    /// Returns (Cgs, Cgd) for branch voltages in the channel polarity frame.
    pub fn capacitances(&self, vgs: Value, vgd: Value) -> (Value, Value) {
        (
            self.classic_junction_charge(vgs, self.params.cgs, self.params.pb)
                .1,
            self.classic_junction_charge(vgd, self.params.cgd, self.params.pb)
                .1,
        )
    }

    fn classic_junction_charge(
        &self,
        voltage: Value,
        capacitance: Value,
        potential: Value,
    ) -> (Value, Value) {
        crate::device::semiconductor::depletion_charge_and_capacitance(
            voltage,
            capacitance * self.junction_scale(),
            potential,
            self.params.m,
            self.params.fc,
        )
    }

    /// Conservative classic JFET charge in external terminal orientation.
    /// Trial, accepted history, LTE and AC all use this same Q(V), dQ/dV pair.
    pub(super) fn classic_gate_charge_state(
        &self,
        vgs: Value,
        vgd: Value,
        ambient: Value,
    ) -> Jfet2ChargeState {
        let (temperature, _, _) = self.resolved_temperatures(ambient);
        let (potential, cgs0, cgd0) =
            self.ngspice_junction_capacitance_at(temperature, self.params.tnom);
        let polarity = self.jfet_type.polarity();
        let (qgs, cgs) = self.classic_junction_charge(polarity * vgs, cgs0, potential);
        let (qgd, cgd) = self.classic_junction_charge(polarity * vgd, cgd0, potential);
        Jfet2ChargeState {
            qgs: polarity * qgs,
            qgd: polarity * qgd,
            cgs,
            cgd,
        }
    }

    /// Xyce LEVEL=1 analytic gate-junction charge and differential
    /// capacitance for one internal branch.
    #[inline]
    fn xyce_jfet1_junction_charge(
        voltage: Value,
        zero_bias_capacitance: Value,
        terms: XyceJfet1TemperatureTerms,
    ) -> (Value, Value) {
        if zero_bias_capacitance == 0.0 {
            return (0.0, 0.0);
        }

        if voltage < terms.depletion_transition_voltage {
            let root = (1.0 - voltage / terms.junction_potential).sqrt();
            // 2*PB*C0*(1 - root) as 2*C0*V/(1 + root): near zero bias root
            // rounds to one, and 1 - root would quantize the charge at about
            // PB*C0*EPSILON whatever the bias.
            let charge = 2.0 * zero_bias_capacitance * voltage / (1.0 + root);
            let capacitance = zero_bias_capacitance / root;
            (charge, capacitance)
        } else {
            let transition_voltage_squared =
                terms.depletion_transition_voltage * terms.depletion_transition_voltage;
            let charge = zero_bias_capacitance * terms.depletion_charge_at_transition
                + zero_bias_capacitance / terms.depletion_denominator
                    * (terms.depletion_linear_factor
                        * (voltage - terms.depletion_transition_voltage)
                        + (voltage * voltage - transition_voltage_squared)
                            / (4.0 * terms.junction_potential));
            let capacitance = zero_bias_capacitance / terms.depletion_denominator
                * (terms.depletion_linear_factor + voltage / (2.0 * terms.junction_potential));
            (charge, capacitance)
        }
    }

    /// Xyce LEVEL=1 analytic gate charge in external terminal orientation.
    pub(crate) fn xyce_jfet1_charge_state(
        &self,
        vgs: Value,
        vgd: Value,
        ambient_temperature: Value,
    ) -> Jfet2ChargeState {
        let polarity = self.jfet_type.polarity();
        let terms = self.xyce_jfet1_temperature_terms(ambient_temperature);
        let (qgs_internal, cgs) =
            Self::xyce_jfet1_junction_charge(polarity * vgs, terms.gate_source_capacitance, terms);
        let (qgd_internal, cgd) =
            Self::xyce_jfet1_junction_charge(polarity * vgd, terms.gate_drain_capacitance, terms);
        Jfet2ChargeState {
            qgs: polarity * qgs_internal,
            qgd: polarity * qgd_internal,
            cgs,
            cgd,
        }
    }

    /// Get IDSS (drain current at Vgs=0 in saturation)
    pub fn idss(&self) -> Value {
        self.params.beta * self.params.vto * self.params.vto * self.area * self.m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_charge_is_history_independent_and_its_derivative_matches_ac() {
        for polarity in [1.0, -1.0] {
            let mut device = if polarity == 1.0 {
                Jfet::njf("j1", 1, 2, 3)
            } else {
                Jfet::pjf("j1", 1, 2, 3)
            };
            device.params.cgs = 1e-9;
            device.params.cgd = 2e-9;
            device.area = 2.0;
            device.m = 3.0;
            for grading in [0.0, 0.2, 0.5, 1.0 - 1e-12, 1.0, 1.5] {
                device.params.m = grading;
                for voltage in [-4.0, -0.1, 0.49, 0.5, 0.51, 0.8] {
                    let v = polarity * voltage;
                    let charge = device
                        .analytic_gate_charge_state(v, v, 300.15, None)
                        .unwrap();
                    let other_history = device
                        .analytic_gate_charge_state(v, v, 300.15, Some((-10.0, 20.0, 3e-6, -4e-6)))
                        .unwrap();
                    assert_eq!(charge.qgs, other_history.qgs);
                    assert_eq!(charge.qgd, other_history.qgd);
                    let ac = device.ac_capacitances(v, v, 300.15);
                    assert_eq!((charge.cgs, charge.cgd), (ac.0, ac.1));
                    let h = 1e-6;
                    let lower = device.classic_gate_charge_state(v - h, v - h, 300.15);
                    let upper = device.classic_gate_charge_state(v + h, v + h, 300.15);
                    for (derivative, capacitance) in [
                        ((upper.qgs - lower.qgs) / (2.0 * h), charge.cgs),
                        ((upper.qgd - lower.qgd) / (2.0 * h), charge.cgd),
                    ] {
                        assert!((derivative - capacitance).abs() < 1e-8 * capacitance);
                    }
                }
                for voltage in [-1e-18, 1e-18] {
                    let charge = device.classic_gate_charge_state(voltage, voltage, 300.15);
                    let expected = device.params.cgs * device.area * device.m * voltage;
                    assert!((charge.qgs - expected).abs() <= 8.0 * Value::EPSILON * expected.abs());
                }
            }
        }
    }

    /// Near zero bias the Xyce LEVEL=1 gate-junction charge is
    /// `c0*v*(1 + v/(4*PB))` to second order, and it keeps that relative
    /// precision however small the bias: a companion divides the charge's
    /// absolute error by dt, so a charge rounded to a quantum of
    /// `PB*c0*EPSILON` left a 1e-19 s step unable to move it at all.
    #[test]
    fn xyce_jfet1_junction_charge_keeps_its_relative_precision_near_zero_bias() {
        for (polarity, pb) in [(1.0, 1.0), (-1.0, 0.6)] {
            let mut device = if polarity == 1.0 {
                Jfet::njf("j1", 1, 2, 3)
            } else {
                Jfet::pjf("j1", 1, 2, 3)
            }
            .enable_xyce_jfet1_model();
            device.params.cgs = 1e-12;
            device.params.cgd = 2e-12;
            device.params.pb = pb;
            let temperature = 300.15;
            let terms = device.xyce_jfet1_temperature_terms(temperature);
            let phi = terms.junction_potential;
            let at_zero = device.xyce_jfet1_charge_state(0.0, 0.0, temperature);
            assert!(at_zero.cgs > 0.0 && at_zero.cgd > 0.0);
            for v in [1e-18, -1e-18, 3.4e-18, -3.4e-18, 1e-12, -1e-9] {
                let charge =
                    device.xyce_jfet1_charge_state(polarity * v, polarity * v, temperature);
                for (q, c0, side) in [
                    (charge.qgs, at_zero.cgs, "qgs"),
                    (charge.qgd, at_zero.cgd, "qgd"),
                ] {
                    let expected = polarity * c0 * v * (1.0 + 0.25 * v / phi);
                    assert!(
                        (q - expected).abs() <= expected.abs() * 1e-12,
                        "{side}({v:e}) = {q:e}, expected {expected:e} (PB={phi})"
                    );
                }
            }
        }
    }
}
