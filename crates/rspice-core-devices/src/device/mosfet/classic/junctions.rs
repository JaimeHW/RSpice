use super::*;

/// The conductance at which QSPICE runs a forward level 1-3 bulk junction
/// onto its tangent, per device (S).
const QSPICE_BULK_JUNCTION_CONDUCTANCE_LIMIT: Value = 1000.0;

/// A reverse bulk junction's current and conductance past -3 Vt where the
/// exponential is left: `GMIN*v - IS`, or with `cubic` the tail
/// `-IS*(1 + a) + GMIN*v`, `a = (3 Vt/(e*v))^3`, whose current and slope
/// both meet the exponential's at -3 Vt.
#[inline]
fn reverse_body_junction_tail(
    isat: Value,
    v: Value,
    nvt: Value,
    gmin: Value,
    cubic: bool,
) -> (Value, Value) {
    if cubic {
        let arg = (3.0 * nvt / (v * std::f64::consts::E)).powi(3);
        (-isat * (1.0 + arg) + gmin * v, isat * 3.0 * arg / v + gmin)
    } else {
        (gmin * v - isat, gmin)
    }
}

/// The current and the conductance at `v` of a body junction of saturation
/// current `isat` and conductance `slope` at no bias, beside `gmin`, and what
/// the exponential adds to the conductance. A junction that has `left` the
/// exponential in reverse holds its saturation current.
#[inline(always)]
pub(in crate::device::mosfet::classic) fn exponential_junction<T: Lanes>(
    isat: T,
    slope: T,
    v: T,
    nvt: T,
    gmin: T,
    left: T::Mask,
) -> [T; 3] {
    let of = T::all;
    let (zero, one, bound) = (of(0.0), of(1.0), of(80.0));
    let exponent = v / nvt;
    // The exponential is below 4.3e-18 here. Beside one that rounds away,
    // and beside GMIN the conductance does where it is below half a last
    // place of it.
    let vanishes = exponent.at_most(of(-40.0)) & (slope * of(4.3e-18)).below(gmin * of(5e-17));
    let (left, rests) = (left | vanishes, v.equals(zero));
    let exponent = T::select(exponent.below(-bound), -bound, exponent);
    let exponent = T::select(bound.below(exponent), bound, exponent);
    let expv = T::select(rests, one, exponent.exp_where(!(left | rests)));
    let conductance = slope * expv;
    Choice::select(
        left,
        [-isat + gmin * v, gmin, zero],
        [
            isat * (expv - one) + gmin * v,
            conductance + gmin,
            conductance,
        ],
    )
}

impl Mosfet {
    /// Evaluate the bulk-junction current and its small-signal conductance
    /// together.  Both quantities use the same normalized voltage and
    /// exponential, so computing them in separate helpers needlessly doubled
    /// the transcendental work in every classic-MOS Newton update.
    #[inline]
    fn junction_diode_current_and_conductance(
        &self,
        isat: Value,
        v: Value,
        gmin: Value,
    ) -> (Value, Value) {
        let law = self.junction_diode_law(isat, v, gmin);
        self.with_legacy_bsim_second_junction_gmin(law, gmin, v)
    }

    /// ngspice loads a BSIM1 or BSIM2 body junction's equivalent current as
    /// `cb - (gb - GMIN) * vb` (b1ld.c:669-670, b2ld.c:663-664) while `gb`
    /// already holds GMIN, so the converged junction carries GMIN twice; the
    /// conductance it stamps holds it once. LTspice prints the same current.
    #[inline]
    fn with_legacy_bsim_second_junction_gmin(
        &self,
        (current, conductance): (Value, Value),
        gmin: Value,
        v: Value,
    ) -> (Value, Value) {
        if matches!(self.level, 4 | 5) {
            (current + gmin.max(0.0) * v, conductance)
        } else {
            (current, conductance)
        }
    }

    #[inline]
    fn junction_diode_law(&self, isat: Value, v: Value, gmin: Value) -> (Value, Value) {
        let isat = if isat.is_finite() && isat > 0.0 {
            isat
        } else {
            0.0
        };
        let gmin = gmin.max(0.0);
        let nvt = self.body_junction_thermal_voltage();
        if self.uses_linearized_reverse_body_junction() && v <= 0.0 {
            let conductance = isat / nvt + gmin;
            return (conductance * v, conductance);
        }
        if v == 0.0 {
            return (0.0, isat / nvt + gmin);
        }
        if v <= -3.0 * nvt && self.clamps_reverse_body_junction() {
            return reverse_body_junction_tail(
                isat,
                v,
                nvt,
                gmin,
                self.cubic_reverse_body_junction(),
            );
        }

        self.forward_junction_law(isat, isat / nvt, v, nvt, gmin)
    }

