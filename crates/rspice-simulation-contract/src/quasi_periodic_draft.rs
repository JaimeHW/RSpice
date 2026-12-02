//! Saved quasi-periodic analysis drafts and their validated specifications.

mod qpac;
mod qpnoise;
mod qpsp;
mod qpxf;

pub use qpac::QuasiPeriodicAcDraft;
pub use qpnoise::{
    QpnoiseLatticeSelection, QpnoiseOutputDraft, QpnoiseSourceSelection, QuasiPeriodicNoiseDraft,
};
pub use qpsp::{QpspSidebandSelection, QuasiPeriodicSParameterDraft};
pub use qpxf::{QpxfSidebandSelection, QpxfSourceSelection, QuasiPeriodicTransferDraft};

use crate::analysis_spec::{AnalysisSpec, HbToneSpec, QpssControls};
use crate::drafts::parse::{parse_positive, parse_positive_usize};
use crate::spice_value::parse_spice_value_checked;
use rspice_core::analysis::quasi_periodic::{
    QuasiPeriodicLinearConfig, QuasiPeriodicLinearMethod, QuasiPeriodicSampling,
};
use rspice_core::engine::{QpssInitialState, QpssOscillator, QpssOscillatorSeed, QpssSourceTone};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QpssDraft {
    pub tones: String,
    pub harmonics: String,
    pub max_iterations: String,
    pub relative_tolerance: String,
    pub current_absolute_tolerance: String,
    pub voltage_absolute_tolerance: String,
    pub max_backtracks: String,
    pub linear_method: QuasiPeriodicLinearMethod,
    pub krylov_restart: String,
    pub krylov_cycles: String,
    pub linear_tolerance: String,
    pub max_mixing_order: String,
    pub oversample: String,
    pub collocation_points: String,
    pub source_tones: String,
    pub dc_initialization: bool,
    pub autonomous: bool,
    pub oscillator_node: String,
    pub oscillator_tone: String,
    pub oscillator_phase_tuple: String,
    pub oscillator_amplitude: String,
    pub oscillator_minimum_amplitude: String,
    pub oscillator_frequency_step: String,
    pub oscillator_seeds: String,
}

impl Default for QpssDraft {
    fn default() -> Self {
        Self {
            tones: "1G, 1.001G".into(),
            harmonics: "7, 7".into(),
            max_iterations: "100".into(),
            relative_tolerance: "1e-6".into(),
            current_absolute_tolerance: "1e-12".into(),
            voltage_absolute_tolerance: "1e-9".into(),
            max_backtracks: "20".into(),
            linear_method: QuasiPeriodicLinearMethod::Auto,
            krylov_restart: "32".into(),
            krylov_cycles: "20".into(),
            linear_tolerance: "1e-10".into(),
            max_mixing_order: String::new(),
            oversample: "2".into(),
            collocation_points: String::new(),
            source_tones: String::new(),
            dc_initialization: false,
            autonomous: false,
            oscillator_node: String::new(),
            oscillator_tone: "1".into(),
            oscillator_phase_tuple: String::new(),
            oscillator_amplitude: "0.1".into(),
            oscillator_minimum_amplitude: "1e-6".into(),
            oscillator_frequency_step: "0.2".into(),
            oscillator_seeds: String::new(),
        }
    }
}

fn counts(value: &str, label: &str) -> Result<Vec<usize>, String> {
    value
        .split(',')
        .map(str::trim)
        .map(|value| parse_positive_usize(value, label))
        .collect()
}

