use super::*;

const DEFAULT_MOS_CHANNEL_LENGTH: Value = 1.0e-4;
const DEFAULT_MOS_CHANNEL_WIDTH: Value = 1.0e-4;

/// A step of a transistor's branch voltages as the limiters take it: fetlim
/// the gate's voltage to the end the channel filled from, limvds the drain's,
/// and pnjlim the junction at the end it fills from now.
#[derive(Clone, Copy)]
pub(in crate::device::mosfet::classic) struct GateStep<T: Lanes> {
    /// Whether the channel filled from the source.
    forward: T::Mask,
    vgs: T,
    vds: T,
    vgd: T,
    vbs: T,
    vbd: T,
    vold_vds: T,
    vold_vbs: T,
    pub(in crate::device::mosfet::classic) vnew: T,
    pub(in crate::device::mosfet::classic) vold: T,
}

pub(in crate::device::mosfet::classic) struct JunctionStep<T: Lanes> {
    /// Whether the channel fills from the source.
    pub(in crate::device::mosfet::classic) forward: T::Mask,
    vgs: T,
    vds: T,
    pub(in crate::device::mosfet::classic) vnew: T,
    pub(in crate::device::mosfet::classic) vold: T,
}

impl<T: Lanes> GateStep<T> {
    /// From the voltages `old`, at which the transistor of polarity `p` was
    /// evaluated last.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn of(
        p: T,
        [vgs, vds, vbs]: [T; 3],
        old: [T; 3],
    ) -> Self {
        let (vgs, vds, vbs) = (p * vgs, p * vds, p * vbs);
        let (vold_vgs, vold_vds, vold_vbs) = (p * old[0], p * old[1], p * old[2]);
        let forward = T::all(0.0).at_most(vold_vds);
        let vgd = vgs - vds;
        Self {
            forward,
            vgs,
            vds,
            vgd,
            vbs,
            vbd: vbs - vds,
            vold_vds,
            vold_vbs,
            vnew: T::select(forward, vgs, vgd),
            vold: T::select(forward, vold_vgs, vold_vgs - vold_vds),
        }
    }

    /// With the gate at the voltage `gate` that fetlim gave.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn with_gate(
        self,
        gate: T,
        retain_drain: bool,
    ) -> JunctionStep<T> {
        // With no change from fetlim, reconstructing VDS from VGS and
        // VGD can erase the whole linear-region gate slope. An actual
        // gate step still moves the drain, and limvds still runs below.
        let moved = T::select(self.forward, gate - self.vgd, self.vgs - gate);
        let vds = if retain_drain {
            T::select(gate.equals(self.vnew), self.vds, moved)
        } else {
            moved
        };
        let limited = dev_limvds(
            T::select(self.forward, vds, -vds),
            T::select(self.forward, self.vold_vds, -self.vold_vds),
        );
        let vds = T::select(self.forward, limited, -limited);
        let vgs = T::select(self.forward, gate, gate + vds);
        let forward = T::all(0.0).at_most(vds);
        JunctionStep {
            forward,
            vgs,
            vds,
            vnew: T::select(forward, self.vbs, self.vbd),
            vold: T::select(forward, self.vold_vbs, self.vold_vbs - self.vold_vds),
        }
    }
}

impl<T: Lanes> JunctionStep<T> {
    /// The branch voltages with the junction at the voltage that pnjlim gave.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn with_junction(&self, p: T, junction: T) -> [T; 3] {
        let vbs = T::select(self.forward, junction, junction + self.vds);
        [p * self.vgs, p * self.vds, p * vbs]
    }
}

/// Whether pnjlim limits a step into forward bias, which sets its `Check`.
#[inline(always)]
pub(in crate::device::mosfet::classic) fn forward_limits<T: Lanes>(
    vnew: T,
    vold: T,
    vt: T,
    vcrit: T,
) -> T::Mask {
    vcrit.below(vnew) & (T::all(2.0) * vt).below((vnew - vold).abs())
}

/// ngspice's `DEVpnjlim` of a junction it does not limit into forward bias.
#[inline(always)]
pub(in crate::device::mosfet::classic) fn reverse_limited<T: Lanes>(vnew: T, vold: T) -> T {
    let (zero, one) = (T::all(0.0), T::all(1.0));
    let floor = T::select(zero.below(vold), -vold - one, T::all(2.0) * vold - one);
    T::select(vnew.below(zero) & vnew.below(floor), floor, vnew)
}

/// A channel's current and slopes gm, gds, gmb and gss at the branch voltages
/// with a conductance `g` across it, and the current its linearization leaves
/// at no bias.
#[inline(always)]
pub(in crate::device::mosfet::classic) fn shunted_equivalent_current<T: Lanes>(
    p: T,
    [vgs, vds, vbs]: [T; 3],
    id: T,
    [gm, gds, gmb, gss]: [T; 4],
    g: T,
) -> (T, [T; 4], T) {
    let zero = T::all(0.0);
    // The channel GMIN carries `g * vds` with slope `g` from the drain and
    // to the source in either mode, so the equivalent current is the
    // channel's own.
    let [id, gds, gss] = Choice::select(
        zero.below(g),
        [id + g * vds, gds + g, gss + g],
        [id, gds, gss],
    );
    let id_eq = choose!(
        T: (p * vds).below(zero),
        id - gm * (vgs - vds) - gss * vds - gmb * (vbs - vds),
        id - gm * vgs - gds * vds - gmb * vbs,
    );
    (id, [gm, gds, gmb, gss], id_eq)
}

impl Mosfet {
    /// Create a new NMOS with default parameters
    #[doc(hidden)]
    pub fn new_nmos(
        name: String,
        drain: NodeId,
        gate: NodeId,
        source: NodeId,
        bulk: NodeId,
    ) -> Self {
        Self::new(name, MosType::Nmos, drain, gate, source, bulk)
    }

    /// Create a new PMOS with default parameters
    #[doc(hidden)]
    pub fn new_pmos(
        name: String,
        drain: NodeId,
        gate: NodeId,
        source: NodeId,
        bulk: NodeId,
    ) -> Self {
        Self::new(name, MosType::Pmos, drain, gate, source, bulk)
    }

    pub(in crate::device::mosfet::classic) fn new(
        name: String,
        mos_type: MosType,
        drain: NodeId,
        gate: NodeId,
        source: NodeId,
        bulk: NodeId,
    ) -> Self {
        Self {
            name,
            mos_type,
            node_drain: drain,
            node_gate: gate,
            node_source: source,
            node_bulk: bulk,

            // Classic SPICE/Xyce global MOS defaults: DEFL=DEFW=100um.
            l: DEFAULT_MOS_CHANNEL_LENGTH,
            w: DEFAULT_MOS_CHANNEL_WIDTH,
            ld: 0.0,

            // Level 1 parameters (mos1set.c model-card defaults; level 2/6
            // reset their own below in with_params)
            vto: 0.0,       // Threshold voltage
            kp: 2e-5,       // Transconductance
            gamma: 0.0,     // Body effect
            phi: 0.6,       // Surface potential
            lambda: 0.0,    // Channel-length modulation (mos1set.c default)
            is_bulk: 1e-14, // Bulk diode saturation current
            js_bulk: 0.0,
            // Berkeley MOS1 has no default oxide thickness. mos1temp.c
            // therefore leaves the oxide-capacitance factor at zero until
            // TOX is explicitly authored. MOS2/MOS3 install their distinct
            // 100 nm defaults below in `with_params`.
            cox: 0.0,
            cj: 0.0,
            cjsw: 0.0,
            pb: 0.8,
            mj: 0.5,
            mjsw: 0.33,
            fc: 0.5,
            drain_bulk_cap_zero_bias: None,
            source_bulk_cap_zero_bias: None,
            drain_area: 0.0,
            source_area: 0.0,
            drain_perimeter: 0.0,
            source_perimeter: 0.0,
            junction_gmin: 0.0,
            vt: VT_REFERENCE,

            // Shared MOS defaults
            level: 1, // Default to Level 1
            body_junction_model: MosBodyJunctionModel::NgspiceReverseClamp,
            legacy_bsim_model: None,
            legacy_bsim_sized: None,
            u0: 600.0, // Low-field mobility (cm^2/V*s), mos1set.c default
            u0_card: 600.0,
            ua: 2.25e-9,  // Mobility degradation coefficient
            ub: 5.87e-19, // Second-order mobility coefficient
            vsat: 1.5e5,  // Saturation velocity (m/s)
            eta0: 0.08,   // DIBL coefficient
            etab: -0.07,  // DIBL body-bias coefficient
            nfactor: 1.0, // Subthreshold swing
            pclm: 1.3,    // Channel length modulation
            rdsw: 200.0,  // S/D resistance (ohm*um)

            // Berkeley MOS2 defaults from ngspice mos2set.c
            mos2_substrate_doping: 0.0,
            mos2_narrow_factor: 0.0,
            mos2_crit_field_exp: 0.0,
            mos2_crit_field: 1.0e4,
            mos2_max_drift_vel: 0.0,
            mos2_junction_depth: 0.0,
            mos2_channel_charge: 1.0,
            mos2_fast_surface_state_density: 0.0,

            // Berkeley MOS3 defaults from ngspice mos3set.c/mos3temp.c
            mos3_eta: 0.0,
            mos3_theta: 0.0,
            mos3_kappa: 0.2,
            mos3_delta: 0.0,
            mos3_fast_surface_state_density: 0.0,
            mos3_max_drift_velocity: 0.0,
            mos3_junction_depth: 0.0,
            mos3_narrow_factor: 0.0,
            mos3_length_adjust: 0.0,
            mos3_width_adjust: 0.0,
            mos3_width_narrow: 0.0,

            // BSIM4 parameters
            dvt0: 2.2,    // Short-channel Vth roll-off
            dvt1: 0.53,   // First-order roll-off
            dvt2: -0.032, // Body-bias dependent roll-off
            k1: 0.53,     // First body effect coefficient
            k2: -0.186,   // Second body effect coefficient
            cgso: 0.0,    // Gate-source overlap cap (F/m), mos1set.c default
            cgdo: 0.0,    // Gate-drain overlap cap (F/m)
            cgbo: 0.0,    // Gate-bulk overlap cap (F/m)
            rsh: 0.0,     // Sheet resistance (ohm/sq)
            rd_model: 0.0,
            rs_model: 0.0,
            nrd: 1.0,
            nrs: 1.0,
            noise_temperature_offset: 0.0,
            noise_absolute_temperature: None,
            kf: 0.0,
            af: 1.0,
            ef: 1.0,
            thermal_noise_gamma: 2.0 / 3.0,
            nlev: 2,
            gdsnoi: 1.0,
            multiplicity: 1.0,

            // Level 6 parameters (double-exponent model)
            kc: 110e-6,    // Current gain (similar to KP)
            nc: 1.0,       // Current exponent
            kv: 0.9,       // Voltage clipping coefficient
            nv: 0.9,       // Voltage exponent
            gamma1: 0.0,   // Secondary back-gate effect
            sigma: 0.0,    // Drain-induced threshold modulation
            lambda0: 0.01, // First-order CLM
            lambda1: 0.0,  // Second-order CLM

            vgs: 0.0,
            vds: 0.0,
            vbs: 0.0,
            eval_vgs: 0.0,
            eval_vds: 0.0,
            eval_vbs: 0.0,
            id: 0.0,
            gm: 0.0,
            gds: 0.0,
            gmb: 0.0,
            gss: 0.0,
            id_eq: 0.0,
            ibs: 0.0,
            gbs: 0.0,
            ibd: 0.0,
            gbd: 0.0,
            region: MosRegion::Cutoff,

            vgs_prev: 0.0,
            vds_prev: 0.0,
            vbs_prev: 0.0,
            eval_vgs_prev: 0.0,
            eval_vds_prev: 0.0,
            eval_vbs_prev: 0.0,
            id_prev: 0.0,
            gm_prev: 0.0,
            gout_prev: 0.0,
            gmb_prev: 0.0,
            ibs_prev: 0.0,
            gbs_prev: 0.0,
            ibd_prev: 0.0,
            gbd_prev: 0.0,
            has_branch_history: false,
            linearization_cache_valid: false,
            level2_bias_states: [Level2BiasState::EMPTY; 2],
            initial_off: false,
            cold: None,
            initial_off_seed_pending: true,
            initial_off_seed_evaluations: 0,
            update_open: false,
            junction_limited: false,
            native_xyce_transient_convergence: false,
            ngspice_dialect: true,
            physical_constants: crate::constants::PhysicalConstants::CODATA_2018,
            fixed_intrinsic_density: false,
            xyce_initial_fix: false,
            voltage_limiting: true,
            level2_vbin_cutoff: true,
            channel_gmin: false,
            indices: MosfetIndices::default(),
        }
    }

