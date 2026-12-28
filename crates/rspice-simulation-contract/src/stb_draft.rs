//! Stability (STB) Analysis Configuration
//!
//! Configuration for loop stability analysis (.stb).
//!
//! Every field here changes what the engine does. The margins themselves —
//! gain margin, phase margin, crossover frequency — are not configuration:
//! the analysis always extracts them and reports them as measurements, so a
//! control that claimed to enable them would only be able to lie.

use crate::config::FrequencySweep;
use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use crate::options::format_freq;
use crate::spice_value::parse_spice_value_checked;
use serde::{Deserialize, Deserializer, Serialize};

/// Where a loop-probe name came from.
///
/// The distinction is not cosmetic. A name chosen from the drawing is a
/// reference to an object that can be deleted, and a run that still refers to
/// a deleted probe has to say so by name. A name typed by hand refers to
/// whatever the deck happens to contain, which this application cannot check
/// and must not pretend to.
///
/// Shared by STB and PSTB rather than spelled twice: they designate the same
/// element, drawn once, and two enums would let the two forms disagree about
/// what a stale reference is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StbProbeReference {
    /// A loop probe placed on the schematic, referred to by its designator.
    Placed,
    /// A name entered by hand, for decks whose probe this design does not draw.
    #[default]
    Entered,
}

/// Which loop a differential loop probe measures: its two halves driven in
/// opposite phase (the differential loop) or in phase (the common-mode loop).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StbLoop {
    #[default]
    Differential,
    CommonMode,
}

impl StbLoop {
    pub const ALL: [Self; 2] = [Self::Differential, Self::CommonMode];

    /// The `.STB` card's `LOOP=` value.
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Differential => "dm",
            Self::CommonMode => "cm",
        }
    }

    /// The form's name for the loop.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Differential => "Differential",
            Self::CommonMode => "Common mode",
        }
    }
}

/// The second probe of a differential loop and the loop the pair measures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StbProbePair {
    /// The 0 V source in the other half of the loop.
    pub second: String,
    pub loop_mode: StbLoop,
}

/// The two 0 V sources a differential loop probe writes, by the element name
/// the probe is written as: the first half's, then the second's.
#[must_use]
pub fn differential_probe_halves(written: &str) -> [String; 2] {
    let written = written.trim();
    [format!("{written}_P"), format!("{written}_N")]
}

/// Refuse a probe reference that names a loop probe the drawing no longer
/// holds.
///
/// Only a placed reference can be checked. A name entered by hand is a claim
/// about the deck, not about this design, and the engine is the only thing
/// entitled to reject it — refusing it here would block the manual-deck
/// workflows the entered form exists to serve.
///
/// One function for both loop-stability analyses. The refusal is what the
/// picker's contract is worth: it is the half that turns a reference into
/// something better than free text, and a second copy of it would eventually
/// name a different remedy for the same missing element.
#[must_use]
pub fn deleted_loop_probe_error(
    probe: &str,
    reference: StbProbeReference,
    placed: &[String],
) -> Option<String> {
    if reference != StbProbeReference::Placed {
        return None;
    }
    let probe = probe.trim();
    if placed
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(probe))
    {
        return None;
    }
    // The two cases need different remedies: with no probe drawn at all the
    // engineer has to place one, whereas with probes drawn the name is simply
    // stale and can be re-pointed.
    Some(if placed.is_empty() {
        format!(
            "loop probe '{probe}' is no longer on the schematic, and no loop probe is \
             placed; draw one in series with the feedback path and select it, or enter \
             a 0 V source name by hand"
        )
    } else {
        format!(
            "loop probe '{probe}' is no longer on the schematic; select one of {}, or \
             enter a 0 V source name by hand",
            placed.join(", ")
        )
    })
}

/// Stability analysis configuration
#[derive(Debug, Clone)]
pub struct StbConfig {
    /// Probe source element name
    pub probe_source: String,
    /// Whether `probe_source` names a placed loop probe or was typed in.
    pub probe_reference: StbProbeReference,
    /// Start frequency (Hz)
    pub start_freq: f64,
    /// Stop frequency (Hz)
    pub stop_freq: f64,
    /// Points per decade or octave; total points for a linear sweep
    pub num_points: u32,
    /// Sweep shape
    pub sweep_type: FrequencySweep,
    /// Retain the Nyquist contour alongside the Bode data
    pub compute_nyquist: bool,
    /// The loop a differential probe measures; `None` is a one-probe loop.
    /// With it, `probe_source` names the differential probe, whose two
    /// halves [`differential_probe_halves`] spells.
    pub pair: Option<StbLoop>,
}

