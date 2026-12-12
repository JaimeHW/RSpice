//! Default property sheets.
//!
//! Builds the [`PropertyCatalog`] every project starts from: for each
//! component type, the parameters it exposes, their units, and their
//! defaults.

use super::*;

mod components;

impl PropertyCatalog {
    /// Create a new registry with default property sheets for all component types
    pub fn new() -> Self {
        let mut registry = Self {
            sheets: HashMap::new(),
            subcircuit_sheets: HashMap::new(),
        };
        registry.register_defaults();
        registry
    }

    /// The sheets every project starts from, built once: what an empty field
    /// of each type means, for code that compares a part's values rather than
    /// edits them.
    pub fn shared() -> &'static Self {
        static SHARED: std::sync::LazyLock<PropertyCatalog> =
            std::sync::LazyLock::new(PropertyCatalog::new);
        &SHARED
    }

    /// Get the property sheet for a component type
    pub fn get(&self, comp_type: ComponentType) -> Option<&PropertySheet> {
        if comp_type == ComponentType::CellInstance {
            return None;
        }
        self.sheets.get(&comp_type)
    }

    /// The property sheet of a part of `comp_type` whose model is a
    /// subcircuit, as a transistor of a process kit's is: its sizes are the
    /// subcircuit's parameters, in the unit the subcircuit takes, so they are
    /// not held to a device's metres. Every other kind has its own sheet.
    pub fn get_for_subcircuit(&self, comp_type: ComponentType) -> Option<&PropertySheet> {
        self.subcircuit_sheets
            .get(&comp_type)
            .or_else(|| self.get(comp_type))
    }

    /// Register default property sheets for all standard components
    fn register_defaults(&mut self) {
        self.register_passive_components();
        self.register_sources();
        self.register_semiconductors();
        self.register_controlled_sources();
        self.register_interface_components();
        self.register_xspice_components();
    }
}
