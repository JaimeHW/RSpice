//! An unbroken row of turns and flips of one selection.
//!
//! A turn lays the wires of what it turns around the part as it then stands.
//! Laid again from there by the next turn they would wind round the part, so
//! every turn of a row starts from the drawing as it stood before the first:
//! four quarter turns give that drawing back, and two lay the wires of one
//! half turn. Any other edit, or another selection, ends the row.

use crate::state::{Point, SchematicState, Selection};
use rspice_design::schematic::component_edit::SelectionTransform;
use rspice_design::schematic::history::SchematicSnapshot;

#[derive(Debug, Clone)]
pub struct TurnRow {
    /// The drawing, and what was selected in it, before the first turn.
    before: SchematicSnapshot,
    selection: Selection,
    pivot: Point,
    /// Where the row has led, so that a turn after an undo goes on from there.
    stands: Vec<Stand>,
}

#[derive(Debug, Clone)]
struct Stand {
    /// The name the history gave the drawing.
    state: u64,
    selection: Selection,
    /// The turns that lead here from the drawing before the first.
    turns: Vec<SelectionTransform>,
}

impl SchematicState {
    /// The row of turns that left the drawing and the selection as they are,
    /// and the turns that led here.
    fn standing_in_turn_row(&self) -> Option<(&TurnRow, &Stand)> {
        let row = self.session.turn_row.as_deref()?;
        let state = self.design.history_state()?;
        let selection = &self.session.editor.selection;
        let mut stands = row.stands.iter().rev();
        let stand = stands.find(|stand| stand.state == state && stand.selection == *selection)?;
        Some((row, stand))
    }

    /// The point the selection was last turned about, while nothing but turns
    /// has changed the drawing since.
    pub fn turn_row_pivot(&self) -> Option<Point> {
        self.standing_in_turn_row().map(|(row, _)| row.pivot)
    }

    /// Begin `turn` within the pending operation. The drawing goes back to
    /// where its row of turns began, or a row about `pivot` begins here.
    /// Returns the turns to make from there, `turn` the last of them; none
    /// where together they turn nothing.
    pub fn begin_turn(
        &mut self,
        turn: SelectionTransform,
        pivot: Point,
    ) -> Vec<SelectionTransform> {
        let Some((row, stand)) = self.standing_in_turn_row() else {
            self.session.turn_row = Some(Box::new(TurnRow {
                before: SchematicSnapshot::capture(self.design.document()),
                selection: self.session.editor.selection.clone(),
                pivot,
                stands: Vec::new(),
            }));
            return vec![turn];
        };
        let turns = followed_by(&stand.turns, turn);
        let selection = row.selection.clone();
        if let Some(row) = self.session.turn_row.take() {
            self.apply_snapshot(&row.before);
            self.session.turn_row = Some(row);
        }
        self.session.editor.selection = selection;
        turns
    }

    /// Record that `turns`, which [`Self::begin_turn`] gave, led to the
    /// drawing as it stands.
    pub fn end_turn(&mut self, turns: Vec<SelectionTransform>) {
        let selection = self.session.editor.selection.clone();
        let Some(state) = self.design.history_state() else {
            self.session.turn_row = None;
            return;
        };
        if let Some(row) = &mut self.session.turn_row {
            row.stands.push(Stand {
                state,
                selection,
                turns,
            });
        }
    }
}

/// `turns` and then `turn`, without those that come round to where the row
/// stood before them. There are eight ways to stand, so the row stays short.
fn followed_by(turns: &[SelectionTransform], turn: SelectionTransform) -> Vec<SelectionTransform> {
    let mut row = turns.to_vec();
    row.push(turn);
    let stands = |turns: &[SelectionTransform]| {
        [Point::new(1, 0), Point::new(0, 1)].map(|corner| {
            let turns = turns.iter();
            turns.fold(corner, |at, turn| turn.apply(at, Point::origin()))
        })
    };
    let end = stands(&row);
    if let Some(same) = (0..row.len()).find(|&count| stands(&row[..count]) == end) {
        row.truncate(same);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use SelectionTransform::{
        MirrorHorizontal, MirrorVertical, RotateClockwise, RotateCounterClockwise,
    };

    #[test]
    fn turns_that_come_round_leave_the_row() {
        let row = |turns: &[SelectionTransform]| {
            let turns = turns.iter();
            turns.fold(Vec::new(), |row, turn| followed_by(&row, *turn))
        };
        let quarter = [RotateClockwise];
        assert_eq!(row(&[RotateClockwise; 2]), [RotateClockwise; 2]);
        assert_eq!(row(&[RotateClockwise; 4]), []);
        assert_eq!(row(&[RotateClockwise; 5]), quarter);
        assert_eq!(row(&[RotateClockwise, RotateCounterClockwise]), []);
        assert_eq!(
            row(&[RotateClockwise, MirrorVertical, MirrorVertical]),
            quarter
        );
        assert_eq!(
            row(&[
                MirrorHorizontal,
                MirrorVertical,
                MirrorHorizontal,
                MirrorVertical
            ]),
            []
        );
    }
}
