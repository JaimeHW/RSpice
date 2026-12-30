//! Every source's periodic transfer into one output around a harmonic-balance
//! or shooting steady state: the every-source form of `.PXF`.
//!
//! One transposed solve per output frequency gives the adjoint `a` of the
//! output read at sideband 0. The transfer from a source driven at input
//! sideband `k`, at `f_out + k*f0`, is then `a^T b`, with `b` the source's
//! unit excitation at sideband `k`: every source and every sideband from the
//! one solve, where a forward periodic AC solve would need one per pair. The
//! solve spans the sidebands periodic AC would for the same asked window, so
//! both read the same truncation of the same conversion system.

use super::periodic_ac::{PacOperatingPoint, PeriodicAcOutput, PreparedPeriodicAc};
use super::*;
use crate::abort_signal::AbortSignal;
use crate::analysis::HbError as AnalysisHbError;
use crate::analysis::harmonic_balance::{
    PeriodicCurrentTransfer, PeriodicObservation, PeriodicSidebandWindow,
};
use crate::analysis::hbxf::{HbxfInput, HbxfObservation, HbxfQuantity, HbxfResult};
use crate::analysis::pac::{PacConfig, PacSweepType};
use crate::netlist::{HbxfCard, HbxfOutput, HbxfSidebands, HbxfSources};

/// How a source's unit drive enters the lifted system.
enum SourceExcitation {
    /// A voltage source: its branch equation's row.
    Branch(usize),
    /// A current source: drawn from its positive node and returned at its
    /// negative one, either of which may be ground.
    Injection {
        from: Option<usize>,
        into: Option<usize>,
    },
}

struct ResolvedSource {
    input: HbxfInput,
    excitation: SourceExcitation,
}

