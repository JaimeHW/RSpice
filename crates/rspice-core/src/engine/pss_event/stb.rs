//! Loop gain around an event orbit: `.STB … FROM=PSS` on a periodic steady
//! state whose switches change inside the period, as every PWM converter's do.
//!
//! Tian's two injections at the probe, as the smooth orbit's periodic loop
//! gain makes them, but on the period map's own forced recurrence
//! ([`super::forced`]): a unit voltage in series with the probe, then a unit
//! current into its + terminal, each at the swept frequency `ω`. Each is one
//! [`ForcedPeriod::read`] of every unknown at sideband zero, the moving
//! edges' term included, so a switch whose control an injection reaches moves
//! with it. The probe holds 0 V at every other sideband `ω + mω₀`, so the loop
//! is broken for the swept frequency alone and every path the switching
//! converts through another sideband and back stays closed, as Spectre's
//! periodic loop gain breaks it. The six quantities go through `.STB`'s own
//! return-ratio formula ([`crate::engine::stb::loop_gain`]) and its margins.
//!
//! - **The mesh.** The loop gain at the sweep's endpoints and middle is read
//!   on the orbit's mesh bisected once, then again, until two meshes agree
//!   within the run's RELTOL of the loop gain or its absolute voltage
//!   tolerance per volt injected. Bisection goes on by Richardson's rule,
//!   the one PSS and event PAC certify by. Every frequency is then read on
//!   the finer mesh.
//! - **DC** is read on its own, as `.STB` reads it: a failure there leaves
//!   every swept point valid.

use super::certify::{MeshConvergence, MeshVerdict};
use super::forced::ForcedPeriod;
use super::pac::{
    Reading, SMALL_SIGNAL_MESH_UNCERTIFIED, probe_frequencies, reproduce_boundary,
    small_signal_refusal,
};
use super::{EVENT_CARRIER, MeshFailure, boundary};
use crate::abort_signal::AbortSignal;
use crate::analysis::stb::StbConfig;
use crate::engine::progress::StudyProgress;
use crate::engine::stb::{
    ResolvedProbe, StbEvidence, StbSweep, loop_gain, periodic_circuit_poles, resolve_stb_pair,
    resolve_stb_probe,
};
use crate::engine::{Engine, PssOperatingPoint, SimulationError, StbAnalysisResult};
use crate::identity::AnalysisKind;
use crate::{CircuitData, Complex64, Netlist, Value};
use std::f64::consts::TAU;

/// Tian's two injections at a run's probes, as excitations of the period's
/// recurrence, and the rows the loop gain is read from.
struct EventLoop {
    /// A unit voltage in series with each probe: on its branch equation.
    series: Vec<Value>,
    /// A unit current into each probe's + terminal.
    injected: Vec<Value>,
    first: loop_gain::ProbeRows,
    pair: Option<(loop_gain::ProbeRows, Value)>,
    /// The orbit's angular frequency `ω₀`.
    fundamental: Value,
}

