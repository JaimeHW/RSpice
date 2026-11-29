//! Simulation setup — the plan document behind the Simulate view, and the
//! editor session beside it.
//!
//! Every analysis is an instance of the plan, holding its own draft: string
//! buffers plus a `to_config()` parse/validate step. The Simulate view edits
//! those drafts and the controller consumes the very same drafts when it
//! builds the run plan, so what you see is what runs.

pub(in crate::workbench) mod analysis_drafts;
pub mod plan_catalog;

use rspice_simulation_contract::run_set::ReferencePoint;

/// The nominal/reference operating point selected in the workbench chrome.
///
/// This is execution state, not display state: temperature is copied into the
/// effective solver options and process is used when resolving model-library
/// sections for a run. It is also what an axis the run set does not declare
/// resolves to, so it is one type rather than two that have to agree.
pub type ReferencePvtPoint = ReferencePoint;

pub use rspice_simulation_contract::output_policy::SimulationSavePolicy;

pub use rspice_simulation_contract::drafts::{AcSetup, DcSetup, TranSetup};

/// Editor state that belongs to the current workbench session, never to a
/// persisted simulation plan.
#[derive(Debug, Clone, Default)]
pub struct SimSetupEditorSession {
    /// Draft buffers edited before effective solver options are committed.
    pub options_draft: crate::simulation::plan::OptionsDialogState,
    /// Add-analysis palette visibility and keyboard interaction state.
    pub palette_open: bool,
    pub palette_query: String,
    pub palette_active: usize,
    pub palette_scroll_to_active: bool,
}

/// Workbench setup: portable simulation state plus transient editor state.
#[derive(Debug, Clone, Default)]
pub struct SimSetupState {
    pub setup: rspice_simulation_contract::setup_state::SimulationSetup,
    pub session: SimSetupEditorSession,
}

impl std::ops::Deref for SimSetupState {
    type Target = rspice_simulation_contract::setup_state::SimulationSetup;

    fn deref(&self) -> &Self::Target {
        &self.setup
    }
}

impl std::ops::DerefMut for SimSetupState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.setup
    }
}

impl serde::Serialize for SimSetupState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.setup, serializer)
    }
}

impl<'de> serde::Deserialize<'de> for SimSetupState {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self {
            setup: serde::Deserialize::deserialize(deserializer)?,
            session: SimSetupEditorSession::default(),
        })
    }
}

impl SimSetupState {
    /// Fresh setup with the conventional default transient run set.
    pub fn new() -> Self {
        Self {
            setup: rspice_simulation_contract::setup_state::SimulationSetup::new(),
            session: SimSetupEditorSession::default(),
        }
    }

    /// Create a fresh project-owned plan using the user's retained numerical
    /// default. The resulting options are copied into the plan: later changes
    /// to Preferences never mutate an existing plan or its reproducibility.
    pub fn new_with_user_preferences(
        preferences: &crate::workbench::preferences::UserPreferences,
    ) -> Self {
        let mut setup = Self::new();
        setup.save_policy.retained_dataset_limit = preferences.runs_kept();
        setup.options = Self::preferred_solver_options(preferences);
        setup.session.options_draft =
            crate::simulation::plan::OptionsDialogState::from_options(&setup.options);
        setup
    }

    /// The solver options of the user's default preset, which every new plan
    /// starts from unless it copies another plan's.
    pub fn preferred_solver_options(
        preferences: &crate::workbench::preferences::UserPreferences,
    ) -> rspice_simulation_contract::options::SimulationOptions {
        use rspice_simulation_contract::options::SimulationOptions;
        match preferences
            .choice(crate::workbench::preferences::ChoicePreference::DefaultSolverPreset)
        {
            1 => SimulationOptions::fast(),
            2 => SimulationOptions::accurate(),
            3 => SimulationOptions::robust(),
            _ => SimulationOptions::default(),
        }
    }

    /// Rebuild portable setup state and the current editor session after load.
    pub fn prepare_after_restore(&mut self) {
        self.setup.prepare_after_restore();
        self.session.options_draft =
            crate::simulation::plan::OptionsDialogState::from_options(&self.options);
        self.session.palette_open = false;
        self.session.palette_query.clear();
        self.session.palette_active = 0;
        self.session.palette_scroll_to_active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::ProcessCorner;

    #[test]
    fn solver_options_reference_pvt_preserves_full_precision() {
        let mut setup = SimSetupState::new();
        for temperature in [27.123_456_789, -40.123_456_789, 27.0_f64.next_up()] {
            setup
                .set_reference_pvt(ProcessCorner::FF, temperature)
                .unwrap();
            assert_eq!(
                setup.reference_pvt.temperature_celsius.to_bits(),
                temperature.to_bits()
            );
            assert!(
                setup
                    .options_block()
                    .lines()
                    .any(|line| line == format!("+ TEMP={temperature}")),
                "{}",
                setup.options_block()
            );
        }
    }

    #[test]
    fn reference_pvt_is_the_temperature_consumed_by_solver_and_op() {
        let mut setup = SimSetupState::new();

        setup
            .set_reference_pvt(ProcessCorner::FF, -40.0)
            .expect("reference point is valid");

        assert_eq!(setup.reference_pvt.process, ProcessCorner::FF);
        assert_eq!(setup.reference_pvt.temperature_celsius, -40.0);
        assert!(setup.options_block().contains("+ TEMP=-40"));
    }

    #[test]
    fn reference_pvt_rejects_non_physical_temperature_without_mutation() {
        let mut setup = SimSetupState::new();
        let before = setup.reference_pvt;

        let error = setup
            .set_reference_pvt(ProcessCorner::SS, -273.15)
            .expect_err("absolute zero itself must fail");

        assert!(error.contains("absolute zero"));
        assert_eq!(setup.reference_pvt, before);
    }

    #[test]
    fn setup_document_writes_a_flat_project_wire_and_rejects_unknown_keys() {
        let mut setup = SimSetupState::new();
        setup.session.palette_open = true;

        let mut wire = serde_json::to_value(&setup).expect("setup serializes");
        let fields = wire.as_object_mut().expect("setup is a flat object");
        assert!(fields.contains_key("analysis_plan"));
        assert!(fields.contains_key("run_set"));
        assert!(fields.contains_key("options"));
        assert!(!fields.contains_key("document"));
        assert!(!fields.contains_key("session"));

        let restored: SimSetupState =
            serde_json::from_value(wire.clone()).expect("the current setup reads back");
        assert!(!restored.session.palette_open);

        wire.as_object_mut()
            .unwrap()
            .insert("unexpected".to_owned(), serde_json::json!(true));
        assert!(serde_json::from_value::<SimSetupState>(wire).is_err());
    }

    /// A new project's plan keeps the number of runs Preferences sets, and
    /// the shipped number is the one a plan has always kept.
    #[test]
    fn a_new_plan_keeps_the_runs_preferences_set() {
        let mut preferences = crate::workbench::preferences::UserPreferences::default();
        assert_eq!(
            SimSetupState::new_with_user_preferences(&preferences)
                .save_policy
                .retained_dataset_limit,
            SimulationSavePolicy::default().retained_dataset_limit
        );
        preferences
            .set_scalar(
                crate::workbench::preferences::ScalarPreference::RunsKept,
                50,
            )
            .expect("fifty runs is an offered count");
        assert_eq!(
            SimSetupState::new_with_user_preferences(&preferences)
                .save_policy
                .retained_dataset_limit,
            50
        );
    }
}
