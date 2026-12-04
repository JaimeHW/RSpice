//! Core persisted simulator setup drafts.

use super::parse::{parse_nonnegative, parse_positive};
use crate::field_refusal::{FieldRefusal, Refusals};

/// `.tran` draft. SI suffixes allowed; "auto" max step defers to the
/// engine's LTE control.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranSetup {
    /// Stop time.
    pub stop: String,
    /// Suggested step time.
    pub step: String,
    /// Output start time.
    pub start: String,
    /// Max timestep, or "auto".
    pub max_step: String,
    /// Skip the DC operating point and use initial conditions.
    pub uic: bool,
    /// Optional accepted-state capture and immutable continuation selections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<crate::tran_checkpoint::TranCheckpointDraft>,
    /// The device noise the run injects, written on this card.
    #[serde(default)]
    pub noise: TranNoise,
    /// The accuracy preset, or `None` for the Options page's tolerances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<crate::accuracy::TransientAccuracy>,
    /// The stop at steady state: `STEADY` on this card, and its settings.
    #[serde(default)]
    pub steady: super::TranSteadyState,
    /// The `.WAVE` files the run writes, one per row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wave_files: Vec<super::TranWaveFile>,
}

impl Default for TranSetup {
    fn default() -> Self {
        Self {
            stop: "1m".to_owned(),
            step: "10n".to_owned(),
            start: "0".to_owned(),
            max_step: "auto".to_owned(),
            uic: false,
            checkpoint: None,
            noise: TranNoise::default(),
            accuracy: None,
            steady: super::TranSteadyState::default(),
            wave_files: Vec::new(),
        }
    }
}

impl TranSetup {
    /// Why the noise block cannot run as authored, or `None` when it is off
    /// or runs.
    pub fn noise_configuration_error(&self) -> Option<String> {
        let mut refused = Refusals::default();
        self.read_noise(&mut refused);
        refused.first(()).err()
    }

    /// Every refusal the run of this transient meets before its own times
    /// are read: the noise block's, the steady-state settings' and each WAV
    /// file's, each at the row of the form that holds it.
    #[must_use]
    pub fn manifest_refusals(&self) -> Vec<FieldRefusal> {
        let mut refused = Refusals::default();
        self.read_noise(&mut refused);
        refused.extend(self.cards_refusals());
        refused.into_vec()
    }

    /// The noise block's problems, each kept in `refused` at its row.
    fn read_noise(&self, refused: &mut Refusals) {
        if !self.noise.enabled {
            return;
        }
        refused.read("Seed", self.noise.parsed_seed());
        let fmax = refused.read(
            "Max frequency",
            parse_positive(&self.noise.fmax, "maximum noise frequency"),
        );
        // An empty floor is the engine's `1/tstop`, not a missing value;
        // an authored one has to sit inside the band the ceiling opens.
        if !self.noise.fmin.trim().is_empty() {
            let fmin = refused.read(
                "Min frequency",
                parse_positive(&self.noise.fmin, "minimum noise frequency"),
            );
            if refused.reads(&["Max frequency", "Min frequency"]) && fmin >= fmax {
                refused.refuse(
                    "Min frequency",
                    "minimum noise frequency must be below the maximum noise frequency",
                );
            }
        }
        refused.read("Scale", parse_nonnegative(&self.noise.scale, "noise scale"));
        // A checkpoint restores the circuit, not the noise sources' draw,
        // so a resumed noisy run would not be the run it continues.
        if self
            .checkpoint
            .as_ref()
            .is_some_and(|draft| draft.interval.is_some() || !draft.resume.is_empty())
        {
            refused.refuse(
                "Transient noise",
                "checkpoints are not kept for a transient with noise",
            );
        }
    }
}

/// A transient's noise block: off, or the band, seed and scale of the device
/// noise the engine injects. On, it is the `.tran` card's `NOISEFMAX=` and
/// the keywords that follow it; off, the card carries none of them.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranNoise {
    pub enabled: bool,
    /// Highest noise frequency, in hertz.
    pub fmax: String,
    /// Lowest flicker frequency, in hertz. Empty is the engine's `1/tstop`,
    /// the longest period the window resolves.
    pub fmin: String,
    /// Empty inherits `.OPTIONS SEED` or the engine's reproducible default.
    pub seed: String,
    /// Multiplier on every device's noise; zero is the noiseless baseline.
    pub scale: String,
}

impl Default for TranNoise {
    fn default() -> Self {
        Self {
            enabled: false,
            fmax: "10G".to_owned(),
            fmin: String::new(),
            seed: "1".to_owned(),
            scale: "1".to_owned(),
        }
    }
}

impl TranNoise {
    pub fn parsed_seed(&self) -> Result<Option<u64>, String> {
        let seed = self.seed.trim();
        if seed.is_empty() {
            Ok(None)
        } else {
            seed.parse::<u64>().map(Some).map_err(|_| {
                "noise seed must be a whole number from 0 to 18446744073709551615, or empty to inherit"
                    .to_owned()
            })
        }
    }
}