impl Engine {
    /// `.STB FROM=PSS` around an orbit event shooting solved. Refused where
    /// the period's recurrence is not the period map's derivative (the Xyce
    /// dialect, a device whose state a step does not take from its start) and
    /// where a Verilog-A instance's operator around its events is not formed.
    pub(in crate::engine) fn run_event_stb(
        &self,
        netlist: &Netlist,
        config: StbConfig,
        operating_point: &PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        operating_point.authenticate_event_orbit_for_reuse(
            netlist,
            &self.config,
            operating_point.config(),
        )?;
        let progress = StudyProgress::new(abort)?;
        let setup = progress.stage(0.0, 0.3);
        let StbSweep {
            probe_name,
            frequencies,
            mut loop_gains,
            prepared_result,
            retained_result_values,
        } = self.prepare_stb_sweep(&config, &setup)?;
        let pss_config = operating_point.config();
        let prepared = self.prepare_event_orbit(netlist, None, pss_config, None, &setup)?;
        if prepared.basis.names() != operating_point.shooting_state_basis() {
            return Err(small_signal_refusal(
                AnalysisKind::Stb,
                EVENT_CARRIER,
                "The loop gain cannot use the PSS result: the circuit rebuilt to measure it has \
                 different state variables from the circuit the PSS solved. Run the PSS again, \
                 then the loop-gain analysis."
                    .to_owned(),
                None,
            ));
        }
        let circuit = &prepared.image.circuit;
        #[cfg(feature = "veriloga")]
        if let Some(device) = circuit.veriloga_devices().iter().next() {
            let instance = device.name.to_string();
            return Err(small_signal_refusal(
                AnalysisKind::Stb,
                EVENT_CARRIER,
                format!(
                    "The loop gain cannot yet be measured through Verilog-A instance \
                     '{instance}' around a steady state in which switches change. Put a \
                     built-in device model in its place to measure it."
                ),
                Some(&instance),
            ));
        }
        let system = EventLoop::new(
            circuit,
            resolve_stb_probe(circuit, &probe_name)?,
            resolve_stb_pair(circuit, &probe_name, &config)?,
            TAU * operating_point.analysis().result.frequency,
        );
        let orbit = prepared.orbit(netlist, pss_config, abort);
        let z = operating_point.shooting_state();
        let (start, mesh) = reproduce_boundary(
            &orbit,
            &prepared.image,
            z,
            &prepared.mesh,
            AnalysisKind::Stb,
        )?;
        if !orbit.admits_variational(&start) {
            return Err(small_signal_refusal(
                AnalysisKind::Stb,
                EVENT_CARRIER,
                if self.config.spice_dialect == crate::SpiceDialect::Xyce {
                    "The loop gain cannot be measured under the Xyce dialect around a steady \
                     state in which switches change. Run the deck in the default dialect to \
                     measure it."
                } else {
                    "The loop gain cannot yet be measured around this steady state: a device \
                     in it keeps a state of its own that the loop cannot be followed through, \
                     such as a magnetic core, a memristor, a self-heating resistor, a code \
                     model, a B3SOI transistor or a model compiled from Verilog-A."
                }
                .to_owned(),
                None,
            ));
        }
        let retained = &operating_point.analysis().monodromy;
        let period_on = |mesh: &[Value]| -> Result<ForcedPeriod, SimulationError> {
            orbit
                .forced_period(&start, z, mesh, retained)?
                .ok_or_else(|| {
                    small_signal_refusal(
                        AnalysisKind::Stb,
                        SMALL_SIGNAL_MESH_UNCERTIFIED,
                        "The loop gain could not be followed through this period's switch \
                         changes on the PSS's time steps. Tighten the relative tolerance \
                         (reltol), then run the PSS and the loop-gain analysis again."
                            .to_owned(),
                        None,
                    )
                })
        };

        // The loop gain on the bisected mesh, until two meshes agree.
        progress.report(0.3)?;
        let certifying = progress.stage(0.3, 0.6);
        let reltol = self.voltage_reltol();
        let abstol = prepared.mesh_tolerance.1;
        let probes = probe_frequencies(&frequencies);
        let mut coarse_mesh = boundary::bisect(&mesh, start.time);
        let mut coarse_gains =
            system.loop_gains(&period_on(&coarse_mesh)?, &probes, &certifying)?;
        let mut refinements = 1;
        let mut convergence = MeshConvergence::default();
        let fine = loop {
            refinements += 1;
            let fine_mesh = boundary::bisect(&coarse_mesh, start.time);
            let fine = period_on(&fine_mesh)?;
            let fine_gains = system.loop_gains(&fine, &probes, &certifying)?;
            let worst = coarse_gains
                .iter()
                .zip(&fine_gains)
                .zip(&probes)
                .map(|((coarse, fine), &frequency)| {
                    let tolerance = (reltol * fine.norm()).max(abstol);
                    ((coarse - fine).norm() / tolerance, frequency)
                })
                .fold((0.0, 0.0), |worst, (value, frequency)| {
                    if value > worst.0 {
                        (value, frequency)
                    } else {
                        worst
                    }
                });
            let failure = match convergence.judge(worst.0) {
                MeshVerdict::Converged { .. } => break fine,
                MeshVerdict::Refine { needed } => {
                    if orbit.mesh_resolves(refinements + needed.unwrap_or(1)) {
                        None
                    } else {
                        Some(MeshFailure::TooFine)
                    }
                }
                MeshVerdict::Stalled { .. } => Some(MeshFailure::Stalled),
            };
            if let Some(failure) = failure {
                return Err(small_signal_refusal(
                    AnalysisKind::Stb,
                    SMALL_SIGNAL_MESH_UNCERTIFIED,
                    format!(
                        "The loop gain did not settle: with every time step halved {}, it \
                         still changed by {} times its tolerance at {}, {}. {}, then run the \
                         PSS and the loop-gain analysis again.",
                        super::halvings(refinements),
                        super::three_figures(worst.0),
                        hertz(worst.1),
                        failure.why(),
                        failure.remedy()
                    ),
                    None,
                ));
            }
            coarse_gains = fine_gains;
            coarse_mesh = fine_mesh;
        };

        progress.report(0.6)?;
        let sweep = progress.stage(0.6, 0.95);
        let mut warnings = Vec::new();
        let dc_loop_gain = match system.loop_gains(&fine, &[0.0], &sweep) {
            Ok(gains) => gains.first().copied(),
            Err(error @ SimulationError::Circuit(_))
            | Err(error @ SimulationError::UnsupportedCapability(_)) => {
                warnings.push(format!("DC loop gain could not be measured: {error}"));
                None
            }
            Err(error) => return Err(error),
        };
        loop_gains.extend(system.loop_gains(&fine, &frequencies, &sweep)?);

        progress.report(0.95)?;
        let projection = progress.stage(0.95, 0.99);
        let result = self.complete_stb(
            config,
            StbSweep {
                probe_name,
                frequencies,
                loop_gains,
                prepared_result,
                retained_result_values,
            },
            StbEvidence {
                circuit_poles: periodic_circuit_poles(),
                dc_loop_gain,
                warnings,
            },
            &projection,
        )?;
        progress.complete(result)
    }
}