impl Engine {
    /// Run one authored every-source `.PXF` card against a retained
    /// harmonic-balance steady state, which is never re-solved.
    pub fn run_hbxf_card_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        card: &HbxfCard,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<HbxfResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_hbxf_impl(
            netlist,
            card,
            PacOperatingPoint::HarmonicBalance(operating_point),
            abort,
        )
    }

    /// Run one authored every-source `.PXF` card against a retained shooting
    /// steady state, which is never re-solved. The orbit is projected onto
    /// the same spectral basis `.PAC FROM=PSS` reads it on.
    pub fn run_hbxf_card_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        card: &HbxfCard,
        operating_point: &super::super::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<HbxfResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_hbxf_impl(
            netlist,
            card,
            PacOperatingPoint::Shooting(operating_point),
            abort,
        )
    }

    fn run_hbxf_impl(
        &self,
        netlist: &Netlist,
        card: &HbxfCard,
        operating_point: PacOperatingPoint<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<HbxfResult, SimulationError> {
        let (fundamental_hz, capacity) = match &operating_point {
            PacOperatingPoint::HarmonicBalance(point) => (
                point.config().fundamental_freq,
                point.spectral_harmonic_capacity(),
            ),
            PacOperatingPoint::Shooting(point) => (
                point.analysis().result.frequency,
                point.spectral_harmonic_capacity(),
            ),
        };
        let sidebands = reported_sidebands(&card.sidebands, capacity)?;
        let (Some(&first), Some(&last)) = (sidebands.first(), sidebands.last()) else {
            return Err(SimulationError::Circuit(
                ".PXF SIDEBANDS= names no sideband".into(),
            ));
        };
        // The output is read at sideband 0, so the asked window holds it.
        let (window_min, window_max) = (first.min(0), last.max(0));

        let mut config = PacConfig {
            sweep_start: card.sweep.start_freq,
            sweep_stop: card.sweep.stop_freq,
            num_points: card.sweep.points,
            sweep_type: match card.sweep.variation {
                crate::netlist::FreqVariation::Lin => PacSweepType::Linear,
                crate::netlist::FreqVariation::Dec => PacSweepType::Decade,
                crate::netlist::FreqVariation::Oct => PacSweepType::Octave,
            },
            sideband_min: window_min,
            sideband_max: window_max,
            input_source: None,
            output_node: None,
            output_ref: None,
            reltol: card.reltol,
            abstol: card.abstol,
            include_dc: true,
            pac_magnitude: 1.0,
            fundamental_freq: fundamental_hz,
            relative_harmonic: card.relative_harmonic,
        };
        let PreparedPeriodicAc {
            circuit,
            mut solver,
            state,
            node_names,
            sweep,
            ..
        } = self.prepare_periodic_ac(
            netlist,
            &mut config,
            Some(operating_point),
            PeriodicAcOutput::SourceTransfers,
            abort,
        )?;
        let num_nodes = node_names.len();

        let output = output_observation(netlist, card, &circuit, &solver, &node_names)?;
        let sources = resolve_sources(&card.sources, &circuit, &solver, num_nodes)?;

        let swept_hz = config
            .try_frequency_points_with_abort(abort)
            .map_err(|error| error.into_simulation_error("Invalid .PXF frequency sweep"))?;
        if swept_hz.is_empty() {
            return Err(SimulationError::Circuit(
                ".PXF frequency sweep produced no points".into(),
            ));
        }
        let harmonic = Value::from(card.relative_harmonic.unwrap_or(0));
        let output_frequencies_hz: Vec<Value> = swept_hz
            .iter()
            .map(|&swept| harmonic.mul_add(fundamental_hz, swept))
            .collect();

        let transfer_count = output_frequencies_hz
            .len()
            .checked_mul(sources.len())
            .and_then(|count| count.checked_mul(sidebands.len()))
            .ok_or_else(|| {
                SimulationError::Circuit(".PXF transfer count overflows this platform".into())
            })?;
        self.ensure_result_values(transfer_count.checked_mul(2).ok_or_else(|| {
            SimulationError::Circuit(".PXF scalar-value count overflows this platform".into())
        })?)?;
        let mut transfers = Vec::new();
        transfers
            .try_reserve_exact(transfer_count)
            .map_err(|error| {
                SimulationError::Circuit(format!(".PXF transfer allocation failed: {error}"))
            })?;

        let observation = [output];
        let project = PeriodicCurrentTransfer::may_recover(&solver);
        let conversion_solve = sweep.run(&self.config.resource_limits, &config, |pass| {
            let (solve_sideband_min, solve_sideband_max) = pass.bounds;
            let mut current = PeriodicCurrentTransfer::default();
            let mut index = 0;
            for &output_hz in &output_frequencies_hz {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let adjoints = solver
                    .solve_periodic_adjoints(
                        &state,
                        PeriodicSidebandWindow {
                            offset_hz: output_hz,
                            sideband_min: solve_sideband_min,
                            sideband_max: solve_sideband_max,
                        },
                        &observation,
                        None,
                        abort,
                    )
                    .map_err(|error| match error {
                        AnalysisHbError::Aborted => SimulationError::Aborted,
                        error => SimulationError::Circuit(format!(
                            ".PXF solve failed at {output_hz:.6e} Hz: {error}"
                        )),
                    })?;
                pass.inspect(&adjoints.values);
                let adjoint = |unknown: usize,
                               sideband: i32|
                 -> Result<Complex64, SimulationError> {
                    usize::try_from(i64::from(sideband) - i64::from(solve_sideband_min))
                        .ok()
                        .and_then(|band| unknown.checked_mul(adjoints.sidebands)?.checked_add(band))
                        .and_then(|index| adjoints.values.get(index).copied())
                        .ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                ".PXF adjoint has no unknown {unknown} at sideband {sideband}"
                            ))
                        })
                };
                for source in &sources {
                    for &sideband in &sidebands {
                        let value = match source.excitation {
                            SourceExcitation::Branch(unknown) => adjoint(unknown, sideband)?,
                            SourceExcitation::Injection {
                                from: Some(from),
                                into: Some(into),
                            } if project => current
                                .difference(&solver, [into, from], |row| adjoint(row, sideband))?,
                            SourceExcitation::Injection { from, into } => {
                                let mut value = Complex64::new(0.0, 0.0);
                                if let Some(node) = from {
                                    value -= adjoint(node, sideband)?;
                                }
                                if let Some(node) = into {
                                    value += adjoint(node, sideband)?;
                                }
                                value
                            }
                        };
                        if let Some(prior) = transfers.get_mut(index) {
                            pass.observe(*prior, value);
                            *prior = value;
                        } else {
                            transfers.push(value);
                        }
                        index += 1;
                    }
                }
            }

            Ok(())
        })?;
        let result = HbxfResult {
            output: match &card.output {
                HbxfOutput::Voltage { node, reference } => HbxfObservation::Voltage {
                    node: node.clone(),
                    reference: reference
                        .as_ref()
                        .filter(|reference| !netlist.ground_policy().is_ground(reference))
                        .cloned(),
                },
                HbxfOutput::Current { source } => HbxfObservation::Current {
                    source: source.clone(),
                },
            },
            fundamental_hz,
            swept_hz,
            relative_harmonic: card.relative_harmonic,
            output_frequencies_hz,
            sidebands,
            sources: sources.into_iter().map(|source| source.input).collect(),
            frequency_axis: match card.frequency_axis {
                crate::netlist::HbxfFrequencyAxis::AbsoluteInput => {
                    crate::analysis::hbxf::HbxfFrequencyAxis::AbsoluteInput
                }
                crate::netlist::HbxfFrequencyAxis::Input => {
                    crate::analysis::hbxf::HbxfFrequencyAxis::Input
                }
                crate::netlist::HbxfFrequencyAxis::Output => {
                    crate::analysis::hbxf::HbxfFrequencyAxis::Output
                }
            },
            transfers,
            solved_sideband_min: conversion_solve.sideband_min,
            solved_sideband_max: conversion_solve.sideband_max,
            conversion_solve: Some(conversion_solve),
        };
        result.validate().map_err(|reason| {
            SimulationError::Circuit(format!(".PXF produced an inconsistent result: {reason}"))
        })?;
        Ok(result)
    }
}

