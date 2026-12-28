//! Where the words of a sheet's printed tables fall: their title, then each
//! table under its own title and header row, running on to as many pages as
//! its rows need, with the header row repeated at the top of every page it
//! runs on to. Nothing is left off and nothing is set over its neighbour.

use super::set_width;
use super::{PLOT_HEIGHT_UM, PLOT_WIDTH_UM};
use crate::sources::SemanticTable;
use rspice_fonts::Role;
use rspice_results::number_format::leaves_prefix_slot_blank;
use serde::{Deserialize, Serialize};

/// A page of tables is the landscape page a plot prints on: it prints on the
/// same paper, so it is laid out to fill it.
pub(crate) const SUMMARY_PAGE_WIDTH_UM: u64 = PLOT_WIDTH_UM.unsigned_abs();
pub(crate) const SUMMARY_PAGE_HEIGHT_UM: u64 = PLOT_HEIGHT_UM.unsigned_abs();
pub(crate) const SUMMARY_MARGIN_UM: u64 = 12_000;
const FOOT_UM: u64 = 8_000;
pub(crate) const SUMMARY_TITLE_UM: u64 = 4_500;
pub(crate) const TABLE_TITLE_UM: u64 = 3_200;
const TABLE_TITLE_LEAD_UM: u64 = 5_000;
/// From a table to the title of the next, which stands nearer its own.
const TABLE_GAP_UM: u64 = 9_000;
const HEADER_UM: u64 = 2_300;
const CELL_UM: u64 = 2_100;
const ROW_UM: u64 = 4_500;
const PAD_UM: u64 = 800;

/// One cell of a laid row: its box across the page and its words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaidCell {
    pub x: u64,
    pub width: u64,
    pub text: String,
    /// Set against the right of its box, as the sheet sets a quantity.
    pub right: bool,
    /// Room kept blank after the words, as the sheet keeps a blank prefix
    /// slot, so `1.000 V` ends its digits where `707.1 mV` does.
    pub slot: u64,
}

/// One thing a page of tables shows, at its height down the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum LaidSummary {
    Title {
        y: u64,
        text: String,
    },
    TableTitle {
        y: u64,
        text: String,
    },
    Row {
        y: u64,
        height: u64,
        /// The size its words set at: a table wider than the page sets
        /// smaller rather than run its words into each other.
        size: u64,
        pad: u64,
        header: bool,
        cells: Vec<LaidCell>,
    },
}

/// What each page shows of `tables`, laid out under `title` on as many pages
/// as they take.
pub(super) fn lay_out_tables(title: &str, tables: &[SemanticTable]) -> Vec<Vec<LaidSummary>> {
    let mut flow = Flow {
        y: SUMMARY_MARGIN_UM,
        pages: vec![vec![LaidSummary::Title {
            y: SUMMARY_MARGIN_UM,
            text: title.to_owned(),
        }]],
    };
    flow.y += 9_000;
    for table in tables {
        flow.table(table);
    }
    flow.pages
}

struct Flow {
    /// Down the current page, the last of `pages`.
    y: u64,
    pages: Vec<Vec<LaidSummary>>,
}

impl Flow {
    /// Set `item`, which takes `height`, on the current page.
    fn set(&mut self, item: LaidSummary, height: u64) {
        if let Some(page) = self.pages.last_mut() {
            page.push(item);
        }
        self.y += height;
    }

    /// Whether `height` more fits above the foot of this page.
    fn fits(&self, height: u64) -> bool {
        self.y + height <= SUMMARY_PAGE_HEIGHT_UM - FOOT_UM
    }

    fn next_page(&mut self) {
        self.pages.push(Vec::new());
        self.y = SUMMARY_MARGIN_UM;
    }