    /// The forward exponential, on its tangent past the bulk-junction
    /// conductance limit where that applies. The knee is where the
    /// exponential's conductance reaches the limit, `nvt*ln(limit*nvt/IS)`,
    /// and the current there is `limit*nvt - IS`. A knee at or below zero
    /// bias is not taken: it needs IS above `1000*nvt*M`, some 26 A per
    /// device. `slope` is the conductance at no bias, `IS/nvt`.
    #[inline]
    fn forward_junction_law(
        &self,
        isat: Value,
        slope: Value,
        v: Value,
        nvt: Value,
        gmin: Value,
    ) -> (Value, Value) {
        let [current, conductance, carried] =
            exponential_junction(isat, slope, v, nvt, gmin, false);
        let limit = self.body_junction_conductance_limit_value();
        if carried > limit {
            let knee = nvt * (limit * nvt / isat).ln();
            if knee > 0.0 && knee < v {
                return (
                    limit * nvt - isat + limit * (v - knee) + gmin * v,
                    limit + gmin,
                );
            }
        }
        (current, conductance)
    }

    /// 1000·M S, QSPICE's limit on a forward bulk junction's conductance,
    /// when [`MosBodyJunctionModel::Qspice`] applies to this instance, else
    /// infinite. GMIN does not move it.
    #[inline]
    pub(in crate::device::mosfet::classic) fn body_junction_conductance_limit_value(
        &self,
    ) -> Value {
        if self.body_junction_model == MosBodyJunctionModel::Qspice
            && self.legacy_bsim_model.is_none()
            && matches!(self.level, 1..=3)
        {
            QSPICE_BULK_JUNCTION_CONDUCTANCE_LIMIT * self.multiplicity
        } else {
            Value::INFINITY
        }
    }

    /// Transient-cache form of the bulk-diode evaluator. The saturation
    /// current, thermal voltage, and compatibility selector are invariant for
    /// a transient run; GMIN deliberately remains live because convergence
    /// rescue can change it between Newton attempts.
    #[inline]
    fn junction_diode_current_and_conductance_with_constants(
        &self,
        (isat, slope): (Value, Value),
        v: Value,
        constants: &ClassicMosTransientConstants,
    ) -> (Value, Value) {
        let gmin = self.junction_gmin.max(0.0);
        let law = self.junction_diode_law_with_constants((isat, slope), v, gmin, constants);
        self.with_legacy_bsim_second_junction_gmin(law, gmin, v)
    }

