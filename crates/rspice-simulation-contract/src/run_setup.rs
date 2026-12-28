//! A test's setup as its run keeps it, and the test it gives back.
//!
//! A run keeps the setup of the test it ran ([`rspice_results::run_setup`]);
//! this is the test's side of that copy: which parts of a test are written,
//! how they read back, and the numbers the variables its deck stated came
//! to, resolved by the engine's own evaluator.

use std::sync::Arc;

use rspice_results::run_facts::RunSetting;
use rspice_results::run_setup::{RunSetup, RunStimulus, RunVariable};
use rspice_vocabulary::product::{ContentDigest, SimulationPlanId};
use serde::{Deserialize, Serialize};

use crate::design_variable::DesignVariable;
use crate::design_variable_quantity::DesignVariableQuantity;
use crate::design_variable_resolution::resolve_design_variables;
use crate::plan_catalog::SimulationPlanImportDocument;
use crate::plan_payload::{SimulationPlanPayload, SimulationPlanPayloadRecord};
use crate::setup_document::SimulationSetupDocument;
use rspice_vocabulary::product::DesignVariableId;

/// Everything of a test that decides what its run computes: its analyses,
/// reference point, corners and sweeps, model bindings, design
/// configuration, saving, options and safe-operating-area limits, with its
/// variables, outputs and specifications beside them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestSetup {
    pub document: SimulationPlanImportDocument,
    #[serde(default)]
    pub payload: SimulationPlanPayload,
    /// The project's shared variables the test reads: those it does not
    /// set itself, as they were set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_variables: Vec<DesignVariable>,
}

impl TestSetup {
    /// The test `test`'s setup as `setup` and `payloads` hold it now, the
    /// open test or one the list keeps, with the shared variables it reads.
    /// A test that owns no payload has an empty one, as its pages show it.
    pub fn of(
        setup: &SimulationSetupDocument,
        payloads: &[SimulationPlanPayloadRecord],
        test: SimulationPlanId,
    ) -> Result<Self, String> {
        let document = setup.export_plan(test).map_err(|error| error.to_string())?;
        let payload = payloads
            .iter()
            .find(|record| record.plan_id == test)
            .map(|record| record.payload.clone())
            .unwrap_or_default();
        let shared_variables = setup
            .variables_of(&payload.design_variables)
            .into_variables()
            .into_iter()
            .filter(|variable| {
                !payload
                    .design_variables
                    .iter()
                    .any(|own| own.name.eq_ignore_ascii_case(&variable.name))
            })
            .collect();
        Ok(Self {
            document,
            payload,
            shared_variables,
        })
    }

    /// The test's variables as its run reads them: the shared variables it
    /// reads, then its own.
    #[must_use]
    pub fn variables(&self) -> Vec<DesignVariable> {
        crate::effective_variables::EffectiveDesignVariables::of(
            &self.shared_variables,
            &self.payload.design_variables,
        )
        .into_variables()
    }

    /// The test this setup is a setup of.
    #[must_use]
    pub const fn test(&self) -> SimulationPlanId {
        self.document.source_plan_id
    }

    /// What the test's pages hold to read as this setup under the project's
    /// shared variables `shared` as they are now: its own pages, and as its
    /// own each shared variable it read that the project no longer shares
    /// with the same value. Restoring never changes what other tests read.
    #[must_use]
    pub fn payload_under(&self, shared: &[DesignVariable]) -> SimulationPlanPayload {
        let mut payload = self.payload.clone();
        for variable in &self.shared_variables {
            let same = shared.iter().any(|held| {
                held.name.eq_ignore_ascii_case(&variable.name)
                    && held.expression == variable.expression
            });
            let set = payload
                .design_variables
                .iter()
                .any(|own| own.name.eq_ignore_ascii_case(&variable.name));
            if !same && !set {
                payload.design_variables.push(DesignVariable {
                    id: DesignVariableId::new(),
                    revision: Default::default(),
                    ..variable.clone()
                });
            }
        }
        payload
    }

    /// This setup as a run keeps it, beside the design the run ran, the
    /// numbers its deck's variables came to and the stimuli its sources read.
    pub fn kept(
        &self,
        design: Option<ContentDigest>,
        variables: Vec<RunVariable>,
        stimuli: Vec<RunStimulus>,
    ) -> Result<RunSetup, String> {
        let setup = serde_json::to_value(self).map_err(|error| error.to_string())?;
        Ok(RunSetup {
            test: self.test(),
            design,
            stimuli,
            sources: Vec::new(),
            variables,
            setup: Arc::new(setup),
        })
    }

    /// The setup `kept` holds, read back as a test's.
    pub fn read(kept: &RunSetup) -> Result<Self, String> {
        Self::deserialize(kept.setup.as_ref()).map_err(|error| error.to_string())
    }
}

/// The numbers the variables a deck states at its top level come to, by the
/// engine's own evaluator: each against the others, in the order the deck
/// states them. A variable that comes to no number is left out.
#[must_use]
pub fn resolved_variables(stated: &[RunSetting]) -> Vec<RunVariable> {
    let variables = stated
        .iter()
        .map(|setting| DesignVariable {
            id: DesignVariableId::new(),
            revision: Default::default(),
            name: setting.name.clone(),
            expression: setting.value.clone(),
            quantity: DesignVariableQuantity::Dimensionless,
            description: String::new(),
            allowed_range: None,
            tunable: false,
        })
        .collect::<Vec<_>>();
    let resolved = resolve_design_variables(&variables);
    stated
        .iter()
        .zip(resolved.values())
        .filter_map(|(setting, value)| {
            value
                .as_ref()
                .ok()
                .filter(|value| value.is_finite())
                .map(|value| RunVariable {
                    name: setting.name.clone(),
                    value: *value,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stated(name: &str, value: &str) -> RunSetting {
        RunSetting {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    #[test]
    fn a_variable_that_names_another_comes_to_the_number_the_engine_reads() {
        let resolved = resolved_variables(&[
            stated("rload", "2*rbase"),
            stated("rbase", "1k"),
            stated("broken", "nothing_defines_this"),
        ]);
        assert_eq!(
            resolved,
            vec![
                RunVariable {
                    name: "rload".to_owned(),
                    value: 2_000.0,
                },
                RunVariable {
                    name: "rbase".to_owned(),
                    value: 1_000.0,
                },
            ]
        );
    }

    #[test]
    fn a_kept_setup_reads_back_as_the_test_it_was() {
        let mut setup = SimulationSetupDocument::default();
        let plan = crate::plan_model::SimulationPlan::new();
        let test = plan.id();
        setup.analysis_plan = Some(plan);
        setup.options.reltol = 1.5e-4;
        let payloads = vec![SimulationPlanPayloadRecord {
            plan_id: test,
            payload: SimulationPlanPayload {
                regression_tolerances: Vec::new(),
                ..SimulationPlanPayload::default()
            },
        }];
        let now = TestSetup::of(&setup, &payloads, test).expect("the open test exports");
        let kept = now
            .kept(
                None,
                vec![RunVariable {
                    name: "rload".to_owned(),
                    value: 2e3,
                }],
                Vec::new(),
            )
            .expect("the setup writes");
        assert_eq!(kept.test, test);
        let read = TestSetup::read(&kept).expect("the setup reads back");
        assert_eq!(read.test(), test);
        assert_eq!(read.document.options.reltol.to_bits(), 1.5e-4_f64.to_bits());
        assert_eq!(read.payload, now.payload);
    }
}
