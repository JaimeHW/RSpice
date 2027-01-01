//! The open test's nominal point, kept between frames.
//!
//! The setup marks it, the toolbar names the model sections it reads and the
//! page prices the analyses set to run at it, each on every frame. It is read
//! again only when the test, its variables, its drawing or the model files
//! move.

use std::cell::RefCell;
use std::sync::Arc;

use rspice_design::hierarchy::HierarchySource;
use rspice_simulation::own_values::{TestDrawing, own_values};
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;
use rspice_simulation_contract::run_set::{NominalPoint, RunSetDimensionKind};
use rspice_vocabulary::product::ModelSections;

use super::Model;
use crate::state::workspace::DesignProjectionKey;

/// The nominal point of a test's run set, and the sections it reads of the
/// files the run set's rows name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Nominal {
    pub point: NominalPoint,
    pub sections: ModelSections,
}

/// What the open test is made of: the stamps of the project's content, the
/// test and the model files, and the design the test simulates. Equal keys,
/// equal answers from whatever is read of these alone.
pub type TestContentKey = ([u64; 3], Option<DesignProjectionKey>);

/// The nominal point last read, and what it was read from. Runtime only: a
/// copy of the model reads its own.
#[derive(Debug, Default)]
pub(super) struct NominalMemo(RefCell<Option<(TestContentKey, Arc<Nominal>)>>);

impl Clone for NominalMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// What the open test is made of as it stands.
    #[must_use]
    pub fn test_content_key(&self) -> TestContentKey {
        (
            [
                self.workspace.content.stamp(),
                self.sim_setup.setup.content_stamp(),
                self.model_library_manager.content_stamp(),
            ],
            self.plan_design_projection_key(),
        )
    }

    /// The nominal point of the open test, as its run marks it.
    #[must_use]
    pub fn nominal(&self) -> Arc<Nominal> {
        let read = self.test_content_key();
        if let Some((held, nominal)) = &*self.nominal_memo.0.borrow()
            && *held == read
        {
            return Arc::clone(nominal);
        }
        let nominal = Arc::new(self.read_nominal());
        *self.nominal_memo.0.borrow_mut() = Some((read, Arc::clone(&nominal)));
        nominal
    }

    /// The sections the nominal point reads of the files the run set's rows
    /// name; none where no row names one, which reads nothing. A row that
    /// steps by itself is decided by the test's choice of sections alone, so
    /// the drawing is read only for rows that step together.
    #[must_use]
    pub fn nominal_sections(&self) -> ModelSections {
        let run_set = &self.sim_setup.run_set;
        if run_set
            .enabled_dimension_of(RunSetDimensionKind::ModelSection)
            .is_none()
        {
            return ModelSections::chosen();
        }
        if !run_set.paired_rows().is_empty() {
            return self.nominal().sections.clone();
        }
        run_set.nominal_sections(&own_values(
            run_set,
            self.sim_setup.reference_pvt,
            &EffectiveDesignVariables::default(),
            self.model_library_manager.catalog(),
            &self.sim_setup.model_file_choices,
            None,
        ))
    }

    /// Every section the run set's points read of each file its rows name,
    /// the nominal point's first: what a design-time lookup of a name reads.
    #[must_use]
    pub fn sections_named(&self) -> ModelSections {
        self.sim_setup
            .run_set
            .sections_named(&self.nominal_sections())
    }

    fn read_nominal(&self) -> Nominal {
        let projection = self.plan_inspect_design_projection().ok();
        let hierarchy = projection.as_ref().map(|projection| {
            HierarchySource::from_design_projection(self.library_manager.catalog(), projection)
        });
        let root_view = self.plan_root_reference();
        let stimuli = self.test_stimuli();
        let drawing =
            projection
                .as_ref()
                .zip(hierarchy.as_ref())
                .and_then(|(projection, hierarchy)| {
                    Some(TestDrawing {
                        root: projection.root_schematic()?.document(),
                        root_view: &root_view,
                        hierarchy,
                        stimuli: &stimuli,
                    })
                });
        let run_set = &self.sim_setup.run_set;
        let own = own_values(
            run_set,
            self.sim_setup.reference_pvt,
            &self.test_variables(),
            self.model_library_manager.catalog(),
            &self.sim_setup.model_file_choices,
            drawing,
        );
        Nominal {
            point: run_set.nominal_point(&own),
            sections: run_set.nominal_sections(&own),
        }
    }
}
