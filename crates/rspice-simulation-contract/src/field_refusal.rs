//! A refusal of an analysis's settings, keyed to the field it is about.
//!
//! The key is the label the analysis's form draws the field under, carried
//! from where the value was read, never parsed back out of the sentence: a
//! form puts each refusal under the field of that label, and only a refusal
//! about the settings together, which names no field, stands at the top.

/// Why an analysis's settings cannot run: the sentence, and the field that
/// holds what is wrong, by the label its form shows. `None` for a refusal
/// no one field of the form can fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRefusal {
    pub field: Option<&'static str>,
    pub reason: String,
}

impl FieldRefusal {
    /// A refusal of the field labelled `field`.
    #[must_use]
    pub fn at(field: &'static str, reason: impl Into<String>) -> Self {
        Self {
            field: Some(field),
            reason: reason.into(),
        }
    }

    /// A refusal of the settings together.
    #[must_use]
    pub fn whole(reason: impl Into<String>) -> Self {
        Self {
            field: None,
            reason: reason.into(),
        }
    }
}

/// What a graded sweep's point field is called in the mode selected beside
/// it, by the mode's index (decade, octave, linear): a density per decade,
/// a density per octave, or the whole count. A refusal of the field is keyed
/// by the same words its form shows.
#[must_use]
pub const fn sweep_point_label(index: usize) -> &'static str {
    match index {
        0 => "Points per decade",
        1 => "Points per octave",
        2 => "Total points",
        _ => "Points",
    }
}
