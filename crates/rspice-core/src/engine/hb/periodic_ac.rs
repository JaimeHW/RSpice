//! Shared authenticated circuit and spectral-state preparation for PAC and PSP.
//!
//! Consumers bind their observations after one elaboration. A retained state
//! is authenticated against the same resolved circuit configuration used to
//! register exact MNA devices and branches.

use super::*;
use crate::analysis::pac::{ConversionSolve, ConversionStop, PacConfig};
use crate::analysis::s_param::MaterializedRfPort;
use crate::engine::analysis_capability::PeriodicCarrier;

type ResistorColumns = std::collections::BTreeMap<[usize; 2], Vec<(usize, Value)>>;

/// Reuse the resistor equations of one driven, fixed-window adjoint sweep.
/// Ordinary transfers only read their two terminal gains.
#[derive(Default)]
pub(super) struct CurrentTransfer {
    columns: Option<ResistorColumns>,
}

impl CurrentTransfer {
    pub(super) fn difference(
        &mut self,
        solver: &HbSolver,
        [p, n]: [usize; 2],
        read: impl Fn(usize) -> Result<Complex64, SimulationError>,
    ) -> Result<Complex64, SimulationError> {
        let (a, b) = (read(p)?, read(n)?);
        if crate::engine::transfer::cancellation(a, b) {
            let columns = self
                .columns
                .get_or_insert_with(|| solver.adjoint_resistor_columns());
            let equation = columns
                .get(&[p, n])
                .map(|terms| (terms, 1.0))
                .or_else(|| columns.get(&[n, p]).map(|terms| (terms, -1.0)));
            if let Some((terms, sign)) = equation {
                let mut sum = Complex64::ZERO;
                let mut rest = Complex64::ZERO;
                let mut scale = 0.0;
                for &(row, weight) in terms {
                    let term = read(row)? * weight;
                    scale += term.re.abs().max(term.im.abs());
                    crate::numerics::compensated_add(&mut sum.re, &mut rest.re, term.re);
                    crate::numerics::compensated_add(&mut sum.im, &mut rest.im, term.im);
                }
                if scale < a.re.abs().max(a.im.abs()) {
                    return Ok((sum + rest) * sign);
                }
            }
        }
        Ok(a - b)
    }
}

pub(super) enum PacOperatingPoint<'a> {
    Shooting(&'a super::super::PssOperatingPoint),
    HarmonicBalance(&'a HbOperatingPoint),
}

pub(super) enum PeriodicAcOutput {
    NodeSpectra,
    /// One forward transfer from a particular source and input sideband.
    SingleTransfer,
    PortScattering,
    /// A loop gain read at sideband zero. Its caller widens the solve from
    /// the returned window until the loop gain settles, and accounts for its
    /// own result.
    LoopGain,
    /// Every source's transfer into one output, read from transposed solves.
    /// The caller qualifies what it retains once it has resolved its sources.
    SourceTransfers,
}

impl PeriodicAcOutput {
    /// The analysis a sentence about this preparation names.
    fn analysis(&self) -> &'static str {
        match self {
            Self::NodeSpectra | Self::PortScattering | Self::LoopGain => "PAC",
            Self::SingleTransfer | Self::SourceTransfers => ".PXF",
        }
    }
}

pub(super) struct PreparedPeriodicAc {
    pub circuit: CircuitData,
    pub solver: HbSolver,
    pub state: HbSolverState,
    pub node_names: Vec<String>,
    pub branch_names: Vec<String>,
    pub rf_ports: Vec<MaterializedRfPort>,
    pub lifted_unknowns: usize,
    pub sweep: ConversionSweep,
    /// The farthest harmonic one conversion step of the steady state
    /// reaches; zero for port scattering, which does not read it.
    pub conversion_reach: usize,
    /// Harmonics the steady state holds, which bound every solve window.
    pub harmonics: usize,
}

/// Why a steady state cannot be linearized with the phases it has.
pub(super) fn wrapped_phase_error(error: crate::analysis::HbError) -> SimulationError {
    let reason = match error {
        crate::analysis::HbError::InvalidCircuit(reason) => reason,
        other => other.to_string(),
    };
    SimulationError::Circuit(format!(
        "a small signal cannot be solved about this steady state: {reason}"
    ))
}

