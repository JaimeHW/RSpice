//! The run set's points as a table a reader ticks: one row per point, with
//! its number, the named corner it belongs to and its value on every axis,
//! narrowed by what is typed in its filter. Run at picks an analysis's
//! points from it, and the Corners & sweeps page can show the same rows.

use crate::ui::widgets::CheckState;
use crate::ui::widgets::table::{
    Align as ColumnAlign, Cell, Column, DataTable, RowKey, TableState, fitted_standard_width,
};
use egui::Ui;
use rspice_simulation_contract::run_set::{
    self, RunSetDimension, RunSetDimensionKind, RunSetPoint, RunSetState, RunSetValue,
};

/// One point of the run set, as its row shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointRow {
    /// The point's stable identity: what a choice of points stores.
    pub key: String,
    /// Its place in the run set's order, from 1.
    pub number: usize,
    /// The named corner the point belongs to.
    pub corner: Option<String>,
    /// Its value on each axis, in the order of [`PointTable::axes`].
    pub values: Vec<String>,
}

/// One axis of the run set, as its column's head names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointAxis {
    pub name: String,
    /// Whether its values are numbers, which stand on the column's right.
    pub numeric: bool,
}

/// The run set's points, over the axes they spread across.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PointTable {
    pub axes: Vec<PointAxis>,
    pub rows: Vec<PointRow>,
}

impl PointTable {
    /// Every point the run set resolves, in its own order.
    #[must_use]
    pub fn of(state: &RunSetState) -> Self {
        let points = run_set::resolve(state).unwrap_or_default();
        Self::from_points(&points)
    }