/// `.ac` draft — DISTO rides on the same sweep.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcSetup {
    /// Start frequency.
    pub fstart: String,
    /// Stop frequency.
    pub fstop: String,
    /// Points per decade/octave, or total when linear.
    pub points: String,
    /// 0 = decade, 1 = octave, 2 = linear.
    pub sweep: usize,
    /// Where an AC analysis linearizes the circuit: its operating point, or
    /// times during one of the test's transients. A distortion analysis
    /// sweeps the same band and always runs at its operating point.
    #[serde(
        default,
        skip_serializing_if = "crate::small_signal_at::SmallSignalAt::is_operating_point"
    )]
    pub at: crate::small_signal_at::SmallSignalAt,
    /// What the sweep steps instead of frequency: the temperature or a test
    /// variable, at one frequency. `None` sweeps frequency across the band.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<crate::small_signal_sweep::VariableSweep>,
}

impl Default for AcSetup {
    fn default() -> Self {
        Self {
            fstart: "1".to_owned(),
            fstop: "1G".to_owned(),
            points: "101".to_owned(),
            sweep: 0,
            at: Default::default(),
            over: None,
        }
    }
}

/// `.dc` draft with the optional nested secondary sweep.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcSetup {
    /// Swept source name.
    pub source: String,
    /// Sweep start value.
    pub start: String,
    /// Sweep stop value.
    pub stop: String,
    /// Sweep step.
    pub step: String,
    /// Nested secondary sweep enabled.
    pub nested: bool,
    /// Secondary source name.
    pub source2: String,
    /// Secondary start.
    pub start2: String,
    /// Secondary stop.
    pub stop2: String,
    /// Secondary step.
    pub step2: String,
    /// Sweep out to the stop value and back again as one continued solve.
    ///
    /// Defaulted on read so a project saved before retracing existed opens as
    /// the one-way sweep it was authored as, rather than failing to load.
    #[serde(default)]
    pub hysteresis: bool,
    /// 0 = linear, 1 = ordered list, 2 = decade, 3 = octave.
    #[serde(default)]
    pub mode: usize,
    #[serde(default)]
    pub values: String,
    #[serde(default = "default_dc_points")]
    pub points: String,
    #[serde(default)]
    pub mode2: usize,
    #[serde(default)]
    pub values2: String,
    #[serde(default = "default_dc_points")]
    pub points2: String,
}

impl Default for DcSetup {
    fn default() -> Self {
        Self {
            source: "V1".to_owned(),
            start: "0".to_owned(),
            stop: "5".to_owned(),
            step: "0.01".to_owned(),
            nested: false,
            source2: "V2".to_owned(),
            start2: "0".to_owned(),
            stop2: "3.3".to_owned(),
            step2: "0.1".to_owned(),
            hysteresis: false,
            mode: 0,
            values: "0 1 2 3 4 5".into(),
            points: default_dc_points(),
            mode2: 0,
            values2: "0 1 2 3.3".into(),
            points2: default_dc_points(),
        }
    }
}

fn default_dc_points() -> String {
    "10".into()
}

impl DcSetup {
    pub fn to_config(&self) -> Result<crate::config::DcSweepConfig, String> {
        use crate::config::{DcAxisMode, DcSweepConfig, DcSweepModes};
        let parse = |name: &str, text: &str| {
            crate::spice_value::parse_spice_value_checked(text)
                .map_err(|error| format!("{name}: {error}"))
        };
        let primary = DcAxisMode::from_draft(self.mode, &self.values, &self.points)?;
        let axis = |mode: &DcAxisMode, start: &str, stop: &str, step: &str| {
            if let DcAxisMode::List { values } = mode {
                Ok((values[0], *values.last().unwrap(), 0.0))
            } else {
                let step = if matches!(mode, DcAxisMode::Linear) {
                    parse("step", step)?
                } else {
                    0.0
                };
                Ok::<_, String>((parse("start", start)?, parse("stop", stop)?, step))
            }
        };
        let (start, stop, step) = axis(&primary, &self.start, &self.stop, &self.step)?;
        let mut config = DcSweepConfig {
            source: self.source.trim().into(),
            start,
            stop,
            step,
            hysteresis: self.hysteresis,
            modes: DcSweepModes {
                primary,
                secondary: DcAxisMode::Linear,
            },
            ..Default::default()
        };
        if self.nested {
            config.modes.secondary =
                DcAxisMode::from_draft(self.mode2, &self.values2, &self.points2)?;
            let (start, stop, step) = axis(
                &config.modes.secondary,
                &self.start2,
                &self.stop2,
                &self.step2,
            )?;
            config.source2 = Some(self.source2.trim().into());
            config.start2 = Some(start);
            config.stop2 = Some(stop);
            config.step2 = Some(step);
        }
        config.validate().map_err(|errors| errors.join("; "))?;
        Ok(config)
    }
}

/// DISTO draft with its own AC sweep and optional second-tone ratio.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DistoDraft {
    pub sweep: AcSetup,
    /// Empty or `auto` selects single-tone harmonic distortion.
    pub f2_over_f1: String,
}
