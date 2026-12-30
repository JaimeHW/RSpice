//! Loop gain around a periodic steady state: `.STB ... FROM=HB` and `FROM=PSS`.
//!
//! Tian's two injections at a loop probe, solved on the periodic small-signal
//! system around a periodic steady state rather than on the AC matrix at the
//! operating point. Both injections sit at the swept frequency, sideband
//! zero: the first a unit voltage in series with the probe, the second a unit
//! current into its + terminal. At every other sideband the probe stays a
//! 0 V short, so the loop is broken for the swept frequency alone and every
//! path the pump converts through another sideband and back stays closed.
//! The loop gain is read at sideband zero, as Spectre's periodic stability
//! analyses report it, through the same return-ratio formula `.STB` uses.
//! With nothing pumped the sidebands decouple and it is `.STB`'s loop gain.
//!
//! A conversion path can leave sideband zero and come back after any number
//! of steps around a closed loop. Sideband zero is solved alone, then one conversion
//! step wide on each side, then twice that and so on, until the loop gain
//! settles within RELTOL and neither probe pumps a significant boundary
//! signal, or the window reaches what the steady state holds. RELTOL
//! here is the run's, from `.options reltol`.

use super::periodic_ac::{
    PacOperatingPoint, PeriodicAcOutput, PreparedPeriodicAc, active_edges, boundary_threshold,
    conversion_window, lifted_dimension,
};
use super::*;
use crate::analysis::HbError as AnalysisHbError;
use crate::analysis::harmonic_balance::{PeriodicAcExcitation, PeriodicSidebandWindow};
use crate::analysis::pac::{PacConfig, PacSweepType};
use crate::analysis::stb::StbConfig;
use crate::engine::StbAnalysisResult;
use crate::engine::progress::StudyProgress;
use crate::engine::stb::{
    ResolvedProbe, StbEvidence, StbSweep, loop_gain, periodic_circuit_poles, resolve_stb_pair,
    resolve_stb_probe,
};

/// One probe in the periodic system: its + and - terminals as node unknowns
/// and its branch as an index among the periodic MNA branches.
#[derive(Clone, Copy)]
struct PeriodicProbe {
    positive: usize,
    negative: usize,
    branch: usize,
}

/// A loop gain and the sideband window it was read on.
struct Settled {
    gain: Complex64,
    window: (i32, i32),
    settled: bool,
}

/// The periodic system a run's loop gains are solved on.
struct PeriodicLoop<'a> {
    engine: &'a Engine,
    solver: HbSolver,
    state: HbSolverState,
    num_nodes: usize,
    unknowns: usize,
    first: PeriodicProbe,
    pair: Option<(PeriodicProbe, f64)>,
    reach: usize,
    edges: Vec<(usize, usize)>,
    harmonics: usize,
    reltol: Value,
}

