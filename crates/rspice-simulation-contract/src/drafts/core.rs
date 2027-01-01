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
    /// Ramp the supplies from zero, `STARTUP` on this card: every source
    /// whose value is DC alone rises to it over the first 20 us, and the
    /// others follow their waveforms.
    #[serde(default)]
    pub ramp_supplies: bool,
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
            ramp_supplies: false,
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

    /// The transient's times that cannot run, each at its row: those that do
    /// not read, and those that do not fit each other. A zero step time
    /// prints at the steps the run takes; only injected noise needs one.
    #[must_use]
    pub fn time_refusals(&self) -> Vec<FieldRefusal> {
        let mut refused = Refusals::default();
        let stop = refused.value("Stop time", "stop time", &self.stop);
        let step = refused.value("Step time", "step time", &self.step);
        let start = refused.value("Start time", "start time", &self.start);
        let max = self.max_step.trim();
        let max = (!max.is_empty() && !max.eq_ignore_ascii_case("auto"))
            .then(|| refused.value("Max step", "max step", max))
            .flatten();
        let stop = stop.filter(|stop| {
            if *stop <= 0.0 {
                refused.refuse("Stop time", "Stop time must be above 0");
            }
            *stop > 0.0
        });
        if let Some(start) = start {
            if start < 0.0 {
                refused.refuse("Start time", "Start time must not be below 0");
            } else if stop.is_some_and(|stop| start >= stop) {
                refused.refuse("Start time", "Start time must be below Stop time");
            }
        }
        for (field, value) in [("Step time", step), ("Max step", max)] {
            let Some(value) = value else { continue };
            if value < 0.0 {
                refused.refuse(field, format!("{field} must not be below 0"));
            } else if self.noise.enabled && value == 0.0 {
                refused.refuse(
                    field,
                    format!("{field} must be above 0 while the run injects noise"),
                );
            } else if self.noise.enabled && stop.is_some_and(|stop| value > stop) {
                refused.refuse(
                    field,
                    format!("{field} must not be above Stop time while the run injects noise"),
                );
            }
        }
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

/// DISTO draft with its own AC sweep and optional second-tone ratio.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DistoDraft {
    pub sweep: AcSetup,
    /// Empty or `auto` selects single-tone harmonic distortion.
    pub f2_over_f1: String,
}
