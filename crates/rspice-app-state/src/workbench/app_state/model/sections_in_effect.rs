//! The model section each ticked file of the open test runs, kept between
//! frames, and the sections the open test reads of each file.
//!
//! The toolbar names it on every frame: the run chip, Run's label and the
//! room kept for it. It is read again only when the catalogue or the test
//! moves, so a frame in which neither changed reads nothing.

use std::cell::RefCell;
use std::sync::Arc;

use rspice_model_library::ModelLibrary;
use rspice_simulation::model_sources::{SectionsInEffect, sections_in_effect};

use super::Model;

/// The sections last read, and the stamps of the catalogue and the test they
/// were read from. Runtime only: a copy of the model reads its own.
#[derive(Debug, Default)]
pub(super) struct SectionsInEffectMemo(RefCell<Option<(Read, Arc<SectionsInEffect>)>>);

/// The stamps of the catalogue and the test, and the sections the run set's
/// rows give the nominal point, which the drawing may decide.
type Read = ([u64; 2], rspice_vocabulary::product::ModelSections);

impl Clone for SectionsInEffectMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Model {
    /// The sections each ticked model file of the open test runs at the
    /// nominal point: those its run set's rows give the nominal point, else
    /// those the test chooses of it.
    pub fn sections_in_effect(&self) -> Arc<SectionsInEffect> {
        let key = (
            [
                self.model_library_manager.content_stamp(),
                self.sim_setup.setup.content_stamp(),
            ],
            self.nominal_sections(),
        );
        if let Some((read, sections)) = &*self.sections_in_effect_memo.0.borrow()
            && *read == key
        {
            return Arc::clone(sections);
        }
        let sections = Arc::new(sections_in_effect(
            &self.sim_setup.model_file_choices,
            &key.1,
            self.model_library_manager.catalog(),
        ));
        *self.sections_in_effect_memo.0.borrow_mut() = Some((key, Arc::clone(&sections)));
        sections
    }

    /// The sections the open test reads of `library`: for a file its run
    /// set's rows name every section they read of it, the nominal point's
    /// first, else those the test chooses of it. What a design-time lookup
    /// of a name reads, by the one reading the run's nominal point reads
    /// through.
    pub fn sections_read(&self, library: &ModelLibrary) -> Vec<String> {
        rspice_model_library::sections_read(
            library,
            &self.sim_setup.model_file_choices,
            &self.sections_named(),
        )
    }
}
