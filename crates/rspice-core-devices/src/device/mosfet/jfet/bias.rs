//! Bias limiting, gate leakage, temperature, and operating-point helpers.

use super::super::dual::Dual;
use super::*;

const NG_REFTEMP: Value = 300.15;

/// The gate saturation-current temperature exponent QSPICE gives a level-1
/// JFET that names no `XTI`.
const QSPICE_GATE_XTI: Value = 3.0;

/// The activation energy QSPICE scales a level-1 JFET gate's IS with (eV);
/// it reads no `EG`.
const QSPICE_GATE_EG: Value = 1.11;

/// The two parallel gate-leakage diodes of an HFET: their saturation currents
/// and the matching ideality factors. A saturation current paired with the
/// wrong ideality factor is a different diode, so the four terms travel as one
/// record.
#[derive(Clone, Copy)]
pub(super) struct HfetGateDiodePair {
    pub is1: Value,
    pub is2: Value,
    pub m1: Value,
    pub m2: Value,
}

/// The current of a gate junction against its voltage, at one temperature.
#[derive(Debug, Clone, Copy)]
pub(super) struct GateLaw {
    saturation: Value,
    /// `N` thermal voltages.
    thermal: Value,
    /// The conductance loaded beside the junction.
    gmin: Value,
    /// ngspice replaces the reverse exponential below -3 thermal voltages.
    reverse_tail: bool,
}

impl GateLaw {
    /// The current at `v_ak`, and its slope.
    #[inline]
    pub(super) fn at(&self, v_ak: Value) -> (Value, Value) {
        let Self {
            saturation,
            thermal,
            gmin,
            reverse_tail,
        } = *self;
        let (i, g) = if reverse_tail && v_ak < -3.0 * thermal {
            // ngspice `jfetload.c` reverse-bias asymptote:
            // arg = (3*vt/(v*e))^3
            let mut arg = 3.0 * thermal / (v_ak * std::f64::consts::E);
            arg = arg * arg * arg;
            (
                -saturation * (1.0 + arg) + gmin * v_ak,
                saturation * 3.0 * arg / v_ak + gmin,
            )
        } else {
            // QSPICE and LTspice retain the exponential reverse slope.
            // Limit only the forward exponent outside pnjlim/fetlim regimes.
            let argument = (v_ak / thermal).clamp(Value::NEG_INFINITY, 80.0);
            let exp_term = argument.exp();
            let excess = if !reverse_tail && argument.abs() < 1e-5 {
                argument.exp_m1()
            } else {
                exp_term - 1.0
            };
            (
                saturation * excess + gmin * v_ak,
                saturation * exp_term / thermal + gmin,
            )
        };
        if i.is_finite() && g.is_finite() {
            (i, g.max(gmin))
        } else {
            (gmin * v_ak, gmin)
        }
    }
}

/// jfetload.c's limiter of the two gate junctions, at one temperature.
#[derive(Debug, Clone, Copy)]
pub(super) struct GateLimiter {
    thermal: Value,
    critical: Value,
    /// The temperature-mapped threshold.
    threshold: Value,
}

impl GateLimiter {
    /// The polarity-normalized gate-source and gate-drain voltages `new`,
    /// limited against those of the previous iterate, `old`.
    #[inline]
    pub(super) fn limited(&self, new: [Value; 2], old: [Value; 2]) -> [Value; 2] {
        std::array::from_fn(|junction| {
            let old = old[junction];
            let held = Jfet::pnjlim(new[junction], old, self.thermal, self.critical);
            dev_fetlim(held, old, self.threshold)
        })
    }
}

/// The channel of the level-1 transistor, at one temperature.
#[derive(Debug, Clone, Copy)]
pub(super) struct ChannelLaw {
    polarity: Value,
    beta: Value,
    threshold: Value,
    lambda: Value,
    doping_tail: Value,
    /// The doping tail's factor, from the model's PB and VTO (jfettemp.c).
    tail_factor: Value,
}

impl ChannelLaw {
    /// The drain current and its slopes against `vgs` and `vds`.
    #[inline]
    pub(super) fn at(&self, vgs: Value, vds: Value) -> (Value, Value, Value) {
        let (cdrain, gm, gds) = Jfet::sydney_channel(
            self.polarity * vgs,
            self.polarity * vds,
            self.beta,
            self.threshold,
            self.lambda,
            self.doping_tail,
            self.tail_factor,
        );
        (self.polarity * cdrain, gm, gds)
    }
}

impl Jfet {
    /// Shared ngspice jfettemp.c/jfet2temp.c junction mapping. Temperatures
    /// are already resolved Kelvin values; TEMP/DTEMP and geometry belong to
    /// the caller. Returns (junction potential, zero-bias CGS, zero-bias CGD).
    pub(super) fn ngspice_junction_capacitance_at(
        &self,
        temp: Value,
        tnom: Value,
    ) -> (Value, Value, Value) {
        let crate::constants::PhysicalConstants {
            boltzmann,
            electron_charge: charge,
            thermal_voltage_per_kelvin: k_over_q,
        } = self.physical_constants;
        let vtnom = k_over_q * tnom;
        let fact1 = tnom / NG_REFTEMP;
        let kt1 = boltzmann * tnom;
        let egfet1 = 1.16 - (7.02e-4 * tnom * tnom) / (tnom + 1108.0);
        let arg1 = -egfet1 / (kt1 + kt1) + 1.115_087_7 / (boltzmann * (NG_REFTEMP + NG_REFTEMP));
        let pbfact1 = -2.0 * vtnom * (1.5 * fact1.ln() + charge * arg1);
        let pbo = (self.params.pb - pbfact1) / fact1;
        let gmaold = (self.params.pb - pbo) / pbo;
        let cjfact = 1.0 / (1.0 + 0.5 * (4.0e-4 * (tnom - NG_REFTEMP) - gmaold));
        let mut t_cgs = self.params.cgs * cjfact;
        let mut t_cgd = self.params.cgd * cjfact;

        let vt = temp * k_over_q;
        let fact2 = temp / NG_REFTEMP;
        let kt = boltzmann * temp;
        let egfet = 1.16 - (7.02e-4 * temp * temp) / (temp + 1108.0);
        let arg = -egfet / (kt + kt) + 1.115_087_7 / (boltzmann * (NG_REFTEMP + NG_REFTEMP));
        let pbfact = -2.0 * vt * (1.5 * fact2.ln() + charge * arg);
        let t_gate_pot = fact2 * pbo + pbfact;
        let gmanew = (t_gate_pot - pbo) / pbo;
        let cjfact1 = 1.0 + 0.5 * (4.0e-4 * (temp - NG_REFTEMP) - gmanew);
        t_cgs *= cjfact1;
        t_cgd *= cjfact1;
        (t_gate_pot, t_cgs, t_cgd)
    }