impl Default for StbConfig {
    fn default() -> Self {
        Self {
            // A fresh draft has not been shown a drawing yet, so it cannot
            // claim to refer to anything placed on one.
            probe_reference: StbProbeReference::Entered,
            probe_source: "LSTB".into(),
            start_freq: 1.0,
            stop_freq: 1e9,
            num_points: 10,
            sweep_type: FrequencySweep::Decade,
            compute_nyquist: true,
            pair: None,
        }
    }
}

impl StbConfig {
    /// The `.STB` directive, in the token order the netlist parser accepts:
    /// variation, points, start, stop, then the probe.
    pub fn to_spice(&self) -> String {
        let probe = match self.pair {
            None => format!("probe={}", self.probe_source),
            Some(loop_mode) => {
                let [first, second] = differential_probe_halves(&self.probe_source);
                format!("probe={first} probe2={second} loop={}", loop_mode.keyword())
            }
        };
        format!(
            ".stb {} {} {} {} {probe} NYQUIST={}",
            self.sweep_type.runner_keyword(),
            self.num_points,
            self.start_freq,
            self.stop_freq,
            if self.compute_nyquist { "yes" } else { "no" }
        )
    }

    /// The same directive measuring the loop around the steady state of the
    /// `.HB` before it rather than at the operating point.
    pub fn to_spice_around_harmonic_balance(&self) -> String {
        format!("{} FROM=HB", self.to_spice())
    }

    /// The same measurement around the steady state of the `.PSS` before it:
    /// the `.PSTB` card, which reads `.STB`'s sweep and probes.
    pub fn to_spice_around_periodic_steady_state(&self) -> String {
        self.to_spice().replacen(".stb ", ".pstb ", 1)
    }

    /// The probe the engine breaks the loop at, and for a differential
    /// probe its second half and the loop the pair measures.
    pub fn probes(&self) -> (String, Option<StbProbePair>) {
        match self.pair {
            None => (self.probe_source.clone(), None),
            Some(loop_mode) => {
                let [first, second] = differential_probe_halves(&self.probe_source);
                (first, Some(StbProbePair { second, loop_mode }))
            }
        }
    }

    /// Refuse a configuration that still refers to a loop probe the drawing
    /// no longer holds. See [`deleted_loop_probe_error`], which PSTB shares.
    pub fn deleted_probe_error(&self, placed: &[String]) -> Option<String> {
        deleted_loop_probe_error(&self.probe_source, self.probe_reference, placed)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule these settings break in `refused`, each at the
    /// row of the form that holds it where one does.
    pub(crate) fn refuse_into(&self, refused: &mut Refusals) {
        if self.probe_source.is_empty() {
            refused.refuse("Probe", "This analysis has no probe.");
        }
        if !self.start_freq.is_finite() || self.start_freq <= 0.0 {
            refused.refuse("Start", "Start frequency must be finite and positive");
        }
        if !self.stop_freq.is_finite() || self.stop_freq <= 0.0 {
            refused.refuse("Stop", "Stop frequency must be finite and positive");
        }
        if refused.reads(&["Start", "Stop"]) && self.start_freq > self.stop_freq {
            refused.refuse("Stop", "Start must not exceed stop");
        }
        if self.num_points == 0 {
            refused.refuse(
                self.sweep_type.point_label(),
                "Point count must be at least 1",
            );
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StbDialogState {
    pub probe_source: String,
    pub probe_reference: StbProbeReference,
    pub start_freq: String,
    pub stop_freq: String,
    pub num_points: String,
    pub sweep_type_idx: usize,
    pub compute_nyquist: bool,
    /// The loop a chosen differential probe measures; `None` for one probe.
    pub pair: Option<StbLoop>,
    #[serde(skip)]
    pub initialized: bool,
}

/// Persisted editor state. New fields serialize; retired fields only decode.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedStbDialogState {
    #[serde(default)]
    probe_source: String,
    /// Absent in projects written before the probe could refer to a placed
    /// object. Those name whatever they name by hand, which is what the
    /// default says.
    #[serde(default)]
    probe_reference: StbProbeReference,
    #[serde(default)]
    start_freq: String,
    #[serde(default)]
    stop_freq: String,
    /// Point count.
    #[serde(default)]
    num_points: String,
    #[serde(default)]
    sweep_type_idx: usize,
    #[serde(default = "default_true")]
    compute_nyquist: bool,
    #[serde(default)]
    pair: Option<StbLoop>,
    /// Retired. The analysis always extracts every margin, so these three
    /// never selected anything; they are accepted so projects written by an
    /// earlier build still open, and are never written back.
    #[serde(default, rename = "gain_margin")]
    _gain_margin: serde::de::IgnoredAny,
    #[serde(default, rename = "phase_margin")]
    _phase_margin: serde::de::IgnoredAny,
    #[serde(default, rename = "crossover_freq")]
    _crossover_freq: serde::de::IgnoredAny,
}

fn default_true() -> bool {
    true
}

impl<'de> Deserialize<'de> for StbDialogState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let persisted = PersistedStbDialogState::deserialize(deserializer)?;
        Ok(Self {
            probe_source: persisted.probe_source,
            probe_reference: persisted.probe_reference,
            start_freq: persisted.start_freq,
            stop_freq: persisted.stop_freq,
            num_points: persisted.num_points,
            sweep_type_idx: persisted.sweep_type_idx,
            compute_nyquist: persisted.compute_nyquist,
            pair: persisted.pair,
            initialized: false,
        })
    }
}

impl StbDialogState {
    pub fn from_config(config: &StbConfig) -> Self {
        Self {
            probe_source: config.probe_source.clone(),
            probe_reference: config.probe_reference,
            start_freq: format_freq(config.start_freq),
            stop_freq: format_freq(config.stop_freq),
            num_points: config.num_points.to_string(),
            sweep_type_idx: sweep_selection_index(config.sweep_type),
            compute_nyquist: config.compute_nyquist,
            pair: config.pair,
            initialized: true,
        }
    }