    /// Set device geometry
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_geometry(mut self, w: Value, l: Value) -> Self {
        self.w = w;
        self.l = l;
        self.refresh_legacy_bsim_size_params();
        self
    }

    fn with_mos3_defaults(mut self, level: i32) -> Self {
        self.level = level;
        // Berkeley MOS3/MOS9 default TOX to 100 nm, unlike MOS1 where an
        // omitted TOX deliberately leaves the oxide-capacitance factor zero.
        self.cox = 3.9 * 8.854_214_871e-12 / 1.0e-7;
        self.mos3_eta = 0.0;
        self.mos3_theta = 0.0;
        self.mos3_kappa = 0.2;
        self.mos3_delta = 0.0;
        self.mos3_fast_surface_state_density = 0.0;
        self.mos3_max_drift_velocity = 0.0;
        self.mos3_junction_depth = 0.0;
        self.mos3_narrow_factor = 0.0;
        self.mos3_length_adjust = 0.0;
        self.mos3_width_adjust = 0.0;
        self.mos3_width_narrow = 0.0;
        self
    }

    fn refresh_mos3_narrow_factor(&mut self) {
        const EPSSIL: Value = 11.7 * 8.854_214_871e-12;

        self.mos3_narrow_factor = if self.cox.is_finite() && self.cox > 0.0 {
            self.mos3_delta * 0.5 * std::f64::consts::PI * EPSSIL / self.cox
        } else {
            0.0
        };
    }

