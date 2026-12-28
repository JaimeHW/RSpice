//! Periodic Transfer Function (PXF) Analysis Configuration
//!
//! Configuration for periodic transfer function analysis around a PSS operating point.
//! PXF computes the transfer function from input to output including frequency
//! conversion effects.
//!
//! # Commercial Features (Spectre-Compatible)
//!
//! - Sideband-to-sideband transfer functions
//! - Input/output node specification
//! - Frequency sweep with multiple sweep types
//!
//! # Example SPICE Output
//!
//! ```text
//! .pxf dec 10 1k 1G
//! + out=VOUT outsideband=1 input=VIN
//! ```
//!
//! `.PXF` is a card the engine's netlist parser owns
//! (`rspice-core/src/netlist/parser/periodic_cards.rs`), and the grammar below
//! is that card's grammar. Its full key set is
//! `INPUT= OUT= [INPUTSIDEBAND=1] [OUTSIDEBAND=1] [MAXSIDEBAND=5] [RELTOL=1e-3]
//! [ABSTOL=1e-12] [FROM=PSS|HB]`, and this form authors all of it:
//!
//! - `RELTOL=`/`ABSTOL=` govern this analysis's own periodic solve. The Solver
//!   options channel ([`crate::options`]) still owns the deck-wide policy, and
//!   an unauthored field here takes it; what the two fields add is the case
//!   that had no spelling at all, where one analysis needs a tighter periodic
//!   solve than the rest of the deck. A written value is the card's, an empty
//!   one is the plan's, and the card states only the former — so there is one
//!   owner of the number in either case rather than two settings to
//!   contradict each other.
//! - `FROM=` selects the carrier to linearize about, and the form authors it.
//!   The engine's three positions are the whole vocabulary — the preceding
//!   periodic solve of either family, the preceding `.PSS`, the preceding
//!   `.HB` — because the card names a family and not an instance.
//!
//! The output probe is spelled `out=` because the engine spells it that way,
//! so the whole periodic family reads one way.

use crate::config::FrequencySweep;
use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use crate::periodic_carrier::PeriodicCarrier;

use crate::options::format_freq;
use crate::spice_value::parse_spice_value_checked;
// The two tolerance wells whose emptiness means "the plan's policy" are read
// the `.PAC` form's way rather than restated here: the two cards carry the
// identical pair at the identical defaults, and a second reading of "empty" is
// how the two would come to disagree about what a blank field asked for.
use crate::pac_draft::{optional_tolerance, optional_tolerance_text};

// =============================================================================
// PXF Sweep Type
// =============================================================================

// =============================================================================
// PXF Configuration
// =============================================================================

/// Periodic transfer function (PXF) analysis configuration
#[derive(Debug, Clone)]
pub struct PxfConfig {
    /// Start frequency (Hz)
    pub start_freq: f64,
    /// Stop frequency (Hz)
    pub stop_freq: f64,
    /// Number of points
    pub num_points: u32,
    /// Sweep type
    pub sweep_type: FrequencySweep,
    /// Output node name
    pub output_node: String,
    /// Output reference node
    pub output_ref: String,
    /// Output sideband index
    pub output_sideband: i32,
    /// Input source name
    pub input_source: String,
    /// Input sideband index.
    ///
    /// A PXF measures a transfer between a *pair* of sidebands (H(m -> n) and
    /// H(n -> m) are different mixer paths, not one number read two ways), and
    /// this is the input half, so a mixer's down-conversion path H(0 -> n) is
    /// authored here as its up-conversion path is.
    pub input_sideband: i32,
    /// Maximum sideband index
    pub max_sideband: i32,
    /// Relative tolerance for the periodic solve, or `None` for plan policy.
    pub reltol: Option<f64>,
    /// Absolute tolerance for small-signal currents, or `None` for plan policy.
    pub abstol: Option<f64>,
    /// Which periodic solve this transfer is measured around; `FROM=`.
    pub carrier: PeriodicCarrier,
}

