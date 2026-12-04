//! `.PSP` and `.HBSP`: an authored periodic scattering card, run against the
//! steady state the plan bound it to, which is never re-solved.

use super::*;
use crate::analysis::pac::PacSweepType;
use crate::analysis::s_param::PeriodicPortNoiseReference;
use crate::netlist::{FreqVariation, PspCard};

impl Engine {
    /// Run one authored `.PSP` card around a retained shooting steady state.
    /// With `DONOISE=YES` the result holds the reported channels' intrinsic
    /// noise waves; [`PeriodicPortNoiseReference::from_psp_card`] reads the
    /// noise parameters the card asks for between them.
    pub fn run_psp_card_from_pss_with_abort(
        &self,
        netlist: &Netlist,
        card: &PspCard,
        operating_point: &crate::engine::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PspAnalysisResult, SimulationError> {
        let reference = PeriodicPortNoiseReference::from_psp_card(card)?;
        let prepared = self.prepare_psp_from_pss_with_noise_and_abort(
            netlist,
            card_config(card),
            operating_point,
            card.donoise == Some(true),
            abort,
        )?;
        let result = reported_ports(card, prepared, reference.is_some(), abort)?;
        self.with_noise_parameters(card, result, reference, abort)
    }

    /// Run one authored `.HBSP` card around a retained harmonic-balance
    /// steady state, its noise as [`Self::run_psp_card_from_pss_with_abort`]
    /// reads a `.PSP` card's.
    pub fn run_hbsp_card_from_hb_with_abort(
        &self,
        netlist: &Netlist,
        card: &PspCard,
        operating_point: &HbOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PspAnalysisResult, SimulationError> {
        let reference = PeriodicPortNoiseReference::from_psp_card(card)?;
        let prepared = self.prepare_psp_from_hb_with_noise_and_abort(
            netlist,
            card_config(card),
            operating_point,
            card.donoise == Some(true),
            abort,
        )?;
        let result = reported_ports(card, prepared, reference.is_some(), abort)?;
        self.with_noise_parameters(card, result, reference, abort)
    }

    /// `result` with the noise parameters `reference` asks for, read at
    /// each offset with the Boltzmann constant of this engine's dialect.
    fn with_noise_parameters(
        &self,
        card: &PspCard,
        mut result: PspAnalysisResult,
        reference: Option<PeriodicPortNoiseReference>,
        abort: &dyn AbortSignal,
    ) -> Result<PspAnalysisResult, SimulationError> {
        let Some(reference) = reference else {
            return Ok(result);
        };
        let boltzmann =
            crate::engine::hb::pnoise::pnoise_physical_constants(self.config.spice_dialect)
                .boltzmann;
        let points = result
            .derive_noise_parameters_with_abort(&reference, boltzmann, abort)
            .map_err(|error| match error {
                crate::analysis::s_param::NetworkError::Aborted => SimulationError::Aborted,
                error => SimulationError::Circuit(format!(
                    "{}: the noise parameters could not be read: {error}",
                    card.carrier.directive()
                )),
            })?;
        result.noise_parameters = Some(super::PspNoiseParameters { reference, points });
        Ok(result)
    }
}

impl PeriodicPortNoiseReference {
    /// The noise parameters a `.PSP` or `.HBSP` card asks for, between the
    /// channels `NOISEIN=` and `NOISEOUT=` name, refused as the run would
    /// refuse them; none when the card names neither. An unsaid sideband is
    /// sideband zero, and an unsaid temperature this type's default.
    pub fn from_psp_card(card: &PspCard) -> Result<Option<Self>, SimulationError> {
        let directive = card.carrier.directive();
        let refuse = |message: String| SimulationError::Circuit(format!("{directive}: {message}"));
        let (Some(input_port), Some(output_port)) = (card.noise_input_port, card.noise_output_port)
        else {
            let parameters = card.noise_input_port.is_some()
                || card.noise_output_port.is_some()
                || card.noise_input_sideband.is_some()
                || card.noise_output_sideband.is_some()
                || card.image_sideband.is_some()
                || card.reference_temperature.is_some()
                || card.unused_temperature.is_some()
                || card.unused_at_ports.is_some();
            return if parameters {
                Err(refuse(
                    "noise parameters are read between the channels NOISEIN= and NOISEOUT= \
                     name; give both"
                        .into(),
                ))
            } else {
                Ok(None)
            };
        };
        if card.donoise != Some(true) {
            return Err(refuse(
                "noise parameters are derived from the noise correlations; set DONOISE=YES, or \
                 remove NOISEIN= and NOISEOUT="
                    .into(),
            ));
        }
        if card.unused_temperature.is_some() && card.unused_at_ports == Some(true) {
            return Err(refuse(
                "TUNUSED= is given twice, as a temperature and as PORTS; give one".into(),
            ));
        }
        for (key, sideband) in [
            ("NOISEINSIDEBAND", card.noise_input_sideband),
            ("NOISEOUTSIDEBAND", card.noise_output_sideband),
            ("IMAGESIDEBAND", card.image_sideband),
        ] {
            if let Some(sideband) = sideband.filter(|band| band.unsigned_abs() > card.max_sideband)
            {
                return Err(refuse(format!(
                    "{key}={sideband} lies outside the sidebands MAXSIDEBAND={} reads; give \
                     MAXSIDEBAND={} or more",
                    card.max_sideband,
                    sideband.unsigned_abs()
                )));
            }
        }
        let defaults = Self::default();
        let reference = Self {
            input_port,
            output_port,
            input_sideband: card.noise_input_sideband.unwrap_or(0),
            output_sideband: card.noise_output_sideband.unwrap_or(0),
            reference_temperature_kelvin: card
                .reference_temperature
                .unwrap_or(defaults.reference_temperature_kelvin),
            termination_temperature_kelvin: card
                .unused_temperature
                .unwrap_or(defaults.termination_temperature_kelvin),
            terminations_at_ports: card.unused_at_ports == Some(true),
            image_sideband: card.image_sideband,
        };
        let window = i32::try_from(card.max_sideband).unwrap_or(i32::MAX);
        reference
            .validate(
                (!card.ports.is_empty()).then_some(card.ports.len()),
                -window,
                window,
            )
            .map_err(refuse)?;
        Ok(Some(reference))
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
/// or not, so the kept coefficients and noise waves are those of the whole
/// network.
///
/// The noise parameters read every port's termination, so a card that asks
/// for them (`noise_parameters`) must report every port.
fn reported_ports(
    card: &PspCard,
    prepared: PreparedPsp,
    noise_parameters: bool,
    abort: &dyn AbortSignal,
) -> Result<PspAnalysisResult, SimulationError> {
    let directive = card.carrier.directive();
    let declared = prepared.ports().len();
    if noise_parameters && !card.ports.is_empty() && card.ports.len() < declared {
        return Err(SimulationError::Circuit(format!(
            "{directive} reads noise parameters with every port reported, and PORTS= lists {} of \
             the circuit's {declared} ports; list every port in PORTS=, or remove NOISEIN= and \
             NOISEOUT=",
            card.ports.len()
        )));
    }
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
    let noise = result.noise.map(|points| {
        points
            .into_iter()
            .map(|point| PspNoiseCorrelation {
                frequency: point.frequency,
                wave_correlation: channels
                    .iter()
                    .map(|from_row| {
                        channels
                            .iter()
                            .map(|from_column| {
                                point.wave_correlation[from_row - 1][from_column - 1]
                            })
                            .collect()
                    })
                    .collect(),
            })
            .collect()
    });
    Ok(PspAnalysisResult {
        ports: indices
            .iter()
            .map(|index| result.ports[*index].clone())
            .collect(),
        fundamental_freq: result.fundamental_freq,
        sideband_min: result.sideband_min,
        sideband_max: result.sideband_max,
        data,
        noise,
        termination_noise_temperatures_kelvin: indices
            .iter()
            .map(|index| result.termination_noise_temperatures_kelvin[*index])
            .collect(),
        noise_parameters: None,
    })
}
