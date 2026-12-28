//! Retained operating-point values, policy evidence, and identity-bound MNA state.
//!
//! The solver may seed a later run from this record only after validating its
//! source and result digests and its complete, finite MNA ordering.

#[cfg(feature = "engine-evidence")]
pub mod report;

use serde::{Deserialize, Serialize};

use rspice_vocabulary::product::ContentDigest;

/// Operating point data for a single node or device terminal
#[derive(Debug, Clone, PartialEq)]
pub struct OperatingPointValue {
    /// Node or terminal name (e.g., "V(out)", "I(R1)")
    pub name: String,
    /// Value in base units (volts, amps, etc.)
    pub value: f64,
    /// Unit string for display (e.g., "V", "A", "W")
    pub unit: String,
}

/// The power of a circuit's parts at an operating point, in watts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerBalance {
    /// What the parts that turn power into heat take in together.
    pub dissipated: f64,
    /// The one of them that takes in most, and how much.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub largest: Option<(String, f64)>,
    /// What the sources deliver together, less what any of them takes in.
    pub delivered: f64,
    /// How many parts are in neither sum, because their power cannot be
    /// worked out.
    #[serde(default)]
    pub uncounted: usize,
}

impl PowerBalance {
    /// Why the record cannot be an operating point's, if it cannot.
    pub fn validate(&self) -> Result<(), String> {
        let largest = self.largest.as_ref().map(|(_, power)| *power);
        if [Some(self.dissipated), Some(self.delivered), largest]
            .into_iter()
            .flatten()
            .any(|power| !power.is_finite())
        {
            return Err("the power of the parts is not finite".to_owned());
        }
        let named = |name: &str| !name.trim().is_empty() && !name.chars().any(char::is_control);
        if self.largest.as_ref().is_some_and(|(name, _)| !named(name)) {
            return Err("the part that dissipates most has no valid name".to_owned());
        }
        Ok(())
    }
}

/// DC operating point results - node voltages and branch currents
#[derive(Debug, Clone, Default)]
pub struct DcOpResult {
    /// Node voltages
    pub node_voltages: Vec<OperatingPointValue>,
    /// Branch currents
    pub branch_currents: Vec<OperatingPointValue>,
    /// Power dissipation by device
    pub power_dissipation: Vec<OperatingPointValue>,
    /// The power of every part, summed; `None` where the run states none.
    pub power: Option<PowerBalance>,
}

macro_rules! op_evidence_enum {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }
    };
    ($name:ident { default $first:ident, $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { #[default] $first, $($variant),+ }
    };
}

op_evidence_enum!(OperatingPointTemperatureEvidence {
    RunSet,
    Nominal,
    Fixed
});
/// Identity of the accepted OP used only as the initial guess for this solve.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatingPointPreviousStateEvidence {
    pub source_content_digest: ContentDigest,
    pub producer_snapshot_digest: ContentDigest,
    pub producer_result_digest: ContentDigest,
}

op_evidence_enum!(OperatingPointInitialGuessEvidence {
    Automatic,
    PreviousConverged,
    UserNodeVoltages,
    ZeroState,
    PreviousCompatible
});
op_evidence_enum!(OperatingPointNodeInitializationEvidence {
    UseIcAndNodeset,
    IgnoreIcAndNodeset,
    ForceIcValues,
    ValidateOnly
});
op_evidence_enum!(OperatingPointHomotopyEvidence {
    Adaptive,
    SourceStepping,
    GminStepping,
    PseudoTransient,
    None
});
op_evidence_enum!(OperatingPointAnnotationEvidence {
    VoltagesAndCurrents,
    VoltagesOnly,
    VoltagesAndDeviceOp,
    None
});
op_evidence_enum!(OperatingPointDeviceDetailEvidence {
    SelectedAndViolations,
    AllDevices,
    ViolationsOnly,
    None
});
op_evidence_enum!(OperatingPointSaveDeviceEvidence {
    Enabled,
    Disabled,
    FinalPointOnly
});
op_evidence_enum!(OperatingPointAccuracyEvidence {
    Fast,
    Balanced,
    Accurate,
    Robust
});

/// Complete, identity-bound MNA state retained by an earlier accepted OP.
/// Node order excludes ground and is followed by branch order in `solution`,
/// exactly matching the core engine's MNA vector contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpPreviousState {
    pub source_content_digest: ContentDigest,
    pub producer_snapshot_digest: ContentDigest,
    pub producer_result_digest: ContentDigest,
    pub node_names: Vec<String>,
    pub branch_names: Vec<String>,
    pub solution: Vec<f64>,
}

impl OpPreviousState {
    pub fn validate(&self) -> Result<(), String> {
        let valid_identity = |name: &str| {
            !name.is_empty() && name.trim() == name && !name.chars().any(char::is_whitespace)
        };
        if self.node_names.iter().any(|name| !valid_identity(name))
            || self.branch_names.iter().any(|name| !valid_identity(name))
            || self
                .node_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case("0"))
        {
            return Err(
                "Previous operating-point MNA ordering contains an invalid identity".into(),
            );
        }
        let unique = |names: &[String]| {
            let mut identities = std::collections::HashSet::with_capacity(names.len());
            names
                .iter()
                .all(|name| identities.insert(name.to_ascii_lowercase()))
        };
        if !unique(&self.node_names) || !unique(&self.branch_names) {
            return Err(
                "Previous operating-point MNA ordering contains duplicate identities".into(),
            );
        }
        if self
            .node_names
            .len()
            .saturating_add(self.branch_names.len())
            != self.solution.len()
            || self.solution.is_empty()
            || self.solution.iter().any(|value| !value.is_finite())
        {
            return Err("Previous operating-point MNA state is incomplete or non-finite".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_state_rejects_case_insensitive_duplicate_mna_identities() {
        let previous = OpPreviousState {
            source_content_digest: ContentDigest::from_bytes([1; 32]),
            producer_snapshot_digest: ContentDigest::from_bytes([2; 32]),
            producer_result_digest: ContentDigest::from_bytes([3; 32]),
            node_names: vec!["out".to_owned(), "OUT".to_owned()],
            branch_names: vec!["V1".to_owned()],
            solution: vec![0.5, 0.5, -0.5e-3],
        };
        assert!(previous.validate().unwrap_err().contains("duplicate"));
    }
}
