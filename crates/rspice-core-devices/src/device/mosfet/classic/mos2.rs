mod meyer;
use super::*;
use crate::device::mosfet::dual::{Dual, Dual3};

const EPSSIL: Value = 11.7 * 8.854_214_871e-12;

/// The bias-dependent terms the level-2 fast surface-state shift reads: the
/// body-effect argument, the two branch voltages it is evaluated at, and the
/// two body-charge derivatives that go with them.
#[derive(Clone, Copy)]
struct Level2SurfaceShiftBias {
    barg: Value,
    lvbs: Value,
    lvds: Value,
    dsrgdb: Value,
    dbrgdb: Value,
}

/// What the level-2 equations take from the model, the geometry and the
/// temperature alone.
#[derive(Debug, Clone, Copy)]
pub(in crate::device::mosfet::classic) struct Level2Constants {
    effective_length: Value,
    phi: Value,
    sqrt_phi: Value,
    cox: Value,
    beta: Value,
    /// The depletion-width coefficient.
    xd: Value,
    /// The narrow-width factor, and one more than it.
    factor: Value,
    eta: Value,
    /// The gate's onset without the charge under it.
    flat_onset: Value,
    /// The gate overdrive from which the mobility falls.
    critical_gate_overdrive: Value,
    /// The effective length below which the channel is punched through.
    punch_through_width: Value,
    /// Whether fast surface states carry a subthreshold current.
    fast_surface: bool,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::device::mosfet::classic) struct Mos2Evaluation {
    pub(in crate::device::mosfet::classic) id: Value,
    pub(in crate::device::mosfet::classic) region: MosRegion,
    pub(in crate::device::mosfet::classic) von: Value,
    pub(in crate::device::mosfet::classic) vdsat: Value,
}