impl Engine {
    pub(super) fn prepare_periodic_ac(
        &self,
        netlist: &Netlist,
        config: &mut PacConfig,
        operating_point: Option<PacOperatingPoint<'_>>,
        output: PeriodicAcOutput,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPeriodicAc, SimulationError> {
        let reuse_kind = match output {
            PeriodicAcOutput::NodeSpectra => crate::identity::AnalysisKind::Pac,
            PeriodicAcOutput::SingleTransfer => crate::identity::AnalysisKind::Pxf,
            PeriodicAcOutput::PortScattering => crate::identity::AnalysisKind::Psp,
            PeriodicAcOutput::LoopGain => crate::identity::AnalysisKind::Stb,
            PeriodicAcOutput::SourceTransfers => crate::identity::AnalysisKind::Hbxf,
        };
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if let Some(operating_point) = &operating_point {
            config.fundamental_freq = match operating_point {
                PacOperatingPoint::Shooting(point) => point.analysis().result.frequency,
                PacOperatingPoint::HarmonicBalance(point) => point.config().fundamental_freq,
            };
        }
        let analysis = output.analysis();
        if !config.fundamental_freq.is_finite() || config.fundamental_freq <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "{analysis} requires a positive fundamental frequency"
            )));
        }
        config
            .validate()
            .map_err(|e| SimulationError::Circuit(format!("Invalid {analysis} config: {e}")))?;
        let frequency_count = config.frequency_point_count().map_err(|error| {
            SimulationError::Circuit(format!("Invalid {analysis} frequency sweep: {error}"))
        })?;
        let sideband_count = config.num_sidebands();
        let result_record_count = frequency_count.checked_mul(sideband_count).ok_or_else(|| {
            SimulationError::Circuit(format!(
                "{analysis} result grid {frequency_count} frequencies x {sideband_count} sidebands overflows this platform"
            ))
        })?;

        // Spectra always need the m=0 drive. Keep the requested result axes
        // intact and include the drive before checking the largest G[k-m]
        // index or adding any padding for internal conversion paths.
        let (base_min, base_max) = match output {
            PeriodicAcOutput::NodeSpectra => {
                (config.sideband_min.min(0), config.sideband_max.max(0))
            }
            _ => (config.sideband_min, config.sideband_max),
        };
        let span = usize::try_from(i64::from(base_max) - i64::from(base_min)).unwrap_or(usize::MAX);
        let extreme = usize::try_from(
            i64::from(config.sideband_min)
                .unsigned_abs()
                .max(i64::from(config.sideband_max).unsigned_abs()),
        )
        .unwrap_or(usize::MAX);
        // Eight harmonics is a default for a carrier solved here, not a
        // minimum imposed on an explicitly configured retained carrier.
        let op_harmonics = span
            .max(extreme)
            .max(if operating_point.is_some() { 1 } else { 8 });
        if let Some(operating_point) = &operating_point {
            let (capacity, shooting) = match operating_point {
                PacOperatingPoint::Shooting(point) => (point.spectral_harmonic_capacity(), true),
                PacOperatingPoint::HarmonicBalance(point) => {
                    (point.spectral_harmonic_capacity(), false)
                }
            };
            if op_harmonics > capacity {
                return Err(SimulationError::Circuit(sideband_capacity_refusal(
                    config,
                    op_harmonics,
                    capacity,
                    shooting,
                )));
            }
        }

        // A shooting orbit is projected onto every harmonic its samples
        // resolve, as periodic noise projects it: the conversion matrix is a
        // linearization about the whole waveform, not about the sideband
        // window's share of it.
        let mut hb_config = match &operating_point {
            Some(PacOperatingPoint::HarmonicBalance(point)) => point.config().clone(),
            Some(PacOperatingPoint::Shooting(point)) => HbConfig::new(config.fundamental_freq)
                .with_harmonics(point.spectral_harmonic_capacity())
                .with_oversample(2),
            None => HbConfig::new(config.fundamental_freq)
                .with_harmonics(op_harmonics)
                .with_oversample(4),
        };
        // PAC's tolerances govern an operating point solved here. Linearized
        // sideband systems use the periodic solver's own residual certification.
        if !matches!(operating_point, Some(PacOperatingPoint::HarmonicBalance(_))) {
            hb_config.tolerance = config.reltol;
            hb_config.abstol = config.abstol;
        }
        let hb_config = self.hb_config_for_netlist(netlist, hb_config)?;
        self.hb_validate_config(&hb_config)?;
        if let Some(PacOperatingPoint::HarmonicBalance(point)) = &operating_point {
            point.authenticate_for_reuse(netlist, &self.config, &hb_config)?;
        }
        if let Some(PacOperatingPoint::Shooting(point)) = &operating_point {
            point.authenticate_for_reuse(netlist, &self.config, point.config(), reuse_kind)?;
        }

        let built = self.build_circuit_with_rf_ports(netlist, &[], abort)?;
        let (circuit, rf_ports) = (built.circuit, built.rf_ports);
        // Every periodic small-signal analysis prepared here asks the capability
        // gate here rather than in each caller, because this is the only place
        // the circuit exists before the periodic operating point is either
        // projected from a retained carrier or solved outright — and without
        // it the harmonic system would be assembled with a mixed host's
        // equations simply absent, which answers rather than refuses.
        // The carrier decides what Verilog-A it linearizes: harmonic balance's
        // own F/Q samples of its spectrum, or of a shooting orbit, which
        // carries the modules whose state is the charges they contribute.
        Self::ensure_carrier_analysis_capability(
            &circuit,
            match output {
                PeriodicAcOutput::SingleTransfer | PeriodicAcOutput::SourceTransfers => {
                    crate::engine::CapabilityAnalysis::Pxf
                }
                PeriodicAcOutput::NodeSpectra
                | PeriodicAcOutput::PortScattering
                | PeriodicAcOutput::LoopGain => crate::engine::CapabilityAnalysis::Pac,
            },
            match &operating_point {
                Some(PacOperatingPoint::Shooting(_)) => PeriodicCarrier::Shooting,
                Some(PacOperatingPoint::HarmonicBalance(_)) | None => {
                    PeriodicCarrier::HarmonicBalance
                }
            },
        )?;
        let hb_config = match &operating_point {
            Some(PacOperatingPoint::HarmonicBalance(_)) => hb_config,
            point => self.hb_config_for_dependent_sources(
                &circuit,
                hb_config,
                match point {
                    Some(PacOperatingPoint::Shooting(point)) => {
                        Some(point.spectral_harmonic_capacity())
                    }
                    _ => None,
                },
                abort,
            )?,
        };
        let op_harmonics = hb_config.num_harmonics;
        let num_nodes = circuit.num_nodes();
        if num_nodes == 0 {
            return Err(SimulationError::Circuit("Circuit has no nodes".to_string()));
        }
        let periodic_branches = circuit
            .num_branches()
            .checked_add(Self::hb_periodic_extra_branch_count(&circuit)?)
            .and_then(|count| count.checked_add(circuit.behavioral_sources.integral_count()))
            .and_then(|count| count.checked_add(circuit.capacitors.periodic_auxiliary_count()))
            .and_then(|count| count.checked_add(Self::hb_device_auxiliary_count(&circuit)))
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "PAC canonical and distributed-network branch count overflows this platform"
                        .to_string(),
                )
            })?;
        let periodic_unknowns = num_nodes.checked_add(periodic_branches).ok_or_else(|| {
            SimulationError::Circuit(
                "PAC periodic node and branch count overflows this platform".to_string(),
            )
        })?;
        // The asked window is the least the solve can be, so a run that
        // cannot hold even that is refused before any steady state is solved.
        let base_count = span.checked_add(1).ok_or_else(|| {
            SimulationError::Circuit("PAC solve window overflows this platform".into())
        })?;
        self.ensure_matrix_unknowns(lifted_dimension(periodic_unknowns, base_count)?)?;
        let retained_complex_values = match output {
            PeriodicAcOutput::SingleTransfer => Some(frequency_count),
            PeriodicAcOutput::NodeSpectra => result_record_count
                .checked_mul(periodic_unknowns)
                .and_then(|spectra| {
                    let conversion = if config.output_node.is_some() {
                        frequency_count
                            .checked_mul(sideband_count)?
                            .checked_mul(sideband_count)?
                    } else {
                        0
                    };
                    spectra.checked_add(conversion)
                }),
            PeriodicAcOutput::PortScattering => {
                if rf_ports.is_empty() {
                    return Err(crate::analysis::s_param::PortError::NoPortsDeclared.into());
                }
                let columns = rf_ports.len().checked_mul(sideband_count);
                columns
                    .and_then(|n| n.checked_mul(n))
                    .and_then(|n| n.checked_mul(frequency_count))
            }
            PeriodicAcOutput::LoopGain | PeriodicAcOutput::SourceTransfers => Some(0),
        }
        .ok_or_else(|| {
            SimulationError::Circuit("periodic AC result dimensions overflow this platform".into())
        })?;
        self.ensure_result_values(retained_complex_values.checked_mul(2).ok_or_else(|| {
            SimulationError::Circuit(
                "periodic AC scalar-value count overflows this platform".into(),
            )
        })?)?;
        if let Some(summary) =
            periodic_capability::summarize(&periodic_capability::periodic_residual_gaps(&circuit))
        {
            return Err(HbError::UnsupportedNonlinearDevices(summary).into());
        }
        if let Some(summary) =
            periodic_capability::summarize(&periodic_capability::periodic_descriptor_gaps(&circuit))
        {
            return Err(SimulationError::unsupported_capability(
                "analysis.pac.periodic_mna",
                format!(
                    "{} exact periodic MNA is unavailable because the circuit contains {summary}",
                    output.analysis()
                ),
            ));
        }

        // A steady state solved here would put the instants of a switch that
        // changes state within the period on the sample grid; refuse it first.
        if operating_point.is_none() {
            let period = self.hb_switch_period(netlist, &circuit, &hb_config, None, None, abort)?;
            Self::hb_refuse_toggling_switches(
                netlist,
                &circuit,
                &hb_config,
                period.as_ref(),
                reuse_kind,
            )?;
        }

        let drive_tones = Self::hb_collect_drive_tones(&hb_config)?;

        let mut solver = self.new_hb_solver(hb_config.clone(), num_nodes)?;
        let node_names = self.hb_build_node_names(&circuit, num_nodes);
        solver.set_node_names(node_names.clone());

        // Use one canonical exact-MNA solver for both the large-signal
        // operating point and its periodic small-signal linearization. The
        // authored source spectra must be registered before the canonical
        // V/L/R branch map so its voltage-source descriptors retain the same
        // large-signal constraints Newton solves. Keeping one registry also
        // makes branch identity drift between the producer and consumer
        // structurally impossible.
        self.hb_stamp_resistors(&circuit, &mut solver);
        self.hb_stamp_capacitors(&circuit, &mut solver);
        self.hb_stamp_voltage_sources(&circuit, &mut solver, &hb_config, &drive_tones)?;
        self.hb_stamp_periodic_mna_branches(&circuit, &mut solver)?;
        self.hb_stamp_current_sources(&circuit, &mut solver, &hb_config, &drive_tones)?;

        let has_nonlinear = periodic_capability::has_exact_periodic_nonlinear_devices(&circuit);
        if has_nonlinear {
            self.hb_stamp_supported_nonlinear_devices(
                &circuit,
                &mut solver,
                num_nodes,
                BehavioralBasis::Periodic {
                    autonomous: false,
                    retained: operating_point.is_some(),
                    abort,
                },
            )?;
        }
        let mut branch_names = solver.try_periodic_mna_branch_names().map_err(|error| {
            SimulationError::Circuit(format!(
                "PAC branch-result metadata construction failed: {error}"
            ))
        })?;

        if let Some(PacOperatingPoint::HarmonicBalance(point)) = &operating_point {
            point.authenticate_for_reuse(netlist, &self.config, &hb_config)?;
        }
        if let Some(PacOperatingPoint::Shooting(point)) = &operating_point {
            point.authenticate_for_reuse(netlist, &self.config, point.config(), reuse_kind)?;
        }

        let solve_operating_point = operating_point.is_none();
        let mut state = if let Some(operating_point) = operating_point {
            match operating_point {
                PacOperatingPoint::Shooting(point) => self.hb_state_from_pss_operating_point(
                    point,
                    &circuit,
                    &hb_config,
                    &node_names,
                    &branch_names,
                    abort,
                )?,
                PacOperatingPoint::HarmonicBalance(point) => point.to_solver_state(
                    &node_names,
                    &branch_names[..solver.physical_branch_count()],
                    &branch_names[solver.physical_branch_count()..],
                )?,
            }
        } else {
            HbSolverState::new(num_nodes, op_harmonics)
        };
        let branch_count = branch_names.len();
        state
            .try_prepare_mna_branches(branch_count, hb_config.num_harmonics)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "PAC operating-point MNA state construction failed: {error}"
                ))
            })?;
        // A retained orbit's `idtmod` phases keep the turns it solved with.
        if !solve_operating_point {
            solver
                .adopt_wrapped_turns(&state)
                .map_err(wrapped_phase_error)?;
        }
        if solve_operating_point {
            if has_nonlinear {
                self.hb_solve_from_start(
                    (netlist, &hb_config),
                    &mut solver,
                    None,
                    &node_names,
                    abort,
                    |solver| solver.solve_newton_with_abort(&mut state, abort),
                )?
                .map_err(|e| match e {
                    crate::analysis::HbError::Aborted => SimulationError::Aborted,
                    e @ crate::analysis::HbError::SwitchesToggle { .. } => {
                        super::hb_kernel_error(e)
                    }
                    _ => SimulationError::Circuit(format!("PAC operating-point solve failed: {e}")),
                })?;
            } else {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                self.hb_solve_from_start(
                    (netlist, &hb_config),
                    &mut solver,
                    None,
                    &node_names,
                    abort,
                    |solver| solver.solve_linear(&mut state),
                )?
                .map_err(|e| {
                    SimulationError::Circuit(format!("PAC operating-point solve failed: {e}"))
                })?;
            }
        }
        if num_nodes.checked_add(branch_count) != Some(periodic_unknowns) {
            return Err(SimulationError::Circuit(format!(
                "PAC periodic solver exposes {num_nodes} nodes and {branch_count} branches, but resource qualification used {periodic_unknowns} MNA unknowns"
            )));
        }

        // One conversion step gives the initial window. The solved signals
        // determine whether a second step can take a path outside it.
        let edges = match output {
            PeriodicAcOutput::NodeSpectra
            | PeriodicAcOutput::SingleTransfer
            | PeriodicAcOutput::LoopGain
            | PeriodicAcOutput::SourceTransfers => {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                solver
                    .conversion_edges(
                        &state,
                        config.reltol,
                        matches!(output, PeriodicAcOutput::SourceTransfers),
                    )
                    .map_err(|error| {
                        SimulationError::Circuit(format!(
                            "{} could not read the steady state's conversion spectra: {error}",
                            output.analysis()
                        ))
                    })?
            }
            PeriodicAcOutput::PortScattering => Vec::new(),
        };
        let conversion_reach = edges.iter().map(|&(_, reach)| reach).max().unwrap_or(0);
        let (solve_sideband_min, solve_sideband_max) =
            conversion_window(base_min, base_max, conversion_reach, op_harmonics);
        let solve_sideband_count =
            usize::try_from(i64::from(solve_sideband_max) - i64::from(solve_sideband_min) + 1)
                .map_err(|_| SimulationError::Circuit("PAC solve window is empty".to_string()))?;
        let lifted_unknowns = lifted_dimension(periodic_unknowns, solve_sideband_count)?;
        self.ensure_matrix_unknowns(lifted_unknowns)?;

        // Auxiliary integral coordinates participate in every solve, but have
        // integrand-seconds units and must never be published as branch currents.
        branch_names.truncate(solver.physical_branch_count());
        Ok(PreparedPeriodicAc {
            circuit,
            solver,
            state,
            node_names,
            branch_names,
            rf_ports,
            lifted_unknowns,
            sweep: ConversionSweep {
                analysis,
                base: (base_min, base_max),
                periodic_unknowns,
                reach: conversion_reach,
                harmonics: op_harmonics,
                edges,
            },
            conversion_reach,
            harmonics: op_harmonics,
        })
    }
}

