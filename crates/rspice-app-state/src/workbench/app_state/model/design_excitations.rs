//! The excitations of the whole design as a list reads them: those of the
//! open sheet from the editor, and every other occurrence's from the design
//! the project resolves.
//!
//! - The open sheet's are read from the drawing as it stands. Edits not
//!   saved are in them, and so is a cell opened outside the configured
//!   design, such as a library part being inspected.
//! - Every other occurrence's come from the projection, each with the path
//!   the run reaches it through.
//!
//! The open occurrence is dropped from the projection's side rather than the
//! two readings compared: where two occurrences share the cell being edited,
//! only one of them is the sheet in front, and the other is a row to keep.
//!
//! The order is kept until one of the two readings changes. What the test's
//! analyses read of each row is worked out for the rows asked for, because
//! an edit of the test changes that and neither reading.

use std::cell::RefCell;
use std::sync::Arc;

use super::Model;
use crate::simulation::placed_sources::{
    DesignExcitations, PlacedRfPort, PlacedSource, design_excitations,
};
use crate::simulation::plan::SimulationPlan;
use crate::state::InstancePath;
use rspice_vocabulary::natural_order::natural_cmp;

/// The list as it was last put in order. Runtime only: a copy of the model
/// reads its own.
#[derive(Default)]
pub struct KeptListing(RefCell<Option<Arc<ListedExcitations>>>);

impl Clone for KeptListing {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Which of the two readings a row is from, and its place there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Here(usize),
    Elsewhere(usize),
}

/// Every source and RF port of the design, in the order a list shows them.
pub struct ListedExcitations {
    here: Arc<DesignExcitations>,
    /// The design's, or nothing while it does not resolve.
    design: Option<Arc<DesignExcitations>>,
    /// The occurrence the open sheet stands for.
    open: InstancePath,
    sources: Vec<Place>,
    ports: Vec<Place>,
}

impl ListedExcitations {
    fn new(
        here: Arc<DesignExcitations>,
        design: Option<Arc<DesignExcitations>>,
        open: InstancePath,
    ) -> Self {
        let elsewhere = |occurrence: Option<&InstancePath>| occurrence != Some(&open);
        let mut sources = (0..here.source_count())
            .map(Place::Here)
            .collect::<Vec<_>>();
        let mut ports = (0..here.placed_ports().len())
            .map(Place::Here)
            .collect::<Vec<_>>();
        if let Some(design) = &design {
            sources.extend(
                design
                    .placed_sources()
                    .enumerate()
                    .filter(|(_, source)| elsewhere(source.occurrence.as_ref()))
                    .map(|(at, _)| Place::Elsewhere(at)),
            );
            ports.extend(
                design
                    .placed_ports()
                    .iter()
                    .enumerate()
                    .filter(|(_, port)| elsewhere(port.occurrence.as_ref()))
                    .map(|(at, _)| Place::Elsewhere(at)),
            );
        }
        let mut listed = Self {
            here,
            design,
            open,
            sources,
            ports: Vec::new(),
        };
        // An S-parameter run indexes the flattened design by port number, so
        // a port of a block belongs beside the root's port of that number.
        ports.sort_by(|a, b| {
            let (Some(a), Some(b)) = (listed.port_at(*a), listed.port_at(*b)) else {
                return std::cmp::Ordering::Equal;
            };
            a.port_number
                .cmp(&b.port_number)
                .then_with(|| natural_cmp(&a.occurrence_label(), &b.occurrence_label()))
                .then_with(|| natural_cmp(&a.reference, &b.reference))
        });
        listed.ports = ports;
        listed
    }

    /// Whether the rows are the whole design's. While it does not resolve
    /// they are the open sheet's alone.
    pub fn whole_design(&self) -> bool {
        self.design.is_some()
    }

    pub fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// The source of row `index`, with what `plan` reads it as.
    pub fn source(&self, index: usize, plan: Option<&SimulationPlan>) -> Option<PlacedSource> {
        match *self.sources.get(index)? {
            Place::Here(at) => self.here.source(at, plan),
            Place::Elsewhere(at) => self.design.as_ref()?.source(at, plan),
        }
    }

    /// The row of the source the open sheet draws as `component_id`.
    pub fn open_sheet_source(&self, component_id: u64) -> Option<usize> {
        // The open sheet's rows come first, in the order of its reading.
        self.here
            .placed_sources()
            .position(|source| source.component_id == component_id)
    }

    /// Every RF port, with what `plan` reads each as.
    pub fn rf_ports(&self, plan: Option<&SimulationPlan>) -> Vec<PlacedRfPort> {
        if self.ports.is_empty() {
            return Vec::new();
        }
        let here = self.here.rf_ports(plan);
        let design = self.design.as_ref().map(|design| design.rf_ports(plan));
        self.ports
            .iter()
            .filter_map(|place| match *place {
                Place::Here(at) => here.get(at).cloned(),
                Place::Elsewhere(at) => design.as_ref()?.get(at).cloned(),
            })
            .collect()
    }

    fn port_at(&self, place: Place) -> Option<&PlacedRfPort> {
        match place {
            Place::Here(at) => self.here.placed_ports().get(at),
            Place::Elsewhere(at) => self.design.as_ref()?.placed_ports().get(at),
        }
    }
}

impl Model {
    /// Every source and RF port the design places, for a list of them.
    pub fn design_excitations(&self) -> Arc<ListedExcitations> {
        let content = &self.workspace.content;
        let here = self.open_sheet_excitations();
        let design = self
            .design_projection_through_gesture()
            .ok()
            .map(|projection| {
                design_excitations(
                    &self.library_manager,
                    &content.stimulus_library,
                    content.project.data_root(),
                    &projection,
                )
            });
        let open = content.occurrence_path();
        let kept = &mut *self.kept_listing.0.borrow_mut();
        if let Some(listed) = kept
            && Arc::ptr_eq(&listed.here, &here)
            && listed.design.as_ref().map(Arc::as_ptr) == design.as_ref().map(Arc::as_ptr)
            && listed.open == open
        {
            return Arc::clone(listed);
        }
        let listed = Arc::new(ListedExcitations::new(here, design, open));
        *kept = Some(Arc::clone(&listed));
        listed
    }
}
