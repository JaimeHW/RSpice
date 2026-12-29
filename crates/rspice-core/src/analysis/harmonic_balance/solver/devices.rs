//! Nonlinear device parameter builders and time-domain evaluation helpers.

use super::*;

/// Largest junction exponent evaluated exactly; beyond it the exponential is
/// continued linearly so the current keeps responding to the voltage.
const MAX_EXP_ARG: Value = 40.0;

/// Keep one sample's compact-device stamps local. MOS charge is the largest
/// case: three bulk entries plus four intrinsic terminals, and seven bulk
/// derivatives plus the 4x4 intrinsic charge Jacobian. Preserve insertion
/// order even for tied terminals and repeated matrix entries.
pub(super) type NodeStamps = Stamps<(usize, Value), 7>;
pub(super) type MatrixStamps = Stamps<((usize, usize), Value), 23>;

pub(super) struct Stamps<T, const N: usize> {
    values: [T; N],
    len: usize,
}

impl<T: Copy + Default, const N: usize> Default for Stamps<T, N> {
    fn default() -> Self {
        Self {
            values: [T::default(); N],
            len: 0,
        }
    }
}

impl<T: Copy + Default, const N: usize, const M: usize> From<[T; M]> for Stamps<T, N> {
    fn from(entries: [T; M]) -> Self {
        let mut stamps = Self::default();
        stamps.extend(entries);
        stamps
    }
}

impl<T: Copy, const N: usize> Stamps<T, N> {
    fn extend<const M: usize>(&mut self, entries: [T; M]) {
        self.values[self.len..self.len + M].copy_from_slice(&entries);
        self.len += M;
    }

    fn push(&mut self, entry: T) {
        self.values[self.len] = entry;
        self.len += 1;
    }
}

impl<T, const N: usize> IntoIterator for Stamps<T, N> {
    type Item = T;
    type IntoIter = std::iter::Take<std::array::IntoIter<T, N>>;

    fn into_iter(self) -> Self::IntoIter {
        self.values.into_iter().take(self.len)
    }
}

/// A compact device contributes one mechanism (diode or switch) or
/// three (FET). Keep both the terminal pairs and each phase's intensities
/// inline, in the order used for the published branch labels.
#[derive(Debug, PartialEq)]
pub(super) enum NoiseBranches<T> {
    One([T; 1]),
    Three([T; 3]),
}

impl<T> std::ops::Deref for NoiseBranches<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match self {
            Self::One(values) => values,
            Self::Three(values) => values,
        }
    }
}

/// A non-negative value represented as `mantissa * 2^exponent` without
/// forcing the physical value through binary64's direct exponent range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ScaledNonnegative {
    pub(crate) mantissa: Value,
    pub(crate) exponent: i32,
}

impl ScaledNonnegative {
    pub(crate) const ZERO: Self = Self {
        mantissa: 0.0,
        exponent: 0,
    };

    fn checked_product(factors: &[Value]) -> Result<Self, &'static str> {
        if factors
            .iter()
            .any(|factor| !factor.is_finite() || *factor < 0.0)
        {
            return Err("a noise-intensity factor is non-finite or negative");
        }
        if factors.contains(&0.0) {
            return Ok(Self::ZERO);
        }

        let mut value = Self {
            mantissa: 1.0,
            exponent: 0,
        };
        value.checked_multiply(factors)?;
        Ok(value)
    }

    fn checked_multiply(&mut self, factors: &[Value]) -> Result<(), &'static str> {
        if factors
            .iter()
            .any(|factor| !factor.is_finite() || *factor < 0.0)
        {
            return Err("a noise-intensity factor is non-finite or negative");
        }
        if self.mantissa == 0.0 || factors.contains(&0.0) {
            *self = Self::ZERO;
            return Ok(());
        }

        for &factor in factors {
            let factor_exponent = libm::ilogb(factor);
            let factor_mantissa = libm::scalbn(factor, -factor_exponent);
            self.mantissa *= factor_mantissa;
            let mantissa_exponent = libm::ilogb(self.mantissa);
            self.mantissa = libm::scalbn(self.mantissa, -mantissa_exponent);
            self.exponent = self
                .exponent
                .checked_add(factor_exponent)
                .and_then(|value| value.checked_add(mantissa_exponent))
                .ok_or("a noise-intensity product exponent exceeds this platform")?;
        }
        if !self.mantissa.is_finite() || !(1.0..2.0).contains(&self.mantissa) {
            return Err("a normalized noise-intensity product mantissa is invalid");
        }
        Ok(())
    }
}

/// Ideal-junction current and conductance `Is*(exp(v/nvt) - 1)`.
///
/// Above `MAX_EXP_ARG` the exponential is replaced by its tangent line, which
/// keeps current and conductance C1-continuous and mutually consistent; a hard
/// clamp would flatten the current while the Jacobian still reported the full
/// exponential slope, stalling Newton far from the solution. Deep reverse bias
/// needs no guard: `exp` underflows gracefully.
fn junction_current(is: Value, v: Value, nvt: Value) -> (Value, Value) {
    let arg = v / nvt;
    if arg > MAX_EXP_ARG {
        let e = MAX_EXP_ARG.exp();
        let g = is * e / nvt;
        let i = is * (e - 1.0) + g * (v - MAX_EXP_ARG * nvt);
        (i, g)
    } else {
        let e = arg.exp();
        (is * (e - 1.0), is * e / nvt)
    }
}

/// Depletion charge and capacitance of a graded junction.
///
/// SPICE convention: below the forward knee `fc*vj` the textbook power-law
/// holds; above it both charge and capacitance continue with the standard
/// linearized form, C1-continuous at the knee.
fn depletion_charge(cap: &DepletionCap, v: Value) -> (Value, Value) {
    crate::device::semiconductor::depletion_charge_and_capacitance(
        v, cap.cj0, cap.vj, cap.m, cap.fc,
    )
}

impl NonlinearDeviceParams {
    /// Create diode parameters
    pub fn diode(is: Value, n: Value) -> Self {
        Self {
            is,
            n,
            ..Default::default()
        }
    }

    /// Create MOSFET parameters
    ///
    /// `vth` is the effective polarity-frame threshold: pass VTO for NMOS and
    /// -VTO for PMOS so depletion devices keep their sign.
    pub fn mosfet(vth: Value, kp: Value, lambda: Value) -> Self {
        Self {
            vth,
            kp,
            lambda,
            ..Default::default()
        }
    }

    /// Create JFET parameters
    pub fn jfet(vto: Value, beta: Value, lambda: Value, is: Value) -> Self {
        Self {
            vth: vto,
            kp: beta,
            lambda,
            is,
            ..Default::default()
        }
    }

    /// Create voltage-controlled switch parameters
    pub(crate) fn voltage_switch(
        vt: Value,
        vh: Value,
        ron: Value,
        roff: Value,
        smooth: Value,
    ) -> Self {
        Self {
            vth: vt,
            vh,
            ron,
            roff,
            smooth,
            ..Default::default()
        }
    }
}

impl NonlinearDeviceInstance {
    /// Create a diode instance
    pub fn diode(anode: usize, cathode: usize, is: Value, n: Value) -> Self {
        Self {
            device_type: NonlinearDeviceType::Diode,
            terminals: vec![anode, cathode],
            params: NonlinearDeviceParams::diode(is, n),
        }
    }

    /// Create an NMOS instance (`vth` is VTO)
    pub fn nmos(
        drain: usize,
        gate: usize,
        source: usize,
        bulk: usize,
        vth: Value,
        kp: Value,
        lambda: Value,
    ) -> Self {
        Self {
            device_type: NonlinearDeviceType::Nmos,
            terminals: vec![drain, gate, source, bulk],
            params: NonlinearDeviceParams::mosfet(vth, kp, lambda),
        }
    }

    /// Create a PMOS instance (`vth` is the effective threshold, i.e. -VTO)
    pub fn pmos(
        drain: usize,
        gate: usize,
        source: usize,
        bulk: usize,
        vth: Value,
        kp: Value,
        lambda: Value,
    ) -> Self {
        Self {
            device_type: NonlinearDeviceType::Pmos,
            terminals: vec![drain, gate, source, bulk],
            params: NonlinearDeviceParams::mosfet(vth, kp, lambda),
        }
    }

    /// Create an N-channel JFET instance
    pub fn njfet(
        drain: usize,
        gate: usize,
        source: usize,
        vto: Value,
        beta: Value,
        lambda: Value,
        is: Value,
    ) -> Self {
        Self {
            device_type: NonlinearDeviceType::Njfet,
            terminals: vec![drain, gate, source],
            params: NonlinearDeviceParams::jfet(vto, beta, lambda, is),
        }
    }

    /// Create a P-channel JFET instance
    pub fn pjfet(
        drain: usize,
        gate: usize,
        source: usize,
        vto: Value,
        beta: Value,
        lambda: Value,
        is: Value,
    ) -> Self {
        Self {
            device_type: NonlinearDeviceType::Pjfet,
            terminals: vec![drain, gate, source],
            params: NonlinearDeviceParams::jfet(vto, beta, lambda, is),
        }
    }

    /// Create a voltage-controlled switch instance
    pub(crate) fn voltage_switch(nodes: HbSwitchNodes, model: HbVoltageSwitchModel) -> Self {
        let HbSwitchNodes {
            node_pos,
            node_neg,
            ctrl_pos,
            ctrl_neg,
        } = nodes;
        let HbVoltageSwitchModel {
            vt,
            vh,
            ron,
            roff,
            smooth,
        } = model;
        Self {
            device_type: NonlinearDeviceType::VoltageSwitch,
            terminals: vec![node_pos, node_neg, ctrl_pos, ctrl_neg],
            params: NonlinearDeviceParams::voltage_switch(vt, vh, ron, roff, smooth),
        }
    }

    /// Evaluate device current given terminal voltages
    /// Returns Vec of (node_index, current) pairs - current flowing INTO each node
    pub fn evaluate(&self, node_voltages: &[Value]) -> Vec<(usize, Value)> {
        self.evaluate_resolved(node_voltages, None, None)
            .into_iter()
            .collect()
    }

