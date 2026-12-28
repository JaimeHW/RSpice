//! Model-bound symbol materialization, import review, and guarded library construction.

use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

use crate::library::{Cell, Library, View, ViewType};
use crate::symbol::{SymbolDocument, SymbolPin, SymbolShape};
use rspice_design_model::{Point, port::PortDirection};
use rspice_model_library::symbol::*;

const SYMBOL_VIEW_NAME: &str = "symbol";

mod construction;
mod definition;
mod import;

pub use construction::SymbolConstructionPlan;
use definition::serialize_cell;
pub use definition::{
    load_model_bound_symbol, materialize_symbol_document, model_bound_binding_id,
    prepare_symbol_construction, restamp_model_bound_identity, store_model_bound_symbol,
    symbol_model_library,
};
pub use import::with_ltspice_drawing;

#[cfg(test)]
mod tests;
