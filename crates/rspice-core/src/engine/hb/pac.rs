//! Periodic AC (PAC) analysis: small-signal conversion analysis around a
//! harmonic-balance operating point.
//!
//! The large-signal periodic solution comes from the HB solver; the
//! small-signal stimulus is applied at `f = offset + m*f0` and the linearized
//! time-varying network maps it into responses at every sideband
//! `offset + k*f0`. See `harmonic_balance::solver::periodic_ac` for the
//! conversion-matrix formulation.

use super::periodic_ac::{PacOperatingPoint, PeriodicAcOutput, PreparedPeriodicAc};
use super::*;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::HbError as AnalysisHbError;
use crate::analysis::harmonic_balance::{PeriodicAcExcitation, PeriodicSidebandWindow};
use crate::analysis::pac::{PacConfig, PacResult, SidebandTransfer};
use crate::analysis::pxf::PxfResult;
use crate::identity::AnalysisKind;
use crate::netlist::PxfCard;

/// PAC analysis result with convergence info
#[derive(Debug)]
pub struct PacAnalysisResult {
    /// The PAC solution: per-node sideband spectra and the conversion matrix
    /// for the configured output node.
    pub result: PacResult,
    /// Large-signal fundamental frequency (Hz)
    pub fundamental_freq: Value,
    /// Whether the operating-point solve converged
    pub converged: bool,
}

pub(super) struct PacInputPort {
    pub(super) node_injections: Vec<(usize, Complex64)>,
    pub(super) voltage_source_index: Option<usize>,
}

/// The source sign, differential observation and frequency axes are common
/// to the complete PAC report and a scalar path through the same system.
struct ForwardDrive {
    prepared: PreparedPeriodicAc,
    input_name: String,
    input_port: PacInputPort,
    branch_voltage: Vec<(usize, Complex64)>,
    swept: Vec<Value>,
    frequencies: Vec<Value>,
    output_idx: Option<usize>,
    output_ref_idx: Option<usize>,
}

impl Engine {
    /// Run Periodic AC analysis.
    ///
    /// Solves the large-signal periodic operating point with harmonic
    /// balance, samples the periodically time-varying small-signal
    /// linearization, and solves the sideband-coupled system at every sweep
    /// offset. The per-node spectra answer "what does the circuit do to the
    /// input source's signal"; when an output node is configured, the full
    /// conversion matrix (every input sideband to every output sideband) is
    /// filled for that node.
    pub fn run_pac(
        &self,
        netlist: &Netlist,
        config: PacConfig,
    ) -> Result<PacAnalysisResult, SimulationError> {
        self.run_pac_with_abort(netlist, config, &NoAbort)
    }