    fn evaluate_resolved(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> NodeStamps {
        match self.device_type {
            NonlinearDeviceType::Diode => self.eval_diode(node_voltages, diode_junction),
            NonlinearDeviceType::Nmos => self.eval_nmos(node_voltages),
            NonlinearDeviceType::Pmos => self.eval_pmos(node_voltages),
            NonlinearDeviceType::Njfet => self.eval_njfet(node_voltages),
            NonlinearDeviceType::Pjfet => self.eval_pjfet(node_voltages),
            NonlinearDeviceType::VoltageSwitch => self.eval_voltage_switch(node_voltages, branch),
        }
    }

    /// Compute Jacobian entries (∂I/∂V for each terminal pair)
    /// Returns Vec of ((from_node, to_node), dI/dV) - linearized conductance stamps
    pub fn jacobian(&self, node_voltages: &[Value]) -> Vec<((usize, usize), Value)> {
        self.jacobian_resolved(node_voltages, None, None)
            .into_iter()
            .collect()
    }

    fn jacobian_resolved(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> MatrixStamps {
        match self.device_type {
            NonlinearDeviceType::Diode => self.jac_diode(node_voltages, diode_junction),
            NonlinearDeviceType::Nmos => self.jac_nmos(node_voltages),
            NonlinearDeviceType::Pmos => self.jac_pmos(node_voltages),
            NonlinearDeviceType::Njfet => self.jac_jfet(1.0, node_voltages, true),
            NonlinearDeviceType::Pjfet => self.jac_jfet(-1.0, node_voltages, true),
            NonlinearDeviceType::VoltageSwitch => self.jac_voltage_switch(node_voltages, branch),
        }
    }

    /// The linearization the periodic small-signal analyses read: the
    /// Jacobian without the GMIN QSPICE loads from a JFET gate to its acting
    /// source, which it loads in DC and transient but not in AC. Periodic AC
    /// about a steady state at rest is then the stationary AC response.
    fn small_signal_jacobian_resolved(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> MatrixStamps {
        match self.device_type {
            NonlinearDeviceType::Njfet => self.jac_jfet(1.0, node_voltages, false),
            NonlinearDeviceType::Pjfet => self.jac_jfet(-1.0, node_voltages, false),
            _ => self.jacobian_resolved(node_voltages, diode_junction, branch),
        }
    }

    /// Refresh just the entries the device's noise law reads. The scratch
    /// slice spans electrical nodes only. Both ground sentinels (num_nodes
    /// and usize::MAX) must stay at zero even when waves includes MNA rows.
    pub(super) fn gather_noise_terminals(
        &self,
        waves: &[Vec<Value>],
        phase: usize,
        voltages: &mut [Value],
    ) {
        for &node in &self.terminals {
            if let Some(voltage) = voltages.get_mut(node) {
                *voltage = waves[node][phase];
            }
        }
    }

    /// Noise branch terminal pairs, ordered to match `noise_intensities`:
    /// the device injects a white current-noise source between each pair
    /// whose intensity is periodically modulated by the operating point.
    pub(super) fn noise_branches(&self) -> NoiseBranches<(usize, usize)> {
        match self.device_type {
            NonlinearDeviceType::Diode | NonlinearDeviceType::VoltageSwitch => {
                NoiseBranches::One([(self.terminals[0], self.terminals[1])])
            }
            NonlinearDeviceType::Nmos | NonlinearDeviceType::Pmos => NoiseBranches::Three([
                (self.terminals[0], self.terminals[2]), // channel thermal
                (self.terminals[2], self.terminals[3]), // source-bulk shot
                (self.terminals[0], self.terminals[3]), // drain-bulk shot
            ]),
            NonlinearDeviceType::Njfet | NonlinearDeviceType::Pjfet => NoiseBranches::Three([
                (self.terminals[0], self.terminals[2]), // channel thermal
                (self.terminals[1], self.terminals[2]), // gate-source shot
                (self.terminals[1], self.terminals[0]), // gate-drain shot
            ]),
        }
    }

    /// Human-readable mechanism label for one `noise_branches` entry.
    pub(crate) fn noise_branch_label(&self, branch: usize) -> &'static str {
        match self.device_type {
            NonlinearDeviceType::Diode => "shot",
            NonlinearDeviceType::Nmos | NonlinearDeviceType::Pmos => match branch {
                0 => "channel thermal",
                1 => "source-bulk shot",
                2 => "drain-bulk shot",
                _ => "invalid MOS noise branch",
            },
            NonlinearDeviceType::Njfet | NonlinearDeviceType::Pjfet => match branch {
                0 => "channel thermal",
                1 => "gate-source shot",
                2 => "gate-drain shot",
                _ => "invalid JFET noise branch",
            },
            NonlinearDeviceType::VoltageSwitch => "ron thermal",
        }
    }

    /// Instantaneous white-noise intensities s(t) >= 0 in A^2/Hz for each
    /// branch of `noise_branches`, evaluated at one time sample: shot noise
    /// `2q|I|` for junction and transport currents, channel thermal
    /// the selected MOS channel law or `(8/3)kT|gm|` for JFETs, and
    /// `4kT g(t)` for switch resistance. Numerical conductance floors
    /// never enter the physical channel-noise intensity.
    #[cfg(test)]
    pub(super) fn noise_intensities(
        &self,
        node_voltages: &[Value],
        temperature: Value,
        q_e: Value,
        k_b: Value,
    ) -> Result<NoiseBranches<ScaledNonnegative>, &'static str> {
        self.noise_intensities_resolved(node_voltages, temperature, q_e, k_b, None, None)
    }

    fn noise_intensities_resolved(
        &self,
        node_voltages: &[Value],
        temperature: Value,
        q_e: Value,
        k_b: Value,
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> Result<NoiseBranches<ScaledNonnegative>, &'static str> {
        match self.device_type {
            NonlinearDeviceType::Diode => {
                let v_a = self.get_terminal_voltage(node_voltages, 0);
                let v_c = self.get_terminal_voltage(node_voltages, 1);
                let id = self.diode_conduction_current(v_a - v_c, diode_junction);
                let factor = diode_junction.map_or(1.0, |j| j.series_noise_factor());
                Ok(NoiseBranches::One([ScaledNonnegative::checked_product(
                    &[2.0, q_e, id.abs(), factor],
                )?]))
            }
            NonlinearDeviceType::Nmos | NonlinearDeviceType::Pmos => {
                let p = if self.device_type == NonlinearDeviceType::Nmos {
                    1.0
                } else {
                    -1.0
                };
                let (vj_sb, vj_db) = self.mos_bulk_junctions(p, node_voltages);
                let (i_sb, _) = junction_current(self.params.is, vj_sb, self.params.vt);
                let (i_db, _) = junction_current(self.params.is2, vj_db, self.params.vt);
                Ok(NoiseBranches::Three([
                    self.mos_channel_noise_intensity(p, node_voltages, temperature, k_b)?,
                    ScaledNonnegative::checked_product(&[2.0, q_e, i_sb.abs()])?,
                    ScaledNonnegative::checked_product(&[2.0, q_e, i_db.abs()])?,
                ]))
            }
            NonlinearDeviceType::Njfet => {
                let (_, gm, _) = self.jfet_ids_gm_gds(node_voltages, 1.0);
                let (igs, _, igd, _) = self.jfet_gate_junctions(node_voltages, 1.0);
                Ok(NoiseBranches::Three([
                    ScaledNonnegative::checked_product(&[
                        4.0,
                        k_b,
                        temperature,
                        self.params.channel_noise_gamma,
                        gm.abs(),
                    ])?,
                    ScaledNonnegative::checked_product(&[2.0, q_e, igs.abs()])?,
                    ScaledNonnegative::checked_product(&[2.0, q_e, igd.abs()])?,
                ]))
            }
            NonlinearDeviceType::Pjfet => {
                let (_, gm, _) = self.jfet_ids_gm_gds(node_voltages, -1.0);
                let (igs, _, igd, _) = self.jfet_gate_junctions(node_voltages, -1.0);
                Ok(NoiseBranches::Three([
                    ScaledNonnegative::checked_product(&[
                        4.0,
                        k_b,
                        temperature,
                        self.params.channel_noise_gamma,
                        gm.abs(),
                    ])?,
                    ScaledNonnegative::checked_product(&[2.0, q_e, igs.abs()])?,
                    ScaledNonnegative::checked_product(&[2.0, q_e, igd.abs()])?,
                ]))
            }
            NonlinearDeviceType::VoltageSwitch => {
                let (_, g, _) = self.switch_terms(node_voltages, branch);
                Ok(NoiseBranches::One([ScaledNonnegative::checked_product(
                    &[4.0, k_b, temperature, g],
                )?]))
            }
        }
    }

    /// Configure the MOSFET intrinsic gate capacitance: `cox_wl` is the
    /// total oxide capacitance Cox' * W * Leff. Enables the
    /// charge-conserving square-law channel charge (Ward-Dutton partition)
    /// and the gate-bulk accumulation/depletion wedge.
    #[cfg(test)]
    pub(crate) fn with_intrinsic_gate(mut self, cox_wl: Value) -> Self {
        self.params.cox_wl = cox_wl;
        self
    }

    /// Configure the MOSFET bulk junctions: source-bulk on `cap_a`/`is`,
    /// drain-bulk on `cap_b`/`is2`. The junctions conduct (Shockley with the
    /// shared linear continuation) and store depletion charge; sidewall
    /// capacitance is folded into the zero-bias values at the bottom
    /// grading coefficient (separate MJSW treatment pending).
    #[cfg(test)]
    pub(crate) fn with_bulk_junctions(
        mut self,
        cap_sb: DepletionCap,
        cap_db: DepletionCap,
        is_s: Value,
        is_d: Value,
    ) -> Self {
        self.params.cap_a = cap_sb;
        self.params.cap_b = cap_db;
        self.params.is = is_s;
        self.params.is2 = is_d;
        self
    }

    /// Set the MOSFET body-effect parameters: threshold shifts by
    /// `gamma*(sqrt(phi + vsb) - sqrt(phi))` with the source-bulk voltage
    /// measured in the polarity frame from the effective source.
    #[cfg(test)]
    pub(crate) fn with_body_effect(mut self, gamma: Value, phi: Value) -> Self {
        self.params.gamma = gamma;
        self.params.phi = phi;
        self
    }

    fn mos_channel_noise_intensity(
        &self,
        p: Value,
        node_voltages: &[Value],
        temperature: Value,
        k_b: Value,
    ) -> Result<ScaledNonnegative, &'static str> {
        if let Some(gdsnoi) = self.params.channel_noise_gdsnoi {
            let vd = self.get_terminal_voltage(node_voltages, 0);
            let vg = self.get_terminal_voltage(node_voltages, 1);
            let vs = self.get_terminal_voltage(node_voltages, 2);
            let vb = self.get_terminal_voltage(node_voltages, 3);
            let source = if p * (vd - vs) >= 0.0 { vs } else { vd };
            let (von, _) = self.mos_threshold(p * (source - vb));
            let overdrive = p * (vg - source) - von;
            let shape = crate::device::semiconductor::mos_nlev3_noise_shape(
                overdrive,
                (vd - vs).abs(),
                overdrive.max(0.0),
            )?;
            ScaledNonnegative::checked_product(&[
                4.0,
                k_b,
                temperature,
                self.params.channel_noise_gamma,
                gdsnoi,
                self.params.kp,
                overdrive.max(0.0),
                shape,
            ])
        } else {
            let (_, _, _, gm, _, _) = self.mos_operating_point(p, node_voltages);
            ScaledNonnegative::checked_product(&[
                4.0,
                k_b,
                temperature,
                self.params.channel_noise_gamma,
                gm.abs(),
            ])
        }
    }

    /// Set the exact white channel-noise coefficient used by the resolved
    /// model card. Zero disables the channel source without affecting the
    /// solved channel law.
    #[cfg(test)]
    pub(crate) fn with_channel_noise_gamma(mut self, gamma: Value) -> Self {
        self.params.channel_noise_gamma = gamma;
        self
    }

    /// Set the thermal voltage kT/q the junction laws evaluate at; device
    /// structs carry it temperature-adjusted, so passing it through keeps HB
    /// at the same operating temperature as the rest of the engine.
    pub(crate) fn with_thermal_voltage(mut self, vt: Value) -> Self {
        if vt.is_finite() && vt > 0.0 {
            self.params.vt = vt;
        }
        self
    }

    /// Set the junction GMIN the device loads beside its gate junctions, the
    /// value the engine resolved onto the device it was built from.
    pub(crate) fn with_junction_gmin(mut self, gmin: Value) -> Self {
        self.params.junction_gmin = if gmin.is_finite() && gmin > 0.0 {
            gmin
        } else {
            0.0
        };
        self
    }

    /// Set the GMIN a JFET loads from its gate to whichever of source and
    /// drain acts as the source, the value the engine resolved onto the
    /// device it was built from.
    pub(crate) fn with_jfet_acting_source_gmin(mut self, gmin: Value) -> Self {
        self.params.jfet_acting_source_gmin = if gmin.is_finite() && gmin > 0.0 {
            gmin
        } else {
            0.0
        };
        self
    }

    /// Attach junction charge parameters: `cap_a` is the diode or JFET G-S
    /// junction, `cap_b` is the optional JFET G-D junction, and
    /// `transit_time` is diode diffusion transit time.
    pub(crate) fn with_junction_caps(
        mut self,
        cap_a: DepletionCap,
        cap_b: DepletionCap,
        transit_time: Value,
    ) -> Self {
        self.params.cap_a = cap_a;
        self.params.cap_b = cap_b;
        self.params.tt_f = transit_time;
        self
    }

    /// Whether this device stores charge (junction or diffusion capacitance).
    pub(crate) fn has_charge_storage(&self) -> bool {
        self.params.cap_a.cj0 > 0.0
            || self.params.cap_b.cj0 > 0.0
            || self.params.tt_f > 0.0
            || self.params.cox_wl > 0.0
    }

    /// Stored charge delivered INTO each node.
    ///
    /// Same sign convention as `evaluate`: the returned value is minus the
    /// charge absorbed at the terminal, so the capacitive current delivered
    /// into the node is d/dt of the returned charge. Devices without charge
    /// storage return an empty vector.
    pub fn charge(&self, node_voltages: &[Value]) -> Vec<(usize, Value)> {
        self.charge_with_diode_junction(node_voltages, None)
            .into_iter()
            .collect()
    }

    fn charge_with_diode_junction(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> NodeStamps {
        if !self.has_charge_storage() {
            return Default::default();
        }
        match self.device_type {
            NonlinearDeviceType::Diode => self.charge_diode(node_voltages, diode_junction),
            NonlinearDeviceType::Nmos => self.charge_mos(1.0, node_voltages),
            NonlinearDeviceType::Pmos => self.charge_mos(-1.0, node_voltages),
            NonlinearDeviceType::Njfet => self.charge_jfet(1.0, node_voltages),
            NonlinearDeviceType::Pjfet => self.charge_jfet(-1.0, node_voltages),
            _ => Default::default(),
        }
    }

    /// Capacitance stamps: derivative of the charge ABSORBED at each
    /// terminal with respect to node voltage, mirroring the `jacobian`
    /// conductance-stamp convention.
    #[cfg(test)]
    pub(crate) fn charge_jacobian(&self, node_voltages: &[Value]) -> Vec<((usize, usize), Value)> {
        self.charge_jacobian_with_diode_junction(node_voltages, None)
            .into_iter()
            .collect()
    }

    fn charge_jacobian_with_diode_junction(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> MatrixStamps {
        if !self.has_charge_storage() {
            return Default::default();
        }
        match self.device_type {
            NonlinearDeviceType::Diode => self.cap_diode(node_voltages, diode_junction),
            NonlinearDeviceType::Nmos => self.cap_mos(1.0, node_voltages),
            NonlinearDeviceType::Pmos => self.cap_mos(-1.0, node_voltages),
            NonlinearDeviceType::Njfet => self.cap_jfet(1.0, node_voltages),
            NonlinearDeviceType::Pjfet => self.cap_jfet(-1.0, node_voltages),
            _ => Default::default(),
        }
    }

    fn validate_depletion_cap(cap: DepletionCap) -> Result<(), &'static str> {
        if !cap.cj0.is_finite() || cap.cj0 < 0.0 {
            return Err("junction CJ0 must be finite and nonnegative");
        }
        if !cap.vj.is_finite() || cap.vj <= 0.0 {
            return Err("junction VJ must be finite and positive");
        }
        if !cap.m.is_finite() || !(0.0..=1.0).contains(&cap.m) {
            return Err("junction grading coefficient must be finite in [0, 1]");
        }
        if !cap.fc.is_finite() || !(0.0..1.0).contains(&cap.fc) {
            return Err("junction FC must be finite in [0, 1)");
        }
        Ok(())
    }

    fn physical_parameter_error(&self) -> Option<&'static str> {
        if let Err(reason) = Self::validate_depletion_cap(self.params.cap_a) {
            return Some(reason);
        }
        if let Err(reason) = Self::validate_depletion_cap(self.params.cap_b) {
            return Some(reason);
        }
        if !self.params.cox_wl.is_finite() || self.params.cox_wl < 0.0 {
            return Some("intrinsic gate capacitance must be finite and nonnegative");
        }
        if !self.params.tt_f.is_finite() || self.params.tt_f < 0.0 {
            return Some("transit time must be finite and nonnegative");
        }
        match self.device_type {
            NonlinearDeviceType::Diode => {
                if !self.params.is.is_finite() || self.params.is < 0.0 {
                    return Some("diode IS must be finite and nonnegative");
                }
                if !self.params.n.is_finite() || self.params.n <= 0.0 {
                    return Some("diode N must be finite and positive");
                }
                if !self.params.vt.is_finite() || self.params.vt <= 0.0 {
                    return Some("diode thermal voltage must be finite and positive");
                }
                let nvt = self.params.n * self.params.vt;
                if !nvt.is_finite() || nvt <= 0.0 {
                    return Some("diode N*VT must be finite and positive");
                }
            }
            NonlinearDeviceType::Nmos | NonlinearDeviceType::Pmos => {
                if !self.params.vth.is_finite() {
                    return Some("MOS threshold must be finite");
                }
                if !self.params.kp.is_finite() || self.params.kp < 0.0 {
                    return Some("MOS KP must be finite and nonnegative");
                }
                if !self.params.lambda.is_finite() || self.params.lambda < 0.0 {
                    return Some("MOS LAMBDA must be finite and nonnegative");
                }
                if !self.params.channel_noise_gamma.is_finite()
                    || self.params.channel_noise_gamma < 0.0
                {
                    return Some("MOS channel-noise gamma must be finite and nonnegative");
                }
                if let Some(gdsnoi) = self.params.channel_noise_gdsnoi
                    && (!gdsnoi.is_finite() || gdsnoi < 0.0)
                {
                    return Some("MOS NLEV=3 GDSNOI must be finite and nonnegative");
                }
                if !self.params.gamma.is_finite() || self.params.gamma < 0.0 {
                    return Some("MOS GAMMA must be finite and nonnegative");
                }
                if !self.params.phi.is_finite() || self.params.phi <= 0.0 {
                    return Some("MOS PHI must be finite and positive");
                }
                if !self.params.is.is_finite() || self.params.is < 0.0 {
                    return Some("MOS source-bulk IS must be finite and nonnegative");
                }
                if !self.params.is2.is_finite() || self.params.is2 < 0.0 {
                    return Some("MOS drain-bulk IS must be finite and nonnegative");
                }
                if !self.params.vt.is_finite() || self.params.vt <= 0.0 {
                    return Some("MOS thermal voltage must be finite and positive");
                }
            }
            NonlinearDeviceType::Njfet | NonlinearDeviceType::Pjfet => {
                if !self.params.vth.is_finite() {
                    return Some("JFET VTO must be finite");
                }
                if !self.params.kp.is_finite() || self.params.kp < 0.0 {
                    return Some("JFET BETA must be finite and nonnegative");
                }
                if !self.params.lambda.is_finite() || self.params.lambda < 0.0 {
                    return Some("JFET LAMBDA must be finite and nonnegative");
                }
                if !self.params.channel_noise_gamma.is_finite()
                    || self.params.channel_noise_gamma < 0.0
                {
                    return Some("JFET channel-noise gamma must be finite and nonnegative");
                }
                if !self.params.is.is_finite() || self.params.is < 0.0 {
                    return Some("JFET IS must be finite and nonnegative");
                }
                if !self.params.vt.is_finite() || self.params.vt <= 0.0 {
                    return Some("JFET thermal voltage must be finite and positive");
                }
            }
            NonlinearDeviceType::VoltageSwitch => {
                if let Some(reason) = self.voltage_switch_parameter_error() {
                    return Some(reason);
                }
            }
        }
        None
    }

