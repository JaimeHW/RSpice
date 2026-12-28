//! The columns of a details-pane table: every row of a column printed at one
//! precision, the sheet's resolution, with the column's unit and decade
//! stated once in its head, and each column as wide as its widest words, so
//! no value is ever cut short.

use std::collections::HashMap;
use std::sync::Arc;

use egui::Ui;
use rspice_results::number_format::unit_takes_prefix;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens;
use rspice_ui_kit::widgets::table::{
    Align, CELL_PAD, Cell, Column, SORT_MARK_ROOM, TABLE_EDGE_INSET,
};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

/// A level in a details table to the hundredth of a decibel, an analyser's
/// marker resolution, and a phase to the hundredth of a degree.
pub(crate) const HUNDREDTH: f64 = 0.01;

/// The SI prefixes, yocto to yotta, three decades apart.
const PREFIXES: [&str; 17] = [
    "y", "z", "a", "f", "p", "n", "µ", "m", "", "k", "M", "G", "T", "P", "E", "Z", "Y",
];

/// The decimals an `f64` holds: no step finer than this prints a digit that
/// means anything.
const MOST_DECIMALS: usize = 15;

/// One column's values as printed, and the unit its head states.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Printed {
    /// The unit in the decade the column is printed in: `kHz`, `dBc`.
    pub unit: String,
    /// Each value at the column's one precision; `None` where the row has
    /// no value to print.
    pub cells: Vec<Option<String>>,
}

/// The decade step at or under `resolution`: the place a value known to
/// `resolution` is printed to, 10 Hz for a 50 Hz bin.
pub(crate) fn decade_step(resolution: f64) -> f64 {
    if resolution.is_finite() && resolution > 0.0 {
        10f64.powf(resolution.log10().floor())
    } else {
        f64::NAN
    }
}

/// The step that prints `digits` significant digits of the largest of
/// `values`: the resolution of a column whose values carry no resolution of
/// their own, a magnitude read off a coefficient.
pub(crate) fn significant_step(values: &[Option<f64>], digits: usize) -> f64 {
    let largest = largest(values);
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let digits = digits.max(1) as i32;
    if largest > 0.0 {
        10f64.powi(largest.log10().floor() as i32 - digits + 1)
    } else {
        f64::NAN
    }
}

fn largest(values: &[Option<f64>]) -> f64 {
    values
        .iter()
        .flatten()
        .filter(|value| value.is_finite())
        .fold(0.0_f64, |largest, value| largest.max(value.abs()))
}

/// `values` in `unit` printed to `step`: in the decade of the largest of
/// them when the unit takes a prefix, each rounded to the step and printed
/// at the fewest decimals that print every value of the column at it, so a
/// column of 2000, 3000 and 4000 Hz to 10 Hz reads 2, 3 and 4 kHz and one of
/// 2100, 3150 and 4200 Hz reads 2.10, 3.15 and 4.20 kHz.
pub(crate) fn at_resolution(values: &[Option<f64>], step: f64, unit: &str) -> Printed {
    let largest = largest(values);
    let (scale, prefix) = if unit_takes_prefix(unit) && largest > 0.0 {
        #[allow(clippy::cast_possible_truncation)]
        let exponent = ((largest.log10() / 3.0).floor() as i32).clamp(-8, 8);
        #[allow(clippy::cast_sign_loss)]
        (10f64.powi(3 * exponent), PREFIXES[(exponent + 8) as usize])
    } else {
        (1.0, "")
    };
    let step = step / scale;
    let rounded = values
        .iter()
        .map(|value| {
            value.filter(|value| value.is_finite()).map(|value| {
                if step.is_finite() && step > 0.0 {
                    (value / scale / step).round() * step
                } else {
                    value / scale
                }
            })
        })
        .collect::<Vec<_>>();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let most = if step.is_finite() && step > 0.0 {
        ((-step.log10()).ceil().max(0.0) as usize).min(MOST_DECIMALS)
    } else {
        MOST_DECIMALS
    };
    let tolerance = if step.is_finite() && step > 0.0 {
        step * 1.0e-6
    } else {
        0.0
    };
    let decimals = (0..=most)
        .find(|&decimals| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
            let place = 10f64.powi(decimals as i32);
            rounded
                .iter()
                .flatten()
                .all(|value| ((value * place).round() / place - value).abs() <= tolerance)
        })
        .unwrap_or(most);
    Printed {
        unit: format!("{prefix}{unit}"),
        cells: rounded
            .into_iter()
            .map(|value| value.map(|value| plain(value, decimals)))
            .collect(),
    }
}

/// Frequencies in hertz through the reader's frequency presentation, to
/// `step` hertz: [`at_resolution`] in the unit the plot's axis reads.
pub(crate) fn frequencies(
    values: &[f64],
    step: f64,
    policy: &QuantityPresentationPolicy,
) -> Printed {
    let (scale, offset, unit) = policy.frequency_axis_transform();
    let shown = values
        .iter()
        .map(|value| Some(value * scale + offset))
        .collect::<Vec<_>>();
    at_resolution(&shown, step * scale.abs(), unit)
}