impl Default for PxfConfig {
    fn default() -> Self {
        Self {
            start_freq: 1e3,
            stop_freq: 1e9,
            num_points: 10,
            sweep_type: FrequencySweep::Decade,
            output_node: "VOUT".to_string(),
            output_ref: String::new(),
            output_sideband: 1,
            input_source: "VIN".to_string(),
            // `PxfCard::DEFAULT_INPUT_SIDEBAND`, and the value the manual-deck
            // reader has applied to a line that omits the key since it became
            // authorable, so a form that has never been touched writes the
            // analysis it always ran.
            input_sideband: 1,
            max_sideband: 5,
            reltol: None,
            abstol: None,
            carrier: PeriodicCarrier::Preceding,
        }
    }
}

impl PxfConfig {
    /// Generate SPICE directive
    pub fn to_spice(&self) -> String {
        let mut cmd = format!(
            ".pxf {} {} {} {}",
            self.sweep_type.runner_keyword(),
            self.num_points,
            format_freq(self.start_freq),
            format_freq(self.stop_freq)
        );

        if !self.output_node.is_empty() {
            if self.output_ref.is_empty() {
                cmd.push_str(&format!(" out={}", self.output_node));
            } else {
                cmd.push_str(&format!(" out=V({},{})", self.output_node, self.output_ref));
            }
        }

        cmd.push_str(&format!(" outsideband={}", self.output_sideband));

        if !self.input_source.is_empty() {
            cmd.push_str(&format!(" input={}", self.input_source));
        }

        // Beside the source it belongs to, so the line names each end of the
        // transfer with the sideband it is measured at.
        cmd.push_str(&format!(" inputsideband={}", self.input_sideband));

        cmd.push_str(&format!(" maxsideband={}", self.max_sideband));

        // Only an authored tolerance is written; an empty field is the plan's
        // policy, which the reader takes from the deck's own `.options`.
        if let Some(reltol) = self.reltol {
            cmd.push_str(&format!(" reltol={reltol:e}"));
        }
        if let Some(abstol) = self.abstol {
            cmd.push_str(&format!(" abstol={abstol:e}"));
        }

        // The absent key is the "preceding periodic solve" position, so an
        // untouched form writes the card it always wrote.
        if let Some(carrier) = self.carrier.spice_name() {
            cmd.push_str(&format!(" from={carrier}"));
        }

        cmd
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
        if self.start_freq <= 0.0 {
            refused.refuse("Start", "Start frequency must be positive");
        }
        if self.stop_freq <= 0.0 {
            refused.refuse("Stop", "Stop frequency must be positive");
        }
        if refused.reads(&["Start", "Stop"]) && self.start_freq >= self.stop_freq {
            refused.refuse("Stop", "Start frequency must be less than stop frequency");
        }
        if self.num_points == 0 {
            refused.refuse(
                self.sweep_type.point_label(),
                "Number of points must be at least 1",
            );
        }
        if self.output_node.is_empty() {
            refused.refuse("Output", "Output node must be specified");
        }
        if self.input_source.is_empty() {
            refused.refuse("Input source", "Input source must be specified");
        }
        if self.max_sideband < 0 {
            refused.refuse("Max sideband", "Maximum sideband must be non-negative");
        }
        // The card refuses a conversion depth it then measures outside of, and
        // so does the manual-deck reader. Without this the form could write a
        // line the engine will not read: a transfer between two sidebands the
        // solve it asked for does not contain.
        for (field, label, sideband) in [
            ("In sideband", "Input", self.input_sideband),
            ("Out sideband", "Output", self.output_sideband),
        ] {
            if refused.reads(&["Max sideband"]) && sideband.saturating_abs() > self.max_sideband {
                refused.refuse(
                    field,
                    format!(
                        "{label} sideband {sideband} lies outside the maximum sideband {}",
                        self.max_sideband
                    ),
                );
            }
        }
        for (field, label, tolerance) in [
            ("Relative tolerance", "Relative", self.reltol),
            ("Absolute tolerance", "Absolute", self.abstol),
        ] {
            if let Some(tolerance) = tolerance
                && (!tolerance.is_finite() || tolerance <= 0.0)
            {
                refused.refuse(
                    field,
                    format!("{label} tolerance must be finite and positive"),
                );
            }
        }
        // The carrier is not validated here: it is a *dependency*, and the
        // plan owns it. `AnalysisDraft::prerequisite_roles` turns this
        // position into the prerequisite family this request requires, and
        // `dependency_configuration_issue` asks whether the bound carrier can
        // answer the measurement — which is the question a form field cannot
        // ask, because the answer depends on the instance it is bound to.
    }
}

