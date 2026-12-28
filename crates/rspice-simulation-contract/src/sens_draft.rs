//! Sensitivity Analysis Configuration
//!
//! Configuration for sensitivity analysis (.sens).
//! Computes the sensitivity of an output to all circuit parameters.

use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use crate::options::format_freq;

/// Sensitivity analysis type
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SensType {
    #[default]
    Dc,
    Ac,
}

/// Sensitivity analysis configuration
///
/// `.SENS` differentiates one output against the variables one filter list
/// selects, out of a universe that is the union of two namespaces: every
/// device and model parameter of the flattened circuit, and every root-scope
/// design parameter, which a filter reaches through the `PARAM:` prefix. An
/// empty filter is the engine's own default — every device and model
/// parameter, and no design parameter — and it is what a new analysis has, so
/// the Studio and `rspice run` read one card the same way.
#[derive(Debug, Clone)]
pub struct SensConfig {
    /// Output expression (node voltage or current)
    pub output_expr: String,
    /// Analysis type (DC or AC)
    pub sens_type: SensType,
    /// AC start frequency (only used for AC sens)
    pub ac_freq: f64,
    /// Canonical filter list, as the card spells it.
    pub filter: String,
    /// The rest of the AC band, when the reader asked for more than one
    /// point. `None` is the single-frequency card the form always wrote.
    pub sweep: Option<crate::config::SensitivitySweep>,
}

impl Default for SensConfig {
    fn default() -> Self {
        Self {
            output_expr: "V(OUT)".into(),
            sens_type: SensType::Dc,
            ac_freq: 1e6,
            // A new analysis asks the engine's own default question, and
            // writes the card `rspice run` reads for it: `.sens V(OUT)`.
            filter: String::new(),
            sweep: None,
        }
    }
}

impl SensConfig {
    #[cfg(test)]
    pub fn new(output: &str) -> Self {
        Self {
            output_expr: output.to_string(),
            ..Default::default()
        }
    }

    #[cfg(test)]
    pub fn with_type(mut self, t: SensType) -> Self {
        self.sens_type = t;
        self
    }
    #[cfg(test)]
    pub fn with_ac_freq(mut self, f: f64) -> Self {
        self.ac_freq = f;
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule these settings break in `refused`: an empty output
    /// at the Output row, and what the analysis refuses of the rest, about
    /// the settings together.
    pub(crate) fn refuse_into(&self, refused: &mut Refusals) {
        if self.output_expr.trim().is_empty() {
            refused.refuse("Output", "Output expression required");
            return;
        }
        if let Err(reason) = self.engine_rules() {
            refused.refuse_whole(reason);
        }
    }

    /// What the analysis itself refuses of these settings.
    fn engine_rules(&self) -> Result<(), String> {
        let ac_mode = self.sens_type == SensType::Ac;
        crate::config::SensitivityConfig {
            output_var: self.output_expr.clone(),
            ac_mode,
            frequency: ac_mode.then_some(self.ac_freq),
            filter: self.filter.clone(),
            sweep: self.sweep,
        }
        .validate()
        .map_err(|errors| errors.join("; "))
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SensDialogState {
    pub output_expr: String,
    pub sens_type_idx: usize,
    pub ac_freq: String,
    /// The filter as typed. Canonicalized on its way to the configuration,
    /// never in the field, so a reader's own spacing survives editing.
    pub filter: String,
    /// The band's upper edge. Empty is one frequency, which is what the form
    /// wrote before it could sweep — and what the hint beside it says.
    pub ac_stop: String,
    pub ac_points: String,
    pub ac_sweep_idx: usize,
    /// Where it linearizes the circuit: its operating point, or times
    /// during one of the test's transients.
    #[serde(
        default,
        skip_serializing_if = "crate::small_signal_at::SmallSignalAt::is_operating_point"
    )]
    pub at: crate::small_signal_at::SmallSignalAt,
    #[serde(skip)]
    pub initialized: bool,
}

/// Persisted editor state. New fields serialize; retired fields only decode.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSensDialogState {
    #[serde(default)]
    output_expr: String,
    #[serde(default)]
    sens_type_idx: usize,
    #[serde(default)]
    ac_freq: String,
    /// Absent in a draft saved before the filter existed, which computed the
    /// deck's design parameters. Restored as the engine's own spelling of
    /// that set, so the row shows what the plan runs and a reader can change
    /// it. An empty filter saved deliberately is written and restores empty.
    #[serde(default = "crate::config::design_parameters_filter")]
    filter: String,
    /// Absent in a draft saved before the sweep existed, which asked for one
    /// frequency. Empty means the same thing, and is what the form writes.
    #[serde(default)]
    ac_stop: String,
    #[serde(default)]
    ac_points: String,
    #[serde(default)]
    ac_sweep_idx: usize,
    #[serde(default)]
    at: crate::small_signal_at::SmallSignalAt,
    /// Retired. These named two checkboxes over a report the engine had no
    /// way to narrow. The `filter` above is the engine's own selection and
    /// takes their place; these are accepted so earlier projects still open,
    /// and never written back.
    #[serde(default, rename = "include_params")]
    _include_params: serde::de::IgnoredAny,
    #[serde(default, rename = "include_devices")]
    _include_devices: serde::de::IgnoredAny,
}

