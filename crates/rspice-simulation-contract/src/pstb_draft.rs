//! Periodic Stability (PSTB) Analysis Configuration
//!
//! Configuration for periodic stability analysis around a PSS operating point.
//! PSTB uses Floquet analysis to determine the stability of periodic circuits
//! such as oscillators and switched-capacitor filters.
//!
//! Every field here reaches `PstbRunConfig`.
//! The margins themselves are always extracted — they are the result of the
//! analysis, not a choice about it — so what remains configurable is the
//! numerical contract the Floquet decomposition is judged under.
//!
//! # Example SPICE Output
//!
//! ```text
//! .pstb probe=LPROBE maxharm=10
//! + stabilitythreshold=1.000001 detectsubharmonics=yes
//! ```

use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use crate::options::parse_si_value;
use crate::stb_draft::{StbProbeReference, deleted_loop_probe_error};
use serde::{Deserialize, Deserializer};

// =============================================================================
// PSTB Configuration
// =============================================================================

/// Periodic stability (PSTB) analysis configuration
#[derive(Debug, Clone)]
pub struct PstbConfig {
    /// Probe instance name (loop break)
    pub probe: String,
    /// Whether `probe` names a loop probe placed on the schematic or a name
    /// typed by hand. Shared with STB, which designates the same element.
    pub probe_reference: StbProbeReference,
    /// Maximum harmonics for analysis
    pub max_harmonics: u32,
    /// Magnitude above which a Floquet multiplier is called unstable. Slightly
    /// above unity so a marginally stable mode is not reported as a failure
    /// on rounding alone.
    pub stability_threshold: f64,
    /// Report period-doubling and other subharmonic modes.
    pub detect_subharmonics: bool,
}

impl Default for PstbConfig {
    fn default() -> Self {
        Self {
            probe: "LPROBE".to_string(),
            // A fresh draft has not been shown a drawing yet, so it cannot
            // claim to refer to anything placed on one.
            probe_reference: StbProbeReference::Entered,
            max_harmonics: 10,
            stability_threshold: 1.0 + 1e-6,
            detect_subharmonics: true,
        }
    }
}

impl PstbConfig {
    /// Generate SPICE directive.
    ///
    /// Every field this struct holds is written, at the value it holds, on
    /// every line. The engine's `.PSTB` card defaults each of these keys
    /// (`PstbCard::DEFAULT_*`), so a key this writer omitted would not be
    /// absent from the run but present at the card's constant: an operator who
    /// moved the stability threshold would get a line the engine ran at the
    /// default, and nothing anywhere would report the difference. A card states
    /// what it runs.
    pub fn to_spice(&self) -> String {
        format!(
            ".pstb probe={} maxharm={} stabilitythreshold={} detectsubharmonics={}",
            self.probe,
            self.max_harmonics,
            // The same spelling the dialog shows in its own box, so the line
            // and the form say one thing rather than two.
            format_tolerance(self.stability_threshold),
            format_switch(self.detect_subharmonics),
        )
    }

    /// Refuse a configuration that still refers to a loop probe the drawing
    /// no longer holds. The same check STB makes, from the same owner.
    pub fn deleted_probe_error(&self, placed: &[String]) -> Option<String> {
        deleted_loop_probe_error(&self.probe, self.probe_reference, placed)
    }

    /// Validate configuration
    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule these settings break in `refused`, each at the
    /// row of the form that holds it where one does.
    pub(crate) fn refuse_into(&self, refused: &mut Refusals) {
        if self.probe.is_empty() {
            refused.refuse("Probe", "This analysis has no probe.");
        }
        if self.max_harmonics == 0 {
            refused.refuse("Harmonics", "Maximum harmonics must be at least 1");
        }
        // The engine's bound, not a looser one of the editor's own. The
        // physical boundary is |lambda| = 1: the parser refuses
        // `STABILITYTHRESHOLD` below one where it is written, and both the
        // engine entry and the in-studio runner refuse such a configuration
        // outright. The line carries the key, so a form that admitted 0.5 would
        // write a deck the engine cannot read.
        if !self.stability_threshold.is_finite() || self.stability_threshold < 1.0 {
            refused.refuse(
                "Unstable above",
                "Stability threshold must be a finite magnitude of at least one".to_string(),
            );
        }
    }
}