impl Mos2Evaluation {
    /// A forward-frame evaluation outside the strong-inversion equations,
    /// with a non-finite current read as none.
    #[inline]
    fn cutoff(id: Value, von: Value, vdsat: Value) -> Self {
        Self {
            id: if id.is_finite() { id } else { 0.0 },
            region: MosRegion::Cutoff,
            von,
            vdsat,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Mos2ForwardOperatingPoint {
    gm: Value,
    gds: Value,
    gmb: Value,
}

/// A level-2 evaluation's onset and saturation voltages at an exact bias.
#[derive(Debug, Clone, Copy)]
pub(in crate::device::mosfet::classic) struct Level2BiasState {
    bias: [Value; 3],
    von: Value,
    vdsat: Value,
}

impl Level2BiasState {
    pub(in crate::device::mosfet::classic) const EMPTY: Self = Self {
        bias: [Value::NAN; 3],
        von: Value::NAN,
        vdsat: Value::NAN,
    };
}

impl Mosfet {
    /// The gate bias at or below which a level-2 channel without fast
    /// surface states carries no current. ngspice tests VBIN
    /// (mos2load.c:676) and so sends VBIN < VGS <= VON through the
    /// strong-inversion equations with a negative overdrive; QSPICE, LTspice
    /// and Xyce (N_DEV_MOSFET2.C:2183-2190) test VON.
    #[inline]
    fn level2_cutoff_voltage(&self, vbin: Value, von: Value) -> Value {
        if self.level2_vbin_cutoff { vbin } else { von }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn level2_effective_length(&self) -> Value {
        (self.l - 2.0 * self.ld).max(1.0e-12)
    }

    pub(in crate::device::mosfet::classic) fn level2_constants(&self) -> Level2Constants {
        let effective_length = self.level2_effective_length();
        let effective_width = self.w.max(1.0e-18);
        let phi = self.phi.max(1.0e-12);
        let sqrt_phi = phi.sqrt();
        let cox = self.cox.max(0.0);
        let oxide_cap = cox * effective_length * effective_width;
        let xd = self.level2_depletion_width_factor();
        let factor = if oxide_cap > 0.0 {
            0.125 * self.mos2_narrow_factor * 2.0 * std::f64::consts::PI * EPSSIL / oxide_cap
                * effective_length
        } else {
            0.0
        };
        Level2Constants {
            effective_length,
            phi,
            sqrt_phi,
            cox,
            beta: self.kp * effective_width / effective_length * self.multiplicity,
            xd,
            factor,
            eta: 1.0 + factor,
            // The signed card VTO, as N_DEV_MOSFET2.C:3037.
            flat_onset: self.polarity() * (self.vto - self.polarity() * self.gamma * sqrt_phi),
            critical_gate_overdrive: if cox > 0.0 {
                self.mos2_crit_field * 100.0 * EPSSIL / cox
            } else {
                Value::INFINITY
            },
            punch_through_width: if self.mos2_substrate_doping == 0.0 {
                0.25e-6
            } else {
                xd * self.pb.max(1.0e-12).sqrt()
            },
            fast_surface: self.mos2_fast_surface_state_density != 0.0 && oxide_cap > 0.0,
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn level2_model_space_onset_voltage(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> Value {
        self.level2_onset_and_saturation(vgs, vds, vbs).0
    }

    /// The onset and saturation voltages of [`Self::level2_evaluate`] at a
    /// bias. One of the last two biases an update evaluated reads them back,
    /// as mos2load.c reuses its load's `von` and `vdsat` for the Meyer
    /// charges and the next iterate's limiting instead of re-running the
    /// model.
    #[inline]
    pub(in crate::device::mosfet::classic) fn level2_onset_and_saturation(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value) {
        // Only finite biases are recorded.
        if vgs.is_finite() && vds.is_finite() && vbs.is_finite() {
            for state in &self.level2_bias_states {
                if same_bias(state.bias, [vgs, vds, vbs]) {
                    return (state.von, state.vdsat);
                }
            }
        }
        let eval = self.level2_evaluate(vgs, vds, vbs);
        (eval.von, eval.vdsat)
    }

    /// Record an update's evaluation at a bias, keeping the bias it replaces
    /// for the limiting of a repeated or stamped iterate.
    #[inline]
    pub(in crate::device::mosfet::classic) fn remember_level2_bias_state(
        &mut self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        eval: &Mos2Evaluation,
    ) {
        if !(vgs.is_finite() && vds.is_finite() && vbs.is_finite()) {
            return;
        }
        let state = Level2BiasState {
            bias: [vgs, vds, vbs],
            von: eval.von,
            vdsat: eval.vdsat,
        };
        if !same_bias(self.level2_bias_states[0].bias, state.bias) {
            self.level2_bias_states[1] = self.level2_bias_states[0];
        }
        self.level2_bias_states[0] = state;
    }

    /// Drop the recorded evaluations once the device law or its thermal
    /// voltage may have changed.
    #[inline]
    pub(in crate::device::mosfet::classic) fn forget_level2_bias_states(&mut self) {
        self.level2_bias_states = [Level2BiasState::EMPTY; 2];
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn level2_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value) {
        self.level2_operating_point_with_evaluation(vgs, vds, vbs, &self.level2_constants())
            .0
    }

    /// [`Self::level2_operating_point`] with the evaluation it linearized.
    #[inline]
    pub(in crate::device::mosfet::classic) fn level2_operating_point_with_evaluation(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        constants: &Level2Constants,
    ) -> (
        (Value, MosRegion, Value, Value, Value, Value),
        Mos2Evaluation,
    ) {
        let p = self.polarity();
        let vgs_m = p * vgs;
        let vds_m = p * vds;
        let vbs_m = p * vbs;
        let vbd_m = vbs_m - vds_m;
        let vgd_m = vgs_m - vds_m;
        let mode = if vds_m >= 0.0 { 1.0 } else { -1.0 };
        let lvds = mode * vds_m;
        let lvbs = if mode > 0.0 { vbs_m } else { vbd_m };
        let lvgs = if mode > 0.0 { vgs_m } else { vgd_m };

        let (forward, forward_eval) =
            self.level2_forward_operating_point::<false>(lvgs, lvds, lvbs, constants);
        let (gm, gds, gmb, gss) =
            Self::terminal_channel_derivatives(mode < 0.0, forward.gm, forward.gds, forward.gmb);
        let sanitize = |value: Value| if value.is_finite() { value } else { 0.0 };
        // The dual pass carries the scalar evaluation in its values.
        let eval = if vgs.is_finite() && vds.is_finite() && vbs.is_finite() {
            Mos2Evaluation {
                id: p * mode * forward_eval.id,
                ..forward_eval
            }
        } else {
            self.level2_evaluate(vgs, vds, vbs)
        };

        (
            (
                eval.id,
                eval.region,
                sanitize(gm),
                sanitize(gds),
                sanitize(gmb),
                gss,
            ),
            eval,
        )
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn level2_evaluate(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> Mos2Evaluation {
        if !vgs.is_finite() || !vds.is_finite() || !vbs.is_finite() {
            return Mos2Evaluation {
                id: 0.0,
                region: MosRegion::Cutoff,
                von: self.polarity() * self.vto,
                vdsat: 0.0,
            };
        }

        let p = self.polarity();
        let vgs_m = p * vgs;
        let vds_m = p * vds;
        let vbs_m = p * vbs;
        let vbd_m = vbs_m - vds_m;
        let vgd_m = vgs_m - vds_m;
        let mode = if vds_m >= 0.0 { 1.0 } else { -1.0 };
        let lvds = mode * vds_m;
        let lvbs = if mode > 0.0 { vbs_m } else { vbd_m };
        let lvgs = if mode > 0.0 { vgs_m } else { vgd_m };

        let forward = self.level2_forward_evaluate(lvgs, lvds, lvbs, &self.level2_constants());
        Mos2Evaluation {
            id: p * mode * forward.id,
            region: forward.region,
            von: forward.von,
            vdsat: forward.vdsat,
        }
    }

    /// Saturation voltage under velocity saturation, mos2load.c's "baum's
    /// theory of scattering velocity saturation": the resolvent cubic of
    /// the quartic in `x = sqrt(vdsat + phi - vbs)`, then the smallest
    /// positive root that satisfies the quartic to 1e-6. `None` keeps the
    /// classic vdsat (no valid root), exactly like ngspice's `jknt == 0`.
    #[allow(clippy::too_many_arguments)]
    fn level2_vmax_vdsat(
        vgsx: Value,
        vbin: Value,
        eta: Value,
        gammad: Value,
        phi_min_vbs: Value,
        sarg3: Value,
        xv: Value,
    ) -> Option<Value> {
        const SIG1: [Value; 4] = [1.0, -1.0, 1.0, -1.0];
        const SIG2: [Value; 4] = [1.0, 1.0, -1.0, -1.0];

        let v1 = (vgsx - vbin) / eta + phi_min_vbs;
        let v2 = phi_min_vbs;
        let a1 = gammad / 0.75;
        let b1 = -2.0 * (v1 + xv);
        let c1 = -2.0 * gammad * xv;
        let d1 = 2.0 * v1 * (v2 + xv) - v2 * v2 - 4.0 / 3.0 * gammad * sarg3;
        let a = -b1;
        let b = a1 * c1 - 4.0 * d1;
        let c = -d1 * (a1 * a1 - 4.0 * b1) - c1 * c1;
        let r = -a * a / 3.0 + b;
        let s = 2.0 * a * a * a / 27.0 - a * b / 3.0 + c;
        let r3 = r * r * r;
        let s2 = s * s;
        let p = s2 / 4.0 + r3 / 27.0;
        let p0 = p.abs();
        let p2 = p0.sqrt();
        let y3 = if p < 0.0 {
            let ro = (s2 / 4.0 + p0).sqrt();
            let ro = (ro.ln() / 3.0).exp();
            let fi = (-2.0 * p2 / s).atan();
            2.0 * ro * (fi / 3.0).cos() - a / 3.0
        } else {
            // ngspice takes |.|^(1/3) for both branch terms.
            let p3 = ((-s / 2.0 + p2).abs().ln() / 3.0).exp();
            let p4 = ((-s / 2.0 - p2).abs().ln() / 3.0).exp();
            p3 + p4 - a / 3.0
        };

        // Ferrari's factors `x^2 + (a1/2 ± a3) x + (y3/2 ± b3)` need
        // `a3^2 = a1^2/4 - b1 + y3`, `b3^2 = y3^2/4 - d1` and
        // `2 a3 b3 = a1 y3/2 - c1`. mos2load.c takes `b3` as the root of the
        // second, a difference of near-equal terms: without a body effect
        // (`gammad = 0`) it is exactly zero, and rounding leaves it a few
        // ulps either side, so the square root is either NaN or a 1e-7
        // perturbation that fails the 1e-6 residual below, and VMAX silently
        // drops out. The third is free of that cancellation. The four sign
        // pairs and the residual test pick the root as before.
        let a3 = (a1 * a1 / 4.0 - b1 + y3).max(0.0).sqrt();
        let b3 = if a3 > 0.0 {
            (a1 * y3 / 2.0 - c1).abs() / (2.0 * a3)
        } else {
            (y3 * y3 / 4.0 - d1).max(0.0).sqrt()
        };
        let mut xvalid: Option<Value> = None;
        for i in 0..4 {
            let a4 = a1 / 2.0 + SIG1[i] * a3;
            let b4 = y3 / 2.0 + SIG2[i] * b3;
            let delta4 = a4 * a4 / 4.0 - b4;
            if !delta4.is_finite() || delta4 < 0.0 {
                continue;
            }
            let tmp = delta4.sqrt();
            for root in [-a4 / 2.0 + tmp, -a4 / 2.0 - tmp] {
                if !root.is_finite() || root <= 0.0 {
                    continue;
                }
                let poly = root * root * root * root
                    + a1 * root * root * root
                    + b1 * root * root
                    + c1 * root
                    + d1;
                if !poly.is_finite() || poly.abs() > 1.0e-6 {
                    continue;
                }
                match xvalid {
                    Some(v) if root >= v => {}
                    _ => xvalid = Some(root),
                }
            }
        }

        xvalid
            .map(|x| x * x - phi_min_vbs)
            .filter(|v| v.is_finite())
    }

    /// ngspice's analytic vdsat sensitivities under velocity saturation
    /// (mos2load.c dfunds/dfundg/dfundb), evaluated at the quartic vdsat.
    /// Returns `(dsdvgs, dsdvbs)`.
    #[allow(clippy::too_many_arguments)]
    fn level2_vmax_vdsat_derivatives(
        &self,
        vdsat: Value,
        vgsx: Value,
        vbin: Value,
        eta: Value,
        gammad: Value,
        lvbs: Value,
        phi: Value,
        sqrt_phi: Value,
        phi_min_vbs: Value,
        sarg: Value,
        sarg3: Value,
        dsrgdb: Value,
        dgdvbs: Value,
        factor: Value,
        ueff: Value,
    ) -> (Value, Value) {
        let bsarg_input = (vdsat + phi_min_vbs).max(1.0e-18);
        let (bsarg, dbsrdb) = if (lvbs - vdsat) <= 0.0 {
            let bsarg = bsarg_input.sqrt();
            (bsarg, -0.5 / bsarg)
        } else {
            let bsarg = sqrt_phi / (1.0 + 0.5 * (lvbs - vdsat) / phi);
            (bsarg, -0.5 * bsarg * bsarg / (phi * sqrt_phi))
        };
        let bodys = bsarg * bsarg * bsarg - sarg3;
        let gdbdvs = 2.0 * gammad * (bsarg * bsarg * dbsrdb - sarg * sarg * dsrgdb);

        let argv = (vgsx - vbin) / eta - vdsat;
        let vqchan = argv - gammad * bsarg;
        let dqdsat = -1.0 + gammad * dbsrdb;
        let vl = self.mos2_max_drift_vel * self.level2_effective_length();
        let dfunds = vl * dqdsat - ueff * vqchan;
        let dfundg = (vl - ueff * vdsat) / eta;
        let dfundb =
            -vl * (1.0 + dqdsat - factor / eta) + ueff * (gdbdvs - dgdvbs * bodys / 1.5) / eta;
        if dfunds == 0.0 || !dfunds.is_finite() {
            return (0.0, 0.0);
        }
        (-dfundg / dfunds, -dfundb / dfunds)
    }

    fn level2_forward_evaluate(
        &self,
        lvgs: Value,
        lvds: Value,
        lvbs: Value,
        constants: &Level2Constants,
    ) -> Mos2Evaluation {
        let &Level2Constants {
            effective_length,
            phi,
            sqrt_phi,
            cox,
            beta,
            xd,
            factor,
            eta,
            flat_onset,
            critical_gate_overdrive,
            punch_through_width,
            fast_surface,
        } = constants;
        // Xyce retains the signed `tPhi-lvbs` value in the MOS2 equations.
        // The positive-body branch evaluates `sarg` with its rational form,
        // so clamping this term to zero changes the VMAX root and the
        // subthreshold current for forward-biased body junctions.
        let phi_min_vbs = phi - lvbs;

        let sarg = if lvbs <= 0.0 {
            phi_min_vbs.sqrt()
        } else {
            sqrt_phi / (1.0 + 0.5 * lvbs / phi)
        };
        let dsrgdb = if lvbs <= 0.0 {
            -0.5 / sarg
        } else {
            -0.5 * sarg * sarg / (phi * sqrt_phi)
        };
        let barg_input = (phi_min_vbs + lvds).max(1.0e-18);
        let barg = if (lvbs - lvds) <= 0.0 {
            barg_input.sqrt()
        } else {
            sqrt_phi / (1.0 + 0.5 * (lvbs - lvds) / phi)
        };
        let dbrgdb = if (lvbs - lvds) <= 0.0 {
            -0.5 / barg
        } else {
            -0.5 * barg * barg / (phi * sqrt_phi)
        };

        let vbin = flat_onset + factor * phi_min_vbs;

        let (gamasd, dgddvb) = self.level2_short_channel_gamma_with_body_derivative(
            sarg,
            barg,
            dsrgdb,
            dbrgdb,
            effective_length,
            xd,
        );
        let mut von = vbin + gamasd * sarg;
        let mut vdsat = 0.0;

        let mut argg = 0.0;
        if fast_surface {
            if let Some((delta_von, surface_argg)) =
                self.level2_fast_surface_state_shift(gamasd, dgddvb, sarg, dsrgdb, factor, cox)
            {
                von += delta_von;
                argg = surface_argg;
            }
        } else if lvgs <= self.level2_cutoff_voltage(vbin, von) {
            return Mos2Evaluation {
                id: 0.0,
                region: MosRegion::Cutoff,
                von,
                vdsat,
            };
        }

        let vgst = lvgs - von;
        let sarg3 = sarg * sarg * sarg;
        let body = barg * barg * barg - sarg3;

        let ufact = if vgst > critical_gate_overdrive && critical_gate_overdrive > 0.0 {
            (critical_gate_overdrive / vgst).powf(self.mos2_crit_field_exp)
        } else {
            1.0
        };

        // Xyce uses the normalized body coefficient while solving the
        // Grove--Frohman VDSAT equation.  The channel-length-shortening
        // branch below switches back to the physical short-channel gamma;
        // keep the two quantities distinct so the VMAX path cannot
        // accidentally reuse the normalized value.
        let gammad_vdsat = gamasd / eta;
        let vgsx = if fast_surface { lvgs.max(von) } else { lvgs };
        if gammad_vdsat > 0.0 {
            let gammd2 = gammad_vdsat * gammad_vdsat;
            let argv = (vgsx - vbin) / eta + phi_min_vbs;
            if argv > 0.0 {
                let arg1 = (1.0 + 4.0 * argv / gammd2).sqrt();
                vdsat = ((vgsx - vbin) / eta + gammd2 * (1.0 - arg1) / 2.0).max(0.0);
            }
        } else {
            vdsat = ((vgsx - vbin) / eta).max(0.0);
        }
        if self.mos2_max_drift_vel > 0.0 {
            // VMAX given: velocity saturation lowers vdsat (Baum quartic).
            // ngspice reads the card mobility here, not the
            // temperature-scaled one (mos2load.c uses MOS2surfaceMobility).
            let ueff = self.u0_card * 1.0e-4 * ufact;
            if ueff > 0.0 && effective_length > 0.0 {
                let xv = self.mos2_max_drift_vel * effective_length / ueff;
                if let Some(sat) =
                    Self::level2_vmax_vdsat(vgsx, vbin, eta, gammad_vdsat, phi_min_vbs, sarg3, xv)
                {
                    vdsat = sat;
                }
            }
        }

        let mut xlamda = self.lambda;
        let mut bodys = body;
        if lvds != 0.0 {
            let bsarg_input = (vdsat + phi_min_vbs).max(1.0e-18);
            let bsarg = if (lvbs - vdsat) <= 0.0 {
                bsarg_input.sqrt()
            } else {
                sqrt_phi / (1.0 + 0.5 * (lvbs - vdsat) / phi)
            };
            bodys = bsarg * bsarg * bsarg - sarg3;

            if self.mos2_substrate_doping > 0.0 && xlamda <= 0.0 {
                if self.mos2_max_drift_vel <= 0.0 {
                    let argv = (lvds - vdsat) / 4.0;
                    let sargv = (1.0 + argv * argv).sqrt();
                    let arg1 = (argv + sargv).max(0.0).sqrt();
                    xlamda = xd * arg1 / (effective_length * lvds);
                } else {
                    // Xyce/ngspice's VMAX path models the carrier-density
                    // dependent channel shortening with NEFF.  Omitting
                    // this branch leaves short-channel MOS2 devices with
                    // the wrong effective beta even when their explicit
                    // LAMBDA is zero.
                    let channel_charge = self.mos2_channel_charge.max(1.0e-18);
                    let xdv = xd / channel_charge.sqrt();
                    let ueff = self.u0_card * 1.0e-4 * ufact;
                    if xdv.is_finite() && ueff.is_finite() && ueff > 0.0 {
                        let xlv = self.mos2_max_drift_vel * xdv / (2.0 * ueff);
                        let argv = (lvds - vdsat).max(0.0);
                        let xls = (xlv * xlv + argv).sqrt();
                        if xls.is_finite() && xls > 0.0 {
                            xlamda = xdv / (effective_length * lvds) * (xls - xlv);
                        }
                    }
                }
            }
        }

        let mut clfact = 1.0 - xlamda * lvds;
        if !clfact.is_finite() || clfact <= 1.0e-12 {
            clfact = 1.0e-12;
        }
        let xleff = effective_length * clfact;
        let deltal = xlamda * lvds * effective_length;
        if xleff < punch_through_width {
            let xld = effective_length - punch_through_width;
            let denom = 1.0 + (deltal - xld) / punch_through_width;
            if denom.is_finite() && denom > 1.0e-12 {
                clfact = punch_through_width / denom / effective_length;
            }
        }

        let beta1 = beta * ufact / clfact.max(1.0e-12);
        if lvds <= 1.0e-10 {
            return Mos2Evaluation {
                id: 0.0,
                region: MosRegion::Cutoff,
                von,
                vdsat,
            };
        }

        let (cdrain, region) = if fast_surface && lvgs <= von {
            if vdsat <= 0.0 {
                (0.0, MosRegion::Cutoff)
            } else {
                let vdson = vdsat.min(lvds);
                let body_for_vdson = if lvds > vdsat { bodys } else { body };
                let cdson = beta1
                    * ((von - vbin - eta * vdson / 2.0) * vdson - gamasd * body_for_vdson / 1.5);
                (cdson * (argg * (lvgs - von)).exp(), MosRegion::Cutoff)
            }
        } else if lvds <= vdsat {
            let current = beta1 * ((lvgs - vbin - eta * lvds / 2.0) * lvds - gamasd * body / 1.5);
            (current, MosRegion::Linear)
        } else {
            let current =
                beta1 * ((lvgs - vbin - eta * vdsat / 2.0) * vdsat - gamasd * bodys / 1.5);
            (current, MosRegion::Saturation)
        };

        Mos2Evaluation {
            id: if cdrain.is_finite() { cdrain } else { 0.0 },
            region,
            von,
            vdsat,
        }
    }

    /// Only velocity saturation and fast surface states replace parts of
    /// the dual Jacobian with the classic model's small-signal conventions.
    pub(in crate::device::mosfet::classic) fn level2_dc_channel_correction(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> [Value; 3] {
        let constants = self.level2_constants();
        if self.mos2_max_drift_vel <= 0. && !constants.fast_surface {
            return [0.; 3];
        }
        let p = self.polarity();
        let drain = p * vds;
        let gate = p * vgs - drain.min(0.);
        let bulk = p * vbs - drain.min(0.);
        let (dc, _) =
            self.level2_forward_operating_point::<true>(gate, drain.abs(), bulk, &constants);
        let (held, _) =
            self.level2_forward_operating_point::<false>(gate, drain.abs(), bulk, &constants);
        [dc.gm - held.gm, dc.gds - held.gds, dc.gmb - held.gmb]
    }

    fn level2_forward_operating_point<const DC: bool>(
        &self,
        lvgs: Value,
        lvds: Value,
        lvbs: Value,
        constants: &Level2Constants,
    ) -> (Mos2ForwardOperatingPoint, Mos2Evaluation) {
        let &Level2Constants {
            effective_length,
            phi,
            sqrt_phi,
            beta,
            xd,
            factor,
            eta,
            flat_onset,
            critical_gate_overdrive,
            punch_through_width,
            fast_surface,
            ..
        } = constants;
        // The body's terms go without the derivatives they do not have.
        let bulk = Dual::<1>::variable(lvbs, 0);
        let bulk_to_drain = bulk.widen() - Dual::<2>::variable(lvds, 0);
        let lvgs = Dual3::variable(lvgs, 0);
        let lvds = Dual3::variable(lvds, 1);
        let lvbs = Dual3::variable(lvbs, 2);
        // Keep the signed Xyce `tPhi-lvbs` term; only the branch-selected
        // square-root arguments below are guarded where a root is required.
        let phi_min_vbs = phi - bulk;

        let sarg = if lvbs.value <= 0.0 {
            phi_min_vbs.sqrt()
        } else {
            sqrt_phi / (1.0 + 0.5 * bulk / phi)
        };
        let dsrgdb = if lvbs.value <= 0.0 {
            -0.5 / sarg.value
        } else {
            -0.5 * sarg.value * sarg.value / (phi * sqrt_phi)
        };
        let barg_input = (phi_min_vbs.widen() + Dual::variable(lvds.value, 0)).max_const(1.0e-18);
        let barg = if bulk_to_drain.value <= 0.0 {
            barg_input.sqrt()
        } else {
            sqrt_phi / (1.0 + 0.5 * bulk_to_drain / phi)
        };
        let dbrgdb = if bulk_to_drain.value <= 0.0 {
            -0.5 / barg.value
        } else {
            -0.5 * barg.value * barg.value / (phi * sqrt_phi)
        };

        let vbin = flat_onset + factor * phi_min_vbs;

        let gamasd = self.level2_short_channel_gamma_dual(sarg, barg, effective_length, xd);
        let mut von = vbin.widen() + gamasd * sarg.widen();

        // The Meyer evaluator already differentiates the scalar onset and
        // the selected velocity-saturation root, including body dependence.
        let dc_bias = DC.then(|| self.level2_meyer_state_dual(lvgs, lvds, lvbs));
        let mut argg = Dual::<2>::constant(0.0);
        if fast_surface {
            if let Some((mut delta_von, surface_argg)) = self.level2_fast_surface_state_shift_dual(
                gamasd,
                sarg,
                Level2SurfaceShiftBias {
                    barg: barg.value,
                    lvbs: lvbs.value,
                    lvds: lvds.value,
                    dsrgdb,
                    dbrgdb,
                },
                constants,
            ) {
                argg = if let Some((onset, _)) = dc_bias {
                    let shift = onset - von.widen();
                    delta_von.derivative = [shift.derivative[1], shift.derivative[2]];
                    1. / delta_von
                } else {
                    surface_argg
                };
                von = von + delta_von;
            }
        } else if lvgs.value <= self.level2_cutoff_voltage(vbin.value, von.value) {
            return (
                Mos2ForwardOperatingPoint::from_dual(0.0),
                Mos2Evaluation::cutoff(0.0, von.value, 0.0),
            );
        }

        let vgst = lvgs - von.widen();
        let sarg3 = sarg * sarg * sarg;
        let body = barg * barg * barg - sarg3.widen();

        let ufact = if vgst.value > critical_gate_overdrive && critical_gate_overdrive > 0.0 {
            (critical_gate_overdrive / vgst).powf(self.mos2_crit_field_exp)
        } else {
            Dual3::constant(1.0)
        };

        // Keep the VDSAT-normalized gamma separate from the physical gamma
        // used by Xyce's VMAX channel-shortening sensitivities below.
        let gammad_vdsat = gamasd / eta;
        let vgsx = if fast_surface {
            lvgs.max(von.widen())
        } else {
            lvgs
        };
        let drive = (vgsx - vbin.widen()) / eta;
        let mut vdsat = if gammad_vdsat.value > 0.0 {
            let gammd2 = (gammad_vdsat * gammad_vdsat).widen();
            let argv = drive + phi_min_vbs.widen();
            if argv.value > 0.0 {
                let arg1 = (1.0 + 4.0 * argv / gammd2).sqrt();
                (drive + gammd2 * (1.0 - arg1) / 2.0).max_const(0.0)
            } else {
                Dual3::constant(0.0)
            }
        } else {
            drive.max_const(0.0)
        };
        // Xyce deliberately treats the fast-surface-state `vgsx` clamp as a
        // value clamp only.  Its analytic VDSAT sensitivities still use the
        // canonical Grove--Frohman derivatives below, even when `vgsx` is
        // pinned to `Von` in subthreshold operation.  The ordinary Dual3
        // derivative follows the clamp and therefore cannot be used for this
        // branch.
        let mut vmax_vdsat_derivatives = (vdsat.derivative[0], vdsat.derivative[2]);
        if fast_surface {
            vmax_vdsat_derivatives = if gammad_vdsat.value > 0.0 {
                let argv = (vgsx.value - vbin.value) / eta + phi_min_vbs.value;
                if argv > 0.0 {
                    let arg1 =
                        (1.0 + 4.0 * argv / (gammad_vdsat.value * gammad_vdsat.value)).sqrt();
                    let dsdvgs = (1.0 - 1.0 / arg1) / eta;
                    let dsdvbs = (gammad_vdsat.value * (1.0 - arg1)
                        + 2.0 * argv / (gammad_vdsat.value * arg1))
                        / eta
                        * gamasd.derivative[1]
                        + 1.0 / arg1
                        + factor * dsdvgs;
                    (dsdvgs, dsdvbs)
                } else {
                    (0.0, 0.0)
                }
            } else {
                (1.0, 0.0)
            };
        }
        if let Some((_, saturation)) = dc_bias {
            vdsat = saturation;
        } else if self.mos2_max_drift_vel > 0.0 {
            // VMAX given: velocity saturation lowers vdsat (Baum quartic).
            // The root is found at value level; ngspice's analytic
            // dfunds/dfundg/dfundb sensitivities seed the dual so all
            // downstream derivatives chain exactly like mos2load.c.
            // Card mobility, like the scalar path (never temperature-scaled).
            let ueff = self.u0_card * 1.0e-4 * ufact.value;
            if ueff > 0.0 && effective_length > 0.0 {
                let xv = self.mos2_max_drift_vel * effective_length / ueff;
                if let Some(sat) = Self::level2_vmax_vdsat(
                    vgsx.value,
                    vbin.value,
                    eta,
                    gammad_vdsat.value,
                    phi_min_vbs.value,
                    sarg3.value,
                    xv,
                ) {
                    vdsat = Dual3 {
                        value: sat,
                        derivative: vdsat.derivative,
                    };
                }
                // Xyce evaluates the analytic VMAX sensitivities even when
                // its quartic root search keeps the ordinary Grove--Frohman
                // VDSAT.  The derivative block therefore uses the final
                // scalar VDSAT, whether or not the optional root was found.
                let (dsdvgs, dsdvbs) = self.level2_vmax_vdsat_derivatives(
                    vdsat.value,
                    vgsx.value,
                    vbin.value,
                    eta,
                    // Xyce resets gammad=gamasd before evaluating the
                    // VMAX channel-length derivative block.  The
                    // normalized value is only used by the VDSAT root.
                    gamasd.value,
                    lvbs.value,
                    phi,
                    sqrt_phi,
                    phi_min_vbs.value,
                    sarg.value,
                    sarg3.value,
                    dsrgdb,
                    gamasd.derivative[1],
                    factor,
                    ueff,
                );
                vmax_vdsat_derivatives = (dsdvgs, dsdvbs);
                vdsat.derivative = [dsdvgs, 0.0, dsdvbs];
            }
        }

        let mut xlamda = Dual3::constant(self.lambda);
        let mut channel_length_derivatives = None;
        let mut bodys = body.widen();
        if lvds.value != 0.0 {
            let bsarg_input = (vdsat + phi_min_vbs.widen()).max_const(1.0e-18);
            let bsarg = if (lvbs - vdsat).value <= 0.0 {
                bsarg_input.sqrt()
            } else {
                sqrt_phi / (1.0 + 0.5 * (lvbs - vdsat) / phi)
            };
            bodys = bsarg * bsarg * bsarg - sarg3.widen();

            if self.mos2_substrate_doping > 0.0 && xlamda.value <= 0.0 {
                if self.mos2_max_drift_vel <= 0.0 {
                    let argv = (lvds - vdsat) / 4.0;
                    let sargv = (1.0 + argv * argv).sqrt();
                    let arg1 = (argv + sargv).max_const(0.0).sqrt();
                    xlamda = xd * arg1 / (effective_length * lvds);
                } else {
                    let channel_charge = self.mos2_channel_charge.max(1.0e-18);
                    let xdv = xd / channel_charge.sqrt();
                    let ueff = ufact * (self.u0_card * 1.0e-4);
                    if ueff.value.is_finite() && ueff.value > 0.0 {
                        let xlv = self.mos2_max_drift_vel * xdv / (2.0 * ueff);
                        let argv = (lvds - vdsat).max_const(0.0);
                        let xls = (xlv * xlv + argv).sqrt();
                        if DC && xls.value.is_finite() {
                            // Below saturation the clamped excess is zero
                            // and the physical channel length is constant.
                            xlamda = if argv.value > 0. {
                                xdv / (effective_length * lvds) * (xls - xlv)
                            } else {
                                Dual3::constant(0.)
                            };
                        } else if xls.value.is_finite() && xls.value > 0.0 {
                            xlamda = Dual3::constant(
                                xdv / (effective_length * lvds.value) * (xls.value - xlv.value),
                            );
                            // Xyce's MOS2 Jacobian treats the mobility
                            // factor xlv as frozen in this channel-shortening
                            // derivative block.  Its dld* sensitivities are
                            // the derivatives of clfact, not the exact dual
                            // derivative of the scalar xlamda expression.
                            let dldsat = xdv / (2.0 * xls.value) / effective_length;
                            channel_length_derivatives = Some([
                                dldsat * vmax_vdsat_derivatives.0,
                                -dldsat,
                                dldsat * vmax_vdsat_derivatives.1,
                            ]);
                        }
                    }
                }
            }
        }

        let mut clfact = if let Some(derivative) = channel_length_derivatives {
            Dual3 {
                value: 1.0 - xlamda.value * lvds.value,
                derivative,
            }
        } else {
            1.0 - xlamda * lvds
        };
        if !clfact.value.is_finite() || clfact.value <= 1.0e-12 {
            clfact = Dual3::constant(1.0e-12);
        }
        let xleff = effective_length * clfact;
        let deltal = xlamda * lvds * effective_length;
        if xleff.value < punch_through_width {
            let xld = effective_length - punch_through_width;
            let denom = 1.0 + (deltal - xld) / punch_through_width;
            if denom.value.is_finite() && denom.value > 1.0e-12 {
                clfact = punch_through_width / denom / effective_length;
                if let Some(derivative) = &mut channel_length_derivatives {
                    // N_DEV_MOSFET2.C:2452-2457 scales the sensitivities by
                    // the square of the punch-through-limited length.
                    let limited_length = effective_length * clfact.value;
                    let dfact = limited_length * limited_length
                        / (punch_through_width * punch_through_width);
                    derivative.iter_mut().for_each(|value| *value *= dfact);
                    clfact.derivative = *derivative;
                }
            }
        }

        let beta1 = beta * ufact / clfact.max_const(1.0e-12);
        let over_flat = lvgs - vbin.widen();
        if lvds.value <= 1.0e-10 {
            let charge = (gamasd * sarg.widen()).widen();
            let gds = if fast_surface {
                if lvgs.value <= von.value {
                    // mos2load.c:918: the weak-inversion conductance decays
                    // below von like the subthreshold current does.
                    beta1 * ((von - vbin.widen()).widen() - charge) * (argg.widen() * vgst).exp()
                } else {
                    beta1 * (over_flat - charge)
                }
            } else if lvgs.value <= von.value {
                Dual3::constant(0.0)
            } else {
                beta1 * (over_flat - charge)
            };

            return (
                Mos2ForwardOperatingPoint::channel_conductance(gds.value),
                Mos2Evaluation::cutoff(0.0, von.value, vdsat.value),
            );
        }

        let cdrain = if fast_surface && lvgs.value <= von.value {
            if vdsat.value <= 0.0 {
                Dual3::constant(0.0)
            } else {
                let vdson = if vdsat.value <= lvds.value {
                    vdsat
                } else {
                    lvds
                };
                let body_for_vdson = if lvds.value > vdsat.value {
                    bodys
                } else {
                    body.widen()
                };
                let cdson = beta1
                    * (((von - vbin.widen()).widen() - eta * vdson / 2.0) * vdson
                        - gamasd.widen() * body_for_vdson / 1.5);
                cdson * (argg.widen() * vgst).exp()
            }
        } else if lvds.value <= vdsat.value {
            beta1 * ((over_flat - eta * lvds / 2.0) * lvds - (gamasd * body / 1.5).widen())
        } else {
            beta1 * ((over_flat - eta * vdsat / 2.0) * vdsat - gamasd.widen() * bodys / 1.5)
        };

        if !DC && fast_surface && lvgs.value <= von.value {
            let derivatives = self.level2_fast_surface_state_operating_point(
                lvgs.value,
                lvds.value,
                lvbs.value,
                von.value,
                vbin.value,
                vdsat.value,
                argg.value,
                eta,
                factor,
                beta1.value,
                clfact.value,
                xlamda.value,
                gamasd.value,
                sarg.value,
                barg.value,
                body.value,
                dsrgdb,
                dbrgdb,
                gamasd.derivative[1],
                gamasd.derivative[0],
                channel_length_derivatives,
                xd,
                effective_length,
                vmax_vdsat_derivatives,
            );
            return (
                derivatives,
                Mos2Evaluation::cutoff(cdrain.value, von.value, vdsat.value),
            );
        }

        let region = if lvds.value <= vdsat.value {
            MosRegion::Linear
        } else {
            MosRegion::Saturation
        };
        let id = if cdrain.value.is_finite() {
            cdrain.value
        } else {
            0.0
        };
        (
            Mos2ForwardOperatingPoint::from_dual(cdrain),
            Mos2Evaluation {
                id,
                region,
                von: von.value,
                vdsat: vdsat.value,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn level2_fast_surface_state_operating_point(
        &self,
        lvgs: Value,
        lvds: Value,
        lvbs: Value,
        von: Value,
        vbin: Value,
        vdsat: Value,
        argg: Value,
        eta: Value,
        factor: Value,
        beta1: Value,
        clfact: Value,
        xlamda: Value,
        gamasd: Value,
        sarg: Value,
        barg: Value,
        body: Value,
        dsrgdb: Value,
        dbrgdb: Value,
        dgdvbs: Value,
        dgdvds: Value,
        channel_length_derivatives: Option<[Value; 3]>,
        xd: Value,
        effective_length: Value,
        vdsat_derivatives: (Value, Value),
    ) -> Mos2ForwardOperatingPoint {
        if vdsat <= 0.0 {
            return Mos2ForwardOperatingPoint::from_dual(0.0);
        }

        let phi = self.phi.max(1.0e-12);
        let sqrt_phi = phi.sqrt();
        let phi_min_vbs = phi - lvbs;
        let d2sdb2 = if lvbs <= 0.0 {
            0.5 * dsrgdb / phi_min_vbs
        } else {
            -dsrgdb * sarg / (phi * sqrt_phi)
        };
        let d2bdb2 = if lvds - lvbs >= 0.0 {
            0.5 * dbrgdb / (phi_min_vbs + lvds).max(1.0e-18)
        } else {
            -dbrgdb * barg / (phi * sqrt_phi)
        };
        let dgddb2 = if self.mos2_junction_depth > 0.0 && xd > 0.0 {
            let junction_scale = 2.0 / self.mos2_junction_depth;
            let argxs = (1.0 + xd * sarg * junction_scale).max(1.0e-18);
            let argxd = (1.0 + xd * barg * junction_scale).max(1.0e-18);
            let args = argxs.sqrt();
            let argd = argxd.sqrt();
            let dasdb2 = -xd * (d2sdb2 + dsrgdb * dsrgdb * xd / (self.mos2_junction_depth * argxs))
                / (effective_length * args);
            let daddb2 = -xd * (d2bdb2 + dbrgdb * dbrgdb * xd / (self.mos2_junction_depth * argxd))
                / (effective_length * argd);
            -0.5 * self.gamma * (dasdb2 + daddb2)
        } else {
            0.0
        };
        let dxndvb = 2.0 * dgdvbs * dsrgdb + gamasd * d2sdb2 + dgddb2 * sarg;
        let dxndvd = dgdvds * dsrgdb;
        let vt = self.vt;
        let dodvbs = -factor + dgdvbs * sarg + gamasd * dsrgdb + vt * dxndvb;
        let dodvds = dgdvds * sarg + vt * dxndvd;

        // `channel_length_derivatives` stores Xyce's signed sensitivities:
        // they are the negatives of the corresponding derivatives of
        // `clfact`, as used by the beta derivative terms below.
        let [_, dldvds, dldvbs] = channel_length_derivatives.unwrap_or_else(|| {
            if lvds != 0.0 {
                [0.0, -xlamda, 0.0]
            } else {
                [0.0; 3]
            }
        });

        let (vdson, body_for_vdson, barg_for_vdson, gdbdv) = if lvds > vdsat {
            let bsarg_input = (vdsat + phi_min_vbs).max(1.0e-18);
            let bsarg = if lvbs - vdsat <= 0.0 {
                bsarg_input.sqrt()
            } else {
                sqrt_phi / (1.0 + 0.5 * (lvbs - vdsat) / phi)
            };
            let dbsrdb = if lvbs - vdsat <= 0.0 {
                -0.5 / bsarg
            } else {
                -0.5 * bsarg * bsarg / (phi * sqrt_phi)
            };
            let bodys = bsarg * bsarg * bsarg - sarg * sarg * sarg;
            let gdbdvs = 2.0 * gamasd * (bsarg * bsarg * dbsrdb - sarg * sarg * dsrgdb);
            (vdsat, bodys, bsarg, gdbdvs)
        } else {
            (
                lvds,
                body,
                barg,
                2.0 * gamasd * (barg * barg * dbrgdb - sarg * sarg * dsrgdb),
            )
        };
        let cdson =
            beta1 * ((von - vbin - eta * vdson * 0.5) * vdson - gamasd * body_for_vdson / 1.5);
        let didvds = beta1 * (von - vbin - eta * vdson - gamasd * barg_for_vdson);
        let mut gdson = -cdson * dldvds / clfact - beta1 * dgdvds * body_for_vdson / 1.5;
        if lvds < vdsat {
            gdson += didvds;
        }
        let mut gbson = -cdson * dldvbs / clfact
            + beta1 * (dodvbs * vdson + factor * vdson - dgdvbs * body_for_vdson / 1.5 - gdbdv);
        let (dsdvgs, dsdvbs) = vdsat_derivatives;
        if lvds > vdsat {
            gbson += didvds * dsdvbs;
        }
        let expg = (argg * (lvgs - von)).exp();
        let cdrain = cdson * expg;
        let gmw = cdrain * argg;
        let mut gm = gmw;
        if lvds > vdsat {
            gm += didvds * dsdvgs * expg;
        }
        let xn = if vt != 0.0 && argg != 0.0 {
            1.0 / (vt * argg)
        } else {
            1.0
        };
        let tmp = gmw * (lvgs - von) / xn;
        let gds = gdson * expg - gm * dodvds - tmp * dxndvd;
        let gmbs = gbson * expg - gm * dodvbs - tmp * dxndvb;
        Mos2ForwardOperatingPoint { gm, gds, gmb: gmbs }
    }

    #[inline]
    fn level2_short_channel_gamma_with_body_derivative(
        &self,
        sarg: Value,
        barg: Value,
        dsrgdb: Value,
        dbrgdb: Value,
        effective_length: Value,
        xd: Value,
    ) -> (Value, Value) {
        if self.gamma <= 0.0 && self.mos2_substrate_doping <= 0.0 {
            return (self.gamma, 0.0);
        }

        let mut argss = 0.0;
        let mut argsd = 0.0;
        let mut dbargs = 0.0;
        let mut dbargd = 0.0;
        if self.mos2_junction_depth > 0.0 && xd > 0.0 {
            let scale = 2.0 / self.mos2_junction_depth;
            let argxs = (1.0 + xd * sarg * scale).max(0.0);
            let argxd = (1.0 + xd * barg * scale).max(0.0);
            let args = argxs.sqrt();
            let argd = argxd.sqrt();
            let length_scale = 0.5 * self.mos2_junction_depth / effective_length;
            argss = length_scale * (args - 1.0);
            argsd = length_scale * (argd - 1.0);

            if args > 0.0 && argd > 0.0 {
                let derivative_scale = 0.5 / effective_length;
                dbargs = derivative_scale * xd * dsrgdb / args;
                dbargd = derivative_scale * xd * dbrgdb / argd;
            }
        }

        (
            self.gamma * (1.0 - argss - argsd),
            -self.gamma * (dbargs + dbargd),
        )
    }

    #[inline]
    fn level2_fast_surface_state_shift(
        &self,
        gamasd: Value,
        dgddvb: Value,
        sarg: Value,
        dsrgdb: Value,
        factor: Value,
        cox: Value,
    ) -> Option<(Value, Value)> {
        if self.mos2_fast_surface_state_density == 0.0 || cox <= 0.0 {
            return None;
        }

        let cfs =
            self.physical_constants.electron_charge * self.mos2_fast_surface_state_density * 1.0e4;
        let cdonco = -(gamasd * dsrgdb + dgddvb * sarg) + factor;
        let xn = 1.0 + cfs / cox + cdonco;
        let thermal_slope = self.vt * xn;
        if thermal_slope.is_finite() && thermal_slope > 0.0 {
            Some((thermal_slope, 1.0 / thermal_slope))
        } else {
            None
        }
    }

    #[inline]
    fn level2_fast_surface_state_shift_dual(
        &self,
        gamasd: Dual<2>,
        sarg: Dual<1>,
        bias: Level2SurfaceShiftBias,
        constants: &Level2Constants,
    ) -> Option<(Dual<2>, Dual<2>)> {
        let Level2SurfaceShiftBias {
            barg,
            lvbs,
            lvds,
            dsrgdb,
            dbrgdb,
        } = bias;
        let &Level2Constants {
            effective_length,
            phi,
            sqrt_phi,
            cox,
            xd,
            factor,
            ..
        } = constants;
        if self.mos2_fast_surface_state_density == 0.0 || cox <= 0.0 {
            return None;
        }

        let cfs =
            self.physical_constants.electron_charge * self.mos2_fast_surface_state_density * 1.0e4;
        // The shift's value takes the analytic body derivative of the
        // short-channel gamma, as the scalar evaluation and Xyce's cdonco
        // do, so the current it shifts is the scalar current to the bit.
        let (_, dgddvb) = self.level2_short_channel_gamma_with_body_derivative(
            sarg.value,
            barg,
            dsrgdb,
            dbrgdb,
            effective_length,
            xd,
        );
        let cdonco = -(gamasd.value * dsrgdb + dgddvb * sarg.value) + factor;
        let xn = 1.0 + cfs / cox + cdonco;
        let thermal_slope = self.vt * xn;
        if thermal_slope.is_finite() && thermal_slope > 0.0 {
            // Xyce's MOS2 load evaluates the fast-surface-state threshold
            // shift as part of the Newton Jacobian.  The scalar value above
            // is not sufficient: `xn` depends on the body and drain biases
            // through the short-channel gamma and depletion-width terms.
            // Preserve those canonical first derivatives so transient
            // Newton steps see the same threshold sensitivity as Xyce.
            let phi_min_vbs = phi - lvbs;
            let d2sdb2 = if lvbs <= 0.0 {
                0.5 * dsrgdb / phi_min_vbs
            } else {
                -dsrgdb * sarg.value / (phi * sqrt_phi)
            };
            let d2bdb2 = if lvds - lvbs >= 0.0 {
                0.5 * dbrgdb / (phi_min_vbs + lvds).max(1.0e-18)
            } else {
                -dbrgdb * barg / (phi * sqrt_phi)
            };
            let dgddb2 = if self.mos2_junction_depth > 0.0 && xd > 0.0 {
                let junction_scale = 2.0 / self.mos2_junction_depth;
                let argxs = (1.0 + xd * sarg.value * junction_scale).max(1.0e-18);
                let argxd = (1.0 + xd * barg * junction_scale).max(1.0e-18);
                let args = argxs.sqrt();
                let argd = argxd.sqrt();
                let dasdb2 = -xd
                    * (d2sdb2 + dsrgdb * dsrgdb * xd / (self.mos2_junction_depth * argxs))
                    / (effective_length * args);
                let daddb2 = -xd
                    * (d2bdb2 + dbrgdb * dbrgdb * xd / (self.mos2_junction_depth * argxd))
                    / (effective_length * argd);
                -0.5 * self.gamma * (dasdb2 + daddb2)
            } else {
                0.0
            };
            let [dgdvds, dgdvbs] = gamasd.derivative;
            let dxndvb = 2.0 * dgdvbs * dsrgdb + gamasd.value * d2sdb2 + dgddb2 * sarg.value;
            let dxndvd = dgdvds * dsrgdb;
            let slope = Dual {
                value: thermal_slope,
                derivative: [self.vt * dxndvd, self.vt * dxndvb],
            };
            Some((slope, 1.0 / slope))
        } else {
            None
        }
    }

    #[inline]
    fn level2_short_channel_gamma_dual<const S: usize, const N: usize>(
        &self,
        sarg: Dual<S>,
        barg: Dual<N>,
        effective_length: Value,
        xd: Value,
    ) -> Dual<N> {
        if self.gamma <= 0.0 && self.mos2_substrate_doping <= 0.0 {
            return Dual::constant(self.gamma);
        }

        let mut argss = Dual::<S>::constant(0.0);
        let mut argsd = Dual::<N>::constant(0.0);
        if self.mos2_junction_depth > 0.0 && xd > 0.0 {
            let xws = xd * sarg;
            let xwd = xd * barg;
            let scale = 2.0 / self.mos2_junction_depth;
            let args = (1.0 + xws * scale).max_const(0.0).sqrt();
            let argd = (1.0 + xwd * scale).max_const(0.0).sqrt();
            let length_scale = 0.5 * self.mos2_junction_depth / effective_length;
            argss = length_scale * (args - 1.0);
            argsd = length_scale * (argd - 1.0);
        }

        self.gamma * ((1.0 - argss).widen() - argsd)
    }

    #[inline]
    fn level2_depletion_width_factor(&self) -> Value {
        if self.mos2_substrate_doping <= 0.0 {
            return 0.0;
        }

        let nsub_m3 = self.mos2_substrate_doping * 1.0e6;
        let denom = self.physical_constants.electron_charge * nsub_m3;
        if denom <= 0.0 {
            0.0
        } else {
            ((EPSSIL + EPSSIL) / denom).sqrt()
        }
    }
}

impl Mos2ForwardOperatingPoint {
    #[inline]
    fn from_dual(cdrain: impl Into<Dual3>) -> Self {
        let cdrain = cdrain.into();
        let (gm, gds, gmb) = if cdrain.value.is_finite() {
            (
                cdrain.sanitized_derivative(0),
                cdrain.sanitized_derivative(1),
                cdrain.sanitized_derivative(2),
            )
        } else {
            (0.0, 0.0, 0.0)
        };

        Self { gm, gds, gmb }
    }

    #[inline]
    fn channel_conductance(gds: Value) -> Self {
        Self {
            gm: 0.0,
            gds: if gds.is_finite() { gds } else { 0.0 },
            gmb: 0.0,
        }
    }
}

impl From<Value> for Dual3 {
    #[inline]
    fn from(value: Value) -> Self {
        Self::constant(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn mos2_reference_device() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);
        params.insert("NSUB".to_string(), 2.2e15);
        params.insert("UO".to_string(), 575.0);
        params.insert("UCRIT".to_string(), 49.0e3);
        params.insert("UEXP".to_string(), 0.1);
        params.insert("TOX".to_string(), 0.11e-6);
        params.insert("XJ".to_string(), 2.95e-6);
        params.insert("LD".to_string(), 2.4485e-6);
        params.insert("KP".to_string(), 2.0e-5);
        params.insert("PHI".to_string(), 0.6);

        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4)
            .with_params(&params)
            .with_geometry(30.0e-6, 12.0e-6)
    }

    #[test]
    fn level2_exact_jacobian_matches_centered_difference() {
        let mos = mos2_reference_device();
        let cases = [(1.2, 0.15, -0.02), (3.5, 1.8, -0.35), (2.0, -0.4, -0.1)];

        for (vgs, vds, vbs) in cases {
            let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(vgs, vds, vbs);
            let finite_difference = |dvgs: Value, dvds: Value, dvbs: Value| {
                let step = 1.0e-7;
                let plus =
                    mos.level2_evaluate(vgs + dvgs * step, vds + dvds * step, vbs + dvbs * step);
                let minus =
                    mos.level2_evaluate(vgs - dvgs * step, vds - dvds * step, vbs - dvbs * step);
                (plus.id - minus.id) / (2.0 * step)
            };

            assert_relative(gm, finite_difference(1.0, 0.0, 0.0), 2.0e-5);
            assert_relative(gds, finite_difference(0.0, 1.0, 0.0), 2.0e-5);
            assert_relative(gmb, finite_difference(0.0, 0.0, 1.0), 2.0e-5);
        }
    }

    #[test]
    fn level2_depletion_pmos_jacobian_matches_centered_difference() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);
        params.insert("VTO".to_string(), 0.5);
        params.insert("KP".to_string(), 1.2e-5);
        params.insert("GAMMA".to_string(), 0.6);
        params.insert("PHI".to_string(), 0.6);
        params.insert("TOX".to_string(), 50.0e-9);
        params.insert("NSUB".to_string(), 8.0e14);
        let mos = Mosfet::new_pmos("m1".to_string(), 1, 2, 3, 4)
            .with_params(&params)
            .with_geometry(20.0e-6, 3.0e-6);
        let cases = [
            (-1.2, -0.15, 0.02),
            (-3.0, -1.8, 0.35),
            (0.2, -2.0, 0.1),
            (-2.0, 0.4, 0.1),
        ];

        for (vgs, vds, vbs) in cases {
            let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(vgs, vds, vbs);
            let finite_difference = |dvgs: Value, dvds: Value, dvbs: Value| {
                let step = 1.0e-7;
                let plus =
                    mos.level2_evaluate(vgs + dvgs * step, vds + dvds * step, vbs + dvbs * step);
                let minus =
                    mos.level2_evaluate(vgs - dvgs * step, vds - dvds * step, vbs - dvbs * step);
                (plus.id - minus.id) / (2.0 * step)
            };

            assert_relative(gm, finite_difference(1.0, 0.0, 0.0), 2.0e-5);
            assert_relative(gds, finite_difference(0.0, 1.0, 0.0), 2.0e-5);
            assert_relative(gmb, finite_difference(0.0, 0.0, 1.0), 2.0e-5);
        }
    }

    /// A card with fast surface states, VMAX and a narrow-width DELTA.
    fn surface_state_vmax_device(pmos: bool) -> Mosfet {
        let mut params = HashMap::new();
        for (name, value) in [
            ("LEVEL", 2.0),
            ("VTO", if pmos { -0.988 } else { 0.779 }),
            ("KP", 3.52e-5),
            ("GAMMA", 1.04),
            ("PHI", 0.6),
            ("TOX", 5.0e-8),
            ("NSUB", 1.0e16),
            ("NFS", 1.306e11),
            ("XJ", 3.85e-8),
            ("LD", 1.0e-7),
            ("UO", 400.0),
            ("UCRIT", 999000.0),
            ("UEXP", 0.001001),
            ("VMAX", 32585.3),
            ("NEFF", 0.01001),
            ("DELTA", 1.33),
        ] {
            params.insert(name.to_string(), value);
        }
        let mos = if pmos {
            Mosfet::new_pmos("m1".to_string(), 1, 2, 3, 4)
        } else {
            Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4)
        };
        mos.with_params(&params).with_geometry(22.5e-6, 3.0e-6)
    }

    #[test]
    fn level2_derivative_pass_carries_the_scalar_evaluation() {
        let mut no_doping = mos2_vmax_device();
        no_doping.mos2_substrate_doping = 0.0;
        let devices = [
            mos2_reference_device(),
            mos2_vmax_device(),
            no_doping,
            mcnc_weak_inversion_nmos(),
            surface_state_vmax_device(false),
            surface_state_vmax_device(true),
        ];
        let drains = (0..21)
            .map(|step| -5.0 + 0.5 * step as Value)
            .chain([0.0, 1.0e-11, -1.0e-11, 0.03]);
        let drains: Vec<Value> = drains.collect();
        for mut mos in devices {
            for vbin_cutoff in [true, false] {
                mos.set_level2_vbin_cutoff(vbin_cutoff);
                let p = mos.polarity();
                let constants = mos.level2_constants();
                for gate in (0..25).map(|step| -1.0 + 0.25 * step as Value) {
                    for &drain in &drains {
                        for body in [-3.0, -1.1, -0.2, 0.0, 0.3] {
                            let (vgs, vds, vbs) = (p * gate, p * drain, p * body);
                            let (_, carried) = mos
                                .level2_operating_point_with_evaluation(vgs, vds, vbs, &constants);
                            let scalar = mos.level2_evaluate(vgs, vds, vbs);
                            let bias = (vgs, vds, vbs);
                            assert_eq!(carried.id.to_bits(), scalar.id.to_bits(), "{bias:?}");
                            assert_eq!(carried.region, scalar.region, "{bias:?}");
                            assert_eq!(carried.von.to_bits(), scalar.von.to_bits(), "{bias:?}");
                            assert_eq!(carried.vdsat.to_bits(), scalar.vdsat.to_bits(), "{bias:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn level2_recorded_bias_states_match_a_fresh_evaluation() {
        use crate::device::NonlinearDevice;

        let mut mos = mos2_vmax_device();
        let assert_matches_fresh = |mos: &Mosfet, (vgs, vds, vbs): (Value, Value, Value)| {
            let fresh = mos.level2_evaluate(vgs, vds, vbs);
            let (von, vdsat) = mos.level2_onset_and_saturation(vgs, vds, vbs);
            assert_eq!(von.to_bits(), fresh.von.to_bits());
            assert_eq!(vdsat.to_bits(), fresh.vdsat.to_bits());
        };
        for (vds, vgs, vbs) in [
            (2.0, 1.5, 0.0),
            (0.3, 1.2, -0.5),
            (-1.0, 0.4, -1.0),
            (3.0, 2.5, -0.2),
            (3.0, 2.5, -0.2),
        ] {
            mos.update(&[vds, vgs, 0.0, vbs]);
            let evaluated = (mos.eval_vgs, mos.eval_vds, mos.eval_vbs);
            assert_eq!(
                mos.level2_bias_states[0].bias,
                <[Value; 3]>::from(evaluated)
            );
            assert_matches_fresh(&mos, evaluated);
            assert_matches_fresh(
                &mos,
                (mos.eval_vgs_prev, mos.eval_vds_prev, mos.eval_vbs_prev),
            );
        }

        // A new temperature changes the device law under the same bias.
        let evaluated = (mos.eval_vgs, mos.eval_vds, mos.eval_vbs);
        let before = mos.level2_onset_and_saturation(evaluated.0, evaluated.1, evaluated.2);
        mos.set_temperature(400.0, 300.15);
        assert_matches_fresh(&mos, evaluated);
        let after = mos.level2_onset_and_saturation(evaluated.0, evaluated.1, evaluated.2);
        assert_ne!(after.0, before.0);
    }

    fn mos2_vmax_device() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);
        params.insert("VTO".to_string(), 0.7);
        params.insert("KP".to_string(), 110.0e-6);
        params.insert("GAMMA".to_string(), 0.4);
        params.insert("PHI".to_string(), 0.65);
        params.insert("LAMBDA".to_string(), 0.02);
        params.insert("NSUB".to_string(), 1.0e16);
        params.insert("TOX".to_string(), 50.0e-9);
        params.insert("UO".to_string(), 600.0);
        params.insert("VMAX".to_string(), 1.0e5);
        params.insert("XJ".to_string(), 0.5e-6);

        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4)
            .with_params(&params)
            .with_geometry(10.0e-6, 1.0e-6)
    }

    #[test]
    fn level2_vmax_drain_current_matches_ngspice46() {
        // ngspice-46 oracle (.op, vd#branch): 3.88779e-4 A at 27C for
        // vgs=1.5, vds=2. The velocity-saturated vdsat (Baum quartic)
        // is what pulls the classic value down by ~5%.
        let mos = mos2_vmax_device();
        let eval = mos.level2_evaluate(1.5, 2.0, 0.0);
        assert_relative(eval.id, 3.88779e-4, 1.0e-5);
    }

    #[test]
    fn level2_vmax_small_signal_matches_ngspice46() {
        // In saturation the conductances follow ngspice's CONVENTION, not
        // the true derivative: mos2load.c carries no dvdsat/dvds (the
        // vdsat dependence through the short-channel gamma is deliberately
        // neglected), so a finite-difference check cannot apply here.
        // Oracle: ngspice-46 .op, print @m1[gm] @m1[gds] @m1[gmbs].
        let mos = mos2_vmax_device();
        let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(1.5, 2.0, 0.0);
        assert_relative(gm, 8.231405e-4, 1.0e-6);
        assert_relative(gds, 1.639541e-5, 1.0e-6);
        assert_relative(gmb, 7.948465e-5, 1.0e-6);
    }

    /// Without a body effect the velocity-saturation quartic is the
    /// biquadratic `x^4 + b1 x^2 + d1 = 0`, whose smallest positive root is
    /// closed-form. One of its Ferrari radicands is exactly zero, and across
    /// these biases rounding leaves it on both sides of zero.
    #[test]
    fn level2_vmax_biquadratic_root_is_found_whatever_the_rounding() {
        let (vbin, xv) = (0.7, 2.0);
        for step in 0_i32..=40 {
            let vgsx = 0.9 + 0.05 * Value::from(step);
            for phi in [0.45, 0.5, 0.55, 0.6, 0.65, 0.7] {
                let v1 = vgsx - vbin + phi;
                let b1 = -2.0 * (v1 + xv);
                let d1 = 2.0 * v1 * (phi + xv) - phi * phi;
                let x2 = (-b1 - (b1 * b1 - 4.0 * d1).sqrt()) / 2.0;
                let vdsat = Mosfet::level2_vmax_vdsat(vgsx, vbin, 1.0, 0.0, phi, phi.powf(1.5), xv)
                    .unwrap_or_else(|| panic!("no root at vgs={vgsx} phi={phi}"));
                assert_relative(vdsat, x2 - phi, 1.0e-12);
            }
        }
    }

    /// VMAX with no body effect at 80 C, where the quartic's zero radicand
    /// rounds negative. ngspice-46 and LTspice 26.1.1 agree: 1.1787968e-4 A
    /// (1.2301532e-4 A without VMAX).
    #[test]
    fn level2_vmax_holds_at_a_raised_temperature() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);
        params.insert("VTO".to_string(), 0.7);
        params.insert("TOX".to_string(), 20.0e-9);
        params.insert("UO".to_string(), 500.0);
        params.insert("VMAX".to_string(), 5.0e4);
        params.insert("NEFF".to_string(), 1.0);
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4)
            .with_params(&params)
            .with_geometry(10.0e-6, 2.0e-6);
        mos.set_temperature(353.15, 300.15);
        assert_relative(mos.level2_evaluate(1.5, 2.0, 0.0).id, 1.1787968e-4, 1.0e-6);
        let (id, ..) = mos.level2_operating_point(1.5, 2.0, 0.0);
        assert_relative(id, 1.1787968e-4, 1.0e-6);
    }

    #[test]
    fn level2_vmax_linear_region_jacobian_matches_centered_difference() {
        // Linear-region current never reads vdsat, so the exact-derivative
        // check stays valid there even with VMAX given.
        let mos = mos2_vmax_device();
        let cases = [(1.2, 0.2, -0.2), (2.5, 0.5, -0.5)];

        for (vgs, vds, vbs) in cases {
            let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(vgs, vds, vbs);
            let finite_difference = |dvgs: Value, dvds: Value, dvbs: Value| {
                let step = 1.0e-7;
                let plus =
                    mos.level2_evaluate(vgs + dvgs * step, vds + dvds * step, vbs + dvbs * step);
                let minus =
                    mos.level2_evaluate(vgs - dvgs * step, vds - dvds * step, vbs - dvbs * step);
                (plus.id - minus.id) / (2.0 * step)
            };

            assert_relative(gm, finite_difference(1.0, 0.0, 0.0), 2.0e-4);
            assert_relative(gds, finite_difference(0.0, 1.0, 0.0), 2.0e-4);
            assert_relative(gmb, finite_difference(0.0, 0.0, 1.0), 2.0e-4);
        }
    }

    #[test]
    fn level2_zero_drain_bias_keeps_channel_conductance() {
        let mos = mos2_reference_device();
        let vgs = 2.0;
        let vbs = -0.1;
        let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(vgs, 0.0, vbs);
        let effective_length = mos.level2_effective_length();
        let phi_min_vbs = mos.phi - vbs;
        let sarg = phi_min_vbs.sqrt();
        let factor = 0.125 * mos.mos2_narrow_factor * 2.0 * std::f64::consts::PI * EPSSIL
            / (mos.cox * effective_length * mos.w)
            * effective_length;
        let vbin = mos.vto - mos.gamma * mos.phi.sqrt() + factor * phi_min_vbs;
        let dsrgdb = -0.5 / sarg;
        let (gamasd, _) = mos.level2_short_channel_gamma_with_body_derivative(
            sarg,
            sarg,
            dsrgdb,
            dsrgdb,
            effective_length,
            mos.level2_depletion_width_factor(),
        );
        let vgst = vgs - (vbin + gamasd * sarg);
        let critical_gate_overdrive = mos.mos2_crit_field * 100.0 * EPSSIL / mos.cox;
        let ufact = if vgst > critical_gate_overdrive {
            (critical_gate_overdrive / vgst).powf(mos.mos2_crit_field_exp)
        } else {
            1.0
        };
        let expected = mos.kp * mos.w / effective_length * ufact * (vgs - vbin - gamasd * sarg);

        assert_eq!(gm, 0.0);
        assert_eq!(gmb, 0.0);
        assert!(gds > 0.0, "gds={gds:e}");
        assert_relative(gds, expected, 1.0e-12);
    }

    #[test]
    fn level2_fast_surface_state_subthreshold_branch_is_finite() {
        let mut mos = mos2_reference_device();
        mos.mos2_fast_surface_state_density = 2.0e10;
        let vgs = -0.25;
        let vds = 0.8;
        let vbs = -0.15;

        let eval = mos.level2_evaluate(vgs, vds, vbs);
        let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(vgs, vds, vbs);

        assert!(eval.id.is_finite() && eval.id > 0.0, "id={:e}", eval.id);
        assert!(gm.is_finite() && gm > 0.0, "gm={gm:e}");
        assert!(gds.is_finite(), "gds={gds:e}");
        assert!(gmb.is_finite(), "gmb={gmb:e}");
    }

    /// MCNC 1.25 um NMOS card (LD = -0.168u, NFS = 4.55e12).
    fn mcnc_weak_inversion_nmos() -> Mosfet {
        let mut params = HashMap::new();
        for (name, value) in [
            ("LEVEL", 2.0),
            ("LD", -0.168e-6),
            ("TOX", 241.0e-10),
            ("NSUB", 1.066e16),
            ("VTO", 0.761),
            ("KP", 3.843e-5),
            ("GAMMA", 0.639243),
            ("PHI", 0.31),
            ("UO", 790.0),
            ("UEXP", 4.612355e-2),
            ("UCRIT", 174667.0),
            ("DELTA", 0.0),
            ("VMAX", 177269.0),
            ("XJ", 0.9e-6),
            ("LAMBDA", 0.0),
            ("NFS", 4.55168e12),
            ("NEFF", 4.6883),
        ] {
            params.insert(name.to_string(), value);
        }
        Mosfet::new_nmos("mn3".to_string(), 1, 2, 3, 4)
            .with_params(&params)
            .with_geometry(5.0e-6, 1.0e-6)
    }

    #[test]
    fn level2_negative_lateral_diffusion_lengthens_the_channel() {
        // Reverse-biased in weak inversion. ngspice-46 `show` at vgs=0,
        // vds=-0.6, vbs=-5: id=-1.65272e-8, von=1.34079, vdsat=0.142814.
        // Clamping LD to zero shortens Leff from 1.336u to 1u and gives
        // id=-8.18e-8.
        let eval = mcnc_weak_inversion_nmos().level2_evaluate(0.0, -0.6, -5.0);
        assert_relative(eval.id, -1.65272e-8, 2.0e-3);
        assert_relative(eval.von, 1.34079, 1.0e-4);
        assert_relative(eval.vdsat, 0.142814, 1.0e-4);
    }

    #[test]
    fn level2_zero_vds_weak_inversion_conductance_decays_below_von() {
        // The MODEINITJCT seed bias, vgs=VTO, vds=0, vbs=-1: ngspice-46
        // `show` gives gds=2.60101e-6 with von=1.1141. Dropping
        // exp(argg*(vgs-von)) makes it 2.4e-5.
        let (id, _, gm, gds, _, _) =
            mcnc_weak_inversion_nmos().level2_operating_point(0.761, 0.0, -1.0);
        assert_eq!((id, gm), (0.0, 0.0));
        assert_relative(gds, 2.60101e-6, 2.0e-3);
    }

    fn mos2_punch_through_nmos() -> Mosfet {
        let mut params = HashMap::new();
        for (name, value) in [
            ("LEVEL", 2.0),
            ("VTO", 0.779),
            ("KP", 3.52e-5),
            ("GAMMA", 1.04),
            ("PHI", 0.6),
            ("TOX", 5.0e-8),
            ("NSUB", 1.0e16),
            ("NSS", 0.0),
            ("NFS", 1.306e11),
            ("TPG", 1.0),
            ("XJ", 3.85e-8),
            ("LD", 1.0e-7),
            ("UO", 400.0),
            ("UCRIT", 999000.0),
            ("UEXP", 0.001001),
            ("VMAX", 32585.3),
            ("NEFF", 0.01001),
            ("DELTA", 1.33),
        ] {
            params.insert(name.to_string(), value);
        }

        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4)
            .with_params(&params)
            .with_geometry(1.8e-5, 3.0e-6)
    }

    #[test]
    fn level2_punch_through_output_conductance_matches_centered_difference() {
        // At vgs=5, vds=4.414 the shortened channel falls under the
        // punch-through width, so clfact becomes xwb/(1+(deltal-xld)/xwb)/leff.
        // N_DEV_MOSFET2.C:2452-2457 and mos2load.c scale the channel-length
        // sensitivities by the square of that limited length; scaling them
        // by the unlimited one gave gds=1.6e-5 against a difference of 2.3e-2.
        let mos = mos2_punch_through_nmos();
        let (vgs, vds, vbs) = (5.0, 4.414, 0.0);
        let (_, _, _, gds, _, _) = mos.level2_operating_point(vgs, vds, vbs);
        let step = 1.0e-6;
        let finite_difference = (mos.level2_evaluate(vgs, vds + step, vbs).id
            - mos.level2_evaluate(vgs, vds - step, vbs).id)
            / (2.0 * step);
        assert_relative(gds, finite_difference, 1.0e-3);
    }

    #[test]
    fn level2_cuts_off_at_von_and_at_vbin_only_in_ngspice() {
        // With NFS=0 a reverse body bias opens a window VBIN < VGS <= VON.
        // ngspice cuts off only at VBIN (mos2load.c:676) and runs the window
        // through the strong-inversion equations; QSPICE, LTspice and Xyce
        // (N_DEV_MOSFET2.C:2183-2190) cut off at VON, with no drain current
        // or conductance.
        let mut mos = mos2_vmax_device();
        let (vds, vbs) = (2.5, -2.8);
        let von = mos.level2_evaluate(0.0, vds, vbs).von;
        for vgs in [von - 0.05, von - 1.0e-6] {
            mos.set_level2_vbin_cutoff(false);
            let at_von = mos.level2_evaluate(vgs, vds, vbs);
            assert_eq!(at_von.id, 0.0, "vgs={vgs}");
            assert!(matches!(at_von.region, MosRegion::Cutoff), "vgs={vgs}");
            let (_, _, gm, gds, gmb, _) = mos.level2_operating_point(vgs, vds, vbs);
            assert_eq!((gm, gds, gmb), (0.0, 0.0, 0.0), "vgs={vgs}");

            mos.set_level2_vbin_cutoff(true);
            let ngspice = mos.level2_evaluate(vgs, vds, vbs);
            assert_ne!(ngspice.id, 0.0, "vgs={vgs}");
        }
        // Above VON both cutoffs run the same strong-inversion equations.
        let vgs = von + 0.5;
        mos.set_level2_vbin_cutoff(false);
        let at_von = mos.level2_evaluate(vgs, vds, vbs).id;
        mos.set_level2_vbin_cutoff(true);
        assert_eq!(at_von, mos.level2_evaluate(vgs, vds, vbs).id);
    }

    fn assert_relative(actual: Value, expected: Value, tolerance: Value) {
        let scale = actual.abs().max(expected.abs()).max(1.0e-18);
        assert!(
            (actual - expected).abs() <= tolerance * scale,
            "actual={actual:e} expected={expected:e}"
        );
    }
}
