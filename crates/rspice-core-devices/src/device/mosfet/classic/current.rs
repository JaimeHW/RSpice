use super::*;

/// See [`Mosfet::terminal_channel_derivatives`].
#[inline(always)]
fn terminal_slopes<T: Lanes>(inverse: T::Mask, gm: T, gds: T, gmb: T) -> [T; 4] {
    let sum = gm + gds + gmb;
    Choice::select(inverse, [-gm, sum, -gmb, gds], [gm, gds, gmb, sum])
}

#[inline(always)]
fn finite_or_none<T: Lanes>(value: T) -> T {
    value.kept_where(value.is_finite())
}

/// What the channel equations of a level 1 transistor read of its card.
#[derive(Clone, Copy)]
pub(in crate::device::mosfet::classic) struct Level1Channel<T> {
    pub(in crate::device::mosfet::classic) polarity: T,
    /// The threshold of the card times the polarity.
    pub(in crate::device::mosfet::classic) threshold: T,
    pub(in crate::device::mosfet::classic) gamma: T,
    pub(in crate::device::mosfet::classic) phi: T,
    pub(in crate::device::mosfet::classic) sqrt_phi: T,
    pub(in crate::device::mosfet::classic) lambda: T,
    pub(in crate::device::mosfet::classic) beta: T,
}

/// A level 1 channel at a bias.
#[derive(Clone, Copy)]
pub(in crate::device::mosfet::classic) struct Level1Point<T: Lanes> {
    pub(in crate::device::mosfet::classic) conducts: T::Mask,
    pub(in crate::device::mosfet::classic) saturates: T::Mask,
    pub(in crate::device::mosfet::classic) id: T,
    /// The slopes gm, gds, gmb and gss at the terminals.
    pub(in crate::device::mosfet::classic) slopes: [T; 4],
    /// The onset and saturation voltages.
    pub(in crate::device::mosfet::classic) onset: (T, T),
}

impl<T: Lanes> Level1Channel<T> {
    /// Onset in the effective source frame.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn onset(&self, vds: T, vbs: T) -> T {
        let p = self.polarity;
        let (vds, vbs) = (p * vds, p * vbs);
        let body = T::select(T::all(0.0).at_most(vds), vbs, vbs - vds);
        self.threshold_at(body).0
    }

    #[inline(always)]
    fn threshold_at(&self, body: T) -> (T, T) {
        crate::device::semiconductor::mos1_threshold(
            self.threshold,
            self.gamma,
            self.phi,
            self.sqrt_phi,
            body,
        )
    }

    /// The channel at finite branch voltages.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn at(&self, [vgs, vds, vbs]: [T; 3]) -> Level1Point<T> {
        let of = T::all;
        let zero = of(0.0);
        let (p, beta) = (self.polarity, self.beta);
        let (vgs_m, vds_m, vbs_m) = (p * vgs, p * vds, p * vbs);
        let forward = zero.at_most(vds_m);
        let mode = T::select(forward, of(1.0), of(-1.0));
        let vdshere = vds_m * mode;
        // Of the end the channel fills from.
        let body = T::select(forward, vbs_m, vbs_m - vds_m);
        let gate = T::select(forward, vgs_m, vgs_m - vds_m);

        let (von, body_slope) = self.threshold_at(body);
        let vgst = gate - von;
        let conducts = vgst.is_finite() & zero.below(vgst);
        let saturates = vgst.at_most(vdshere);
        let (id, slopes) = choose!(
            T: conducts,
            {
                let betap = beta * (of(1.0) + self.lambda * vdshere);
                let [cdrain, gm, gds] = choose!(
                    T: saturates,
                    [
                        of(0.5) * betap * vgst * vgst,
                        betap * vgst,
                        of(0.5) * self.lambda * beta * vgst * vgst,
                    ],
                    {
                        let mean = vgst - of(0.5) * vdshere;
                        [
                            betap * vdshere * mean,
                            betap * vdshere,
                            betap * (vgst - vdshere) + self.lambda * beta * vdshere * mean,
                        ]
                    },
                );
                let gmb = gm * body_slope;
                let [gm, gds, gmb, gss] = terminal_slopes(!forward, gm, gds, gmb);
                (
                    finite_or_none(p * mode * cdrain),
                    [
                        finite_or_none(gm),
                        finite_or_none(gds),
                        finite_or_none(gmb),
                        gss,
                    ],
                )
            },
            (zero, [zero; 4]),
        );
        Level1Point {
            conducts,
            saturates,
            id,
            slopes,
            onset: (von, vgst.max(zero)),
        }
    }
}