// =============================================================================
// Dialog State
// =============================================================================

/// Dialog state with string buffers
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PstbDialogState {
    pub probe: String,
    /// Where `probe` came from — chosen from the drawing, or typed.
    pub probe_reference: StbProbeReference,
    pub max_harmonics: String,
    pub stability_threshold: String,
    pub detect_subharmonics: bool,
    #[serde(skip)]
    pub initialized: bool,
}

/// Persisted editor state. New fields serialize; retired fields only decode.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedPstbDialogState {
    #[serde(default)]
    probe: String,
    /// Absent in every project saved before the picker existed, and absent
    /// means `Entered` — free text is what those projects authored.
    #[serde(default)]
    probe_reference: StbProbeReference,
    #[serde(default)]
    max_harmonics: String,
    /// Retired. The spectrum is always published whole, and a count only
    /// ever trimmed the Studio's plots. Accepted so earlier projects and
    /// sessions still open; never written back.
    #[serde(default, rename = "num_multipliers")]
    _num_multipliers: serde::de::IgnoredAny,
    #[serde(default)]
    stability_threshold: Option<String>,
    #[serde(default)]
    detect_subharmonics: Option<bool>,
    /// Retired. The Floquet solve is a direct Schur decomposition whose
    /// residual bound is derived from the matrix order, so there is no
    /// tolerance for this to set. Accepted so earlier projects and sessions
    /// still open; never written back.
    #[serde(default, rename = "eigenvalue_tolerance")]
    _eigenvalue_tolerance: serde::de::IgnoredAny,
    /// Retired. Floquet extraction always yields both margins and there is no
    /// schematic annotation channel for PSTB, so none of these three selected
    /// anything. Accepted so earlier projects still open; never written back.
    #[serde(default, rename = "annotate")]
    _annotate: serde::de::IgnoredAny,
    #[serde(default, rename = "phase_margin")]
    _phase_margin: serde::de::IgnoredAny,
    #[serde(default, rename = "gain_margin")]
    _gain_margin: serde::de::IgnoredAny,
}

impl<'de> Deserialize<'de> for PstbDialogState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let persisted = PersistedPstbDialogState::deserialize(deserializer)?;
        let defaults = PstbConfig::default();
        Ok(Self {
            probe: persisted.probe,
            probe_reference: persisted.probe_reference,
            max_harmonics: persisted.max_harmonics,
            stability_threshold: persisted
                .stability_threshold
                .unwrap_or_else(|| format_tolerance(defaults.stability_threshold)),
            detect_subharmonics: persisted
                .detect_subharmonics
                .unwrap_or(defaults.detect_subharmonics),
            initialized: false,
        })
    }
}

impl PstbDialogState {
    /// Initialize from config
    pub fn from_config(config: &PstbConfig) -> Self {
        Self {
            probe: config.probe.clone(),
            probe_reference: config.probe_reference,
            max_harmonics: config.max_harmonics.to_string(),
            stability_threshold: format_tolerance(config.stability_threshold),
            detect_subharmonics: config.detect_subharmonics,
            initialized: true,
        }
    }

    /// Convert to config
    pub fn to_config(&self) -> Result<PstbConfig, String> {
        self.read_config().map_err(first_reason)
    }