/// The input sidebands the card reports, refused before anything is solved
/// when the steady state keeps too few harmonics to couple them.
///
/// Sidebands `lo..=hi` and the output's sideband 0 need as many harmonics as
/// the widest coupling between them, `max(hi - lo, |lo|, |hi|)`, which is
/// what periodic AC asks of the same window.
fn reported_sidebands(
    sidebands: &HbxfSidebands,
    capacity: usize,
) -> Result<Vec<i32>, SimulationError> {
    let half = i64::try_from(capacity / 2).unwrap_or(i64::MAX);
    let (low, high) = match sidebands {
        HbxfSidebands::Widest => (-half, half),
        HbxfSidebands::Max(bound) => (-i64::from(*bound), i64::from(*bound)),
        HbxfSidebands::Listed(listed) => match (listed.first(), listed.last()) {
            (Some(&first), Some(&last)) => (i64::from(first), i64::from(last)),
            _ => {
                return Err(SimulationError::Circuit(
                    ".PXF SIDEBANDS= names no sideband".into(),
                ));
            }
        },
    };
    let (window_low, window_high) = (low.min(0), high.max(0));
    let needed = (window_high - window_low).max(window_low.abs().max(window_high.abs()));
    if usize::try_from(needed).map_or(true, |needed| needed > capacity) {
        let narrower = if half == 0 {
            "keep only sideband 0".to_string()
        } else {
            format!("keep the sidebands within -{half} to {half}")
        };
        return Err(SimulationError::Circuit(format!(
            ".PXF reads input sidebands {low} to {high}, which need {needed} harmonics of the \
             harmonic-balance steady state it linearizes around, but that steady state keeps \
             {capacity}. Give the .HB analysis {needed} harmonics, or {narrower}."
        )));
    }
    match sidebands {
        HbxfSidebands::Listed(listed) => Ok(listed.clone()),
        HbxfSidebands::Widest | HbxfSidebands::Max(_) => {
            // Within the capacity checked above, so the bounds fit.
            let (Ok(low), Ok(high)) = (i32::try_from(low), i32::try_from(high)) else {
                return Err(SimulationError::Circuit(
                    ".PXF sideband bounds exceed this platform".into(),
                ));
            };
            Ok((low..=high).collect())
        }
    }
}