impl Mosfet {
    /// Retain both channel diagonals before changing reference terminals.
    /// In inverse mode the source diagonal is the intrinsic output slope;
    /// reconstructing it as gm + gds + gmb can lose it beside a large gm.
    #[inline]
    pub(in crate::device::mosfet::classic) fn terminal_channel_derivatives(
        inverse: bool,
        gm: Value,
        gds: Value,
        gmb: Value,
    ) -> (Value, Value, Value, Value) {
        let [gm, gds, gmb, gss] = terminal_slopes(inverse, gm, gds, gmb);
        (gm, gds, gmb, gss)
    }

    /// Voltages with intrinsic source/drain swapped.
    ///
    /// (Vgs', Vds', Vbs') correspond to using original drain as intrinsic source:
    /// - Vgs' = Vgs - Vds = Vg - Vd
    /// - Vds' = -Vds = Vs - Vd
    /// - Vbs' = Vbs - Vds = Vb - Vd
    pub(in crate::device::mosfet::classic) fn reverse_voltages(
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value, Value) {
        (vgs - vds, -vds, vbs - vds)
    }

    pub(in crate::device::mosfet::classic) fn legacy_bsim_current(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion) {
        let Some(legacy) = &self.legacy_bsim_sized else {
            // Construction rejects failed sizing. Preserve invalid evidence
            // if an internally assembled device nevertheless reaches a load.
            return (Value::NAN, MosRegion::Cutoff);
        };
        if !vgs.is_finite() || !vds.is_finite() || !vbs.is_finite() {
            return (0.0, MosRegion::Cutoff);
        }

        let p = self.polarity();
        let vgs_m = p * vgs;
        let vds_m = p * vds;
        let vbs_m = p * vbs;
        let (current, region, mode) = if vds_m >= 0.0 {
            let (current, region) = legacy.evaluate(vgs_m, vds_m, vbs_m);
            (current, region, 1.0)
        } else {
            let (current, region) = legacy.evaluate(vgs_m - vds_m, -vds_m, vbs_m - vds_m);
            (current, region, -1.0)
        };
        let current = if current.is_finite() { current } else { 0.0 };

        (
            p * mode * current * self.multiplicity,
            Self::legacy_region_to_mos(region),
        )
    }