/// A sweep uses one common window so every reported point, including a
/// phase derivative, is measured on the same truncated operator.
pub(super) struct ConversionSweep {
    analysis: &'static str,
    base: (i32, i32),
    periodic_unknowns: usize,
    reach: usize,
    harmonics: usize,
    pub edges: Vec<(usize, usize)>,
}

pub(super) struct ConversionPass<'a> {
    pub bounds: (i32, i32),
    pub lifted_unknowns: usize,
    pub count: usize,
    pub compare: bool,
    config: &'a PacConfig,
    edges: &'a [(usize, usize)],
    active: bool,
    changed: bool,
}

impl ConversionPass<'_> {
    /// A path may be invisible at the observation for several successive
    /// windows. Check every unknown that *drives* a pumped coefficient,
    /// including intermediate branch equations and the adjoint's rows.
    pub fn inspect(&mut self, solution: &[Complex64]) {
        if !self.active {
            let threshold = boundary_threshold(self.config.reltol, self.compare);
            self.active = active_edges(self.edges, solution, self.count, threshold);
        }
    }

    /// Compare prior and current results in place, before replacing them.
    /// A near-cancelled differential signal needs an absolute error term.
    pub fn observe(&mut self, prior: Complex64, value: Complex64) {
        if self.compare && !self.changed {
            self.changed = (prior - value).norm()
                > self.config.abstol + self.config.reltol * prior.norm().max(value.norm());
        }
    }
}

