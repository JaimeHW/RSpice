//! Property Types System
//!
//! Commercial-grade type-safe property definitions matching Cadence Virtuoso CDF (Component
//! Description Format). Provides:
//! - Type-safe property values (Number, String, Expression, Enum, Boolean)
//! - Property definitions with metadata (units, ranges, defaults)
//! - Per-component property sheets
//! - Expression parsing and validation

use std::collections::HashMap;

pub use rspice_vocabulary::property::{
    DisplayMode, PropertyDefinition, PropertySheet, PropertyType, PropertyValue,
    VisibilityCondition, format_engineering,
};

// =============================================================================
// Component Property Registry
// =============================================================================

use crate::schematic::component_type::ComponentType;

pub mod card_value;
mod catalog;
pub mod component;
pub mod field_edit;
pub mod pwl_table;
mod source_contract;
mod tones;
pub mod value;

pub use source_contract::{
    ContractStrength, SourceContractFinding, SourceFields, TRRANDOM_DISTRIBUTIONS,
    field_text_problem, load_findings, prbs_length, prbs_taps, source_contract_findings,
    tone_frequency_refused, trrandom_distribution_number,
};
pub use tones::{
    TONE_SEPARATOR, format_tones, tone_cell_definition, tone_rows, tone_words, tones_table,
    tones_text,
};

/// Registry of property sheets for all component types.
///
/// This provides the "CDF" (Component Description Format) equivalent,
/// defining what properties each component type supports.
#[derive(Debug, Clone)]
pub struct PropertyCatalog {
    sheets: HashMap<ComponentType, PropertySheet>,
    /// The forms of the parts whose model is a subcircuit, where they differ
    /// from the kind's own.
    subcircuit_sheets: HashMap<ComponentType, PropertySheet>,
}

impl Default for PropertyCatalog {
    fn default() -> Self {
        Self::new()
    }
}

pub use rspice_vocabulary::quantity::{
    format_engineering_display, format_engineering_display_with,
};

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::{ComponentType, PropertyCatalog};

    #[test]
    fn every_static_component_family_has_a_typed_editor_schema() {
        let registry = PropertyCatalog::new();
        let missing = ComponentType::ALL
            .into_iter()
            .filter(|kind| *kind != ComponentType::CellInstance)
            .filter(|kind| registry.get(*kind).is_none())
            .collect::<Vec<_>>();
        assert!(
            missing.is_empty(),
            "component editor schemas are missing for {missing:?}"
        );
    }
}