    /// Run periodic AC with cooperative cancellation between operating-point
    /// iterations and frequency/sideband solves.
    pub fn run_pac_with_abort(
        &self,
        netlist: &Netlist,
        config: PacConfig,
        abort: &dyn AbortSignal,
    ) -> Result<PacAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pac_impl(netlist, config, None, abort)
    }

    /// Run periodic AC from an exact previously converged shooting-PSS
    /// operating point. The large-signal state is projected into the PAC
    /// spectral basis; it is never re-solved.
    pub fn run_pac_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        config: PacConfig,
        operating_point: &super::super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PacAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        if operating_point.is_event_orbit() {
            return engine.run_event_pac(
                netlist,
                config,
                operating_point,
                AnalysisKind::Pac,
                abort,
            );
        }
        engine.run_pac_impl(
            netlist,
            config,
            Some(PacOperatingPoint::Shooting(operating_point)),
            abort,
        )
    }

    /// Run periodic AC from an exact previously converged harmonic-balance
    /// operating point. The large-signal state is consumed directly and is
    /// never re-solved.
    pub fn run_pac_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        config: PacConfig,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PacAnalysisResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pac_impl(
            netlist,
            config,
            Some(PacOperatingPoint::HarmonicBalance(operating_point)),
            abort,
        )
    }

    /// Run a single source-to-output transfer on a retained shooting orbit.
    pub fn run_pxf_card_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        card: &PxfCard,
        operating_point: &super::super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PxfResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        if operating_point.is_event_orbit() {
            let pac = engine.run_event_pac(
                netlist,
                PacConfig::from(card),
                operating_point,
                AnalysisKind::Pxf,
                abort,
            )?;
            let transfers = pac
                .result
                .conversion_matrix
                .get_transfer(card.input_sideband, card.output_sideband)
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
            return pxf_transfer(card, pac.fundamental_freq, &transfers, abort);
        }
        engine.run_pxf_impl(
            netlist,
            card,
            PacOperatingPoint::Shooting(operating_point),
            abort,
        )
    }

    /// Run a single source-to-output transfer on a retained HB carrier.
    pub fn run_pxf_card_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        card: &PxfCard,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PxfResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pxf_impl(
            netlist,
            card,
            PacOperatingPoint::HarmonicBalance(operating_point),
            abort,
        )
    }

    fn prepare_forward_drive(
        &self,
        netlist: &Netlist,
        config: &mut PacConfig,
        operating_point: Option<PacOperatingPoint<'_>>,
        output: PeriodicAcOutput,
        abort: &dyn AbortSignal,
    ) -> Result<ForwardDrive, SimulationError> {
        let input_name = config
            .input_source
            .clone()
            .ok_or_else(|| SimulationError::Circuit("PAC requires an input source".to_string()))?;

        let prepared = self.prepare_periodic_ac(netlist, config, operating_point, output, abort)?;
        let node_names = &prepared.node_names;
        let num_nodes = node_names.len();
        let solver = &prepared.solver;
        let circuit = &prepared.circuit;
        // Resolve the named source to an exact unit small-signal excitation.
        let input_port = Self::pac_input_port(circuit, &input_name, num_nodes)?;
        let branch_voltage = input_port
            .voltage_source_index
            .map(|source_index| {
                solver
                    .periodic_voltage_source_branch(source_index)
                    .map(|branch| vec![(branch, Complex64::new(1.0, 0.0))])
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "PAC input voltage source '{input_name}' has no periodic MNA branch"
                        ))
                    })
            })
            .transpose()?
            .unwrap_or_default();

        let swept = config
            .try_frequency_points_with_abort(abort)
            .map_err(|error| error.into_simulation_error("Invalid PAC frequency sweep"))?;
        let frequencies: Vec<Value> = swept
            .iter()
            .map(|&value| config.input_frequency(value))
            .collect();
        if frequencies.is_empty() {
            return Err(SimulationError::Circuit(
                "PAC frequency sweep produced no points".to_string(),
            ));
        }

        let output_idx = config
            .output_node
            .as_deref()
            .map(|name| {
                if netlist.ground_policy().is_ground(name) {
                    return Err(SimulationError::Circuit(
                        "PAC output node cannot be ground".to_owned(),
                    ));
                }
                node_names
                    .iter()
                    .position(|node| node.eq_ignore_ascii_case(name))
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "PAC output node '{name}' not found in circuit nodes"
                        ))
                    })
            })
            .transpose()?;
        let output_ref_idx = config
            .output_ref
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .map(|name| {
                if netlist.ground_policy().is_ground(name) {
                    return Ok(None);
                }
                node_names
                    .iter()
                    .position(|node| node.eq_ignore_ascii_case(name))
                    .map(Some)
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "PAC output reference node '{name}' not found in circuit nodes"
                        ))
                    })
            })
            .transpose()?
            .flatten();
        if output_idx.is_some() && output_idx == output_ref_idx {
            return Err(SimulationError::Circuit(
                "PAC output node and reference node must be different".to_owned(),
            ));
        }

        Ok(ForwardDrive {
            prepared,
            input_name,
            input_port,
            branch_voltage,
            swept,
            frequencies,
            output_idx,
            output_ref_idx,
        })
    }

    fn run_pxf_impl(
        &self,
        netlist: &Netlist,
        card: &PxfCard,
        operating_point: PacOperatingPoint<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<PxfResult, SimulationError> {
        let mut config = PacConfig::from(card);
        let reported = config.sideband_min..=config.sideband_max;
        if !reported.contains(&card.input_sideband) || !reported.contains(&card.output_sideband) {
            return Err(SimulationError::Circuit(format!(
                "PXF transfer from sideband {} to sideband {} is unavailable at MAXSIDEBAND={}",
                card.input_sideband, card.output_sideband, card.max_sideband
            )));
        }
        let ForwardDrive {
            prepared:
                PreparedPeriodicAc {
                    circuit,
                    mut solver,
                    state,
                    sweep,
                    ..
                },
            input_port,
            branch_voltage,
            frequencies,
            output_idx,
            output_ref_idx,
            ..
        } = self.prepare_forward_drive(
            netlist,
            &mut config,
            Some(operating_point),
            PeriodicAcOutput::SingleTransfer,
            abort,
        )?;
        let output = output_idx
            .ok_or_else(|| SimulationError::Circuit("PXF requires an output node".into()))?;
        let drive = [PeriodicAcExcitation {
            sideband: card.input_sideband,
            injections: input_port.node_injections,
        }];
        let mut transfers = Vec::new();
        transfers
            .try_reserve_exact(frequencies.len())
            .map_err(|error| {
                SimulationError::Circuit(format!("PXF transfer allocation failed: {error}"))
            })?;
        for offset in frequencies {
            transfers.push(SidebandTransfer::new(
                card.input_sideband,
                card.output_sideband,
                offset,
                Complex64::default(),
            ));
        }
        // One RHS per offset, irrespective of MAXSIDEBAND. The full window
        // still participates in every internal conversion and return path.
        let mut solves = 0usize;
        let conversion_solve = sweep.run(self, &config, |pass| {
            let (low, high) = pass.bounds;
            let band = usize::try_from(i64::from(card.output_sideband) - i64::from(low))
                .ok()
                .filter(|&band| band < pass.count)
                .ok_or_else(|| {
                    SimulationError::Circuit(
                        "PXF requested output is outside the solve window".into(),
                    )
                })?;
            for transfer in &mut transfers {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let offset = transfer.frequency_offset;
                let window = PeriodicSidebandWindow {
                    offset_hz: offset,
                    sideband_min: low,
                    sideband_max: high,
                };
                solver
                    .solve_periodic_ac_each_with_branch_voltages(
                        &state,
                        window,
                        &drive,
                        &[branch_voltage.as_slice()],
                        abort,
                        |_, solution| {
                            if solution.len() != pass.lifted_unknowns {
                                return Err(AnalysisHbError::InvalidCircuit(
                                    "PXF solution has an unexpected size".into(),
                                ));
                            }
                            pass.inspect(&solution);
                            let at = |node: usize| solution[node * pass.count + band];
                            let voltage =
                                at(output) - output_ref_idx.map_or_else(Complex64::default, at);
                            pass.observe(transfer.transfer, voltage);
                            transfer.transfer = voltage;
                            solves += 1;
                            Ok(())
                        },
                    )
                    .map_err(|error| {
                        forward_solve_error(error, &circuit, &config, offset, (low, high))
                    })?;
            }
            Ok(())
        })?;
        log::debug!(
            "PXF solved {solves} drive columns for {} offsets",
            transfers.len()
        );
        let mut result = pxf_transfer(card, config.fundamental_freq, &transfers, abort)?;
        result.conversion_solve = Some(conversion_solve);
        Ok(result)
    }

    fn run_pac_impl(
        &self,
        netlist: &Netlist,
        mut config: PacConfig,
        operating_point: Option<PacOperatingPoint<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<PacAnalysisResult, SimulationError> {
        let ForwardDrive {
            prepared:
                PreparedPeriodicAc {
                    circuit,
                    mut solver,
                    state,
                    node_names,
                    branch_names,
                    sweep,
                    ..
                },
            input_name,
            input_port,
            branch_voltage,
            swept,
            frequencies,
            output_idx,
            output_ref_idx,
        } = self.prepare_forward_drive(
            netlist,
            &mut config,
            operating_point,
            PeriodicAcOutput::NodeSpectra,
            abort,
        )?;
        let num_nodes = node_names.len();
        let branch_count = branch_names.len();
        let sideband_count = config.num_sidebands();

        let mut result = if output_idx.is_some() {
            PacResult::new(
                config.fundamental_freq,
                frequencies,
                config.sideband_min,
                config.sideband_max,
                node_names.clone(),
                branch_names,
            )
        } else {
            PacResult::new_without_conversion_matrix(
                config.fundamental_freq,
                frequencies,
                config.sideband_min,
                config.sideband_max,
                node_names.clone(),
                branch_names,
            )
        }
        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        result.set_input_source(&input_name);
        if let Some(ref out) = config.output_node {
            result.set_output_node(out);
        }
        // The solve below drives a unit excitation so the conversion matrix
        // stays a transfer function. The authored drive amplitude and the
        // sideband-zero selection travel on the result for whoever publishes
        // it; see `PacResult::pac_magnitude` and `PacResult::include_dc`.
        result.pac_magnitude = config.pac_magnitude;
        result.include_dc = config.include_dc;
        if let Some(harmonic) = config.relative_harmonic {
            result
                .set_relative_sweep(harmonic, swept)
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        }

        // Excitation columns: the input source's own frequency (m = 0)
        // always; every input sideband when a conversion matrix is wanted.
        let reported = config.sideband_min..=config.sideband_max;
        let extra_drive = output_idx.is_none() || !reported.contains(&0);
        let excitation_count = if output_idx.is_some() {
            sideband_count + usize::from(extra_drive)
        } else {
            1
        };
        let mut excitations = Vec::new();
        let mut branch_excitations = Vec::new();
        for allocation in [
            excitations.try_reserve_exact(excitation_count),
            branch_excitations.try_reserve_exact(excitation_count),
        ] {
            allocation.map_err(|error| {
                SimulationError::Circuit(format!(
                    "PAC excitation-column allocation failed: {error}"
                ))
            })?;
        }
        let matrix_drives = output_idx.into_iter().flat_map(|_| reported.clone());
        for sideband in matrix_drives.chain(extra_drive.then_some(0)) {
            excitations.push(PeriodicAcExcitation {
                sideband,
                injections: input_port.node_injections.clone(),
            });
            branch_excitations.push(branch_voltage.as_slice());
        }

        let conversion_solve = sweep.run(self, &config, |pass| {
            let (solve_sideband_min, solve_sideband_max) = pass.bounds;
            let (solve_count, lifted_unknowns) = (pass.count, pass.lifted_unknowns);
            let lead = usize::try_from(i64::from(config.sideband_min) - i64::from(solve_sideband_min))
                .ok().filter(|&lead| lead + sideband_count <= solve_count)
                .ok_or_else(|| SimulationError::Circuit(format!(
                    "PAC solve window {solve_sideband_min} to {solve_sideband_max} does not hold the reported sidebands {} to {}",
                    config.sideband_min, config.sideband_max
                )))?;
            for freq_idx in 0..result.frequencies.len() {
                let offset = result.frequencies[freq_idx];
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let mut published = 0;
                solver
                    .solve_periodic_ac_each_with_branch_voltages(
                        &state,
                        PeriodicSidebandWindow {
                            offset_hz: offset,
                            sideband_min: solve_sideband_min,
                            sideband_max: solve_sideband_max,
                        },
                        &excitations,
                        &branch_excitations,
                        abort,
                        |col, solution| {
                            if abort.is_aborted() {
                                return Err(AnalysisHbError::Aborted);
                            }
                            if solution.len() != lifted_unknowns {
                                return Err(AnalysisHbError::InvalidCircuit(format!(
                                    "PAC solver returned {} values for a {lifted_unknowns}-value lifted MNA system",
                                    solution.len()
                                )));
                            }
                            if let Some((index, value)) = solution
                                .iter()
                                .copied()
                                .enumerate()
                                .find(|(_, value)| !value.re.is_finite() || !value.im.is_finite())
                            {
                                return Err(AnalysisHbError::InvalidCircuit(format!(
                                    "PAC solver returned a non-finite value at lifted MNA index {index} ({:+.6e}{:+.6e}j)",
                                    value.re, value.im
                                )));
                            }
                            pass.inspect(&solution);
                            let m = excitations.get(col).ok_or_else(|| {
                                AnalysisHbError::InvalidCircuit(format!(
                                    "PAC returned unexpected excitation column {col}"
                                ))
                            })?.sideband;
                            if col != published {
                                return Err(AnalysisHbError::InvalidCircuit(format!(
                                    "PAC expected excitation column {published}, got {col}"
                                )));
                            }
                            for (k_idx, k) in reported.clone().enumerate() {
                                let band = lead + k_idx;
                                if m == 0 {
                                    let data = result.get_sideband_data_mut(freq_idx, k).ok_or_else(|| {
                                        AnalysisHbError::InvalidCircuit(format!(
                                            "PAC result is missing frequency {freq_idx}, sideband {k}"
                                        ))
                                    })?;
                                    if data.node_voltages.len() != num_nodes
                                        || data.branch_currents.len() != branch_count
                                        || num_nodes + branch_count > solution.len() / solve_count
                                    {
                                        return Err(AnalysisHbError::InvalidCircuit(format!(
                                            "PAC spectrum shape differs at frequency {freq_idx}, sideband {k}"
                                        )));
                                    }
                                    // Physical branches immediately follow nodes. Auxiliary
                                    // equation coordinates are left in the solver.
                                    let entries = data.node_voltages.iter_mut()
                                        .chain(&mut data.branch_currents);
                                    for (slot, row) in entries.zip(solution.chunks_exact(solve_count)) {
                                        pass.observe(*slot, row[band]);
                                        *slot = row[band];
                                    }
                                }
                                if let Some(out) = output_idx && reported.contains(&m) {
                                    let mut voltage = solution[out * solve_count + band];
                                    if let Some(reference) = output_ref_idx {
                                        voltage -= solution[reference * solve_count + band];
                                        if !voltage.re.is_finite() || !voltage.im.is_finite() {
                                            return Err(AnalysisHbError::InvalidCircuit(format!(
                                                "PAC differential output is non-representable at frequency {freq_idx}, output sideband {k}, input sideband {m}"
                                            )));
                                        }
                                    }
                                    if pass.compare {
                                        let prior = result.conversion_matrix.get(freq_idx, k, m)
                                            .map_err(|error| AnalysisHbError::InvalidCircuit(error.to_string()))?;
                                        pass.observe(prior, voltage);
                                    }
                                    result.conversion_matrix.set(freq_idx, k, m, voltage)
                                        .map_err(|error| AnalysisHbError::InvalidCircuit(format!(
                                            "PAC conversion publication failed: {error}"
                                        )))?;
                                }
                            }
                            published += 1;
                            if abort.is_aborted() {
                                return Err(AnalysisHbError::Aborted);
                            }
                            Ok(())
                        },
                    )
                    .map_err(|error| forward_solve_error(
                        error, &circuit, &config, offset, pass.bounds
                    ))?;

                if published != excitation_count {
                    return Err(SimulationError::Circuit(format!(
                        "PAC published {published} of {excitation_count} excitation columns at {offset:.6e} Hz"
                    )));
                }
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
            }

            Ok(())
        })?;
        result.conversion_solve = Some(conversion_solve);
        result.set_convergence_info(state.iteration.max(1), state.residual_norm);

        Ok(PacAnalysisResult {
            result,
            fundamental_freq: config.fundamental_freq,
            converged: state.converged,
        })
    }

    /// Map the named small-signal source to an exact MNA excitation.
    pub(in crate::engine::hb) fn pac_input_port(
        circuit: &CircuitData,
        input_name: &str,
        num_nodes: usize,
    ) -> Result<PacInputPort, SimulationError> {
        let trimmed = input_name.trim();

        let validate_terminals = |kind: &str, np: usize, nn: usize| {
            if np > num_nodes || nn > num_nodes {
                return Err(SimulationError::Circuit(format!(
                    "PAC input {kind} source '{trimmed}' references node pair ({np}, {nn}), outside the circuit's 0..={num_nodes} node range"
                )));
            }
            if np == nn {
                return Err(SimulationError::Circuit(format!(
                    "PAC input {kind} source '{trimmed}' has identical terminals and no effective port"
                )));
            }
            Ok(())
        };

        if let Some(idx) = circuit
            .voltage_sources
            .names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(trimmed))
        {
            let np = circuit.voltage_sources.node_pos[idx];
            let nn = circuit.voltage_sources.node_neg[idx];
            validate_terminals("voltage", np, nn)?;
            return Ok(PacInputPort {
                node_injections: Vec::new(),
                voltage_source_index: Some(idx),
            });
        }

        if let Some(idx) = circuit
            .current_sources
            .names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(trimmed))
        {
            let np = circuit.current_sources.node_pos[idx];
            let nn = circuit.current_sources.node_neg[idx];
            validate_terminals("current", np, nn)?;
            let mut injections = Vec::new();
            if np > 0 {
                injections.push((np - 1, Complex64::new(-1.0, 0.0)));
            }
            if nn > 0 {
                injections.push((nn - 1, Complex64::new(1.0, 0.0)));
            }
            return Ok(PacInputPort {
                node_injections: injections,
                voltage_source_index: None,
            });
        }

        Err(SimulationError::Circuit(format!(
            "PAC input source '{trimmed}' not found among independent sources"
        )))
    }
}