impl Engine {
    /// Run a `.STB` loop gain around a retained harmonic-balance steady
    /// state, the one the `.HB` before a `FROM=HB` card solved. The steady
    /// state is consumed as it is and never solved again.
    ///
    /// Every probe check, the sweep, the margins and the result are
    /// [`Self::run_stb_with_abort`]'s; only the system the two injections are
    /// solved on differs. The result carries no circuit poles: a pumped loop
    /// has Floquet multipliers, not poles.
    pub fn run_stb_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        config: StbConfig,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_periodic_stb(
            netlist,
            config,
            PacOperatingPoint::HarmonicBalance(operating_point),
            abort,
        )
    }

    /// The same loop gain around a retained shooting steady state, the one
    /// the `.PSS` before a `FROM=PSS` card solved.
    ///
    /// A smooth orbit is projected onto the same spectral basis and solved
    /// by the same system, so agreement between the two says the two steady
    /// states carry the loop alike. An orbit event shooting solved, whose
    /// switches change inside the period, is measured on the period's own
    /// recurrence, which moves each switch's instant with the injections.
    pub fn run_stb_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        config: StbConfig,
        operating_point: &super::super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        if operating_point.is_event_orbit() {
            return engine.run_event_stb(netlist, config, operating_point, abort);
        }
        engine.run_periodic_stb(
            netlist,
            config,
            PacOperatingPoint::Shooting(operating_point),
            abort,
        )
    }

    fn run_periodic_stb(
        &self,
        netlist: &Netlist,
        config: StbConfig,
        carrier: PacOperatingPoint<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        let progress = StudyProgress::new(abort)?;
        let setup = progress.stage(0.0, 0.2);
        let StbSweep {
            probe_name,
            frequencies,
            mut loop_gains,
            mut prepared_result,
            retained_result_values,
        } = self.prepare_stb_sweep(&config, &setup)?;

        // The periodic preparation reads a PAC configuration: one sideband,
        // sideband zero, and the deck's RELTOL for the conversion reach. Its
        // sweep is never run; the loop gain's own sweep is above.
        let reltol = self.voltage_reltol();
        let first_frequency = frequencies.first().copied().unwrap_or(config.freq_start);
        let mut pac = PacConfig::new()
            .with_sweep(first_frequency, first_frequency, 1)
            .with_sweep_type(PacSweepType::Linear)
            .with_sidebands(0, 0)
            .with_input_source(&probe_name);
        pac.reltol = reltol;
        let PreparedPeriodicAc {
            circuit,
            solver,
            state,
            node_names,
            conversion_reach,
            sweep: conversion,
            harmonics,
            ..
        } = self.prepare_periodic_ac(
            netlist,
            &mut pac,
            Some(carrier),
            PeriodicAcOutput::LoopGain,
            &setup,
        )?;

        let num_nodes = node_names.len();
        let periodic = |resolved: ResolvedProbe| -> Result<PeriodicProbe, SimulationError> {
            let branch = solver
                .periodic_voltage_source_branch(resolved.source)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "STB probe '{}' has no branch in the periodic system",
                        circuit.voltage_sources.names[resolved.source]
                    ))
                })?;
            Ok(PeriodicProbe {
                positive: resolved.positive - 1,
                negative: resolved.negative - 1,
                branch,
            })
        };
        let first = periodic(resolve_stb_probe(&circuit, &probe_name)?)?;
        let pair = resolve_stb_pair(&circuit, &probe_name, &config)?
            .map(|(second, sign)| periodic(second).map(|second| (second, sign)))
            .transpose()?;
        let unknowns = num_nodes
            .checked_add(solver.exact_mna_branches().len())
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "STB periodic node and branch count overflows this platform".to_string(),
                )
            })?;
        let mut system = PeriodicLoop {
            engine: self,
            solver,
            state,
            num_nodes,
            unknowns,
            first,
            pair,
            reach: conversion_reach,
            edges: conversion.edges,
            harmonics,
            reltol,
        };

        progress.report(0.2)?;
        let sweep = progress.stage(0.2, 0.95);
        let widest = conversion_window(0, 0, harmonics, harmonics);
        let mut widest_solved = (0, 0);
        let mut unsettled = 0_usize;
        let mut note = |reading: &Settled| {
            widest_solved = (
                widest_solved.0.min(reading.window.0),
                widest_solved.1.max(reading.window.1),
            );
            if !reading.settled {
                unsettled += 1;
            }
        };

        // DC is a separate experiment at zero offset, measured as `.STB`
        // measures it: a failure there leaves every swept point valid.
        let mut warnings = Vec::new();
        let dc_loop_gain = match system.settled_loop_gain(0.0, &sweep) {
            Ok(reading) => {
                note(&reading);
                Some(reading.gain)
            }
            Err(error @ SimulationError::Circuit(_)) => {
                warnings.push(format!("DC loop gain could not be measured: {error}"));
                None
            }
            Err(error) => return Err(error),
        };
        for (index, &frequency) in frequencies.iter().enumerate() {
            let reading = system.settled_loop_gain(frequency, &sweep)?;
            note(&reading);
            loop_gains.push(reading.gain);
            progress.report(0.2 + 0.75 * (index + 1) as f64 / frequencies.len() as f64)?;
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }

        let retained_result_values = self.refine_stb(
            &frequencies,
            &loop_gains,
            &mut prepared_result,
            retained_result_values,
            |frequency| {
                let reading = system.settled_loop_gain(frequency, &sweep)?;
                note(&reading);
                Ok(reading.gain)
            },
            &sweep,
        )?;

        if widest_solved != (0, 0) {
            log::info!(
                "STB solved sidebands {} to {} of the {:e} Hz steady state, the widest any \
                 frequency needed, to read its loop gain at sideband 0.",
                widest_solved.0,
                widest_solved.1,
                pac.fundamental_freq
            );
        }
        if unsettled > 0 {
            let total = frequencies.len()
                + prepared_result.margin_refinement.len()
                + usize::from(dc_loop_gain.is_some());
            let warning = format!(
                "At {unsettled} of {total} frequencies the loop gain still moved by more than \
                 RELTOL when the solve reached sidebands {} to {}, the most the steady state's \
                 {harmonics} harmonics allow; give the harmonic-balance analysis more harmonics.",
                widest.0, widest.1
            );
            log::warn!("{warning}");
            warnings.push(warning);
        }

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

