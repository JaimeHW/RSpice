//! Schematic presentation over canonical design data and explicit view settings.

pub mod annotations;
pub mod bus_geometry;
pub mod bus_tap_placement;
pub mod component_properties;
pub mod net_label_placement;
pub mod object_properties;
pub mod pin_placement;
pub mod points_table;
pub mod port_overlay;
pub mod property_values;
pub mod pwl_editor;
pub mod session;
pub mod source_labels;
pub mod symbol_editor;
pub mod symbols;
pub mod tones_table;
pub mod vector_preview;
pub mod view;
pub mod xspice_placement;

pub use rspice_design::schematic::component_palette::{
    ComponentCategory, ComponentPaletteEntry, ComponentPaletteSection, PaletteRow,
    SupplyPaletteEntry, component_palette, device_class_keywords, indefinite_article, palette_rows,
    part_kind_name, primitive_name, supply_palette,
};
pub use symbols::SymbolLibrary;

pub mod requests;
