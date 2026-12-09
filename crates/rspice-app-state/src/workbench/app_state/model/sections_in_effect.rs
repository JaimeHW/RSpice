//! The model section each ticked file of the open test runs, kept between
//! frames.
//!
//! The toolbar names it on every frame: the run chip, Run's label and the
//! room kept for it. It is read again only when the catalogue or the test
//! moves, so a frame in which neither changed reads nothing.

use std::cell::RefCell;
use std::sync::Arc;

use rspice_simulation::model_sources::{SectionsInEffect, sections_in_effect};

use super::Model;

/// The sections last read, and the stamps of the catalogue and the test they
/// were read from. Runtime only: a copy of the model reads its own.
#[derive(Debug, Default)]
pub(super) struct SectionsInEffectMemo(RefCell<Option<([u64; 2], Arc<SectionsInEffect>)>>);

impl Clone for SectionsInEffectMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// The section each ticked model file of the open test runs at the
    /// nominal point, as the run decides it.
    pub fn sections_in_effect(&self) -> Arc<SectionsInEffect> {
        let key = [
            self.model_library_manager.content_stamp()[0],
            self.sim_setup.setup.content_stamp(),
        ];
        if let Some((read, sections)) = &*self.sections_in_effect_memo.0.borrow()
            && *read == key
        {
            return Arc::clone(sections);
        }
        let sections = Arc::new(sections_in_effect(
            &self.sim_setup.model_file_choices,
            self.sim_setup.reference_pvt.process,
            self.model_library_manager.catalog(),
        ));
        *self.sections_in_effect_memo.0.borrow_mut() = Some((key, Arc::clone(&sections)));
        sections
    }
}