impl QpssDraft {
    pub fn to_spec(&self) -> Result<AnalysisSpec, String> {
        let frequencies = self
            .tones
            .split(',')
            .map(str::trim)
            .map(|value| parse_positive(value, "QPSS tone"))
            .collect::<Result<Vec<_>, _>>()?;
        let harmonics = counts(&self.harmonics, "QPSS harmonic order")?;
        if frequencies.len() != harmonics.len() {
            return Err("QPSS must declare one harmonic order per tone".into());
        }
        let tones = frequencies
            .into_iter()
            .zip(harmonics)
            .enumerate()
            .map(|(index, (frequency, harmonics))| {
                HbToneSpec::new(frequency, harmonics).with_name(format!("tone{}", index + 1))
            })
            .collect::<Vec<_>>();
        let sampling = if self.collocation_points.trim().is_empty() {
            QuasiPeriodicSampling::Oversample(counts(&self.oversample, "QPSS oversampling")?)
        } else {
            QuasiPeriodicSampling::Exact(counts(
                &self.collocation_points,
                "QPSS collocation points",
            )?)
        };
        let mut source_tones = Vec::new();
        for entry in self
            .source_tones
            .split([',', ';', '\n'])
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
        {
            let (source, number) = entry.rsplit_once('=').ok_or_else(|| {
                "QPSS source assignments use source=tone, such as V1=1, V2=2".to_owned()
            })?;
            source_tones.push(QpssSourceTone {
                source: source.trim().to_owned(),
                tone: parse_positive_usize(number.trim(), "QPSS source tone number")? - 1,
            });
        }
        // Direct mode retains inactive editor buffers but does not parse or
        // execute Krylov-only settings until the operator selects that mode.
        let linear = if self.linear_method == QuasiPeriodicLinearMethod::Direct {
            QuasiPeriodicLinearConfig {
                method: self.linear_method,
                ..Default::default()
            }
        } else {
            QuasiPeriodicLinearConfig {
                method: self.linear_method,
                restart: parse_positive_usize(&self.krylov_restart, "QPSS Krylov restart")?,
                max_cycles: parse_positive_usize(
                    &self.krylov_cycles,
                    "QPSS Krylov restart cycles",
                )?,
                relative_tolerance: parse_positive(
                    &self.linear_tolerance,
                    "QPSS linear tolerance",
                )?,
            }
        };
        let controls = QpssControls {
            linear,
            current_absolute_tolerance: parse_positive(
                &self.current_absolute_tolerance,
                "QPSS current tolerance",
            )?,
            voltage_absolute_tolerance: parse_positive(
                &self.voltage_absolute_tolerance,
                "QPSS voltage tolerance",
            )?,
            max_backtracks: self.max_backtracks.trim().parse::<usize>().map_err(|_| {
                "QPSS maximum backtracks must be an integer from 0 to 60".to_owned()
            })?,
            max_mixing_order: if self.max_mixing_order.trim().is_empty() {
                None
            } else {
                Some(parse_positive_usize(
                    &self.max_mixing_order,
                    "QPSS mixing order",
                )?)
            },
            sampling,
            initial_state: if self.dc_initialization {
                QpssInitialState::DcOperatingPoint
            } else {
                QpssInitialState::Zero
            },
            source_tones,
            oscillator: if self.autonomous {
                Some(self.oscillator_config()?)
            } else {
                None
            },
        };
        let spec = AnalysisSpec::Qpss {
            tones,
            max_iterations: parse_positive_usize(&self.max_iterations, "QPSS maximum iterations")?,
            relative_tolerance: parse_positive(
                &self.relative_tolerance,
                "QPSS relative tolerance",
            )?,
            autonomous: self.autonomous,
            oscillator_node: (!self.oscillator_node.trim().is_empty())
                .then(|| self.oscillator_node.trim().to_owned()),
            controls,
        };
        spec.validate()?;
        Ok(spec)
    }

    fn oscillator_config(&self) -> Result<QpssOscillator, String> {
        let mut oscillator = QpssOscillator::new(
            parse_positive_usize(&self.oscillator_tone, "QPSS oscillator tone")? - 1,
            self.oscillator_node.trim().to_owned(),
        );
        if !self.oscillator_phase_tuple.trim().is_empty() {
            oscillator.phase_tuple = self
                .oscillator_phase_tuple
                .split(',')
                .map(|v| {
                    v.trim().parse::<i32>().map_err(|_| {
                        "QPSS oscillator phase tuple needs comma-separated signed integers"
                            .to_owned()
                    })
                })
                .collect::<Result<_, _>>()?;
        }
        oscillator.initial_amplitude =
            parse_positive(&self.oscillator_amplitude, "QPSS oscillator amplitude")?;
        oscillator.minimum_amplitude = parse_positive(
            &self.oscillator_minimum_amplitude,
            "QPSS oscillator minimum amplitude",
        )?;
        oscillator.max_relative_frequency_step = parse_positive(
            &self.oscillator_frequency_step,
            "QPSS oscillator frequency step",
        )?;
        for entry in self
            .oscillator_seeds
            .split([';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let parts = entry.split(',').map(str::trim).collect::<Vec<_>>();
            if parts.len() != 3 {
                return Err("QPSS additional seeds use node,amplitude,phase-degrees; one entry per line or separated by semicolons".into());
            }
            oscillator.additional_seeds.push(QpssOscillatorSeed {
                node: parts[0].to_owned(),
                amplitude: parse_positive(parts[1], "QPSS seed amplitude")?,
                phase_degrees: parse_spice_value_checked(parts[2])
                    .map_err(|error| format!("invalid QPSS seed phase: {error}"))?,
            });
        }
        Ok(oscillator)
    }
}

pub fn validate_qpss(draft: &QpssDraft) -> Option<String> {
    draft.to_spec().err()
}