/// The first pumped window has no pumped reference. On wider windows
/// every observation must also agree with its previous value, so avoid
/// following tails far below RELTOL, including shooting projection noise.
pub(super) fn boundary_threshold(reltol: Value, compare: bool) -> Value {
    reltol.min(if compare { 1e-3 } else { 1e-8 })
}

/// If an edge can pump across the boundary, even equal observations on two
/// grids can be premature. Scale the boundary relative to each unknown's
/// own amplitude to keep weak paths visible.
pub(super) fn active_edges(
    edges: &[(usize, usize)],
    solution: &[Complex64],
    count: usize,
    threshold: Value,
) -> bool {
    edges.iter().any(|&(unknown, reach)| {
        let row = &solution[unknown * count..(unknown + 1) * count];
        let width = reach.min(count);
        let peak = |values: &[Complex64]| values.iter().map(|v| v.norm()).fold(0.0, Value::max);
        let boundary = peak(&row[..width]).max(peak(&row[count - width..]));
        boundary > 0.0 && boundary > threshold * peak(row)
    })
}

impl ConversionSweep {
    pub fn run(
        &self,
        engine: &Engine,
        config: &PacConfig,
        mut solve: impl FnMut(&mut ConversionPass<'_>) -> Result<(), SimulationError>,
    ) -> Result<ConversionSolve, SimulationError> {
        let window = |reach| conversion_window(self.base.0, self.base.1, reach, self.harmonics);
        let widest = window(self.harmonics);
        let mut reach = self.reach;
        let mut windows = 0;
        loop {
            windows += 1;
            let bounds = window(reach);
            let count = usize::try_from(i64::from(bounds.1) - i64::from(bounds.0) + 1)
                .map_err(|_| SimulationError::Circuit("PAC solve window is empty".into()))?;
            let lifted_unknowns = lifted_dimension(self.periodic_unknowns, count)?;
            engine.ensure_matrix_unknowns(lifted_unknowns)?;
            let mut pass = ConversionPass {
                bounds,
                count,
                lifted_unknowns,
                config,
                compare: reach != self.reach && bounds != widest,
                edges: if bounds == widest { &[] } else { &self.edges },
                active: false,
                changed: false,
            };
            solve(&mut pass)?;
            if bounds == widest || (!pass.active && !pass.changed) {
                if reach != self.reach {
                    let reason = if bounds == widest {
                        "the widest window the steady state supports"
                    } else {
                        "the requested responses settled and no significant boundary coupling remains"
                    };
                    log::info!(
                        "{} solved sidebands {} to {} to report {} to {} after widening for multistage conversion, {}.",
                        self.analysis,
                        bounds.0,
                        bounds.1,
                        config.sideband_min,
                        config.sideband_max,
                        reason
                    );
                } else if bounds != (config.sideband_min, config.sideband_max) {
                    log::info!(
                        "{}",
                        solved_window_line(self.analysis, config, bounds, reach, self.harmonics)
                    );
                }
                let stop = if self.reach == 0 {
                    ConversionStop::Uncoupled
                } else if bounds == widest {
                    ConversionStop::CarrierLimit
                } else if windows == 1 {
                    ConversionStop::BoundaryQuiet
                } else {
                    ConversionStop::Converged
                };
                return Ok(ConversionSolve {
                    sideband_min: bounds.0,
                    sideband_max: bounds.1,
                    carrier_harmonics: self.harmonics,
                    windows,
                    stop,
                });
            }
            reach = reach.saturating_mul(2).max(1).min(self.harmonics);
        }
    }
}

/// The sidebands to solve so the asked window `[min, max]` keeps every
/// conversion step of `reach` harmonics: the asked window grown by `reach`
/// on each side, within what a steady state of `harmonics` harmonics holds,
/// which is a span of at most `harmonics` reaching no sideband beyond it.
/// Where that bound cuts, it cuts both sides alike, never into the asked
/// window. An asked window the harmonics cannot hold is returned as asked;
/// the caller has already refused it.
pub(super) fn conversion_window(min: i32, max: i32, reach: usize, harmonics: usize) -> (i32, i32) {
    let asked = (min, max);
    let (min, max) = (i64::from(min), i64::from(max));
    let (Ok(reach), Ok(harmonics)) = (i64::try_from(reach), i64::try_from(harmonics)) else {
        return asked;
    };
    if max - min >= harmonics || min.abs().max(max.abs()) > harmonics {
        return asked;
    }
    let reach = reach.min(harmonics);
    let mut low = (min - reach).max(-harmonics);
    let mut high = (max + reach).min(harmonics);
    let excess = (high - low - harmonics).max(0);
    let mut cut_low = (excess - excess / 2).min(min - low);
    let cut_high = (excess - cut_low).min(high - max);
    cut_low = excess - cut_high;
    low += cut_low;
    high -= cut_high;
    match (i32::try_from(low), i32::try_from(high)) {
        (Ok(low), Ok(high)) => (low, high),
        _ => asked,
    }
}

/// `unknowns` MNA unknowns on each of `sidebands` sidebands.
pub(super) fn lifted_dimension(
    unknowns: usize,
    sidebands: usize,
) -> Result<usize, SimulationError> {
    unknowns.checked_mul(sidebands).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "PAC lifted dimension {unknowns} MNA unknowns x {sidebands} sidebands overflows this platform"
        ))
    })
}