    fn table(&mut self, table: &SemanticTable) {
        let columns = table.columns.len().max(1);
        let available = SUMMARY_PAGE_WIDTH_UM - 2 * SUMMARY_MARGIN_UM;
        let right = (0..columns)
            .map(|column| reads_as_quantity(table, column))
            .collect::<Vec<_>>();
        // One prefix glyph's room after a reading that prints no prefix in a
        // quantity column, as the sheet keeps it.
        let slot = |column: usize, text: &str, size: u64| {
            if right[column] && leaves_prefix_slot_blank(text) {
                set_width(Role::Mono, "m", size)
            } else {
                0
            }
        };
        let natural = (0..columns)
            .map(|column| {
                let header = table.columns.get(column).map_or(0, |heading| {
                    set_width(Role::SansSemibold, heading, HEADER_UM)
                });
                let cells = table
                    .rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| set_width(Role::Mono, cell, CELL_UM) + slot(column, cell, CELL_UM))
                    .max()
                    .unwrap_or(0);
                header.max(cells) + 2 * PAD_UM
            })
            .collect::<Vec<_>>();
        let wanted = natural.iter().sum::<u64>();
        // The columns run the page's width, as the sheet's run its pane's;
        // a table wider than the page sets smaller, every column alike.
        let (scale, widths) = if wanted > available {
            let scale = available as f64 / wanted as f64;
            let widths = natural
                .iter()
                .map(|width| (*width as f64 * scale).floor() as u64)
                .collect::<Vec<_>>();
            (scale, widths)
        } else {
            let spare = (available - wanted) / columns as u64;
            (1.0, natural.iter().map(|width| width + spare).collect())
        };
        let scaled = |value: u64| ((value as f64 * scale).round() as u64).max(1);
        let (row, header_size, cell_size, pad) = (
            scaled(ROW_UM),
            scaled(HEADER_UM),
            scaled(CELL_UM),
            scaled(PAD_UM),
        );
        // A header names its column; only a value keeps a prefix slot.
        let lay = |texts: &[String], header: bool| {
            let mut x = SUMMARY_MARGIN_UM;
            widths
                .iter()
                .enumerate()
                .map(|(column, width)| {
                    let text = texts.get(column).cloned().unwrap_or_default();
                    let cell = LaidCell {
                        x,
                        width: *width,
                        slot: if header {
                            0
                        } else {
                            slot(column, &text, cell_size)
                        },
                        text,
                        right: right[column],
                    };
                    x += width;
                    cell
                })
                .collect::<Vec<_>>()
        };
        let header = lay(&table.columns, true);
        // A table's title, its header and its first row stand together.
        let title = if table.title.is_empty() {
            0
        } else {
            TABLE_TITLE_LEAD_UM
        };
        if !self.fits(title + 2 * row) && self.y > SUMMARY_MARGIN_UM {
            self.next_page();
        }
        if title > 0 {
            let words = LaidSummary::TableTitle {
                y: self.y,
                text: table.title.clone(),
            };
            self.set(words, title);
        }
        let header_row = |at: u64| LaidSummary::Row {
            y: at,
            height: row,
            size: header_size,
            pad,
            header: true,
            cells: header.clone(),
        };
        self.set(header_row(self.y), row);
        for cells in &table.rows {
            if !self.fits(row) {
                self.next_page();
                self.set(header_row(self.y), row);
            }
            let line = LaidSummary::Row {
                y: self.y,
                height: row,
                size: cell_size,
                pad,
                header: false,
                cells: lay(cells, false),
            };
            self.set(line, row);
        }
        self.y += TABLE_GAP_UM;
    }
}

