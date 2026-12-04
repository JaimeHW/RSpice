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

/// The refusals of one draft, gathered while each of its fields is read on
/// its own, so several wrong fields are each refused at once.
///
/// A field refused once is not refused again by a later rule: its first
/// reason is the one it states. A rule that compares fields is checked only
/// while every field it compares reads ([`Self::reads`]), so a field that
/// does not read never makes another one look wrong. The first refusal kept
/// is the one a caller that states a single reason says, which is the one
/// a read that stops at its first problem would have met.
#[derive(Debug, Default)]
pub struct Refusals {
    refused: Vec<FieldRefusal>,
}

impl Refusals {
    /// What `outcome` read for the field labelled `field`. When it does not
    /// read, the refusal is kept and the type's default stands in, only so
    /// the rest of the draft can be read: nothing built from it is handed
    /// out while a refusal is kept.
    pub fn read<T: Default>(&mut self, field: &'static str, outcome: Result<T, String>) -> T {
        outcome.unwrap_or_else(|reason| {
            self.refuse(field, reason);
            T::default()
        })
    }

    /// [`Self::read`] for a type with no default: `fallback` stands in.
    pub fn read_or<T>(
        &mut self,
        field: &'static str,
        outcome: Result<T, String>,
        fallback: T,
    ) -> T {
        outcome.unwrap_or_else(|reason| {
            self.refuse(field, reason);
            fallback
        })
    }

    /// Keep `outcome`'s refusal, if it has one, for the field labelled
    /// `field`.
    pub fn check(&mut self, field: &'static str, outcome: Result<(), String>) {
        if let Err(reason) = outcome {
            self.refuse(field, reason);
        }
    }

    /// Refuse the field labelled `field`, unless it is refused already.
    pub fn refuse(&mut self, field: &'static str, reason: impl Into<String>) {
        if !self.holds(field) {
            self.refused.push(FieldRefusal::at(field, reason));
        }
    }

    /// Refuse the settings together, for what no one field holds.
    pub fn refuse_whole(&mut self, reason: impl Into<String>) {
        self.refused.push(FieldRefusal::whole(reason));
    }

    /// Keep each of `refusals`, as [`Self::refuse`] would.
    pub fn extend(&mut self, refusals: impl IntoIterator<Item = FieldRefusal>) {
        for refusal in refusals {
            match refusal.field {
                Some(field) => self.refuse(field, refusal.reason),
                None => self.refused.push(refusal),
            }
        }
    }

    /// Whether the field labelled `field` is refused.
    #[must_use]
    pub fn holds(&self, field: &str) -> bool {
        self.refused
            .iter()
            .any(|refusal| refusal.field == Some(field))
    }

    /// Whether every one of `fields` reads, so a rule comparing them can be
    /// checked.
    #[must_use]
    pub fn reads(&self, fields: &[&str]) -> bool {
        !fields.iter().any(|field| self.holds(field))
    }

    /// Whether nothing is refused.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.refused.is_empty()
    }

    /// Every refusal kept, in the order the fields were read.
    #[must_use]
    pub fn into_vec(self) -> Vec<FieldRefusal> {
        self.refused
    }

    /// `value` when nothing was refused, else every refusal kept.
    pub fn finish<T>(self, value: T) -> Result<T, Vec<FieldRefusal>> {
        if self.refused.is_empty() {
            Ok(value)
        } else {
            Err(self.refused)
        }
    }

    /// `value` when nothing was refused, else the first refusal's sentence:
    /// what a caller that states one reason says.
    pub fn first<T>(self, value: T) -> Result<T, String> {
        self.finish(value).map_err(first_reason)
    }
}

/// The first of `refusals`' sentences: what a caller that states one reason
/// says.
#[must_use]
pub fn first_reason(refusals: Vec<FieldRefusal>) -> String {
    refusals
        .into_iter()
        .next()
        .map(|refusal| refusal.reason)
        .unwrap_or_default()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Each wrong field is refused once, in the order read, and a rule
    /// comparing two fields waits until both read.
    #[test]
    fn each_field_is_refused_once_and_comparisons_wait_for_their_fields() {
        let mut refused = Refusals::default();
        let start: f64 = refused.read("Start", Err("Start does not read".to_owned()));
        let stop: f64 = refused.read("Stop", Ok(1.0));
        if refused.reads(&["Start", "Stop"]) && stop < start {
            refused.refuse("Stop", "Stop must not be below Start");
        }
        refused.refuse("Start", "a later rule");
        refused.refuse_whole("together");
        assert_eq!(
            refused.into_vec(),
            vec![
                FieldRefusal::at("Start", "Start does not read"),
                FieldRefusal::whole("together"),
            ]
        );
    }
}
