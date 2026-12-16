//! Nested, outermost-first isolines (Verilog-AMS 2.4, §9.21).
//!
//! Each interpolant is linear in its ordinates, including the quadratic
//! and cubic knot solves. A partial in an inner dimension therefore passes
//! through the outer interpolation unchanged. Apply the outer derivative
//! to those interpolated inner partials for a mixed derivative.

use super::lookup_table::{TableView, nearer_lower, spline_knots};
use super::*;

pub(crate) const MAX_DIMENSIONS: usize = 16;

thread_local! {
    /// Only large outer splines need this buffer. Lookup never invokes
    /// user code. Recursion takes disjoint subslices of the same borrow.
    static SOLVE: std::cell::RefCell<Vec<f64>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct TableGrid {
    pub controls: Vec<TableControl>,
    root: Isoline,
    solve_len: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Isoline {
    Leaf(LookupTable),
    Axis { x: Vec<f64>, lines: Vec<Isoline> },
}

impl TableGrid {
    /// Rows have already been projected to the requested columns, sorted
    /// and deduplicated. At most one branch per distinct prefix.
    pub fn new(rows: &[Vec<f64>], controls: Vec<TableControl>) -> Result<Self, String> {
        let root = Isoline::group(rows, &controls, 0)?;
        let solve_len = root.solve_len(&controls);
        Ok(Self {
            controls,
            root,
            solve_len,
        })
    }

    pub fn evaluate(&self, inputs: &[f64], orders: u32) -> Result<f64, String> {
        if !(2..=MAX_DIMENSIONS).contains(&inputs.len())
            || inputs.len() != self.controls.len()
            || (u64::from(orders) >> (2 * inputs.len())) != 0
        {
            return Err(
                "$table_model input or derivative count does not match the compiled grid".into(),
            );
        }
        if inputs.iter().any(|x| !x.is_finite()) {
            return Err("$table_model input must be finite".into());
        }
        let evaluate =
            |work: &mut [f64]| self.root.evaluate(&self.controls, inputs, orders, 0, work);
        let value = match self.solve_len {
            0 => evaluate(&mut [])?,
            1..=48 => evaluate(&mut [0.0; 48])?,
            len => SOLVE.with_borrow_mut(|work| {
                // A valid tree with at least two children per branch has
                // fewer than twice as many edges as input rows.
                if len > 6 * (1 << 20) {
                    return Err("invalid $table_model workspace length".into());
                }
                if work.len() < len {
                    work.resize(len, 0.0);
                }
                evaluate(work)
            })?,
        };
        if !value.is_finite() {
            return Err("$table_model interpolation result is not representable".into());
        }
        Ok(value)
    }
}

impl Isoline {
    /// Children run in sequence, so only the largest child workspace is
    /// live together with this axis's ordinates, knots and solve diagonal.
    fn solve_len(&self, controls: &[TableControl]) -> usize {
        let Self::Axis { x, lines } = self else {
            return 0;
        };
        let local = match controls[0].interpolation {
            TableInterpolation::Quadratic | TableInterpolation::Cubic => 3 * x.len(),
            _ => 0,
        };
        local
            + lines
                .iter()
                .map(|line| line.solve_len(&controls[1..]))
                .max()
                .unwrap_or(0)
    }

    fn group(rows: &[Vec<f64>], controls: &[TableControl], axis: usize) -> Result<Self, String> {
        let x: Vec<_> = rows
            .chunk_by(|a, b| a[axis] == b[axis])
            .map(|group| group[0][axis])
            .collect();
        if x.len() < 2 {
            let prefix = rows.first().map_or(&[][..], |row| &row[..axis]);
            return Err(format!(
                "$table_model axis {} at {prefix:?} requires at least two distinct points, found {}",
                axis + 1,
                x.len()
            ));
        }
        if axis + 1 == controls.len() {
            let y = rows.iter().map(|row| row[axis + 1]).collect();
            return Ok(Self::Leaf(
                LookupTable::from_data(x, y).with_control(controls[axis]),
            ));
        }
        let lines = rows
            .chunk_by(|a, b| a[axis] == b[axis])
            .map(|group| Self::group(group, controls, axis + 1))
            .collect::<Result<_, _>>()?;
        Ok(Self::Axis { x, lines })
    }

    fn evaluate(
        &self,
        controls: &[TableControl],
        inputs: &[f64],
        orders: u32,
        axis: usize,
        work: &mut [f64],
    ) -> Result<f64, String> {
        let input = inputs[axis];
        let order = orders & 3;
        let apply = |view: TableView<'_>| {
            let derivative = match order {
                1 => Some(TableDerivative::First),
                2 => Some(TableDerivative::Second),
                3 => Some(TableDerivative::Third),
                _ => None,
            };
            match derivative {
                Some(d) => view.apply_table_derivative(input, 1.0, d),
                None => view.evaluate(input),
            }
            .map_err(|err| format!("{err} on axis {}", axis + 1))
        };
        let (x, lines) = match self {
            Self::Leaf(row)
                if axis + 1 == inputs.len()
                    && row.len() >= 2
                    && row.len() == row.y_data.len()
                    && (!matches!(
                        row.control.interpolation,
                        TableInterpolation::Cubic | TableInterpolation::Quadratic
                    ) || row.len() == row.knots.len()) =>
            {
                return apply(row.view());
            }
            Self::Axis { x, lines }
                if axis + 1 < inputs.len() && x.len() >= 2 && lines.len() == x.len() =>
            {
                (x, lines)
            }
            _ => return Err(format!("invalid $table_model data on axis {}", axis + 1)),
        };
        let child = |i: usize, tail: &mut [f64]| {
            lines[i].evaluate(controls, inputs, orders >> 2, axis + 1, tail)
        };
        let control = controls[axis];
        let last = x.len() - 1;
        let outside = if input < x[0] {
            Some((0, control.below))
        } else if input > x[last] {
            Some((last, control.above))
        } else {
            None
        };
        if let Some((index, end)) = outside {
            match end {
                TableExtrapolation::Error => {
                    let err = TableRangeError {
                        input,
                        first: x[0],
                        last: x[last],
                    };
                    return Err(format!("{err} on axis {}", axis + 1));
                }
                TableExtrapolation::Clamp => {
                    let value = child(index, work)?;
                    return Ok(if order == 0 { value } else { 0.0 });
                }
                TableExtrapolation::Linear => {}
            }
        }
        // A linear interval references only its two children. A nearest
        // lookup references only one. Unrelated grids may have different
        // extents, so evaluating all children can cause spurious E errors.
        match control.interpolation {
            TableInterpolation::Discrete | TableInterpolation::Linear => {
                let i = x.partition_point(|&v| v <= input).clamp(1, last) - 1;
                if control.interpolation == TableInterpolation::Discrete {
                    let k = if nearer_lower(input, x[i], x[i + 1]) {
                        i
                    } else {
                        i + 1
                    };
                    let value = child(k, work)?;
                    return Ok(if order == 0 { value } else { 0.0 });
                }
                // At an exact knot the value and inner partials depend
                // on that line alone. An outer derivative still needs
                // both lines of the selected interval, including at knots.
                if order == 0 {
                    if input == x[i] {
                        return child(i, work);
                    }
                    if input == x[i + 1] {
                        return child(i + 1, work);
                    }
                }
                let pair = [child(i, work)?, child(i + 1, work)?];
                apply(TableView {
                    x_data: &x[i..=i + 1],
                    y_data: &pair,
                    control,
                    knots: &[],
                })
            }
            TableInterpolation::Quadratic | TableInterpolation::Cubic => {
                let n = x.len();
                let (work, child_work) = work
                    .split_at_mut_checked(3 * n)
                    .ok_or("invalid $table_model spline workspace")?;
                let (y, tail) = work.split_at_mut(n);
                let (knots, scratch) = tail.split_at_mut(n);
                for (i, v) in y.iter_mut().enumerate() {
                    *v = child(i, child_work)?;
                }
                spline_knots(control, x, y, knots, scratch);
                apply(TableView {
                    x_data: x,
                    y_data: y,
                    control,
                    knots,
                })
            }
        }
    }
}