/// `value` at `decimals`, with a true minus, and unsigned when it rounds to
/// zero.
fn plain(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    match text.strip_prefix('-') {
        Some(magnitude) if magnitude.chars().all(|c| c == '0' || c == '.') => magnitude.to_owned(),
        Some(magnitude) => format!("\u{2212}{magnitude}"),
        None => text,
    }
}

/// One column of a details table before it is sized: its head, what the
/// head says on hover, where its words sit, and every cell's words with
/// whether they are a number, set in mono.
#[derive(Clone)]
pub(crate) struct Fitting {
    pub head: String,
    pub tooltip: Option<String>,
    pub align: Align,
    pub cells: Vec<(String, bool)>,
}

/// The columns, each as wide as its widest words, its head with room for a
/// sort mark or its widest cell, padded as the table pads it: the outer
/// columns to the panel inset, the rest to the cell pad either side. Each
/// takes a share of the width the pane leaves over, so the table runs the
/// pane's width and no column is cut short.
pub(crate) fn fitted(ui: &Ui, columns: Vec<Fitting>) -> Vec<Column> {
    let widths = fitted_widths(ui, &columns);
    columns
        .into_iter()
        .zip(widths)
        .map(|(column, width)| {
            let fitted = Column::name(column.head, width).align(column.align);
            match column.tooltip {
                Some(tooltip) => fitted.tooltip(tooltip),
                None => fitted,
            }
        })
        .collect()
}

/// The columns `heads` name, fitted to the words of `rows`: each head with
/// where its words sit and whether they are set in mono.
pub(crate) fn fitted_to(ui: &Ui, heads: &[(&str, Align, bool)], rows: &[Vec<Cell>]) -> Vec<Column> {
    fitted(
        ui,
        heads
            .iter()
            .enumerate()
            .map(|(column, &(head, align, mono))| Fitting {
                head: head.to_owned(),
                tooltip: None,
                align,
                cells: rows
                    .iter()
                    .filter_map(|cells| cells.get(column))
                    .map(|cell| (cell.text.clone(), mono))
                    .collect(),
            })
            .collect(),
    )
}

/// The widest cells of each column of a table, each with whether it is set in
/// mono: all a column has to hold to be fitted to every one of its rows.
pub(crate) type WidestCells = Arc<Vec<Vec<(String, bool)>>>;

/// How many of a column's cells are laid out to fit it. They are picked by
/// the widths of their characters, so more than one is kept in case the text
/// layout sets a runner-up a hair wider.
const WIDEST_KEPT: usize = 4;

/// The widest cells of each column of a table of `rows` rows, whose columns
/// are set in mono or not as `mono` says.
///
/// Every row is made for it once, and what it found is kept under `salt`
/// while `revision` holds, so a frame that shows a table it has shown makes
/// only the rows in view. `revision` has to change with everything the words
/// are made from: the result, the reader's digits and units, the order. The
/// cells are laid out afresh by whoever fits a column to them, so the size
/// of the text is no part of it.
pub(crate) fn widest_cells(
    ui: &Ui,
    salt: &str,
    revision: u64,
    mono: &[bool],
    rows: usize,
    row: impl Fn(usize) -> Vec<Cell>,
) -> WidestCells {
    let id = ui.id().with(("rspice.results.table-widest", salt));
    if let Some((held, widest)) = ui.data(|data| data.get_temp::<(u64, WidestCells)>(id))
        && held == revision
    {
        return widest;
    }
    let mut glyphs: HashMap<(bool, char), f32> = HashMap::new();
    let mut width = |text: &str, mono: bool| -> f32 {
        text.chars()
            .map(|glyph| {
                *glyphs.entry((mono, glyph)).or_insert_with(|| {
                    ui.fonts_mut(|fonts| fonts.glyph_width(&cell_font(mono), glyph))
                })
            })
            .sum()
    };
    let mut widest: Vec<Vec<(f32, String)>> = vec![Vec::new(); mono.len()];
    for index in 0..rows {
        for ((kept, &mono), cell) in widest.iter_mut().zip(mono).zip(row(index)) {
            let width = width(&cell.text, mono);
            let place = kept.partition_point(|(other, _)| *other >= width);
            if place == WIDEST_KEPT || kept.iter().any(|(_, text)| *text == cell.text) {
                continue;
            }
            kept.insert(place, (width, cell.text));
            kept.truncate(WIDEST_KEPT);
        }
    }
    let widest: WidestCells = Arc::new(
        widest
            .into_iter()
            .zip(mono)
            .map(|(kept, &mono)| kept.into_iter().map(|(_, text)| (text, mono)).collect())
            .collect(),
    );
    ui.data_mut(|data| data.insert_temp(id, (revision, Arc::clone(&widest))));
    widest
}