    /// Level-1 operating `(threshold, beta, gate saturation current)` at a
    /// resolved temperature, before area and multiplicity, by the law of the
    /// simulator the dialect follows: QSPICE's (see
    /// [`Self::set_qspice_temperature_law`]) or ngspice's jfettemp.c (IS
    /// through EG, N and an authored XTI; VTO through VTOTC else TCV; BETA
    /// through BETATCE else BEX).
    pub(super) fn level1_temperature_terms(&self, temp: Value) -> (Value, Value, Value) {
        let p = &self.params;
        let tnom = if p.tnom.is_finite() && p.tnom > 0.0 {
            p.tnom
        } else {
            NG_REFTEMP
        };
        let temp = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            tnom
        };
        let delta = temp - tnom;
        if self.qspice_temperature_law {
            let ratio = temp / tnom;
            let threshold = p.vto + p.vtotc.unwrap_or(0.0) * delta;
            let beta = p.beta * 1.01_f64.powf(p.betatce.unwrap_or(0.0) * delta);
            let vtn = temp * self.physical_constants.thermal_voltage_per_kelvin * p.n;
            let xti = p.xti.unwrap_or(QSPICE_GATE_XTI);
            let saturation =
                p.is * ((ratio - 1.0) * QSPICE_GATE_EG / vtn).exp() * ratio.powf(xti / p.n);
            return (threshold, beta, saturation);
        }
        let threshold = match p.vtotc {
            Some(vtotc) => p.vto + vtotc * delta,
            None => p.vto - p.tcv * delta,
        };
        let beta = match p.betatce {
            Some(betatce) => p.beta * 1.01_f64.powf(betatce * delta),
            None => p.beta * (temp / tnom).powf(p.bex),
        };
        let ratio1 = temp / tnom - 1.0;
        let vtn = temp * self.physical_constants.thermal_voltage_per_kelvin * p.n;
        let mut saturation = p.is * (ratio1 * p.eg / vtn).exp();
        if let Some(xti) = p.xti {
            saturation *= (ratio1 + 1.0).powf(xti);
        }
        (threshold, beta, saturation)
    }

    /// Thermal voltage at given temperature
    pub(super) fn thermal_voltage(&self, temp: Value) -> Value {
        self.physical_constants.boltzmann * temp / self.physical_constants.electron_charge
    }

    /// Take the physical constants of the simulator the dialect follows.
    #[doc(hidden)]
    pub fn set_physical_constants(&mut self, constants: crate::constants::PhysicalConstants) {
        self.physical_constants = constants;
        self.eval_valid = false;
    }

    /// The physical constants the junction and channel laws read.
    #[doc(hidden)]
    pub fn physical_constants(&self) -> crate::constants::PhysicalConstants {
        self.physical_constants
    }

    /// Scale a level-1 gate's IS, VTO and BETA with temperature by QSPICE's
    /// law instead of ngspice's: IS by `exp((T/TNOM - 1)·1.11/(N·Vt))` and
    /// `(T/TNOM)^(XTI/N)` with XTI 3 unless the card names one, VTO by VTOTC
    /// and BETA by BETATCE. QSPICE reads no `EG`, `TCV` or `BEX` on a JFET
    /// (it warns that it ignores them), and LTspice 26.1.1 runs the same
    /// law. ngspice-46 scales IS by `exp((T/TNOM - 1)·EG/(N·Vt))` and an
    /// authored XTI alone, `(T/TNOM)^XTI`. The gate IS that a forward drop
    /// of 0.5 mA per junction gives at 127 C (TNOM 27, IS=1e-14) is:
    ///
    /// | card             | QSPICE            | ngspice-46        |
    /// |------------------|-------------------|-------------------|
    /// | N=1              | 1.0773873317e-9   | 4.5469484009e-10  |
    /// | N=2              | 3.2823578919e-12  | 2.1323574796e-12  |
    /// | N=2 XTI=5        | 4.3759304030e-12  | 8.9801249905e-12  |
    /// | N=1 XTI=0        | 4.5469318398e-10  | 4.5469484009e-10  |
    /// | N=1 EG=0.8       | 1.0773873317e-9   | 2.2746537086e-11  |
    ///
    /// each within 1.1e-9 of its own law. The engine sets it in the default
    /// dialect.
    #[doc(hidden)]
    pub fn set_qspice_temperature_law(&mut self, enabled: bool) {
        self.qspice_temperature_law = enabled;
        self.eval_valid = false;
    }

    /// Use QSPICE's exponential level-1 gate junctions and GMIN/10 times M from the
    /// gate to whichever of source and drain acts as the source, and none
    /// across the junctions, in DC and transient; AC loads none. With GMIN
    /// at 1e-9 and the gate 1 V below both, QSPICE draws 1.0e-10 A at the
    /// gate, all of it from the source, and 2.0e-10 A at M=2 or 1.0e-10 A
    /// at AREA=3; with VDS=-1 V it comes from the drain; its AC gate
    /// admittance is the junctions' 1.25e-45 S. ngspice loads GMIN across
    /// each junction, 2.0e-9 A here. The engine sets it in the default
    /// dialect.
    #[doc(hidden)]
    pub fn set_qspice_gate_gmin(&mut self, enabled: bool) {
        self.qspice_gate_gmin = enabled;
        self.eval_valid = false;
    }

    #[doc(hidden)]
    pub fn set_ngspice_hfet_compatibility(&mut self, enabled: bool) {
        self.ngspice_hfet = enabled;
        self.set_hfet_legacy_inverse_active(false);
        self.eval_valid = false;
    }

    #[inline]
    fn uses_native_gate(&self) -> bool {
        self.qspice_gate_gmin && self.params.channel_model == JfetChannelModel::ShichmanHodges
    }

    /// The conductance QSPICE loads from a level-1 gate to the acting
    /// source, or zero where [`Self::set_qspice_gate_gmin`] does not apply.
    #[inline]
    pub(super) fn qspice_gate_gmin(&self) -> Value {
        if self.uses_native_gate() {
            self.junction_gmin.max(0.0) * self.m / 10.0
        } else {
            0.0
        }
    }

    #[inline]
    pub(super) fn drain_acts_as_source(&self, vds: Value) -> bool {
        self.jfet_type.polarity() * vds < 0.0
    }

    /// Gate shunt in the operating-point Jacobian that AC omits.
    #[doc(hidden)]
    pub fn dc_only_gate_shunt(&self, solution: &[Value]) -> Option<(NodeId, NodeId, Value)> {
        let leak = self.qspice_gate_gmin();
        if leak <= 0.0 {
            return None;
        }
        let [vd, _, vs] = self.bias_terminals_at(solution);
        let other = if self.drain_acts_as_source(vd - vs) {
            self.drain
        } else {
            self.source
        };
        (other != self.gate).then_some((self.gate, other, leak))
    }

    #[inline]
    pub(super) fn junction_scale(&self) -> Value {
        self.area * self.m
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_analysis_temperature(&mut self, temp: Value) {
        if temp.is_finite() && temp > 0.0 {
            self.analysis_temp = temp;
            self.eval_valid = false;
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn analysis_temperature(&self) -> Value {
        if self.analysis_temp.is_finite() && self.analysis_temp > 0.0 {
            self.analysis_temp
        } else if self.params.tnom.is_finite() && self.params.tnom > 0.0 {
            self.params.tnom
        } else {
            crate::constants::TEMP_REFERENCE
        }
    }

    /// Builder-resolved absolute instance temperature used by analyses that
    /// construct a compact JFET representation outside this device runtime.
    #[inline]
    #[doc(hidden)]
    pub fn resolved_instance_temperature(&self) -> Value {
        self.resolved_temperatures(self.analysis_temperature()).0
    }

    #[inline]
    pub(super) fn resolved_temperatures(&self, ambient: Value) -> (Value, Value, Value) {
        let mut base = if ambient.is_finite() && ambient > 0.0 {
            ambient
        } else if self.params.tnom.is_finite() && self.params.tnom > 0.0 {
            self.params.tnom
        } else {
            crate::constants::TEMP_REFERENCE
        };

        if let Some(temp) = self.instance_temp.filter(|v| v.is_finite() && *v > 0.0) {
            base = temp;
        } else {
            base += self.instance_dtemp;
        }
        if !base.is_finite() || base <= 0.0 {
            base = if self.params.tnom.is_finite() && self.params.tnom > 0.0 {
                self.params.tnom
            } else {
                crate::constants::TEMP_REFERENCE
            };
        }

        let ts = self
            .instance_ts
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(base);
        let td = self
            .instance_td
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(base);

        (base, ts, td)
    }

    /// Derive Xyce's native LEVEL=1 JFET temperature state for an ambient
    /// analysis temperature, including instance `TEMP`/`DTEMP` resolution.
    #[inline]
    pub(super) fn xyce_jfet1_temperature_terms(&self, ambient: Value) -> XyceJfet1TemperatureTerms {
        let (temperature, _, _) = self.resolved_temperatures(ambient);
        self.xyce_jfet1_temperature_terms_at(temperature)
    }

    /// Mirror Xyce 7.10 `N_DEV_JFET.C::Instance::updateTemperature()` at an
    /// already-resolved device temperature.
    pub(super) fn xyce_jfet1_temperature_terms_at(
        &self,
        temperature: Value,
    ) -> XyceJfet1TemperatureTerms {
        use crate::constants::{PhysicalConstants, TEMP_REFERENCE};

        const XYCE_K_BOLTZMANN: Value = PhysicalConstants::XYCE_7_10.boltzmann;
        const XYCE_Q_ELECTRON: Value = PhysicalConstants::XYCE_7_10.electron_charge;

        const SILICON_BANDGAP_REFERENCE: Value = 1.115_087_7;
        const SILICON_BANDGAP_ZERO_KELVIN: Value = 1.16;
        const SILICON_BANDGAP_TEMPERATURE_COEFFICIENT: Value = 7.02e-4;
        const SILICON_BANDGAP_TEMPERATURE_OFFSET: Value = 1108.0;
        const JUNCTION_POTENTIAL_TEMPERATURE_COEFFICIENT: Value = 4.0e-4;

        let tnom = if self.params.tnom.is_finite() && self.params.tnom > 0.0 {
            self.params.tnom
        } else {
            TEMP_REFERENCE
        };
        let temperature = if temperature.is_finite() && temperature > 0.0 {
            temperature
        } else {
            tnom
        };
        let model_junction_potential = if self.params.pb.is_finite() && self.params.pb > 0.0 {
            self.params.pb
        } else {
            Value::MIN_POSITIVE
        };
        let k_over_q = XYCE_K_BOLTZMANN / XYCE_Q_ELECTRON;

        let nominal_thermal_voltage = tnom * k_over_q;
        let nominal_reference_ratio = tnom / TEMP_REFERENCE;
        let nominal_thermal_energy = XYCE_K_BOLTZMANN * tnom;
        let nominal_bandgap = SILICON_BANDGAP_ZERO_KELVIN
            - SILICON_BANDGAP_TEMPERATURE_COEFFICIENT * tnom * tnom
                / (tnom + SILICON_BANDGAP_TEMPERATURE_OFFSET);
        let nominal_bandgap_argument = -nominal_bandgap / (2.0 * nominal_thermal_energy)
            + SILICON_BANDGAP_REFERENCE / (2.0 * XYCE_K_BOLTZMANN * TEMP_REFERENCE);
        let nominal_potential_correction = -2.0
            * nominal_thermal_voltage
            * (1.5 * nominal_reference_ratio.ln() + XYCE_Q_ELECTRON * nominal_bandgap_argument);
        let zero_kelvin_junction_potential =
            (model_junction_potential - nominal_potential_correction) / nominal_reference_ratio;
        let safe_zero_kelvin_junction_potential =
            if zero_kelvin_junction_potential.abs() > Value::MIN_POSITIVE {
                zero_kelvin_junction_potential
            } else {
                Value::MIN_POSITIVE.copysign(zero_kelvin_junction_potential)
            };
        let nominal_gamma = (model_junction_potential - zero_kelvin_junction_potential)
            / safe_zero_kelvin_junction_potential;
        let nominal_capacitance_denominator = 1.0
            + 0.5
                * (JUNCTION_POTENTIAL_TEMPERATURE_COEFFICIENT * (tnom - TEMP_REFERENCE)
                    - nominal_gamma);
        let nominal_capacitance_factor = if nominal_capacitance_denominator.is_finite()
            && nominal_capacitance_denominator.abs() > Value::MIN_POSITIVE
        {
            nominal_capacitance_denominator.recip()
        } else {
            1.0
        };

        let thermal_voltage = temperature * k_over_q;
        let temperature_reference_ratio = temperature / TEMP_REFERENCE;
        let temperature_ratio_delta = temperature / tnom - 1.0;
        let saturation_scale = (temperature_ratio_delta * 1.11 / thermal_voltage).exp();
        let geometry_scale = self.junction_scale().max(0.0);
        let model_saturation_current = self.params.is.max(0.0);
        let saturation_current = model_saturation_current * saturation_scale * geometry_scale;

        let thermal_energy = XYCE_K_BOLTZMANN * temperature;
        let bandgap = SILICON_BANDGAP_ZERO_KELVIN
            - SILICON_BANDGAP_TEMPERATURE_COEFFICIENT * temperature * temperature
                / (temperature + SILICON_BANDGAP_TEMPERATURE_OFFSET);
        let bandgap_argument = -bandgap / (2.0 * thermal_energy)
            + SILICON_BANDGAP_REFERENCE / (2.0 * XYCE_K_BOLTZMANN * TEMP_REFERENCE);
        let potential_correction = -2.0
            * thermal_voltage
            * (1.5 * temperature_reference_ratio.ln() + XYCE_Q_ELECTRON * bandgap_argument);
        let raw_junction_potential =
            temperature_reference_ratio * zero_kelvin_junction_potential + potential_correction;
        let junction_potential =
            if raw_junction_potential.is_finite() && raw_junction_potential > Value::MIN_POSITIVE {
                raw_junction_potential
            } else {
                Value::MIN_POSITIVE
            };
        let temperature_gamma = (junction_potential - zero_kelvin_junction_potential)
            / safe_zero_kelvin_junction_potential;
        let temperature_capacitance_factor = 1.0
            + 0.5
                * (JUNCTION_POTENTIAL_TEMPERATURE_COEFFICIENT * (temperature - TEMP_REFERENCE)
                    - temperature_gamma);
        let capacitance_factor = nominal_capacitance_factor * temperature_capacitance_factor;
        let gate_source_capacitance =
            (self.params.cgs * capacitance_factor * geometry_scale).max(0.0);
        let gate_drain_capacitance =
            (self.params.cgd * capacitance_factor * geometry_scale).max(0.0);

        // Xyce caps FC at 0.95 before deriving its fixed, square-root
        // depletion-capacitance continuation coefficients.
        let forward_bias_coefficient = self.params.fc.min(0.95);
        let log_one_minus_fc = (1.0 - forward_bias_coefficient).ln();
        let depletion_denominator = (1.5 * log_one_minus_fc).exp();
        let depletion_linear_factor = 1.0 - 1.5 * forward_bias_coefficient;
        let depletion_transition_voltage = forward_bias_coefficient * junction_potential;
        let depletion_charge_at_transition =
            2.0 * junction_potential * (1.0 - (0.5 * log_one_minus_fc).exp());
        let critical_voltage = if saturation_current.is_finite() && saturation_current > 0.0 {
            thermal_voltage
                * (thermal_voltage / (core::f64::consts::SQRT_2 * saturation_current)).ln()
        } else {
            Value::INFINITY
        };

        XyceJfet1TemperatureTerms {
            thermal_voltage,
            saturation_current,
            junction_potential,
            gate_source_capacitance,
            gate_drain_capacitance,
            depletion_transition_voltage,
            depletion_charge_at_transition,
            depletion_denominator,
            depletion_linear_factor,
            critical_voltage,
        }
    }

    /// Xyce LEVEL=1 gate-junction current and conductance at an
    /// already-resolved device temperature.
    #[inline]
    pub(super) fn xyce_jfet1_junction_terms(
        &self,
        voltage: Value,
        terms: XyceJfet1TemperatureTerms,
    ) -> (Value, Value) {
        let gmin = if self.junction_gmin.is_finite() {
            self.junction_gmin.max(0.0) * self.m
        } else {
            0.0
        };
        if voltage <= -5.0 * terms.thermal_voltage {
            let conductance = -terms.saturation_current / voltage + gmin;
            (conductance * voltage, conductance)
        } else {
            let exponential = (voltage / terms.thermal_voltage).exp();
            let conductance = terms.saturation_current * exponential / terms.thermal_voltage + gmin;
            let current = terms.saturation_current * (exponential - 1.0) + gmin * voltage;
            (current, conductance)
        }
    }

    /// Level-1 gate junctions at the resolved temperature. The native
    /// acting-source shunt is separate from both junctions.
    pub(super) fn gate_law(&self, temp: Value) -> GateLaw {
        let native = self.uses_native_gate();
        let gmin = if native {
            0.0
        } else {
            self.junction_gmin * self.m
        };
        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            self.params.tnom.max(1.0)
        };
        let nvt = (self.params.n.max(1e-12) * self.thermal_voltage(temp_k)).max(1e-12);
        let model_isat = if matches!(self.params.channel_model, JfetChannelModel::ShichmanHodges) {
            self.level1_temperature_terms(temp_k).2
        } else {
            self.params.is
        };
        GateLaw {
            saturation: (model_isat * self.junction_scale()).max(0.0),
            thermal: nvt,
            gmin,
            reverse_tail: !native,
        }
    }

    #[inline]
    pub(super) fn coupled_hfet_gate(&self) -> bool {
        matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && self.params.hfet_level >= 5
            && self.params.hfet_gatemod
    }

    #[inline]
    pub(super) fn hfet_gate_geometry_scale(&self) -> Value {
        let w = self.width.max(1e-12);
        let l = self.length.max(1e-12);
        // Gate leakage, its series resistance and its limiting voltage are
        // per channel. Parallel copies scale the completed terminal currents.
        (0.5 * w * l * self.area.max(0.0)).max(0.0)
    }

    /// ngspice HFET helper (`hfetload.c:diode`) used by `leak()`.
    fn hfet_diode_aux(u: Dual<1>) -> Dual<1> {
        const U0: Value = -2.303;
        const A: Value = 2.221;
        const B: Value = 6.804;
        const C: Value = 1.685;

        let it = if u.value <= U0 {
            let expu = u.exp();
            expu * (1.0 - expu)
        } else {
            let b = 0.5 * (u - U0);
            u + A * ((U0 - u) / B).exp() - (b + (b * b + 0.25 * C * C).sqrt()).ln()
        };
        let it = if it.value.is_finite() && it.value > 1e-30 {
            it
        } else {
            Dual::constant(1e-30)
        };
        let ut = it + it.ln();
        let b = u - ut;
        let c = 1.0 + it;
        it * (1.0 + b / c + 0.5 * b * b / (c * c * c))
    }

    /// ngspice HFET Schottky branch model (`hfetload.c:leak`).
    fn hfet_leak(
        &self,
        vt: Value,
        v: Value,
        rs: Value,
        diodes: HfetGateDiodePair,
    ) -> (Value, Value) {
        let HfetGateDiodePair { is1, is2, m1, m2 } = diodes;
        let vt1 = (vt * m1).max(1e-18);
        let vt2 = (vt * m2).max(1e-18);
        let rs = rs.max(0.0);
        let is1 = is1.max(0.0);
        let is2 = is2.max(0.0);
        let gmin = self.junction_gmin.max(1e-30);

        if v > -10.0 * vt1 {
            // The reference takes just one correction from the approximate
            // diode currents. Differentiate that actual function of V, since
            // the implicit diode equation need not yet hold at this current.
            let v = Dual::<1>::variable(v, 0);
            let vteff = (vt1 + vt2).max(1e-18);
            let msum = (m1 + m2).max(1e-18);
            let ratio = if is2 > 0.0 { is1 / is2 } else { 0.0 };
            let iseff = if is1 > 0.0 && is2 > 0.0 && ratio.is_finite() && ratio > 0.0 {
                is2 * ratio.powf(m1 / msum)
            } else {
                0.0
            };

            let (iaprox1, iaprox2) = if rs > 0.0 {
                let rsis1 = (rs * is1).max(1e-30);
                let rsiseff = (rs * iseff).max(1e-30);
                let u1 = (v + rs * is1) / vt1 + (rsis1 / vt1).ln();
                let u2 = (v + rs * iseff) / vteff + (rsiseff / vteff).ln();
                let i1 = vt1 * Self::hfet_diode_aux(u1) / rs - is1;
                let i2 = vteff * Self::hfet_diode_aux(u2) / rs - iseff;
                (i1, i2)
            } else {
                (
                    is1 * ((v / vt1).exp() - 1.0),
                    iseff * ((v / vteff).exp() - 1.0),
                )
            };

            let iaprox = if iaprox1.value * iaprox2.value != 0.0 {
                1.0 / (1.0 / iaprox1 + 1.0 / iaprox2)
            } else {
                0.5 * (iaprox1 + iaprox2)
            };

            let dvdi0 =
                rs + vt1 / (iaprox + is1).max_const(1e-30) + vt2 / (iaprox + is2).max_const(1e-30);
            let v0 =
                rs * iaprox + vt1 * (iaprox / is1 + 1.0).ln() + vt2 * (iaprox / is2 + 1.0).ln();
            let current = (iaprox + (v - v0) / dvdi0).max_const(-is1) * 0.99999;
            let il = current.value;
            let slope = current.derivative[0];
            let gl = if self.ngspice_hfet || !slope.is_finite() {
                // The implicit slope also provides a finite fallback if the
                // intermediate derivative overflows near an asymptote.
                1.0 / (rs + vt1 / (il + is1).max(1e-30) + vt2 / (il + is2).max(1e-30))
            } else {
                slope
            };
            let il = if il.is_finite() { il } else { -is1 };
            let gl = if gl.is_finite() { gl } else { gmin };
            (il, gl)
        } else {
            let gl = gmin;
            let il = gl * v - is1;
            (il, gl)
        }
    }

    /// Generation-recombination current and its derivative. For I = G v exp(a)
    /// with a = -v DEL/Vt the product rule gives G exp(a) (1 + a). Once
    /// clipped, the exponential no longer varies with bias.
    fn hfet_generation_branch(&self, v: Value, vt: Value, g: Value) -> (Value, Value) {
        let arg = -v * self.params.hfet_del / vt;
        let limited = arg.clamp(-80.0, 80.0);
        let exp = limited.exp();
        let slope = if self.ngspice_hfet {
            // mesaload.c, hfetload.c and hfet2load.c use the opposite sign.
            1.0 - limited
        } else if arg == limited {
            1.0 + arg
        } else {
            1.0
        };
        (g * v * exp, g * exp * slope)
    }

    /// HFET1 gate branch current + conductance for internal gate-source/drain voltage.
    pub(super) fn hfet_gate_branch(
        &self,
        v_int: Value,
        temp: Value,
        diodes: HfetGateDiodePair,
        rg: Value,
    ) -> (Value, Value) {
        let HfetGateDiodePair {
            is1: js1,
            is2: js2,
            m1,
            m2,
        } = diodes;
        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            self.params.tnom.max(1.0)
        };
        let vt = self.thermal_voltage(temp_k).max(1e-12);
        let scale = self.hfet_gate_geometry_scale();
        let is1 = js1.max(0.0) * scale;
        let is2 = js2.max(0.0) * scale;

        let (mut il, mut gl) = if is1 > 0.0 && is2 > 0.0 {
            self.hfet_leak(
                vt,
                v_int,
                rg.max(0.0),
                HfetGateDiodePair {
                    is1,
                    is2,
                    m1: m1.max(1e-12),
                    m2: m2.max(1e-12),
                },
            )
        } else {
            (0.0, 0.0)
        };

        // ngspice HFET generation-recombination branch: GGRWL * v * exp(-v*DEL/vt)
        let ggrwl =
            self.params.hfet_ggr.max(0.0) * self.gate_generation_scale.clamp(0.0, 1.0) * scale;
        if ggrwl > 0.0 {
            let (current, conductance) = self.hfet_generation_branch(v_int, vt, ggrwl);
            il += current;
            gl += conductance;
        }

        if !il.is_finite() {
            il = 0.0;
        }
        if !gl.is_finite() {
            gl = 0.0;
        }
        (il, gl)
    }

    /// HFET2 gate current branch (`hfet2load.c`): JS Schottky plus GGR term.
    pub(super) fn hfet2_gate_branch(&self, v_int: Value, temp: Value) -> (Value, Value) {
        let temp_k = if temp.is_finite() && temp > 0.0 {
            temp
        } else {
            self.params.tnom.max(1.0)
        };
        let vt = self.thermal_voltage(temp_k).max(1e-12);
        let scale = self.hfet_gate_geometry_scale();
        let js_lw = self.params.hfet_js.max(0.0) * scale;
        let ggr_lw =
            self.params.hfet_ggr.max(0.0) * self.gate_generation_scale.clamp(0.0, 1.0) * scale;
        let vtn = (self.params.n.max(1e-12) * vt).max(1e-12);
        let exp_gate = Self::exp_limited(v_int / vtn);
        let (igen, ggen) = self.hfet_generation_branch(v_int, vt, ggr_lw);
        let current = js_lw * (exp_gate - 1.0) + igen;
        let conductance = js_lw * exp_gate / vtn + ggen;
        (
            if current.is_finite() { current } else { 0.0 },
            if !conductance.is_finite() {
                0.0
            } else if self.ngspice_hfet {
                conductance.max(0.0)
            } else {
                conductance
            },
        )
    }

    /// MESA gate branch approximation (`mesaload.c`): ASTAR Schottky + GGR + GMIN.
    pub(super) fn mesa_gate_branch(
        &self,
        v_int: Value,
        temp_k: Value,
        temp_source: Value,
    ) -> (Value, Value) {
        let vt = self.thermal_voltage(temp_k).max(1e-12);
        let nvt = (self.params.n.max(1e-12) * vt).max(1e-12);
        let csat = self.mesa_gate_csat(temp_k, temp_source);
        let ggrwl = self.params.hfet_ggr.max(0.0)
            * self.gate_generation_scale.clamp(0.0, 1.0)
            * 2.0
            * self.hfet_gate_geometry_scale()
            * (self.params.mesa_xchi * (temp_source - self.params.tnom)).exp();

        let expe = (v_int / nvt).clamp(-80.0, 80.0).exp();
        let (igen, ggen) = self.hfet_generation_branch(v_int, vt, ggrwl);
        let mut g = csat * expe / nvt + ggen + self.junction_gmin;
        let mut i = csat * (expe - 1.0) + igen + self.junction_gmin * v_int;
        if !i.is_finite() {
            i = 0.0;
        }
        if !g.is_finite() {
            g = self.junction_gmin;
        }
        (i, g)
    }

    #[inline]
    pub(super) fn node_voltage(voltages: &[Value], node: NodeId) -> Value {
        if node == 0 {
            0.0
        } else {
            voltages.get(node - 1).copied().unwrap_or(0.0)
        }
    }

    /// True when the deck marked this instance `OFF`.
    pub fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// Apply Xyce's global `DEVICE VOLTLIM` policy: `voltageLimiterFlag` gates
    /// the initJct seed and the gate-junction limiting of the JFET
    /// (N_DEV_JFET.C:1031, 1077) and the MESFET (N_DEV_MESFET.C:1010, 1056).
    /// An `OFF` instance still opens at zero bias, as every other family's
    /// does.
    #[doc(hidden)]
    pub fn set_voltage_limiting_enabled(&mut self, enabled: bool) {
        self.voltage_limiting = enabled;
    }

    /// The instance `IC=VDS,VGS` components, as far as the deck gave them.
    ///
    /// `jfetload.c:106-111` (and `mesload.c`, `hfetload.c`, `mesaload.c`
    /// identically) reads them only under
    /// `MODEINITJCT && MODETRANOP && MODEUIC`, so an ordinary operating point
    /// must ignore them.
    #[doc(hidden)]
    pub fn transient_initial_condition(&self) -> Option<(Option<Value>, Option<Value>)> {
        if self.initial_condition_vds.is_none() && self.initial_condition_vgs.is_none() {
            return None;
        }
        Some((self.initial_condition_vds, self.initial_condition_vgs))
    }

    #[doc(hidden)]
    pub fn uses_hfet_legacy_inverse_mode(&self) -> bool {
        // ngspice's local inverse flag persists across the entire device
        // loop. Otherwise a reversed channel must not affect its neighbors.
        self.ngspice_hfet
            && self.hfet_legacy_inverse_mode
            && matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && self.params.hfet_level >= 5
    }

    #[inline]
    #[doc(hidden)]
    pub fn internal_vds_limited_state(&self) -> Value {
        self.jfet_type.polarity() * self.vds
    }

    #[inline]
    #[doc(hidden)]
    pub fn internal_branch_state_voltages(&self) -> Option<(Value, Value, Value)> {
        if self.vgs.is_finite() && self.vds.is_finite() {
            let vgs = self.vgs;
            let vds = self.vds;
            let vgd = vgs - vds;
            Some((vgs, vgd, vds))
        } else {
            None
        }
    }

    #[inline]
    /// Cached operating-point values from the last accepted Newton
    /// solution: `(vgs, vds, ids, gm, gds, igs, igd)`.
    pub fn op_values(&self) -> (Value, Value, Value, Value, Value, Value, Value) {
        (
            self.vgs,
            self.vds,
            self.eval_ids,
            self.eval_gm,
            self.eval_gds,
            self.eval_igs,
            self.eval_igd,
        )
    }

    #[doc(hidden)]
    pub fn set_hfet_legacy_inverse_active(&mut self, active: bool) {
        let active = self.uses_hfet_legacy_inverse_mode() && active;
        if self.hfet_legacy_inverse_active != active {
            self.hfet_legacy_inverse_active = active;
            self.eval_valid = false;
            self.last_raw_vgs = Value::NAN;
            self.last_raw_vgd = Value::NAN;
            self.last_raw_vgs_prev = Value::NAN;
            self.last_raw_vgd_prev = Value::NAN;
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_model_order(&mut self, order: usize) {
        self.model_order = order;
    }

    #[inline]
    #[doc(hidden)]
    pub fn model_order(&self) -> usize {
        self.model_order
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_junction_gmin(&mut self, gmin: Value) {
        let gmin = if gmin.is_finite() && gmin > 0.0 {
            gmin
        } else {
            0.0
        };
        if self.junction_gmin != gmin {
            self.junction_gmin = gmin;
            self.eval_valid = false;
            self.last_raw_vgs = Value::NAN;
            self.last_raw_vgd = Value::NAN;
            self.last_raw_vgs_prev = Value::NAN;
            self.last_raw_vgd_prev = Value::NAN;
        }
    }

    /// The conductance the gate law loads beside each gate junction: the
    /// junction GMIN times the instance multiplier, or none where QSPICE's
    /// gate GMIN ([`Self::stamped_acting_source_gmin`]) takes its place.
    #[inline]
    #[doc(hidden)]
    pub fn stamped_junction_gmin(&self) -> Value {
        if self.qspice_gate_gmin() > 0.0 {
            0.0
        } else {
            self.junction_gmin * self.m
        }
    }

    /// The conductance the gate law loads from the gate to whichever of
    /// source and drain acts as the source: QSPICE's GMIN/10 times M where
    /// [`Self::set_qspice_gate_gmin`] applies, else none.
    #[inline]
    #[doc(hidden)]
    pub fn stamped_acting_source_gmin(&self) -> Value {
        self.qspice_gate_gmin()
    }

    #[inline]
    #[doc(hidden)]
    pub fn has_gate_generation_branch(&self) -> bool {
        let gate_model_active =
            matches!(self.params.hfet_level, 2..=4) || self.params.hfet_level >= 5;
        matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && gate_model_active
            && self.params.hfet_ggr.is_finite()
            && self.params.hfet_ggr > 0.0
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_gate_generation_scale(&mut self, scale: Value) {
        let scale = if scale.is_finite() {
            scale.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if (self.gate_generation_scale - scale).abs() > Value::EPSILON {
            self.gate_generation_scale = scale;
            self.eval_valid = false;
            self.last_raw_vgs = Value::NAN;
            self.last_raw_vgd = Value::NAN;
            self.last_raw_vgs_prev = Value::NAN;
            self.last_raw_vgd_prev = Value::NAN;
        }
    }

    #[inline]
    pub(super) fn matches_last_raw_branch_input(&self, vgs_raw: Value, vgd_raw: Value) -> bool {
        self.eval_valid
            && !self.limiter_applied
            && self.last_raw_vgs.is_finite()
            && self.last_raw_vgd.is_finite()
            && vgs_raw == self.last_raw_vgs
            && vgd_raw == self.last_raw_vgd
    }

    /// SPICE DEVpnjlim helper for Schottky/PN gate-junction limiting.
    ///
    /// This limits overly aggressive forward-bias updates before `fetlim`
    /// in MESA level-2..4 paths to match ngspice `mesaload.c` behavior.
    #[inline]
    pub(super) fn pnjlim(vnew: Value, vold: Value, vt: Value, vcrit: Value) -> Value {
        if !vnew.is_finite()
            || !vold.is_finite()
            || !vt.is_finite()
            || !vcrit.is_finite()
            || vt <= 0.0
        {
            return vnew;
        }

        // ngspice DEVpnjlim (devsup.c): forward limiting branch.
        if (vnew > vcrit) && ((vnew - vold).abs() > (vt + vt)) {
            if vold > 0.0 {
                let arg = (vnew - vold) / vt;
                if arg > 0.0 {
                    return vold + vt * (2.0 + (arg - 2.0).ln());
                }
                return vold - vt * (2.0 + (2.0 - arg).ln());
            }
            return vt * (vnew / vt).ln();
        }

        // ngspice DEVpnjlim negative-voltage clamp branch.
        if vnew < 0.0 {
            let arg = if vold > 0.0 {
                -vold - 1.0
            } else {
                2.0 * vold - 1.0
            };
            if vnew < arg {
                return arg;
            }
        }
        vnew
    }

    /// Xyce's legacy PN-junction limiter (`DeviceSupport::pnjlim`).
    ///
    /// Xyce's native JFET deliberately uses the original SPICE limiter, not
    /// the later ngspice variant with reverse-voltage limiting.
    #[inline]
    fn xyce_pnjlim(vnew: Value, vold: Value, vt: Value, vcrit: Value) -> Value {
        if !vnew.is_finite()
            || !vold.is_finite()
            || !vt.is_finite()
            || !vcrit.is_finite()
            || vt <= 0.0
        {
            return vnew;
        }
        crate::device::mosfet::xyce_pnjlim(vnew, vold, vt, vcrit)
    }

    /// Xyce's native FET limiter (`DeviceSupport::fetlim`).
    #[inline]
    fn xyce_fetlim(vnew: Value, vold: Value, vto: Value) -> Value {
        if !vnew.is_finite() || !vold.is_finite() || !vto.is_finite() {
            return vnew;
        }
        crate::device::mosfet::xyce_fetlim(vnew, vold, vto)
    }

    #[inline]
    pub(super) fn classic_gate_vcrit(&self, nvt: Value) -> Value {
        let isat = (self.params.is * self.junction_scale()).max(0.0);
        if isat > 0.0 && nvt > 0.0 {
            let arg = (nvt / (core::f64::consts::SQRT_2 * isat)).max(1.0);
            nvt * arg.ln()
        } else {
            1.0
        }
    }

    /// The MODEINITJCT startup bias both gate junctions take before any Newton
    /// iterate exists, in external terminal orientation.
    ///
    /// Every FET-family loader in ngspice (jfetload.c, jfet2load.c,
    /// hfetload.c, mesload.c, mesaload.c) writes the same pair of arms: an
    /// active instance starts at `vgs = vgd = -1`, and one the deck marked
    /// `OFF` starts at `vgs = vgd = 0`. Neither arm is gated on a
    /// compatibility mode, so the keyword applies under every dialect.
    #[inline]
    pub(super) fn ngspice_startup_branch_seed(&self, pol: Value) -> Value {
        if self.initial_off { 0.0 } else { -1.0 / pol }
    }

    #[inline]
    pub(super) fn classic_limited_branch_voltages(
        &self,
        vgs_new: Value,
        vgd_new: Value,
    ) -> (Value, Value) {
        let pol = self.jfet_type.polarity();
        if !pol.is_finite() || pol.abs() < 0.5 {
            return (vgs_new, vgd_new);
        }

        if !self.vgs.is_finite() || !self.vds.is_finite() {
            let seed = self.ngspice_startup_branch_seed(pol);
            return (seed, seed);
        }

        let old = [pol * self.vgs, pol * (self.vgs - self.vds)];
        let [vgs, vgd] = self
            .gate_limiter()
            .limited([pol * vgs_new, pol * vgd_new], old);
        (vgs / pol, vgd / pol)
    }

    /// What the card and the temperature settle of
    /// [`Self::classic_limited_branch_voltages`].
    pub(super) fn gate_limiter(&self) -> GateLimiter {
        let temp_k = self.analysis_temperature().max(1.0);
        let thermal = (self.params.n.max(1e-12) * self.thermal_voltage(temp_k)).max(1e-12);
        GateLimiter {
            thermal,
            critical: self.classic_gate_vcrit(thermal),
            threshold: self
                .level1_temperature_terms(self.resolved_instance_temperature())
                .0,
        }
    }

    /// Apply the exact Xyce LEVEL=1 JFET `pnjlim`/`fetlim` sequence.
    #[inline]
    pub(super) fn xyce_jfet1_limited_branch_voltages(
        &self,
        vgs_new: Value,
        vgd_new: Value,
    ) -> (Value, Value) {
        let polarity = self.jfet_type.polarity();
        if !polarity.is_finite() || polarity.abs() < 0.5 {
            return (vgs_new, vgd_new);
        }

        if !self.vgs.is_finite() || !self.vds.is_finite() {
            // Xyce treats the current branch voltages as their own history in
            // a no-history DC operating-point evaluation.
            return (vgs_new, vgd_new);
        }

        let terms = self.xyce_jfet1_temperature_terms(self.analysis_temperature());
        let vgs_old_internal = polarity * self.vgs;
        let vgd_old_internal = polarity * (self.vgs - self.vds);
        let mut vgs_internal = polarity * vgs_new;
        let mut vgd_internal = polarity * vgd_new;

        vgs_internal = Self::xyce_pnjlim(
            vgs_internal,
            vgs_old_internal,
            terms.thermal_voltage,
            terms.critical_voltage,
        );
        vgd_internal = Self::xyce_pnjlim(
            vgd_internal,
            vgd_old_internal,
            terms.thermal_voltage,
            terms.critical_voltage,
        );
        vgs_internal = Self::xyce_fetlim(vgs_internal, vgs_old_internal, self.params.vto);
        vgd_internal = Self::xyce_fetlim(vgd_internal, vgd_old_internal, self.params.vto);

        (vgs_internal / polarity, vgd_internal / polarity)
    }

    #[inline]
    fn mesa_gate_csat(&self, temp_k: Value, temp_source: Value) -> Value {
        let scale = self.hfet_gate_geometry_scale();
        let astar = self.params.mesa_astar.max(0.0);
        // TS sets the common barrier and generation rate. Each diode's
        // thermionic law then uses its own local junction temperature.
        let phib = (self.params.mesa_phib
            - self.params.mesa_phib1 * (temp_source - self.params.tnom))
            .max(0.0);
        let texp = (-phib / (self.physical_constants.boltzmann * temp_k))
            .clamp(-80.0, 80.0)
            .exp();
        0.5 * astar * temp_k * temp_k * texp * 2.0 * scale
    }

    #[inline]
    pub(super) fn mesa_gate_vcrit(&self, temp_k: Value, temp_source: Value, nvt: Value) -> Value {
        let csat = self.mesa_gate_csat(temp_k, temp_source);
        if csat > 0.0 && nvt > 0.0 {
            let arg = (nvt / (core::f64::consts::SQRT_2 * csat)).max(1.0);
            nvt * arg.ln()
        } else {
            1.0
        }
    }

    #[inline]
    pub(super) fn temperature_shape_scale(temp_k: Value, tf_k: Value) -> Value {
        if !temp_k.is_finite() || temp_k <= 0.0 || !tf_k.is_finite() || tf_k.abs() < 1e-18 {
            return 1.0;
        }
        (temp_k / tf_k.abs()).clamp(-80.0, 80.0).exp()
    }

    #[inline]
    pub(super) fn mesa_ac_lambda(&self, temp_k: Value, frequency_hz: Option<Value>) -> Value {
        let factor = 1.0 - temp_k / self.params.mesa_tlambda;
        let lambda_lo = self.params.lambda * factor;
        let lambda_hi = if self.params.mesa_lambdahf.is_finite() {
            self.params.mesa_lambdahf * factor
        } else {
            lambda_lo
        };
        let Some(frequency_hz) = frequency_hz.filter(|f| f.is_finite() && *f >= 0.0) else {
            return lambda_lo;
        };

        let transition = self.params.mesa_delfo.abs();
        if transition <= 0.0 {
            return lambda_lo;
        }

        let scale = Self::temperature_shape_scale(temp_k, self.params.mesa_tf);
        let flo = self.params.mesa_flo.max(0.0) * scale;
        let delf = transition * scale;
        lambda_lo + 0.5 * (lambda_hi - lambda_lo) * (1.0 + ((frequency_hz - flo) / delf).tanh())
    }

    #[inline]
    pub(super) fn hfet_ac_gds_scale(&self, temp_k: Value, frequency_hz: Value) -> Value {
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return 1.0;
        }
        if self.params.hfet_kappa == 0.0 {
            return 1.0;
        }
        let transition = self.params.hfet_delf_freq.abs();
        if transition <= 0.0 {
            return 1.0;
        }

        let scale = Self::temperature_shape_scale(temp_k, self.params.hfet_tf);
        let fgds = self.params.hfet_fgds.max(0.0) * scale;
        let delf = transition * scale;
        1.0 + 0.5 * self.params.hfet_kappa * (1.0 + ((frequency_hz - fgds) / delf).tanh())
    }

    #[doc(hidden)]
    pub fn hold_terminal_bias(&mut self, held: Option<([Value; 3], [Value; 2])>) {
        self.held_bias = held;
    }

    /// Preserve the imposed Vgs and Vds in source-relative coordinates
    /// when the absolute terminal voltages cannot represent the bias.
    #[doc(hidden)]
    #[inline]
    pub fn local_terminals(&self, raw: [Value; 3]) -> [Value; 3] {
        if let Some((anchor, [vgs, vds])) = self.held_bias
            && anchor == raw
        {
            [vds, vgs, 0.]
        } else {
            raw
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn bias_terminals_at(&self, voltages: &[Value]) -> [Value; 3] {
        self.local_terminals(
            [self.drain, self.gate, self.source].map(|n| Self::node_voltage(voltages, n)),
        )
    }

    /// Resolve branch voltages used for nonlinear stamping.
    ///
    /// A near-zero channel voltage can disappear from both gate biases.
    /// Only use this direct difference when both junctions are unlimited.
    #[inline]
    pub(super) fn direct_channel_vds(
        &self,
        vd: Value,
        vs: Value,
        vgs: Value,
        vgd: Value,
    ) -> Option<Value> {
        (matches!(
            self.params.channel_model,
            JfetChannelModel::ShichmanHodges
                | JfetChannelModel::XyceSydney
                | JfetChannelModel::ParkerSkellern
        ) && (vgs - vgd).abs() < 1e-7 * vgs.abs().max(vgd.abs()))
        .then_some(vd - vs)
    }

    /// Prefer the device state updated in `update()` (which may include
    /// HFET-specific limiting), and fall back to raw terminal differences if
    /// no state is available yet.
    #[inline]
    pub(super) fn state_or_raw_branch_voltages(&self, voltages: &[Value]) -> (Value, Value, Value) {
        if self.vgs.is_finite() && self.vds.is_finite() {
            let vgs = self.vgs;
            let vds = self.vds;
            let vgd = vgs - vds;
            return (vgs, vds, vgd);
        }

        let [vd, vg, vs] = self.bias_terminals_at(voltages);

        let vgs = vg - vs;
        let vgd = vg - vd;
        let vds = self
            .direct_channel_vds(vd, vs, vgs, vgd)
            .unwrap_or(vgs - vgd);
        (vgs, vds, vgd)
    }

    /// The gate-source and gate-drain voltages the limiter held a level-1
    /// transistor at, where the last iterate did not get its way: those its
    /// currents were linearized at.
    #[doc(hidden)]
    pub fn held_gate_voltages(&self) -> Option<(Value, Value)> {
        (self.params.channel_model == JfetChannelModel::ShichmanHodges
            && self.limiter_applied
            && self.vgs.is_finite()
            && self.vds.is_finite())
        .then_some((self.vgs, self.vgs - self.vds))
    }

    #[inline]
    pub(super) fn external_terminal_voltages(&self, voltages: &[Value]) -> (Value, Value) {
        (
            Self::node_voltage(voltages, self.external_drain),
            Self::node_voltage(voltages, self.external_source),
        )
    }

    /// HFET branch-voltage limiting and startup seed.
    ///
    /// Returns `(vgs, vgd)` in external terminal orientation.
    #[inline]
    pub(super) fn hfet_limited_branch_voltages(
        &self,
        vgs_new: Value,
        vgd_new: Value,
    ) -> (Value, Value) {
        let pol = self.jfet_type.polarity();
        if !pol.is_finite() || pol.abs() < 0.5 {
            return (vgs_new, vgd_new);
        }

        if !self.vgs.is_finite() || !self.vds.is_finite() {
            let seed = self.ngspice_startup_branch_seed(pol);
            return (seed, seed);
        }

        let vto_int = pol * self.params.vto;
        let vgs_old_int = pol * self.vgs;
        let vgd_old_int = pol * (self.vgs - self.vds);
        let vgs_new_int = pol * vgs_new;
        let vgd_new_int = pol * vgd_new;
        let vgs_limited_int = dev_fetlim(vgs_new_int, vgs_old_int, vto_int);
        let vgd_limited_int = dev_fetlim(vgd_new_int, vgd_old_int, vto_int);
        (vgs_limited_int / pol, vgd_limited_int / pol)
    }

    #[inline]
    #[allow(clippy::type_complexity)]
    pub(super) fn compute_operating_terms(
        &self,
        vgs: Value,
        vds: Value,
        vgd: Value,
    ) -> (
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
    ) {
        self.compute_operating_terms_with_terminals(
            vgs,
            vds,
            vgd,
            vds,
            0.0,
            self.qspice_gate_gmin(),
        )
    }

    #[inline]
    #[allow(clippy::type_complexity)]
    pub(super) fn compute_operating_terms_with_terminals(
        &self,
        vgs: Value,
        vds: Value,
        vgd: Value,
        external_vd: Value,
        external_vs: Value,
        gate_leak: Value,
    ) -> (
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
        Value,
    ) {
        if matches!(self.params.channel_model, JfetChannelModel::ParkerSkellern) {
            let terms = self.jfet2_operating_terms(vgs, vds, vgd, self.analysis_temperature());
            return (
                terms.ids, terms.gm, terms.gds, terms.igs, terms.igd, terms.ggs, terms.ggd, vds,
                0.0, 0.0,
            );
        }
        if matches!(
            self.params.channel_model,
            JfetChannelModel::XyceModifiedShockley
        ) {
            let terms = self.xyce_jfet2_operating_terms_with_terminals(
                vgs,
                vds,
                vgd,
                self.analysis_temperature(),
                external_vd,
                external_vs,
            );
            return (
                terms.ids, terms.gm, terms.gds, terms.igs, terms.igd, terms.ggs, terms.ggd, vds,
                0.0, 0.0,
            );
        }

        // GATEMOD=1 evaluates channel and gate together: the gate-drain
        // branch has no vgd conductance; its sensitivities are gmg/gmd
        // and the A1/A2 corrections are already in the channel terms.
        if self.coupled_hfet_gate() {
            let (temp_common, _, _) = self.resolved_temperatures(self.analysis_temperature());
            let (ids, gm, gds, gate) = self.calculate_hfet1_gatemod(vgs, vds, temp_common);
            let pol = self.jfet_type.polarity();
            let (igs, igd, ggs, gmg, gmd) = match gate {
                Some(g) => (pol * g.cgs, pol * g.cgd, g.ggs, g.gmg, g.gmd),
                None => (0.0, 0.0, 0.0, 0.0, 0.0),
            };
            let gds = if gds.is_finite() { gds } else { 0.0 };
            return (ids, gm, gds, igs, igd, ggs, 0.0, vds, gmg, gmd);
        }

        let mut vds_linear = vds;
        let analysis_temp = self.analysis_temperature();
        let (mut ids, mut gm, mut gds_raw) = self.calculate(vgs, vds, analysis_temp);
        if self.hfet_legacy_inverse_active
            && matches!(self.params.channel_model, JfetChannelModel::Hfet1)
            && vds >= 0.0
        {
            match self.params.hfet_level {
                2..=4 => {
                    let (_, ts, td) = self.resolved_temperatures(analysis_temp);
                    let (ids_legacy, gm_legacy, gds_legacy) =
                        self.calculate_mesa_level(vgs, vds, (ts, td), true, None);
                    ids = ids_legacy;
                    gm = gm_legacy;
                    gds_raw = gds_legacy;
                }
                5.. => {
                    let (ids_forward, gm_forward, gds_forward) =
                        self.calculate(vgs, vds.abs(), analysis_temp);
                    ids = -ids_forward;
                    gm = gm_forward;
                    gds_raw = gds_forward;
                    vds_linear = -vds.abs();
                }
                _ => {}
            }
        }
        let (igs, igd, ggs, ggd) =
            self.loaded_gate_junctions(vgs, vgd, vds, analysis_temp, gate_leak);
        let gds = if gds_raw.is_finite() { gds_raw } else { 0.0 };
        (ids, gm, gds, igs, igd, ggs, ggd, vds_linear, 0.0, 0.0)
    }

    /// ngspice level-1 JFET drain current and conductances: the Sydney
    /// University channel (jfetload.c:238-312) at the temperature-mapped
    /// threshold and beta. Its doping-tail factor is formed from the model
    /// PB and VTO (jfettemp.c), and B=1 reduces it to Shichman-Hodges.
    pub(super) fn calculate_shichman_hodges(
        &self,
        vgs: Value,
        vds: Value,
        temperature: Value,
    ) -> (Value, Value, Value) {
        self.channel_law(temperature).at(vgs, vds)
    }

    /// What the card and `temperature` settle of
    /// [`Self::calculate_shichman_hodges`].
    pub(super) fn channel_law(&self, temperature: Value) -> ChannelLaw {
        let (vto, beta, _) = self.level1_temperature_terms(temperature);
        let b = self.params.doping_tail;
        let bfac_numerator = 1.0 - b;
        let bfac_base = if bfac_numerator == 0.0 {
            0.0
        } else {
            bfac_numerator / (self.params.pb - self.params.vto)
        };
        ChannelLaw {
            polarity: self.jfet_type.polarity(),
            beta: beta * self.area * self.m,
            threshold: vto,
            lambda: self.params.lambda,
            doping_tail: b,
            tail_factor: bfac_base,
        }
    }

    /// Calculate Xyce level-1 Sydney University JFET drain current.
    pub(super) fn calculate_xyce_sydney_level1(
        &self,
        vgs: Value,
        vds: Value,
        temperature: Value,
    ) -> (Value, Value, Value) {
        let pol = self.jfet_type.polarity();
        let beta = (self.params.beta * self.area * self.m).max(0.0);
        let vto = self.params.vto;
        let pb = self
            .xyce_jfet1_temperature_terms_at(temperature)
            .junction_potential;
        let b = self.params.mes_b;
        let bfac_numerator = 1.0 - b;
        let bfac_base = if bfac_numerator == 0.0 {
            0.0
        } else {
            bfac_numerator / (pb - vto)
        };
        let (cdrain, gm, gds) = Self::sydney_channel(
            pol * vgs,
            pol * vds,
            beta,
            vto,
            self.params.lambda,
            b,
            bfac_base,
        );
        (pol * cdrain, gm, gds)
    }

    /// Sydney University channel current and its `(gm, gds)` in
    /// polarity-normalized voltages, shared by ngspice's jfetload.c and
    /// Xyce's level-1 JFET.
    fn sydney_channel(
        vgs_int: Value,
        vds_int: Value,
        beta: Value,
        vto: Value,
        lambda: Value,
        b: Value,
        bfac_base: Value,
    ) -> (Value, Value, Value) {
        let vgd_int = vgs_int - vds_int;
        if vds_int >= 0.0 {
            let vgst = vgs_int - vto;
            if vgst <= 0.0 {
                (0.0, 0.0, 0.0)
            } else {
                let betap = beta * (1.0 + lambda * vds_int);
                if vgst >= vds_int {
                    let apart = 2.0 * b + 3.0 * bfac_base * (vgst - vds_int);
                    let cpart = vds_int * (vds_int * (bfac_base * vds_int - b) + vgst * apart);
                    let cdrain = betap * cpart;
                    let gm = betap * vds_int * (apart + 3.0 * bfac_base * vgst);
                    let gds = betap * (vgst - vds_int) * apart + lambda * beta * cpart;
                    (cdrain, gm, gds)
                } else {
                    let bfac = vgst * bfac_base;
                    let cpart = vgst * vgst * (b + bfac);
                    let cdrain = betap * cpart;
                    let gm = betap * vgst * (2.0 * b + 3.0 * bfac);
                    let gds = lambda * beta * cpart;
                    (cdrain, gm, gds)
                }
            }
        } else {
            let vgdt = vgd_int - vto;
            if vgdt <= 0.0 {
                (0.0, 0.0, 0.0)
            } else {
                let betap = beta * (1.0 - lambda * vds_int);
                if vgdt + vds_int >= 0.0 {
                    let apart = 2.0 * b + 3.0 * bfac_base * (vgdt + vds_int);
                    let cpart = vds_int * (-vds_int * (-bfac_base * vds_int - b) + vgdt * apart);
                    let cdrain = betap * cpart;
                    let gm = betap * vds_int * (apart + 3.0 * bfac_base * vgdt);
                    let gds = betap * (vgdt + vds_int) * apart - lambda * beta * cpart - gm;
                    (cdrain, gm, gds)
                } else {
                    let bfac = vgdt * bfac_base;
                    let cpart = vgdt * vgdt * (b + bfac);
                    let cdrain = -betap * cpart;
                    let gm = -betap * vgdt * (2.0 * b + 3.0 * bfac);
                    let gds = lambda * beta * cpart - gm;
                    (cdrain, gm, gds)
                }
            }
        }
    }

    /// Calculate Berkeley SPICE level-1 MESFET drain current and conductances.
    pub(super) fn calculate_legacy_mesfet(&self, vgs: Value, vds: Value) -> (Value, Value, Value) {
        let pol = self.jfet_type.polarity();
        let vgs_int = pol * vgs;
        let vds_int = pol * vds;
        let vgd_int = vgs_int - vds_int;
        let beta = (self.params.beta * self.area * self.m).max(0.0);
        let lambda = self.params.lambda;
        let alpha = if self.params.mesa_alpha.is_finite() && self.params.mesa_alpha.abs() > 1.0e-30
        {
            self.params.mesa_alpha
        } else {
            2.0
        };
        let b = self.params.mes_b.max(0.0);
        let vto = self.params.vto;

        let (ids, gm, gds) = if vds_int >= 0.0 {
            let vgst = vgs_int - vto;
            if vgst <= 0.0 {
                (0.0, 0.0, 0.0)
            } else {
                let prod = 1.0 + lambda * vds_int;
                let betap = beta * prod;
                let denom = (1.0 + b * vgst).max(1.0e-30);
                let inv_denom = 1.0 / denom;
                let vgst2_over_denom = vgst * vgst * inv_denom;
                let gm_sat = betap * vgst * (1.0 + denom) * inv_denom * inv_denom;
                if vds_int >= 3.0 / alpha {
                    (
                        betap * vgst2_over_denom,
                        gm_sat,
                        lambda * beta * vgst2_over_denom,
                    )
                } else {
                    let afact = 1.0 - alpha * vds_int / 3.0;
                    let lfact = 1.0 - afact * afact * afact;
                    (
                        betap * vgst2_over_denom * lfact,
                        gm_sat * lfact,
                        beta * vgst2_over_denom * (alpha * afact * afact * prod + lfact * lambda),
                    )
                }
            }
        } else {
            let vgdt = vgd_int - vto;
            if vgdt <= 0.0 {
                (0.0, 0.0, 0.0)
            } else {
                let prod = 1.0 - lambda * vds_int;
                let betap = beta * prod;
                let denom = (1.0 + b * vgdt).max(1.0e-30);
                let inv_denom = 1.0 / denom;
                let vgdt2_over_denom = vgdt * vgdt * inv_denom;
                let gm_sat = -betap * vgdt * (1.0 + denom) * inv_denom * inv_denom;
                if -vds_int >= 3.0 / alpha {
                    (
                        -betap * vgdt2_over_denom,
                        gm_sat,
                        lambda * beta * vgdt2_over_denom - gm_sat,
                    )
                } else {
                    let afact = 1.0 + alpha * vds_int / 3.0;
                    let lfact = 1.0 - afact * afact * afact;
                    (
                        -betap * vgdt2_over_denom * lfact,
                        gm_sat * lfact,
                        beta * vgdt2_over_denom * (alpha * afact * afact * prod + lfact * lambda)
                            - gm_sat * lfact,
                    )
                }
            }
        };

        (
            if ids.is_finite() { pol * ids } else { 0.0 },
            if gm.is_finite() { gm } else { 0.0 },
            if gds.is_finite() { gds } else { 0.0 },
        )
    }
}

#[cfg(test)]
mod xyce_jfet1_tests {
    use super::*;
    use std::collections::HashMap;

    fn assert_close(actual: Value, expected: Value, relative_tolerance: Value, label: &str) {
        let tolerance = (relative_tolerance * expected.abs()).max(1.0e-30);
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: actual={actual:.17e}, expected={expected:.17e}, tolerance={tolerance:.3e}"
        );
    }

    fn temperature_oracle_device() -> Jfet {
        let mut device = Jfet::njf("j_oracle", 1, 2, 3).enable_xyce_jfet1_model();
        device.params.cgs = 2.0e-12;
        device.params.cgd = 1.0e-12;
        device
    }

    fn sa2109_njf() -> Jfet {
        let mut device = Jfet::njf("j_sa2109", 1, 2, 3).enable_xyce_jfet1_model();
        device.params.beta = 2.690e-5;
        device.params.vto = -3.795;
        device.params.pb = 1.07;
        device.params.lambda = 0.0181;
        device.params.mes_b = 0.605;
        device.params.is = 1.393e-10;
        device
    }

    fn sa2108_pjf() -> Jfet {
        let mut device = Jfet::pjf("j_sa2108", 1, 2, 3).enable_xyce_jfet1_model();
        device.params.beta = 2.78e-4;
        device.params.vto = -2.10;
        device.params.pb = 0.265;
        device.params.lambda = 0.0055;
        device.params.mes_b = 0.590;
        device.params.is = 1.393e-10;
        device
    }

    #[test]
    fn xyce_jfet1_temperature_state_matches_xyce_710_equations() {
        // Independent anchors evaluated from Xyce 7.10
        // N_DEV_JFET.C::Instance::updateTemperature() using its rounded
        // physical constants. The device uses default PB/IS/TNOM and explicit
        // CGS/CGD so every temperature-dependent quantity is exercised.
        let device = temperature_oracle_device();
        let anchors = [
            (
                288.15,
                1.674_189_265_294_86e-15,
                1.010_804_127_910_272,
                1.984_395_871_304_202_2e-12,
                0.024_830_135_954_384_484,
                0.744_436_690_384_469_3,
            ),
            (
                298.15,
                7.498_476_693_804_42e-15,
                1.001_815_672_447_988_3,
                1.997_384_327_420_142e-12,
                0.025_691_844_646_190_298,
                0.732_626_618_590_806_6,
            ),
            (
                308.15,
                3.047_042_089_511_081_5e-14,
                0.992_678_497_745_189_1,
                2.010_521_502_786_015_2e-12,
                0.026_553_553_337_996_11,
                0.720_845_454_069_546_5,
            ),
        ];

        for (temperature, isat, pb, cgs, vt, vcrit) in anchors {
            let terms = device.xyce_jfet1_temperature_terms_at(temperature);
            assert_close(
                terms.saturation_current,
                isat,
                5.0e-13,
                "saturation current",
            );
            assert_close(terms.junction_potential, pb, 5.0e-14, "junction potential");
            assert_close(
                terms.gate_source_capacitance,
                cgs,
                5.0e-14,
                "gate-source capacitance",
            );
            assert_close(
                terms.gate_drain_capacitance,
                0.5 * cgs,
                5.0e-14,
                "gate-drain capacitance",
            );
            assert_close(terms.thermal_voltage, vt, 5.0e-15, "thermal voltage");
            assert_close(terms.critical_voltage, vcrit, 5.0e-14, "critical voltage");
        }

        let nominal = device.xyce_jfet1_temperature_terms_at(300.15);
        assert_close(nominal.saturation_current, 1.0e-14, 5.0e-15, "nominal IS");
        assert_close(nominal.junction_potential, 1.0, 5.0e-15, "nominal PB");
        assert_close(
            nominal.gate_source_capacitance,
            2.0e-12,
            5.0e-15,
            "nominal CGS",
        );
    }

    #[test]
    fn xyce_jfet1_temp_overrides_dtemp_and_accepts_subzero_celsius() {
        let dtemp_device =
            temperature_oracle_device().with_instance_params(&[("DTEMP".to_string(), 10.0)]);
        let temp_device = temperature_oracle_device()
            .with_instance_params(&[("TEMP".to_string(), 35.0), ("DTEMP".to_string(), -100.0)]);
        let dtemp_terms = dtemp_device.xyce_jfet1_temperature_terms(298.15);
        let temp_terms = temp_device.xyce_jfet1_temperature_terms(298.15);
        assert_eq!(
            dtemp_terms.thermal_voltage.to_bits(),
            temp_terms.thermal_voltage.to_bits(),
            "TEMP=35 C and ambient 25 C + DTEMP=10 C must resolve identically"
        );
        assert_eq!(
            dtemp_terms.junction_potential.to_bits(),
            temp_terms.junction_potential.to_bits()
        );

        let cold_device =
            temperature_oracle_device().with_instance_params(&[("TEMP".to_string(), -40.0)]);
        let cold_terms = cold_device.xyce_jfet1_temperature_terms(298.15);
        let expected_vt = 233.15 * crate::constants::PhysicalConstants::XYCE_7_10.boltzmann
            / crate::constants::PhysicalConstants::XYCE_7_10.electron_charge;
        assert_close(
            cold_terms.thermal_voltage,
            expected_vt,
            5.0e-15,
            "subzero TEMP",
        );
    }

    #[test]
    fn xyce_jfet1_channel_matches_both_polarity_temperature_oracles() {
        let n_device = sa2109_njf();
        let p_device = sa2108_pjf();
        let anchors = [
            (
                288.15,
                1.078_005_527_210_621_7,
                (
                    4.495_534_263_100_225e-4,
                    2.768_481_661_003_685e-4,
                    6.399_462_851_916_167e-6,
                ),
                0.305_189_435_256_598_7,
                (
                    -1.258_081_033_372_559_4e-3,
                    1.424_400_154_103_656e-3,
                    6.392_097_629_144_643e-6,
                ),
            ),
            (
                298.15,
                1.071_349_238_998_046_6,
                (
                    4.497_606_946_751_582e-4,
                    2.770_120_146_103_572_3e-4,
                    6.402_413_349_288_527e-6,
                ),
                0.271_713_223_672_376_1,
                (
                    -1.264_786_658_693_273e-3,
                    1.433_979_618_847_532_8e-3,
                    6.426_167_780_889_608e-6,
                ),
            ),
            (
                308.15,
                1.064_544_231_544_955_8,
                (
                    4.499_731_809_453_122e-4,
                    2.771_799_879_464_473_7e-4,
                    6.405_438_124_349_313e-6,
                ),
                0.238_088_292_847_637_83,
                (
                    -1.271_715_374_670_672e-3,
                    1.443_877_784_529_531_5e-3,
                    6.461_371_418_650_065e-6,
                ),
            ),
        ];

        for (temperature, n_pb, n_channel, p_pb, p_channel) in anchors {
            let n_terms = n_device.xyce_jfet1_temperature_terms_at(temperature);
            let p_terms = p_device.xyce_jfet1_temperature_terms_at(temperature);
            assert_close(n_terms.junction_potential, n_pb, 5.0e-13, "NJF tPB");
            assert_close(p_terms.junction_potential, p_pb, 5.0e-13, "PJF tPB");

            let n_actual = n_device.calculate(0.0, 15.0, temperature);
            let p_actual = p_device.calculate(0.0, -15.0, temperature);
            for (actual, expected, label) in [
                (n_actual.0, n_channel.0, "NJF ids"),
                (n_actual.1, n_channel.1, "NJF gm"),
                (n_actual.2, n_channel.2, "NJF gds"),
                (p_actual.0, p_channel.0, "PJF ids"),
                (p_actual.1, p_channel.1, "PJF gm"),
                (p_actual.2, p_channel.2, "PJF gds"),
            ] {
                assert_close(actual, expected, 5.0e-13, label);
            }
        }
    }

    #[test]
    fn xyce_jfet1_nonzero_junction_caps_follow_temperature_and_polarity() {
        let mut n_device = sa2109_njf();
        n_device.params.cgs = 1.0e-12;
        n_device.params.cgd = 2.0e-12;
        let mut p_device = sa2108_pjf();
        p_device.params.cgs = 1.0e-12;
        p_device.params.cgd = 2.0e-12;

        for (temperature, n_expected, p_expected) in [
            (
                288.15,
                (1.101_251_941_465_028_2e-12, 3.491_646_732_334_209_5e-12),
                (1.124_165_424_260_502e-12, 4.720_686_945_621_017e-12),
            ),
            (
                308.15,
                (1.114_260_128_732_948_8e-12, 3.554_451_269_688_122e-12),
                (1.381_853_055_268_949_4e-12, 6.489_070_954_119_502e-12),
            ),
        ] {
            let n_charge = n_device.xyce_jfet1_charge_state(0.2, 0.8, temperature);
            let p_charge = p_device.xyce_jfet1_charge_state(-0.1, -0.4, temperature);
            assert_close(n_charge.cgs, n_expected.0, 5.0e-13, "NJF Cgs");
            assert_close(n_charge.cgd, n_expected.1, 5.0e-13, "NJF Cgd");
            assert_close(p_charge.cgs, p_expected.0, 5.0e-13, "PJF Cgs");
            assert_close(p_charge.cgd, p_expected.1, 5.0e-13, "PJF Cgd");
            assert!(n_charge.qgs.is_finite() && n_charge.qgd.is_finite());
            assert!(p_charge.qgs.is_finite() && p_charge.qgd.is_finite());
        }
    }

    #[test]
    fn classic_jfet_gate_gmin_uses_configured_value_and_multiplicity() {
        for xyce in [false, true] {
            for m in [1e-200, 0.25, 4.0] {
                let mut device = Jfet::njf("j", 1, 2, 3);
                if xyce {
                    device = device.enable_xyce_jfet1_model();
                }
                device.m = m;
                device.params.is = 0.0;
                for gmin in [0.0, 2.5e-6] {
                    device.set_junction_gmin(gmin);
                    for voltage in [-1.0, -0.01, 0.0, 0.1] {
                        let (current, _, conductance, _) =
                            device.gate_junctions(voltage, voltage, 300.15);
                        let expected_g = gmin * m;
                        let expected_i = expected_g * voltage;
                        assert!((conductance - expected_g).abs() <= expected_g * 1e-14);
                        assert!((current - expected_i).abs() <= expected_i.abs() * 1e-14);
                    }
                }
            }
        }
    }

    #[test]
    fn xyce_jfet1_gate_branch_uses_temperature_scaled_is_and_xfive_vt_tail() {
        let mut device = temperature_oracle_device();
        device.params.n = 9.0;
        device.junction_gmin = 2.5e-12;
        let terms = device.xyce_jfet1_temperature_terms_at(298.15);

        let reverse_voltage = -0.2;
        assert!(reverse_voltage <= -5.0 * terms.thermal_voltage);
        let (reverse_current, reverse_conductance) =
            device.xyce_jfet1_junction_terms(reverse_voltage, terms);
        let expected_reverse_conductance =
            -terms.saturation_current / reverse_voltage + device.junction_gmin;
        assert_close(
            reverse_conductance,
            expected_reverse_conductance,
            5.0e-15,
            "reverse conductance",
        );
        assert_close(
            reverse_current,
            expected_reverse_conductance * reverse_voltage,
            5.0e-15,
            "reverse current",
        );

        let exponential_voltage = -0.1;
        assert!(exponential_voltage > -5.0 * terms.thermal_voltage);
        let (current, conductance) = device.xyce_jfet1_junction_terms(exponential_voltage, terms);
        let exponential = (exponential_voltage / terms.thermal_voltage).exp();
        assert_close(
            current,
            terms.saturation_current * (exponential - 1.0)
                + device.junction_gmin * exponential_voltage,
            5.0e-15,
            "exponential current",
        );
        assert_close(
            conductance,
            terms.saturation_current * exponential / terms.thermal_voltage + device.junction_gmin,
            5.0e-15,
            "exponential conductance",
        );
    }

    #[test]
    fn xyce_jfet_model_b_is_not_a_beta_alias() {
        let mut parameters = HashMap::new();
        parameters.insert("B".to_string(), 0.605);
        let device = Jfet::njf("j_b", 1, 2, 3)
            .enable_xyce_jfet1_model()
            .with_model_params(&parameters);
        assert_eq!(device.params.beta.to_bits(), 1.0e-4_f64.to_bits());
        assert_eq!(device.params.mes_b.to_bits(), 0.605_f64.to_bits());

        parameters.insert("BETA".to_string(), 2.69e-5);
        parameters.insert("TNOM".to_string(), -40.0);
        let explicit_beta = Jfet::njf("j_beta", 1, 2, 3)
            .enable_xyce_jfet1_model()
            .with_model_params(&parameters);
        assert_eq!(explicit_beta.params.beta.to_bits(), 2.69e-5_f64.to_bits());
        assert_eq!(explicit_beta.params.mes_b.to_bits(), 0.605_f64.to_bits());
        assert_eq!(
            explicit_beta.params.tnom.to_bits(),
            (-40.0_f64 + 273.15).to_bits()
        );
    }

    #[test]
    fn xyce_jfet_limiters_match_legacy_device_support_equations() {
        let vt = 0.025;
        let vcrit = 0.6;
        let limited = Jfet::xyce_pnjlim(1.2, 0.2, vt, vcrit);
        let expected = 0.2 + vt * (1.0_f64 + (1.2 - 0.2) / vt).ln();
        assert_close(limited, expected, 5.0e-15, "Xyce pnjlim");
        assert_eq!(
            Jfet::xyce_pnjlim(-10.0, -0.2, vt, vcrit).to_bits(),
            (-10.0_f64).to_bits(),
            "Xyce's legacy pnjlim has no negative-voltage clamp"
        );

        assert_eq!(
            Jfet::xyce_fetlim(-10.0, 5.0, -2.0).to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            Jfet::xyce_fetlim(30.0, 5.0, -2.0).to_bits(),
            21.0_f64.to_bits()
        );
    }
}
