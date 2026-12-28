//! The setup a run ran, kept with the run.
//!
//! Everything that decided what the run computed: its test's analyses and
//! their settings, variables, corners and sweeps, options, model bindings,
//! outputs and specifications, written out whole as the test's own stored
//! form writes them; the values its variables took, as its deck gave them to
//! the engine; which design it ran, by the digest of its content rather
//! than a copy of it; each stimulus its sources read, by name and by the
//! fingerprint of what it drove; and each model file, model and Verilog-A
//! source it read, by the digest of what that held. A run's setup is written as the run starts and never
//! changes after, tasks run again in it included, so the run can always say
//! what it ran and give it back to its test.
//!
//! The test's form is held here as data only: the layer that owns tests reads
//! it, and this one never needs to know what a test is made of.

use std::sync::Arc;

use rspice_vocabulary::product::{ContentDigest, SimulationPlanId};

/// A variable the run's deck set, and the number it came to.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunVariable {
    pub name: String,
    pub value: f64,
}

/// A source the run drove with a stimulus, and the stimulus as it read it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStimulus {
    /// The source's path in the design: `/VIN` on the testbench, `/XDUT/V1`
    /// inside an instance.
    pub source: String,
    /// The stimulus's name when the run read it.
    pub stimulus: String,
    /// The stimulus's id.
    pub id: uuid::Uuid,
    /// The fingerprint of what the stimulus drove when the run read it.
    pub fingerprint: ContentDigest,
    /// Whether the test chose the stimulus for the source, rather than the
    /// drawing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
}

/// Where a run read models from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSourceKind {
    /// A model file its test reads, with every file that one includes.
    ModelFile,
    /// A model written in the project, which the run's circuit uses.
    ProjectModel,
    /// A device of the RSpice library, as the project keeps its text.
    LibraryDevice,
    /// A Verilog-A source of the project, which the run's circuit uses.
    VerilogA,
}

/// A model file, model, library device or Verilog-A source a run read, and
/// what it held as the run read it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSource {
    pub kind: RunSourceKind,
    /// Its name: the file's, the model's, the device's or the module's.
    pub name: String,
    /// The id of a project model's source or of a Verilog-A source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<uuid::Uuid>,
    pub digest: ContentDigest,
}

/// The setup a run ran.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSetup {
    /// The test that ran.
    pub test: SimulationPlanId,
    /// The design it ran, by the digest of its content with every stimulus
    /// and table file it read folded in. `None` where the design could not be read whole as
    /// the run started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<ContentDigest>,
    /// Each source the run drove with a stimulus, testbench first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stimuli: Vec<RunStimulus>,
    /// Each source of models the run read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<RunSource>,
    /// Each variable the deck set at its top level and the number it came
    /// to, in the order the deck set them. A variable that came to no number
    /// is left out: the run refused to start with one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<RunVariable>,
    /// The test as its own stored form writes it. Shared, so a copy of the
    /// run shares it rather than copying it.
    pub setup: Arc<serde_json::Value>,
}

impl RunSetup {
    /// This setup, of a run that read its models from `sources`.
    #[must_use]
    pub fn reading(self, sources: Vec<RunSource>) -> Self {
        Self { sources, ..self }
    }

    /// The number the variable `name` came to in the run, matched without
    /// regard to case as the deck matches names.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<f64> {
        self.variables
            .iter()
            .find(|variable| variable.name.eq_ignore_ascii_case(name))
            .map(|variable| variable.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_reads_back_as_it_was_written() {
        let setup = RunSetup {
            test: SimulationPlanId::new(),
            design: Some(ContentDigest::from_bytes([7; 32])),
            variables: vec![
                RunVariable {
                    name: "rload".into(),
                    value: 2_000.000_000_000_1,
                },
                RunVariable {
                    name: "cfilt".into(),
                    value: 1.234_567_890_123e-12,
                },
            ],
            stimuli: vec![RunStimulus {
                source: "/VIN".into(),
                stimulus: "vin_chirp".into(),
                id: uuid::Uuid::from_u128(7),
                fingerprint: ContentDigest::from_bytes([3; 32]),
                chosen: true,
            }],
            sources: vec![RunSource {
                kind: RunSourceKind::VerilogA,
                name: "amp".into(),
                id: Some(uuid::Uuid::from_u128(9)),
                digest: ContentDigest::from_bytes([5; 32]),
            }],
            setup: Arc::new(
                serde_json::json!({ "name": "ota_tran", "options": { "reltol": "1e-4" } }),
            ),
        };
        let json = serde_json::to_string(&setup).unwrap();
        let read: RunSetup = serde_json::from_str(&json).unwrap();
        assert_eq!(read, setup);
        assert_eq!(
            read.variable("RLOAD").map(f64::to_bits),
            Some(2_000.000_000_000_1_f64.to_bits())
        );
        assert_eq!(read.variable("missing"), None);
    }

    #[test]
    fn a_field_the_setup_does_not_have_is_refused() {
        let json = format!(
            r#"{{"test":"{}","setup":{{}},"extra":1}}"#,
            SimulationPlanId::new()
        );
        assert!(serde_json::from_str::<RunSetup>(&json).is_err());
    }
}
