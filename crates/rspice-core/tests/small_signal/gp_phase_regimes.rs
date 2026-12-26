//! Independent GP transport/charge laws under prescribed terminal voltages.
//!
//! Excess phase filters I_BE / Q_B, including Early effect and both
//! high-injection terms, by `1 / (1 + sT + (sT)^2 / 3)`. Reverse transport
//! remains instantaneous. These references use algebra and their own
//! integration of that filter, never core device, charge or phase helpers.

use rspice_core::engine::TransientResult;
use rspice_core::numerics::integration::IntegrationMethod;
use rspice_core::{Engine, Netlist, SimulationConfig, SpiceDialect};

#[path = "gp_phase_regimes/charge.rs"]
mod charge;
#[path = "gp_phase_regimes/magnetic.rs"]
mod magnetic;
#[path = "gp_phase_regimes/private_nodes.rs"]
mod private_nodes;
#[path = "gp_phase_regimes/static_private.rs"]
mod static_private;
use charge::ChargeLaw;

const THERMAL_VOLTAGE: f64 = super::K_OVER_Q * 300.15;
const IS: f64 = 1e-16;
const BF: f64 = 80.0;
const BR: f64 = 5.0;
const IKF: f64 = 1e-3;
const IKR: f64 = 2e-4;
const VAF: f64 = 15.0;
const VAR: f64 = 12.0;
const TF: f64 = 1e-9;
const DELAY: f64 = 1e-9;
const STOP: f64 = 5.37e-9;

#[derive(Clone, Copy, Debug)]
struct Regime {
    name: &'static str,
    base: f64,
    base_amplitude: f64,
    collector: f64,
    collector_amplitude: f64,
}

const REGIMES: [Regime; 3] = [
    Regime {
        name: "saturation",
        base: 0.70,
        base_amplitude: 0.015,
        collector: 0.02,
        collector_amplitude: 0.01,
    },
    Regime {
        name: "reverse_active",
        base: 0.04,
        base_amplitude: 0.01,
        collector: -0.72,
        collector_amplitude: 0.015,
    },
    Regime {
        name: "high_injection",
        base: 0.84,
        base_amplitude: 0.006,
        collector: 2.0,
        collector_amplitude: 0.1,
    },
];

struct State {
    base: f64,
    collector: f64,
    base_rate: f64,
    collector_rate: f64,
    forward: f64,
    reverse: f64,
    forward_rate: f64,
    reverse_rate: f64,
    charge_factor: f64,
    forward_transport: f64,
    forward_transport_rate: f64,
}

/// Value and derivative with respect to junction voltage. Ngspice's reverse
/// continuation is cubic below -3 VT; Xyce retains the diode exponential.
fn diode(voltage: f64, vt: f64, dialect: SpiceDialect) -> (f64, f64) {
    if dialect != SpiceDialect::Xyce && voltage < -3.0 * vt {
        let a = 3.0 * vt / std::f64::consts::E;
        (
            -IS * (1.0 + (a / voltage).powi(3)),
            3.0 * IS * a.powi(3) / voltage.powi(4),
        )
    } else {
        (IS * (voltage / vt).exp_m1(), IS * (voltage / vt).exp() / vt)
    }
}

/// The output of the excess-phase network driven by a current that is given
/// at every time and was steady before zero.
pub(crate) struct Delayed<F: Fn(f64) -> f64> {
    input: F,
    time: f64,
    states: [f64; 2],
}

impl<F: Fn(f64) -> f64> Delayed<F> {
    pub(crate) fn new(input: F) -> Self {
        let states = [input(0.0); 2];
        Self {
            input,
            time: 0.0,
            states,
        }
    }

