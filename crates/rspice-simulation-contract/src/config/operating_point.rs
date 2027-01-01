//! Operating-point execution settings, retained evidence bindings, and validation.

use crate::field_refusal::Refusals;
use serde::{Deserialize, Serialize};

pub use rspice_results::operating_point::OpPreviousState;
use rspice_vocabulary::product::{ContentDigest, ModelSections};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpTemperatureMode {
    /// The temperature of each run-set point, or the plan's reference
    /// temperature when the run set steps none.
    #[default]
    RunSet,
    /// [`Self::NOMINAL_CELSIUS`].
    Nominal,
    /// The temperature the analysis states.
    Fixed,
}

impl OpTemperatureMode {
    pub const ALL: [Self; 3] = [Self::RunSet, Self::Nominal, Self::Fixed];

    /// The temperature [`Self::Nominal`] solves at, in degrees Celsius,
    /// whatever the test's own is.
    pub const NOMINAL_CELSIUS: f64 = 27.0;

    /// Whether the solve takes its temperature from the run set.
    pub const fn follows_run_set(self) -> bool {
        matches!(self, Self::RunSet)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpInitialGuess {
    #[default]
    Automatic,
    PreviousConverged,
    UserNodeVoltages,
    ZeroState,
    /// Use a retained solution as a fresh solve's guess after matching its MNA names.
    PreviousCompatible,
}

impl OpInitialGuess {
    pub const fn uses_previous_state(self) -> bool {
        matches!(self, Self::PreviousConverged | Self::PreviousCompatible)
    }

    pub const ALL: [Self; 5] = [
        Self::Automatic,
        Self::PreviousConverged,
        Self::UserNodeVoltages,
        Self::ZeroState,
        Self::PreviousCompatible,
    ];
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::PreviousConverged => "Previous converged solution",
            Self::UserNodeVoltages => "User node voltages",
            Self::ZeroState => "Zero state",
            Self::PreviousCompatible => "Previous solution, compatible circuit",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpNodeInitialization {
    #[default]
    UseIcAndNodeset,
    IgnoreIcAndNodeset,
    ForceIcValues,
    ValidateOnly,
}

impl OpNodeInitialization {
    pub const ALL: [Self; 4] = [
        Self::UseIcAndNodeset,
        Self::IgnoreIcAndNodeset,
        Self::ForceIcValues,
        Self::ValidateOnly,
    ];
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::UseIcAndNodeset => "Use IC / nodeset",
            Self::IgnoreIcAndNodeset => "Ignore IC and nodeset",
            Self::ForceIcValues => "Force .ic values",
            Self::ValidateOnly => "Validate initialization only",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpHomotopy {
    #[default]
    Adaptive,
    SourceStepping,
    GminStepping,
    PseudoTransient,
    None,
}

impl OpHomotopy {
    pub const ALL: [Self; 5] = [
        Self::Adaptive,
        Self::SourceStepping,
        Self::GminStepping,
        Self::PseudoTransient,
        Self::None,
    ];

    /// Whether this choice assigns the continuation aids itself.
    ///
    /// [`Self::Adaptive`] states no opinion, so whatever the deck's
    /// `.OPTIONS` and the accuracy tier resolved to is what the solve uses.
    /// Every other choice is an instruction, and it is applied *after* both,
    /// which is what makes it an owner: an authored `GMINSTEPPING` under any
    /// of them would be read from the deck and then overwritten.
    #[must_use]
    pub const fn owns_continuation_aids(self) -> bool {
        !matches!(self, Self::Adaptive)
    }

    /// Assign the continuation aids this choice owns, on top of an already
    /// resolved configuration.
    ///
    /// One writer, two readers: `engine_bridge::dc` builds the operating
    /// point's engine from the configuration this leaves behind, and the
    /// advanced-options panel reports the same fields as that analysis's
    /// effective values. A second copy of this match at either site is how
    /// the panel would come to state a flag the solve does not use.
    pub fn apply(self, config: &mut rspice_core::SimulationConfig) {
        use rspice_core::config::NonlinearContinuationMode;

        let convergence = &mut config.convergence_config;
        let (source, gmin, pseudo, continuation) = match self {
            Self::Adaptive => return,
            Self::SourceStepping => (
                true,
                false,
                false,
                Some(NonlinearContinuationMode::SimultaneousSourceStep),
            ),
            Self::GminStepping => (false, true, false, None),
            Self::PseudoTransient => (false, false, true, None),
            Self::None => (false, false, false, None),
        };
        convergence.source_stepping = source;
        convergence.gmin_stepping = gmin;
        convergence.pseudo_transient = pseudo;
        // No choice offered here is arc-length continuation, so every one of
        // them turns it off rather than leaving a fourth aid running that the
        // reader did not select.
        convergence.arc_length = false;
        convergence.nonlinear_continuation = continuation;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpAnnotation {
    #[default]
    VoltagesAndCurrents,
    VoltagesOnly,
    VoltagesAndDeviceOp,
    None,
}

impl OpAnnotation {
    pub const ALL: [Self; 4] = [
        Self::VoltagesAndCurrents,
        Self::VoltagesOnly,
        Self::VoltagesAndDeviceOp,
        Self::None,
    ];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpDeviceDetail {
    #[default]
    SelectedAndViolations,
    AllDevices,
    ViolationsOnly,
    None,
}

impl OpDeviceDetail {
    pub const ALL: [Self; 4] = [
        Self::SelectedAndViolations,
        Self::AllDevices,
        Self::ViolationsOnly,
        Self::None,
    ];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpSaveDevice {
    #[default]
    Enabled,
    Disabled,
    FinalPointOnly,
}

impl OpSaveDevice {
    pub const ALL: [Self; 3] = [Self::Enabled, Self::Disabled, Self::FinalPointOnly];
}

/// The solver-effort tier, shared with every other analysis that offers one.
///
/// See [`crate::accuracy`] for the contract a tier name carries.
pub type OpAccuracy = crate::accuracy::AnalysisAccuracy;

/// Position of this OP inside its bound run-point sequence. A standalone OP
/// has one point at index zero, which is also its final point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpRunPointContext {
    pub index: usize,
    pub count: usize,
    /// The model sections this dispatched point reads in place of the
    /// test's own choice: none where no row sets a file's sections.
    #[serde(default, skip_serializing_if = "ModelSections::is_chosen")]
    pub sections: ModelSections,
    /// Exact supply voltage and reference voltage used to scale independent
    /// DC supplies for this point. These are either both present or both
    /// absent.
    #[serde(default)]
    pub supply_voltage: Option<f64>,
    #[serde(default)]
    pub nominal_supply_voltage: Option<f64>,
    /// Exact independent voltage-source instances forming the supply domain.
    #[serde(default)]
    pub supply_source_names: Vec<String>,
}

impl Default for OpRunPointContext {
    fn default() -> Self {
        Self {
            index: 0,
            count: 1,
            sections: ModelSections::chosen(),
            supply_voltage: None,
            nominal_supply_voltage: None,
            supply_source_names: Vec::new(),
        }
    }
}

impl OpRunPointContext {
    #[must_use]
    pub const fn is_final(&self) -> bool {
        self.count > 0 && self.index + 1 == self.count
    }
}

/// Exact execution and retention policy for a single operating-point task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpConfig {
    pub temperature_mode: OpTemperatureMode,
    /// Resolved temperature carried into the immutable task, in Celsius.
    pub temperature_celsius: f64,
    pub initial_guess: OpInitialGuess,
    pub node_initialization: OpNodeInitialization,
    pub homotopy: OpHomotopy,
    pub annotation: OpAnnotation,
    pub device_detail: OpDeviceDetail,
    pub save_device_op: OpSaveDevice,
    pub accuracy: OpAccuracy,
    /// Stable netlist instance names captured from the schematic selection
    /// when the immutable task is prepared.
    #[serde(default)]
    pub selected_devices: Vec<String>,
    /// Complete prior state selected from retained history when the authored
    /// initial-guess policy requests it.
    #[serde(default)]
    pub previous_state: Option<OpPreviousState>,
    /// Canonical device identities supplied by retained SOA evidence.
    #[serde(default)]
    pub violation_devices: Vec<String>,
    /// Executable-source identity of the retained SOA evidence supplying
    /// `violation_devices`. Present exactly when that list is non-empty.
    #[serde(default)]
    pub violation_source_content_digest: Option<ContentDigest>,
    /// Exact run-point position used by final-point-only retention.
    #[serde(default)]
    pub run_point: OpRunPointContext,
    /// The bias file the solve starts from and the one it saves to.
    #[serde(default, skip_serializing_if = "OpBiasFiles::is_empty")]
    pub bias_files: OpBiasFiles,
}

/// The bias files an operating point starts from and saves its solved point
/// to, as LTspice's `.LOADBIAS` and `.SAVEBIAS` name them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpBiasFiles {
    /// The file whose node voltages the solve starts from, as node sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<Box<OpBiasFile>>,
    /// The file the solved point is written to once the run keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save: Option<Box<OpBiasFile>>,
}

/// One bias file: the name the form gives, and what preparation found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpBiasFile {
    /// The file as the form names it, from the root sheet's folder.
    pub name: String,
    /// The file preparation resolved the name to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What preparation read from a file the solve starts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl OpBiasFile {
    /// The file `name` names, nothing resolved yet; `None` for a blank name.
    pub fn named(name: &str) -> Option<Box<Self>> {
        let name = name.trim();
        (!name.is_empty()).then(|| {
            Box::new(Self {
                name: name.to_owned(),
                path: None,
                text: None,
            })
        })
    }

    /// The name as a deck card writes it: quoted when it holds a space.
    fn card_name(&self) -> String {
        if self.name.chars().any(char::is_whitespace) {
            format!("\"{}\"", self.name)
        } else {
            self.name.clone()
        }
    }
}

impl OpBiasFiles {
    pub const fn is_empty(&self) -> bool {
        self.load.is_none() && self.save.is_none()
    }

    /// The cards the files are written as under the analysis's `.op`.
    pub fn cards(&self) -> Vec<String> {
        let mut cards = Vec::new();
        if let Some(load) = &self.load {
            cards.push(format!(".loadbias {}", load.card_name()));
        }
        if let Some(save) = &self.save {
            cards.push(format!(".savebias {}", save.card_name()));
        }
        cards
    }

    /// Keep each bias file's problem in `refused`, at the row that names it.
    fn refuse_into(&self, refused: &mut Refusals) {
        for (file, field, row) in [
            (&self.load, "start from", "Start from bias file"),
            (&self.save, "save to", "Save bias to file"),
        ] {
            if let Some(file) = file
                && (file.name.trim().is_empty() || file.name.contains(['\n', '\r', '"']))
            {
                refused.refuse(
                    row,
                    format!("Name the bias file to {field} on one line, without quotes"),
                );
            }
        }
    }
}

impl Default for OpConfig {
    fn default() -> Self {
        Self {
            temperature_mode: OpTemperatureMode::RunSet,
            temperature_celsius: 27.0,
            initial_guess: OpInitialGuess::Automatic,
            node_initialization: OpNodeInitialization::UseIcAndNodeset,
            homotopy: OpHomotopy::Adaptive,
            annotation: OpAnnotation::VoltagesAndCurrents,
            device_detail: OpDeviceDetail::SelectedAndViolations,
            save_device_op: OpSaveDevice::Enabled,
            accuracy: OpAccuracy::Balanced,
            selected_devices: Vec::new(),
            previous_state: None,
            violation_devices: Vec::new(),
            violation_source_content_digest: None,
            run_point: OpRunPointContext::default(),
            bias_files: OpBiasFiles::default(),
        }
    }
}

impl OpConfig {
    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule the configuration breaks in `refused`, each at the
    /// row of the operating-point form that holds it where one does.
    pub fn refuse_into(&self, refused: &mut Refusals) {
        self.bias_files.refuse_into(refused);
        if !self.temperature_celsius.is_finite() || self.temperature_celsius <= -273.15 {
            refused.refuse(
                "Fixed temperature",
                "Operating-point temperature must be finite and above absolute zero",
            );
        }
        if self.selected_devices.iter().any(|name| {
            name.is_empty() || name.trim() != name || name.chars().any(char::is_whitespace)
        }) {
            refused
                .refuse_whole("Name each selected operating-point device as the netlist names it");
        }
        if self
            .selected_devices
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            refused.refuse_whole("Select each operating-point device once");
        }
        if self.violation_devices.is_empty() != self.violation_source_content_digest.is_none() {
            refused.refuse_whole(
                "The operating point's SOA devices must name the netlist they were found in",
            );
        }
        if self.violation_devices.iter().any(|name| {
            name.is_empty() || name.trim() != name || name.chars().any(char::is_whitespace)
        }) || self
            .violation_devices
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            refused
                .refuse_whole("Name each operating-point SOA device once, as the netlist names it");
        }
        if let Some(previous) = &self.previous_state
            && let Err(reason) = previous.validate()
        {
            refused.refuse_whole(reason);
        }
        if self.run_point.count == 0 || self.run_point.index >= self.run_point.count {
            refused.refuse_whole(
                "Operating-point run-point position is outside its retained sequence",
            );
        }
        match (
            self.run_point.supply_voltage,
            self.run_point.nominal_supply_voltage,
        ) {
            (None, None) => {}
            (Some(supply), Some(nominal))
                if supply.is_finite() && supply > 0.0 && nominal.is_finite() && nominal > 0.0 => {}
            _ => {
                refused.refuse_whole(
                    "Operating-point PVT supply and nominal voltages must be paired positive finite values",
                );
            }
        }
        let startup_compatible = match self.initial_guess {
            OpInitialGuess::Automatic => true,
            OpInitialGuess::PreviousConverged
            | OpInitialGuess::PreviousCompatible
            | OpInitialGuess::ZeroState => matches!(
                self.node_initialization,
                OpNodeInitialization::IgnoreIcAndNodeset | OpNodeInitialization::ValidateOnly
            ),
            OpInitialGuess::UserNodeVoltages => matches!(
                self.node_initialization,
                OpNodeInitialization::UseIcAndNodeset | OpNodeInitialization::ForceIcValues
            ),
        };
        if !startup_compatible {
            refused.refuse(
                "Node initialization",
                format!(
                    "Operating-point initial guess '{}' is incompatible with node initialization '{}'",
                    self.initial_guess.display_name(),
                    self.node_initialization.display_name()
                ),
            );
        }
    }

    /// Validate contextual bindings after immutable task preparation.
    pub fn validate_for_execution(&self) -> Result<(), String> {
        self.validate()?;
        if self.initial_guess.uses_previous_state() && self.previous_state.is_none() {
            return Err(
                "Previous-solution startup requires a retained OP state; none is available".into(),
            );
        }
        if self.device_detail == OpDeviceDetail::ViolationsOnly
            && (self.violation_devices.is_empty() || self.violation_source_content_digest.is_none())
        {
            return Err("Violations-only device detail requires retained SOA warning or violation evidence; none is available".into());
        }
        Ok(())
    }

    pub fn to_spice(&self) -> String {
        ".op".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contextual_choices_fail_closed_until_real_evidence_is_bound() {
        let mut config = OpConfig {
            initial_guess: OpInitialGuess::PreviousConverged,
            node_initialization: OpNodeInitialization::IgnoreIcAndNodeset,
            ..OpConfig::default()
        };
        assert!(
            config
                .validate_for_execution()
                .unwrap_err()
                .contains("requires a retained OP state")
        );
        config.previous_state = Some(OpPreviousState {
            source_content_digest: ContentDigest::from_bytes([1; 32]),
            producer_snapshot_digest: ContentDigest::from_bytes([2; 32]),
            producer_result_digest: ContentDigest::from_bytes([3; 32]),
            node_names: vec!["out".to_owned()],
            branch_names: vec!["V1".to_owned()],
            solution: vec![0.5, -0.5e-3],
        });
        config
            .validate_for_execution()
            .expect("complete prior state enables the policy");

        config.initial_guess = OpInitialGuess::Automatic;
        config.device_detail = OpDeviceDetail::ViolationsOnly;
        assert!(
            config
                .validate_for_execution()
                .unwrap_err()
                .contains("SOA warning or violation evidence")
        );
        config.violation_devices = vec!["M1".to_owned()];
        config.violation_source_content_digest = Some(ContentDigest::from_bytes([1; 32]));
        config
            .validate_for_execution()
            .expect("retained SOA identities enable violations-only detail");
    }

    #[test]
    fn final_point_only_has_exact_single_and_multi_point_semantics() {
        let standalone = OpRunPointContext::default();
        assert!(standalone.is_final());
        assert!(
            !OpRunPointContext {
                index: 0,
                count: 2,
                ..OpRunPointContext::default()
            }
            .is_final()
        );
        assert!(
            OpRunPointContext {
                index: 1,
                count: 2,
                ..OpRunPointContext::default()
            }
            .is_final()
        );
    }

    #[test]
    fn startup_policy_matrix_rejects_every_semantically_conflicting_pair() {
        for initial_guess in OpInitialGuess::ALL {
            for node_initialization in OpNodeInitialization::ALL {
                let mut config = OpConfig {
                    initial_guess,
                    node_initialization,
                    ..OpConfig::default()
                };
                if initial_guess.uses_previous_state() {
                    config.previous_state = Some(OpPreviousState {
                        source_content_digest: ContentDigest::from_bytes([1; 32]),
                        producer_snapshot_digest: ContentDigest::from_bytes([2; 32]),
                        producer_result_digest: ContentDigest::from_bytes([3; 32]),
                        node_names: vec!["out".to_owned()],
                        branch_names: Vec::new(),
                        solution: vec![0.5],
                    });
                }
                let expected_valid = match initial_guess {
                    OpInitialGuess::Automatic => true,
                    OpInitialGuess::PreviousConverged
                    | OpInitialGuess::PreviousCompatible
                    | OpInitialGuess::ZeroState => matches!(
                        node_initialization,
                        OpNodeInitialization::IgnoreIcAndNodeset
                            | OpNodeInitialization::ValidateOnly
                    ),
                    OpInitialGuess::UserNodeVoltages => matches!(
                        node_initialization,
                        OpNodeInitialization::UseIcAndNodeset | OpNodeInitialization::ForceIcValues
                    ),
                };
                assert_eq!(
                    config.validate_for_execution().is_ok(),
                    expected_valid,
                    "{} + {}",
                    initial_guess.display_name(),
                    node_initialization.display_name()
                );
            }
        }
    }
}