    pub fn to_config(&self) -> Result<StbConfig, String> {
        self.read_config().map_err(first_reason)
    }

    /// Every refusal of these settings, each at the row of the form that
    /// holds it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        self.read_config().err().unwrap_or_default()
    }

    /// What these settings hold, or every refusal of them.
    fn read_config(&self) -> Result<StbConfig, Vec<FieldRefusal>> {
        let mut refused = Refusals::default();
        let start = refused.read(
            "Start",
            parse_spice_value_checked(&self.start_freq).map_err(|e| format!("Bad start: {}", e)),
        );
        let stop = refused.read(
            "Stop",
            parse_spice_value_checked(&self.stop_freq).map_err(|e| format!("Bad stop: {}", e)),
        );
        let points: u32 = refused.read(
            crate::field_refusal::sweep_point_label(self.sweep_type_idx),
            self.num_points
                .parse()
                .map_err(|_| "Invalid points".to_owned()),
        );
        let config = StbConfig {
            probe_source: self.probe_source.clone(),
            probe_reference: self.probe_reference,
            start_freq: start,
            stop_freq: stop,
            num_points: points,
            sweep_type: sweep_from_index(self.sweep_type_idx),
            compute_nyquist: self.compute_nyquist,
            pair: self.pair,
        };
        config.refuse_into(&mut refused);
        refused.finish(config)
    }

    pub fn ensure_initialized(&mut self) {
        if !self.initialized {
            *self = Self::from_config(&StbConfig::default());
        }
    }
}

fn sweep_from_index(index: usize) -> FrequencySweep {
    match index {
        0 => FrequencySweep::Decade,
        1 => FrequencySweep::Octave,
        _ => FrequencySweep::Linear,
    }
}