impl<'de> serde::Deserialize<'de> for SensDialogState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let persisted = PersistedSensDialogState::deserialize(deserializer)?;
        Ok(Self {
            output_expr: persisted.output_expr,
            sens_type_idx: persisted.sens_type_idx,
            ac_freq: persisted.ac_freq,
            filter: persisted.filter,
            ac_stop: persisted.ac_stop,
            ac_points: persisted.ac_points,
            ac_sweep_idx: persisted.ac_sweep_idx,
            at: persisted.at,
            initialized: false,
        })
    }
}

impl SensDialogState {
    pub fn from_config(config: &SensConfig) -> Self {
        Self {
            output_expr: config.output_expr.clone(),
            sens_type_idx: match config.sens_type {
                SensType::Dc => 0,
                SensType::Ac => 1,
            },
            ac_freq: format_freq(config.ac_freq),
            filter: config.filter.clone(),
            ac_stop: config
                .sweep
                .map_or_else(String::new, |sweep| format_freq(sweep.stop_frequency)),
            ac_points: config
                .sweep
                .map_or_else(|| "10".to_owned(), |sweep| sweep.points.to_string()),
            ac_sweep_idx: config.sweep.map_or(0, |sweep| match sweep.variation {
                crate::config::FrequencySweep::Decade => 0,
                crate::config::FrequencySweep::Octave => 1,
                crate::config::FrequencySweep::Linear => 2,
            }),
            at: Default::default(),
            initialized: true,
        }
    }

    pub fn to_config(&self) -> Result<SensConfig, String> {
        self.read_config().map_err(first_reason)
    }