/// Whether a column reads as quantities, which the sheet sets against the
/// right of their cells: every value it holds a number, a sign or infinity
/// first, past the cursor flag a sample row may carry.
fn reads_as_quantity(table: &SemanticTable, column: usize) -> bool {
    let mut values = table
        .rows
        .iter()
        .filter_map(|row| row.get(column))
        .map(|cell| {
            let cell = cell.trim();
            ["A/B ", "A ", "B "]
                .iter()
                .find_map(|flag| cell.strip_prefix(flag))
                .unwrap_or(cell)
                .trim_start()
        })
        .filter(|cell| !cell.is_empty() && *cell != "\u{2014}")
        .peekable();
    values.peek().is_some()
        && values.all(|cell| {
            cell.starts_with(|first: char| {
                first.is_ascii_digit() || matches!(first, '\u{2212}' | '-' | '+' | '.' | '\u{221e}')
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(rows: usize) -> SemanticTable {
        SemanticTable {
            title: String::new(),
            columns: vec!["Row".to_owned(), "time".to_owned(), "V(out)".to_owned()],
            rows: (0..rows)
                .map(|row| {
                    vec![
                        row.to_string(),
                        format!("{row} ms"),
                        "\u{2212}1.000 V".to_owned(),
                    ]
                })
                .collect(),
        }
    }

    /// A long table runs on to further pages with its header row at the top
    /// of each, and leaves none of its rows off.
    #[test]
    fn a_long_table_runs_on_with_its_header_on_every_page() {
        let pages = lay_out_tables("Samples", &[samples(200)]);
        assert!(pages.len() > 1, "{} pages", pages.len());
        let count = |page: &[LaidSummary], wanted: bool| {
            page.iter()
                .filter(|item| matches!(item, LaidSummary::Row { header, .. } if *header == wanted))
                .count()
        };
        assert_eq!(
            pages.iter().map(|page| count(page, false)).sum::<usize>(),
            200
        );
        assert!(pages.iter().all(|page| count(page, true) == 1));
        // Every row stands above the foot of its page.
        for item in pages.iter().flatten() {
            if let LaidSummary::Row { y, height, .. } = item {
                assert!(y + height <= SUMMARY_PAGE_HEIGHT_UM - FOOT_UM);
            }
        }
    }

    /// Numbers stand against the right of their cells, as on the sheet; a
    /// column of names stands left.
    #[test]
    fn a_column_of_quantities_is_set_right() {
        let table = SemanticTable {
            title: String::new(),
            columns: vec!["Out / In".to_owned(), "P1".to_owned()],
            rows: vec![
                vec![
                    "P1 \u{b7} 50 \u{3a9}".to_owned(),
                    "0.5000 \u{2220} \u{2212}90.00\u{b0}".to_owned(),
                ],
                vec![
                    "P2 \u{b7} 50 \u{3a9}".to_owned(),
                    "A  \u{2212}0.25".to_owned(),
                ],
            ],
        };
        assert!(!reads_as_quantity(&table, 0));
        assert!(reads_as_quantity(&table, 1));
    }

    /// A reading that prints no prefix ends its digits where a prefixed one
    /// does, as on the sheet: `1.000 V` keeps a prefix's room after it.
    #[test]
    fn a_reading_without_a_prefix_keeps_its_slot() {
        let mut table = samples(0);
        table.rows = vec![
            vec!["0".to_owned(), "1.000 ns".to_owned(), "1.000 V".to_owned()],
            vec!["1".to_owned(), "2.000 ns".to_owned(), "707.1 mV".to_owned()],
        ];
        let rows = lay_out_tables("Samples", &[table])
            .into_iter()
            .flatten()
            .filter_map(|item| match item {
                LaidSummary::Row {
                    header,
                    size,
                    cells,
                    ..
                } => Some((header, size, cells)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [(true, _, head), (false, size, volt), (false, _, millivolt)] = &rows[..] else {
            panic!("{rows:?}");
        };
        assert!(head.iter().all(|cell| cell.slot == 0), "{head:?}");
        let digits_end = |cell: &LaidCell| {
            let unit = cell.text.rsplit_once(' ').unwrap().1;
            cell.x + cell.width - cell.slot - set_width(Role::Mono, &format!(" {unit}"), *size)
        };
        assert!(volt[2].slot > 0);
        assert_eq!(millivolt[2].slot, 0);
        // Each width is rounded up to the micrometre on its own.
        let (volt, millivolt) = (digits_end(&volt[2]), digits_end(&millivolt[2]));
        assert!(volt.abs_diff(millivolt) <= 1, "{volt} {millivolt}");
    }
}
