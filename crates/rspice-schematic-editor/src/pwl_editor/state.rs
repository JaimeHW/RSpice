//! A PWL table being edited in a property sheet: its authored text, the
//! cell open for entry, and what the table keeps between frames.

use std::fmt;
use std::sync::Arc;

use rspice_design::properties::pwl_table::{self, PwlTable};

use crate::points_table::{PointRows, PointsEvent, PointsView, cell_of};

/// What a sheet says of a table with no points.
const EMPTY: &str = "A PWL table needs at least one point.";

/// State for the PWL editor in a property sheet.
#[derive(Debug, Clone, Default)]
pub struct PwlEditorState {
    /// The points as they are written: the table is a view of this text.
    text: String,
    /// Why the run would refuse the points, the first reason.
    pub validation_error: Option<String>,
    /// Unit for values: V, A, or a load's mode unit.
    pub value_unit: String,
    /// The cell open for entry, by its token's slot, and what is typed in it.
    pub(super) open: Option<(usize, String)>,
    pub(super) view: PointsView,
    /// What the table last refused to do, until the points change.
    pub(super) note: Option<String>,
    /// The text read into rows, read again only when the text or the unit
    /// changes.
    rows: Option<Arc<PointRows>>,
}

impl PwlEditorState {
    /// Initialize from PWL data string.
    pub fn from_string(s: &str, value_unit: &str) -> Self {
        let mut state = Self {
            value_unit: value_unit.to_owned(),
            ..Self::default()
        };
        state.set_text(s.to_owned());
        state
    }

    /// The points as they are written.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replace the points, and read them again.
    pub fn set_text(&mut self, text: String) {
        self.validation_error = if PwlTable::parse(&text).is_empty() {
            Some(EMPTY.to_owned())
        } else {
            pwl_table::refusal(&text).map(|problem| problem.message)
        };
        self.text = text;
    }

    /// Write `text` into the cell at `slot`.
    pub fn commit_cell(&mut self, slot: usize, text: &str) {
        let mut table = PwlTable::parse(&self.text);
        if slot / 2 < table.len() {
            table.set(slot / 2, cell_of(slot), text.trim());
            self.set_text(table.text());
        }
    }

    /// The text read into rows.
    pub(super) fn rows(&mut self) -> Arc<PointRows> {
        match &self.rows {
            Some(rows) if rows.text == self.text && rows.unit == self.value_unit => {
                Arc::clone(rows)
            }
            _ => {
                let rows = Arc::new(PointRows::read(&self.text, &self.value_unit));
                self.rows = Some(Arc::clone(&rows));
                rows
            }
        }
    }

    /// Carry out what the reader did to the table. Returns whether the
    /// points changed.
    pub(super) fn apply(&mut self, events: Vec<PointsEvent>) -> bool {
        let mut changed = false;
        for event in events {
            match event {
                PointsEvent::TypeCell { slot, text } => self.open = Some((slot, text)),
                PointsEvent::CommitCell { slot, text } => {
                    self.open = None;
                    self.note = None;
                    let before = self.text.clone();
                    self.commit_cell(slot, &text);
                    changed |= self.text != before;
                }
                PointsEvent::CancelCell => self.open = None,
                PointsEvent::SetPoints(text) => {
                    self.open = None;
                    self.note = None;
                    changed |= text != self.text;
                    self.set_text(text);
                }
                PointsEvent::Refused { reason, .. } => self.note = Some(reason),
                PointsEvent::Said(words) => self.note = Some(words),
                // The sheet has no plot to mark the point on, nothing to
                // import from, and no panel to shift the points with; the
                // copy has gone to the clipboard.
                PointsEvent::SelectPoint(_)
                | PointsEvent::OpenShift
                | PointsEvent::Import
                | PointsEvent::Copy(_) => {}
            }
        }
        changed
    }

    /// Whether the run would take the points.
    pub fn is_valid(&self) -> bool {
        self.validation_error.is_none()
    }
}

impl fmt::Display for PwlEditorState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incomplete_table_keeps_its_text_until_it_is_repaired() {
        let invalid = "0 0 1n";
        let mut state = PwlEditorState::from_string(invalid, "V");

        assert_eq!(state.to_string(), invalid);
        assert!(state.validation_error.is_some());
        assert!(!state.is_valid());

        state.set_text("0 0 1n 1".to_owned());
        assert_eq!(state.rows().table.len(), 2);
        assert!(state.is_valid());
    }

    #[test]
    fn an_invalid_cell_keeps_what_was_typed() {
        let mut state = PwlEditorState::from_string("0 0 1n 1", "V");
        state.commit_cell(3, "1e");

        assert!(state.validation_error.is_some());
        assert_eq!(state.to_string(), "0 0 1n 1e");
    }

    #[test]
    fn editing_one_cell_keeps_every_other_cell_as_it_was_typed() {
        let source = "0 0 1.0000000000000002 0.3333333333333333 2 2";
        let mut state = PwlEditorState::from_string(source, "V");

        state.commit_cell(5, "3.25");

        assert_eq!(
            state.to_string(),
            "0 0 1.0000000000000002 0.3333333333333333 2 3.25"
        );
    }

    #[test]
    fn a_table_with_no_points_is_refused() {
        let state = PwlEditorState::from_string("", "V");

        assert_eq!(state.validation_error.as_deref(), Some(EMPTY));
        assert!(!state.is_valid());
    }

    /// Two points at one time are a vertical step, which the engine plays;
    /// a time that goes back is refused.
    #[test]
    fn a_repeated_time_is_a_step_and_a_backward_one_is_refused() {
        assert!(PwlEditorState::from_string("0 0 1m 0 1m 1", "V").is_valid());
        assert!(!PwlEditorState::from_string("0 0 2m 1 1m 0", "V").is_valid());
    }

    /// PWL rows are times and values, and both are authored with units far
    /// more often than without.
    #[test]
    fn a_row_authored_with_its_units_is_taken() {
        let mut state = PwlEditorState::from_string("0 0 1ns 5V 2ns 0", "V");

        assert!(state.is_valid());
        let rows = state.rows();
        assert_eq!(rows.table.number(1, pwl_table::PointCell::Time), Some(1e-9));
        assert_eq!(rows.table.number(1, pwl_table::PointCell::Level), Some(5.0));
    }
}