    /// Every refusal of these settings, each at the row of the form that
    /// holds it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        self.read_config().err().unwrap_or_default()
    }

    /// What these settings hold, or every refusal of them.
    fn read_config(&self) -> Result<SensConfig, Vec<FieldRefusal>> {
        let mut refused = Refusals::default();
        let sens_type = match self.sens_type_idx {
            0 => SensType::Dc,
            1 => SensType::Ac,
            _ => {
                refused.refuse("Mode", "Select a valid sensitivity mode (DC or AC)");
                SensType::Dc
            }
        };
        let freq = if sens_type == SensType::Ac {
            refused.read(
                "Start",
                crate::spice_value::parse_spice_value_checked(&self.ac_freq)
                    .map_err(|err| format!("Invalid AC frequency: {}", err)),
            )
        } else {
            // A disabled AC field has no effect on a DC solve. Keep its draft
            // text intact so switching back to AC restores the authored value.
            SensConfig::default().ac_freq
        };
        // An empty stop frequency is one point, which is what the hint beside
        // the field says and what the form wrote before it could sweep. The
        // point count and the sweep kind are only read once a band exists.
        // Disabled AC fields stay in the draft for switching back, but cannot
        // block or alter a DC request.
        let sweep = if sens_type == SensType::Ac && !self.ac_stop.trim().is_empty() {
            let stop_frequency = refused.read(
                "Stop",
                crate::spice_value::parse_spice_value_checked(&self.ac_stop)
                    .map_err(|err| format!("Invalid stop frequency: {err}")),
            );
            let points = refused.read(
                crate::field_refusal::sweep_point_label(self.ac_sweep_idx),
                self.ac_points
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| "Sweep points must be a positive whole number".to_owned()),
            );
            let variation = match self.ac_sweep_idx {
                0 => crate::config::FrequencySweep::Decade,
                1 => crate::config::FrequencySweep::Octave,
                2 => crate::config::FrequencySweep::Linear,
                _ => {
                    refused.refuse("Spacing", "Select a valid sweep kind (dec, oct or lin)");
                    crate::config::FrequencySweep::Decade
                }
            };
            Some(crate::config::SensitivitySweep {
                stop_frequency,
                points,
                variation,
            })
        } else {
            None
        };
        let config = SensConfig {
            output_expr: self.output_expr.clone(),
            sens_type,
            ac_freq: freq,
            filter: crate::config::canonical_sensitivity_filter(&self.filter),
            sweep,
        };
        config.refuse_into(&mut refused);
        refused.finish(config)
    }

    pub fn ensure_initialized(&mut self) {
        if !self.initialized {
            *self = Self::from_config(&SensConfig::default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SensConfig, SensDialogState, SensType};

    #[test]
    fn dc_sensitivity_ignores_disabled_frequency_without_changing_the_draft() {
        for text in ["", "not-a-frequency", "-1", "NaN"] {
            let mut state = SensDialogState::from_config(&SensConfig::new("I(V1)"));
            state.ac_freq = text.to_owned();
            assert_eq!(state.to_config().unwrap().sens_type, SensType::Dc);
            assert_eq!(state.ac_freq, text);
            state.sens_type_idx = 1;
            assert!(state.to_config().is_err());
        }
    }

    #[test]
    fn sensitivity_rejects_unknown_modes_and_blank_outputs() {
        let mut state = SensDialogState::from_config(&SensConfig::default());
        state.sens_type_idx = 2;
        assert!(state.to_config().unwrap_err().contains("mode"));
        state.sens_type_idx = 0;
        state.output_expr = " \t ".to_owned();
        assert!(state.to_config().unwrap_err().contains("Output expression"));
    }

    /// A draft saved before the filter existed restores as the set it
    /// computed, in the engine's own words, visible and editable in the row.
    #[test]
    fn a_sensitivity_plan_saved_before_filters_still_differentiates_its_design_parameters() {
        let legacy: SensDialogState =
            serde_json::from_str(r#"{"output_expr":"V(OUT)","sens_type_idx":0,"ac_freq":"1Meg"}"#)
                .expect("a draft written before filters existed still opens");
        assert_eq!(legacy.filter, "PARAM:*");
        assert_eq!(legacy.to_config().unwrap().filter, "PARAM:*");

        // The two retired checkbox keys are still accepted, and still ignored.
        let retired: SensDialogState = serde_json::from_str(
            r#"{"output_expr":"V(OUT)","include_params":true,"include_devices":false}"#,
        )
        .expect("a draft with the retired keys still opens");
        assert_eq!(retired.filter, "PARAM:*");
    }

    /// An empty filter saved deliberately restores empty. Absence means
    /// "saved before filters"; empty means "the engine's own default".
    #[test]
    fn an_empty_filter_survives_a_save_as_empty() {
        let mut state = SensDialogState::from_config(&SensConfig::default());
        assert_eq!(state.filter, "");
        let text = serde_json::to_string(&state).expect("a draft serializes");
        assert!(text.contains("\"filter\":\"\""), "{text}");
        let restored: SensDialogState = serde_json::from_str(&text).expect("a draft restores");
        assert_eq!(restored.filter, "");

        // And what a reader types is canonicalized on its way to the card,
        // never in the field.
        state.filter = "r1, m1:w  param:gain r1".to_owned();
        assert_eq!(state.to_config().unwrap().filter, "R1 M1:W PARAM:GAIN");
        assert_eq!(state.filter, "r1, m1:w  param:gain r1");
    }

    /// An empty Stop is one frequency; a filled one is the band, and the two
    /// rows that divide it reach the card.
    #[test]
    fn a_swept_sensitivity_card_carries_its_sweep() {
        use crate::config::FrequencySweep;
        use crate::config::SensitivityConfig;

        let mut state = SensDialogState::from_config(&SensConfig::default());
        state.sens_type_idx = 1;
        state.ac_freq = "10".to_owned();
        assert_eq!(state.to_config().unwrap().sweep, None);

        state.ac_stop = "1Meg".to_owned();
        state.ac_points = "10".to_owned();
        state.ac_sweep_idx = 1;
        let sweep = state.to_config().unwrap().sweep.expect("a band was typed");
        assert_eq!(sweep.stop_frequency, 1.0e6);
        assert_eq!(sweep.points, 10);
        assert_eq!(sweep.variation, FrequencySweep::Octave);

        // And the card the run carries states exactly that band.
        let card = SensitivityConfig {
            output_var: "V(out)".to_owned(),
            ac_mode: true,
            frequency: Some(10.0),
            filter: String::new(),
            sweep: Some(sweep),
        };
        assert_eq!(card.to_spice(), ".sens V(out) AC OCT 10 10 1000000");

        // A band that cannot be read is refused by name rather than defaulted.
        state.ac_points = "none".to_owned();
        assert!(
            state
                .to_config()
                .expect_err("a point count must be a number")
                .contains("Sweep points")
        );
        state.ac_points = "10".to_owned();
        state.ac_stop = "not-a-frequency".to_owned();
        assert!(
            state
                .to_config()
                .expect_err("a stop frequency must be a quantity")
                .contains("stop frequency")
        );
    }

    /// The draft keys a band needs survive a save, and a draft written before
    /// the band existed restores as the single frequency it asked for.
    #[test]
    fn a_sensitivity_band_survives_a_save_and_is_absent_before_it_existed() {
        let mut state = SensDialogState::from_config(&SensConfig::default());
        state.sens_type_idx = 1;
        state.ac_stop = "1Meg".to_owned();
        state.ac_points = "5".to_owned();
        state.ac_sweep_idx = 2;
        let text = serde_json::to_string(&state).expect("a draft serializes");
        let restored: SensDialogState = serde_json::from_str(&text).expect("a draft restores");
        assert_eq!(restored.ac_stop, "1Meg");
        assert_eq!(restored.ac_points, "5");
        assert_eq!(restored.ac_sweep_idx, 2);

        let legacy: SensDialogState =
            serde_json::from_str(r#"{"output_expr":"V(OUT)","sens_type_idx":1,"ac_freq":"1Meg"}"#)
                .expect("a draft written before the band existed still opens");
        assert_eq!(legacy.ac_stop, "");
        assert_eq!(legacy.to_config().unwrap().sweep, None);
    }

    /// A filter item the `.SENS` card would read as something else is
    /// refused, rather than silently changing the analysis that runs.
    #[test]
    fn a_filter_the_card_would_misread_is_refused_by_the_form() {
        for (filter, fragment) in [
            ("R1 AC", "mode keyword"),
            ("dc", "mode keyword"),
            ("PARAM:", "names no design parameter"),
            ("R1 {gain}", "cannot carry"),
            ("R1,,,M1:W", ""),
        ] {
            let mut state = SensDialogState::from_config(&SensConfig::default());
            state.filter = filter.to_owned();
            let outcome = state.to_config();
            if fragment.is_empty() {
                // Repeated separators are a typist's, not an error.
                assert_eq!(outcome.unwrap().filter, "R1 M1:W");
            } else {
                let error = outcome.expect_err("{filter} must be refused");
                assert!(error.contains(fragment), "{filter}: {error}");
            }
        }
    }

    #[test]
    fn ac_sensitivity_dialog_rejects_invalid_frequency_text() {
        let mut state = SensDialogState::from_config(
            &SensConfig::new("V(out)")
                .with_type(SensType::Ac)
                .with_ac_freq(1e6),
        );
        state.ac_freq = "not-a-frequency".to_string();

        let err = state
            .to_config()
            .expect_err("invalid AC frequency text must not silently default");
        assert!(err.contains("AC frequency"));
    }
}