impl EventLoop {
    /// The injections at `first` and, driven with its sign, the pair's
    /// second probe, as `.STB` drives a pair.
    fn new(
        circuit: &CircuitData,
        first: ResolvedProbe,
        pair: Option<(ResolvedProbe, Value)>,
        fundamental: Value,
    ) -> Self {
        let rows = |probe: &ResolvedProbe| loop_gain::ProbeRows {
            positive: probe.positive - 1,
            negative: probe.negative - 1,
            branch: circuit
                .get_branch_matrix_index(circuit.voltage_sources.branch_indices[probe.source])
                - 1,
        };
        let n = circuit.matrix_size();
        let (mut series, mut injected) = (vec![0.0; n], vec![0.0; n]);
        let first = rows(&first);
        series[first.branch] = 1.0;
        injected[first.positive] = 1.0;
        let pair = pair.map(|(second, sign)| {
            let second = rows(&second);
            series[second.branch] = sign;
            injected[second.positive] = sign;
            (second, sign)
        });
        Self {
            series,
            injected,
            first,
            pair,
            fundamental,
        }
    }

    /// The loop gain at each of `frequencies` on `period`: the two
    /// injections' sideband-zero responses at every probe's rows, through
    /// `.STB`'s return-ratio formula.
    fn loop_gains(
        &self,
        period: &ForcedPeriod,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, SimulationError> {
        let readings: Vec<Reading> = frequencies
            .iter()
            .map(|&frequency| Reading {
                omega: TAU * frequency,
                first: 0,
                count: 1,
                entries: None,
            })
            .collect();
        let voltage = period.read(&self.series, &readings, self.fundamental, abort)?;
        let current = period.read(&self.injected, &readings, self.fundamental, abort)?;
        voltage
            .iter()
            .zip(&current)
            .map(|(voltage, current)| {
                let (voltage, current) = (&voltage[0], &current[0]);
                let responses = |rows: &loop_gain::ProbeRows| loop_gain::ProbeResponses {
                    voltage: [rows.positive, rows.negative, rows.branch].map(|row| voltage[row]),
                    current: [rows.positive, rows.negative, rows.branch].map(|row| current[row]),
                };
                let second = self
                    .pair
                    .as_ref()
                    .map(|(rows, sign)| (responses(rows), *sign));
                loop_gain::extract_responses(
                    &responses(&self.first),
                    second.as_ref().map(|(responses, sign)| (responses, *sign)),
                )
            })
            .collect()
    }
}

/// `value` hertz with an SI prefix: `981 Hz`, `40.5 kHz`.
fn hertz(value: Value) -> String {
    let (scaled, unit) = match value.abs() {
        v if v >= 1.0e9 => (value / 1.0e9, "GHz"),
        v if v >= 1.0e6 => (value / 1.0e6, "MHz"),
        v if v >= 1.0e3 => (value / 1.0e3, "kHz"),
        _ => (value, "Hz"),
    };
    format!("{} {unit}", (scaled * 1.0e4).round() / 1.0e4)
}
