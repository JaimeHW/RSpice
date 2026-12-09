//! The model file each part of the design names, kept while the design is
//! unchanged: the first place a run looks a model up, which the include
//! page and the model browser say as the run decides it.

use std::sync::{Arc, Weak};

use rspice_design::projection::DesignProjection;
use rspice_simulation::model_sources::{PartNamedSources, model_sources_named_by_parts};

use super::Model;

impl Model {
    /// The file each part of the design names for its model or subcircuit,
    /// with the first part that names it. Empty when the design cannot be
    /// frozen, or when two parts name one model from two files, which a run
    /// refuses in its own words.
    pub fn named_model_sources(&self) -> Arc<PartNamedSources> {
        type Named = Arc<PartNamedSources>;
        thread_local! {
            /// The last design asked about, and what its parts name.
            static NAMED: std::cell::RefCell<Option<(Weak<DesignProjection>, Named)>> =
                const { std::cell::RefCell::new(None) };
        }
        let Ok(projection) = self.workspace.configuration_execution_projection(
            &self.library_manager,
            &self.workspace.content.active_view,
            &self.schematic,
        ) else {
            return Named::default();
        };
        let held = NAMED.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(design, _)| std::ptr::eq(design.as_ptr(), Arc::as_ptr(&projection)))
                .map(|(_, named)| Arc::clone(named))
        });
        if let Some(named) = held {
            return named;
        }
        let named = Arc::new(
            model_sources_named_by_parts(self.library_manager.catalog(), &projection)
                .unwrap_or_default(),
        );
        NAMED.with_borrow_mut(|slot| {
            *slot = Some((Arc::downgrade(&projection), Arc::clone(&named)));
        });
        named
    }
}
