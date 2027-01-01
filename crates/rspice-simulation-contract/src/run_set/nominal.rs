//! The run set's one nominal point.
//!
//! A test uses a value of its own for each thing a row of the run set
//! varies: a variable's value, a source's level on the drawing, the reference
//! temperature, the sections it chooses of a model file. The nominal point is
//! the swept point that holds those values. Each row is decided by itself:
//! where the test's own value is listed on it that is the nominal one, and
//! where it is not the first value listed is. Rows that step together are one
//! choice, so they are decided together.
//!
//! This is the only rule. The point table, the analyses set to run at the
//! nominal point, the model sections looked up at design time and the mark
//! each result carries all read it.

use rspice_vocabulary::product::ModelSections;

use super::points::RunSetPoint;
use super::{RunSetDimension, RunSetState, RunSetValue};

/// What the test uses of the thing one row varies, when no row varies it.
#[derive(Debug, Clone, PartialEq)]
pub enum OwnValue {
    /// A number, in the row's unit.
    Number(f64),
    /// The sections the test chooses of a model file.
    Sections(Vec<String>),
}

impl OwnValue {
    /// Whether `listed` is this value: numbers as numbers, whatever way each
    /// is written, and sections as the set of them that is read.
    fn is(&self, listed: &RunSetValue) -> bool {
        match self {
            Self::Number(own) => listed
                .canonical
                .is_some_and(|listed| same_number(*own, listed)),
            Self::Sections(own) => {
                let holds = |sections: &[String], wanted: &String| {
                    sections
                        .iter()
                        .any(|section| section.eq_ignore_ascii_case(wanted))
                };
                !listed.sections.is_empty()
                    && own.iter().all(|section| holds(&listed.sections, section))
                    && listed.sections.iter().all(|section| holds(own, section))
            }
        }
    }
}

/// Whether two numbers differ by no more than the rounding of reading one
/// from an expression, or from a range's step.
fn same_number(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
}

/// What the test uses of each thing the run set's rows vary, by row. A row
/// that varies something the test gives no one value is not here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnValues(Vec<(String, OwnValue)>);

impl OwnValues {
    fn of(&self, row: &RunSetDimension) -> Option<&OwnValue> {
        self.0
            .iter()
            .find(|(id, _)| *id == row.id)
            .map(|(_, value)| value)
    }
}

impl FromIterator<(String, OwnValue)> for OwnValues {
    /// The own value of each row, by the row's identity.
    fn from_iter<I: IntoIterator<Item = (String, OwnValue)>>(values: I) -> Self {
        Self(values.into_iter().collect())
    }
}

/// The run set's nominal point.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NominalPoint {
    /// The value each switched-on row holds there, by the identities of the
    /// row and the value.
    values: Vec<(String, String)>,
    /// Whether a row there holds a value the test does not use, because the
    /// row does not list the test's own.
    stands_in: bool,
}

impl NominalPoint {
    /// Whether `point` is the nominal one. A named corner's point never is,
    /// even where it holds the same values: a corner is named for being one.
    /// Nor is a trial, which draws values of its own.
    #[must_use]
    pub fn is(&self, point: &RunSetPoint<'_>) -> bool {
        point.corner.is_none()
            && point.trial.is_none()
            && point.coordinates.iter().all(|(row, value)| {
                self.values
                    .iter()
                    .any(|(id, nominal)| *id == row.id && *nominal == value.id)
            })
    }

    /// Whether the point only stands in for the test's own conditions, some
    /// of which the rows do not list. A run without the rows solves at those
    /// conditions, so it is not a solve of this point.
    #[must_use]
    pub const fn stands_in(&self) -> bool {
        self.stands_in
    }

    /// The value `row` holds at the nominal point.
    fn value<'r>(&self, row: &'r RunSetDimension) -> Option<&'r RunSetValue> {
        let (_, nominal) = self.values.iter().find(|(id, _)| *id == row.id)?;
        row.values().iter().find(|value| value.id == *nominal)
    }
}

impl RunSetState {
    /// The nominal point of this run set, for a test that uses `own` of what
    /// the rows vary.
    #[must_use]
    pub fn nominal_point(&self, own: &OwnValues) -> NominalPoint {
        let paired = self.paired_rows();
        let is_own = |row: &RunSetDimension, at: usize| {
            let listed = row.values().get(at);
            listed.is_some_and(RunSetValue::follows_test)
                || own
                    .of(row)
                    .zip(listed)
                    .is_some_and(|(own, listed)| own.is(listed))
        };
        // The step at which every paired row that lists its own value holds
        // it; the first step where there is none.
        let listing = paired
            .iter()
            .filter(|row| (0..row.values().len()).any(|at| is_own(row, at)))
            .collect::<Vec<_>>();
        let steps = paired.first().map_or(0, |row| row.values().len());
        let step = (0..steps)
            .find(|at| listing.iter().all(|row| is_own(row, *at)))
            .unwrap_or(0);
        let mut nominal = NominalPoint::default();
        for row in self.enabled_dimensions() {
            let at = if paired.iter().any(|paired| paired.id == row.id) {
                step
            } else {
                (0..row.values().len())
                    .find(|at| is_own(row, *at))
                    .unwrap_or(0)
            };
            nominal.stands_in |= !is_own(row, at);
            if let Some(value) = row.values().get(at) {
                nominal.values.push((row.id.clone(), value.id.clone()));
            }
        }
        nominal
    }

    /// The sections the nominal point reads of the files the run set's rows
    /// name. Empty where no row names a file, and every file then reads the
    /// test's own choice.
    #[must_use]
    pub fn nominal_sections(&self, own: &OwnValues) -> ModelSections {
        let nominal = self.nominal_point(own);
        let mut sections = ModelSections::chosen();
        for row in self.model_file_rows() {
            let (Some(file), Some(value)) = (row.target.model_file(), nominal.value(row)) else {
                continue;
            };
            // A row left empty reads what the test chooses.
            let read = match own.of(row) {
                Some(OwnValue::Sections(own)) if value.follows_test() => own,
                _ => &value.sections,
            };
            if !read.is_empty() {
                sections = sections.with(file, read);
            }
        }
        sections
    }
}

#[cfg(test)]
mod tests;
