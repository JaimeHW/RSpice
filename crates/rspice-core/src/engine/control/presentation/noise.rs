//! Noise vectors keep power density distinct from amplitude density.
use super::*;
use crate::analysis::noise::{
    NoiseContributionKind, NoiseContributionProbe, NoiseInputQuantity, NoiseResult,
};

#[derive(Clone, Copy)]
pub(super) enum NoiseColumn {
    OutputAmplitude,
    InputAmplitude,
    OutputDensity,
    InputDensity,
    GainSquared,
    GainMagnitude,
    ReferralCapped,
}

impl NoiseColumn {
    pub(super) fn sample(self, point: &NoiseResult) -> Value {
        match self {
            Self::OutputAmplitude => point.output_noise_rms(),
            Self::InputAmplitude => point.input_referred_rms(),
            Self::OutputDensity => point.output_noise_density,
            Self::InputDensity => point.input_referred_density,
            Self::GainSquared => point.input_gain_squared,
            Self::GainMagnitude => point.input_gain_magnitude,
            Self::ReferralCapped => {
                if point.input_referral_capped() {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    fn unit(self, quantity: Option<NoiseInputQuantity>) -> SignalUnit {
        let current = quantity == Some(NoiseInputQuantity::Current);
        match self {
            Self::OutputAmplitude => {
                SignalUnit::Custom(NoiseInputQuantity::Voltage.amplitude_density_unit().into())
            }
            Self::InputAmplitude => SignalUnit::Custom(
                quantity
                    .unwrap_or(NoiseInputQuantity::Voltage)
                    .amplitude_density_unit()
                    .into(),
            ),
            Self::OutputDensity => SignalUnit::Custom("V^2/Hz".into()),
            Self::InputDensity => {
                SignalUnit::Custom(if current { "A^2/Hz" } else { "V^2/Hz" }.into())
            }
            Self::GainSquared if current => SignalUnit::Custom("ohm^2".into()),
            Self::GainMagnitude if current => SignalUnit::Ohm,
            Self::GainSquared | Self::GainMagnitude | Self::ReferralCapped => {
                SignalUnit::Dimensionless
            }
        }
    }
}

impl ControlCircuit {
    /// ngspice's noise makes two plots: the spectrum (`noise1`, the dataset)
    /// and the integrated noise (`noise2`, frontend/outitf.c via
    /// noisean.c:285), which becomes the current plot. Its first vector,
    /// `onoise_total`, is its scale.
    pub(in crate::engine::control) fn integrated_noise_plot(
        &mut self,
        line: usize,
    ) -> Result<(), ControlError> {
        let Some(ControlAnalysisResult::Noise(points)) =
            self.datasets.last().map(|dataset| &dataset.result)
        else {
            return Ok(());
        };
        let band = crate::analysis::IntegratedNoise::from_slice(points);
        if !band.spans_band() {
            return Ok(());
        }
        let (output, input) = band.spice_band_totals();
        let input_unit = match points.first().and_then(|point| point.input_quantity) {
            Some(NoiseInputQuantity::Current) => SignalUnit::Ampere,
            _ => SignalUnit::Volt,
        };
        let totals = [
            ("onoise_total", output, SignalUnit::Volt),
            ("inoise_total", input, input_unit),
        ];
        let has_input = points.iter().all(NoiseResult::input_referral_available);
        let name = self.new_plot_name("noise", line)?;
        self.vectors
            .new_analysis_plot(name, self.datasets.len(), "Integrated Noise");
        for (vector, value, unit) in totals {
            if vector == "inoise_total" && !has_input {
                continue;
            }
            let value = VectorValue {
                samples: vec![value.into()],
                complex: false,
                scale: None,
                unit,
            };
            self.push_vector(vector, value, false);
        }
        Ok(())
    }
}

pub(super) fn select<'a>(
    dataset: &'a ControlNamedDataset,
    name: &str,
    line: usize,
) -> Result<Option<Selected<'a>>, ControlError> {
    let (ControlAnalysisResult::Noise(points)
    | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. })) = &dataset.result
    else {
        return Ok(None);
    };
    let (column, signal) = match name.to_ascii_lowercase().as_str() {
        "onoise_spectrum" => (NoiseColumn::OutputAmplitude, "onoise_spectrum"),
        "inoise_spectrum" => (NoiseColumn::InputAmplitude, "inoise_spectrum"),
        "onoise" | "output_noise_density" => (NoiseColumn::OutputDensity, "output_noise_density"),
        "inoise" | "input_referred_density" => {
            (NoiseColumn::InputDensity, "input_referred_density")
        }
        "input_gain_squared" => (NoiseColumn::GainSquared, "input_gain_squared"),
        "input_gain_magnitude" => (NoiseColumn::GainMagnitude, "input_gain_magnitude"),
        "input_referral_capped" => (NoiseColumn::ReferralCapped, "input_referral_capped"),
        _ => return Ok(None),
    };
    if matches!(
        column,
        NoiseColumn::InputAmplitude | NoiseColumn::InputDensity
    ) && !points.iter().all(NoiseResult::input_referral_available)
    {
        return Err(unavailable(line, dataset, name));
    }
    let first = points
        .first()
        .ok_or_else(|| unavailable(line, dataset, name))?;
    Ok(Some(Selected {
        dataset,
        id: ControlVectorId {
            dataset: dataset.name.clone(),
            signal: signal.into(),
        },
        column: Column::Noise(column),
        unit: column.unit(first.input_quantity),
        noise_probe: None,
    }))
}

pub(super) fn contribution<'a>(
    dataset: &'a ControlNamedDataset,
    name: &str,
    args: &[Expr],
    line: usize,
) -> Result<Selected<'a>, ControlError> {
    let (ControlAnalysisResult::Noise(points)
    | ControlAnalysisResult::NoiseTable(FrequencyDataResult { points, .. })) = &dataset.result
    else {
        return Err(unavailable(line, dataset, name));
    };
    if !(1..=2).contains(&args.len()) {
        return Err(command_error(
            line,
            "DNO/DNI requires a device and an optional mechanism",
        ));
    }
    let raw = args
        .iter()
        .map(|arg| match arg {
            Expr::Param(value) | Expr::StringLiteral(value) => Ok(value.to_ascii_lowercase()),
            _ => Err(command_error(
                line,
                "DNO/DNI operands must name a device or mechanism",
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let probe = NoiseContributionProbe {
        kind: if name == "DNI" {
            NoiseContributionKind::Input
        } else {
            NoiseContributionKind::Output
        },
        device: raw
            .first()
            .cloned()
            .ok_or_else(|| unavailable(line, dataset, name))?,
        mechanism: raw.get(1).cloned(),
    };
    if probe.kind == NoiseContributionKind::Input
        && !points.iter().all(NoiseResult::input_referral_available)
    {
        return Err(command_error(
            line,
            "Input noise undefined at a transfer null".to_string(),
        ));
    }
    let first = points
        .first()
        .ok_or_else(|| unavailable(line, dataset, name))?;
    first
        .contribution(&probe)
        .map_err(|error| command_error(line, error.to_string()))?;
    let unit = if probe.kind == NoiseContributionKind::Input {
        NoiseColumn::InputDensity
    } else {
        NoiseColumn::OutputDensity
    }
    .unit(first.input_quantity);
    Ok(Selected {
        dataset,
        id: ControlVectorId {
            dataset: dataset.name.clone(),
            signal: format!("{}({})", name.to_ascii_lowercase(), raw.join(",")),
        },
        column: Column::NoiseContribution,
        unit,
        noise_probe: Some(probe),
    })
}
