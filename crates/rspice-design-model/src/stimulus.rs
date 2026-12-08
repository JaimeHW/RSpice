//! The identity of a stimulus, and a test's choice of one for a source.
//!
//! Both live below the design and the simulation setup because both refer to
//! them: the design's sources follow a stimulus by id, and a test's setup
//! chooses one for a source on its testbench.

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::cell_view::CellViewRef;

/// The stable identity of one stimulus.
///
/// Created once, when a stimulus comes into being (New, Duplicate, Save as
/// stimulus, import, paste), and never reused. Everything that refers to a
/// stimulus refers to it by this id; the name is display text and may change
/// freely. Cloning a record keeps its id, so every operation that makes a new
/// stimulus out of an old one mints a fresh id rather than cloning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct StimulusId(Uuid);

impl StimulusId {
    /// A fresh id no other stimulus has.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// The id as a UUID, for keys that store one.
    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for StimulusId {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de> Deserialize<'de> for StimulusId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Uuid::deserialize(deserializer)?;
        if value.is_nil() {
            return Err(D::Error::custom("a stimulus id is never nil"));
        }
        Ok(Self(value))
    }
}

impl fmt::Display for StimulusId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// An id as text names it, the way it is written: a link to a stimulus names
/// it so. Refuses the nil id, as reading a stored one does.
impl std::str::FromStr for StimulusId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value = Uuid::parse_str(text).map_err(|_| format!("'{text}' is no stimulus id"))?;
        if value.is_nil() {
            return Err("a stimulus id is never nil".to_owned());
        }
        Ok(Self(value))
    }
}

/// One source drawn on a test's testbench, by where it is drawn and its
/// component id there, never by its name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestbenchSource {
    /// The cell view the source is drawn on: the root of the test's design.
    pub cell_view: CellViewRef,
    /// The source's component id on that cell view.
    pub component: u64,
}

/// A test's choice of stimulus for one source on its testbench: the test's
/// runs drive the source with the stimulus, whatever the drawing says.
///
/// The names are what the choice is reported by once its source or its
/// stimulus is gone, and are never how either is found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StimulusChoice {
    pub source: TestbenchSource,
    pub stimulus: StimulusId,
    /// The source's reference when the choice was made.
    pub source_name: String,
    /// The stimulus's name when the choice was made.
    pub stimulus_name: String,
}

impl StimulusChoice {
    /// Whether two choices drive the same source with the same stimulus,
    /// whatever names they were made under.
    #[must_use]
    pub fn same_drive(&self, other: &Self) -> bool {
        self.source == other.source && self.stimulus == other.stimulus
    }
}

/// Whether two tests' choices drive every source alike: the same stimulus for
/// the same sources, in any order, whatever names they were made under.
#[must_use]
pub fn choices_drive_alike(first: &[StimulusChoice], second: &[StimulusChoice]) -> bool {
    let within = |these: &[StimulusChoice], those: &[StimulusChoice]| {
        these
            .iter()
            .all(|choice| those.iter().any(|other| choice.same_drive(other)))
    };
    first.len() == second.len() && within(first, second) && within(second, first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(component: u64, stimulus: StimulusId, name: &str) -> StimulusChoice {
        StimulusChoice {
            source: TestbenchSource {
                cell_view: CellViewRef::default_top(),
                component,
            },
            stimulus,
            source_name: format!("V{component}"),
            stimulus_name: name.to_owned(),
        }
    }

    /// Two lists of choices drive alike whatever their order and whatever
    /// the stimuli were called when chosen; another stimulus does not.
    #[test]
    fn choices_compare_by_source_and_stimulus_only() {
        let step = StimulusId::new();
        let chirp = StimulusId::new();
        let first = [choice(1, step, "step"), choice(2, chirp, "chirp")];
        let reordered = [choice(2, chirp, "chirp_renamed"), choice(1, step, "step")];
        assert!(choices_drive_alike(&first, &reordered));
        let swapped = [choice(1, chirp, "chirp"), choice(2, chirp, "chirp")];
        assert!(!choices_drive_alike(&first, &swapped));
        assert!(!choices_drive_alike(&first, &first[..1]));
    }

    #[test]
    fn a_nil_stimulus_id_is_refused() {
        let nil = format!("\"{}\"", Uuid::nil());
        assert!(serde_json::from_str::<StimulusId>(&nil).is_err());
        assert!(Uuid::nil().to_string().parse::<StimulusId>().is_err());
    }

    /// An id reads back from the text it writes, and nothing else reads as one.
    #[test]
    fn an_id_reads_back_from_its_text() {
        let id = StimulusId::new();
        assert_eq!(id.to_string().parse::<StimulusId>(), Ok(id));
        assert!("sensor_drive".parse::<StimulusId>().is_err());
    }
}