    pub(in crate::device::mosfet::classic) fn refresh_legacy_bsim_size_params(&mut self) {
        self.legacy_bsim_sized = self
            .legacy_bsim_model
            .as_ref()
            .and_then(|model| model.sized(self.w, self.l))
            .map(Box::new);
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_junction_gmin(&mut self, gmin: Value) {
        let gmin = gmin.max(0.0);
        if gmin.to_bits() != self.junction_gmin.to_bits() {
            self.junction_gmin = gmin;
            self.linearization_cache_valid = false;
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn terminal_voltage(
        voltages: &[Value],
        node: NodeId,
    ) -> Value {
        if node == 0 { 0.0 } else { voltages[node - 1] }
    }

    #[doc(hidden)]
    pub fn hold_terminal_bias(&mut self, bias: Option<([Value; 4], [Value; 3])>) {
        if bias.is_some() {
            self.cold.get_or_insert_with(Default::default).held_bias = bias;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.held_bias = None;
        }
    }

    #[doc(hidden)]
    pub fn held_branch_voltages_at(&self, voltages: &[Value]) -> Option<[Value; 3]> {
        let (anchor, bias) = self.cold.as_deref()?.held_bias?;
        let terminals = [
            self.node_drain,
            self.node_gate,
            self.node_source,
            self.node_bulk,
        ];
        (anchor == terminals.map(|node| Self::terminal_voltage(voltages, node))).then_some(bias)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn branch_voltages(
        &self,
        voltages: &[Value],
    ) -> (Value, Value, Value) {
        if self.cold.is_some()
            && let Some([vgs, vds, vbs]) = self.held_branch_voltages_at(voltages)
        {
            return (vgs, vds, vbs);
        }
        let vd = Self::terminal_voltage(voltages, self.node_drain);
        let vg = Self::terminal_voltage(voltages, self.node_gate);
        let vs = Self::terminal_voltage(voltages, self.node_source);
        let vb = Self::terminal_voltage(voltages, self.node_bulk);
        (vg - vs, vd - vs, vb - vs)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn model_space_onset_voltage(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> Value {
        if let Some(legacy) = &self.legacy_bsim_sized {
            let p = self.polarity();
            let vds_m = p * vds;
            let vbs_m = p * vbs;
            let vbd_m = vbs_m - vds_m;
            let threshold = if vds_m >= 0.0 {
                legacy.threshold(vds_m, vbs_m)
            } else {
                legacy.threshold(-vds_m, vbd_m)
            };
            if threshold.is_finite() {
                threshold
            } else {
                self.polarity() * self.vto
            }
        } else if self.level == 1 {
            self.level1_onset_with_sqrt_phi(vds, vbs, self.phi.sqrt())
        } else if self.level == 6 {
            self.level6_meyer_state(vgs, vds, vbs).1
        } else if self.level == 2 {
            self.level2_model_space_onset_voltage(vgs, vds, vbs)
        } else if self.uses_mos3_core() {
            self.polarity() * self.mos3_state(vgs, vds, vbs).von
        } else {
            self.vth(vbs)
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_junction_vcrit(&self, isat: Value) -> Value {
        let vt = self.body_junction_thermal_voltage();
        if !isat.is_finite() || isat <= 0.0 {
            return vt * 40.0;
        }

        if matches!(self.level, 4 | 5) {
            // Legacy BSIM stamps M outside its per-instance diode law; its
            // pnjlim threshold must likewise be independent of M.
            let per_instance_isat = isat / self.multiplicity;
            return vt * (vt.ln() - std::f64::consts::LN_2 * 0.5 - per_instance_isat.ln());
        }
        let arg = (vt / ((2.0_f64).sqrt() * isat)).max(1.0);
        vt * arg.ln()
    }

    /// Prepare the immutable scalar subset shared by every transient Newton
    /// evaluation of this classic MOS instance.  The arithmetic expressions
    /// intentionally match the canonical helpers exactly so cached and
    /// fallback evaluation remain bit-identical.
    #[doc(hidden)]
    pub fn classic_transient_constants(&self) -> ClassicMosTransientConstants {
        let phi = if self.level == 1 {
            self.phi
        } else {
            self.phi.max(1.0e-12)
        };
        let effective_length = if self.level == 1 {
            self.l - 2.0 * self.ld
        } else {
            (self.l - 2.0 * self.ld).max(1.0e-12)
        };
        let source_body_isat = self.effective_body_junction_saturation_current(self.source_area);
        let drain_body_isat = self.effective_body_junction_saturation_current(self.drain_area);
        let body_junction_nvt = self.body_junction_thermal_voltage();
        ClassicMosTransientConstants {
            sqrt_phi: self.phi.sqrt(),
            level1_sqrt_phi: phi.sqrt(),
            level1_beta: self.kp * self.w / effective_length * self.multiplicity,
            source_body: (source_body_isat, source_body_isat / body_junction_nvt),
            drain_body: (drain_body_isat, drain_body_isat / body_junction_nvt),
            body_junction_nvt,
            uses_linearized_reverse_body_junction: self.uses_linearized_reverse_body_junction(),
            clamps_reverse_body_junction: self.clamps_reverse_body_junction(),
            cubic_reverse_body_junction: self.cubic_reverse_body_junction(),
            body_junction_charge_mask: self.body_junction_charge_mask(),
            source_body_vcrit: self.body_junction_vcrit(source_body_isat),
            drain_body_vcrit: self.body_junction_vcrit(drain_body_isat),
            oxide_capacitance_total: self.oxide_capacitance_total(),
            overlap_capacitances: self.overlap_capacitances(),
            level2: (self.level == 2).then(|| self.level2_constants()),
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn source_body_vcrit(&self) -> Value {
        let isat = self.effective_body_junction_saturation_current(self.source_area);
        self.body_junction_vcrit(isat)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn drain_body_vcrit(&self) -> Value {
        let isat = self.effective_body_junction_saturation_current(self.drain_area);
        self.body_junction_vcrit(isat)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn dev_pnjlim(
        vnew: Value,
        vold: Value,
        vt: Value,
        vcrit: Value,
    ) -> Value {
        if vnew > vcrit && (vnew - vold).abs() > 2.0 * vt {
            if vold > 0.0 {
                let arg = (vnew - vold) / vt;
                if arg > 0.0 {
                    vold + vt * (2.0 + (arg - 2.0).ln())
                } else {
                    vold - vt * (2.0 + (2.0 - arg).ln())
                }
            } else {
                vt * (vnew / vt).max(1.0).ln()
            }
        } else {
            reverse_limited(vnew, vold)
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn limited_branch_voltages_for_eval(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value, Value) {
        let (vgs, vds, vbs, _) = self.limited_branch_voltages_checked(vgs, vds, vbs, None);
        (vgs, vds, vbs)
    }

    /// The limited branch voltages and whether pnjlim limited a bulk
    /// junction (its `Check` output; fetlim and limvds never set it).
    #[inline]
    pub(in crate::device::mosfet::classic) fn limited_branch_voltages_checked(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        constants: Option<&ClassicMosTransientConstants>,
    ) -> (Value, Value, Value, bool) {
        // The startup state is an explicit device bias rather than the history
        // fed to fetlim/limvds; the next iterate is limited against it.
        if let Some((vgs, vds, vbs)) = self.pending_startup_bias() {
            return (vgs, vds, vbs, false);
        }
        if !self.voltage_limiting
            || !self.has_branch_history
            || !self.eval_vgs_prev.is_finite()
            || !self.eval_vds_prev.is_finite()
            || !self.eval_vbs_prev.is_finite()
        {
            return (vgs, vds, vbs, false);
        }

        let [old_vgs, old_vds, old_vbs] =
            [self.eval_vgs_prev, self.eval_vds_prev, self.eval_vbs_prev];
        let von = match constants {
            Some(constants) if self.level == 1 && self.legacy_bsim_sized.is_none() => {
                self.level1_onset_with_sqrt_phi(old_vds, old_vbs, constants.sqrt_phi)
            }
            _ => self.model_space_onset_voltage(old_vgs, old_vds, old_vbs),
        };
        let vt = self.body_junction_thermal_voltage();
        let polarity = self.polarity();
        // The Xyce dialect limits with Xyce's own fetlim and pnjlim.
        let step = GateStep::of(polarity, [vgs, vds, vbs], [old_vgs, old_vds, old_vbs]);
        let gate = if self.ngspice_dialect {
            dev_fetlim(step.vnew, step.vold, von)
        } else {
            xyce_fetlim(step.vnew, step.vold, von)
        };
        // MOS2 uses a model-specific small-VDS cutoff.
        let retain_drain = matches!(self.level, 1 | 3 | 6 | 9) && self.legacy_bsim_model.is_none();
        let step = step.with_gate(gate, retain_drain);
        let vcrit = match (constants, step.forward) {
            (Some(constants), true) => constants.source_body_vcrit,
            (Some(constants), false) => constants.drain_body_vcrit,
            (None, true) => self.source_body_vcrit(),
            (None, false) => self.drain_body_vcrit(),
        };
        let junction = if self.ngspice_dialect {
            Self::dev_pnjlim(step.vnew, step.vold, vt, vcrit)
        } else {
            xyce_pnjlim(step.vnew, step.vold, vt, vcrit)
        };
        let [vgs, vds, vbs] = step.with_junction(polarity, junction);
        let junction_limited = forward_limits(step.vnew, step.vold, vt, vcrit);
        (vgs, vds, vbs, junction_limited)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn linearized_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value, Value) {
        let channel = self.channel_operating_point(vgs, vds, vbs);
        self.with_equivalent_current(vgs, vds, vbs, channel)
    }

    #[inline]
    fn channel_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value) {
        if self.legacy_bsim_model.is_some() {
            self.legacy_bsim_linearized_operating_point(vgs, vds, vbs)
        } else if self.level == 6 {
            self.level6_operating_point(vgs, vds, vbs)
        } else if self.level == 2 {
            self.level2_operating_point(vgs, vds, vbs)
        } else if self.level == 1 {
            self.level1_operating_point(vgs, vds, vbs)
        } else if self.uses_mos3_core() {
            self.mos3_channel(&self.mos3_state(vgs, vds, vbs), vds)
        } else {
            let (id, region) = self.calculate_id(vgs, vds, vbs);
            let (gm, gds, gmb) = self.small_signal(vgs, vds, vbs);
            (id, region, gm, gds, gmb, gm + gds + gmb)
        }
    }

    #[inline]
    fn mos3_channel(
        &self,
        state: &super::mos3::Mos3State,
        vds: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value) {
        let (gm, gds, gmb, gss) = Self::terminal_channel_derivatives(
            self.polarity() * vds < 0.0,
            state.gm,
            state.gds,
            state.gmb,
        );
        (self.polarity() * state.ids, state.region, gm, gds, gmb, gss)
    }

    /// The drain-to-source conductance of [`Self::set_channel_gmin_enabled`].
    #[inline]
    pub(in crate::device::mosfet::classic) fn channel_gmin_conductance(&self) -> Value {
        if self.channel_gmin && self.legacy_bsim_model.is_none() && matches!(self.level, 1..=3) {
            self.junction_gmin
        } else {
            0.0
        }
    }

    /// Append the Newton equivalent drain current to a channel operating
    /// point linearized at the given bias, with the channel GMIN.
    #[inline]
    pub(in crate::device::mosfet::classic) fn with_equivalent_current(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        channel: (Value, MosRegion, Value, Value, Value, Value),
    ) -> (Value, MosRegion, Value, Value, Value, Value, Value) {
        self.with_shunted_equivalent_current(
            vgs,
            vds,
            vbs,
            channel,
            self.channel_gmin_conductance(),
        )
    }

    /// [`Self::with_equivalent_current`] with `g` across the channel.
    #[inline]
    fn with_shunted_equivalent_current(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        (id, region, gm, gds, gmb, gss): (Value, MosRegion, Value, Value, Value, Value),
        g: Value,
    ) -> (Value, MosRegion, Value, Value, Value, Value, Value) {
        let (id, [gm, gds, gmb, gss], id_eq) = shunted_equivalent_current(
            self.polarity(),
            [vgs, vds, vbs],
            id,
            [gm, gds, gmb, gss],
            g,
        );
        (id, region, gm, gds, gmb, gss, id_eq)
    }

    /// The operating point, and the onset and saturation voltages it was found
    /// with where the law has them at hand, as [`Self::classic_meyer_state`]
    /// gives them.
    #[inline]
    pub(crate) fn linearized_transient_operating_point(
        &self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        constants: &ClassicMosTransientConstants,
    ) -> (LinearizedChannel, ChannelOnset) {
        let (channel, onset) = if self.level == 1 && self.legacy_bsim_sized.is_none() {
            self.level1_operating_point_with_constants(
                vgs,
                vds,
                vbs,
                constants.level1_sqrt_phi,
                constants.level1_beta,
            )
        } else if self.legacy_bsim_model.is_none() && self.uses_mos3_core() {
            let state = self.mos3_state(vgs, vds, vbs);
            let p = self.polarity();
            let onset = Some((p * state.von, p * state.vdsat));
            (self.mos3_channel(&state, vds), onset)
        } else {
            (self.channel_operating_point(vgs, vds, vbs), None)
        };
        (self.with_equivalent_current(vgs, vds, vbs, channel), onset)
    }

    /// Whether the linearization cached by `update` is valid for the given
    /// already-limited evaluation voltages. The caller computes the limited
    /// triple once and shares it between this check and any re-evaluation;
    /// limiting is deterministic, so comparing limited values is equivalent
    /// to re-deriving them.
    #[inline]
    pub(in crate::device::mosfet::classic) fn cached_linearization_matches_eval(
        &self,
        eval_vgs: Value,
        eval_vds: Value,
        eval_vbs: Value,
    ) -> bool {
        self.eval_vgs.is_finite()
            && self.eval_vds.is_finite()
            && self.eval_vbs.is_finite()
            && self.eval_vgs == eval_vgs
            && self.eval_vds == eval_vds
            && self.eval_vbs == eval_vbs
    }

    /// Set model parameters from a model card, deriving NSUB-dependent
    /// parameters at the card's TNOM (27 C when the card names none).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_params(self, params: &std::collections::HashMap<String, Value>) -> Self {
        let tnom_kelvin = params
            .get("TNOM")
            .copied()
            .filter(|v| v.is_finite())
            .map(crate::constants::celsius_to_kelvin)
            .unwrap_or(crate::constants::TEMP_REFERENCE);
        self.with_params_at_tnom(params, tnom_kelvin)
    }

    /// Set model parameters from a model card whose nominal temperature is
    /// `tnom_kelvin` (the model TNOM, else `.options tnom`). Berkeley MOS
    /// derives PHI, GAMMA and VTO from NSUB at that temperature
    /// (`mos1temp.c`/`mos2temp.c`/`mos3temp.c`/`mos6temp.c`/`mos9temp.c`).
    #[doc(hidden)]
    pub fn with_params_at_tnom(
        mut self,
        params: &std::collections::HashMap<String, Value>,
        tnom_kelvin: Value,
    ) -> Self {
        const EPS0: Value = 8.854_214_871e-12;
        const EPS_SI_REL: Value = 11.7;
        const EPS_OX_REL: Value = 3.9;
        const N_I_CM3: Value = 1.45e10;

        if let Some(level) = params
            .get("LEVEL")
            .copied()
            .filter(|v| v.is_finite())
            .map(|v| v as i32)
        {
            self.level = level;
        }

        if matches!(self.level, 3 | 9) {
            let level = self.level;
            self = self.with_mos3_defaults(level);
        }
        if self.level == 2 {
            // Berkeley MOS2 has distinct model-card defaults from the generic
            // level-1 constructor; explicit parameters below still override.
            self.vto = 0.0;
            self.gamma = 0.0;
            self.phi = 0.6;
            self.lambda = 0.0;
            self.u0 = 600.0;
            self.u0_card = 600.0;
            self.cox = EPS_OX_REL * EPS0 / 1.0e-7;
            self.kp = self.u0 * 1.0e-4 * self.cox;
            self.cgso = 0.0;
            self.cgdo = 0.0;
            self.cgbo = 0.0;
        }
        if self.level == 6 {
            // Berkeley MOS6 has its own model-card defaults in ngspice
            // mos6set.c; explicit parameters below still override.
            self.vto = 0.0;
            self.gamma = 0.0;
            self.phi = 0.6;
            self.lambda = 0.0;
            self.u0 = 600.0;
            self.u0_card = 600.0;
            self.cox = 0.0;
            self.kp = 0.0;
            self.cgso = 0.0;
            self.cgdo = 0.0;
            self.cgbo = 0.0;
            self.cj = 0.0;
            self.cjsw = 0.0;
            self.pb = 0.8;
            self.mj = 0.5;
            self.mjsw = 0.5;
            self.fc = 0.5;
            self.kc = 5.0e-5;
            self.nc = 1.0;
            self.kv = 2.0;
            self.nv = 0.5;
            self.gamma1 = 0.0;
            self.sigma = 0.0;
            self.lambda0 = 0.0;
            self.lambda1 = 0.0;
        }

        let legacy_bsim = matches!(self.level, 4 | 5);
        if legacy_bsim {
            // b1set.c/b2set.c default both grading coefficients to zero;
            // b1temp.c/b2temp.c floor the zero potential default to 0.1 V.
            self.pb = 0.1;
            self.mj = 0.0;
            self.mjsw = 0.0;
        }

        let kp_explicit = params
            .get("KP")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0);
        let kc_explicit = params
            .get("KC")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0);
        let gamma_explicit = params
            .get("GAMMA")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0);
        let phi_explicit = params
            .get("PHI")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0);
        let vto_explicit = params
            .get("VTO")
            .or_else(|| params.get("VT0"))
            .or_else(|| params.get("VTH0"))
            .copied()
            .filter(|v| v.is_finite());

        let tox = params
            .get("TOX")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0);
        let nsub = params
            .get("NSUB")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0);
        if let Some(v) = nsub {
            self.mos2_substrate_doping = v;
        }

        // Level 1 parameters
        if let Some(v) = vto_explicit {
            self.vto = v;
        }
        if let Some(v) = kp_explicit {
            self.kp = v;
        }
        if let Some(v) = gamma_explicit {
            self.gamma = v;
        }
        if let Some(v) = phi_explicit {
            self.phi = v;
        }
        if let Some(&v) = params.get("LAMBDA") {
            self.lambda = v;
        }
        if let Some(v) = params
            .get("IS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.is_bulk = v;
        }
        if let Some(v) = params
            .get("JS")
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.js_bulk = v;
        }
        if let Some(&v) = params.get("L") {
            self.l = v;
        }
        if let Some(&v) = params.get("W") {
            self.w = v;
        }
        // LD is signed: a negative lateral diffusion lengthens the channel,
        // as in ngspice's and Xyce's L - 2*LD.
        if let Some(&v) = params.get("LD") {
            self.ld = v;
        }
        if let Some(tox) = tox {
            self.cox = EPS_OX_REL * EPS0 / tox;
        }
        if let Some(v) = params
            .get("CJ")
            .or_else(|| params.get("CJ0"))
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.cj = v;
        }
        if let Some(v) = params
            .get("CJSW")
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.cjsw = v;
        }
        if let Some(v) = params
            .get("PB")
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v > 0.0))
        {
            self.pb = v;
        }
        if let Some(v) = params
            .get("MJ")
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.mj = v;
        }
        if let Some(v) = params
            .get("MJSW")
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.mjsw = v;
        }
        if let Some(v) = params
            .get("FC")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0 && *v < 1.0)
        {
            self.fc = v;
        }
        if let Some(v) = params
            .get("CBD")
            .or_else(|| params.get("CAPBD"))
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.drain_bulk_cap_zero_bias = Some(v);
        }
        if let Some(v) = params
            .get("CBS")
            .or_else(|| params.get("CAPBS"))
            .copied()
            .filter(|v| legacy_bsim || (v.is_finite() && *v >= 0.0))
        {
            self.source_bulk_cap_zero_bias = Some(v);
        }
        if kp_explicit.is_none() {
            // SPICE convention: U0/UO is in cm^2/(V*s), convert to m^2/(V*s).
            let explicit_u0 = params
                .get("U0")
                .or_else(|| params.get("UO"))
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0);
            // Berkeley model-card preprocessing differs by level:
            // - MOS1 keeps its historical KP default unless TOX was given;
            // - MOS2 derives from its default/explicit TOX and mobility;
            // - MOS3 likewise derives from its 0.1um TOX and 600cm²/Vs
            //   defaults even when neither parameter appears on the card,
            //   and MOS9 runs the same preprocessing (mos9temp.c:63-69).
            let derives_kp = matches!(self.level, 2 | 3 | 9) || (self.level == 1 && tox.is_some());
            let u0_cm = derives_kp
                .then(|| explicit_u0.unwrap_or(self.u0))
                .filter(|value| value.is_finite() && *value > 0.0);
            if let Some(u0_cm) = u0_cm {
                let u0_m = u0_cm * 1e-4;
                let kp_derived = u0_m * self.cox;
                if kp_derived.is_finite() && kp_derived > 0.0 {
                    self.kp = kp_derived;
                }
            }
        }
        // Berkeley NSUB preprocessing runs at the model's nominal temperature:
        // vtnom = k·TNOM/q and the TNOM bandgap egfet1. MOS3/MOS9 also move
        // the intrinsic density to TNOM (`mos3temp.c:51-53`); MOS1/2/6 keep
        // 1.45e10 cm^-3, and so does QSPICE's MOS3. Every level needs an oxide
        // capacitance first, which MOS1/MOS6 have only when TOX is authored.
        let tnom = if tnom_kelvin.is_finite() && tnom_kelvin > 0.0 {
            tnom_kelvin
        } else {
            crate::constants::TEMP_REFERENCE
        };
        let k_over_q = self.physical_constants.thermal_voltage_per_kelvin;
        let q_e = self.physical_constants.electron_charge;
        let vtnom = k_over_q * tnom;
        let egfet1 = 1.16 - (7.02e-4 * tnom * tnom) / (tnom + 1108.0);
        let ni_cm3 = if self.level == 9 || (self.level == 3 && !self.fixed_intrinsic_density) {
            let ratio = tnom / 300.0;
            N_I_CM3
                * ratio
                * ratio.sqrt()
                * (0.5 * egfet1 * (1.0 / 300.0 - 1.0 / tnom) / k_over_q).exp()
        } else {
            N_I_CM3
        };
        let nsub_derives =
            nsub.filter(|&nsub_cm3| nsub_cm3 > ni_cm3 && self.cox > 0.0 && self.cox.is_finite());
        if let Some(nsub_cm3) = nsub_derives {
            // NSUB is cm^-3 in SPICE model cards.
            let nsub_m3 = nsub_cm3 * 1e6;
            if phi_explicit.is_none() {
                let phi_derived = (2.0 * vtnom * (nsub_cm3 / ni_cm3).ln()).max(0.1);
                if phi_derived.is_finite() {
                    self.phi = phi_derived;
                }
            }
            if gamma_explicit.is_none() {
                let gamma_derived = (2.0 * q_e * EPS_SI_REL * EPS0 * nsub_m3).sqrt() / self.cox;
                if gamma_derived.is_finite() && gamma_derived >= 0.0 {
                    self.gamma = gamma_derived;
                }
            }
        }
        if vto_explicit.is_none() && nsub_derives.is_some() && self.phi > 0.0 {
            // Match the Berkeley MOS1/2/3/6 preprocessing path: when VT0 is
            // omitted, ngspice derives it from flat-band voltage, substrate
            // doping, surface-state density, and gate material at nominal temp.
            let egfet = egfet1;
            let p = self.polarity();
            let gate_type = params
                .get("TPG")
                .or_else(|| params.get("GATE"))
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(1.0);
            let fermis = p * 0.5 * self.phi;
            let wkfng = if gate_type == 0.0 {
                3.2
            } else {
                let fermig = p * gate_type * 0.5 * egfet;
                3.25 + 0.5 * egfet - fermig
            };
            let wkfngs = wkfng - (3.25 + 0.5 * egfet + fermis);
            let surface_state_density = params
                .get("NSS")
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let vfb = wkfngs - surface_state_density * 1.0e4 * q_e / self.cox;
            let derived_vto = vfb + p * (self.gamma * self.phi.sqrt() + self.phi);
            if derived_vto.is_finite() {
                self.vto = derived_vto;
            }
        }
        // MOS3/MOS9 DELVTO shifts the built-in voltage after the NSUB
        // preprocessing, so it moves tVbi and tVto alike (`mos3temp.c:219-224`,
        // `mos9temp.c:225-230`). MOS1/2/6 have no such parameter.
        if matches!(self.level, 3 | 9)
            && let Some(delvto) = params
                .get("DELVTO")
                .or_else(|| params.get("DELVT0"))
                .copied()
                .filter(|v| v.is_finite())
        {
            self.vto += delvto;
        }
        // BSIM3 parameters
        if let Some(&v) = params.get("U0").or_else(|| params.get("UO")) {
            self.u0 = v;
            self.u0_card = v;
        }
        if self.level == 6
            && kc_explicit.is_none()
            && tox.is_some()
            && self.u0.is_finite()
            && self.u0 > 0.0
            && self.cox.is_finite()
            && self.cox > 0.0
        {
            self.kc = 0.5 * self.u0 * 1.0e-4 * self.cox;
        }
        if let Some(&v) = params.get("UA") {
            self.ua = v;
        }
        if let Some(&v) = params.get("UB") {
            self.ub = v;
        }
        if let Some(&v) = params.get("VSAT") {
            self.vsat = v;
        }
        if let Some(&v) = params.get("ETA0") {
            self.eta0 = v;
        }
        if let Some(&v) = params.get("ETAB") {
            self.etab = v;
        }
        if let Some(&v) = params.get("NFACTOR") {
            self.nfactor = v;
        }
        if let Some(&v) = params.get("PCLM") {
            self.pclm = v;
        }
        if let Some(&v) = params.get("RDSW") {
            self.rdsw = v;
        }
        if let Some(v) = params
            .get("DELTA")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.mos2_narrow_factor = v;
        }
        if let Some(v) = params
            .get("UEXP")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.mos2_crit_field_exp = v;
        }
        if let Some(v) = params
            .get("UCRIT")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            self.mos2_crit_field = v;
        }
        if let Some(v) = params
            .get("VMAX")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.mos2_max_drift_vel = v;
        }
        if let Some(v) = params
            .get("XJ")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.mos2_junction_depth = v;
        }
        if let Some(v) = params
            .get("NEFF")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            self.mos2_channel_charge = v;
        }
        if let Some(v) = params
            .get("NFS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            self.mos2_fast_surface_state_density = v;
        }
        if self.uses_mos3_core() {
            if let Some(v) = params.get("ETA").copied().filter(|v| v.is_finite()) {
                self.mos3_eta = v;
            }
            if let Some(v) = params.get("THETA").copied().filter(|v| v.is_finite()) {
                self.mos3_theta = v;
            }
            if let Some(v) = params.get("KAPPA").copied().filter(|v| v.is_finite()) {
                self.mos3_kappa = v;
            }
            if let Some(v) = params.get("DELTA").copied().filter(|v| v.is_finite()) {
                self.mos3_delta = v;
            }
            if let Some(v) = params.get("NFS").copied().filter(|v| v.is_finite()) {
                self.mos3_fast_surface_state_density = v;
            }
            if let Some(v) = params.get("VMAX").copied().filter(|v| v.is_finite()) {
                self.mos3_max_drift_velocity = v;
            }
            if let Some(v) = params.get("XJ").copied().filter(|v| v.is_finite()) {
                self.mos3_junction_depth = v;
            }
            if let Some(v) = params.get("XL").copied().filter(|v| v.is_finite()) {
                self.mos3_length_adjust = v;
            }
            if let Some(v) = params.get("XW").copied().filter(|v| v.is_finite()) {
                self.mos3_width_adjust = v;
            }
            if let Some(v) = params.get("WD").copied().filter(|v| v.is_finite()) {
                self.mos3_width_narrow = v;
            }
            self.refresh_mos3_narrow_factor();
        }
        // BSIM4 parameters
        if let Some(&v) = params.get("DVT0") {
            self.dvt0 = v;
        }
        if let Some(&v) = params.get("DVT1") {
            self.dvt1 = v;
        }
        if let Some(&v) = params.get("DVT2") {
            self.dvt2 = v;
        }
        if let Some(&v) = params.get("K1") {
            self.k1 = v;
        }
        if let Some(&v) = params.get("K2") {
            self.k2 = v;
        }
        if let Some(&v) = params.get("CGSO") {
            self.cgso = v;
        }
        if let Some(&v) = params.get("CGDO") {
            self.cgdo = v;
        }
        if let Some(&v) = params.get("CGBO") {
            self.cgbo = v;
        }
        if let Some(&v) = params.get("RSH") {
            self.rsh = v;
        }
        if let Some(&v) = params.get("RD") {
            self.rd_model = v;
        }
        if let Some(&v) = params.get("RS") {
            self.rs_model = v;
        }
        // Noise exponents may be zero or negative. Preserve invalid authored
        // values too, so active-source validation reports them contextually.
        if let Some(&v) = params.get("KF") {
            self.kf = v;
        }
        if let Some(&v) = params.get("AF") {
            self.af = v;
        }
        if let Some(&v) = params.get("EF") {
            self.ef = v;
        }
        if let Some(v) = params.get("TNOIA").or_else(|| params.get("NOIA")).copied() {
            self.thermal_noise_gamma = (2.0 / 3.0) * v;
        }
        if let Some(v) = params.get("GAMMA_NOISE").copied() {
            self.thermal_noise_gamma = v;
        }
        if let Some(&v) = params.get("NLEV") {
            // Keep an invalid selector distinguishable from the default law.
            self.nlev = if v.is_finite() && v.fract() == 0.0 && (0.0..=3.0).contains(&v) {
                v as i32
            } else {
                -1
            };
        }
        if let Some(&v) = params.get("GDSNOI") {
            self.gdsnoi = v;
        }
        // Level 6 parameters
        if let Some(v) = kc_explicit {
            self.kc = v;
        }
        if let Some(&v) = params.get("NC") {
            self.nc = v;
        }
        if let Some(&v) = params.get("KV") {
            self.kv = v;
        }
        if let Some(&v) = params.get("NV") {
            self.nv = v;
        }
        if let Some(&v) = params.get("GAMMA1") {
            self.gamma1 = v;
        }
        if let Some(&v) = params.get("SIGMA") {
            self.sigma = v;
        }
        if let Some(&v) = params.get("LAMBDA0") {
            self.lambda0 = v;
        } else if let Some(&v) = params.get("LAMDA0") {
            self.lambda0 = v;
        } else if let Some(&v) = params.get("LAMBDA") {
            // Some model cards only provide legacy LAMBDA even for higher levels.
            self.lambda0 = v;
        }
        if let Some(&v) = params.get("LAMBDA1") {
            self.lambda1 = v;
        } else if let Some(&v) = params.get("LAMDA1") {
            self.lambda1 = v;
        }

        self.legacy_bsim_model =
            LegacyBsimModel::from_level_and_params(self.level, params).map(Box::new);
        if let Some(model) = &self.legacy_bsim_model {
            self.cox = model.oxide_density();
            if self.pb.is_finite() {
                self.pb = self.pb.max(0.1);
            }
        }
        self.refresh_legacy_bsim_size_params();
        self
    }

    /// Set SPICE MOS model level.
    #[doc(hidden)]
    pub fn with_level(mut self, level: i32) -> Self {
        if matches!(level, 3 | 9) {
            self = self.with_mos3_defaults(level);
        } else {
            self.level = level;
        }
        if level != 4 && level != 5 {
            self.legacy_bsim_model = None;
            self.legacy_bsim_sized = None;
        }
        self
    }

    /// Set the native classic-MOS bulk-junction current compatibility model.
    #[doc(hidden)]
    pub fn set_body_junction_model(&mut self, model: MosBodyJunctionModel) {
        if self.body_junction_model != model {
            self.body_junction_model = model;
            self.linearization_cache_valid = false;
            self.forget_level2_bias_states();
        }
    }

    /// Apply MOSFET instance parameters (W/L/M/NF).
    ///
    /// Model-card parameters are expected to be applied first via `with_params`.
    /// Instance parameters then override geometry and optional multiplicity.
    /// Scale the device to the operating temperature, ngspice
    /// mos1temp.c semantics (mos2/mos3/mos6 share the same law; level 6
    /// scales KC like KP). The formulas reduce to identity at
    /// `temp == tnom`. Legacy BSIM1/2 cards are extracted at measurement
    /// temperature and carry no SPICE3 temperature law, so they only get
    /// the thermal-voltage update.
    ///
    /// Call once, after model and instance parameters are applied.
    #[doc(hidden)]
    pub fn set_temperature(&mut self, temp_kelvin: Value, tnom_kelvin: Value) {
        use crate::constants::TEMP_REFERENCE;

        let temp = temp_kelvin;
        let tnom = tnom_kelvin;
        if !temp.is_finite() || temp <= 0.0 || !tnom.is_finite() || tnom <= 0.0 {
            return;
        }
        self.linearization_cache_valid = false;
        self.forget_level2_bias_states();

        // The dialect's k/q ratio, not a local quotient of the two rounded
        // constants: those differ in the last bit, and a device that used its
        // own spelling landed one ulp away from
        // [`crate::constants::VT_REFERENCE`] at the reference temperature.
        let vt = self.physical_constants.thermal_voltage(temp);
        self.vt = vt;
        if self.legacy_bsim_model.is_some() {
            return;
        }

        let vtnom = self.physical_constants.thermal_voltage(tnom);
        let vt_reference = self.physical_constants.thermal_voltage(TEMP_REFERENCE);
        let ratio = temp / tnom;
        let fact1 = tnom / TEMP_REFERENCE;
        let fact2 = temp / TEMP_REFERENCE;
        let egfet = 1.16 - (7.02e-4 * temp * temp) / (temp + 1108.0);
        let egfet1 = 1.16 - (7.02e-4 * tnom * tnom) / (tnom + 1108.0);
        // ngspice's CHARGE*arg terms, folded through k/q to stay in volts.
        let arg = -egfet / (2.0 * vt) + 1.1150877 / (2.0 * vt_reference);
        let arg1 = -egfet1 / (2.0 * vtnom) + 1.1150877 / (2.0 * vt_reference);
        let pbfact = -2.0 * vt * (1.5 * fact2.ln() + arg);
        let pbfact1 = -2.0 * vtnom * (1.5 * fact1.ln() + arg1);
        let ratio4 = ratio * ratio.sqrt();

        // Transconductance and mobility follow T^-1.5.
        self.kp /= ratio4;
        self.kc /= ratio4;
        self.u0 /= ratio4;

        // Surface potential, built-in voltage, and threshold.
        let p = self.polarity();
        if self.phi > 0.0 {
            let phio = (self.phi - pbfact1) / fact1;
            let t_phi = fact2 * phio + pbfact;
            if t_phi > 0.0 {
                let t_vbi = self.vto - p * (self.gamma * self.phi.sqrt())
                    + 0.5 * (egfet1 - egfet)
                    + p * 0.5 * (t_phi - self.phi);
                self.vto = t_vbi + p * self.gamma * t_phi.sqrt();
                self.phi = t_phi;
            }
        }

        // Bulk junction saturation currents (EG activation law).
        let is_factor = (-egfet / vt + egfet1 / vtnom).exp();
        if is_factor.is_finite() && is_factor > 0.0 {
            self.is_bulk *= is_factor;
            self.js_bulk *= is_factor;
        }

        // Bulk junction potential and depletion capacitances.
        if self.pb > 0.0 {
            let pbo = (self.pb - pbfact1) / fact1;
            if pbo > 0.0 {
                let gmaold = (self.pb - pbo) / pbo;
                let t_bulk_pot = fact2 * pbo + pbfact;
                let gmanew = (t_bulk_pot - pbo) / pbo;
                let cap_factor = |grading: Value| -> Value {
                    let denom = 1.0 + grading * (4e-4 * (tnom - TEMP_REFERENCE) - gmaold);
                    if denom == 0.0 {
                        return 1.0;
                    }
                    let factor =
                        (1.0 + grading * (4e-4 * (temp - TEMP_REFERENCE) - gmanew)) / denom;
                    if factor.is_finite() && factor > 0.0 {
                        factor
                    } else {
                        1.0
                    }
                };
                if t_bulk_pot > 0.0 {
                    let bottom = cap_factor(self.mj);
                    let sidewall = cap_factor(self.mjsw);
                    self.cj *= bottom;
                    self.cjsw *= sidewall;
                    if let Some(c) = self.drain_bulk_cap_zero_bias.as_mut() {
                        *c *= bottom;
                    }
                    if let Some(c) = self.source_bulk_cap_zero_bias.as_mut() {
                        *c *= bottom;
                    }
                    self.pb = t_bulk_pot;
                }
            }
        }
    }

    /// Reject invalid sizing and unrepresentable parallel contributions before
    /// the device laws can turn them into missing current or charge.
    #[doc(hidden)]
    pub fn resolved_parameter_error(&self) -> Option<&'static str> {
        if !self.multiplicity.is_finite() || self.multiplicity <= 0.0 {
            return Some("resolved M*NF product must be finite and positive");
        }
        if let Some(model) = &self.legacy_bsim_model {
            if let Some(reason) = model.geometry_parameter_error(self.w, self.l) {
                return Some(reason);
            }
            if self.legacy_bsim_sized.is_none() {
                return Some(
                    "legacy BSIM size-dependent parameters are invalid or not representable",
                );
            }
            for (value, reason) in [
                (
                    self.js_bulk,
                    "legacy BSIM JS must be finite and nonnegative",
                ),
                (self.cj, "legacy BSIM CJ must be finite and nonnegative"),
                (self.cjsw, "legacy BSIM CJSW must be finite and nonnegative"),
                (self.mj, "legacy BSIM MJ must be finite and nonnegative"),
                (self.mjsw, "legacy BSIM MJSW must be finite and nonnegative"),
                (
                    self.drain_bulk_cap_zero_bias.unwrap_or(0.0),
                    "legacy BSIM CBD must be finite and nonnegative",
                ),
                (
                    self.source_bulk_cap_zero_bias.unwrap_or(0.0),
                    "legacy BSIM CBS must be finite and nonnegative",
                ),
            ] {
                if !value.is_finite() || value < 0.0 {
                    return Some(reason);
                }
            }
            if !self.pb.is_finite() {
                return Some("legacy BSIM PB must be finite");
            }
            if !model.sidewall_junction_potential().is_finite() {
                return Some("legacy BSIM PBSW must be finite");
            }
        }
        for (value, reason) in [
            (self.w, "W must be finite and positive"),
            (self.l, "L must be finite and positive"),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Some(reason);
            }
        }
        for (value, reason) in [
            (self.drain_area, "AD must be finite and nonnegative"),
            (self.source_area, "AS must be finite and nonnegative"),
            (self.drain_perimeter, "PD must be finite and nonnegative"),
            (self.source_perimeter, "PS must be finite and nonnegative"),
            (self.nrd, "NRD must be finite and nonnegative"),
            (self.nrs, "NRS must be finite and nonnegative"),
            (self.rd_model, "RD must be finite and nonnegative"),
            (self.rs_model, "RS must be finite and nonnegative"),
            (self.rsh, "RSH must be finite and nonnegative"),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Some(reason);
            }
        }
        for area in [self.source_area, self.drain_area] {
            if !self
                .effective_body_junction_saturation_current(area)
                .is_finite()
            {
                return Some("resolved body-junction saturation current must be finite");
            }
        }
        let (cgs, cgd, cgb) = self.overlap_capacitances();
        for capacitance in [
            self.oxide_capacitance_total(),
            cgs,
            cgd,
            cgb,
            self.source_zero_bias_bottom_junction_capacitance(),
            self.drain_zero_bias_bottom_junction_capacitance(),
            self.source_zero_bias_sidewall_junction_capacitance(),
            self.drain_zero_bias_sidewall_junction_capacitance(),
        ] {
            if !capacitance.is_finite() || capacitance < 0.0 {
                return Some("resolved MOS capacitance must be finite and nonnegative");
            }
        }
        None
    }

    /// Validate the physical scalar contract consumed by the native Level-1
    /// equations. Circuit construction calls this after geometry and
    /// temperature resolution; exact HB calls it again defensively for
    /// programmatically assembled circuits.
    #[doc(hidden)]
    pub fn level1_physical_parameter_error(&self) -> Option<&'static str> {
        if self.level != 1 {
            return None;
        }
        if !self.l.is_finite() || self.l <= 0.0 {
            return Some("L must be finite and positive");
        }
        if !self.w.is_finite() || self.w <= 0.0 {
            return Some("W must be finite and positive");
        }
        if !self.ld.is_finite() {
            return Some("LD must be finite");
        }
        let effective_length = self.l - 2.0 * self.ld;
        if !effective_length.is_finite() || effective_length <= 0.0 {
            return Some("effective channel length L-2*LD must be finite and positive");
        }
        if !self.kp.is_finite() || self.kp < 0.0 {
            return Some("KP must be finite and nonnegative");
        }
        if !self.vto.is_finite() {
            return Some("VTO must be finite");
        }
        if !self.lambda.is_finite() || self.lambda < 0.0 {
            return Some("LAMBDA must be finite and nonnegative");
        }
        if !self.gamma.is_finite() || self.gamma < 0.0 {
            return Some("GAMMA must be finite and nonnegative");
        }
        if !self.phi.is_finite() || self.phi <= 0.0 {
            return Some("PHI must be finite and positive");
        }
        if !(1.0 / self.phi).is_finite() {
            return Some("1/PHI must be finite for the Level-1 charge law");
        }
        if !self.vt.is_finite() || self.vt <= 0.0 {
            return Some("thermal voltage must be finite and positive");
        }
        if !self.is_bulk.is_finite() || self.is_bulk < 0.0 {
            return Some("IS must be finite and nonnegative");
        }
        if !self.js_bulk.is_finite() || self.js_bulk < 0.0 {
            return Some("JS must be finite and nonnegative");
        }
        if !self.cox.is_finite() || self.cox < 0.0 {
            return Some("oxide capacitance density must be finite and nonnegative");
        }
        for capacitance in [self.cj, self.cjsw, self.cgso, self.cgdo, self.cgbo] {
            if !capacitance.is_finite() || capacitance < 0.0 {
                return Some("junction and overlap capacitances must be finite and nonnegative");
            }
        }
        if !self.pb.is_finite() || self.pb <= 0.0 {
            return Some("PB must be finite and positive");
        }
        if !self.mj.is_finite() || !(0.0..=1.0).contains(&self.mj) {
            return Some("MJ must be finite and satisfy 0 <= MJ <= 1");
        }
        if !self.mjsw.is_finite() || !(0.0..=1.0).contains(&self.mjsw) {
            return Some("MJSW must be finite and satisfy 0 <= MJSW <= 1");
        }
        if !self.fc.is_finite() || !(0.0..1.0).contains(&self.fc) {
            return Some("FC must be finite and satisfy 0 <= FC < 1");
        }
        for capacitance in [
            self.drain_bulk_cap_zero_bias,
            self.source_bulk_cap_zero_bias,
        ]
        .into_iter()
        .flatten()
        {
            if !capacitance.is_finite() || capacitance < 0.0 {
                return Some("CBD and CBS must be finite and nonnegative");
            }
        }

        let beta = self.kp * self.w / effective_length * self.multiplicity;
        if !beta.is_finite() || beta < 0.0 {
            return Some("M*NF*KP*W/(L-2*LD) must be finite and nonnegative");
        }
        self.resolved_parameter_error()
    }

    #[doc(hidden)]
    pub fn with_instance_params(mut self, params: &[(String, Value)]) -> Self {
        let mut multiplier = 1.0;
        let mut nf = 1.0;

        for (name, value) in params {
            // Preserve authored geometry, including invalid values, until
            // resolved validation can report the error instead of using defaults.
            let geometry = if name.eq_ignore_ascii_case("W") {
                Some(&mut self.w)
            } else if name.eq_ignore_ascii_case("L") {
                Some(&mut self.l)
            } else if name.eq_ignore_ascii_case("AD") {
                Some(&mut self.drain_area)
            } else if name.eq_ignore_ascii_case("AS") {
                Some(&mut self.source_area)
            } else if name.eq_ignore_ascii_case("PD") {
                Some(&mut self.drain_perimeter)
            } else if name.eq_ignore_ascii_case("PS") {
                Some(&mut self.source_perimeter)
            } else if name.eq_ignore_ascii_case("NRD") {
                Some(&mut self.nrd)
            } else if name.eq_ignore_ascii_case("NRS") {
                Some(&mut self.nrs)
            } else {
                None
            };
            if let Some(geometry) = geometry {
                *geometry = *value;
                continue;
            }
            if !value.is_finite() {
                continue;
            }

            if name.eq_ignore_ascii_case("OFF") {
                self.set_initially_off(*value != 0.0);
                continue;
            }

            // The `IC=` vector components, read only by the `UIC` transient
            // startup.  BSIMSOI's fourth and fifth components (`IC_VES`,
            // `IC_VPS`) belong to the advanced-MOS path and never reach here.
            if name.eq_ignore_ascii_case("IC_VDS") {
                self.initial_condition_mut().vds = Some(*value);
                continue;
            }

            if name.eq_ignore_ascii_case("IC_VGS") {
                self.initial_condition_mut().vgs = Some(*value);
                continue;
            }

            if name.eq_ignore_ascii_case("IC_VBS") {
                self.initial_condition_mut().vbs = Some(*value);
                continue;
            }

            if name.eq_ignore_ascii_case("M") || name.eq_ignore_ascii_case("MULT") {
                if *value > 0.0 {
                    multiplier = *value;
                }
                continue;
            }

            if name.eq_ignore_ascii_case("NF") && *value > 0.0 {
                nf = *value;
                continue;
            }
        }

        let scale = multiplier * nf;
        self.multiplicity = scale;

        self.refresh_legacy_bsim_size_params();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn legacy_bsim_body_parameters_preserve_defaults_floors_and_invalid_inputs() {
        for level in [4, 5] {
            let params = HashMap::from([("LEVEL".into(), level as Value), ("TOX".into(), 0.03)]);
            let make = |params: &HashMap<String, Value>| {
                Mosfet::new_nmos("M1".into(), 1, 2, 3, 0).with_params(params)
            };
            let defaults = make(&params);
            assert_eq!((defaults.pb, defaults.mj, defaults.mjsw), (0.1, 0.0, 0.0));
            assert_eq!(
                defaults
                    .legacy_bsim_model
                    .as_ref()
                    .unwrap()
                    .sidewall_junction_potential(),
                0.1
            );
            for (name, canonical) in [
                ("JS", "JS"),
                ("CJ", "CJ"),
                ("CJ0", "CJ"),
                ("CJSW", "CJSW"),
                ("MJ", "MJ"),
                ("MJSW", "MJSW"),
                ("CBD", "CBD"),
                ("CAPBD", "CBD"),
                ("CBS", "CBS"),
                ("CAPBS", "CBS"),
                ("PB", "PB"),
                ("PBSW", "PBSW"),
            ] {
                for value in [-1.0, Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                    let mut card = params.clone();
                    card.insert(name.into(), value);
                    let mos = make(&card);
                    if matches!(name, "PB" | "PBSW") && value.is_finite() {
                        assert!(mos.resolved_parameter_error().is_none());
                        continue;
                    }
                    let reason = mos
                        .resolved_parameter_error()
                        .expect("invalid body parameter");
                    assert!(reason.contains(canonical), "{name}={value}: {reason}");
                }
            }
            for potential in [-1.0, 0.0, 0.05, 0.1, 2.0] {
                let mut card = params.clone();
                card.insert("PB".into(), potential);
                card.insert("PBSW".into(), potential);
                let mut mos = make(&card);
                mos.set_temperature(358.15, 300.15);
                assert_eq!(mos.pb, potential.max(0.1));
                assert_eq!(
                    mos.legacy_bsim_model
                        .as_ref()
                        .unwrap()
                        .sidewall_junction_potential(),
                    potential.max(0.1)
                );
                assert!(mos.resolved_parameter_error().is_none());
            }
        }
    }

    #[test]
    fn classic_mos_preserves_invalid_geometry_and_resistance_until_validation() {
        for level in [1, 2, 3, 4, 5, 6, 9] {
            let params = HashMap::from([
                ("LEVEL".to_string(), level as Value),
                ("TOX".to_string(), 0.03),
            ]);
            let make = |params: &HashMap<String, Value>| {
                Mosfet::new_nmos("M1".to_string(), 1, 2, 0, 0).with_params(params)
            };
            for name in ["W", "L", "AD", "AS", "PD", "PS", "NRD", "NRS"] {
                for value in [-1.0, Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                    let mos = make(&params).with_instance_params(&[(name.to_lowercase(), value)]);
                    let reason = mos.resolved_parameter_error().expect("invalid geometry");
                    assert!(reason.contains(name), "L{level} {name}={value}: {reason}");
                }
                let zero = make(&params).with_instance_params(&[(name.to_string(), 0.0)]);
                assert_eq!(
                    zero.resolved_parameter_error().is_some(),
                    matches!(name, "W" | "L")
                );
            }
            for name in ["RD", "RS", "RSH"] {
                for value in [-1.0, Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                    let mut invalid = params.clone();
                    invalid.insert(name.to_string(), value);
                    let reason = make(&invalid)
                        .resolved_parameter_error()
                        .expect("invalid resistance");
                    assert!(reason.contains(name), "L{level} {name}={value}: {reason}");
                }
            }
        }
    }

    #[test]
    fn legacy_bsim_invalid_sizing_never_selects_a_simplified_channel() {
        for level in [4, 5] {
            let params = HashMap::from([
                ("LEVEL".to_string(), level as Value),
                ("TOX".to_string(), 0.03),
            ]);
            let make = |params: &HashMap<String, Value>| {
                Mosfet::new_nmos("M1".to_string(), 1, 2, 0, 0)
                    .with_params(params)
                    .with_geometry(0.5e-6, 1e-6)
            };
            for name in [
                "DL", "DW", "TOX", "VFB", "LVFB", "PHI", "LPHI", "K1", "K2", "VDD",
            ] {
                for value in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                    let mut invalid = params.clone();
                    invalid.insert(name.to_string(), value);
                    let mos = make(&invalid);
                    assert!(
                        mos.resolved_parameter_error().is_some(),
                        "L{level} {name}={value}"
                    );
                    assert!(
                        !mos.calculate_id(1.5, 2.0, 0.0).0.is_finite(),
                        "L{level} {name} substituted another model"
                    );
                    assert!(!mos.linearized_operating_point(1.5, 2.0, 0.0).0.is_finite());
                }
            }
            for name in ["W", "L"] {
                for value in [0.0, -1.0, Value::NAN, Value::INFINITY] {
                    let mos = make(&params).with_instance_params(&[(name.to_string(), value)]);
                    assert!(
                        mos.resolved_parameter_error().is_some(),
                        "L{level} {name}={value}"
                    );
                    assert!(!mos.calculate_id(1.5, 2.0, 0.0).0.is_finite());
                }
            }
        }
    }

    #[test]
    fn off_instance_holds_its_zero_bias_startup_state_until_newton_moves() {
        use crate::device::NonlinearDevice;

        // mos1load.c's MODEINITJCT arm for an OFF instance is `vbs = vgs =
        // vds = 0`. The operating-point seed is primed and then re-evaluated
        // at the same solution before anything is stamped, so the state has to
        // survive that repeat or the keyword never reaches the matrix.
        let seed = [5.0, 5.0, 0.0, 0.0];
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        mos.set_initially_off(true);
        assert!(mos.is_initially_off());

        for pass in 0..2 {
            mos.update(&seed);
            assert_eq!(
                (mos.eval_vgs, mos.eval_vds, mos.eval_vbs),
                (0.0, 0.0, 0.0),
                "pass {pass} must keep the OFF startup state"
            );
            assert_eq!(mos.id, 0.0, "a cut-off device carries no drain current");
        }

        // A new iterate retires it, and the device tracks the bias again.
        mos.update(&[5.0, 4.0, 0.0, 0.0]);
        assert_ne!(
            (mos.eval_vgs, mos.eval_vds, mos.eval_vbs),
            (0.0, 0.0, 0.0),
            "OFF is a starting point, not a clamp"
        );

        // An instance whose terminals ideal sources pin never sees a changed
        // bias, so the evaluation count has to retire the state instead. It
        // must still converge onto its real operating point.
        let mut pinned = Mosfet::new_nmos("m3".to_string(), 1, 2, 3, 4);
        pinned.set_initially_off(true);
        for _ in 0..8 {
            pinned.update(&seed);
        }
        assert_eq!((pinned.eval_vgs, pinned.eval_vds), (5.0, 5.0));
        assert!(
            pinned.id > 0.0,
            "a pinned OFF instance must stop reporting cut off: id={}",
            pinned.id
        );

        // Without the keyword the same seed evaluates at the raw bias.
        let mut active = Mosfet::new_nmos("m2".to_string(), 1, 2, 3, 4);
        active.update(&seed);
        assert_eq!((active.eval_vgs, active.eval_vds), (5.0, 5.0));
    }

    #[test]
    fn primed_off_instance_holds_its_zero_bias_until_its_terminals_settle() {
        use crate::device::NonlinearDevice;
        use crate::device::traits::NonlinearConvergenceCriteria;

        // In an operating point the OFF state lasts through MODEINITFIX: the
        // circuit cannot converge on it, moving iterates keep it, and the load
        // after a check that found two iterates agreeing releases it.
        let criteria = NonlinearConvergenceCriteria::default();
        let held = |mos: &Mosfet| (mos.eval_vgs, mos.eval_vds, mos.eval_vbs) == (0.0, 0.0, 0.0);
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        mos.set_initially_off(true);
        mos.enter_operating_point(false);
        for bias in [
            [5.0, 5.0, 0.0, 0.0],
            [5.0, 4.0, 0.0, 0.0],
            [4.5, 4.2, 0.0, 0.0],
        ] {
            for _ in 0..3 {
                mos.update(&bias);
                assert!(held(&mos));
            }
            assert!(!mos.is_converged(criteria));
            // A second check with no load in between is no new evidence.
            assert!(!mos.is_converged(criteria));
        }
        let settled = [4.5 + 1.0e-9, 4.2, 0.0, 0.0];
        mos.update(&settled);
        assert!(held(&mos) && !mos.is_converged(criteria));
        mos.update(&settled);
        assert!(!held(&mos));

        // A spent state is not re-armed by a later solve's prime.
        mos.enter_operating_point(false);
        mos.update(&[3.0, 3.0, 0.0, 0.0]);
        assert_ne!((mos.eval_vgs, mos.eval_vds), (0.0, 0.0));
    }

    #[test]
    fn a_xyce_dialect_off_instance_holds_only_after_a_limited_load() {
        use crate::device::NonlinearDevice;

        // Xyce's initFixFlag zeroes an OFF instance's bias on the first load
        // and on each load after one where any instance limited a junction
        // (N_DEV_SolverState.C:416-422, N_DEV_MOSFET3.C:1695-1700). Every
        // other load evaluates the iterate, and the two updates of one
        // iterate share one decision.
        let held = |mos: &Mosfet| (mos.eval_vgs, mos.eval_vds, mos.eval_vbs) == (0.0, 0.0, 0.0);
        let mut off = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        off.set_initially_off(true);
        // Its bulk on node 5 forward-biases this one's body junction.
        let other = Mosfet::new_nmos("m2".to_string(), 1, 2, 3, 5);
        let mut devices = vec![off, other];
        for mos in &mut devices {
            mos.set_xyce_initial_fix(true);
            mos.enter_operating_point(false);
        }
        let mut last_iterate = Vec::new();
        let mut load = |devices: &mut [Mosfet], iterate: &[Value]| {
            Mosfet::begin_operating_point_load(devices, iterate, &mut last_iterate);
            for mos in devices.iter_mut() {
                mos.update(iterate);
            }
        };

        let start = [0.0; 5];
        load(&mut devices, &start);
        load(&mut devices, &start);
        assert!(held(&devices[0]), "the first load is initJct");

        load(&mut devices, &[5.0, 4.0, 0.0, 0.0, 0.0]);
        assert!(
            !held(&devices[0]),
            "nothing limited, so the iterate is evaluated"
        );
        assert!(!devices[1].junction_limited);

        let forward = [5.0, 4.0, 0.0, 0.0, 3.0];
        load(&mut devices, &forward);
        assert!(
            devices[1].junction_limited,
            "pnjlim limits the 3 V body step"
        );
        assert!(!held(&devices[0]), "the decision reads the load before");

        let next = [5.0, 4.5, 0.0, 0.0, 0.0];
        load(&mut devices, &next);
        assert!(held(&devices[0]), "a limited load re-engages the hold");
        assert!(!devices[1].junction_limited);
        load(&mut devices, &next);
        assert!(
            held(&devices[0]),
            "the second update of an iterate keeps it"
        );

        load(&mut devices, &[5.0, 4.4, 0.0, 0.0, 0.0]);
        assert!(!held(&devices[0]));

        // The ngspice rule still holds the instance until its terminals settle.
        let mut ngspice = Mosfet::new_nmos("m3".to_string(), 1, 2, 3, 4);
        ngspice.set_initially_off(true);
        ngspice.enter_operating_point(false);
        let mut devices = vec![ngspice];
        let mut last_iterate = Vec::new();
        for iterate in [[0.0; 4], [5.0, 4.0, 0.0, 0.0]] {
            Mosfet::begin_operating_point_load(&devices, &iterate, &mut last_iterate);
            devices[0].update(&iterate);
            assert!(held(&devices[0]));
        }
        assert!(last_iterate.is_empty(), "nothing follows initFixFlag");
    }

    #[test]
    fn a_warm_started_solve_skips_the_off_hold() {
        use crate::device::NonlinearDevice;

        // A solve that starts from a solved bias replays neither MODEINITJCT
        // nor MODEINITFIX, like ngspice's MODEINITPRED sweep points: the OFF
        // instance evaluates its terminal bias at once, and a later cold
        // prime cannot re-arm the spent state.
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        mos.set_initially_off(true);
        mos.enter_operating_point(true);
        mos.enter_operating_point(false);
        mos.update(&[5.0, 5.0, 0.0, 0.0]);
        assert_eq!((mos.eval_vgs, mos.eval_vds), (5.0, 5.0));
    }

    #[test]
    fn voltlim_off_evaluates_every_iterate_unseeded_and_unlimited() {
        use crate::device::NonlinearDevice;

        // Xyce gates the initJct seed and fetlim/limvds/pnjlim on
        // `voltageLimiterFlag` (N_DEV_MOSFET1.C:2787, 2866); an `OFF`
        // instance still opens at zero bias (:2823).
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        mos.set_voltage_limiting_enabled(false);
        mos.enter_operating_point(false);
        mos.update(&[0.5, 0.3, 0.0, 0.0]);
        assert_eq!((mos.eval_vgs, mos.eval_vds, mos.eval_vbs), (0.3, 0.5, 0.0));
        mos.update(&[20.0, 15.0, 0.0, 2.0]);
        assert_eq!(
            (mos.eval_vgs, mos.eval_vds, mos.eval_vbs),
            (15.0, 20.0, 2.0)
        );
        assert!(!mos.junction_limited);

        let mut off = Mosfet::new_nmos("m2".to_string(), 1, 2, 3, 4);
        off.set_voltage_limiting_enabled(false);
        off.set_initially_off(true);
        off.enter_operating_point(false);
        off.update(&[5.0, 5.0, 0.0, 0.0]);
        assert_eq!((off.eval_vgs, off.eval_vds, off.eval_vbs), (0.0, 0.0, 0.0));
    }

    #[test]
    fn primed_instance_takes_the_initial_junction_seed_for_one_iterate() {
        use crate::device::NonlinearDevice;

        // mos1load.c's MODEINITJCT arm: vgs = VTO, vds = 0, vbs = -1 in model
        // space for the first operating-point load only.
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 1.0);
        params.insert("VTO".to_string(), -0.8);
        let mut pmos = Mosfet::new_pmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        let start = [0.0, 0.0, 5.0, 5.0];
        pmos.enter_operating_point(false);
        for _ in 0..2 {
            pmos.update(&start);
            assert_eq!(
                (pmos.eval_vgs, pmos.eval_vds, pmos.eval_vbs),
                (-0.8, 0.0, 1.0)
            );
        }
        pmos.update(&[1.0, 0.0, 5.0, 5.0]);
        assert_ne!((pmos.eval_vgs, pmos.eval_vds), (-0.8, 0.0));

        // Without an operating-point prime the device evaluates the iterate.
        let mut unprimed = Mosfet::new_pmos("m2".to_string(), 1, 2, 3, 4).with_params(&params);
        unprimed.update(&start);
        assert_eq!((unprimed.eval_vgs, unprimed.eval_vds), (-5.0, -5.0));
    }

    #[test]
    fn default_mos_geometry_matches_classic_spice_device_options() {
        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);

        assert_eq!(mos.l, DEFAULT_MOS_CHANNEL_LENGTH);
        assert_eq!(mos.w, DEFAULT_MOS_CHANNEL_WIDTH);
        assert_eq!(mos.w / mos.l, 1.0);
    }

    #[test]
    fn temperature_scaling_is_identity_at_tnom() {
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        mos.cj = 1e-4;
        mos.cjsw = 1e-10;
        let (kp0, vto0, phi0, pb0, is0, cj0) =
            (mos.kp, mos.vto, mos.phi, mos.pb, mos.is_bulk, mos.cj);

        mos.set_temperature(
            crate::constants::TEMP_REFERENCE,
            crate::constants::TEMP_REFERENCE,
        );

        assert_eq!(mos.vt, crate::constants::VT_REFERENCE);
        assert!((mos.kp - kp0).abs() <= kp0 * 1e-12);
        assert!(
            (mos.vto - vto0).abs() <= 1e-12,
            "vto={} vs {}",
            mos.vto,
            vto0
        );
        assert!((mos.phi - phi0).abs() <= phi0 * 1e-12);
        assert!((mos.pb - pb0).abs() <= pb0 * 1e-12);
        assert!((mos.is_bulk - is0).abs() <= is0 * 1e-12);
        assert!((mos.cj - cj0).abs() <= cj0 * 1e-12);
    }

    #[test]
    fn transconductance_follows_ratio_to_minus_three_halves() {
        // mos1temp.c: tTransconductance = KP / (T/TNOM)^1.5.
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        let kp0 = mos.kp;
        let u00 = mos.u0;
        let temp = 273.15 + 85.0;
        let tnom = crate::constants::TEMP_REFERENCE;
        mos.set_temperature(temp, tnom);

        let ratio4 = (temp / tnom) * (temp / tnom).sqrt();
        assert!((mos.kp - kp0 / ratio4).abs() <= kp0 * 1e-12);
        assert!((mos.u0 - u00 / ratio4).abs() <= u00 * 1e-12);
    }

    #[test]
    fn threshold_drops_with_temperature_for_nmos() {
        // The bandgap mapping lowers PHI and VTO as silicon heats up, and
        // the bulk junction saturation current rises steeply.
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        let (vto0, phi0, is0) = (mos.vto, mos.phi, mos.is_bulk);
        mos.set_temperature(273.15 + 85.0, crate::constants::TEMP_REFERENCE);
        assert!(mos.vto < vto0, "vto={} should drop at 85C", mos.vto);
        assert!(mos.phi < phi0, "phi={} should drop at 85C", mos.phi);
        assert!(mos.is_bulk > 100.0 * is0, "is={} should rise", mos.is_bulk);
        assert!(mos.vt > crate::constants::VT_REFERENCE);
    }

    #[test]
    fn level2_model_defaults_match_berkeley_mos2_baseline() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);

        assert_eq!(mos.level, 2);
        assert_eq!(mos.vto, 0.0);
        assert_eq!(mos.gamma, 0.0);
        assert_eq!(mos.phi, 0.6);
        assert_eq!(mos.lambda, 0.0);
        assert_eq!(mos.u0, 600.0);
        assert_eq!(mos.cgso, 0.0);
        assert_eq!(mos.cgdo, 0.0);
        assert_eq!(mos.cgbo, 0.0);
        assert!(mos.kp > 0.0);
    }

    #[test]
    fn level1_kp_derivation_requires_explicit_tox() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 1.0);
        params.insert("UO".to_string(), 700.0);

        let without_tox = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        assert_eq!(without_tox.kp, 2.0e-5);
        assert_eq!(
            without_tox.cox, 0.0,
            "Berkeley MOS1 must not invent intrinsic gate capacitance when TOX is omitted"
        );

        let tox = 80.0e-9;
        params.insert("TOX".to_string(), tox);
        let with_tox = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        let expected_cox = 3.9 * 8.854_214_871e-12 / tox;
        let expected = 700.0 * 1.0e-4 * expected_cox;
        assert!((with_tox.cox - expected_cox).abs() <= expected_cox * 1.0e-14);
        assert!((with_tox.kp - expected).abs() <= expected * 1.0e-14);
    }

    #[test]
    fn classic_mos_uo_u0_and_vto_vt0_aliases_construct_identical_parameters() {
        fn construct(level: i32, mobility: &str, threshold: &str, u0: f64, vto: f64) -> Mosfet {
            let mut params = HashMap::new();
            params.insert("LEVEL".to_string(), level as f64);
            params.insert(mobility.to_string(), u0);
            params.insert(threshold.to_string(), vto);
            params.insert("TOX".to_string(), 60.0e-9);
            params.insert("GAMMA".to_string(), 0.37);
            params.insert("PHI".to_string(), 0.65);
            Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params)
        }

        for level in [1, 2, 3, 6] {
            let canonical = construct(level, "UO", "VTO", 190.0, 1.679);
            let aliases = construct(level, "U0", "VT0", 190.0, 1.679);
            assert_eq!(canonical.level, aliases.level, "LEVEL={level}");
            assert_eq!(
                canonical.vto.to_bits(),
                aliases.vto.to_bits(),
                "LEVEL={level}"
            );
            assert_eq!(
                canonical.u0.to_bits(),
                aliases.u0.to_bits(),
                "LEVEL={level}"
            );
            assert_eq!(
                canonical.u0_card.to_bits(),
                aliases.u0_card.to_bits(),
                "LEVEL={level}"
            );
            assert_eq!(
                canonical.kp.to_bits(),
                aliases.kp.to_bits(),
                "LEVEL={level}"
            );
            assert_eq!(
                canonical.kc.to_bits(),
                aliases.kc.to_bits(),
                "LEVEL={level}"
            );

            let changed_threshold = construct(level, "U0", "VT0", 190.0, 1.5);
            assert_ne!(
                canonical.vto.to_bits(),
                changed_threshold.vto.to_bits(),
                "LEVEL={level} threshold alias must reach the constructed model"
            );
            let changed_mobility = construct(level, "U0", "VT0", 250.0, 1.679);
            assert_ne!(
                canonical.u0_card.to_bits(),
                changed_mobility.u0_card.to_bits(),
                "LEVEL={level} mobility alias must reach the constructed model"
            );
            if level == 6 {
                assert_ne!(
                    canonical.kc.to_bits(),
                    changed_mobility.kc.to_bits(),
                    "LEVEL=6 mobility must reach the derived KC"
                );
            } else {
                assert_ne!(
                    canonical.kp.to_bits(),
                    changed_mobility.kp.to_bits(),
                    "LEVEL={level} mobility must reach the derived KP"
                );
            }
        }
    }

    #[test]
    fn level1_explicit_tox_uses_default_mobility_when_kp_and_u0_are_absent() {
        let tox = 1.0e-7;
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 1.0);
        params.insert("TOX".to_string(), tox);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        let expected = 600.0 * 1.0e-4 * (3.9 * 8.854_214_871e-12 / tox);
        assert!((mos.kp - expected).abs() <= expected * 1.0e-14);
    }

    #[test]
    fn level3_defaults_derive_kp_and_explicit_kp_wins() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 3.0);

        let derived = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        let expected = 600.0 * 1.0e-4 * (3.9 * 8.854_214_871e-12 / 1.0e-7);
        assert!((derived.kp - expected).abs() <= expected * 1.0e-14);

        params.insert("U0".to_string(), 800.0);
        params.insert("TOX".to_string(), 50.0e-9);
        let mobility_derived = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        let mobility_expected = 800.0 * 1.0e-4 * (3.9 * 8.854_214_871e-12 / 50.0e-9);
        assert!((mobility_derived.kp - mobility_expected).abs() <= mobility_expected * 1.0e-14);

        params.insert("KP".to_string(), 90.0e-6);
        let explicit = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);
        assert_eq!(explicit.kp, 90.0e-6);
    }

    #[test]
    fn level2_model_defaults_preserve_explicit_parameters() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 2.0);
        params.insert("LAMBDA".to_string(), 0.025);
        params.insert("KP".to_string(), 2.0e-5);
        params.insert("PHI".to_string(), 0.7);
        params.insert("CGSO".to_string(), 1.5e-9);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);

        assert_eq!(mos.lambda, 0.025);
        assert_eq!(mos.kp, 2.0e-5);
        assert_eq!(mos.phi, 0.7);
        assert_eq!(mos.cgso, 1.5e-9);
    }

    #[test]
    fn level3_model_defaults_match_berkeley_mos3_baseline() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 3.0);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);

        assert_eq!(mos.level, 3);
        assert_eq!(mos.mos3_eta, 0.0);
        assert_eq!(mos.mos3_theta, 0.0);
        assert_eq!(mos.mos3_kappa, 0.2);
        assert_eq!(mos.mos3_delta, 0.0);
        assert_eq!(mos.mos3_fast_surface_state_density, 0.0);
        assert_eq!(mos.mos3_max_drift_velocity, 0.0);
        assert_eq!(mos.mos3_junction_depth, 0.0);
        assert_eq!(mos.mos3_narrow_factor, 0.0);
        assert_eq!(mos.mos3_length_adjust, 0.0);
        assert_eq!(mos.mos3_width_adjust, 0.0);
        assert_eq!(mos.mos3_width_narrow, 0.0);
        let expected_cox = 3.9 * 8.854_214_871e-12 / 1.0e-7;
        assert!((mos.cox - expected_cox).abs() <= expected_cox * 1.0e-14);
    }

    #[test]
    fn level3_mos3_model_params_parse_and_preprocess_narrow_factor() {
        let tox = 22.0e-9;
        let delta = 0.22;
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 3.0);
        params.insert("TOX".to_string(), tox);
        params.insert("ETA".to_string(), 0.18);
        params.insert("THETA".to_string(), 0.05);
        params.insert("KAPPA".to_string(), 0.35);
        params.insert("DELTA".to_string(), delta);
        params.insert("NFS".to_string(), 8.0e11);
        params.insert("VMAX".to_string(), 8.0e4);
        params.insert("XJ".to_string(), 0.18e-6);
        params.insert("XL".to_string(), 0.02e-6);
        params.insert("XW".to_string(), 0.03e-6);
        params.insert("WD".to_string(), 0.04e-6);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);

        let cox = 3.9 * 8.854_214_871e-12 / tox;
        let epssil = 11.7 * 8.854_214_871e-12;
        let expected_narrow = delta * 0.5 * std::f64::consts::PI * epssil / cox;
        assert_eq!(mos.level, 3);
        assert_eq!(mos.mos3_eta, 0.18);
        assert_eq!(mos.mos3_theta, 0.05);
        assert_eq!(mos.mos3_kappa, 0.35);
        assert_eq!(mos.mos3_delta, delta);
        assert_eq!(mos.mos3_fast_surface_state_density, 8.0e11);
        assert_eq!(mos.mos3_max_drift_velocity, 8.0e4);
        assert_eq!(mos.mos3_junction_depth, 0.18e-6);
        assert_eq!(mos.mos3_length_adjust, 0.02e-6);
        assert_eq!(mos.mos3_width_adjust, 0.03e-6);
        assert_eq!(mos.mos3_width_narrow, 0.04e-6);
        assert!((mos.cox - cox).abs() <= cox * 1.0e-12);
        assert!((mos.mos3_narrow_factor - expected_narrow).abs() <= expected_narrow * 1.0e-12);
    }

    #[test]
    fn level6_model_defaults_match_berkeley_mos6_baseline() {
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 6.0);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);

        assert_eq!(mos.level, 6);
        assert_eq!(mos.vto, 0.0);
        assert_eq!(mos.gamma, 0.0);
        assert_eq!(mos.phi, 0.6);
        assert_eq!(mos.lambda, 0.0);
        assert_eq!(mos.u0, 600.0);
        assert_eq!(mos.cox, 0.0);
        assert_eq!(mos.kp, 0.0);
        assert_eq!(mos.cgso, 0.0);
        assert_eq!(mos.cgdo, 0.0);
        assert_eq!(mos.cgbo, 0.0);
        assert_eq!(mos.cj, 0.0);
        assert_eq!(mos.cjsw, 0.0);
        assert_eq!(mos.pb, 0.8);
        assert_eq!(mos.mj, 0.5);
        assert_eq!(mos.mjsw, 0.5);
        assert_eq!(mos.fc, 0.5);
        assert_eq!(mos.kc, 5.0e-5);
        assert_eq!(mos.nc, 1.0);
        assert_eq!(mos.kv, 2.0);
        assert_eq!(mos.nv, 0.5);
        assert_eq!(mos.gamma1, 0.0);
        assert_eq!(mos.sigma, 0.0);
        assert_eq!(mos.lambda0, 0.0);
        assert_eq!(mos.lambda1, 0.0);
    }

    #[test]
    fn level6_derives_kc_from_tox_and_mobility_when_omitted() {
        let tox = 1.0e-7;
        let mut params = HashMap::new();
        params.insert("LEVEL".to_string(), 6.0);
        params.insert("TOX".to_string(), tox);

        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4).with_params(&params);

        let cox = 3.9 * 8.854_214_871e-12 / tox;
        let expected_kc = 0.5 * 600.0 * 1.0e-4 * cox;
        assert!((mos.kc - expected_kc).abs() <= expected_kc * 1.0e-12);
    }
}