/// The output the transposed solve is driven by, at sideband 0.
fn output_observation(
    netlist: &Netlist,
    card: &HbxfCard,
    circuit: &CircuitData,
    solver: &HbSolver,
    node_names: &[String],
) -> Result<PeriodicObservation, SimulationError> {
    let node_index = |name: &str, role: &str| {
        node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    ".PXF OUT names {role} '{name}', which is not a node of the circuit"
                ))
            })
    };
    let unit = Complex64::new(1.0, 0.0);
    let terms = match &card.output {
        HbxfOutput::Voltage { node, reference } => {
            if netlist.ground_policy().is_ground(node) {
                return Err(SimulationError::Circuit(format!(
                    ".PXF OUT=V({node}) reads ground, which carries no signal; name the node \
                     to read"
                )));
            }
            let mut terms = vec![(node_index(node, "node")?, 0, unit)];
            if let Some(reference) = reference
                .as_deref()
                .filter(|reference| !netlist.ground_policy().is_ground(reference))
            {
                terms.push((node_index(reference, "reference node")?, 0, -unit));
            }
            terms
        }
        HbxfOutput::Current { source } => {
            let Some(index) = circuit
                .voltage_sources
                .names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(source))
            else {
                let current_source = circuit
                    .current_sources
                    .names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(source));
                return Err(SimulationError::Circuit(if current_source {
                    format!(
                        ".PXF OUT=I({source}) names a current source, whose current is its \
                         own value; I() reads the current through a voltage source"
                    )
                } else {
                    format!(
                        ".PXF OUT=I({source}) names no voltage source of the circuit; I() reads \
                         the current through a voltage source"
                    )
                }));
            };
            let branch = solver
                .periodic_voltage_source_branch(index)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        ".PXF output voltage source '{source}' has no periodic branch"
                    ))
                })?;
            vec![(node_names.len() + branch, 0, unit)]
        }
    };
    Ok(PeriodicObservation {
        phase_response: None,
        terms,
    })
}

/// The sources the card reports, each with how its unit drive enters the
/// lifted system: every independent source in name order, or the named ones
/// in the order the card names them.
fn resolve_sources(
    selection: &HbxfSources,
    circuit: &CircuitData,
    solver: &HbSolver,
    num_nodes: usize,
) -> Result<Vec<ResolvedSource>, SimulationError> {
    let voltage = |index: usize, name: &str| -> Result<ResolvedSource, SimulationError> {
        let branch = solver
            .periodic_voltage_source_branch(index)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(".PXF source '{name}' has no periodic branch"))
            })?;
        Ok(ResolvedSource {
            input: HbxfInput {
                name: name.to_ascii_uppercase(),
                quantity: HbxfQuantity::Voltage,
            },
            excitation: SourceExcitation::Branch(num_nodes + branch),
        })
    };
    let current = |index: usize, name: &str| -> Result<ResolvedSource, SimulationError> {
        let node = |terminal: usize| {
            if terminal > num_nodes {
                return Err(SimulationError::Circuit(format!(
                    ".PXF source '{name}' references node {terminal}, outside the circuit"
                )));
            }
            Ok(terminal.checked_sub(1))
        };
        let (from, into) = (
            node(circuit.current_sources.node_pos[index])?,
            node(circuit.current_sources.node_neg[index])?,
        );
        Ok(ResolvedSource {
            input: HbxfInput {
                name: name.to_ascii_uppercase(),
                quantity: HbxfQuantity::Current,
            },
            // A source whose terminals coincide drives nothing: its transfer
            // is zero.
            excitation: if from == into {
                SourceExcitation::Injection {
                    from: None,
                    into: None,
                }
            } else {
                SourceExcitation::Injection { from, into }
            },
        })
    };
    match selection {
        HbxfSources::All => {
            let mut resolved = Vec::new();
            for (index, name) in circuit.voltage_sources.names.iter().enumerate() {
                if !circuit.is_part_tie(index) {
                    resolved.push(voltage(index, name)?);
                }
            }
            for (index, name) in circuit.current_sources.names.iter().enumerate() {
                resolved.push(current(index, name)?);
            }
            if resolved.is_empty() {
                return Err(SimulationError::Circuit(
                    ".PXF SOURCES=ALL finds no independent voltage or current source in the \
                     circuit"
                        .into(),
                ));
            }
            resolved.sort_by(|left, right| left.input.name.cmp(&right.input.name));
            Ok(resolved)
        }
        HbxfSources::Named(names) => names
            .iter()
            .map(|name| {
                if let Some(index) = circuit
                    .voltage_sources
                    .names
                    .iter()
                    .position(|source| source.eq_ignore_ascii_case(name))
                {
                    return voltage(index, name);
                }
                if let Some(index) = circuit
                    .current_sources
                    .names
                    .iter()
                    .position(|source| source.eq_ignore_ascii_case(name))
                {
                    return current(index, name);
                }
                Err(SimulationError::Circuit(format!(
                    ".PXF SOURCES= names '{name}', which is not an independent voltage or \
                     current source of the circuit"
                )))
            })
            .collect(),
    }
}
