//! Points read off a model's datasheet, kept with the model.
//!
//! A datasheet plots what a device does: its current gain against its
//! collector current, its drain current against its drain voltage. Points
//! read off such a plot are kept in the project beside the model they were
//! read for, so the model's own curves can be drawn under them and its
//! parameters fitted to them. Each curve says what it is in its own words:
//! the quantities and units on its axes, and the biases and temperature it
//! was taken at. Nothing of it reaches a run.

use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::ModelLibrary;

/// One axis of a datasheet's curve: the quantity on it and the unit its
/// values are in, as the reader gave them: `IC` in `mA`.
///
/// A quantity carries no sign: a p-type device's voltages and currents are
/// the magnitudes its datasheet plots.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasheetAxis {
    pub quantity: String,
    /// The unit with its scale, as `mA`; empty for a ratio.
    pub unit: String,
}

/// One bias, or the temperature, a curve was taken at: `VCE` at 1 V, `T` at
/// 25 °C. The value is in the unit itself, with no scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasheetCondition {
    pub quantity: String,
    pub unit: String,
    pub value: f64,
}

/// One curve of a datasheet: points read off it, in the units of its axes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasheetCurve {
    pub x: DatasheetAxis,
    pub y: DatasheetAxis,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<DatasheetCondition>,
    /// Each point's x and y, in the order the reader gave them.
    pub points: Vec<(f64, f64)>,
}

impl DatasheetCurve {
    /// The value of the condition `quantity`, where the curve states it.
    #[must_use]
    pub fn condition(&self, quantity: &str) -> Option<f64> {
        self.conditions
            .iter()
            .find(|condition| condition.quantity == quantity)
            .map(|condition| condition.value)
    }

    /// Refuse a curve with no points, an axis with no quantity, or a value
    /// that is not a number.
    pub fn validate(&self) -> Result<(), String> {
        if self.x.quantity.is_empty() || self.y.quantity.is_empty() {
            return Err("an axis of a datasheet curve names no quantity".to_owned());
        }
        if self.points.is_empty() {
            return Err("a datasheet curve has no points".to_owned());
        }
        let finite = self
            .points
            .iter()
            .flat_map(|(x, y)| [x, y])
            .chain(self.conditions.iter().map(|condition| &condition.value))
            .all(|value| value.is_finite());
        if finite {
            Ok(())
        } else {
            Err("a datasheet curve holds a value that is not a finite number".to_owned())
        }
    }
}

// Every value is finite, so equality is total. Zero hashes as one value
// whichever its sign, as it compares.
impl Eq for DatasheetCondition {}
impl Eq for DatasheetCurve {}

fn hash_value<H: Hasher>(value: f64, state: &mut H) {
    (value + 0.0).to_bits().hash(state);
}

impl Hash for DatasheetCondition {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.quantity.hash(state);
        self.unit.hash(state);
        hash_value(self.value, state);
    }
}

impl Hash for DatasheetCurve {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.x.hash(state);
        self.y.hash(state);
        self.conditions.hash(state);
        self.points.len().hash(state);
        for (x, y) in &self.points {
            hash_value(*x, state);
            hash_value(*y, state);
        }
    }
}

impl ModelLibrary {
    /// The datasheet curves the project keeps for the part `part`.
    #[must_use]
    pub fn datasheet(&self, part: &str) -> &[DatasheetCurve] {
        self.datasheets.get(part).map_or(&[], Vec::as_slice)
    }

    /// Keep `curves` for the part `part`, in place of those it had.
    pub fn set_datasheet(&mut self, part: &str, curves: Vec<DatasheetCurve>) {
        if curves.is_empty() {
            self.datasheets.remove(part);
        } else {
            self.datasheets.insert(part.to_owned(), curves);
        }
    }
}