    fn voltage_switch_parameter_error(&self) -> Option<&'static str> {
        let p = &self.params;
        if !p.vth.is_finite() {
            return Some("voltage-switch threshold must be finite");
        }
        if !p.vh.is_finite() || p.vh != 0.0 {
            return Some("voltage-switch exact HB requires zero finite hysteresis");
        }
        if !p.smooth.is_finite() || p.smooth < 0.0 {
            return Some("voltage-switch SMOOTH must be finite and nonnegative");
        }
        for (resistance, resistance_error, conductance_error) in [
            (
                p.ron,
                "voltage-switch RON must be finite and positive",
                "voltage-switch 1/RON must be finite and positive",
            ),
            (
                p.roff,
                "voltage-switch ROFF must be finite and positive",
                "voltage-switch 1/ROFF must be finite and positive",
            ),
        ] {
            if !resistance.is_finite() || resistance <= 0.0 {
                return Some(resistance_error);
            }
            let conductance = 1.0 / resistance;
            if !conductance.is_finite() || conductance <= 0.0 {
                return Some(conductance_error);
            }
        }

        let log_ron = p.ron.ln();
        let log_roff = p.roff.ln();
        let m = 0.5 * log_ron + 0.5 * log_roff;
        let h = 0.5 * (log_roff - log_ron).abs();
        if h > 0.0 && p.smooth > 0.0 {
            let z = h / (h.hypot(1.0) + 1.0);
            let log_max_slope = -m + h * z + h.ln() - p.smooth.ln() + (-z * z).ln_1p();
            let max_slope = log_max_slope.exp();
            if !log_max_slope.is_finite()
                || log_max_slope > Value::MAX.ln()
                || !max_slope.is_finite()
                || max_slope <= 0.0
            {
                return Some("voltage-switch maximum |dg/dVctrl| must be finite and representable");
            }
        }
        None
    }

    // --- Private evaluation methods ---

    fn get_terminal_voltage(&self, node_voltages: &[Value], terminal_idx: usize) -> Value {
        let node = self.terminals.get(terminal_idx).copied().unwrap_or(0);
        node_voltages.get(node).copied().unwrap_or(0.0)
    }

    /// The diode's stamped current and conductance: an engine-resolved
    /// junction carries the junction GMIN the diode loads beside it in every
    /// analysis.
    fn diode_current_and_conductance(
        &self,
        vd: Value,
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> (Value, Value) {
        diode_junction
            .map(|junction| junction.stamped_current_and_conductance(vd))
            .unwrap_or_else(|| junction_current(self.params.is, vd, self.params.n * self.params.vt))
    }

    /// The junction's own conduction current, which carries its shot noise.
    /// GMIN is a conductance laid beside the junction, not a barrier carriers
    /// cross, so it carries none, as in the native diode's noise.
    fn diode_conduction_current(
        &self,
        vd: Value,
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> Value {
        diode_junction
            .map(|junction| junction.current_and_conductance(vd).0)
            .unwrap_or_else(|| {
                junction_current(self.params.is, vd, self.params.n * self.params.vt).0
            })
    }

    fn eval_diode(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> NodeStamps {
        if self.terminals[0] == self.terminals[1] {
            return Default::default();
        }
        let v_a = self.get_terminal_voltage(node_voltages, 0);
        let v_c = self.get_terminal_voltage(node_voltages, 1);
        let vd = v_a - v_c;

        let (id, _) = self.diode_current_and_conductance(vd, diode_junction);

        // Return current contribution to each node equation (current INTO node convention)
        // Diode current id flows FROM anode TO cathode
        // So current INTO anode = -id, current INTO cathode = +id
        NodeStamps::from([
            (self.terminals[0], -id), // Current INTO anode (negative = leaving)
            (self.terminals[1], id),  // Current INTO cathode (positive = entering)
        ])
    }

    fn jac_diode(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> MatrixStamps {
        if self.terminals[0] == self.terminals[1] {
            return Default::default();
        }
        let v_a = self.get_terminal_voltage(node_voltages, 0);
        let v_c = self.get_terminal_voltage(node_voltages, 1);
        let vd = v_a - v_c;

        let (_, gd) = self.diode_current_and_conductance(vd, diode_junction);

        let a = self.terminals[0];
        let c = self.terminals[1];

        // Return MNA conductance stamp
        // Physical conductance gd is POSITIVE. MNA stamp for 2-terminal conductance:
        // G[n+,n+] += gd, G[n+,n-] -= gd, G[n-,n+] -= gd, G[n-,n-] += gd
        MatrixStamps::from([((a, a), gd), ((a, c), -gd), ((c, a), -gd), ((c, c), gd)])
    }

    /// Level-1 MOSFET core in the polarity frame after drain/source swap.
    ///
    /// `vgs`/`vds` are effective (polarity-resolved, `vds >= 0`) values;
    /// channel-length modulation applies in triode and saturation so the
    /// current and its derivatives are continuous across the region boundary
    /// (ngspice MOS1 convention).
    fn mos_ids(&self, vgs: Value, vds: Value, vth: Value) -> (Value, Value, Value) {
        let kp = self.params.kp;
        let lambda = self.params.lambda;
        let vov = vgs - vth;

        if vov <= 0.0 {
            (0.0, 0.0, 0.0)
        } else if vds < vov {
            // Triode
            let clm = 1.0 + lambda * vds;
            let ids = kp * (vov * vds - 0.5 * vds * vds) * clm;
            let gm = kp * vds * clm;
            let gds = kp * (vov - vds) * clm + kp * (vov * vds - 0.5 * vds * vds) * lambda;
            (ids, gm, gds)
        } else {
            // Saturation
            let clm = 1.0 + lambda * vds;
            let ids = 0.5 * kp * vov * vov * clm;
            let gm = kp * vov * clm;
            let gds = 0.5 * kp * vov * vov * lambda;
            (ids, gm, gds)
        }
    }

    /// Resolve the effective drain/source orientation and operating point.
    ///
    /// Returns `(eff_d, eff_s, ids, gm, gds, gmbs)` in the swapped polarity
    /// frame; the current absorbed at `eff_d` is `p * ids`. The threshold
    /// carries the MOS1 body effect with its forward-bias continuation,
    /// measured from the EFFECTIVE source. The exact threshold derivative
    /// determines the bulk transconductance.
    fn mos_operating_point(
        &self,
        p: Value,
        node_voltages: &[Value],
    ) -> (usize, usize, Value, Value, Value, Value) {
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_g = self.get_terminal_voltage(node_voltages, 1);
        let v_s = self.get_terminal_voltage(node_voltages, 2);
        let v_b = self.get_terminal_voltage(node_voltages, 3);

        let d = self.terminals[0];
        let s = self.terminals[2];

        // Symmetric device: swap drain/source when the effective Vds is negative.
        let (vgs, vds, vsb, eff_d, eff_s) = if p * (v_d - v_s) >= 0.0 {
            (p * (v_g - v_s), p * (v_d - v_s), p * (v_s - v_b), d, s)
        } else {
            (p * (v_g - v_d), p * (v_s - v_d), p * (v_d - v_b), s, d)
        };

        let (vth, dvth_dvsb) = self.mos_threshold(vsb);

        let (ids, gm, gds) = self.mos_ids(vgs, vds, vth);
        let gmbs = gm * dvth_dvsb;
        (eff_d, eff_s, ids, gm, gds, gmbs)
    }

    /// Body-effect threshold law and its derivative with respect to the
    /// effective source-bulk voltage.
    fn mos_threshold(&self, vsb: Value) -> (Value, Value) {
        crate::device::semiconductor::mos1_threshold(
            self.params.vth,
            self.params.gamma,
            self.params.phi,
            self.params.phi.sqrt(),
            -vsb,
        )
    }

    /// Bulk junction voltages in the polarity frame (forward when the bulk
    /// diode conducts): v_j = p * (v_b - v_terminal), tied to the PHYSICAL
    /// source/drain terminals (the channel swap does not move diffusions).
    fn mos_bulk_junctions(&self, p: Value, node_voltages: &[Value]) -> (Value, Value) {
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_s = self.get_terminal_voltage(node_voltages, 2);
        let v_b = self.get_terminal_voltage(node_voltages, 3);
        (p * (v_b - v_s), p * (v_b - v_d))
    }

    fn eval_mos(&self, p: Value, node_voltages: &[Value]) -> NodeStamps {
        let (eff_d, eff_s, ids, _, _, _) = self.mos_operating_point(p, node_voltages);
        let absorbed = if eff_d == eff_s { 0.0 } else { p * ids };
        let mut out = NodeStamps::from([(eff_d, -absorbed), (eff_s, absorbed)]);

        // Bulk diode conduction (normally reverse biased; matters when the
        // body forward-biases). Current flows bulk -> terminal when v_j > 0.
        let (vj_sb, vj_db) = self.mos_bulk_junctions(p, node_voltages);
        let (i_sb, _) = junction_current(self.params.is, vj_sb, self.params.vt);
        let (i_db, _) = junction_current(self.params.is2, vj_db, self.params.vt);
        let b = self.terminals[3];
        let d = self.terminals[0];
        let s = self.terminals[2];
        let i_sb = if b == s { 0.0 } else { i_sb };
        let i_db = if b == d { 0.0 } else { i_db };
        out.push((b, -p * (i_sb + i_db)));
        out.push((s, p * i_sb));
        out.push((d, p * i_db));
        out
    }

    fn jac_mos(&self, p: Value, node_voltages: &[Value]) -> MatrixStamps {
        let (eff_d, eff_s, _, gm, gds, gmbs) = self.mos_operating_point(p, node_voltages);
        let g = self.terminals[1];
        let b = self.terminals[3];
        let (gm, gds, gmbs, gss, _) = crate::device::Mosfet::channel_stamp_terms(
            [eff_d, g, eff_s, b],
            gm,
            gds,
            gmbs,
            gm + gds + gmbs,
            0.0,
        );

        // The polarity factors cancel (p^2 = 1): the node-space stamps are the
        // textbook MOS pattern in the effective frame for NMOS and PMOS alike.
        // Ids falls as Vsb rises (gmbs acts like a back-gate gm controlled by
        // the effective source-bulk voltage), so the source column carries
        // the full -(gm + gds + gmbs) dependence and the bulk column +gmbs.
        let mut stamps = MatrixStamps::from([
            ((eff_d, eff_d), gds),
            ((eff_d, g), gm),
            ((eff_d, b), gmbs),
            ((eff_d, eff_s), -gss),
            ((eff_s, eff_d), -gds),
            ((eff_s, g), -gm),
            ((eff_s, b), -gmbs),
            ((eff_s, eff_s), gss),
        ]);

        // Bulk diode conductances on the physical terminals.
        let (vj_sb, vj_db) = self.mos_bulk_junctions(p, node_voltages);
        let (_, g_sb) = junction_current(self.params.is, vj_sb, self.params.vt);
        let (_, g_db) = junction_current(self.params.is2, vj_db, self.params.vt);
        let d = self.terminals[0];
        let s = self.terminals[2];
        let g_sb = if b == s { 0.0 } else { g_sb };
        let g_db = if b == d { 0.0 } else { g_db };
        stamps.extend([
            ((b, b), g_sb + g_db),
            ((b, s), -g_sb),
            ((s, b), -g_sb),
            ((s, s), g_sb),
            ((b, d), -g_db),
            ((d, b), -g_db),
            ((d, d), g_db),
        ]);
        stamps
    }

    fn eval_nmos(&self, node_voltages: &[Value]) -> NodeStamps {
        self.eval_mos(1.0, node_voltages)
    }

    fn jac_nmos(&self, node_voltages: &[Value]) -> MatrixStamps {
        self.jac_mos(1.0, node_voltages)
    }

    fn eval_pmos(&self, node_voltages: &[Value]) -> NodeStamps {
        self.eval_mos(-1.0, node_voltages)
    }

    fn jac_pmos(&self, node_voltages: &[Value]) -> MatrixStamps {
        self.jac_mos(-1.0, node_voltages)
    }

    fn jfet_ids_gm_gds(&self, node_voltages: &[Value], polarity: Value) -> (Value, Value, Value) {
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_g = self.get_terminal_voltage(node_voltages, 1);
        let v_s = self.get_terminal_voltage(node_voltages, 2);

        // Cutoff depends on the acting source. The drawn source can be
        // pinched off while a reverse-biased channel is in saturation.
        let signed_vds = polarity * (v_d - v_s);
        let reverse = signed_vds < 0.0;
        let source = if reverse { v_d } else { v_s };
        let overdrive = polarity * (v_g - source) - self.params.vth;
        if overdrive <= 0.0 {
            return (0.0, 0.0, 0.0);
        }
        let vds = signed_vds.abs();
        let beta = self.params.kp;
        let lambda = self.params.lambda;
        let factor = 1.0 + lambda * vds;
        let channel = vds.min(overdrive);
        let base = beta * channel * (overdrive + (overdrive - channel));
        let gm = 2.0 * beta * channel * factor;
        let gds = 2.0 * beta * (overdrive - channel) * factor + lambda * base;
        let ids = polarity * base * factor;
        if reverse {
            (-ids, -gm, gm + gds)
        } else {
            (ids, gm, gds)
        }
    }

    /// Gate junction currents `(igs, ggs, igd, ggd)` in the polarity frame.
    ///
    /// The SPICE JFET model conducts through the gate-source and gate-drain
    /// junction diodes once they are driven into forward bias; ignoring them
    /// leaves the gate node floating in self-biased large-signal circuits.
    fn jfet_gate_junctions(
        &self,
        node_voltages: &[Value],
        polarity: Value,
    ) -> (Value, Value, Value, Value) {
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_g = self.get_terminal_voltage(node_voltages, 1);
        let v_s = self.get_terminal_voltage(node_voltages, 2);

        let (igs, ggs) = junction_current(self.params.is, polarity * (v_g - v_s), self.params.vt);
        let (igd, ggd) = junction_current(self.params.is, polarity * (v_g - v_d), self.params.vt);
        (igs, ggs, igd, ggd)
    }

    /// [`Self::jfet_gate_junctions`] with the GMIN the JFET loads in DC and
    /// transient: beside each gate junction (ngspice jfetload.c
    /// `cg = csat*(evgs-1) + CKTgmin*vgs`), or from the gate to whichever of
    /// source and drain acts as the source, as QSPICE loads it. AC keeps the
    /// first and drops the second, so `large_signal` false leaves it out. The
    /// noise reads the junctions alone: GMIN carries no shot noise.
    fn jfet_stamped_gate_junctions(
        &self,
        node_voltages: &[Value],
        polarity: Value,
        large_signal: bool,
    ) -> (Value, Value, Value, Value) {
        let (mut igs, mut ggs, mut igd, mut ggd) =
            self.jfet_gate_junctions(node_voltages, polarity);
        let gmin = self.params.junction_gmin;
        let acting = if large_signal {
            self.params.jfet_acting_source_gmin
        } else {
            0.0
        };
        if gmin == 0.0 && acting == 0.0 {
            return (igs, ggs, igd, ggd);
        }
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_g = self.get_terminal_voltage(node_voltages, 1);
        let v_s = self.get_terminal_voltage(node_voltages, 2);
        let vgs = polarity * (v_g - v_s);
        let vgd = polarity * (v_g - v_d);
        igs += gmin * vgs;
        ggs += gmin;
        igd += gmin * vgd;
        ggd += gmin;
        if acting > 0.0 {
            if polarity * (v_d - v_s) >= 0.0 {
                igs += acting * vgs;
                ggs += acting;
            } else {
                igd += acting * vgd;
                ggd += acting;
            }
        }
        (igs, ggs, igd, ggd)
    }

    fn eval_jfet(&self, polarity: Value, node_voltages: &[Value]) -> NodeStamps {
        let (id, _, _) = self.jfet_ids_gm_gds(node_voltages, polarity);
        let (igs, _, igd, _) = self.jfet_stamped_gate_junctions(node_voltages, polarity, true);
        let nodes = [self.terminals[0], self.terminals[1], self.terminals[2]];
        let injections = crate::device::Jfet::terminal_current_injections(
            nodes,
            id,
            polarity * igs,
            polarity * igd,
        );
        NodeStamps::from(std::array::from_fn::<_, 3, _>(|i| {
            (nodes[i], injections[i])
        }))
    }

    fn jac_jfet(
        &self,
        polarity: Value,
        node_voltages: &[Value],
        large_signal: bool,
    ) -> MatrixStamps {
        let (_, gm, gds) = self.jfet_ids_gm_gds(node_voltages, polarity);
        let (_, ggs, _, ggd) =
            self.jfet_stamped_gate_junctions(node_voltages, polarity, large_signal);
        let nodes = [self.terminals[0], self.terminals[1], self.terminals[2]];
        let jacobian = crate::device::Jfet::terminal_jacobian(nodes, gm, gds, ggs, ggd, 0.0, 0.0);
        let mut entries = MatrixStamps::default();
        for (row, values) in jacobian.into_iter().enumerate() {
            for (column, value) in values.into_iter().enumerate() {
                if value != 0.0 {
                    entries.push(((nodes[row], nodes[column]), value));
                }
            }
        }
        entries
    }

    fn eval_njfet(&self, node_voltages: &[Value]) -> NodeStamps {
        self.eval_jfet(1.0, node_voltages)
    }

    fn eval_pjfet(&self, node_voltages: &[Value]) -> NodeStamps {
        self.eval_jfet(-1.0, node_voltages)
    }

    fn switch_conductance_and_derivative(&self, vctrl: Value) -> (Value, Value) {
        // HB evaluates the memoryless switch law; exact HB admits only a zero
        // hysteresis band. A zero SMOOTH is the ideal switch: exactly RON at
        // or above the threshold and ROFF below it, with no control
        // derivative, as the transient switch stamps it (an off switch whose
        // control reaches the zero-width band exactly turns on).
        let smooth = self.params.smooth;
        let ron = self.params.ron;
        let roff = self.params.roff;
        if !vctrl.is_finite()
            || !smooth.is_finite()
            || smooth < 0.0
            || !ron.is_finite()
            || ron <= 0.0
            || !roff.is_finite()
            || roff <= 0.0
        {
            // Native HB residual/Jacobian validation turns these sentinels into
            // a typed solve error. Do not replace invalid authored parameters
            // with a different physical switch law.
            return (Value::NAN, Value::NAN);
        }
        if smooth == 0.0 {
            let resistance = if vctrl >= self.params.vth { ron } else { roff };
            return (1.0 / resistance, 0.0);
        }
        let x = (vctrl - self.params.vth) / smooth;
        let tanh_x = x.tanh();
        let f = 0.5 * (1.0 - tanh_x);

        let log_ron = ron.ln();
        let log_roff = roff.ln();
        let dlog_r = log_roff - log_ron;
        let log_r = log_ron + dlog_r * f;
        let g = (-log_r).exp();

        let sech2 = 1.0 - tanh_x * tanh_x;
        let dg_dvctrl = if dlog_r == 0.0 || sech2 == 0.0 {
            0.0
        } else {
            let log_abs_derivative =
                -log_r + dlog_r.abs().ln() + sech2.ln() - std::f64::consts::LN_2 - smooth.ln();
            log_abs_derivative.exp().copysign(dlog_r)
        };

        (g, dg_dvctrl)
    }

    /// Replace a voltage switch's hysteresis with the memoryless law of one
    /// held state: `threshold` is where that state would change, and
    /// `smooth` the transition the state keeps.
    fn hold_voltage_switch(&mut self, threshold: Value, smooth: Value) {
        self.params.vth = threshold;
        self.params.vh = 0.0;
        self.params.smooth = smooth;
    }

    /// Whether this is an ideal voltage switch: no `SMOOTH`, so exactly
    /// `RON` or `ROFF` at every sample.
    pub(super) fn is_ideal_switch(&self) -> bool {
        self.device_type == NonlinearDeviceType::VoltageSwitch && self.params.smooth == 0.0
    }

    /// Whether this ideal switch is on at the node voltages, by the law
    /// [`Self::switch_conductance_and_derivative`] evaluates.
    pub(super) fn ideal_switch_is_on(&self, node_voltages: &[Value]) -> bool {
        let vctrl = self.get_terminal_voltage(node_voltages, 2)
            - self.get_terminal_voltage(node_voltages, 3);
        vctrl >= self.params.vth
    }

    /// Branch current and its voltage and control derivatives. Direct HB
    /// clients have the simple resistive switch. Netlist switches keep the
    /// same limit, series voltage and directionality used in DC and AC.
    fn switch_terms(
        &self,
        node_voltages: &[Value],
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> (Value, Value, Value) {
        let vmain = self.get_terminal_voltage(node_voltages, 0)
            - self.get_terminal_voltage(node_voltages, 1);
        let vctrl = self.get_terminal_voltage(node_voltages, 2)
            - self.get_terminal_voltage(node_voltages, 3);
        let (g, slope) = branch
            .and_then(|law| law.arctan_conductance(vctrl - self.params.vth, self.params.ron))
            .unwrap_or_else(|| self.switch_conductance_and_derivative(vctrl));
        let (current, conductance, di_dg) = match branch {
            Some(law) => law.main_branch(g, vmain),
            None => (g * vmain, g, vmain),
        };
        (current, conductance, di_dg * slope)
    }

    fn eval_voltage_switch(
        &self,
        node_voltages: &[Value],
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> NodeStamps {
        let (i, _, _) = self.switch_terms(node_voltages, branch);
        NodeStamps::from([(self.terminals[0], -i), (self.terminals[1], i)])
    }

    fn jac_voltage_switch(
        &self,
        node_voltages: &[Value],
        branch: Option<&crate::device::VoltageSwitchBranch>,
    ) -> MatrixStamps {
        let (_, g, g_ctrl) = self.switch_terms(node_voltages, branch);
        let p = self.terminals[0];
        let n = self.terminals[1];
        let cp = self.terminals[2];
        let cn = self.terminals[3];

        MatrixStamps::from([
            ((p, p), g),
            ((p, n), -g),
            ((n, p), -g),
            ((n, n), g),
            ((p, cp), g_ctrl),
            ((p, cn), -g_ctrl),
            ((n, cp), -g_ctrl),
            ((n, cn), g_ctrl),
        ])
    }

    /// Diode stored charge: depletion plus diffusion `TT * Id`.
    fn charge_diode(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> NodeStamps {
        if self.terminals[0] == self.terminals[1] {
            return Default::default();
        }
        let v_a = self.get_terminal_voltage(node_voltages, 0);
        let v_c = self.get_terminal_voltage(node_voltages, 1);
        let vd = v_a - v_c;

        let (q_dep, _) = depletion_charge(&self.params.cap_a, vd);
        let (id, _) = self.diode_current_and_conductance(vd, diode_junction);
        let q = q_dep + self.params.tt_f * id;

        NodeStamps::from([(self.terminals[0], -q), (self.terminals[1], q)])
    }

    fn cap_diode(
        &self,
        node_voltages: &[Value],
        diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    ) -> MatrixStamps {
        if self.terminals[0] == self.terminals[1] {
            return Default::default();
        }
        let v_a = self.get_terminal_voltage(node_voltages, 0);
        let v_c = self.get_terminal_voltage(node_voltages, 1);
        let vd = v_a - v_c;

        let (_, c_dep) = depletion_charge(&self.params.cap_a, vd);
        let (_, gd) = self.diode_current_and_conductance(vd, diode_junction);
        let c = c_dep + self.params.tt_f * gd;

        let a = self.terminals[0];
        let k = self.terminals[1];
        MatrixStamps::from([((a, a), c), ((a, k), -c), ((k, a), -c), ((k, k), c)])
    }

    /// Smoothing half-width (volts) for the effective overdrive in the
    /// channel-charge model: keeps the charges C-infinity through threshold
    /// and is asymptotically exact a few hundred microvolts above it.
    const MOS_QSMOOTH: Value = 1e-4;

    /// Charge-conserving square-law channel charge (Ward-Dutton partition)
    /// plus the Meyer-style gate-bulk accumulation/depletion wedge.
    ///
    /// Integrating the gradual-channel inversion charge exactly, with
    /// a = smoothed vgst and b = a - min(vds, a):
    ///
    ///   Qg = (2/3) Cox (a^2 + ab + b^2) / (a + b)
    ///   Qd = -(2 Cox / 15) (2a^3 + 4a^2 b + 6ab^2 + 3b^3) / (a + b)^2
    ///   Qs = -Qg - Qd
    ///
    /// recovers Cox*vgst at vds = 0, (2/3) Cox*vgst and the 40/60
    /// Ward-Dutton drain/source split in saturation, and is C1 across the
    /// saturation boundary (dQd/db vanishes at b = 0). The transient engine
    /// integrates the Meyer capacitances instead (ngspice MOS1); both agree
    /// in the canonical strong-inversion and accumulation limits, but HB's
    /// spectral residual requires true charges, so the non-integrable Meyer
    /// model cannot be used here.
    ///
    /// Returns the node ids `[eff_d, g, eff_s, b]`, the ABSORBED charge at
    /// each, and the exact Jacobian d(absorbed at row)/d(node voltage at
    /// column) in the same ordering.
    fn mos_intrinsic_charge_state(
        &self,
        p: Value,
        node_voltages: &[Value],
    ) -> ([usize; 4], [Value; 4], [[Value; 4]; 4]) {
        let cox = self.params.cox_wl;
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_g = self.get_terminal_voltage(node_voltages, 1);
        let v_s = self.get_terminal_voltage(node_voltages, 2);
        let v_b = self.get_terminal_voltage(node_voltages, 3);

        // Channel swap mirrors mos_operating_point: the charge model lives
        // in the effective frame, so the partition follows the carrier flow.
        let (v_ed, v_es, ed, es) = if p * (v_d - v_s) >= 0.0 {
            (v_d, v_s, self.terminals[0], self.terminals[2])
        } else {
            (v_s, v_d, self.terminals[2], self.terminals[0])
        };
        let g = self.terminals[1];
        let b = self.terminals[3];
        let nodes = [ed, g, es, b];

        let vgs_eff = p * (v_g - v_es);
        let vds_eff = p * (v_ed - v_es);
        let vsb_eff = p * (v_es - v_b);
        let (vth, dvth) = self.mos_threshold(vsb_eff);
        let t = vgs_eff - vth;

        // Frame-variable partials per column [eff_d, g, eff_s, b].
        let mut dt = [0.0, p, -p * (1.0 + dvth), p * dvth];
        let mut dvds = [p, 0.0, -p, 0.0];
        if nodes
            .iter()
            .enumerate()
            .any(|(i, node)| nodes[..i].contains(node))
        {
            // Differentiate with respect to each physical node once. Apply
            // incidence before multiplying by the body-effect slope, so a
            // tied control cannot erase another column at large scale.
            let incidence = |node, positive, negative| {
                (if node == positive { 1.0 } else { 0.0 })
                    - (if node == negative { 1.0 } else { 0.0 })
            };
            for (c, &node) in nodes.iter().enumerate() {
                dt[c] = 0.0;
                dvds[c] = 0.0;
                if !nodes[..c].contains(&node) {
                    dt[c] = p * (incidence(node, g, es) + dvth * incidence(node, b, es));
                    dvds[c] = p * incidence(node, ed, es);
                }
            }
        }

        let delta = Self::MOS_QSMOOTH;
        let r = (t * t + 4.0 * delta * delta).sqrt();
        let a = 0.5 * (t + r);
        let da_dt = 0.5 * (1.0 + t / r);
        let da: [Value; 4] = core::array::from_fn(|i| da_dt * dt[i]);

        // Saturation clamp: b = max(a - vds, 0). The charges are C1 across
        // the clamp, so the one-sided derivative switch is consistent.
        let (bq, db): (Value, [Value; 4]) = if vds_eff >= a {
            (0.0, [0.0; 4])
        } else {
            (a - vds_eff, core::array::from_fn(|i| da[i] - dvds[i]))
        };

        // a >= delta^2/|t| > 0 always, so s = a + b never vanishes.
        let s = a + bq;
        let m = a * a + a * bq + bq * bq;
        let qg = (2.0 / 3.0) * cox * m / s;
        let qg_a = (2.0 / 3.0) * cox * ((2.0 * a + bq) * s - m) / (s * s);
        let qg_b = (2.0 / 3.0) * cox * ((a + 2.0 * bq) * s - m) / (s * s);

        let s2 = s * s;
        let k = 2.0 * cox / 15.0;
        let qd =
            -k * (2.0 * a * a * a + 4.0 * a * a * bq + 6.0 * a * bq * bq + 3.0 * bq * bq * bq) / s2;
        let qd_a = -k * 2.0 * a * (a * a + 3.0 * a * bq + bq * bq) / (s2 * s);
        let qd_b = -k * bq * (8.0 * a * a + 9.0 * a * bq + 3.0 * bq * bq) / (s2 * s);

        // Gate-bulk accumulation/depletion wedge on the raw overdrive
        // (Meyer's integrable single-variable piece): capacitance Cox in
        // deep accumulation, falling linearly to zero at threshold.
        let phi = self.params.phi;
        let (qgb, cgb_t) = if t >= 0.0 {
            (0.0, 0.0)
        } else if t >= -phi {
            (-cox * t * t / (2.0 * phi), -cox * t / phi)
        } else {
            (cox * (t + 0.5 * phi), cox)
        };

        // The conserved charge consists of drain-source, gate-source, and
        // gate-bulk transfers. Eliminate tied transfers before assembling
        // node rows; the other transfers and their derivatives remain live.
        let qd = if ed == es { 0.0 } else { qd };
        let qg = if g == es { 0.0 } else { qg };
        let qgb = if g == b { 0.0 } else { qgb };
        // Absorbed charges per node row [eff_d, g, eff_s, b].
        let q = [p * qd, p * (qg + qgb), p * (-qg - qd), -p * qgb];
        let mut dq = [[0.0; 4]; 4];
        for (c, (&da_c, &db_c)) in da.iter().zip(db.iter()).enumerate() {
            let dqg = if g == es {
                0.0
            } else {
                qg_a * da_c + qg_b * db_c
            };
            let dqd = if ed == es {
                0.0
            } else {
                qd_a * da_c + qd_b * db_c
            };
            let dqgb = if g == b { 0.0 } else { cgb_t * dt[c] };
            dq[0][c] = p * dqd;
            dq[1][c] = p * (dqg + dqgb);
            dq[2][c] = p * (-dqg - dqd);
            dq[3][c] = -p * dqgb;
        }
        (nodes, q, dq)
    }

    /// MOSFET stored charge: bulk junction depletion (source-bulk on
    /// `cap_a`, drain-bulk on `cap_b`) plus the intrinsic channel charge.
    fn charge_mos(&self, p: Value, node_voltages: &[Value]) -> NodeStamps {
        let (vj_sb, vj_db) = self.mos_bulk_junctions(p, node_voltages);
        let (q_sb, _) = depletion_charge(&self.params.cap_a, vj_sb);
        let (q_db, _) = depletion_charge(&self.params.cap_b, vj_db);
        let b = self.terminals[3];
        let d = self.terminals[0];
        let s = self.terminals[2];
        let q_sb = if b == s { 0.0 } else { q_sb };
        let q_db = if b == d { 0.0 } else { q_db };
        let mut out = NodeStamps::from([(b, -p * (q_sb + q_db)), (s, p * q_sb), (d, p * q_db)]);

        if self.params.cox_wl > 0.0 {
            let (nodes, q, _) = self.mos_intrinsic_charge_state(p, node_voltages);
            for (node, absorbed) in nodes.iter().zip(q.iter()) {
                // Delivered-into-node convention: minus the absorbed charge.
                out.push((*node, -absorbed));
            }
        }
        out
    }

    fn cap_mos(&self, p: Value, node_voltages: &[Value]) -> MatrixStamps {
        let (vj_sb, vj_db) = self.mos_bulk_junctions(p, node_voltages);
        let (_, c_sb) = depletion_charge(&self.params.cap_a, vj_sb);
        let (_, c_db) = depletion_charge(&self.params.cap_b, vj_db);
        let b = self.terminals[3];
        let d = self.terminals[0];
        let s = self.terminals[2];
        let c_sb = if b == s { 0.0 } else { c_sb };
        let c_db = if b == d { 0.0 } else { c_db };
        let mut out = MatrixStamps::from([
            ((b, b), c_sb + c_db),
            ((b, s), -c_sb),
            ((s, b), -c_sb),
            ((s, s), c_sb),
            ((b, d), -c_db),
            ((d, b), -c_db),
            ((d, d), c_db),
        ]);

        if self.params.cox_wl > 0.0 {
            let (nodes, _, dq) = self.mos_intrinsic_charge_state(p, node_voltages);
            for (i, row) in dq.iter().enumerate() {
                for (j, &c) in row.iter().enumerate() {
                    if c != 0.0 {
                        out.push(((nodes[i], nodes[j]), c));
                    }
                }
            }
        }
        out
    }

    /// JFET gate junction depletion charges in the polarity frame.
    fn jfet_junction_charges(
        &self,
        p: Value,
        node_voltages: &[Value],
    ) -> (Value, Value, Value, Value) {
        let v_d = self.get_terminal_voltage(node_voltages, 0);
        let v_g = self.get_terminal_voltage(node_voltages, 1);
        let v_s = self.get_terminal_voltage(node_voltages, 2);

        let (q_gs, c_gs) = depletion_charge(&self.params.cap_a, p * (v_g - v_s));
        let (q_gd, c_gd) = depletion_charge(&self.params.cap_b, p * (v_g - v_d));
        (q_gs, c_gs, q_gd, c_gd)
    }

    fn charge_jfet(&self, p: Value, node_voltages: &[Value]) -> NodeStamps {
        let (q_gs, _, q_gd, _) = self.jfet_junction_charges(p, node_voltages);
        let nodes = [self.terminals[0], self.terminals[1], self.terminals[2]];
        let charges =
            crate::device::Jfet::terminal_current_injections(nodes, 0.0, p * q_gs, p * q_gd);
        NodeStamps::from(std::array::from_fn::<_, 3, _>(|i| (nodes[i], charges[i])))
    }

    fn cap_jfet(&self, p: Value, node_voltages: &[Value]) -> MatrixStamps {
        let (_, c_gs, _, c_gd) = self.jfet_junction_charges(p, node_voltages);
        let nodes = [self.terminals[0], self.terminals[1], self.terminals[2]];
        let capacitance =
            crate::device::Jfet::terminal_jacobian(nodes, 0.0, 0.0, c_gs, c_gd, 0.0, 0.0);
        let mut entries = MatrixStamps::default();
        for (row, values) in capacitance.into_iter().enumerate() {
            for (column, value) in values.into_iter().enumerate() {
                if value != 0.0 {
                    entries.push(((nodes[row], nodes[column]), value));
                }
            }
        }
        entries
    }
}

impl HbNonlinearDevice {
    pub(super) fn is_ideal_switch(&self) -> bool {
        self.device.is_ideal_switch()
            && !self
                .switch_branch
                .as_ref()
                .is_some_and(|branch| branch.continuous_control())
    }

    pub(super) fn evaluate(&self, node_voltages: &[Value]) -> NodeStamps {
        self.device.evaluate_resolved(
            node_voltages,
            self.resolved_diode_junction,
            self.switch_branch.as_deref(),
        )
    }

    pub(super) fn jacobian(&self, node_voltages: &[Value]) -> MatrixStamps {
        self.device.jacobian_resolved(
            node_voltages,
            self.resolved_diode_junction,
            self.switch_branch.as_deref(),
        )
    }

    /// The Jacobian the periodic small-signal analyses read, which loads
    /// what stationary AC loads.
    pub(super) fn small_signal_jacobian(&self, node_voltages: &[Value]) -> MatrixStamps {
        self.device.small_signal_jacobian_resolved(
            node_voltages,
            self.resolved_diode_junction,
            self.switch_branch.as_deref(),
        )
    }

    pub(super) fn charge(&self, node_voltages: &[Value]) -> NodeStamps {
        self.device
            .charge_with_diode_junction(node_voltages, self.resolved_diode_junction)
    }

    pub(super) fn charge_jacobian(&self, node_voltages: &[Value]) -> MatrixStamps {
        self.device
            .charge_jacobian_with_diode_junction(node_voltages, self.resolved_diode_junction)
    }

    pub(super) fn noise_intensities(
        &self,
        node_voltages: &[Value],
        temperature: Value,
        q_e: Value,
        k_b: Value,
    ) -> Result<NoiseBranches<ScaledNonnegative>, &'static str> {
        self.device.noise_intensities_resolved(
            node_voltages,
            temperature,
            q_e,
            k_b,
            self.resolved_diode_junction,
            self.switch_branch.as_deref(),
        )
    }

    fn physical_parameter_error(&self) -> Option<&'static str> {
        self.device.physical_parameter_error().or_else(|| {
            self.resolved_diode_junction
                .and_then(|junction| junction.physical_parameter_error())
        })
    }

    #[cfg(test)]
    fn diode_current_and_conductance(&self, vd: Value) -> (Value, Value) {
        self.device
            .diode_current_and_conductance(vd, self.resolved_diode_junction)
    }
}

impl HbSolver {
    pub(super) fn validate_nonlinear_device_parameters(&self) -> Result<(), HbError> {
        if self.nonlinear_device_names.len() != self.nonlinear_devices.len()
            || self.nonlinear_noise_temperatures.len() != self.nonlinear_devices.len()
        {
            return Err(HbError::InvalidCircuit(format!(
                "nonlinear HB metadata is misaligned: {} devices, {} names, {} noise temperatures",
                self.nonlinear_devices.len(),
                self.nonlinear_device_names.len(),
                self.nonlinear_noise_temperatures.len()
            )));
        }
        for (index, device) in self.nonlinear_devices.iter().enumerate() {
            let device_name = &self.nonlinear_device_names[index];
            if device_name.trim().is_empty() {
                return Err(HbError::InvalidCircuit(format!(
                    "nonlinear HB device {index} has an empty instance name"
                )));
            }
            let expected_terminals = match device.device_type {
                NonlinearDeviceType::Diode => 2,
                NonlinearDeviceType::Nmos | NonlinearDeviceType::Pmos => 4,
                NonlinearDeviceType::Njfet | NonlinearDeviceType::Pjfet => 3,
                NonlinearDeviceType::VoltageSwitch => 4,
            };
            if device.terminals.len() != expected_terminals {
                return Err(HbError::InvalidCircuit(format!(
                    "nonlinear HB device '{device_name}' ({:?}) has {} terminals, expected {expected_terminals}",
                    device.device_type,
                    device.terminals.len()
                )));
            }
            if let Some((terminal, node)) = device
                .terminals
                .iter()
                .copied()
                .enumerate()
                .find(|(_, node)| *node > self.num_nodes)
            {
                return Err(HbError::InvalidCircuit(format!(
                    "nonlinear HB device '{device_name}' ({:?}) terminal {terminal} node index {node} exceeds {} nodes plus the ground sentinel",
                    device.device_type, self.num_nodes
                )));
            }
            if let Some(reason) = device.physical_parameter_error() {
                return Err(HbError::InvalidCircuit(format!(
                    "nonlinear HB device '{device_name}' ({:?}) has invalid physical parameters: {reason}",
                    device.device_type
                )));
            }
        }
        Ok(())
    }

    /// Hold the voltage switch registered as `name` in one state: its
    /// hysteresis or curve becomes the memoryless law of that state, the
    /// control `threshold` where the state would change and the `smooth`
    /// transition it keeps. The engine holds a switch only in the state it
    /// found the switch keeps through the period.
    pub(crate) fn hold_voltage_switch(
        &mut self,
        name: &str,
        threshold: Value,
        smooth: Value,
    ) -> Result<(), HbError> {
        let device = self
            .nonlinear_device_names
            .iter()
            .position(|candidate| candidate == name)
            .and_then(|index| self.nonlinear_devices.get_mut(index))
            .filter(|device| device.device_type == NonlinearDeviceType::VoltageSwitch)
            .ok_or_else(|| {
                HbError::InvalidCircuit(format!("no voltage switch '{name}' is registered to hold"))
            })?;
        device.device.hold_voltage_switch(threshold, smooth);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type DeliveredNodeQuantityFn<'a> = dyn Fn(&[Value]) -> Vec<(usize, Value)> + 'a;
    type StampEntriesFn<'a> = dyn Fn(&[Value]) -> Vec<((usize, usize), Value)> + 'a;

    fn resolved_breakdown_diode(
        transit_time: Value,
    ) -> (
        HbNonlinearDevice,
        crate::device::semiconductor::ResolvedDiodeJunction,
    ) {
        let params: std::collections::HashMap<String, Value> =
            [("IS", 1.0e-6), ("N", 1.48), ("BV", 5.0), ("IBV", 1.0e-6)]
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect();
        let mut native =
            crate::device::Diode::spice_defaults("d1".to_string(), 1, 0).with_model_params(&params);
        native.set_xyce_compatibility(true);
        native.set_temperature(300.15, 300.15);
        let junction = native.resolved_level_one_junction();
        let hb = NonlinearDeviceInstance::diode(0, 1, native.is, native.n)
            .with_thermal_voltage(native.vt)
            .with_junction_caps(DepletionCap::none(), DepletionCap::none(), transit_time);
        (
            HbNonlinearDevice {
                device: hb,
                switch_branch: None,
                resolved_diode_junction: Some(junction),
            },
            junction,
        )
    }

    #[test]
    fn resolved_xyce_diode_regions_match_closed_form_and_exact_jacobian() {
        let (hb, junction) = resolved_breakdown_diode(0.0);
        let breakdown = junction
            .breakdown_voltage()
            .expect("authored BV has a resolved matched knee");
        assert_eq!(breakdown.to_bits(), 5.0_f64.to_bits());
        let voltages = [0.2, -1.0, -(breakdown + 0.05)];
        let isat = 1.0e-6;
        let vt = (1.380649e-23 / 1.602176634e-19) * 300.15;
        let nvt = 1.48 * vt;

        for voltage in voltages {
            let (current, conductance) = hb.diode_current_and_conductance(voltage);
            let (expected_current, expected_conductance) = if voltage >= -3.0 * nvt {
                let exponential = (voltage / nvt).exp();
                (isat * (exponential - 1.0), isat * exponential / nvt)
            } else if voltage < -breakdown {
                // Xyce Model::processParams defaults omitted NBV to N.
                let exponential = (-(breakdown + voltage) / nvt).exp();
                (-isat * exponential, isat * exponential / nvt)
            } else {
                let argument = (3.0 * nvt / (voltage * std::f64::consts::E)).powi(3);
                (-isat * (1.0 + argument), isat * 3.0 * argument / voltage)
            };
            let current_tolerance = 16.0 * Value::EPSILON * expected_current.abs().max(isat);
            let conductance_tolerance =
                16.0 * Value::EPSILON * expected_conductance.abs().max(isat / nvt);
            assert!((current - expected_current).abs() <= current_tolerance);
            assert!((conductance - expected_conductance).abs() <= conductance_tolerance);
            assert!(conductance.is_finite() && conductance > 0.0);

            let step = 1.0e-7;
            let current_hi = hb.diode_current_and_conductance(voltage + step).0;
            let current_lo = hb.diode_current_and_conductance(voltage - step).0;
            let finite_difference = (current_hi - current_lo) / (2.0 * step);
            let tolerance = 2.0e-7 * conductance.abs().max(finite_difference.abs()) + 1.0e-14;
            assert!(
                (conductance - finite_difference).abs() <= tolerance,
                "at Vd={voltage:.6e}, G={conductance:.6e}, finite difference={finite_difference:.6e}"
            );

            let aa = hb
                .jacobian(&[voltage, 0.0])
                .into_iter()
                .find_map(|((row, column), value)| (row == 0 && column == 0).then_some(value))
                .expect("diode has an anode diagonal Jacobian entry");
            assert_eq!(aa.to_bits(), conductance.to_bits());
        }
    }

    #[test]
    fn breakdown_current_drives_tt_charge_derivative_and_shot_noise() {
        let transit_time = 8.0e-7;
        let (hb, junction) = resolved_breakdown_diode(transit_time);
        let voltage = -(junction.breakdown_voltage().unwrap() + 0.05);
        let (current, conductance) = hb.diode_current_and_conductance(voltage);

        let capacitance = hb
            .charge_jacobian(&[voltage, 0.0])
            .into_iter()
            .find_map(|((row, column), value)| (row == 0 && column == 0).then_some(value))
            .expect("diffusion charge has an anode diagonal capacitance");
        assert_eq!(
            capacitance.to_bits(),
            (transit_time * conductance).to_bits()
        );

        let step = 1.0e-7;
        let absorbed_charge = |vd: Value| {
            -hb.charge(&[vd, 0.0])
                .into_iter()
                .find_map(|(node, value)| (node == 0).then_some(value))
                .expect("diode charge includes the anode")
        };
        let finite_difference =
            (absorbed_charge(voltage + step) - absorbed_charge(voltage - step)) / (2.0 * step);
        let tolerance = 2.0e-7 * capacitance.abs().max(finite_difference.abs()) + 1.0e-20;
        assert!((capacitance - finite_difference).abs() <= tolerance);

        let shot = hb
            .noise_intensities(&[voltage, 0.0], 300.15, 1.0, 1.0)
            .expect("finite breakdown current has finite shot noise")[0];
        let shot = libm::scalbn(shot.mantissa, shot.exponent);
        let expected_shot = 2.0 * current.abs();
        assert!((shot - expected_shot).abs() <= 8.0 * Value::EPSILON * expected_shot);
    }

    #[test]
    fn sparse_noise_gather_matches_dense_samples_and_skips_unrelated_nodes() {
        for (nodes, devices, samples) in [(5, 1, 3), (1024, 1, 3), (5, 16, 3), (5, 1, 63)] {
            // Extra MNA row would inject branch current into grounded terminals.
            let waves: Vec<Vec<Value>> = (0..=nodes)
                .map(|row| {
                    (0..samples)
                        .map(|phase| 0.0001 * (1 + phase + row) as Value)
                        .collect()
                })
                .collect();
            let mut voltages = vec![Value::NAN; nodes];
            for i in 0..devices {
                let drain = if i % 2 == 0 { nodes - 1 } else { 1 };
                for device in [
                    NonlinearDeviceInstance::diode(drain, nodes, 1e-14, 1.0),
                    NonlinearDeviceInstance::njfet(drain, 2, usize::MAX, -2.0, 1e-3, 0.0, 1e-14),
                    NonlinearDeviceInstance::nmos(drain, 2, 0, 0, 0.0, 1.0, 0.0),
                ] {
                    for phase in 0..samples {
                        device.gather_noise_terminals(&waves, phase, &mut voltages);
                        let dense: Vec<_> = waves[..nodes].iter().map(|row| row[phase]).collect();
                        let intensities = |v: &[Value]| {
                            device
                                .noise_intensities(v, 300.15, 1.6e-19, 1.38e-23)
                                .unwrap()
                        };
                        assert_eq!(intensities(&voltages), intensities(&dense));
                        assert!(voltages[3].is_nan(), "unrelated node was gathered");
                    }
                }
            }
        }
    }

    #[test]
    fn compact_noise_mechanisms_keep_their_terminal_pairs_and_order() {
        let check = |device: NonlinearDeviceInstance, expected: &[(usize, usize)]| {
            let branches = device.noise_branches();
            let values = device
                .noise_intensities(&[0.2, 0.1, 0.0, 0.0], 300.15, 1.6e-19, 1.38e-23)
                .unwrap();
            assert_eq!(&*branches, expected);
            assert_eq!(values.len(), expected.len());
        };
        check(NonlinearDeviceInstance::diode(1, 0, 1e-14, 1.0), &[(1, 0)]);
        for mos in [
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 1e-3, 0.0),
            NonlinearDeviceInstance::pmos(0, 1, 2, 3, 0.7, 1e-3, 0.0),
        ] {
            check(mos, &[(0, 2), (2, 3), (0, 3)]);
        }
        for jfet in [
            NonlinearDeviceInstance::njfet(0, 1, 2, -2.0, 1e-3, 0.0, 1e-14),
            NonlinearDeviceInstance::pjfet(0, 1, 2, -2.0, 1e-3, 0.0, 1e-14),
        ] {
            check(jfet, &[(0, 2), (1, 2), (1, 0)]);
        }
    }

    #[test]
    fn nonlinear_noise_scaling_preserves_extremes_and_rejects_invalid_factors() {
        let below_range = ScaledNonnegative::checked_product(&[Value::from_bits(1), 0.5]).unwrap();
        assert_eq!(below_range.mantissa.to_bits(), 1.0_f64.to_bits());
        assert_eq!(below_range.exponent, -1075);

        let above_range = ScaledNonnegative::checked_product(&[Value::MAX, Value::MAX]).unwrap();
        assert!(above_range.mantissa >= 1.0 && above_range.mantissa < 2.0);
        assert!(above_range.exponent > 1023);

        let exact_zero = ScaledNonnegative::checked_product(&[0.0, Value::MAX]).unwrap();
        assert_eq!(exact_zero, ScaledNonnegative::ZERO);
        for invalid in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY, -1.0] {
            assert!(ScaledNonnegative::checked_product(&[0.0, invalid]).is_err());
        }
    }

    #[test]
    fn periodic_mos_forward_body_threshold_matches_its_current_derivative() {
        for p in [1.0, -1.0] {
            let mos = if p > 0.0 {
                NonlinearDeviceInstance::nmos(0, 1, 2, 3, 1.0, 1e-3, 0.1)
            } else {
                NonlinearDeviceInstance::pmos(0, 1, 2, 3, 1.0, 1e-3, 0.1)
            }
            .with_body_effect(0.4, 0.6);
            for vb in [0.2, 1.1, 1.3] {
                for inverse in [false, true] {
                    let mut bias = if inverse {
                        [0.0, p * 1.4, p * 0.1, p * vb]
                    } else {
                        [p * 0.1, p * 1.4, 0.0, p * vb]
                    };
                    let (_, _, _, gm, _, gmb) = mos.mos_operating_point(p, &bias);
                    let threshold = 1.0
                        + 0.4
                            * ((0.6_f64.sqrt() - vb / (2.0 * 0.6_f64.sqrt())).max(0.0)
                                - 0.6_f64.sqrt());
                    let expected = 1e-3 * 0.1 * (1.4 - threshold - 0.05) * 1.01;
                    let current = mos.mos_operating_point(p, &bias).2;
                    assert!((current - expected).abs() < expected * 1e-13);
                    bias[3] += p * 1e-6;
                    let hi = mos.mos_operating_point(p, &bias).2;
                    bias[3] -= p * 2e-6;
                    let lo = mos.mos_operating_point(p, &bias).2;
                    assert!(((hi - lo) / 2e-6 - gmb).abs() < gm * 1e-8);
                }
            }
        }
    }

    #[test]
    fn legacy_fet_channel_noise_uses_transconductance_without_gds_floors() {
        const TEMPERATURE: Value = 300.15;
        const K_B: Value = 1.380_649e-23;

        // Deep triode operation makes gds about one thousand times gm. The
        // Level-1 channel source is nevertheless (8/3)kT*gm, matching
        // mos1noi.c rather than treating output conductance as another source.
        let mos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.0, 1.0, 0.0);
        let mos_noise = mos
            .noise_intensities(&[1.0e-3, 1.0, 0.0, 0.0], TEMPERATURE, 1.0, K_B)
            .unwrap()[0];
        let actual = libm::scalbn(mos_noise.mantissa, mos_noise.exponent);
        let expected = (8.0 / 3.0) * K_B * TEMPERATURE * 1.0e-3;
        assert!((actual - expected).abs() <= 8.0 * Value::EPSILON * expected);

        let configured = mos
            .with_channel_noise_gamma(1.0)
            .noise_intensities(&[1.0e-3, 1.0, 0.0, 0.0], TEMPERATURE, 1.0, K_B)
            .unwrap()[0];
        let configured = libm::scalbn(configured.mantissa, configured.exponent);
        let configured_expected = 4.0 * K_B * TEMPERATURE * 1.0e-3;
        assert!(
            (configured - configured_expected).abs() <= 8.0 * Value::EPSILON * configured_expected
        );

        // Channel cutoff has gm=0 even though the reverse-biased gate
        // junctions retain their physical saturation-current shot noise.
        let jfet = NonlinearDeviceInstance::njfet(0, 1, 2, -2.0, 1.0e-3, 0.0, 1.0e-14);
        let cutoff = jfet
            .noise_intensities(&[1.0, -3.0, 0.0], TEMPERATURE, 1.0, K_B)
            .unwrap();
        assert_eq!(cutoff[0], ScaledNonnegative::ZERO);
        assert_ne!(cutoff[1], ScaledNonnegative::ZERO);
        assert_ne!(cutoff[2], ScaledNonnegative::ZERO);
    }

    #[test]
    fn cutoff_device_jacobians_do_not_invent_physical_conductance() {
        let diode = NonlinearDeviceInstance::diode(0, 1, 0.0, 1.0);
        assert!(
            diode
                .jacobian(&[-1.0, 0.0])
                .iter()
                .all(|(_, conductance)| *conductance == 0.0)
        );

        let mos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.0).with_bulk_junctions(
            DepletionCap::none(),
            DepletionCap::none(),
            0.0,
            0.0,
        );
        assert!(
            mos.jacobian(&[1.0, -1.0, 0.0, 0.0])
                .iter()
                .all(|(_, conductance)| *conductance == 0.0)
        );

        let jfet = NonlinearDeviceInstance::njfet(0, 1, 2, -2.0, 1.0e-3, 0.0, 0.0);
        assert!(
            jfet.jacobian(&[1.0, -3.0, 0.0])
                .iter()
                .all(|(_, conductance)| *conductance == 0.0)
        );
    }

    #[test]
    fn zero_lambda_mos_saturation_has_exact_zero_output_conductance() {
        let mos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.0).with_bulk_junctions(
            DepletionCap::none(),
            DepletionCap::none(),
            0.0,
            0.0,
        );
        let voltages = [2.0, 1.5, 0.0, 0.0];
        let (_, _, _, gm, gds, gmbs) = mos.mos_operating_point(1.0, &voltages);
        assert!(gm > 0.0);
        assert_eq!(gds, 0.0);
        assert_eq!(gmbs, 0.0);

        let drain_diagonal = mos
            .jacobian(&voltages)
            .iter()
            .filter(|((row, column), _)| *row == 0 && *column == 0)
            .map(|(_, value)| value)
            .sum::<Value>();
        assert_eq!(drain_diagonal, 0.0);
    }

    #[test]
    fn voltage_switch_preserves_high_off_resistance_without_a_conductance_floor() {
        let switch = NonlinearDeviceInstance::voltage_switch(
            HbSwitchNodes {
                node_pos: 0,
                node_neg: 1,
                ctrl_pos: 2,
                ctrl_neg: 3,
            },
            HbVoltageSwitchModel {
                vt: 0.0,
                vh: 0.0,
                ron: 1.0,
                roff: 1.0e15,
                smooth: 0.1,
            },
        );
        assert_eq!(&*switch.noise_branches(), &[(0, 1)]);
        let thermal = switch
            .noise_intensities(&[0.0, 0.0, -100.0, 0.0], 300.15, 1.0, 1.0)
            .unwrap();
        assert_eq!(thermal.len(), 1);
        let (conductance, derivative) = switch.switch_conductance_and_derivative(-100.0);
        assert_eq!(
            thermal[0],
            ScaledNonnegative::checked_product(&[4.0, 1.0, 300.15, conductance]).unwrap()
        );
        let expected = 1.0e-15;
        assert!((conductance - expected).abs() <= 16.0 * Value::EPSILON * expected);
        assert_eq!(derivative, 0.0);
        assert!(conductance < 1.0e-12);
    }

    /// A zero `SMOOTH` is the ideal switch the transient stamps: exactly
    /// `1/RON` from the threshold up and `1/ROFF` below it, with no control
    /// derivative.
    #[test]
    fn voltage_switch_without_smooth_is_the_ideal_step() {
        let switch = NonlinearDeviceInstance::voltage_switch(
            HbSwitchNodes {
                node_pos: 0,
                node_neg: 1,
                ctrl_pos: 2,
                ctrl_neg: 3,
            },
            HbVoltageSwitchModel {
                vt: 0.5,
                vh: 0.0,
                ron: 3.0,
                roff: 1.0e12,
                smooth: 0.0,
            },
        );
        assert_eq!(switch.voltage_switch_parameter_error(), None);
        for (control, expected) in [
            (0.0, 1.0 / 1.0e12),
            (0.499_999, 1.0 / 1.0e12),
            (0.5, 1.0 / 3.0),
            (0.500_001, 1.0 / 3.0),
            (5.0, 1.0_f64 / 3.0),
        ] {
            let (conductance, derivative) = switch.switch_conductance_and_derivative(control);
            assert_eq!(conductance.to_bits(), expected.to_bits(), "at {control} V");
            assert_eq!(derivative, 0.0, "at {control} V");
        }
    }

    #[test]
    fn voltage_switch_invalid_physical_parameters_fail_closed() {
        for (ron, roff, smooth) in [
            (0.0, 1.0e6, 0.1),
            (1.0, 0.0, 0.1),
            (1.0, 1.0e6, -0.1),
            (Value::NAN, 1.0e6, 0.1),
        ] {
            let switch = NonlinearDeviceInstance::voltage_switch(
                HbSwitchNodes {
                    node_pos: 0,
                    node_neg: 1,
                    ctrl_pos: 2,
                    ctrl_neg: 3,
                },
                HbVoltageSwitchModel {
                    vt: 0.0,
                    vh: 0.0,
                    ron,
                    roff,
                    smooth,
                },
            );
            let (conductance, derivative) = switch.switch_conductance_and_derivative(0.0);
            assert!(conductance.is_nan());
            assert!(derivative.is_nan());
        }
    }

    /// Deterministic uniform sample in [lo, hi).
    fn lcg(seed: &mut u64, lo: Value, hi: Value) -> Value {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let u = ((*seed >> 11) as f64) / ((1u64 << 53) as f64);
        lo + u * (hi - lo)
    }

    /// Every stamp must be the derivative of the evaluated per-node
    /// quantity: stamp(i, j) == -d(quantity delivered into node i)/dV_j.
    /// Central differences over deterministic operating points catch any
    /// missing, mis-signed, or region-inconsistent entry. Shared by the
    /// conductance (current) and capacitance (charge) layers.
    #[allow(clippy::too_many_arguments)]
    fn assert_stamps_match_finite_difference(
        label: &str,
        num_nodes: usize,
        v_range: (Value, Value),
        samples: usize,
        seed: u64,
        tol_abs: Value,
        deliver: &DeliveredNodeQuantityFn<'_>,
        stamp_fn: &StampEntriesFn<'_>,
    ) {
        let mut seed = seed;
        let h = 1e-7;
        let tol_rel = 1e-4;

        for sample in 0..samples {
            let v: Vec<Value> = (0..num_nodes)
                .map(|_| lcg(&mut seed, v_range.0, v_range.1))
                .collect();

            let mut stamps = vec![vec![0.0; num_nodes]; num_nodes];
            for ((i, j), g) in stamp_fn(&v) {
                if i < num_nodes && j < num_nodes {
                    stamps[i][j] += g;
                }
            }

            for j in 0..num_nodes {
                let mut vp = v.clone();
                vp[j] += h;
                let mut vm = v.clone();
                vm[j] -= h;

                let mut into_p = vec![0.0; num_nodes];
                let mut into_m = vec![0.0; num_nodes];
                for (n, c) in deliver(&vp) {
                    if n < num_nodes {
                        into_p[n] += c;
                    }
                }
                for (n, c) in deliver(&vm) {
                    if n < num_nodes {
                        into_m[n] += c;
                    }
                }

                for i in 0..num_nodes {
                    let fd = (into_p[i] - into_m[i]) / (2.0 * h);
                    let expected = -fd;
                    let got = stamps[i][j];
                    let scale = expected.abs().max(got.abs());
                    // Central differences cannot resolve derivatives below the
                    // rounding floor of the evaluated currents themselves; the
                    // junction linear-continuation region reaches ampere scales
                    // where small cross-junction terms cancel out of f64 sums.
                    let noise_floor = 8.0 * f64::EPSILON * into_p[i].abs().max(into_m[i].abs()) / h;
                    assert!(
                        (got - expected).abs() <= tol_rel * scale + tol_abs + noise_floor,
                        "{} sample {} stamp ({}, {}): jacobian {:.6e} vs finite-difference {:.6e} at V={:?}",
                        label,
                        sample,
                        i,
                        j,
                        got,
                        expected,
                        v
                    );
                }
            }
        }
    }

    fn assert_jacobian_matches_finite_difference(
        device: &NonlinearDeviceInstance,
        num_nodes: usize,
        v_range: (Value, Value),
        samples: usize,
        seed: u64,
    ) {
        assert_stamps_match_finite_difference(
            &format!("{:?} current", device.device_type),
            num_nodes,
            v_range,
            samples,
            seed,
            1e-8,
            &|v| device.evaluate(v),
            &|v| device.jacobian(v),
        );
    }

    /// Capacitance stamps live at the 1e-12 F scale, so the absolute floor
    /// shrinks accordingly.
    fn assert_charge_jacobian_matches_finite_difference(
        device: &NonlinearDeviceInstance,
        num_nodes: usize,
        v_range: (Value, Value),
        samples: usize,
        seed: u64,
    ) {
        assert_stamps_match_finite_difference(
            &format!("{:?} charge", device.device_type),
            num_nodes,
            v_range,
            samples,
            seed,
            1e-20,
            &|v| device.charge(v),
            &|v| device.charge_jacobian(v),
        );
    }

    #[test]
    fn diode_jacobian_matches_finite_difference() {
        let device = NonlinearDeviceInstance::diode(0, 1, 1e-14, 1.0);
        assert_jacobian_matches_finite_difference(&device, 2, (-1.0, 1.0), 40, 11);

        let device = NonlinearDeviceInstance::diode(0, 1, 2.5e-9, 1.8);
        assert_jacobian_matches_finite_difference(&device, 2, (-1.0, 1.0), 40, 13);
    }

    #[test]
    fn tied_mos_transfers_preserve_existing_current_charge_and_jacobian() {
        let cap = DepletionCap::new(1e20, 0.8, 0.5, 0.5);
        for mos in [
            NonlinearDeviceInstance::nmos(0, 0, 0, 0, -0.73, 1e20, 0.04),
            NonlinearDeviceInstance::pmos(0, 0, 0, 0, -0.73, 1e20, 0.04),
        ] {
            let mos = mos
                .with_intrinsic_gate(1e20)
                .with_bulk_junctions(cap, cap, 1e20, 1e20);
            for entries in [mos.evaluate(&[1.0]), mos.charge(&[1.0])] {
                let mut value = 1.0;
                for (row, contribution) in entries {
                    assert_eq!(row, 0);
                    value += contribution;
                }
                assert_eq!(value, 1.0);
            }
            for entries in [mos.jacobian(&[1.0]), mos.charge_jacobian(&[1.0])] {
                let mut value = 1.0;
                for (position, contribution) in entries {
                    assert_eq!(position, (0, 0));
                    value += contribution;
                }
                assert_eq!(value, 1.0);
            }
        }
    }

    #[test]
    fn partially_tied_mos_current_and_charge_derivatives_match_finite_differences() {
        for nodes in [
            [0, 1, 0, 2],
            [0, 0, 1, 2],
            [0, 1, 1, 2],
            [0, 1, 2, 0],
            [0, 1, 2, 1],
            [0, 1, 2, 2],
            [0, 1, 0, 0],
        ] {
            let [d, g, s, b] = nodes;
            for mos in [
                NonlinearDeviceInstance::nmos(d, g, s, b, 0.7, 2e-5, 0.04),
                NonlinearDeviceInstance::pmos(d, g, s, b, 0.7, 2e-5, 0.04),
            ] {
                let mos = mos
                    .with_body_effect(0.6, 0.7)
                    .with_intrinsic_gate(80e-15)
                    .with_bulk_junctions(
                        DepletionCap::new(3e-12, 0.8, 0.5, 0.5),
                        DepletionCap::new(2e-12, 0.8, 0.5, 0.5),
                        1e-14,
                        2e-14,
                    );
                assert_jacobian_matches_finite_difference(&mos, 3, (-1.0, 1.0), 40, 73);
                assert_charge_jacobian_matches_finite_difference(&mos, 3, (-1.0, 1.0), 40, 79);
            }
        }
    }

    #[test]
    fn mosfet_jacobians_match_finite_difference() {
        let nmos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.04);
        assert_jacobian_matches_finite_difference(&nmos, 4, (-3.0, 3.0), 80, 23);

        let pmos = NonlinearDeviceInstance::pmos(0, 1, 2, 3, 0.7, 1.2e-5, 0.05);
        assert_jacobian_matches_finite_difference(&pmos, 4, (-3.0, 3.0), 80, 29);

        // Body effect engaged: the gmbs stamps on the bulk column must be
        // the derivative of the threshold law everywhere, including the
        // drain/source swap region and the full-depletion clamp.
        let nmos_body =
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.04).with_body_effect(0.6, 0.7);
        assert_jacobian_matches_finite_difference(&nmos_body, 4, (-3.0, 3.0), 80, 31);

        let pmos_body = NonlinearDeviceInstance::pmos(0, 1, 2, 3, 0.7, 1.2e-5, 0.05)
            .with_body_effect(0.5, 0.65);
        assert_jacobian_matches_finite_difference(&pmos_body, 4, (-3.0, 3.0), 80, 37);

        // Bulk diodes conducting: the source-bulk and drain-bulk junction
        // conductances ride on the physical terminals through the
        // drain/source swap region.
        let nmos_junc = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.04)
            .with_body_effect(0.6, 0.7)
            .with_bulk_junctions(DepletionCap::none(), DepletionCap::none(), 1e-14, 2e-14);
        assert_jacobian_matches_finite_difference(&nmos_junc, 4, (-1.0, 1.0), 80, 67);

        let pmos_junc = NonlinearDeviceInstance::pmos(0, 1, 2, 3, 0.7, 1.2e-5, 0.05)
            .with_body_effect(0.5, 0.65)
            .with_bulk_junctions(DepletionCap::none(), DepletionCap::none(), 2e-14, 1e-14);
        assert_jacobian_matches_finite_difference(&pmos_junc, 4, (-1.0, 1.0), 80, 71);
    }

    /// The body-effect threshold law itself: at fixed bias the saturation
    /// current must follow 0.5*kp*(vgs - vth(vsb))^2 with
    /// vth = vto + gamma*(sqrt(phi + vsb) - sqrt(phi)).
    #[test]
    fn body_effect_shifts_the_threshold_by_the_textbook_law() {
        let gamma = 0.5;
        let phi = 0.7;
        let nmos =
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.0).with_body_effect(gamma, phi);

        // Vd=5, Vg=2, Vs=0, Vb=-1: saturation with vsb = 1.
        let v = vec![5.0, 2.0, 0.0, -1.0];
        let into_source: Value = nmos
            .evaluate(&v)
            .iter()
            .filter(|(n, _)| *n == 2)
            .map(|(_, c)| c)
            .sum();

        let vth = 0.7 + gamma * ((phi + 1.0_f64).sqrt() - phi.sqrt());
        let expected = 0.5 * 2e-5 * (2.0 - vth) * (2.0 - vth);
        assert!(
            (into_source - expected).abs() < 1e-9 * expected,
            "saturation current must follow the shifted threshold: got {into_source:.6e}, want {expected:.6e}"
        );
    }

    #[test]
    fn jfet_reverse_saturation_uses_the_acting_source_before_cutoff() {
        for (device, p) in [
            (
                NonlinearDeviceInstance::njfet(0, 1, 2, -2.0, 1e-3, 0.0, 0.0),
                1.0,
            ),
            (
                NonlinearDeviceInstance::pjfet(0, 1, 2, -2.0, 1e-3, 0.0, 0.0),
                -1.0,
            ),
        ] {
            let eval = |d, g, s| device.jfet_ids_gm_gds(&[d * p, g * p, s * p], p);
            assert_eq!(eval(-2.0, -3.0, 0.0), (-p * 1e-3, -2e-3, 2e-3));
            assert_eq!(eval(0.0, -3.0, -2.0), (p * 1e-3, 2e-3, 0.0));
            assert_eq!(eval(-2.0, -4.0, 0.0), (0.0, 0.0, 0.0));
            assert_eq!(eval(0.0, -1.0, 0.0), (0.0, 0.0, 2e-3));
        }
    }

    #[test]
    fn jfet_gate_shunt_tracks_the_acting_source_when_gate_voltages_round_equal() {
        for (device, p) in [
            (
                NonlinearDeviceInstance::njfet(0, 1, 2, -2., 1e-3, 0., 0.),
                1.,
            ),
            (
                NonlinearDeviceInstance::pjfet(0, 1, 2, -2., 1e-3, 0., 0.),
                -1.,
            ),
        ] {
            let device = device.with_jfet_acting_source_gmin(1e-9);
            let gate = |vds| device.jfet_stamped_gate_junctions(&[p * vds, -p, 0.], p, true);
            assert_eq!(gate(1e-18), (-1e-9, 1e-9, 0., 0.));
            assert_eq!(gate(-1e-18), (0., 0., -1e-9, 1e-9));
        }
    }

    #[test]
    fn jfet_jacobians_match_finite_difference() {
        let njf = NonlinearDeviceInstance::njfet(0, 1, 2, -2.0, 1e-3, 0.02, 1e-14);
        assert_jacobian_matches_finite_difference(&njf, 3, (-2.5, 2.5), 80, 31);

        let pjf = NonlinearDeviceInstance::pjfet(0, 1, 2, -2.0, 1e-3, 0.02, 1e-14);
        assert_jacobian_matches_finite_difference(&pjf, 3, (-2.5, 2.5), 80, 37);
    }

    #[test]
    fn switch_jacobians_match_finite_difference() {
        let vsw = NonlinearDeviceInstance::voltage_switch(
            HbSwitchNodes {
                node_pos: 0,
                node_neg: 1,
                ctrl_pos: 2,
                ctrl_neg: 3,
            },
            HbVoltageSwitchModel {
                vt: 0.5,
                vh: 0.1,
                ron: 1.0,
                roff: 1e6,
                smooth: 0.1,
            },
        );
        assert_jacobian_matches_finite_difference(&vsw, 4, (-2.0, 2.0), 60, 41);
    }

    #[test]
    fn charge_jacobians_match_finite_difference() {
        let mut diode = NonlinearDeviceInstance::diode(0, 1, 1e-14, 1.0);
        diode.params.cap_a = DepletionCap::new(10e-12, 0.7, 0.5, 0.5);
        diode.params.tt_f = 5e-9;
        assert_charge_jacobian_matches_finite_difference(&diode, 2, (-5.0, 0.8), 60, 51);

        let mut njf = NonlinearDeviceInstance::njfet(0, 1, 2, -2.0, 1e-3, 0.02, 1e-14);
        njf.params.cap_a = DepletionCap::new(4e-12, 0.8, 0.5, 0.5);
        njf.params.cap_b = DepletionCap::new(4e-12, 0.8, 0.5, 0.5);
        assert_charge_jacobian_matches_finite_difference(&njf, 3, (-2.5, 0.6), 60, 59);

        let mut pjf = NonlinearDeviceInstance::pjfet(0, 1, 2, -2.0, 1e-3, 0.02, 1e-14);
        pjf.params.cap_a = DepletionCap::new(4e-12, 0.8, 0.5, 0.5);
        pjf.params.cap_b = DepletionCap::new(4e-12, 0.8, 0.5, 0.5);
        assert_charge_jacobian_matches_finite_difference(&pjf, 3, (-2.5, 0.6), 60, 61);

        let nmos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.04)
            .with_body_effect(0.6, 0.7)
            .with_intrinsic_gate(80e-15)
            .with_bulk_junctions(
                DepletionCap::new(3e-12, 0.8, 0.5, 0.5),
                DepletionCap::new(2e-12, 0.8, 0.5, 0.5),
                1e-14,
                1e-14,
            );
        assert_charge_jacobian_matches_finite_difference(&nmos, 4, (-2.5, 2.5), 60, 63);

        let pmos = NonlinearDeviceInstance::pmos(0, 1, 2, 3, 0.7, 1.2e-5, 0.05)
            .with_body_effect(0.5, 0.65)
            .with_intrinsic_gate(120e-15)
            .with_bulk_junctions(
                DepletionCap::new(2e-12, 0.8, 0.5, 0.5),
                DepletionCap::new(3e-12, 0.8, 0.5, 0.5),
                1e-14,
                1e-14,
            );
        assert_charge_jacobian_matches_finite_difference(&pmos, 4, (-2.5, 2.5), 60, 69);
    }

    /// The intrinsic channel charge must hit the square-law textbook
    /// limits: gate capacitance Cox at vds = 0, (2/3) Cox in saturation
    /// with the 40/60 Ward-Dutton drain/source charge split, and the
    /// gate-bulk wedge must deliver Cox in deep accumulation.
    #[test]
    fn mos_intrinsic_gate_charge_matches_the_square_law_limits() {
        let cox = 1e-12;
        let nmos =
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.0).with_intrinsic_gate(cox);
        let c_gg = |v: &[Value]| -> Value {
            nmos.charge_jacobian(v)
                .iter()
                .filter(|((i, j), _)| *i == 1 && *j == 1)
                .map(|(_, c)| c)
                .sum()
        };

        // Saturation (vds > vgst): cgg = (2/3) Cox.
        let v_sat = vec![3.0, 2.0, 0.0, 0.0];
        let c_sat = c_gg(&v_sat);
        assert!(
            (c_sat - 2.0 / 3.0 * cox).abs() < 1e-3 * cox,
            "saturation gate capacitance must be (2/3) Cox: got {c_sat:.6e}"
        );

        // Triode at vds -> 0: cgg = Cox.
        let v_lin = vec![1e-12, 2.0, 0.0, 0.0];
        let c_lin = c_gg(&v_lin);
        assert!(
            (c_lin - cox).abs() < 1e-3 * cox,
            "vds = 0 gate capacitance must be Cox: got {c_lin:.6e}"
        );

        // Deep accumulation (vgst << -phi): the gate-bulk wedge gives Cox.
        let v_acc = vec![0.0, -3.0, 0.0, 0.0];
        let c_acc = c_gg(&v_acc);
        assert!(
            (c_acc - cox).abs() < 1e-3 * cox,
            "deep-accumulation gate capacitance must be Cox: got {c_acc:.6e}"
        );

        // Ward-Dutton saturation partition: |Qd| / |Qs| = (4/15) / (6/15).
        let absorbed = |v: &[Value], node: usize| -> Value {
            nmos.charge(v)
                .iter()
                .filter(|(n, _)| *n == node)
                .map(|(_, q)| -q)
                .sum()
        };
        let qd = absorbed(&v_sat, 0);
        let qs = absorbed(&v_sat, 2);
        let vgst = 2.0 - 0.7;
        assert!(
            (qd + 4.0 / 15.0 * cox * vgst).abs() < 1e-3 * cox * vgst,
            "saturation drain charge must be -(4/15) Cox vgst: got {qd:.6e}"
        );
        assert!(
            (qs + 6.0 / 15.0 * cox * vgst).abs() < 1e-3 * cox * vgst,
            "saturation source charge must be -(6/15) Cox vgst: got {qs:.6e}"
        );
    }

    /// The bulk junction capacitance must follow the textbook power law
    /// cj0 / (1 - vj/pb)^mj in reverse bias, on the bulk row/column.
    #[test]
    fn mos_bulk_junction_capacitance_follows_the_power_law() {
        let cj0 = 10e-12;
        let (pb, mj) = (0.8, 0.5);
        let nmos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.0).with_bulk_junctions(
            DepletionCap::new(cj0, pb, mj, 0.5),
            DepletionCap::none(),
            1e-14,
            1e-14,
        );

        // Vd=Vg=Vs=0, Vb=-2: source-bulk junction at vj = -2 (reverse).
        let v = vec![0.0, 0.0, 0.0, -2.0];
        let c_bb: Value = nmos
            .charge_jacobian(&v)
            .iter()
            .filter(|((i, j), _)| *i == 3 && *j == 3)
            .map(|(_, c)| c)
            .sum();
        let expected = cj0 / (1.0 + 2.0 / pb).powf(mj);
        assert!(
            (c_bb - expected).abs() < 1e-6 * expected,
            "reverse-bias bulk capacitance must follow the power law: \
             got {c_bb:.6e}, want {expected:.6e}"
        );
    }

    /// Depletion charge and capacitance must be C1-continuous at the
    /// forward-bias linearization knee fc*vj, and the capacitance must match
    /// the textbook power law in reverse bias.
    #[test]
    fn depletion_charge_is_continuous_at_the_knee_and_exact_in_reverse() {
        let cap = DepletionCap::new(10e-12, 0.7, 0.5, 0.5);
        let knee = cap.fc * cap.vj;

        for eps in [1e-9, 1e-7] {
            let (q_below, c_below) = depletion_charge(&cap, knee - eps);
            let (q_above, c_above) = depletion_charge(&cap, knee + eps);
            assert!(
                (q_below - q_above).abs() < 1e-6 * q_below.abs().max(1e-15),
                "depletion charge continuous at the knee: {q_below:.6e} vs {q_above:.6e}"
            );
            assert!(
                (c_below - c_above).abs() < 1e-4 * c_below.abs(),
                "depletion capacitance continuous at the knee: {c_below:.6e} vs {c_above:.6e}"
            );
        }

        // Reverse bias: C = CJ0*(1 - v/vj)^-m exactly.
        for v in [-5.0, -2.0, -0.5] {
            let (_, c) = depletion_charge(&cap, v);
            let expected = cap.cj0 * (1.0 - v / cap.vj).powf(-cap.m);
            assert!(
                (c - expected).abs() < 1e-12 * expected,
                "reverse-bias capacitance at {v} V: got {c:.6e}, want {expected:.6e}"
            );
        }
    }

    #[test]
    fn unit_grading_coefficient_uses_the_exact_logarithmic_limit() {
        let cap = DepletionCap::new(10e-12, 0.7, 1.0, 0.5);
        for voltage in [-2.0, -0.5, 0.1] {
            let (charge, capacitance) = depletion_charge(&cap, voltage);
            let x = 1.0 - voltage / cap.vj;
            let expected_charge = -cap.cj0 * cap.vj * x.ln();
            let expected_capacitance = cap.cj0 / x;
            assert!((charge - expected_charge).abs() <= 8.0 * Value::EPSILON * charge.abs());
            assert!(
                (capacitance - expected_capacitance).abs()
                    <= 8.0 * Value::EPSILON * capacitance.abs()
            );
        }
    }

    #[test]
    fn retained_depletion_branches_preserve_finite_charge_when_c_phi_overflows() {
        let cap = DepletionCap::new(1e150, 1e200, 0.5, 0.5);
        let none = DepletionCap::none();
        for device in [
            NonlinearDeviceInstance::diode(0, 1, 0.0, 1.0).with_junction_caps(cap, none, 0.0),
            NonlinearDeviceInstance::njfet(1, 0, 1, -2.0, 1e-3, 0.0, 0.0)
                .with_junction_caps(cap, none, 0.0),
            NonlinearDeviceInstance::pjfet(1, 0, 1, -2.0, 1e-3, 0.0, 0.0)
                .with_junction_caps(cap, none, 0.0),
            NonlinearDeviceInstance::nmos(1, 1, 1, 0, 0.7, 2e-5, 0.0)
                .with_bulk_junctions(cap, none, 0.0, 0.0),
            NonlinearDeviceInstance::pmos(1, 1, 1, 0, 0.7, 2e-5, 0.0)
                .with_bulk_junctions(cap, none, 0.0, 0.0),
        ] {
            for v in [-0.5, 0.0, 0.5] {
                let mut charge = [0.0; 2];
                let mut jacobian = [[0.0; 2]; 2];
                for (node, q) in device.charge(&[v, 0.0]) {
                    charge[node] += q;
                }
                for ((row, column), c) in device.charge_jacobian(&[v, 0.0]) {
                    jacobian[row][column] += c;
                }
                // Phi is so large that the nonlinear correction is below an
                // ulp: each branch is C*V, with opposite terminal injections.
                for node in 0..2 {
                    let sign = if node == 0 { 1.0 } else { -1.0 };
                    assert!((charge[node] + sign * 1e150 * v).abs() <= 1e136);
                    assert!((jacobian[node][node] - 1e150).abs() <= 1e136);
                    assert!((jacobian[node][1 - node] + 1e150).abs() <= 1e136);
                }
            }
        }
    }

    #[test]
    fn retained_charge_parameter_boundaries_are_preserved_and_accepted() {
        let primary = DepletionCap::new(0.0, Value::MIN_POSITIVE, 0.0, 0.0);
        let secondary = DepletionCap::new(Value::from_bits(1), 1.0, 1.0, 0.999_999_999_999);
        assert_eq!(primary.cj0.to_bits(), 0.0_f64.to_bits());
        assert_eq!(primary.vj.to_bits(), Value::MIN_POSITIVE.to_bits());
        assert_eq!(primary.m.to_bits(), 0.0_f64.to_bits());
        assert_eq!(primary.fc.to_bits(), 0.0_f64.to_bits());
        assert_eq!(secondary.cj0.to_bits(), Value::from_bits(1).to_bits());
        assert_eq!(secondary.m.to_bits(), 1.0_f64.to_bits());

        let transit_time = Value::from_bits(1);
        let diode = NonlinearDeviceInstance::diode(0, 0, 0.0, 1.0).with_junction_caps(
            primary,
            secondary,
            transit_time,
        );
        assert_eq!(diode.params.tt_f.to_bits(), transit_time.to_bits());

        let intrinsic_gate = Value::from_bits(1);
        let mos = NonlinearDeviceInstance::nmos(0, 0, 0, 0, 0.7, 0.0, 0.0)
            .with_intrinsic_gate(intrinsic_gate);
        assert_eq!(mos.params.cox_wl.to_bits(), intrinsic_gate.to_bits());

        let mut solver = HbSolver::new(HbConfig::new(1.0e6).with_harmonics(1), 1);
        solver.add_nonlinear_device(diode);
        solver.add_nonlinear_device(mos);
        solver
            .validate_nonlinear_device_parameters()
            .expect("exact retained boundary values are valid");
    }

    /// Level-1 channel-length modulation applies in triode and saturation;
    /// the drain current must be continuous across the region boundary.
    #[test]
    fn mosfet_current_is_continuous_across_the_saturation_boundary() {
        let nmos = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2e-5, 0.08);
        let vov = 1.3; // vgs = 2.0
        for eps in [1e-9, 1e-6] {
            let below = nmos.evaluate(&[vov - eps, 2.0, 0.0, 0.0]);
            let above = nmos.evaluate(&[vov + eps, 2.0, 0.0, 0.0]);
            let id_below: Value = below.iter().filter(|(n, _)| *n == 2).map(|(_, c)| c).sum();
            let id_above: Value = above.iter().filter(|(n, _)| *n == 2).map(|(_, c)| c).sum();
            assert!(
                (id_below - id_above).abs() <= 1e-6 * id_below.abs().max(1e-12),
                "drain current must be continuous at the triode/saturation boundary: {id_below:.9e} vs {id_above:.9e}"
            );
        }
    }
}