    /// The output at `time`, which never goes back. The classical
    /// Runge-Kutta rule in steps of a 250th of the delay keeps the error
    /// below 1e-10 of the current, far inside every bound here.
    pub(crate) fn at(&mut self, time: f64) -> f64 {
        let steps = ((time - self.time) / DELAY * 250.0).ceil();
        let (start, h) = (self.time, (time - self.time) / steps.max(1.0));
        let slope =
            |t: f64, [x1, x2]: [f64; 2]| [((self.input)(t) - x2) / DELAY, 3.0 * (x1 - x2) / DELAY];
        let along = |x: [f64; 2], k: [f64; 2], h: f64| [x[0] + h * k[0], x[1] + h * k[1]];
        let mut x = self.states;
        for i in 0..steps as usize {
            let t = start + i as f64 * h;
            let k1 = slope(t, x);
            let k2 = slope(t + 0.5 * h, along(x, k1, 0.5 * h));
            let k3 = slope(t + 0.5 * h, along(x, k2, 0.5 * h));
            let k4 = slope(t + h, along(x, k3, h));
            for j in 0..2 {
                x[j] += h / 6.0 * (k1[j] + 2.0 * (k2[j] + k3[j]) + k4[j]);
            }
        }
        (self.time, self.states) = (time, x);
        x[1]
    }
}

impl Regime {
    fn waveform(bias: f64, amplitude: f64, frequency: f64, time: f64) -> (f64, f64) {
        let omega = std::f64::consts::TAU * frequency;
        let theta = omega * time.max(0.0);
        (
            bias + amplitude * (1.0 - theta.cos()),
            amplitude * omega * theta.sin(),
        )
    }

    fn state(self, time: f64, dialect: SpiceDialect) -> State {
        let (base, db) = Self::waveform(self.base, self.base_amplitude, 5e8, time);
        let (collector, dc) = Self::waveform(self.collector, self.collector_amplitude, 7e8, time);
        let (forward, gf) = diode(base, THERMAL_VOLTAGE, dialect);
        let (reverse, gr) = diode(base - collector, THERMAL_VOLTAGE, dialect);
        let df = gf * db;
        let dr = gr * (db - dc);
        let q1 = 1.0 / (1.0 - (base - collector) / VAF - base / VAR);
        let dq1 = q1 * q1 * ((db - dc) / VAF + db / VAR);
        let root = (1.0 + 4.0 * (forward / IKF + reverse / IKR)).sqrt();
        let qb = 0.5 * q1 * (1.0 + root);
        let dqb = 0.5 * dq1 * (1.0 + root) + q1 * (df / IKF + dr / IKR) / root;
        State {
            base,
            collector,
            base_rate: db,
            collector_rate: dc,
            forward,
            reverse,
            forward_rate: df,
            reverse_rate: dr,
            charge_factor: qb,
            forward_transport: forward / qb,
            forward_transport_rate: (df * qb - forward * dqb) / (qb * qb),
        }
    }

    fn deck(self, polarity: f64, charge: ChargeLaw) -> Netlist {
        let kind = if polarity > 0.0 { "NPN" } else { "PNP" };
        let charge_parameters = charge.parameters();
        Netlist::parse(&format!(
            "Independent GP {}\nVC c 0 DC {} SIN({} {} 700MEG 0 0 90)\nVB b 0 DC {} SIN({} {} 500MEG 0 0 90)\nVE e 0 0\nQ1 c b e qm\n.model qm {kind} IS={IS} BF={BF} BR={BR} IKF={IKF} IKR={IKR} VAF={VAF} VAR={VAR} TF={TF} PTF=57.29577951308232 TNOM=27 {charge_parameters}\n.options TEMP=27 GMIN=0 RELTOL=.01 ABSTOL=1e-15 VNTOL=1e-10 METHOD=TRAP MAXORD=2\n.end\n",
            self.name,
            polarity * self.collector,
            polarity * (self.collector + self.collector_amplitude),
            -polarity * self.collector_amplitude,
            polarity * self.base,
            polarity * (self.base + self.base_amplitude),
            -polarity * self.base_amplitude,
        )).unwrap()
    }
}

#[derive(Debug)]
struct Error {
    collector: f64,
    base: f64,
    collector_peak: f64,
    base_peak: f64,
    kcl: f64,
    kcl_budget_fraction: f64,
}