/// The run-log line saying how much wider than asked `analysis` solved, and
/// why.
fn solved_window_line(
    analysis: &str,
    config: &PacConfig,
    (low, high): (i32, i32),
    reach: usize,
    harmonics: usize,
) -> String {
    let solved = format!(
        "{analysis} solved sidebands {low} to {high} to report {} to {}",
        config.sideband_min, config.sideband_max
    );
    if !(config.sideband_min..=config.sideband_max).contains(&0) {
        return format!(
            "{solved}, including the central drive and conversion paths within the steady state's {harmonics} harmonics."
        );
    }
    let reach_wide = i64::try_from(reach).unwrap_or(i64::MAX);
    let holds_reach = i64::from(low) <= i64::from(config.sideband_min).saturating_sub(reach_wide)
        && i64::from(high) >= i64::from(config.sideband_max).saturating_add(reach_wide);
    if holds_reach {
        format!(
            "{solved}, because the steady state's pumped conductance and capacitance stay above \
             RELTOL out to harmonic {reach}."
        )
    } else if reach < harmonics {
        format!(
            "{solved}, the most the steady state's {harmonics} harmonics allow, though its pumped \
             conductance and capacitance stay above RELTOL out to harmonic {reach}."
        )
    } else {
        format!(
            "{solved}, the most the steady state's {harmonics} harmonics allow; its pumped \
             conductance and capacitance are still above RELTOL at harmonic {harmonics}."
        )
    }
}