    /// The table of points already resolved.
    #[must_use]
    pub fn from_points(points: &[RunSetPoint<'_>]) -> Self {
        let axes = points
            .first()
            .map(|point| {
                point
                    .coordinates
                    .iter()
                    .map(|(dimension, _)| PointAxis {
                        name: dimension.name.clone(),
                        numeric: dimension.target.kind() != RunSetDimensionKind::ProcessSection,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rows = points
            .iter()
            .enumerate()
            .map(|(index, point)| PointRow {
                key: point.point_key(),
                number: index + 1,
                corner: corner_name(point),
                values: point
                    .coordinates
                    .iter()
                    .map(|(dimension, value)| axis_value(dimension, value))
                    .collect(),
            })
            .collect();
        Self { axes, rows }
    }

    /// The rows `query` picks, by position: a point whose corner's name or
    /// one of whose values holds the typed text, ignoring case ("125" picks
    /// the 125 °C points; a corner's name, that corner's). An empty query
    /// picks every row.
    #[must_use]
    pub fn matching(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                query.is_empty()
                    || row
                        .corner
                        .iter()
                        .chain(&row.values)
                        .any(|text| text.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }
}

/// The name of the corner that made a point; None for a swept combination.
fn corner_name(point: &RunSetPoint<'_>) -> Option<String> {
    point.corner.map(|corner| corner.name.clone())
}

/// A value as its axis's column shows it: the text it was written as, with
/// the axis's unit when the text does not carry one.
fn axis_value(dimension: &RunSetDimension, value: &RunSetValue) -> String {
    match dimension.unit() {
        Some(unit) if !value.lexical.ends_with(unit) => format!("{} {unit}", value.lexical),
        _ => value.lexical.clone(),
    }
}

/// The table of the rows `shown`, each with a box ticked while `ticked`
/// holds its point, `max_height` tall at most before it scrolls. A box
/// pressed, or the head's box pressed for every row shown, changes
/// `ticked`, which keeps the run set's order. Whether it changed.
pub fn tick_table(
    ui: &mut Ui,
    id: &str,
    table: &PointTable,
    shown: &[usize],
    ticked: &mut Vec<String>,
    max_height: f32,
) -> bool {
    let state_id = egui::Id::new(id).with("state");
    let mut state = ui
        .data_mut(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    // A Corner column only where the run set names corners: without one
    // it would be a column of dashes. Read off every row, not the rows
    // shown, so a filter does not take it away.
    let corners = table.rows.iter().any(|row| row.corner.is_some());
    let first_axis = if corners { 2 } else { 1 };
    let cells = |row: &PointRow| {
        let mut cells = vec![Cell::text(row.number.to_string()).check(ticked.contains(&row.key))];
        if corners {
            cells.push(
                row.corner
                    .as_deref()
                    .map_or_else(|| Cell::faint("\u{2013}"), Cell::text),
            );
        }
        cells.extend(row.values.iter().map(Cell::text));
        cells
    };
    let rows = shown
        .iter()
        .filter_map(|index| table.rows.get(*index))
        .collect::<Vec<_>>();
    let laid = rows.iter().map(|row| cells(row)).collect::<Vec<_>>();
    let fitted = |head: &str, column: usize| {
        fitted_standard_width(ui, head, laid.iter().map(|cells| &cells[column]))
    };
    let on = rows.iter().filter(|row| ticked.contains(&row.key)).count();
    // The head's box stands where the rows' boxes do, so the head's word
    // needs a box's room beside it too: what a box adds to a cell.
    let measured = |cell: Cell| fitted_standard_width(ui, "", [&cell]);
    let sample = "Point Point Point";
    let box_room = measured(Cell::text(sample).check(false)) - measured(Cell::text(sample));
    let point_width = fitted("Point", 0) + box_room;
    // The corner's name takes the width left over; without corners the
    // point's number does, which keeps the values at the table's right.
    let point = if corners {
        Column::words("Point", point_width)
    } else {
        Column::name("Point", point_width)
    };
    let mut columns = vec![point.checks(CheckState::of(on, rows.len())).unsortable()];
    if corners {
        columns.push(Column::name("Corner", fitted("Corner", 1)).unsortable());
    }
    for (index, axis) in table.axes.iter().enumerate() {
        let column =
            Column::words(axis.name.clone(), fitted(&axis.name, index + first_axis)).unsortable();
        columns.push(if axis.numeric {
            column.align(ColumnAlign::Right)
        } else {
            column
        });
    }
    let keys = rows
        .iter()
        .map(|row| RowKey::Text(row.key.clone()))
        .collect::<Vec<_>>();
    let response = DataTable::new(id, &columns, rows.len())
        .state(&mut state)
        .keys(&keys)
        .standard_rows()
        .max_height(max_height)
        .show(ui, |index| laid[index].clone());
    ui.data_mut(|data| data.insert_temp(state_id, state));
    let mut chosen = ticked.clone();
    if let Some((index, on)) = response.checked
        && let Some(row) = rows.get(index)
    {
        chosen.retain(|key| *key != row.key);
        if on {
            chosen.push(row.key.clone());
        }
    }
    if let Some((_, on)) = response.checked_all {
        chosen.retain(|key| !rows.iter().any(|row| row.key == *key));
        if on {
            chosen.extend(rows.iter().map(|row| row.key.clone()));
        }
    }
    if chosen == *ticked {
        return false;
    }
    // In the run set's order, whatever order they were ticked in.
    *ticked = table
        .rows
        .iter()
        .filter(|row| chosen.contains(&row.key))
        .map(|row| row.key.clone())
        .collect();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetAction, dispatch};

    fn axis(state: &RunSetState, kind: RunSetDimensionKind) -> String {
        state
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == kind)
            .map(|dimension| dimension.id.clone())
            .expect("the run set declares the axis")
    }

    fn apply(state: &mut RunSetState, action: RunSetAction) {
        let transaction = dispatch(state, action);
        assert!(transaction.was_adopted(), "{:?}", transaction.receipt);
    }

    /// A run set of 200 points: twenty temperatures from 30 °C to 125 °C
    /// against ten supplies from 0.9 V to 1.8 V.
    fn two_hundred_points() -> RunSetState {
        let mut state = RunSetState::default();
        for kind in [
            RunSetDimensionKind::Temperature,
            RunSetDimensionKind::Supply,
        ] {
            apply(&mut state, RunSetAction::AddDimension(kind));
        }
        if let Some(supply) = state
            .dimensions
            .iter_mut()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        {
            supply.target = AxisTarget::Supply {
                sources: vec!["VDD".to_owned()],
            };
        }
        let temperatures = (0..20)
            .map(|step| (30 + 5 * step).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let supplies = (0..10)
            .map(|step| format!("{:.1}", 0.9 + 0.1 * f64::from(step)))
            .collect::<Vec<_>>()
            .join("\n");
        let id = axis(&state, RunSetDimensionKind::Temperature);
        apply(
            &mut state,
            RunSetAction::SetValues {
                id,
                text: temperatures,
            },
        );
        let id = axis(&state, RunSetDimensionKind::Supply);
        apply(&mut state, RunSetAction::SetValues { id, text: supplies });
        state
    }

    /// Two hundred points are a table of two hundred rows, and a value
    /// typed in the filter picks the points at that value, on whichever
    /// axis it stands.
    #[test]
    fn a_value_typed_in_the_filter_picks_the_points_at_it_among_two_hundred() {
        let table = PointTable::of(&two_hundred_points());
        assert_eq!(table.rows.len(), 200);

        let hot = table.matching("125");
        assert_eq!(hot.len(), 10, "one 125 °C point per supply");
        assert!(
            hot.iter().all(|index| table.rows[*index]
                .values
                .iter()
                .any(|v| v.starts_with("125"))),
            "{hot:?}"
        );
        assert_eq!(
            table.matching("1.4").len(),
            20,
            "one 1.4 V point per temperature"
        );
        assert_eq!(table.matching("").len(), 200);
    }

    /// A named corner's point shows the corner's name, the swept points
    /// show none, and the name typed in the filter picks the corner's point.
    #[test]
    fn a_named_corners_points_show_its_name_and_the_filter_picks_them_by_it() {
        let mut state = two_hundred_points();
        apply(
            &mut state,
            RunSetAction::AddCorner {
                name: "slow_hot".to_owned(),
            },
        );
        let corner = state
            .corners
            .last()
            .expect("the corner was added")
            .id
            .clone();
        for (kind, text) in [
            (RunSetDimensionKind::Temperature, "125"),
            (RunSetDimensionKind::Supply, "0.9"),
        ] {
            let dimension_id = axis(&state, kind);
            apply(
                &mut state,
                RunSetAction::SetCornerValue {
                    id: corner.clone(),
                    dimension_id,
                    text: text.to_owned(),
                },
            );
        }

        let table = PointTable::of(&state);
        assert_eq!(table.rows[0].corner.as_deref(), Some("slow_hot"));
        assert!(
            table.rows[1..].iter().all(|row| row.corner.is_none()),
            "a swept point names no corner"
        );
        assert_eq!(table.matching("SLOW"), [0]);
    }
}
