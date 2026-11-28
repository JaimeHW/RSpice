//! Portable setup around the saved document, which is the only serialized
//! authority: every analysis is read from its plan instance.

mod plan_access;

use crate::plan_catalog::{
    SimulationPlanCatalogError, SimulationPlanCloneOptions, SimulationPlanCloneOutcome,
    SimulationPlanImportDocument,
};
use crate::run_set::{ReferencePoint as ReferencePvtPoint, RunSetDimensionKind};
use rspice_vocabulary::product::SimulationPlanId;

/// Portable setup: the persisted plan document, stamped.
///
/// Every collection in it is ordered, so two equal setups print alike however
/// each was built: a run is dispatched only while the setup it was checked
/// under still prints as it did, and a hashed set prints in its hasher's order.
#[derive(Debug, Clone, Default)]
pub struct SimulationSetup {
    /// The persisted plan, stamped: every mutable access, through any method
    /// or the `DerefMut` below, names the content it leaves behind, so what
    /// is derived from the plan can be reused exactly until it changes.
    document: rspice_vocabulary::stamped::Stamped<crate::setup_document::SimulationSetupDocument>,
}

impl std::ops::Deref for SimulationSetup {
    type Target = crate::setup_document::SimulationSetupDocument;

    fn deref(&self) -> &Self::Target {
        &self.document
    }
}

impl std::ops::DerefMut for SimulationSetup {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.document
    }
}

impl serde::Serialize for SimulationSetup {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.document, serializer)
    }
}

impl<'de> serde::Deserialize<'de> for SimulationSetup {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let document =
            <crate::setup_document::SimulationSetupDocument as serde::Deserialize>::deserialize(
                deserializer,
            )?;
        Ok(Self {
            document: document.into(),
            ..Self::default()
        })
    }
}

impl SimulationSetup {
    /// The stamp of the persisted plan as it stands: equal stamps, equal
    /// plans. See [`rspice_vocabulary::stamped`].
    pub const fn content_stamp(&self) -> u64 {
        self.document.stamp()
    }

    /// Whether the plan sets a temperature of its own: a reference other
    /// than the default, or a run set that steps temperature. A design whose
    /// plan sets none takes the temperature its netlist states.
    pub fn plan_states_temperature(&self) -> bool {
        self.reference_pvt.temperature_celsius != ReferencePvtPoint::default().temperature_celsius
            || self.run_set.dimensions.iter().any(|dimension| {
                dimension.enabled && dimension.kind == RunSetDimensionKind::Temperature
            })
    }

    /// Fresh setup with the conventional default run set — a transient —
    /// so a new project's Run button works out of the box (the engine no
    /// longer falls back to the selected row on an empty set).
    pub fn new() -> Self {
        let mut setup = Self::default();
        setup.document.analysis_plan = Some(crate::plan_model::SimulationPlan::new());
        setup.document.run_set = crate::run_set::RunSetState::reference_only();
        setup
            .set_reference_pvt(rspice_vocabulary::product::ProcessCorner::TT, 27.0)
            .expect("the built-in reference PVT point is valid");
        setup
    }

    /// A copy without the plan catalog's stored inactive plans, for a reader
    /// that never consults them: each is held in full — drafts and
    /// tombstones — and is not copied. The copy carries a stamp of its own,
    /// and this setup is left as it came, stamp and all.
    pub fn clone_without_inactive_plans(&mut self) -> Self {
        let stored = std::mem::take(&mut self.document.unstamped_mut().inactive_plans);
        let mut copy = self.clone();
        self.document.unstamped_mut().inactive_plans = stored;
        copy.document.touch();
        copy
    }

    /// Rebuild transient editing state after a persisted plan is restored.
    pub fn prepare_after_restore(&mut self) {
        if let Some(plan) = &mut self.analysis_plan {
            plan.prepare_after_restore();
        }
        self.prepare_plan_catalog_after_restore();
    }

    /// Select the nominal/reference PVT point consumed by subsequent runs.
    pub fn set_reference_pvt(
        &mut self,
        process: rspice_vocabulary::product::ProcessCorner,
        temperature_celsius: f64,
    ) -> Result<(), String> {
        if !temperature_celsius.is_finite() {
            return Err("Reference temperature must be finite".to_owned());
        }
        if temperature_celsius <= -273.15 {
            return Err("Reference temperature must be above absolute zero".to_owned());
        }

        self.reference_pvt = ReferencePvtPoint {
            process,
            temperature_celsius,
        };
        Ok(())
    }

    /// Every temperature this run set asks the engine for, in °C.
    ///
    /// The same rule the corner projection uses: a declared temperature axis
    /// is the request, and without one the reference point is the request —
    /// exactly once, because a plan with no axis runs at one temperature. It
    /// is stated here so a surface asking "is this corner qualified for what
    /// we are about to run" reads the run set rather than guessing from the
    /// reference point alone.
    #[must_use]
    pub fn requested_temperatures_celsius(&self) -> Vec<f64> {
        match self
            .run_set
            .enabled_dimension_of(RunSetDimensionKind::Temperature)
        {
            Some(dimension) => dimension.canonical_values(),
            None => vec![self.reference_pvt.temperature_celsius],
        }
    }

    /// Commit globally validated options.
    pub fn commit_options(&mut self, options: &crate::options::SimulationOptions) {
        self.options = options.clone();
    }

    /// The plan's `.OPTIONS` card: its solver options at its one reference
    /// temperature.
    #[must_use]
    pub fn options_block(&self) -> String {
        self.options
            .to_spice_options(self.reference_pvt.temperature_celsius)
    }

    pub fn create_plan(
        &mut self,
        name: impl Into<String>,
    ) -> Result<SimulationPlanId, SimulationPlanCatalogError> {
        self.document.create_plan(name)
    }

    pub fn import_plan(
        &mut self,
        document: SimulationPlanImportDocument,
    ) -> Result<SimulationPlanCloneOutcome, SimulationPlanCatalogError> {
        self.document.import_plan(document)
    }

    pub fn clone_active_plan(
        &mut self,
        new_name: impl Into<String>,
        contents: SimulationPlanCloneOptions,
    ) -> Result<SimulationPlanCloneOutcome, SimulationPlanCatalogError> {
        self.document.clone_active_plan(new_name, contents)
    }

    pub fn activate_plan(
        &mut self,
        id: SimulationPlanId,
    ) -> Result<(), SimulationPlanCatalogError> {
        self.document.activate_plan(id)
    }
}
