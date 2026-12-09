//! Named corners: a name, an enable box and one written value per axis.
//!
//! A corner is a column of the run set beside the swept values. It gives
//! some of the axes one value each, read by the same reader as the axis's
//! own values, and leaves the others to the sweep.
//!
//! How a corner combines with the swept axes, as ADE crosses a corner with
//! the global sweeps it does not override:
//!
//! - An axis the corner gives a value is fixed at that value at every point
//!   the corner makes.
//! - An enabled axis the corner leaves blank keeps its swept values: the
//!   corner makes one point per combination of them, combined every way or
//!   paired as the run set combines its axes. A corner that gives every
//!   enabled axis a value, or leaves only single-valued axes blank, makes one
//!   point.
//! - A switched-off axis takes part in no point, so a corner's value on it
//!   is kept and does nothing until the axis is switched on.
//! - A switched-off corner makes no point.
//!
//! The axis a value belongs to is named by its identity, so a model file's
//! row is one more axis a corner gives a value to. There a corner's value
//! is a set of the file's sections, which a foundry corner often is
//! (`typical`, `bjt_typical` and `diode_typical`); on every other row it is
//! one value.
//!
//! A corner may also hold one trial of an earlier Monte Carlo run. Every
//! point it makes draws that trial's statistical values, then takes the
//! corner's own values and the swept axes it leaves blank as any corner's
//! point does, so the designer runs exactly the sample that failed at every
//! condition while fixing the circuit.

use serde::{Deserialize, Serialize};

use super::{
    MonteCarloSample, RunSetDimension, RunSetDimensionKind, RunSetState, RunSetTargets,
    RunSetValue, WrittenValues, read_sections, read_value,
};

/// One named corner of a run set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredCorner", into = "StoredCorner")]
pub struct RunSetCorner {
    /// Stable identity, unique within the run set.
    pub id: String,
    /// The name every point the corner makes is shown by; unique within the
    /// run set.
    pub name: String,
    /// Whether the corner makes points.
    pub enabled: bool,
    /// One value per axis the corner fixes, ordered by axis identity.
    values: Vec<CornerValue>,
    /// The Monte Carlo trial every point the corner makes draws, where it
    /// holds one.
    pub sample: Option<MonteCarloSample>,
}

/// One value a corner gives one axis.
#[derive(Debug, Clone, PartialEq)]
struct CornerValue {
    /// The identity of the axis it is given to.
    axis: String,
    /// The value as written, and the number the run reads, absent when it
    /// does not read for that axis or the axis is gone.
    value: RunSetValue,
}

/// A corner as a project stores it: its values as written.
#[derive(Serialize, Deserialize)]
struct StoredCorner {
    id: String,
    name: String,
    enabled: bool,
    values: Vec<StoredCornerValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample: Option<MonteCarloSample>,
}

#[derive(Serialize, Deserialize)]
struct StoredCornerValue {
    axis: String,
    value: String,
}

impl From<StoredCorner> for RunSetCorner {
    /// The values are read against their axes once the whole run set is
    /// held ([`RunSetState::read_corners`]); until then none reads.
    fn from(stored: StoredCorner) -> Self {
        let mut corner = Self {
            id: stored.id,
            name: stored.name,
            enabled: stored.enabled,
            values: stored
                .values
                .into_iter()
                .map(|stored| CornerValue {
                    value: RunSetValue {
                        id: String::new(),
                        lexical: stored.value,
                        canonical: None,
                        sections: Vec::new(),
                    },
                    axis: stored.axis,
                })
                .collect(),
            sample: stored.sample,
        };
        corner
            .values
            .sort_by(|left, right| left.axis.cmp(&right.axis));
        corner
    }
}

impl From<RunSetCorner> for StoredCorner {
    fn from(corner: RunSetCorner) -> Self {
        Self {
            id: corner.id,
            name: corner.name,
            enabled: corner.enabled,
            values: corner
                .values
                .into_iter()
                .map(|value| StoredCornerValue {
                    axis: value.axis,
                    value: value.value.lexical,
                })
                .collect(),
            sample: corner.sample,
        }
    }
}