fn sweep_selection_index(sweep: FrequencySweep) -> usize {
    match sweep {
        FrequencySweep::Decade => 0,
        FrequencySweep::Octave => 1,
        FrequencySweep::Linear => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directive_orders_tokens_the_way_the_parser_reads_them() {
        let config = StbConfig::default();

        assert_eq!(
            config.to_spice(),
            ".stb dec 10 1 1000000000 probe=LSTB NYQUIST=yes"
        );
    }

    /// Around a harmonic-balance steady state the card is `.STB`'s own,
    /// with the carrier its parser reads, `FROM=HB`, last.
    #[test]
    fn the_harmonic_balance_directive_is_the_stb_card_from_hb() {
        let config = StbConfig::default();

        assert_eq!(
            config.to_spice_around_harmonic_balance(),
            ".stb dec 10 1 1000000000 probe=LSTB NYQUIST=yes FROM=HB"
        );
    }

    /// Around a periodic steady state the card is `.PSTB`, with `.STB`'s
    /// sweep and probe.
    #[test]
    fn the_periodic_directive_is_the_pstb_card() {
        let config = StbConfig::default();

        assert_eq!(
            config.to_spice_around_periodic_steady_state(),
            ".pstb dec 10 1 1000000000 probe=LSTB NYQUIST=yes"
        );
    }

    #[test]
    fn linear_sweep_reaches_the_directive() {
        let config = StbConfig {
            sweep_type: FrequencySweep::Linear,
            num_points: 200,
            ..StbConfig::default()
        };

        assert!(config.to_spice().starts_with(".stb lin 200 "));
    }

    /// A reference to a probe that is no longer drawn must be refused by the
    /// name it still holds, and must say what to do instead.
    #[test]
    fn a_deleted_placed_probe_is_refused_by_name() {
        let config = StbConfig {
            probe_source: "VLOOP1".into(),
            probe_reference: StbProbeReference::Placed,
            ..StbConfig::default()
        };

        let error = config
            .deleted_probe_error(&["VLOOP2".to_owned()])
            .expect("a probe that is not placed is refused");

        assert!(error.contains("VLOOP1"), "{error}");
        // The remedy has to name what can be chosen instead, or the engineer
        // is told the run is wrong without being told what is available.
        assert!(error.contains("VLOOP2"), "{error}");
    }

    /// With nothing drawn the remedy is different: there is no probe to
    /// re-point at, so the instruction is to draw one.
    #[test]
    fn a_reference_with_no_probe_placed_says_to_draw_one() {
        let config = StbConfig {
            probe_source: "VLOOP1".into(),
            probe_reference: StbProbeReference::Placed,
            ..StbConfig::default()
        };

        let error = config
            .deleted_probe_error(&[])
            .expect("a reference with nothing placed is refused");

        assert!(error.contains("VLOOP1"), "{error}");
        assert!(error.contains("no loop probe is placed"), "{error}");
    }

    #[test]
    fn a_placed_probe_that_is_still_drawn_is_accepted() {
        let config = StbConfig {
            probe_source: "vloop1".into(),
            probe_reference: StbProbeReference::Placed,
            ..StbConfig::default()
        };

        // SPICE element names are case-insensitive, and so is the engine's own
        // probe lookup; the reference must match the same way.
        assert_eq!(config.deleted_probe_error(&["VLOOP1".to_owned()]), None);
    }

    /// An entered name is a claim about the deck, which this application
    /// cannot check. Refusing it here would break the manual-deck workflows
    /// the entered form exists to serve.
    #[test]
    fn an_entered_name_is_never_refused_for_not_being_on_the_schematic() {
        let config = StbConfig {
            probe_source: "VPRB".into(),
            probe_reference: StbProbeReference::Entered,
            ..StbConfig::default()
        };

        assert_eq!(config.deleted_probe_error(&[]), None);
    }

    #[test]
    fn a_project_written_before_placed_probes_opens_as_entered() {
        let persisted = r#"{
            "probe_source": "VPRB",
            "start_freq": "1",
            "stop_freq": "1G",
            "num_points": "10"
        }"#;

        let state: StbDialogState = serde_json::from_str(persisted).expect("legacy state decodes");

        assert_eq!(state.probe_reference, StbProbeReference::Entered);
        assert_eq!(
            state.pair, None,
            "a project from before pairs measures one probe"
        );
    }

    /// A differential probe is broken at both of its halves, and the card
    /// names the loop the pair measures.
    #[test]
    fn a_differential_probe_names_both_halves_and_its_loop() {
        let config = StbConfig {
            probe_source: "VDLOOP1".into(),
            pair: Some(StbLoop::CommonMode),
            ..StbConfig::default()
        };
        assert_eq!(
            config.to_spice(),
            ".stb dec 10 1 1000000000 probe=VDLOOP1_P probe2=VDLOOP1_N loop=cm NYQUIST=yes"
        );
        assert_eq!(
            config.probes(),
            (
                "VDLOOP1_P".to_owned(),
                Some(StbProbePair {
                    second: "VDLOOP1_N".to_owned(),
                    loop_mode: StbLoop::CommonMode,
                })
            )
        );
        let state = StbDialogState::from_config(&config);
        let json = serde_json::to_string(&state).expect("state encodes");
        let reopened: StbDialogState = serde_json::from_str(&json).expect("state decodes");
        assert_eq!(reopened.pair, Some(StbLoop::CommonMode));
    }
}