/// The columns `heads` name, fitted to every one of a table's `rows` rows,
/// each made by `row` once while `revision` holds; see [`widest_cells`].
pub(crate) fn fitted_rows(
    ui: &Ui,
    (salt, revision): (&str, u64),
    heads: &[(&str, Align, bool)],
    rows: usize,
    row: impl Fn(usize) -> Vec<Cell>,
) -> Vec<Column> {
    let mono: Vec<bool> = heads.iter().map(|(_, _, mono)| *mono).collect();
    let widest = widest_cells(ui, salt, revision, &mono, rows, row);
    fitted(
        ui,
        heads
            .iter()
            .zip(widest.iter())
            .map(|(&(head, align, _), cells)| Fitting {
                head: head.to_owned(),
                tooltip: None,
                align,
                cells: cells.clone(),
            })
            .collect(),
    )
}

/// The face a cell's words are set in: mono for a number.
fn cell_font(mono: bool) -> egui::FontId {
    if mono {
        theme::mono(tokens::FS_0, FontWeight::Regular)
    } else {
        theme::sans(tokens::FS_0, FontWeight::Regular)
    }
}

/// How wide each of `columns` is fitted: its head with room for a sort mark
/// or its widest cell, padded as the table pads it.
pub(crate) fn fitted_widths(ui: &Ui, columns: &[Fitting]) -> Vec<f32> {
    let width = |text: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let count = columns.len();
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let head =
                width(&column.head, theme::sans(tokens::FS_0, FontWeight::Medium)) + SORT_MARK_ROOM;
            let widest = column
                .cells
                .iter()
                .map(|(text, number)| width(text, cell_font(*number)))
                .fold(head, f32::max);
            let left = if index == 0 {
                TABLE_EDGE_INSET
            } else {
                CELL_PAD
            };
            let right = if index + 1 == count {
                TABLE_EDGE_INSET
            } else {
                CELL_PAD
            };
            widest.ceil() + left + right
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// A table's rows are made once to find how wide its columns are, and
    /// again only when they change; the widest is told by its glyphs, not by
    /// how many there are.
    #[test]
    fn a_table_is_measured_once_for_as_long_as_its_rows_hold() {
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let made = std::cell::Cell::new(0);
        let words = |index: usize| match index {
            700 => "WWWWWW".to_owned(),
            900 => "iiiiiiii".to_owned(),
            _ => format!("n{index}"),
        };
        let widest_at = |revision: u64| {
            let mut found = None;
            let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
                found = Some(widest_cells(
                    ui,
                    "test",
                    revision,
                    &[false],
                    1_000,
                    |index| {
                        made.set(made.get() + 1);
                        vec![Cell::text(words(index))]
                    },
                ));
            });
            found.expect("the frame ran")
        };
        let widest = widest_at(1);
        assert_eq!(widest[0][0], ("WWWWWW".to_owned(), false));
        assert_eq!(widest[0].len(), WIDEST_KEPT);
        let once = made.get();
        assert_eq!(once % 1_000, 0);
        for _ in 0..3 {
            assert_eq!(widest_at(1), widest);
        }
        assert_eq!(made.get(), once, "a held table's rows were made again");
        widest_at(2);
        assert!(made.get() > once);
    }

    /// Every row of a column prints at one precision, the fewest decimals
    /// that print each value to the step, in the decade of the largest.
    #[test]
    fn a_column_prints_every_row_at_one_precision() {
        let column = |values: &[f64], step, unit| {
            at_resolution(
                &values.iter().copied().map(Some).collect::<Vec<_>>(),
                step,
                unit,
            )
        };
        let harmonics = column(&[2000.0003, 3000.0, 4000.0], 10.0, "Hz");
        assert_eq!(harmonics.unit, "kHz");
        assert_eq!(
            harmonics.cells,
            [Some("2".into()), Some("3".into()), Some("4".into())]
        );
        let between = column(&[2100.0, 3150.0, 4200.0], 10.0, "Hz");
        assert_eq!(
            between.cells,
            [
                Some("2.10".into()),
                Some("3.15".into()),
                Some("4.20".into())
            ]
        );
        let levels = column(&[-40.000_01, -52.041_2, -184.831_7], HUNDREDTH, "dBc");
        assert_eq!(levels.unit, "dBc");
        assert_eq!(
            levels.cells,
            [
                Some("\u{2212}40.00".into()),
                Some("\u{2212}52.04".into()),
                Some("\u{2212}184.83".into())
            ]
        );
        let whole = column(&[-6.0, 0.0, -0.001], HUNDREDTH, "dBV");
        assert_eq!(
            whole.cells,
            [Some("\u{2212}6".into()), Some("0".into()), Some("0".into())]
        );
        assert_eq!(decade_step(50.0), 10.0);
        assert_eq!(decade_step(128.2), 100.0);
    }
}