fn compare(
    result: &TransientResult,
    regime: Regime,
    polarity: f64,
    dialect: SpiceDialect,
    charge: ChargeLaw,
) -> Error {
    let collector = result.try_branch_current_waveform_named("vc").unwrap();
    let base = result.try_branch_current_waveform_named("vb").unwrap();
    let emitter = result.try_branch_current_waveform_named("ve").unwrap();
    let mut error = Error {
        collector: 0.0,
        base: 0.0,
        collector_peak: 0.0,
        base_peak: 0.0,
        kcl: 0.0,
        kcl_budget_fraction: 0.0,
    };
    let mut network = Delayed::new(|time| regime.state(time, dialect).forward_transport);
    assert_eq!(result.time.last(), Some(&STOP));
    for (index, &time) in result.time.iter().enumerate() {
        let state = regime.state(time, dialect);
        let delayed = network.at(time);
        // Depletion capacitances are zero. Forward diffusion charge resides
        // between B and E; reverse transit charge resides between B and C.
        let (forward_rate, reverse_rate) = charge.rates(&state);
        let expected_collector = -polarity
            * (delayed - state.reverse / state.charge_factor - state.reverse / BR - reverse_rate);
        let expected_base =
            -polarity * (state.forward / BF + state.reverse / BR + forward_rate + reverse_rate);
        error.collector = error
            .collector
            .max((collector[index] - expected_collector).abs());
        error.base = error.base.max((base[index] - expected_base).abs());
        error.collector_peak = error.collector_peak.max(expected_collector.abs());
        error.base_peak = error.base_peak.max(expected_base.abs());
        let scale = collector[index].abs() + base[index].abs() + emitter[index].abs();
        let roundoff = charge.companion_roundoff(&state, dialect, result.step_sizes[index]);
        let kcl = (collector[index] + base[index] + emitter[index]).abs();
        let kcl_budget = 1e-14 + 1e-9 * scale + roundoff;
        error.kcl = error.kcl.max(kcl);
        error.kcl_budget_fraction = error.kcl_budget_fraction.max(kcl / kcl_budget);
        assert!(
            kcl < kcl_budget,
            "{regime:?}/{dialect:?}/polarity={polarity}/t={time}/dt={}: terminal KCL {}, {}, {}; expected C={expected_collector}, B={expected_base}",
            result.step_sizes[index],
            collector[index],
            base[index],
            emitter[index]
        );
    }
    error
}

fn run_with_charge(
    regime: Regime,
    polarity: f64,
    dialect: SpiceDialect,
    step: f64,
    charge: ChargeLaw,
) -> Error {
    let mut config = SimulationConfig {
        integration_method: IntegrationMethod::Trapezoidal,
        ..SimulationConfig::default().with_spice_dialect(dialect)
    };
    config.convergence_config.gmin_target = 0.0;
    let result = Engine::new(config)
        .run_tran(&regime.deck(polarity, charge), STOP, step)
        .unwrap_or_else(|error| panic!("{regime:?}/{dialect:?}/{polarity}: {error}"));
    compare(&result, regime, polarity, dialect, charge)
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_excess_phase_filters_nonlinear_transport_and_leaves_reverse_current_alone() {
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        for polarity in [1.0, -1.0] {
            for regime in REGIMES {
                let run =
                    |step| run_with_charge(regime, polarity, dialect, step, ChargeLaw::UNMODULATED);
                let (coarse, fine) = (run(4e-11), run(4e-12));
                eprintln!(
                    "{}/{dialect:?}/{polarity}: coarse={coarse:?}, fine={fine:?}",
                    regime.name
                );
                assert!(
                    fine.collector < 1e-14 + 4e-4 * fine.collector_peak,
                    "{regime:?}/{dialect:?}/{polarity}: {fine:?}"
                );
                // Include the first-order startup/restart charge-current
                // samples. Their full-waveform error must stay within twice
                // the requested 1% relative tolerance and refine with dt.
                assert!(
                    fine.base < 1e-14 + 0.02 * fine.base_peak,
                    "{regime:?}/{dialect:?}/{polarity}: {fine:?}"
                );
                // In this reverse-active case forward charge/transport is
                // negligible; both errors are already at roundoff and need
                // not improve on a finer grid.
                if regime.name != "reverse_active" {
                    assert!(fine.collector < 0.7 * coarse.collector);
                    assert!(fine.base < 0.7 * coarse.base);
                }
            }
        }
    }
}