// =============================================================================
// Dialog State
// =============================================================================

/// Dialog state with string buffers
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PxfDialogState {
    pub start_freq: String,
    pub stop_freq: String,
    pub num_points: String,
    pub sweep_type_idx: usize,
    pub output_node: String,
    pub output_ref: String,
    pub output_sideband: String,
    pub input_source: String,
    /// Absent in every project saved before the input side of the transfer was
    /// authorable, and absent means `1` — the value those projects ran at,
    /// pinned in the run-configuration builder and defaulted by both readers.
    /// Reopening one must not silently move it to sideband zero.
    #[serde(default = "default_input_sideband_text")]
    pub input_sideband: String,
    pub max_sideband: String,
    /// Relative tolerance buffer; empty defers to the plan's policy.
    #[serde(default)]
    pub reltol: String,
    /// Absolute tolerance buffer; empty defers to the plan's policy.
    #[serde(default)]
    pub abstol: String,
    /// Carrier chooser position, into [`PeriodicCarrier::ALL`]. Absent means
    /// position zero, the preceding periodic solve, which is what every
    /// project saved before the row existed both wrote and ran.
    #[serde(default)]
    pub carrier_idx: usize,
    #[serde(skip)]
    pub initialized: bool,
}

fn default_input_sideband_text() -> String {
    PxfConfig::default().input_sideband.to_string()
}

impl PxfDialogState {
    /// Initialize from config
    pub fn from_config(config: &PxfConfig) -> Self {
        Self {
            start_freq: format_freq(config.start_freq),
            stop_freq: format_freq(config.stop_freq),
            num_points: config.num_points.to_string(),
            sweep_type_idx: match config.sweep_type {
                FrequencySweep::Decade => 0,
                FrequencySweep::Octave => 1,
                FrequencySweep::Linear => 2,
            },
            output_node: config.output_node.clone(),
            output_ref: config.output_ref.clone(),
            output_sideband: config.output_sideband.to_string(),
            input_source: config.input_source.clone(),
            input_sideband: config.input_sideband.to_string(),
            max_sideband: config.max_sideband.to_string(),
            reltol: optional_tolerance_text(config.reltol),
            abstol: optional_tolerance_text(config.abstol),
            carrier_idx: config.carrier.index(),
            initialized: true,
        }
    }

    /// Convert to config
    pub fn to_config(&self) -> Result<PxfConfig, String> {
        self.read_config().map_err(first_reason)
    }

