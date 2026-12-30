//! Periodic port scattering from one authenticated circuit and linearization.

mod card;
mod noise;

pub use noise::PspNoiseCorrelation;

use super::periodic_ac::{
    ConversionSweep, PacOperatingPoint, PeriodicAcOutput, PreparedPeriodicAc, conversion_edges,
};
use super::*;
use crate::analysis::HbError;
use crate::analysis::harmonic_balance::{
    PeriodicAcExcitation, PeriodicCurrentTransfer, PeriodicNoiseSource, PeriodicSidebandWindow,
};
use crate::analysis::pac::{ConversionSolve, PacConfig};
use crate::analysis::s_param::{
    NetworkError, PortRealization, SMatrix, SParameterPort, s_column_from_port_voltages,
};

/// Periodic scattering at the authored, real power-wave reference impedances.
#[derive(Debug)]
pub struct PspAnalysisResult {
    /// Physical ports in ascending port-number order, after elaboration.
    pub ports: Vec<SParameterPort>,
    /// Actual frequency of the retained periodic operating point, in hertz.
    pub fundamental_freq: Value,
    /// First retained sideband.
    pub sideband_min: i32,
    /// Last retained sideband (inclusive).
    pub sideband_max: i32,
    /// One lifted scattering matrix per offset frequency. Rows and columns
    /// are physical-port-major, then ascending sideband, both one-based in
    /// `SMatrix`. Thus `(port_index * sideband_count + sideband_offset + 1)`
    /// identifies a wave channel; it does not identify an additional circuit port.
    pub data: Vec<SMatrix>,
    /// Intrinsic device noise waves at the same authored references and
    /// channel order as `data`. External port-termination noise is excluded.
    pub noise: Option<Vec<PspNoiseCorrelation>>,
    /// The temperature each port's termination makes its noise at, in
    /// kelvin, in `ports`' order: the circuit's unless the port states
    /// `NOISETEMP=`, and zero for a noiseless one.
    pub termination_noise_temperatures_kelvin: Vec<Value>,
    /// The noise parameters a `.PSP` or `.HBSP` card's `NOISEIN=` and
    /// `NOISEOUT=` ask for, and the parameters at each offset, between the
    /// reported channels.
    pub noise_parameters: Option<PspNoiseParameters>,
    /// The sidebands every offset was solved over, which hold the reported
    /// ones, and why the solve grew no wider.
    pub conversion_solve: Option<ConversionSolve>,
}

/// The noise parameters a card asks for, offset by offset.
#[derive(Debug, Clone)]
pub struct PspNoiseParameters {
    pub reference: crate::analysis::s_param::PeriodicPortNoiseReference,
    pub points: Vec<crate::analysis::s_param::PeriodicPortNoiseParameters>,
}