impl RunSetCorner {
    /// A switched-on corner named `name` that fixes no axis yet.
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            enabled: true,
            values: Vec::new(),
            sample: None,
        }
    }

    /// The value this corner gives the axis `axis_id`, if it gives one.
    #[must_use]
    pub fn value_for(&self, axis_id: &str) -> Option<&RunSetValue> {
        self.values
            .iter()
            .find(|value| value.axis == axis_id)
            .map(|value| &value.value)
    }

    /// Whether the corner is named `name`, as the run set compares names:
    /// trimmed, and ignoring case.
    pub(super) fn is_named(&self, name: &str) -> bool {
        self.name.trim().eq_ignore_ascii_case(name.trim())
    }

    /// Every value the corner gives, with the identity of its axis.
    pub fn values(&self) -> impl Iterator<Item = (&str, &RunSetValue)> {
        self.values
            .iter()
            .map(|value| (value.axis.as_str(), &value.value))
    }

    /// Give `dimension` the value `text` writes, or clear the corner's value
    /// for it when `text` is blank; say why when it does not read, and keep
    /// the value held. On a model file's row the value is a set of the
    /// file's sections, each spelled as the file spells it.
    pub(super) fn set_value(
        &mut self,
        dimension: &RunSetDimension,
        text: &str,
        targets: &RunSetTargets,
    ) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            self.forget_axis(&dimension.id);
            return Ok(());
        }
        let value = if dimension.kind() == RunSetDimensionKind::ModelSection {
            let named = read_sections(text, dimension.kind());
            if named.is_empty() {
                return Err(format!("{text} names no section of {}.", dimension.name));
            }
            let sections = match dimension.target.model_file() {
                Some(file) => targets.sections_of(file, &named)?,
                None => named,
            };
            RunSetValue {
                id: corner_value_id(&self.id, &dimension.id),
                lexical: sections.join(" + "),
                canonical: None,
                sections,
            }
        } else {
            if text.contains([',', ';', '\n', '\t', ':']) {
                return Err(format!(
                    "A corner gives {} one value; write one.",
                    dimension.name
                ));
            }
            let canonical = read_value(text, dimension.kind())?;
            if let Some((quantity, takes)) = targets.takes(&dimension.target) {
                let written = WrittenValues::List {
                    values: vec![text.to_owned()],
                };
                if let Some(refusal) = written.disagreement(quantity, &takes) {
                    return Err(refusal);
                }
            }
            RunSetValue {
                id: corner_value_id(&self.id, &dimension.id),
                lexical: text.to_owned(),
                canonical: Some(canonical),
                sections: Vec::new(),
            }
        };
        match self
            .values
            .binary_search_by(|held| held.axis.as_str().cmp(&dimension.id))
        {
            Ok(place) => self.values[place].value = value,
            Err(place) => self.values.insert(
                place,
                CornerValue {
                    axis: dimension.id.clone(),
                    value,
                },
            ),
        }
        Ok(())
    }

    /// Clear the corner's value for the axis `axis_id`, whether or not the
    /// run set still has that axis.
    pub(super) fn forget_axis(&mut self, axis_id: &str) {
        self.values.retain(|value| value.axis != axis_id);
    }

    /// Read every value against the axis it names, and give each its
    /// identity.
    fn read(&mut self, dimensions: &[RunSetDimension]) {
        for value in &mut self.values {
            value.value.id = corner_value_id(&self.id, &value.axis);
            let kind = dimensions
                .iter()
                .find(|dimension| dimension.id == value.axis)
                .map(RunSetDimension::kind);
            value.value.canonical =
                kind.and_then(|kind| read_value(&value.value.lexical, kind).ok());
            value.value.sections =
                kind.map_or_else(Vec::new, |kind| read_sections(&value.value.lexical, kind));
        }
    }
}

/// Deterministic identity of a corner's value: `<corner>-<axis>`.
fn corner_value_id(corner_id: &str, axis_id: &str) -> String {
    format!("{corner_id}-{axis_id}")
}

/// Why `name` cannot name a corner of `state`, or `None` when it can. The
/// corner `renaming` keeps its own name.
pub(super) fn name_refusal(
    state: &RunSetState,
    name: &str,
    renaming: Option<&str>,
) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("A corner needs a name.".to_owned());
    }
    if name.chars().any(char::is_control) {
        return Some("A corner's name is one line of text.".to_owned());
    }
    state
        .corners
        .iter()
        .filter(|corner| Some(corner.id.as_str()) != renaming)
        .any(|corner| corner.is_named(name))
        .then(|| format!("There is already a corner named {name}; give this one its own name."))
}

/// The name a corner holding `sample` is given in `state`: the sample's own
/// name, or, where a corner already has it, that name with the first count
/// from 2 no corner has: "Trial 8 of Run 3 (2)".
pub(super) fn sample_corner_name(state: &RunSetState, sample: &MonteCarloSample) -> String {
    let name = sample.name();
    if name_refusal(state, &name, None).is_none() {
        return name;
    }
    (2_u64..)
        .map(|count| format!("{name} ({count})"))
        .find(|candidate| name_refusal(state, candidate, None).is_none())
        .unwrap_or(name)
}

impl RunSetState {
    /// The corner with the identity `id`.
    #[must_use]
    pub fn corner(&self, id: &str) -> Option<&RunSetCorner> {
        self.corners.iter().find(|corner| corner.id == id)
    }

    /// The corner holding trial `trial` of the run `run`, where one does.
    #[must_use]
    pub fn trial_corner(
        &self,
        run: rspice_vocabulary::product::RunId,
        trial: u64,
    ) -> Option<&RunSetCorner> {
        self.corners.iter().find(|corner| {
            corner
                .sample
                .as_ref()
                .is_some_and(|sample| sample.is(run, trial))
        })
    }

    /// Corners that make points.
    pub fn enabled_corners(&self) -> impl Iterator<Item = &RunSetCorner> {
        self.corners.iter().filter(|corner| corner.enabled)
    }

    /// Read every corner's values against the axes they name.
    pub(super) fn read_corners(&mut self) {
        for corner in &mut self.corners {
            corner.read(&self.dimensions);
        }
    }
}

#[cfg(test)]
mod tests;