    #[inline]
    fn junction_diode_law_with_constants(
        &self,
        (isat, slope): (Value, Value),
        v: Value,
        gmin: Value,
        constants: &ClassicMosTransientConstants,
    ) -> (Value, Value) {
        let nvt = constants.body_junction_nvt;
        if constants.uses_linearized_reverse_body_junction && v <= 0.0 {
            let conductance = slope + gmin;
            return (conductance * v, conductance);
        }
        if v == 0.0 {
            return (0.0, slope + gmin);
        }
        if v <= -3.0 * nvt && constants.clamps_reverse_body_junction {
            return reverse_body_junction_tail(
                isat,
                v,
                nvt,
                gmin,
                constants.cubic_reverse_body_junction,
            );
        }

        self.forward_junction_law(isat, slope, v, nvt, gmin)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_junction_thermal_voltage(&self) -> Value {
        if matches!(self.level, 4 | 5) {
            // b1ld.c/b2ld.c use CONSTvt0, fixed at 27 C, for both the
            // body-diode equation and junction limiting.
            self.physical_constants
                .thermal_voltage(crate::constants::TEMP_REFERENCE)
        } else {
            self.vt.max(1e-12)
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn uses_linearized_reverse_body_junction(&self) -> bool {
        matches!(self.level, 4 | 5)
            || (self.body_junction_model == MosBodyJunctionModel::XyceClassicLinearizedReverse
                && matches!(self.level, 1 | 2 | 3 | 6))
    }

    /// Leave the exponential past -3 Vt on a reverse-biased bulk junction,
    /// as ngspice does at every level (mos1load.c:431-433). The default
    /// dialect runs a level 1-3 junction's exponential on instead, as QSPICE
    /// and LTspice do.
    #[inline]
    pub(in crate::device::mosfet::classic) fn clamps_reverse_body_junction(&self) -> bool {
        !(self.body_junction_model == MosBodyJunctionModel::Qspice
            && self.legacy_bsim_model.is_none()
            && matches!(self.level, 1..=3))
    }

    /// ngspice's MOS3 and MOS9 leave the exponential on a cubic tail
    /// (mos3load.c:414-418, mos9load.c:416-420) where MOS1, MOS2 and MOS6
    /// hold the junction at `GMIN*v - IS`.
    #[inline]
    pub(in crate::device::mosfet::classic) fn cubic_reverse_body_junction(&self) -> bool {
        self.body_junction_model == MosBodyJunctionModel::NgspiceReverseClamp
            && matches!(self.level, 3 | 9)
    }

    #[inline]
    #[cfg(test)]
    pub(in crate::device::mosfet::classic) fn junction_diode_current(
        &self,
        isat: Value,
        v: Value,
        gmin: Value,
    ) -> Value {
        let isat = if isat.is_finite() && isat > 0.0 {
            isat
        } else {
            0.0
        };
        let gmin = gmin.max(0.0);
        let nvt = self.body_junction_thermal_voltage();
        if self.uses_linearized_reverse_body_junction() && v <= 0.0 {
            return (isat / nvt + gmin) * v;
        }
        if v <= -3.0 * nvt && self.clamps_reverse_body_junction() {
            reverse_body_junction_tail(isat, v, nvt, gmin, self.cubic_reverse_body_junction()).0
        } else {
            let expv = (v / nvt).clamp(-80.0, 80.0).exp();
            isat * (expv - 1.0) + gmin * v
        }
    }

    #[inline]
    #[cfg(test)]
    pub(in crate::device::mosfet::classic) fn junction_diode_conductance(
        &self,
        isat: Value,
        v: Value,
        gmin: Value,
    ) -> Value {
        let isat = if isat.is_finite() && isat > 0.0 {
            isat
        } else {
            0.0
        };
        let gmin = gmin.max(0.0);
        let nvt = self.body_junction_thermal_voltage();
        if self.uses_linearized_reverse_body_junction() && v <= 0.0 {
            return isat / nvt + gmin;
        }
        if v <= -3.0 * nvt && self.clamps_reverse_body_junction() {
            reverse_body_junction_tail(isat, v, nvt, gmin, self.cubic_reverse_body_junction()).1
        } else {
            let expv = (v / nvt).clamp(-80.0, 80.0).exp();
            (isat / nvt) * expv + gmin
        }
    }

    #[inline]
    pub(crate) fn effective_body_junction_saturation_current(&self, area: Value) -> Value {
        if matches!(self.level, 4 | 5) {
            // Legacy BSIM has no IS fallback: each junction independently
            // floors JS*area before the parallel instances are summed.
            return (self.js_bulk * area).max(1e-15) * self.multiplicity;
        }
        // MOS1/2/3/6/9 select IS for both junctions if either area is
        // absent (ngspice mos*load.c and Xyce MOSFET1/2/3/6). The legacy
        // BSIM families have a separate per-junction area policy.
        let areas_present = !matches!(self.level, 1 | 2 | 3 | 6 | 9)
            || (self.source_area > 0.0 && self.drain_area > 0.0);
        let area_scaled = if self.js_bulk > 0.0 && area > 0.0 && areas_present {
            self.js_bulk * area
        } else {
            self.is_bulk
        };
        if area_scaled > 0.0 {
            area_scaled * self.multiplicity
        } else {
            0.0
        }
    }

    #[inline]
    pub(crate) fn source_zero_bias_bottom_junction_capacitance(&self) -> Value {
        self.source_bulk_cap_zero_bias
            .unwrap_or(self.cj * self.source_area)
            .max(0.0)
            * self.multiplicity
    }

    #[inline]
    pub(crate) fn drain_zero_bias_bottom_junction_capacitance(&self) -> Value {
        self.drain_bulk_cap_zero_bias
            .unwrap_or(self.cj * self.drain_area)
            .max(0.0)
            * self.multiplicity
    }

    #[inline]
    pub(crate) fn source_zero_bias_sidewall_junction_capacitance(&self) -> Value {
        (self.cjsw * self.source_perimeter).max(0.0) * self.multiplicity
    }

    #[inline]
    pub(crate) fn drain_zero_bias_sidewall_junction_capacitance(&self) -> Value {
        (self.cjsw * self.drain_perimeter).max(0.0) * self.multiplicity
    }

    /// The charges at `voltage` of the bottom's and the sidewall's depletion
    /// capacitance, `c0*PB*(1 - arg^(1-M))/(1-M)` of one that is `c0` at no
    /// bias, and what the bias scales each by, `arg^-M`. `arg` is one less
    /// than `ratio`, V/PB; see `graded_depletion_charge` for why the charge is
    /// not formed from it.
    #[inline]
    fn graded_junctions(
        voltage: Value,
        ratio: Value,
        arg: Value,
        bulk_potential: Value,
        capacitances: [(Value, Value); 2],
    ) -> [(Value, Value); 2] {
        let mut log_arg = None;
        capacitances.map(|(c0, grading)| {
            // Most cards give one of the two capacitances, and the scaling of
            // the other, two transcendental functions, multiplies zero.
            if c0 <= 0.0 {
                return (0.0, 0.0);
            }
            if (grading - 0.5).abs() < 1e-15 {
                // An abrupt junction's 2*PB*(1 - root) is the voltage over the
                // mean of one and the root, which cancels nothing.
                let root = arg.sqrt();
                return (c0 * (2.0 * voltage / (1.0 + root)), 1.0 / root);
            }
            // ln(arg) without rounding 1 - V/PB to one near zero bias.
            let log_arg = *log_arg.get_or_insert_with(|| {
                if arg > 1e-18 {
                    (-ratio).ln_1p()
                } else {
                    arg.ln()
                }
            });
            let charge = crate::device::semiconductor::graded_depletion_charge(
                bulk_potential,
                grading,
                log_arg,
            );
            (c0 * charge, (-grading * arg.ln()).exp())
        })
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn junction_depletion_charge_and_capacitance(
        junction_voltage: Value,
        bottom_zero_bias_cap: Value,
        sidewall_zero_bias_cap: Value,
        bulk_potential: Value,
        bottom_grading: Value,
        sidewall_grading: Value,
        forward_cap_coeff: Value,
    ) -> (Value, Value) {
        let bottom_zero_bias_cap = bottom_zero_bias_cap.max(0.0);
        let sidewall_zero_bias_cap = sidewall_zero_bias_cap.max(0.0);
        if bottom_zero_bias_cap == 0.0 && sidewall_zero_bias_cap == 0.0 {
            return (0.0, 0.0);
        }

        let bulk_potential = bulk_potential.max(1e-12);
        let forward_cap_coeff = forward_cap_coeff.clamp(0.0, 0.999_999_999_999);
        let depletion_corner = forward_cap_coeff * bulk_potential;
        let capacitances = [
            (bottom_zero_bias_cap, bottom_grading),
            (sidewall_zero_bias_cap, sidewall_grading),
        ];
        let graded = |voltage, ratio, arg| {
            Self::graded_junctions(voltage, ratio, arg, bulk_potential, capacitances)
        };

        if junction_voltage < depletion_corner {
            let ratio = junction_voltage / bulk_potential;
            let arg = (1.0 - ratio).max(1e-18);
            let [bottom, sidewall] = graded(junction_voltage, ratio, arg);
            let capacitance =
                (bottom_zero_bias_cap * bottom.1 + sidewall_zero_bias_cap * sidewall.1).max(0.0);
            return (bottom.0 + sidewall.0, capacitance);
        }

        let arg = (1.0 - forward_cap_coeff).max(1e-18);
        let [
            (bottom_charge, bottom_scale),
            (sidewall_charge, sidewall_scale),
        ] = graded(depletion_corner, forward_cap_coeff, arg);
        let f2 = bottom_zero_bias_cap
            * (1.0 - forward_cap_coeff * (1.0 + bottom_grading))
            * bottom_scale
            / arg
            + sidewall_zero_bias_cap
                * (1.0 - forward_cap_coeff * (1.0 + sidewall_grading))
                * sidewall_scale
                / arg;
        let f3 = bottom_zero_bias_cap * bottom_grading * bottom_scale / arg / bulk_potential
            + sidewall_zero_bias_cap * sidewall_grading * sidewall_scale / arg / bulk_potential;
        let edge_charge = bottom_charge + sidewall_charge;
        let f4 =
            edge_charge - 0.5 * f3 * depletion_corner * depletion_corner - depletion_corner * f2;
        let charge = f4 + junction_voltage * (f2 + 0.5 * junction_voltage * f3);
        let capacitance = (f2 + junction_voltage * f3).max(0.0);
        (charge, capacitance)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_source_diode_nodes(&self) -> (NodeId, NodeId) {
        match self.mos_type {
            MosType::Nmos => (self.node_bulk, self.node_source),
            MosType::Pmos => (self.node_source, self.node_bulk),
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_drain_diode_nodes(&self) -> (NodeId, NodeId) {
        match self.mos_type {
            MosType::Nmos => (self.node_bulk, self.node_drain),
            MosType::Pmos => (self.node_drain, self.node_bulk),
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_source_diode_voltage(
        &self,
        vbs: Value,
    ) -> Value {
        match self.mos_type {
            MosType::Nmos => vbs,
            MosType::Pmos => -vbs,
        }
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_drain_diode_voltage(
        &self,
        vds: Value,
        vbs: Value,
    ) -> Value {
        let vbd = vbs - vds;
        match self.mos_type {
            MosType::Nmos => vbd,
            MosType::Pmos => -vbd,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_source_charge_nodes(&self) -> (NodeId, NodeId) {
        self.body_source_diode_nodes()
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_drain_charge_nodes(&self) -> (NodeId, NodeId) {
        self.body_drain_diode_nodes()
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_source_charge_branch_voltage(&self, vbs: Value) -> Value {
        self.body_source_diode_voltage(vbs)
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_drain_charge_branch_voltage(&self, vds: Value, vbs: Value) -> Value {
        self.body_drain_diode_voltage(vds, vbs)
    }

    /// Structural presence mask for the source/drain depletion-charge branches.
    ///
    /// Classic MOS models commonly omit CJ/CJSW and explicit CBD/CBS.  In
    /// that case these branches are identically zero for every bias and can be
    /// left out of the transient hot path.  Bit 0 denotes source-body charge;
    /// bit 1 denotes drain-body charge.
    #[inline]
    #[doc(hidden)]
    pub fn body_junction_charge_mask(&self) -> u8 {
        let source_active = self.source_zero_bias_bottom_junction_capacitance() > 0.0
            || self.source_zero_bias_sidewall_junction_capacitance() > 0.0;
        let drain_active = self.drain_zero_bias_bottom_junction_capacitance() > 0.0
            || self.drain_zero_bias_sidewall_junction_capacitance() > 0.0;
        u8::from(source_active) | (u8::from(drain_active) << 1)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_source_junction_current_and_conductance(
        &self,
        vbs: Value,
    ) -> (Value, Value) {
        let vd = self.body_source_diode_voltage(vbs);
        let isat = self.effective_body_junction_saturation_current(self.source_area);
        self.junction_diode_current_and_conductance(isat, vd, self.junction_gmin)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_source_junction_current_and_conductance_with_constants(
        &self,
        vbs: Value,
        constants: &ClassicMosTransientConstants,
    ) -> (Value, Value) {
        let vd = self.body_source_diode_voltage(vbs);
        self.junction_diode_current_and_conductance_with_constants(
            constants.source_body,
            vd,
            constants,
        )
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_drain_junction_current_and_conductance(
        &self,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value) {
        let vd = self.body_drain_diode_voltage(vds, vbs);
        let isat = self.effective_body_junction_saturation_current(self.drain_area);
        self.junction_diode_current_and_conductance(isat, vd, self.junction_gmin)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_drain_junction_current_and_conductance_with_constants(
        &self,
        vds: Value,
        vbs: Value,
        constants: &ClassicMosTransientConstants,
    ) -> (Value, Value) {
        let vd = self.body_drain_diode_voltage(vds, vbs);
        self.junction_diode_current_and_conductance_with_constants(
            constants.drain_body,
            vd,
            constants,
        )
    }

    #[inline]
    fn body_junction_charge_and_capacitance(
        &self,
        voltage: Value,
        bottom_capacitance: Value,
        sidewall_capacitance: Value,
    ) -> (Value, Value) {
        if let Some(model) = &self.legacy_bsim_model {
            // b1ld.c/b2ld.c use separate bottom/sidewall potentials and
            // a quadratic forward charge continuation beginning at zero.
            // The shared law also evaluates the continuous MJ=1 limit.
            let bottom = crate::device::semiconductor::depletion_charge_and_capacitance(
                voltage,
                bottom_capacitance,
                self.pb,
                self.mj,
                0.0,
            );
            let sidewall = crate::device::semiconductor::depletion_charge_and_capacitance(
                voltage,
                sidewall_capacitance,
                model.sidewall_junction_potential(),
                self.mjsw,
                0.0,
            );
            return (bottom.0 + sidewall.0, bottom.1 + sidewall.1);
        }
        Self::junction_depletion_charge_and_capacitance(
            voltage,
            bottom_capacitance,
            sidewall_capacitance,
            self.pb,
            self.mj,
            self.mjsw,
            self.fc,
        )
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_source_junction_charge_and_capacitance_at(&self, vbs: Value) -> (Value, Value) {
        self.body_junction_charge_and_capacitance(
            self.body_source_diode_voltage(vbs),
            self.source_zero_bias_bottom_junction_capacitance(),
            self.source_zero_bias_sidewall_junction_capacitance(),
        )
    }

    #[inline]
    #[doc(hidden)]
    pub fn body_drain_junction_charge_and_capacitance_at(
        &self,
        vds: Value,
        vbs: Value,
    ) -> (Value, Value) {
        self.body_junction_charge_and_capacitance(
            self.body_drain_diode_voltage(vds, vbs),
            self.drain_zero_bias_bottom_junction_capacitance(),
            self.drain_zero_bias_sidewall_junction_capacitance(),
        )
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_source_junction_linearization(
        &self,
        vbs: Value,
    ) -> (NodeId, NodeId, Value, Value) {
        let (anode, cathode) = self.body_source_diode_nodes();
        let vd = self.body_source_diode_voltage(vbs);
        let (id, gd) = self.body_source_junction_current_and_conductance(vbs);
        let ieq = id - gd * vd;
        (anode, cathode, gd, ieq)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_source_junction_linearization_cached(
        &self,
        vbs: Value,
        cache_matches: bool,
    ) -> (NodeId, NodeId, Value, Value) {
        if !cache_matches {
            return self.body_source_junction_linearization(vbs);
        }
        let (anode, cathode) = self.body_source_diode_nodes();
        let vd = self.body_source_diode_voltage(vbs);
        (anode, cathode, self.gbs, self.ibs - self.gbs * vd)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_drain_junction_linearization(
        &self,
        vds: Value,
        vbs: Value,
    ) -> (NodeId, NodeId, Value, Value) {
        let (anode, cathode) = self.body_drain_diode_nodes();
        let vd = self.body_drain_diode_voltage(vds, vbs);
        let (id, gd) = self.body_drain_junction_current_and_conductance(vds, vbs);
        let ieq = id - gd * vd;
        (anode, cathode, gd, ieq)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn body_drain_junction_linearization_cached(
        &self,
        vds: Value,
        vbs: Value,
        cache_matches: bool,
    ) -> (NodeId, NodeId, Value, Value) {
        if !cache_matches {
            return self.body_drain_junction_linearization(vds, vbs);
        }
        let (anode, cathode) = self.body_drain_diode_nodes();
        let vd = self.body_drain_diode_voltage(vds, vbs);
        (anode, cathode, self.gbd, self.ibd - self.gbd * vd)
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn stamp_diode_linearization(
        matrix: &mut impl MatrixStamper,
        anode: NodeId,
        cathode: NodeId,
        gd: Value,
        ieq: Value,
    ) {
        if anode == cathode || (gd == 0.0 && ieq == 0.0) {
            return;
        }

        matrix.stamp(anode, anode, gd);
        matrix.stamp(anode, cathode, -gd);
        matrix.stamp(cathode, anode, -gd);
        matrix.stamp(cathode, cathode, gd);
        matrix.stamp_rhs(anode, -ieq);
        matrix.stamp_rhs(cathode, ieq);
    }

    #[inline]
    pub(in crate::device::mosfet::classic) fn stamp_diode_linearization_direct(
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        anode: NodeId,
        cathode: NodeId,
        gd: Value,
        ieq: Value,
    ) {
        if anode == cathode || (gd == 0.0 && ieq == 0.0) {
            return;
        }

        if anode > 0 {
            matrix.add(anode - 1, anode - 1, gd);
            if cathode > 0 {
                matrix.add(anode - 1, cathode - 1, -gd);
            }
            rhs[anode - 1] -= ieq;
        }
        if cathode > 0 {
            if anode > 0 {
                matrix.add(cathode - 1, anode - 1, -gd);
            }
            matrix.add(cathode - 1, cathode - 1, gd);
            rhs[cathode - 1] += ieq;
        }
    }

    /// Stamp a source-body junction through its prelinked diagonal when the
    /// bulk is ground. Non-grounded bulks retain the general sparse path.
    #[inline]
    pub(in crate::device::mosfet::classic) fn stamp_body_source_linearization_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        anode: NodeId,
        cathode: NodeId,
        gd: Value,
        ieq: Value,
    ) {
        if self.node_bulk != 0 {
            Self::stamp_diode_linearization_direct(matrix, rhs, anode, cathode, gd, ieq);
            return;
        }
        if anode == cathode || (gd == 0.0 && ieq == 0.0) {
            return;
        }
        if let Some(index) = self.indices.ss {
            matrix.stamp_direct(index, gd);
        }
        if anode > 0 {
            rhs[anode - 1] -= ieq;
        }
        if cathode > 0 {
            rhs[cathode - 1] += ieq;
        }
    }

    /// Stamp a drain-body junction through its prelinked diagonal when the
    /// bulk is ground. Non-grounded bulks retain the general sparse path.
    #[inline]
    pub(in crate::device::mosfet::classic) fn stamp_body_drain_linearization_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        anode: NodeId,
        cathode: NodeId,
        gd: Value,
        ieq: Value,
    ) {
        if self.node_bulk != 0 {
            Self::stamp_diode_linearization_direct(matrix, rhs, anode, cathode, gd, ieq);
            return;
        }
        if anode == cathode || (gd == 0.0 && ieq == 0.0) {
            return;
        }
        if let Some(index) = self.indices.dd {
            matrix.stamp_direct(index, gd);
        }
        if anode > 0 {
            rhs[anode - 1] -= ieq;
        }
        if cathode > 0 {
            rhs[cathode - 1] += ieq;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: Value, expected: Value, label: &str) {
        let tol = 1.0e-12 * actual.abs().max(expected.abs()).max(1.0);
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: actual={actual:.12e} expected={expected:.12e} tol={tol:.12e}"
        );
    }

    /// Near zero bias the level 1-3 bulk junction charge is
    /// `c0*v*(1 + M*v/(2*PB))` per component to second order, and it keeps
    /// that relative precision however small the bias: a companion divides
    /// the charge's absolute error by dt, so a charge rounded to a quantum of
    /// `PB*c0*EPSILON` left a 1e-19 s step unable to move it at all.
    #[test]
    fn bulk_junction_charge_keeps_its_relative_precision_near_zero_bias() {
        let (bottom, sidewall, fc) = (5e-12, 2e-13, 0.5);
        for (pb, mj, mjsw) in [(0.8, 0.5, 0.33), (0.3, 0.33, 1.0), (9.99, 1.2861, 0.5)] {
            for v in [1e-18, -1e-18, 3.4e-18, -3.4e-18, 1e-12, -1e-9] {
                let (charge, _) = Mosfet::junction_depletion_charge_and_capacitance(
                    v, bottom, sidewall, pb, mj, mjsw, fc,
                );
                let expected = bottom * v * (1.0 + 0.5 * mj * v / pb)
                    + sidewall * v * (1.0 + 0.5 * mjsw * v / pb);
                assert!(
                    (charge - expected).abs() <= expected.abs() * 1e-12,
                    "Q({v:e}) = {charge:e}, expected {expected:e} (PB={pb}, MJ={mj}, MJSW={mjsw})"
                );
            }
        }
    }

    /// The abrupt junction's own form of the charge is the graded law at half,
    /// each good to a few roundings.
    #[test]
    fn abrupt_junction_charge_is_the_graded_law_at_half() {
        let (c0, pb, fc) = (4.5e-15, 0.8, 0.5);
        for v in [
            -60.0, -20.0, -3.3, -0.7, -1e-3, -1e-9, 1e-12, 0.05, 0.3, 0.399,
        ] {
            let (charge, capacitance) =
                Mosfet::junction_depletion_charge_and_capacitance(v, c0, 0.0, pb, 0.5, 0.33, fc);
            let log_arg = (-v / pb).ln_1p();
            let graded =
                c0 * crate::device::semiconductor::graded_depletion_charge(pb, 0.5, log_arg);
            assert!(
                (charge - graded).abs() <= 16.0 * Value::EPSILON * graded.abs(),
                "Q({v:e}) = {charge:e}, by the graded law {graded:e}"
            );
            let scaling = (-0.5 * log_arg).exp();
            assert!((capacitance - c0 * scaling).abs() <= 16.0 * Value::EPSILON * capacitance);
        }
    }

    #[test]
    fn legacy_bsim_junction_charge_has_independent_potentials_and_consistent_slopes() {
        use std::collections::HashMap;
        for level in [4, 5] {
            for p in [1.0, -1.0] {
                for grading in [0.0, 0.5, 1.0, 1.0 - 1e-10, 1.0 + 1e-10, 2.0] {
                    let mos = if p > 0.0 {
                        Mosfet::new_nmos("M1".into(), 1, 2, 3, 4)
                    } else {
                        Mosfet::new_pmos("M1".into(), 1, 2, 3, 4)
                    }
                    .with_params(&HashMap::from([
                        ("LEVEL".into(), level as Value),
                        ("TOX".into(), 0.03),
                        ("PB".into(), 0.8),
                        ("PBSW".into(), 0.2),
                        ("MJ".into(), grading),
                        ("MJSW".into(), grading),
                        ("CJ".into(), 1e-3),
                        ("CJSW".into(), 1e-9),
                    ]))
                    .with_instance_params(&[
                        ("AD".into(), 2e-12),
                        ("AS".into(), 3e-12),
                        ("PD".into(), 4e-6),
                        ("PS".into(), 5e-6),
                        ("M".into(), 2.5),
                        ("NF".into(), 2.0),
                    ]);
                    for bias in [-2.0_f64, -0.5, -1e-18, 0.0, 1e-18, 0.05, 0.2, 0.6] {
                        for (drain, bottom, sidewall) in
                            [(false, 15e-15, 25e-15), (true, 10e-15, 20e-15)]
                        {
                            let evaluate = |v| {
                                if drain {
                                    mos.body_drain_junction_charge_and_capacitance_at(
                                        p * 0.3,
                                        p * (v + 0.3),
                                    )
                                } else {
                                    mos.body_source_junction_charge_and_capacitance_at(p * v)
                                }
                            };
                            // Avoid adding a tiny bias to the drain offset in
                            // cases intended to exercise the near-zero limit.
                            if drain && bias != 0.0 && bias.abs() < 1e-16 {
                                continue;
                            }
                            let (q, c) = evaluate(bias);
                            let mut expected_c = 0.0;
                            let mut expected_q = 0.0;
                            for (c0, phi) in [(bottom, 0.8), (sidewall, 0.2)] {
                                if bias >= 0.0 {
                                    expected_c += c0 * (1.0 + grading * bias / phi);
                                    expected_q += c0 * bias * (1.0 + 0.5 * grading * bias / phi);
                                } else {
                                    expected_c += c0 / (1.0 - bias / phi).powf(grading);
                                    // Independent closed forms for the constant,
                                    // square-root and logarithmic junction laws.
                                    expected_q += if grading == 0.0 {
                                        c0 * bias
                                    } else if grading == 0.5 {
                                        2.0 * c0 * bias / (1.0 + (1.0 - bias / phi).sqrt())
                                    } else if grading == 1.0 {
                                        -c0 * phi * (-bias / phi).ln_1p()
                                    } else {
                                        0.0
                                    }; // General grading is checked by dQ/dV below.
                                }
                            }
                            assert!((c - expected_c).abs() < expected_c.abs() * 1e-12 + 1e-29);
                            if bias >= 0.0 || matches!(grading, 0.0 | 0.5 | 1.0) {
                                assert!(
                                    (q - expected_q).abs() < expected_q.abs() * 1e-12 + 1e-45,
                                    "L{level} p={p} v={bias} m={grading}: {q} vs {expected_q}"
                                );
                            }
                            let h = 1e-6;
                            let slope = (evaluate(bias + h).0 - evaluate(bias - h).0) / (2.0 * h);
                            assert!(
                                (slope - c).abs() < c.abs() * 1e-8 + 1e-27,
                                "L{level} p={p} v={bias} m={grading}: dQ/dV={slope} C={c}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn legacy_bsim_body_constants_and_limiting_preserve_per_instance_laws() {
        for level in [4, 5] {
            for temperature in [233.15, 300.15, 358.15] {
                for m in [1.0, 2.5] {
                    let mut mos = Mosfet::new_nmos("m1".to_owned(), 1, 2, 3, 0)
                        .with_level(level)
                        .with_params(&std::collections::HashMap::from([("JS".to_owned(), 1e4)]));
                    mos.source_area = 0.0;
                    mos.drain_area = 1e-12;
                    mos.multiplicity = m;
                    mos.set_temperature(temperature, 300.15);
                    let constants = mos.classic_transient_constants();
                    assert_eq!(constants.body_junction_nvt, VT_REFERENCE);
                    assert_eq!(constants.source_body.0, m * 1e-15);
                    assert_eq!(constants.drain_body.0, m * 1e-8);
                    for (isat, critical) in [
                        (1e-15, constants.source_body_vcrit),
                        (1e-8, constants.drain_body_vcrit),
                    ] {
                        let expected = VT_REFERENCE * (VT_REFERENCE / (2.0_f64.sqrt() * isat)).ln();
                        assert!((critical - expected).abs() < 1e-14);
                        let current = mos.junction_diode_current(isat * m, -0.2, 0.0);
                        let expected = -0.2 * isat * m / VT_REFERENCE;
                        assert!((current - expected).abs() < expected.abs() * 1e-14);
                    }
                }
            }
        }
    }

    #[test]
    fn xyce_classic_reverse_body_junction_linearizes_from_zero_bias() {
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0).with_level(6);
        mos.set_body_junction_model(MosBodyJunctionModel::XyceClassicLinearizedReverse);

        let isat = 1.0e-14;
        let gmin = 1.0e-12;
        let reverse_voltage = -2.62;
        let expected_conductance = isat / mos.body_junction_thermal_voltage() + gmin;

        assert_close(
            mos.junction_diode_current(isat, reverse_voltage, gmin),
            expected_conductance * reverse_voltage,
            "Xyce reverse current",
        );
        assert_close(
            mos.junction_diode_conductance(isat, reverse_voltage, gmin),
            expected_conductance,
            "Xyce reverse conductance",
        );
    }

    #[test]
    fn ngspice_reverse_body_junction_keeps_deep_reverse_clamp() {
        let mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0).with_level(6);

        let isat = 1.0e-14;
        let gmin = 1.0e-12;
        let reverse_voltage = -2.62;

        assert_close(
            mos.junction_diode_current(isat, reverse_voltage, gmin),
            gmin * reverse_voltage - isat,
            "ngspice reverse current",
        );
        assert_close(
            mos.junction_diode_conductance(isat, reverse_voltage, gmin),
            gmin,
            "ngspice reverse conductance",
        );
    }

    #[test]
    fn fused_body_junction_evaluation_matches_separate_laws_bit_exactly() {
        let mut ngspice = Mosfet::new_nmos("mn".to_string(), 1, 2, 3, 0).with_level(1);
        let mut xyce = ngspice.clone();
        xyce.set_body_junction_model(MosBodyJunctionModel::XyceClassicLinearizedReverse);
        ngspice.vt = 0.026_001;
        xyce.vt = ngspice.vt;

        for mos in [&ngspice, &xyce] {
            for isat in [0.0, 1.0e-14, 2.5e-9, Value::NAN] {
                for voltage in [-2.62, -0.1, -0.078_003, -1.0e-9, 0.0, 0.1, 0.9] {
                    let gmin = 1.0e-12;
                    let (current, conductance) =
                        mos.junction_diode_current_and_conductance(isat, voltage, gmin);
                    assert_eq!(
                        current.to_bits(),
                        mos.junction_diode_current(isat, voltage, gmin).to_bits(),
                        "current mismatch for isat={isat:e}, voltage={voltage:e}"
                    );
                    assert_eq!(
                        conductance.to_bits(),
                        mos.junction_diode_conductance(isat, voltage, gmin)
                            .to_bits(),
                        "conductance mismatch for isat={isat:e}, voltage={voltage:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn body_junction_charge_mask_tracks_only_structurally_active_branches() {
        let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 0);
        assert_eq!(mos.body_junction_charge_mask(), 0);

        mos.cj = 2.0e-4;
        mos.source_area = 1.0e-12;
        assert_eq!(mos.body_junction_charge_mask(), 1);

        mos.drain_area = 2.0e-12;
        assert_eq!(mos.body_junction_charge_mask(), 3);

        mos.cj = 0.0;
        mos.source_area = 0.0;
        mos.drain_area = 0.0;
        mos.source_bulk_cap_zero_bias = Some(3.0e-15);
        assert_eq!(mos.body_junction_charge_mask(), 1);

        mos.source_bulk_cap_zero_bias = None;
        mos.cjsw = 5.0e-10;
        mos.drain_perimeter = 4.0e-6;
        assert_eq!(mos.body_junction_charge_mask(), 2);
    }

    #[test]
    fn grounded_bulk_linked_junction_stamps_match_general_path_exactly() {
        use crate::device::NonlinearDevice;

        let candidate = [1.2, 1.8];
        for mut mos in [
            Mosfet::new_nmos("mn".to_string(), 1, 2, 0, 0),
            Mosfet::new_pmos("mp".to_string(), 1, 2, 0, 0),
        ] {
            let triplets: Vec<_> = (0..2)
                .flat_map(|row| (0..2).map(move |col| (row, col, 0.0)))
                .collect();
            let mut linked = StaticMatrix::from_triplets(2, 2, &triplets).expect("linked matrix");
            let mut general = StaticMatrix::from_triplets(2, 2, &triplets).expect("general matrix");
            mos.link(&linked);
            mos.update(&candidate);
            let (source_anode, source_cathode, gbs, ieq_bs) =
                mos.body_source_junction_linearization_cached(mos.eval_vbs, true);
            let (drain_anode, drain_cathode, gbd, ieq_bd) =
                mos.body_drain_junction_linearization_cached(mos.eval_vds, mos.eval_vbs, true);
            let mut linked_rhs = vec![0.0; 2];
            let mut general_rhs = vec![0.0; 2];

            mos.stamp_body_source_linearization_direct(
                &mut linked,
                &mut linked_rhs,
                source_anode,
                source_cathode,
                gbs,
                ieq_bs,
            );
            mos.stamp_body_drain_linearization_direct(
                &mut linked,
                &mut linked_rhs,
                drain_anode,
                drain_cathode,
                gbd,
                ieq_bd,
            );
            Mosfet::stamp_diode_linearization_direct(
                &mut general,
                &mut general_rhs,
                source_anode,
                source_cathode,
                gbs,
                ieq_bs,
            );
            Mosfet::stamp_diode_linearization_direct(
                &mut general,
                &mut general_rhs,
                drain_anode,
                drain_cathode,
                gbd,
                ieq_bd,
            );

            assert_eq!(linked_rhs, general_rhs);
            assert_eq!(linked.values_mut(), general.values_mut());
        }
    }
}