impl PspAnalysisResult {
    /// The noise parameters `reference` asks for at each offset, read on
    /// the reported single-ended ports: their scattering, their intrinsic
    /// noise waves, and each termination at the temperature the reference
    /// gives it, at every solved sideband, so the parameters do not depend on
    /// how many sidebands are reported. Every port must be reported, since a
    /// port left out still terminates the network and its noise reaches the
    /// output through channels the reported matrix no longer holds; the
    /// caller checks that.
    pub fn derive_noise_parameters_with_abort(
        &self,
        reference: &crate::analysis::s_param::PeriodicPortNoiseReference,
        boltzmann: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<crate::analysis::s_param::PeriodicPortNoiseParameters>, NetworkError> {
        use crate::analysis::s_param;
        let Some(points) = &self.noise else {
            return Err(NetworkError::NumericalFailure(
                "noise parameters need the noise correlations".into(),
            ));
        };
        if points.len() != self.data.len() {
            return Err(NetworkError::NumericalFailure(
                "the noise and scattering grids differ".into(),
            ));
        }
        let references = self.ports.iter().map(|port| port.z0).collect::<Vec<_>>();
        let mut parameters = Vec::with_capacity(points.len());
        for (point, scattering) in points.iter().zip(&self.data) {
            if abort.is_aborted() {
                return Err(NetworkError::Aborted);
            }
            let intrinsic = point.with_unreported_terminations(
                reference,
                &self.termination_noise_temperatures_kelvin,
                boltzmann,
            );
            parameters.push(if reference.terminations_at_ports {
                s_param::derive_periodic_port_noise_at_port_temperatures_with_abort(
                    scattering,
                    &intrinsic,
                    &references,
                    self.sideband_min,
                    self.sideband_max,
                    reference,
                    &self.termination_noise_temperatures_kelvin,
                    boltzmann,
                    abort,
                )?
            } else {
                s_param::derive_periodic_port_noise_with_abort(
                    scattering,
                    &intrinsic,
                    &references,
                    self.sideband_min,
                    self.sideband_max,
                    reference,
                    boltzmann,
                    abort,
                )?
            });
        }
        Ok(parameters)
    }
}

/// Authenticated periodic setup, ready to sweep all physical ports together.
/// Port selection can be validated through [`Self::ports`] before solving.
pub struct PreparedPsp {
    limits: crate::ResourceLimits,
    solver: HbSolver,
    state: HbSolverState,
    ports: Vec<SParameterPort>,
    nodes: Vec<(Option<usize>, Option<usize>)>,
    branch_drives: Vec<[(usize, Complex64); 1]>,
    /// Every wave channel's reference impedance, which is also what its port
    /// is terminated in.
    references: Vec<Value>,
    frequencies: Vec<Value>,
    config: PacConfig,
    sweep: ConversionSweep,
    noise: Option<PreparedNoise>,
    termination_noise_temperatures_kelvin: Vec<Value>,
}

/// What the noise waves need beside the scattering's own preparation.
struct PreparedNoise {
    sources: Vec<PeriodicNoiseSource>,
    /// The transposed system's unknowns that drive a pumped coefficient.
    edges: Vec<(usize, usize)>,
    /// The unknown each port's source drives: its branch current.
    drive_rows: Vec<usize>,
}

impl Engine {
    /// Prepare HBSP directly from a retained harmonic-balance state.
    /// See [`Self::prepare_psp_from_pss_with_noise_and_abort`] for the sweep
    /// contract.
    pub fn prepare_psp_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        config: PacConfig,
        point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPsp, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.prepare_psp(
            netlist,
            config,
            PacOperatingPoint::HarmonicBalance(point),
            false,
            abort,
        )
    }

    /// Prepare PSP from a retained shooting orbit, with optional intrinsic
    /// correlated noise waves. The PAC configuration supplies sweep/sideband
    /// settings; input/output selectors and amplitude do not select or scale
    /// the port scattering matrix.
    pub fn prepare_psp_from_pss_with_noise_and_abort(
        &self,
        netlist: &Netlist,
        config: PacConfig,
        point: &super::super::PssOperatingPoint,
        noise: bool,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPsp, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.prepare_psp(
            netlist,
            config,
            PacOperatingPoint::Shooting(point),
            noise,
            abort,
        )
    }

    /// Prepare HBSP with optional intrinsic correlated noise waves.
    pub fn prepare_psp_from_hb_with_noise_and_abort(
        &self,
        netlist: &Netlist,
        config: PacConfig,
        point: &HbOperatingPoint,
        noise: bool,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPsp, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.prepare_psp(
            netlist,
            config,
            PacOperatingPoint::HarmonicBalance(point),
            noise,
            abort,
        )
    }