    /// Every refusal of these settings, each at the row of the form that
    /// holds it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        self.read_config().err().unwrap_or_default()
    }

    /// What these settings hold, or every refusal of them.
    fn read_config(&self) -> Result<PxfConfig, Vec<FieldRefusal>> {
        let mut refused = Refusals::default();
        let start = refused.read(
            "Start",
            parse_spice_value_checked(&self.start_freq)
                .map_err(|e| format!("Invalid start frequency: {}", e)),
        );
        let stop = refused.read(
            "Stop",
            parse_spice_value_checked(&self.stop_freq)
                .map_err(|e| format!("Invalid stop frequency: {}", e)),
        );
        let points: u32 = refused.read(
            crate::field_refusal::sweep_point_label(self.sweep_type_idx),
            self.num_points
                .parse()
                .map_err(|_| "Invalid point count".to_owned()),
        );
        let out_sb: i32 = refused.read(
            "Out sideband",
            self.output_sideband
                .parse()
                .map_err(|_| "Invalid output sideband".to_owned()),
        );
        let in_sb: i32 = refused.read(
            "In sideband",
            self.input_sideband
                .parse()
                .map_err(|_| "Invalid input sideband".to_owned()),
        );
        let max_sb: i32 = refused.read(
            "Max sideband",
            self.max_sideband
                .parse()
                .map_err(|_| "Invalid max sideband".to_owned()),
        );

        let sweep_type = match self.sweep_type_idx {
            0 => FrequencySweep::Decade,
            1 => FrequencySweep::Octave,
            _ => FrequencySweep::Linear,
        };

        let config = PxfConfig {
            start_freq: start,
            stop_freq: stop,
            num_points: points,
            sweep_type,
            output_node: self.output_node.clone(),
            output_ref: self.output_ref.clone(),
            output_sideband: out_sb,
            input_source: self.input_source.clone(),
            input_sideband: in_sb,
            max_sideband: max_sb,
            reltol: refused.read(
                "Relative tolerance",
                optional_tolerance(&self.reltol, "relative tolerance"),
            ),
            abstol: refused.read(
                "Absolute tolerance",
                optional_tolerance(&self.abstol, "absolute tolerance"),
            ),
            carrier: PeriodicCarrier::at(self.carrier_idx),
        };

        config.refuse_into(&mut refused);
        refused.finish(config)
    }

    /// Ensure initialized
    pub fn ensure_initialized(&mut self) {
        if !self.initialized {
            *self = Self::from_config(&PxfConfig::default());
        }
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact card, in the engine's spelling, with no carrier named.
    ///
    /// Pinned as a string as well as through the parse ratchet, because the
    /// keyword order is what a reader of a generated deck sees and the two
    /// sideband ends have to stay beside the probe each belongs to.
    #[test]
    fn the_card_names_its_carrier_only_when_one_is_named() {
        assert_eq!(
            PxfConfig::default().to_spice(),
            ".pxf dec 10 1k 1G out=VOUT outsideband=1 input=VIN inputsideband=1 maxsideband=5"
        );
        assert_eq!(
            PxfConfig {
                carrier: PeriodicCarrier::Pss,
                ..PxfConfig::default()
            }
            .to_spice(),
            ".pxf dec 10 1k 1G out=VOUT outsideband=1 input=VIN inputsideband=1 maxsideband=5 \
             from=pss"
        );
    }

    /// Every carrier the engine's card accepts is a carrier this form accepts;
    /// which family it requires is the plan's declared prerequisite role.
    #[test]
    fn every_carrier_the_engine_accepts_is_a_carrier_this_form_accepts() {
        for carrier in PeriodicCarrier::ALL {
            PxfConfig {
                carrier: *carrier,
                ..PxfConfig::default()
            }
            .validate()
            .unwrap_or_else(|error| panic!("{carrier:?} is a carrier the engine has: {error}"));
        }
    }

    /// A draft saved before the carrier row existed opens as the analysis it
    /// ran.
    #[test]
    fn a_draft_saved_before_the_carrier_selector_restores_as_preceding() {
        let mut document = serde_json::to_value(PxfDialogState::from_config(&PxfConfig::default()))
            .expect("the draft serializes");
        document
            .as_object_mut()
            .expect("the draft is an object")
            .remove("carrier_idx")
            .expect("the key this test removes must exist");
        let restored: PxfDialogState =
            serde_json::from_value(document).expect("a draft written before the carrier row loads");
        assert_eq!(restored.carrier_idx, 0);
        assert_eq!(
            restored
                .to_config()
                .expect("the restored draft is runnable")
                .carrier,
            PeriodicCarrier::Preceding
        );
    }
}