fn forward_solve_error(
    error: AnalysisHbError,
    circuit: &CircuitData,
    config: &PacConfig,
    offset: Value,
    (low, high): (i32, i32),
) -> SimulationError {
    match error {
        AnalysisHbError::Aborted => SimulationError::Aborted,
        error => SimulationError::Circuit(
            matches!(error, AnalysisHbError::SingularMatrix)
                .then(|| {
                    circuit.translated_transfer_on(
                        (low..=high)
                            .map(|sideband| offset + f64::from(sideband) * config.fundamental_freq),
                        "small-signal",
                    )
                })
                .flatten()
                .unwrap_or_else(|| format!("PAC solve failed at offset {offset:.6e} Hz: {error}")),
        ),
    }
}

/// The card sweeps offsets. Output frequencies include the signed translation.
fn pxf_transfer(
    card: &PxfCard,
    fundamental: Value,
    transfers: &[SidebandTransfer],
    abort: &dyn AbortSignal,
) -> Result<PxfResult, SimulationError> {
    use crate::analysis::pxf::TransferPoint;

    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    if !fundamental.is_finite() || fundamental <= 0.0 {
        return Err(SimulationError::Circuit(
            "PXF requires a positive fundamental frequency from its periodic carrier".to_string(),
        ));
    }
    if transfers.is_empty() {
        return Err(SimulationError::Circuit(
            "PXF conversion matrix has no frequency points".to_string(),
        ));
    }

    let mut result = PxfResult::new(fundamental, card.input_sideband, card.output_sideband);
    result
        .points
        .try_reserve_exact(transfers.len())
        .map_err(|error| {
            SimulationError::Circuit(format!("PXF transfer-point allocation failed: {error}"))
        })?;
    let mut previous_offset: Option<Value> = None;
    for (index, transfer) in transfers.iter().enumerate() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let offset = transfer.frequency_offset;
        // A conversion element is indexed by its offset, so a grid that is not
        // finite, positive and strictly increasing would make the curve
        // metrics below — peak, bandwidth, unity-gain crossing, group delay —
        // read a shape the sweep does not have.
        if !offset.is_finite()
            || offset <= 0.0
            || previous_offset.is_some_and(|last| offset <= last)
        {
            return Err(SimulationError::Circuit(format!(
                "PXF input-frequency grid is not strictly increasing and positive at point {}",
                index + 1
            )));
        }
        previous_offset = Some(offset);
        if !transfer.transfer.re.is_finite() || !transfer.transfer.im.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "PXF transfer is not finite at point {} ({:+.6e}{:+.6e}j)",
                index + 1,
                transfer.transfer.re,
                transfer.transfer.im
            )));
        }
        let freq_out = transfer.output_frequency(fundamental).map_err(|error| {
            SimulationError::Circuit(format!(
                "PXF output frequency is unavailable at point {}: {error}",
                index + 1
            ))
        })?;
        result.points.push(TransferPoint {
            freq_in: offset,
            freq_out,
            transfer: transfer.transfer,
            sideband_in: card.input_sideband,
            sideband_out: card.output_sideband,
        });
    }

    result.compute_metrics();
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    Ok(result)
}
