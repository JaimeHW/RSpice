//! Per-component property sheet definitions, grouped by device family.

use super::*;

mod controlled_sources;
mod interface;
mod passives;
mod semiconductors;
mod sources;

/// What an empty field shows where the model card, its level or the geometry
/// it works out decides.
const FROM_THE_MODEL: &str = "from the model";