    fn prepare_psp(
        &self,
        netlist: &Netlist,
        mut config: PacConfig,
        point: PacOperatingPoint<'_>,
        noise: bool,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedPsp, SimulationError> {
        let PreparedPeriodicAc {
            circuit,
            mut solver,
            state,
            node_names,
            rf_ports,
            sweep,
            ..
        } = self.prepare_periodic_ac(
            netlist,
            &mut config,
            Some(point),
            PeriodicAcOutput::PortScattering,
            abort,
        )?;
        let sidebands = config.num_sidebands();
        let mut ports = Vec::with_capacity(rf_ports.len());
        let mut nodes = Vec::with_capacity(rf_ports.len());
        let mut branch_drives = Vec::with_capacity(rf_ports.len());
        let mut references = Vec::new();
        let mut termination_noise_temperatures_kelvin = Vec::with_capacity(rf_ports.len());
        let node_row = |name: &str| -> Result<Option<usize>, SimulationError> {
            if netlist.ground_policy().is_ground(name) {
                return Ok(None);
            }
            node_names
                .iter()
                .position(|node| node.eq_ignore_ascii_case(name))
                .map(Some)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "PSP port node '{name}' is missing from the periodic circuit"
                    ))
                })
        };
        let excluded_resistors = rf_ports
            .iter()
            .map(|port| port.termination.clone())
            .collect::<Vec<_>>();
        for materialized in rf_ports {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let port = &materialized.port;
            if port.realization != PortRealization::Thevenin {
                return Err(SimulationError::Circuit(format!(
                    "PSP port '{}' requires a physical Thevenin termination in its producer circuit",
                    port.source_name
                )));
            }
            // The waves are referred to the authored impedance at every
            // sideband, solved or not. A physical termination of another
            // value (a multiplied port's) carried the steady state; for the
            // small signal, a noiseless conductance beside it makes up the
            // difference.
            let physical = super::super::sp::termination_impedance(&circuit, &materialized, abort)?;
            if physical != port.z0 {
                let (positive, negative) =
                    super::super::sp::termination_nodes(&circuit, &materialized)?;
                let missing = port.z0.recip() - physical.recip();
                self.hb_stamp_conductance_pair(&mut solver, positive, negative, 0.0, missing);
            }
            // The temperature the periodic noise sources are read at.
            termination_noise_temperatures_kelvin.push(
                super::super::sp::termination_noise_temperature(
                    &circuit,
                    &materialized,
                    self.config.temperature,
                )?,
            );
            let input = Self::pac_input_port(&circuit, &port.source_name, node_names.len())?;
            let branch = input
                .voltage_source_index
                .and_then(|index| solver.periodic_voltage_source_branch(index))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "PSP port '{}' has no periodic voltage-source branch",
                        port.source_name
                    ))
                })?;
            nodes.push((node_row(&port.node_pos)?, node_row(&port.node_neg)?));
            branch_drives.push([(branch, Complex64::new(1.0, 0.0))]);
            references.extend(std::iter::repeat_n(port.z0, sidebands));
            ports.push(materialized.port);
        }
        let frequencies = config
            .try_frequency_points_with_abort(abort)
            .map_err(|error| error.into_simulation_error("Invalid PSP frequency sweep"))?;
        let noise = if noise {
            let channels = ports.len().checked_mul(sidebands).ok_or_else(|| {
                SimulationError::Circuit(
                    "PSP noise channel dimensions overflow this platform".into(),
                )
            })?;
            // Account for scattering plus covariance (two complex sweeps),
            // and one more covariance for each port's unreported terminations.
            self.ensure_result_values(
                channels
                    .checked_mul(channels)
                    .and_then(|n| n.checked_mul(frequencies.len()))
                    .and_then(|n| n.checked_mul(4 + 2 * ports.len()))
                    .ok_or_else(|| {
                        SimulationError::Circuit(
                            "PSP noise result dimensions overflow this platform".into(),
                        )
                    })?,
            )?;
            Some(PreparedNoise {
                sources: self.prepare_periodic_noise_sources(
                    &circuit,
                    &mut solver,
                    &state,
                    &excluded_resistors,
                    abort,
                )?,
                edges: conversion_edges(&mut solver, &state, config.reltol, true, "PSP")?,
                drive_rows: branch_drives
                    .iter()
                    .map(|[(branch, _)]| node_names.len() + branch)
                    .collect(),
            })
        } else {
            None
        };
        Ok(PreparedPsp {
            limits: self.config.resource_limits,
            solver,
            state,
            ports,
            nodes,
            branch_drives,
            references,
            frequencies,
            config,
            sweep,
            noise,
            termination_noise_temperatures_kelvin,
        })
    }
}

impl PreparedPsp {
    /// Physical port planes and authored wave references from the circuit
    /// that was authenticated against the retained operating point.
    pub fn ports(&self) -> &[SParameterPort] {
        &self.ports
    }

    /// Exact offset-frequency grid that will be solved, in hertz.
    pub fn frequencies(&self) -> &[Value] {
        &self.frequencies
    }