    /// Every refusal of these settings, each at the row of the form that
    /// holds it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        self.read_config().err().unwrap_or_default()
    }

    /// What these settings hold, or every refusal of them.
    fn read_config(&self) -> Result<PstbConfig, Vec<FieldRefusal>> {
        let mut refused = Refusals::default();
        let max_harm: u32 = refused.read(
            "Harmonics",
            self.max_harmonics
                .parse()
                .map_err(|_| "Invalid harmonics".to_owned()),
        );
        let stability_threshold = refused.read(
            "Unstable above",
            parse_si_value(&self.stability_threshold)
                .map_err(|e| format!("Invalid stability threshold: {e}")),
        );

        let config = PstbConfig {
            probe: self.probe.clone(),
            probe_reference: self.probe_reference,
            max_harmonics: max_harm,
            stability_threshold,
            detect_subharmonics: self.detect_subharmonics,
        };
        config.refuse_into(&mut refused);
        refused.finish(config)
    }

    /// Ensure initialized
    pub fn ensure_initialized(&mut self) {
        if !self.initialized {
            *self = Self::from_config(&PstbConfig::default());
        }
    }
}

/// The `yes`/`no` spelling `.PSS` already writes for `autonomous=`, and one of
/// the four the engine's `card_bool` and the manual-deck reader both read back.
fn format_switch(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

/// Round-trippable spelling for the stability threshold, which sits close
/// enough to unity that a plain `{}` can print a long decimal tail.
fn format_tolerance(value: f64) -> String {
    let rendered = format!("{value}");
    if rendered.len() > 12 {
        format!("{value:e}")
    } else {
        rendered
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_contracts_round_trip_through_the_editor() {
        let config = PstbConfig {
            stability_threshold: 1.05,
            detect_subharmonics: false,
            ..PstbConfig::default()
        };

        let restored = PstbDialogState::from_config(&config)
            .to_config()
            .expect("editor state converts back");

        assert!((restored.stability_threshold - 1.05).abs() < 1e-15);
        assert!(!restored.detect_subharmonics);
    }

    /// Every control the form holds appears on the line it writes.
    ///
    /// Asserted as a key set rather than one expected string: the point is not
    /// the order of the keys, it is that none of them can go missing, and a
    /// string assertion written against what the emitter emits passes whatever
    /// it leaves out.
    #[test]
    fn the_directive_states_every_control_the_form_holds() {
        let config = PstbConfig {
            probe: "LP1".to_owned(),
            max_harmonics: 7,
            stability_threshold: 1.25,
            detect_subharmonics: false,
            ..PstbConfig::default()
        };

        let directive = config.to_spice();

        for expected in [
            "probe=LP1",
            "maxharm=7",
            "stabilitythreshold=1.25",
            "detectsubharmonics=no",
        ] {
            assert!(
                directive.contains(expected),
                "`{expected}` is missing from `{directive}`"
            );
        }
    }

    /// A threshold below unity is refused by the form, as the card, the engine
    /// entry and the in-studio runner all refuse it.
    #[test]
    fn a_stability_threshold_below_the_unit_circle_is_refused_by_the_form() {
        let error = PstbConfig {
            stability_threshold: 0.5,
            ..PstbConfig::default()
        }
        .validate()
        .expect_err("|lambda| = 1 is the boundary; a threshold under it is not a contract");
        assert!(
            error.contains("at least one"),
            "unexpected refusal: {error}"
        );

        // Unity itself is admissible: it is the boundary, not a value beyond
        // it, and the engine's own bound is `>= 1.0`.
        assert!(
            PstbConfig {
                stability_threshold: 1.0,
                ..PstbConfig::default()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn retired_margin_flags_decode_to_the_default_contract() {
        let persisted = r#"{
            "probe": "LP",
            "max_harmonics": "8",
            "num_multipliers": "6",
            "annotate": true,
            "phase_margin": true,
            "gain_margin": false
        }"#;

        let state: PstbDialogState = serde_json::from_str(persisted).expect("legacy state decodes");

        assert!(state.detect_subharmonics);
        let config = {
            let mut state = state.clone();
            state.initialized = true;
            state.to_config().expect("legacy state converts")
        };
        assert!((config.stability_threshold - (1.0 + 1e-6)).abs() < 1e-15);

        let encoded = serde_json::to_value(&state).expect("state encodes");
        for retired in ["annotate", "phase_margin", "gain_margin"] {
            assert!(encoded.get(retired).is_none(), "{retired}");
        }
    }
}
