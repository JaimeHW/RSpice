//! `.PSP` and `.HBSP`: an authored periodic scattering card, run against the
//! steady state the plan bound it to, which is never re-solved.

use super::*;
use crate::analysis::pac::PacSweepType;
use crate::netlist::{FreqVariation, PspCard};

impl Engine {
    /// Run one authored `.PSP` card around a retained shooting steady state.
    pub fn run_psp_card_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        card: &PspCard,
        operating_point: &crate::engine::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PspAnalysisResult, SimulationError> {
        let prepared = self.prepare_psp_from_pss_with_noise_and_abort(
            netlist,
            card_config(card),
            operating_point,
            false,
            abort,
        )?;
        reported_ports(card, prepared, abort)
    }

    /// Run one authored `.HBSP` card around a retained harmonic-balance
    /// steady state.
    pub fn run_hbsp_card_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        card: &PspCard,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PspAnalysisResult, SimulationError> {
        let prepared = self.prepare_psp_from_hb_with_noise_and_abort(
            netlist,
            card_config(card),
            operating_point,
            false,
            abort,
        )?;
        reported_ports(card, prepared, abort)
    }
}

/// The sweep and sideband window the card asks for. Every port is driven at
/// every sideband of the window, so no input source or output is named.
fn card_config(card: &PspCard) -> PacConfig {
    let window = i32::try_from(card.max_sideband).unwrap_or(i32::MAX);
    PacConfig {
        sweep_start: card.sweep.start_freq,
        sweep_stop: card.sweep.stop_freq,
        num_points: card.sweep.points,
        sweep_type: match card.sweep.variation {
            FreqVariation::Lin => PacSweepType::Linear,
            FreqVariation::Dec => PacSweepType::Decade,
            FreqVariation::Oct => PacSweepType::Octave,
        },
        sideband_min: -window,
        sideband_max: window,
        reltol: card.reltol,
        abstol: card.abstol,
        ..Default::default()
    }
}

/// Solve every port, then keep the ports `PORTS=` lists, in its order. Each
/// port stays terminated in its reference impedance whether it is reported
/// or not, so the kept coefficients are those of the whole network.
fn reported_ports(
    card: &PspCard,
    prepared: PreparedPsp,
    abort: &dyn AbortSignal,
) -> Result<PspAnalysisResult, SimulationError> {
    let directive = card.carrier.directive();
    let indices = card
        .ports
        .iter()
        .map(|number| {
            prepared
                .ports()
                .iter()
                .position(|port| port.number == *number)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "{directive} PORTS= lists port {number}, and the circuit declares ports {}; \
                         list ports it declares",
                        prepared
                            .ports()
                            .iter()
                            .map(|port| port.number.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let result = prepared.run_with_abort(abort)?;
    if indices.is_empty() {
        return Ok(result);
    }
    let sidebands = usize::try_from(result.sideband_max - result.sideband_min + 1)
        .map_err(|_| SimulationError::Circuit(format!("{directive} sideband window is empty")))?;
    let channels = indices
        .iter()
        .flat_map(|index| (0..sidebands).map(move |band| index * sidebands + band + 1))
        .collect::<Vec<_>>();
    let data = result
        .data
        .iter()
        .map(|full| {
            let mut kept = SMatrix::new(full.frequency, channels.len());
            for (row, from_row) in channels.iter().enumerate() {
                for (column, from_column) in channels.iter().enumerate() {
                    kept.set(row + 1, column + 1, full.get(*from_row, *from_column));
                }
            }
            kept
        })
        .collect();
    Ok(PspAnalysisResult {
        ports: indices
            .iter()
            .map(|index| result.ports[*index].clone())
            .collect(),
        fundamental_freq: result.fundamental_freq,
        sideband_min: result.sideband_min,
        sideband_max: result.sideband_max,
        data,
        noise: None,
    })
}