    /// Solve every input port/sideband using a shared periodic linearization
    /// and factorization at each frequency, over a window of sidebands that
    /// widens until the reported waves settle. Only port waves are retained.
    pub fn run_with_abort(
        self,
        abort: &dyn AbortSignal,
    ) -> Result<PspAnalysisResult, SimulationError> {
        let Self {
            limits,
            mut solver,
            state,
            ports,
            nodes,
            branch_drives,
            references,
            frequencies,
            config,
            sweep,
            noise,
            termination_noise_temperatures_kelvin,
        } = self;
        let sidebands = config.num_sidebands();
        let channels = references.len(); // checked by preparation's result budget
        let mut excitations = Vec::with_capacity(channels);
        let mut branch_voltages: Vec<&[(usize, Complex64)]> = Vec::with_capacity(channels);
        for drive in &branch_drives {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for sideband in config.sideband_min..=config.sideband_max {
                excitations.push(PeriodicAcExcitation {
                    sideband,
                    injections: Vec::new(),
                });
                branch_voltages.push(drive.as_slice());
            }
        }
        let mut data = frequencies
            .iter()
            .map(|&frequency| SMatrix::new(frequency, channels))
            .collect::<Vec<_>>();
        let mut noise_waves = noise
            .as_ref()
            .map(|_| Vec::<PspNoiseCorrelation>::with_capacity(frequencies.len()));
        let mut voltages = Vec::with_capacity(channels);
        let mut current = PeriodicCurrentTransfer::default();
        let conversion_solve = sweep.run(&limits, &config, |pass| {
            let lead = pass.reported_lead()?;
            for (index, matrix) in data.iter_mut().enumerate() {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let window = PeriodicSidebandWindow {
                    offset_hz: matrix.frequency,
                    sideband_min: pass.bounds.0,
                    sideband_max: pass.bounds.1,
                };
                solver
                    .solve_periodic_ac_each_with_branch_voltages(
                        &state,
                        window,
                        &excitations,
                        &branch_voltages,
                        abort,
                        |column, solution| {
                            if abort.is_aborted() {
                                return Err(HbError::Aborted);
                            }
                            if column >= channels || solution.len() != pass.lifted_unknowns {
                                return Err(HbError::InvalidCircuit(
                                    "PSP periodic solution dimensions differ from the prepared circuit"
                                        .into(),
                                ));
                            }
                            if solution
                                .iter()
                                .any(|v| !v.re.is_finite() || !v.im.is_finite())
                            {
                                return Err(HbError::InvalidCircuit(
                                    "PSP periodic solution contains a non-finite value".into(),
                                ));
                            }
                            pass.inspect(&solution);
                            voltages.clear();
                            for &(positive, negative) in &nodes {
                                if abort.is_aborted() {
                                    return Err(HbError::Aborted);
                                }
                                for band in lead..lead + sidebands {
                                    let at = |node: Option<usize>| {
                                        node.map_or(Complex64::ZERO, |n| {
                                            solution[n * pass.count + band]
                                        })
                                    };
                                    voltages.push(at(positive) - at(negative));
                                }
                            }
                            // Treat each sideband as a wave channel, using the
                            // same range-safe extraction as ordinary SP. Only the
                            // excited port AND sideband subtracts the incident wave.
                            let waves =
                                s_column_from_port_voltages(&voltages, column, &references)
                                    .map_err(|error| {
                                        HbError::InvalidCircuit(format!(
                                            "PSP wave extraction failed: {error}"
                                        ))
                                    })?;
                            for (row, wave) in waves.into_iter().enumerate() {
                                if row % 256 == 0 && abort.is_aborted() {
                                    return Err(HbError::Aborted);
                                }
                                pass.observe(matrix.get(row + 1, column + 1), wave);
                                matrix.set(row + 1, column + 1, wave);
                            }
                            Ok(())
                        },
                    )
                    .map_err(|error| match error {
                        HbError::Aborted => SimulationError::Aborted,
                        error => SimulationError::Circuit(format!("PSP solve failed: {error}")),
                    })?;
                if let (Some(noise), Some(points)) = (&noise, &mut noise_waves) {
                    let point = noise::solve_noise_waves(
                        &mut solver,
                        &state,
                        &config,
                        window,
                        pass,
                        &nodes,
                        &references,
                        noise,
                        &mut current,
                        &limits,
                        abort,
                    )?;
                    if let Some(prior) = points.get_mut(index) {
                        noise::observe(pass, prior, &point);
                        *prior = point;
                    } else {
                        points.push(point);
                    }
                }
            }
            Ok(())
        })?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Ok(PspAnalysisResult {
            ports,
            fundamental_freq: config.fundamental_freq,
            sideband_min: config.sideband_min,
            sideband_max: config.sideband_max,
            data,
            noise: noise_waves,
            termination_noise_temperatures_kelvin,
            noise_parameters: None,
            conversion_solve: Some(conversion_solve),
        })
    }
}