    pub(in crate::device::mosfet::classic) fn legacy_bsim_linearized_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value) {
        if !vgs.is_finite() || !vds.is_finite() || !vbs.is_finite() {
            return (0.0, MosRegion::Cutoff, 0.0, 0.0, 0.0, 0.0);
        }

        let (id, region) = self.legacy_bsim_current(vgs, vds, vbs);
        let derivative = |dvgs: Value, dvds: Value, dvbs: Value, step: Value| -> Value {
            if step <= 0.0 || !step.is_finite() {
                return 0.0;
            }
            let (plus, _) =
                self.legacy_bsim_current(vgs + dvgs * step, vds + dvds * step, vbs + dvbs * step);
            let (minus, _) =
                self.legacy_bsim_current(vgs - dvgs * step, vds - dvds * step, vbs - dvbs * step);
            let slope = (plus - minus) / (2.0 * step);
            if slope.is_finite() { slope } else { 0.0 }
        };

        let gm_step = 1.0e-6 * vgs.abs().max(1.0);
        let gds_step = 1.0e-6 * vds.abs().max(1.0);
        let gmb_step = 1.0e-6 * vbs.abs().max(1.0);
        let gm = derivative(1.0, 0.0, 0.0, gm_step);
        let gds = derivative(0.0, 1.0, 0.0, gds_step);
        let gmb = derivative(0.0, 0.0, 1.0, gmb_step);
        (id, region, gm, gds, gmb, gm + gds + gmb)
    }

    pub(in crate::device::mosfet::classic) fn legacy_region_to_mos(
        region: LegacyBsimRegion,
    ) -> MosRegion {
        match region {
            LegacyBsimRegion::Cutoff => MosRegion::Cutoff,
            LegacyBsimRegion::Linear => MosRegion::Linear,
            LegacyBsimRegion::Saturation => MosRegion::Saturation,
        }
    }

    /// Determine operating region and calculate drain current
    pub(in crate::device::mosfet::classic) fn calculate_id(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion) {
        if self.legacy_bsim_model.is_some() {
            return self.legacy_bsim_current(vgs, vds, vbs);
        }

        if self.level == 6 {
            return self.calculate_id_level6(vgs, vds, vbs);
        }

        if self.level == 1 {
            let (id, region, _, _, _, _) = self.level1_operating_point(vgs, vds, vbs);
            return (id, region);
        }

        if self.level == 2 {
            let eval = self.level2_evaluate(vgs, vds, vbs);
            return (eval.id, eval.region);
        }

        if self.uses_mos3_core() {
            return self.calculate_id_mos3(vgs, vds, vbs);
        }

        // Superimpose forward and reverse-oriented channel currents to preserve
        // source/drain symmetry while maintaining smooth behavior around Vds = 0.
        let (id_forward, region_forward) = self.calculate_id_forward(vgs, vds, vbs);

        let (vgs_rev, vds_rev, vbs_rev) = Self::reverse_voltages(vgs, vds, vbs);
        let (id_reverse_fwd, region_reverse) = self.calculate_id_forward(vgs_rev, vds_rev, vbs_rev);
        let id = id_forward - id_reverse_fwd;

        // Region is used for reporting only; choose the dominant orientation.
        let region = if id_forward.abs() >= id_reverse_fwd.abs() {
            region_forward
        } else {
            region_reverse
        };

        (id, region)
    }

    /// Ngspice MOS1 channel law with a consistent analytic Jacobian.
    ///
    /// The Level-1 path follows the Shichman-Hodges block in
    /// `mos1load.c`: polarity folding, explicit normal/inverse mode
    /// selection, body-effect onset voltage, and the original analytic
    /// derivatives transformed back to the instance terminal orientation.
    /// The forward-body continuation uses its exact threshold derivative.
    pub(in crate::device::mosfet::classic) fn level1_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value) {
        let phi = self.phi;
        let sqrt_phi = phi.sqrt();
        let effective_length = self.l - 2.0 * self.ld;
        let beta = self.kp * self.w / effective_length * self.multiplicity;
        self.level1_operating_point_with_constants(vgs, vds, vbs, sqrt_phi, beta)
            .0
    }

    /// The transistor's card as a level 1 channel reads it.
    #[inline]
    pub(in crate::device::mosfet::classic) fn level1_channel(
        &self,
        sqrt_phi: Value,
        beta: Value,
    ) -> Level1Channel<Value> {
        let polarity = self.polarity();
        Level1Channel {
            polarity,
            threshold: polarity * self.vto,
            gamma: self.gamma,
            phi: self.phi,
            sqrt_phi,
            lambda: self.lambda,
            beta,
        }
    }

    /// The channel's operating point, and the onset and saturation voltages it
    /// was found with, as [`Self::classic_meyer_state`] gives them. An
    /// undefined bias has none.
    #[inline]
    pub(in crate::device::mosfet::classic) fn level1_operating_point_with_constants(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        sqrt_phi: Value,
        beta: Value,
    ) -> (ChannelPoint, ChannelOnset) {
        const CUTOFF: ChannelPoint = (0.0, MosRegion::Cutoff, 0.0, 0.0, 0.0, 0.0);
        if !vgs.is_finite() || !vds.is_finite() || !vbs.is_finite() {
            return (CUTOFF, None);
        }
        let point = self.level1_channel(sqrt_phi, beta).at([vgs, vds, vbs]);
        let region = MosRegion::of(point.conducts, point.saturates);
        let [gm, gds, gmb, gss] = point.slopes;
        ((point.id, region, gm, gds, gmb, gss), Some(point.onset))
    }

    pub(in crate::device::mosfet::classic) fn calculate_id_forward(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion) {
        if self.level == 6 {
            self.calculate_id_level6(vgs, vds, vbs)
        } else if self.uses_mos3_core() {
            self.calculate_id_mos3(vgs, vds, vbs)
        } else if self.level >= 3 {
            self.calculate_id_bsim3(vgs, vds, vbs)
        } else {
            self.calculate_id_level1(vgs, vds, vbs)
        }
    }

    /// Level 1 (Shichman-Hodges) drain current calculation with C1 continuous transitions
    ///
    /// Uses smooth blending between regions to ensure continuous first derivatives,
    /// which is critical for Newton-Raphson convergence.
    pub(in crate::device::mosfet::classic) fn calculate_id_level1(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion) {
        let p = self.polarity();
        let vgs_eff = p * vgs;
        let vds_eff = smooth_positive(p * vds, VDS_SMOOTHING); // Ensure positive Vds
        let vth = self.vth(vbs);

        // Gate overdrive with smooth cutoff transition
        // vgt_smooth ≈ 0 when vgs < vth, ≈ (vgs - vth) when vgs > vth
        let vgt_raw = vgs_eff - vth;
        let vgt = smooth_positive(vgt_raw, SMOOTH_VOLTAGE);

        // Determine effective region for reporting (but calculations are smooth)
        let region = if vgt_raw <= -SMOOTH_VOLTAGE {
            MosRegion::Cutoff
        } else if vds_eff < vgt - SMOOTH_VOLTAGE {
            MosRegion::Linear
        } else {
            MosRegion::Saturation
        };

        // Smooth saturation voltage: Vdsat = min(Vgt, Vds) but smooth
        // This naturally blends linear and saturation regions
        let vdsat = smooth_min(vgt, vds_eff, SMOOTH_VOLTAGE);

        // Unified current equation that smoothly transitions between regions:
        // In linear: Id = beta * (Vgt * Vds - Vds²/2)
        // In saturation: Id = beta/2 * Vgt² (when Vds = Vgt)
        //
        // Using Vdsat as the effective drain voltage gives us both:
        // Id = beta * (Vgt * Vdsat - Vdsat²/2) * (1 + lambda * Vds)
        let id_core = self.beta() * (vgt * vdsat - 0.5 * vdsat * vdsat);
        let id = p * id_core * (1.0 + self.lambda * vds_eff);

        (id, region)
    }

    /// Simplified short-channel fallback current.
    /// Includes:
    /// - Mobility degradation due to vertical electric field
    /// - Velocity saturation
    /// - Drain-Induced Barrier Lowering (DIBL)
    /// - Channel length modulation
    ///
    /// Simplified short-channel fallback current with C1 continuous transitions.
    pub(in crate::device::mosfet::classic) fn calculate_id_bsim3(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion) {
        let p = self.polarity();
        let vgs_eff = p * vgs;
        let vds_eff = smooth_positive(p * vds, VDS_SMOOTHING);
        let vbs_eff = p * vbs;

        // DIBL: threshold voltage reduction with drain bias (smooth minimum for Vth)
        let vth_dibl = self.vth(vbs) - self.eta0 * vds_eff - self.etab * vbs_eff * vds_eff;
        let vth = smooth_max(vth_dibl, 0.1, SMOOTH_VOLTAGE);

        // Gate overdrive with smooth transition
        let vgt_raw = vgs_eff - vth;
        let vgt = smooth_positive(vgt_raw, SMOOTH_VOLTAGE);

        // Subthreshold current blended smoothly with above-threshold current
        let vt = 0.0259; // Thermal voltage at 300K
        let n = self.nfactor;
        // Smooth blend factor: 0 when well above threshold, 1 when below
        let subthreshold_blend = 1.0 - smooth_step(vgt_raw, SMOOTH_VOLTAGE);
        let i_sub = 1e-12 * (vgt_raw.min(100.0 * vt) / (n * vt)).exp().min(1e6);

        // Mobility degradation (vertical field effect)
        let eeff = vgt / 6e-9; // Assume tox = 6nm
        let mobility = self.u0 / (1.0 + self.ua * eeff + self.ub * eeff * eeff);

        // Effective beta with mobility degradation
        let beta_eff = mobility * 1e-4 * self.cox * self.wl_ratio() * self.multiplicity;

        // Saturation voltage with velocity saturation (smooth formulation)
        let vsat_over_l = self.vsat / self.l;
        let mu_m2 = mobility * 1e-4;
        let vdsat_vel = vgt / (1.0 + vgt / (self.l * vsat_over_l / mu_m2).max(1e-6));

        // Smooth min between Vds and Vdsat for unified linear/saturation
        let vdsat = smooth_min(vdsat_vel, vds_eff, SMOOTH_VOLTAGE);

        // Channel length modulation (smooth)
        let vds_over_vdsat = vds_eff / vdsat_vel.max(1e-6);
        let clm_arg = smooth_positive(vds_over_vdsat - 1.0, 0.01);
        let clm = 1.0 + self.pclm * clm_arg.ln_1p();

        // Unified current equation
        let id_above = beta_eff * (vgt * vdsat - 0.5 * vdsat * vdsat) * clm;

        // Blend subthreshold and above-threshold currents
        let id = p * (subthreshold_blend * i_sub + (1.0 - subthreshold_blend) * id_above);

        // Region determination (for reporting only)
        let region = if vgt_raw <= -SMOOTH_VOLTAGE {
            MosRegion::Cutoff
        } else if vds_eff < vdsat_vel - SMOOTH_VOLTAGE {
            MosRegion::Linear
        } else {
            MosRegion::Saturation
        };

        (id, region)
    }

    /// Source-matched ngspice MOS6 operating point.
    ///
    /// The Level-6 implementation follows the ngspice `mos6load.c` equations:
    /// - polarity-folded model-space voltages
    /// - explicit normal/inverse mode selection from `Vds`
    /// - `vgon`, `vdsat`, `idsat`, and linear-region backoff
    /// - direct inverse-mode Jacobian transform back into original variables
    pub(in crate::device::mosfet::classic) fn level6_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value) {
        let p = self.polarity();
        let vgs_m = p * vgs;
        let vds_m = p * vds;
        let vbs_m = p * vbs;
        let vbd_m = vbs_m - vds_m;
        let vgd_m = vgs_m - vds_m;

        let mode = if vds_m >= 0.0 { 1.0 } else { -1.0 };
        let vdshere = vds_m * mode;
        let vbsvbd = if mode > 0.0 { vbs_m } else { vbd_m };
        let vg_active = if mode > 0.0 { vgs_m } else { vgd_m };

        let phi = self.phi.max(1e-12);
        let sqrt_phi = phi.sqrt();
        let sarg1 = if vbsvbd <= 0.0 {
            (phi - vbsvbd).max(0.0).sqrt()
        } else {
            (sqrt_phi - vbsvbd / (2.0 * sqrt_phi.max(1e-12))).max(0.0)
        };

        let von = p * self.vto + self.gamma * (sarg1 - sqrt_phi)
            - self.gamma1 * vbsvbd
            - self.sigma * vdshere;
        let vgon = vg_active - von;
        if !vgon.is_finite() || vgon <= 0.0 {
            return (0.0, MosRegion::Cutoff, 0.0, 0.0, 0.0, 0.0);
        }

        let vonbm = if sarg1 <= 0.0 {
            // Only the square-root term clamps. VON still contains -GAMMA1 * Vbs.
            self.gamma1
        } else if vbsvbd <= 0.0 {
            self.gamma1 + self.gamma / (2.0 * sarg1)
        } else {
            self.gamma1 + self.gamma / (2.0 * sqrt_phi.max(1e-12))
        };

        let betac = self.kc * self.w / self.level6_effective_length() * self.multiplicity;
        let vdsat = self.kv * vgon.powf(self.nv);
        let idsat = betac * vgon.powf(self.nc);
        let lambda = self.lambda0 - self.lambda1 * vbsvbd;

        let mut region = MosRegion::Saturation;
        let mut cdrain = idsat * (1.0 + lambda * vdshere);
        let mut gm_model = cdrain * self.nc / vgon;
        let mut gds_model = gm_model * self.sigma + idsat * lambda;
        let mut gmb_model = gm_model * vonbm - idsat * self.lambda1 * vdshere;

        if vdsat > vdshere {
            region = MosRegion::Linear;
            let vdst = vdshere / vdsat;
            let vdst2 = (2.0 - vdst) * vdst;
            let shape_slope = 2.0 - 2.0 * vdst;
            // Differentiate u^NC * t * (2 - t), t proportional to u^-NV,
            // with u the gate overdrive. When NC = NV, the linear terms
            // cancel exactly and the gate slope is proportional to t^2.
            let exponent = (self.nc - self.nv) * shape_slope + self.nc * vdst;
            gm_model = (cdrain * vdst / vgon) * exponent;
            gds_model =
                gm_model * self.sigma + idsat * lambda * vdst2 + cdrain * shape_slope / vdsat;
            gmb_model = gm_model * vonbm - idsat * self.lambda1 * vdshere * vdst2;
            cdrain *= vdst2;
        }

        let id = p * mode * cdrain;
        let (gm, gds, gmb, gss) =
            Self::terminal_channel_derivatives(mode < 0.0, gm_model, gds_model, gmb_model);

        let sanitize = |value: Value| if value.is_finite() { value } else { 0.0 };
        (
            sanitize(id),
            region,
            sanitize(gm),
            sanitize(gds),
            sanitize(gmb),
            gss,
        )
    }

    pub(in crate::device::mosfet::classic) fn calculate_id_level6(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion) {
        let (id, region, _, _, _, _) = self.level6_operating_point(vgs, vds, vbs);
        (id, region)
    }

    /// Calculate (gm, gds, gmb) including both forward and reverse-oriented
    /// channel contributions for source/drain symmetry.
    ///
    /// Levels 1/2/3/6 and the legacy BSIM ports use their model-specific
    /// linearizations. Unsupported simplified levels such as LEVEL=7
    /// differentiate the exact composed current the residual stamps, so their
    /// Jacobian is consistent with `calculate_id` by construction.
    pub(in crate::device::mosfet::classic) fn small_signal(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value, Value) {
        if self.legacy_bsim_model.is_some() {
            let (_, _, gm, gds, gmb, _) =
                self.legacy_bsim_linearized_operating_point(vgs, vds, vbs);
            return (gm, gds, gmb);
        }

        if self.level == 6 {
            let (_, _, gm, gds, gmb, _) = self.level6_operating_point(vgs, vds, vbs);
            return (gm, gds, gmb);
        }

        if self.level == 2 {
            let (_, _, gm, gds, gmb, _) = self.level2_operating_point(vgs, vds, vbs);
            return (gm, gds, gmb);
        }

        if self.uses_mos3_core() {
            return self.mos3_terminal_small_signal(vgs, vds, vbs);
        }

        if self.level == 1 {
            let (_, _, gm, gds, gmb, _) = self.level1_operating_point(vgs, vds, vbs);
            return (gm, gds, gmb);
        }

        // Unsupported simplified fallthroughs: differentiate the exact
        // composed current the residual stamps so the Jacobian is consistent
        // with `calculate_id` by construction. The closed-form expressions
        // previously used here were Level-1 formulas that ignored mobility
        // degradation, velocity saturation, CLM, and subthreshold conduction,
        // so Newton iterated against wrong slopes and AC linearization was
        // wrong. `calculate_id` is C1-smooth with blending widths >= 0.01 V,
        // so a 1 uV central difference sits well inside the smooth regions.
        const FD_STEP: Value = 1.0e-6;
        let id_at = |vgs: Value, vds: Value, vbs: Value| self.calculate_id(vgs, vds, vbs).0;
        let half = 0.5 / FD_STEP;
        let gm = (id_at(vgs + FD_STEP, vds, vbs) - id_at(vgs - FD_STEP, vds, vbs)) * half;
        let gds = (id_at(vgs, vds + FD_STEP, vbs) - id_at(vgs, vds - FD_STEP, vbs)) * half;
        let gmb = (id_at(vgs, vds, vbs + FD_STEP) - id_at(vgs, vds, vbs - FD_STEP)) * half;

        let sanitize = |g: Value| if g.is_finite() { g } else { 0.0 };
        // Keep a tiny output-conductance floor for Newton conditioning, as
        // the previous path did.
        (sanitize(gm), sanitize(gds).max(1e-12), sanitize(gmb))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn mos1_forward_body_current_derivatives_follow_the_continued_threshold() {
        for p in [1.0, -1.0] {
            let mut mos = if p > 0.0 {
                Mosfet::new_nmos("M1".into(), 1, 2, 0, 3)
            } else {
                Mosfet::new_pmos("M1".into(), 1, 2, 0, 3)
            };
            mos.vto = p;
            mos.gamma = 0.4;
            mos.phi = 0.6;
            mos.kp = 1e-3;
            mos.lambda = 0.1;
            for inverse in [false, true] {
                for active_vbs in [-0.5, 0.2, 1.1, 1.3] {
                    for vd in [0.1, 2.0] {
                        let (vgs, vds, vbs) = if inverse {
                            (p * (1.4 - vd), -p * vd, p * (active_vbs - vd))
                        } else {
                            (p * 1.4, p * vd, p * active_vbs)
                        };
                        let (_, _, gm, gds, gmb, _) = mos.level1_operating_point(vgs, vds, vbs);
                        for (axis, expected) in [(0, gm), (1, gds), (2, gmb)] {
                            let mut hi = [vgs, vds, vbs];
                            let mut lo = hi;
                            hi[axis] += 1e-6;
                            lo[axis] -= 1e-6;
                            let actual = (mos.level1_operating_point(hi[0], hi[1], hi[2]).0
                                - mos.level1_operating_point(lo[0], lo[1], lo[2]).0)
                                / 2e-6;
                            assert!(
                                (actual - expected).abs() < 1e-9 * expected.abs().max(1e-3),
                                "p={p} inverse={inverse} Vbs={active_vbs} Vds={vd} axis={axis}: {actual:e} vs {expected:e}"
                            );
                        }
                    }
                }
            }
            mos.gamma = 0.0;
            mos.phi = Value::MAX;
            let expected = mos.level1_operating_point(p * 1.4, p * 2.0, 0.0);
            let actual = mos.level1_operating_point(p * 1.4, p * 2.0, -p * Value::MAX);
            assert_eq!(
                actual, expected,
                "disabled body effect must ignore its terminal bias"
            );
        }
    }

    fn simplified_nmos() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("VTO".to_string(), 0.6);
        params.insert("KP".to_string(), 120e-6);
        params.insert("GAMMA".to_string(), 0.4);
        params.insert("PHI".to_string(), 0.7);
        params.insert("LAMBDA".to_string(), 0.02);
        // This fixture exercises the opt-in simplified short-channel path,
        // whose current law uses oxide capacitance. Keep that input explicit
        // now that Berkeley MOS1 correctly has no implicit TOX.
        params.insert("TOX".to_string(), 100.0e-9);
        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0)
            .with_level(7)
            .with_params(&params)
    }

    fn level3_nmos() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("VTO".to_string(), 0.6);
        params.insert("KP".to_string(), 120e-6);
        params.insert("GAMMA".to_string(), 0.4);
        params.insert("PHI".to_string(), 0.7);
        params.insert("LAMBDA".to_string(), 0.02);
        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0)
            .with_level(3)
            .with_params(&params)
    }

    fn mos3_oracle_nmos() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("W".to_string(), 12.0e-6);
        params.insert("L".to_string(), 1.2e-6);
        params.insert("VTO".to_string(), 0.72);
        params.insert("KP".to_string(), 55.0e-6);
        params.insert("GAMMA".to_string(), 0.62);
        params.insert("PHI".to_string(), 0.68);
        params.insert("TOX".to_string(), 22.0e-9);
        params.insert("LD".to_string(), 0.08e-6);
        params.insert("ETA".to_string(), 0.18);
        params.insert("THETA".to_string(), 0.05);
        params.insert("KAPPA".to_string(), 0.35);
        params.insert("NFS".to_string(), 8.0e11);
        params.insert("VMAX".to_string(), 8.0e4);
        params.insert("XJ".to_string(), 0.18e-6);
        params.insert("DELTA".to_string(), 0.22);
        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0)
            .with_level(3)
            .with_params(&params)
    }

    fn mos3_oracle_pmos() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("W".to_string(), 18.0e-6);
        params.insert("L".to_string(), 1.5e-6);
        params.insert("VTO".to_string(), -0.82);
        params.insert("KP".to_string(), 32.0e-6);
        params.insert("GAMMA".to_string(), 0.55);
        params.insert("PHI".to_string(), 0.7);
        params.insert("TOX".to_string(), 24.0e-9);
        params.insert("LD".to_string(), 0.06e-6);
        params.insert("ETA".to_string(), 0.12);
        params.insert("THETA".to_string(), 0.04);
        params.insert("KAPPA".to_string(), 0.28);
        params.insert("NFS".to_string(), 5.0e11);
        params.insert("VMAX".to_string(), 7.0e4);
        params.insert("XJ".to_string(), 0.2e-6);
        params.insert("DELTA".to_string(), 0.18);
        Mosfet::new_pmos("m1".to_string(), 1, 2, 3, 0)
            .with_level(3)
            .with_params(&params)
    }

    fn mos3_alpha_nmos() -> Mosfet {
        let mut params = HashMap::new();
        params.insert("W".to_string(), 8.0e-6);
        params.insert("L".to_string(), 0.6e-6);
        params.insert("VTO".to_string(), 0.68);
        params.insert("KP".to_string(), 70.0e-6);
        params.insert("GAMMA".to_string(), 0.58);
        params.insert("PHI".to_string(), 0.68);
        params.insert("TOX".to_string(), 18.0e-9);
        params.insert("NSUB".to_string(), 1.0e16);
        params.insert("LD".to_string(), 0.04e-6);
        params.insert("ETA".to_string(), 0.22);
        params.insert("THETA".to_string(), 0.07);
        params.insert("KAPPA".to_string(), 0.42);
        params.insert("NFS".to_string(), 7.0e11);
        params.insert("VMAX".to_string(), 0.0);
        params.insert("XJ".to_string(), 0.12e-6);
        params.insert("DELTA".to_string(), 0.24);
        Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0)
            .with_level(3)
            .with_params(&params)
    }

    fn assert_small_signal_matches_state_transform(
        m: &Mosfet,
        bias: (Value, Value, Value),
        label: &str,
    ) {
        let (vgs, vds, vbs) = bias;
        let state = m.mos3_state(vgs, vds, vbs);
        let p = m.polarity();
        let vds_m = p * vds;
        let expected = if vds_m >= 0.0 {
            (state.gm, state.gds, state.gmb)
        } else {
            (-state.gm, state.gm + state.gds + state.gmb, -state.gmb)
        };
        let (gm, gds, gmb) = m.small_signal(vgs, vds, vbs);
        let values = [
            ("gm", gm, expected.0),
            ("gds", gds, expected.1),
            ("gmb", gmb, expected.2),
        ];
        for (name, got, want) in values {
            let tol = 1.0e-14 * want.abs().max(got.abs()).max(1.0);
            assert!(
                (got - want).abs() <= tol,
                "{label} {name} terminal transform mismatch: \
                 got={got:.12e} expected={want:.12e} tol={tol:.12e}"
            );
        }
    }

    #[test]
    fn level3_native_current_uses_mos3_state_for_inverse_bias() {
        let m = level3_nmos();
        let (vgs, vds, vbs) = (0.9, -0.7, -0.2);
        let state = m.mos3_state(vgs, vds, vbs);

        let (actual_id, actual_region) = m.calculate_id(vgs, vds, vbs);

        assert_eq!(actual_region, state.region);
        assert!(
            (actual_id - state.ids).abs() <= 1.0e-18,
            "LEVEL=3 current must come from native MOS3 state: actual={actual_id:.12e} \
             state={:.12e}",
            state.ids
        );
        assert!(
            actual_id <= 0.0,
            "inverse-mode NMOS current should be negative"
        );
    }

    #[test]
    fn level3_small_signal_uses_terminal_state_transform() {
        let cases = [
            ("nmos normal", mos3_oracle_nmos(), (3.0, 2.5, -0.6)),
            ("pmos normal", mos3_oracle_pmos(), (-2.4, -2.8, 0.3)),
            ("nmos inverse", mos3_oracle_nmos(), (0.9, -0.7, -0.2)),
            ("weak alpha clm", mos3_alpha_nmos(), (-0.9, 2.2, -0.4)),
        ];

        for (label, mos, bias) in cases {
            assert_small_signal_matches_state_transform(&mos, bias, label);
        }
    }

    #[test]
    fn level3_xyce_clm_output_derivative_matches_current() {
        let mut mos = mos3_alpha_nmos();
        mos.set_body_junction_model(MosBodyJunctionModel::XyceClassicLinearizedReverse);
        let (vgs, vds, vbs) = (1.8, 2.2, -0.4);
        let state = mos.mos3_state(vgs, vds, vbs);
        // The bias is below VDSAT, where Xyce 7.10's MOSFET3 applies no
        // channel-length modulation (N_DEV_MOSFET3.C:2201). Xyce's own DC
        // sweep of this card gives I(VD) = -2.91205003e-3 / -2.91233890e-3 A
        // at VD = 2.2 -/+ 1e-4 V, a slope of 1.44435e-3 S. ngspice continues
        // CLM below VDSAT, so its branch is intentionally different; the
        // dialect selector must not collapse the two paths.
        let expected_xyce_gds: Value = 1.444_353_885_119e-3;
        let tolerance = 1.0e-12 * expected_xyce_gds.abs().max(1.0e-12);
        assert!(
            (state.gds - expected_xyce_gds).abs() <= tolerance,
            "MOS3 Xyce CLM gds mismatch: actual={:.12e} expected={:.12e} tolerance={:.12e}",
            state.gds,
            expected_xyce_gds,
            tolerance
        );

        let mut ngspice = mos3_alpha_nmos();
        ngspice.set_body_junction_model(MosBodyJunctionModel::NgspiceReverseClamp);
        let ngspice_gds = ngspice.mos3_state(vgs, vds, vbs).gds;
        assert!(
            (state.gds - ngspice_gds).abs() > 1.0e-6,
            "Xyce and ngspice MOS3 CLM derivatives must remain distinct"
        );
    }

    /// The simplified short-channel path must report derivatives consistent
    /// with the current it stamps: gm = dId/dVgs, gds = dId/dVds, and
    /// gmb = dId/dVbs of `calculate_id`. The closed-form Level-1 expressions
    /// this replaced violated that for any card where mobility degradation,
    /// velocity saturation, CLM, or subthreshold conduction mattered.
    #[test]
    fn simplified_path_small_signal_matches_current_derivatives() {
        let m = simplified_nmos();
        // Saturation, triode, subthreshold, body-biased, and reverse-mode.
        let bias_points = [
            (1.5, 1.2, 0.0),
            (1.5, 0.2, 0.0),
            (0.3, 1.0, 0.0),
            (1.2, 0.8, -0.5),
            (0.9, -0.7, -0.2),
        ];
        let h = 1e-4;
        for (vgs, vds, vbs) in bias_points {
            let (gm, gds, gmb) = m.small_signal(vgs, vds, vbs);
            let gm_ref = (m.calculate_id(vgs + h, vds, vbs).0
                - m.calculate_id(vgs - h, vds, vbs).0)
                / (2.0 * h);
            let gds_ref = (m.calculate_id(vgs, vds + h, vbs).0
                - m.calculate_id(vgs, vds - h, vbs).0)
                / (2.0 * h);
            let gmb_ref = (m.calculate_id(vgs, vds, vbs + h).0
                - m.calculate_id(vgs, vds, vbs - h).0)
                / (2.0 * h);
            for (got, want, name) in [
                (gm, gm_ref, "gm"),
                (gds, gds_ref, "gds"),
                (gmb, gmb_ref, "gmb"),
            ] {
                let tol = 1e-3 * want.abs().max(1e-9);
                assert!(
                    (got - want).abs() <= tol,
                    "{name} inconsistent at (vgs={vgs}, vds={vds}, vbs={vbs}): \
                     got {got:.6e}, derivative of calculate_id is {want:.6e}"
                );
            }
        }
    }
}