impl PeriodicLoop<'_> {
    /// The loop gain at `offset`. Sideband zero is solved alone first, then
    /// with one conversion step of the pump on each side, then with twice
    /// that and so on, until two windows agree and neither probe solution
    /// can couple significantly beyond their boundary, or the carrier's
    /// widest window supplies the reference. The lone sideband costs one solve of
    /// the circuit's own size and gives the first pumped window something to
    /// be checked against. With nothing pumped it is the answer: sideband
    /// zero is coupled to no other.
    fn settled_loop_gain(
        &mut self,
        offset: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Settled, SimulationError> {
        let widest = conversion_window(0, 0, self.harmonics, self.harmonics);
        let mut window = (0, 0);
        let (mut gain, _) = self.loop_gain(offset, window, None, abort)?;
        let mut reach = self.reach;
        while reach > 0 && window != widest {
            let wider = conversion_window(0, 0, reach, self.harmonics);
            let threshold =
                (wider != widest).then(|| boundary_threshold(self.reltol, window != (0, 0)));
            let (wider_gain, active) = self.loop_gain(offset, wider, threshold, abort)?;
            let settled = (wider_gain - gain).norm() <= self.reltol * wider_gain.norm();
            window = wider;
            gain = wider_gain;
            if settled && !active {
                return Ok(Settled {
                    gain,
                    window,
                    settled,
                });
            }
            reach = reach.saturating_mul(2);
        }
        Ok(Settled {
            gain,
            window,
            settled: self.reach == 0,
        })
    }

    /// Tian's loop gain at `offset` with the sidebands `window` solved.
    fn loop_gain(
        &mut self,
        offset: Value,
        (low, high): (i32, i32),
        threshold: Option<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<(Complex64, bool), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (Ok(count), Ok(lead)) = (
            usize::try_from(i64::from(high) - i64::from(low) + 1),
            usize::try_from(-i64::from(low)),
        ) else {
            return Err(SimulationError::Circuit(format!(
                "STB solve window {low} to {high} does not hold sideband 0"
            )));
        };
        if lead >= count {
            return Err(SimulationError::Circuit(format!(
                "STB solve window {low} to {high} does not hold sideband 0"
            )));
        }
        self.engine
            .ensure_matrix_unknowns(lifted_dimension(self.unknowns, count)?)?;
        let num_nodes = self.num_nodes;
        let rows = |probe: &PeriodicProbe| loop_gain::ProbeRows {
            positive: probe.positive * count + lead,
            negative: probe.negative * count + lead,
            branch: (num_nodes + probe.branch) * count + lead,
        };

        // Column 0 drives a unit voltage in series with the probe, column 1 a
        // unit current into its + terminal, both at sideband zero. A pair
        // drives its second probe with the loop's sign in both, as `.STB` does.
        let one = Complex64::new(1.0, 0.0);
        let mut series = vec![(self.first.branch, one)];
        let mut injected = vec![(self.first.positive, one)];
        if let Some((second, sign)) = &self.pair {
            series.push((second.branch, Complex64::new(*sign, 0.0)));
            injected.push((second.positive, Complex64::new(*sign, 0.0)));
        }
        let excitations = [
            PeriodicAcExcitation {
                sideband: 0,
                injections: Vec::new(),
            },
            PeriodicAcExcitation {
                sideband: 0,
                injections: injected,
            },
        ];
        let branch_columns: [&[(usize, Complex64)]; 2] = [&series, &[]];
        let window = PeriodicSidebandWindow {
            offset_hz: offset,
            sideband_min: low,
            sideband_max: high,
        };
        let solve_error = |error: AnalysisHbError| match error {
            AnalysisHbError::Aborted => SimulationError::Aborted,
            error => {
                SimulationError::Circuit(format!("STB solve failed at {offset:.6e} Hz: {error}"))
            }
        };
        let mut solutions = [Vec::new(), Vec::new()];
        self.solver
            .solve_periodic_ac_each_with_branch_voltages(
                &self.state,
                window,
                &excitations,
                &branch_columns,
                abort,
                |column, solution| {
                    if abort.is_aborted() {
                        return Err(AnalysisHbError::Aborted);
                    }
                    if let Some(index) = solution
                        .iter()
                        .position(|value| !value.re.is_finite() || !value.im.is_finite())
                    {
                        return Err(AnalysisHbError::InvalidCircuit(format!(
                            "the periodic solve returned a non-finite value at lifted index \
                             {index}"
                        )));
                    }
                    let slot = solutions.get_mut(column).ok_or_else(|| {
                        AnalysisHbError::InvalidCircuit(format!(
                            "the periodic solve returned unexpected column {column}"
                        ))
                    })?;
                    *slot = solution;
                    Ok(())
                },
            )
            .map_err(solve_error)?;
        let [voltage, current] = solutions;
        let active = threshold.is_some_and(|threshold| {
            active_edges(&self.edges, &voltage, count, threshold)
                || active_edges(&self.edges, &current, count, threshold)
        });

        let first = rows(&self.first);
        let first_row = self
            .solver
            .periodic_ac_row(&self.state, window, first.positive)
            .map_err(solve_error)?;
        let gain = match &self.pair {
            None => {
                loop_gain::extract(first_row.iter().copied(), &voltage, &current, &first, abort)
            }
            Some((second, sign)) => {
                let second = rows(second);
                let second_row = self
                    .solver
                    .periodic_ac_row(&self.state, window, second.positive)
                    .map_err(solve_error)?;
                loop_gain::extract_pair(
                    [
                        (first_row.iter().copied(), &first),
                        (second_row.iter().copied(), &second),
                    ],
                    &voltage,
                    &current,
                    *sign,
                    abort,
                )
            }
        }?;
        Ok((gain, active))
    }
}