/// Why a retained steady state cannot carry the asked sidebands, and the two
/// ways to change the deck so it can.
fn sideband_capacity_refusal(
    config: &PacConfig,
    needed: usize,
    capacity: usize,
    shooting: bool,
) -> String {
    let (kind, holds, remedy) = if shooting {
        (
            "shooting",
            "resolves",
            format!(
                "Give the shooting analysis at least {} points per period",
                2 * needed
            ),
        )
    } else {
        (
            "harmonic-balance",
            "keeps",
            format!("Give the harmonic-balance analysis {needed} harmonics"),
        )
    };
    let reach = capacity / 2;
    let narrower = if reach == 0 {
        "keep only sideband 0".to_string()
    } else {
        format!("keep the sidebands within -{reach} to {reach}")
    };
    format!(
        "PAC reports sidebands {} to {}, which need {needed} harmonics of the {kind} steady \
         state it linearizes around, but that steady state {holds} {capacity}. {remedy}, or \
         {narrower}.",
        config.sideband_min, config.sideband_max
    )
}

#[cfg(test)]
mod tests {
    use super::conversion_window;

    #[test]
    fn conversion_convergence_requires_quiet_edges_and_agreement_at_each_observation() {
        use super::{ConversionStop, ConversionSweep, Engine, PacConfig};
        use crate::Complex64;

        let config = PacConfig::new()
            .with_sidebands(0, 0)
            .with_tolerances(1e-3, 1e-12);
        let sweep = ConversionSweep {
            analysis: "PAC",
            base: (0, 0),
            periodic_unknowns: 1,
            reach: 1,
            harmonics: 32,
            edges: vec![(0, 1)],
        };
        for (tail, expected, windows) in [
            (1e-5, ConversionStop::Converged, 3),
            (1e-2, ConversionStop::CarrierLimit, 5),
        ] {
            let result = sweep
                .run(&Engine::default(), &config, |pass| {
                    let mut row = vec![Complex64::default(); pass.count];
                    row[pass.count / 2].re = 1.0;
                    row[0].re = tail;
                    pass.inspect(&row);
                    // A small absolute change near cancellation must still
                    // require another comparison after the boundary settles.
                    if pass.count == 5 {
                        pass.observe(Complex64::default(), Complex64::new(1e-9, 0.0));
                    } else {
                        pass.observe(Complex64::default(), Complex64::new(1e-14, 0.0));
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!((result.stop, result.windows), (expected, windows));
            result.validate(0, 0).unwrap();
        }
    }

    /// A periodic small-signal run linearizes about one steady state, so it
    /// evaluates the devices over the period for their conductance and
    /// capacitance spectra once: not again for each frequency point, each
    /// sideband or each excitation column.
    #[test]
    fn a_periodic_small_signal_run_builds_its_spectra_once() {
        use crate::abort_signal::NoAbort;
        use crate::analysis::harmonic_balance::small_signal_spectra_builds;
        use crate::analysis::pac::{PacConfig, PacSweepType};
        use crate::analysis::pss::PssConfig;
        use crate::engine::{Engine, SimulationConfig};
        use crate::netlist::Netlist;

        let netlist = Netlist::parse(
            "* rectifying diode\nV1 in 0 SIN(0 2 1meg)\nD1 in out DM\nR1 out 0 1k\n\
             C1 out 0 100p\n.model DM D(IS=1e-14)\n.end\n",
        )
        .unwrap();
        let engine = Engine::new(SimulationConfig::default());
        let point = engine
            .run_pss_operating_point_with_abort(
                &netlist,
                PssConfig::new(1e6).with_points_per_period(64),
                &NoAbort,
            )
            .unwrap();
        let before = small_signal_spectra_builds();
        let pac = engine
            .run_pac_from_pss_with_abort(
                &netlist,
                PacConfig::new()
                    .with_fundamental(1e6)
                    .with_sweep(1e5, 4e5, 4)
                    .with_sweep_type(PacSweepType::Linear)
                    .with_sidebands(-2, 2)
                    .with_input_source("V1")
                    .with_output_node("out"),
                &point,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(pac.result.frequencies.len(), 4);
        assert_eq!(small_signal_spectra_builds() - before, 1, "PAC");

        let before = small_signal_spectra_builds();
        let pnoise = engine
            .run_pnoise_from_pss_with_abort(
                &netlist,
                &[1e5, 2e5, 3e5],
                "out",
                None,
                Some("V1"),
                2,
                &point,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(pnoise.output_noise.len(), 3);
        assert_eq!(small_signal_spectra_builds() - before, 1, "PNOISE");
    }

    #[test]
    fn the_solve_window_grows_the_asked_sidebands_by_the_conversion_reach() {
        // Nothing pumped: solved as asked.
        assert_eq!(conversion_window(-3, 3, 0, 32), (-3, 3));
        // Grown by the reach on each side.
        assert_eq!(conversion_window(-3, 3, 4, 32), (-7, 7));
        assert_eq!(conversion_window(0, 5, 1, 8), (-1, 6));
        // A reach the harmonics cannot hold is cut to their span, alike on
        // both sides of the asked window.
        assert_eq!(conversion_window(-3, 3, 32, 32), (-16, 16));
        assert_eq!(conversion_window(-1, 1, 7, 7), (-3, 4));
        assert_eq!(conversion_window(-3, 3, 100, 32), (-16, 16));
        // Never past the harmonic count, and never cut into the asked window.
        assert_eq!(conversion_window(5, 8, 2, 8), (3, 8));
        assert_eq!(conversion_window(5, 8, 8, 8), (0, 8));
        assert_eq!(conversion_window(-8, -6, 8, 8), (-8, 0));
        // A window already as wide as the harmonics allow is solved as asked.
        assert_eq!(conversion_window(-4, 4, 8, 8), (-4, 4));
        assert_eq!(conversion_window(-5, 5, 8, 8), (-5, 5));
    }
}
