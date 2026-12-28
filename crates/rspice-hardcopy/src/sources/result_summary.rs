//! Where the words of a sheet's printed tables fall: their title, then each
//! table under its own title and header row, running on to as many pages as
//! its rows need, with the header row repeated at the top of every page it
//! runs on to. A table wider than the page can letter legibly runs on in
//! parts, its first column repeated in each. Nothing is left off and nothing
//! is set over its neighbour.

use super::set_width;
use super::{PLOT_HEIGHT_UM, PLOT_WIDTH_UM};
use crate::sources::SemanticTable;
use rspice_design_model::design_management::wrapped_lines;
use rspice_fonts::Role;
use rspice_results::number_format::leaves_prefix_slot_blank;
use serde::{Deserialize, Serialize};
use std::ops::Range;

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
/// The smallest a value sets at, five points: a table that would have to set
/// smaller to stand on one page is set at full size in parts.
const LEAST_CELL_UM: u64 = 1_750;
/// The widest a column of a table that does not fit its page stands before
/// its words wrap. Two of them fit a page, so every part holds the first
/// column and at least one more.
const WRAPPED_COLUMN_UM: u64 = 80_000;
/// From one line of a wrapped cell to the next.
const LINE_UM: u64 = 2_800;
/// More characters than a line across the page holds at the smallest size.
const LONGEST_LINE: usize = 400;

/// One cell of a laid row: its box across the page and its words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaidCell {
    pub x: u64,
    pub width: u64,
    /// Its words, more than one line where the column is too narrow for them.
    pub lines: Vec<String>,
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
        /// From one line of a wrapped cell to the next.
        leading: u64,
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
        let parts = parts_of(table);
        let count = parts.len();
        for (index, part) in parts.iter().enumerate() {
            let title = match table.title.as_str() {
                title if count == 1 || title.is_empty() => title.to_owned(),
                title => format!("{title} ({} of {count})", index + 1),
            };
            self.part(table, &title, part);
        }
    }

    fn part(&mut self, table: &SemanticTable, title: &str, part: &Part) {
        let header = part.line(&table.columns, true);
        // A table's title, its header and its first row stand together.
        let lead = if title.is_empty() {
            0
        } else {
            TABLE_TITLE_LEAD_UM
        };
        if !self.fits(lead + header.height() + part.scaled(ROW_UM)) && self.y > SUMMARY_MARGIN_UM {
            self.next_page();
        }
        if lead > 0 {
            let words = LaidSummary::TableTitle {
                y: self.y,
                text: title.to_owned(),
            };
            self.set(words, lead);
        }
        self.line(&header, 0..header.lines());
        // What a page holds under the heads, for a row taller than that.
        let page = SUMMARY_PAGE_HEIGHT_UM - FOOT_UM - SUMMARY_MARGIN_UM - header.height();
        for cells in &table.rows {
            let row = part.line(cells, false);
            let most = row.lines_in(page);
            for from in (0..row.lines()).step_by(most) {
                let lines = from..row.lines().min(from + most);
                if !self.fits(row.height_of(lines.len())) {
                    self.next_page();
                    self.line(&header, 0..header.lines());
                }
                self.line(&row, lines);
            }
        }
        self.y += TABLE_GAP_UM;
    }

    /// Set these `lines` of `row` on the current page.
    fn line(&mut self, row: &Line, lines: Range<usize>) {
        let height = row.height_of(lines.len());
        let cells = row.cells.iter().map(|cell| LaidCell {
            lines: cell
                .lines
                .iter()
                .take(lines.end)
                .skip(lines.start)
                .cloned()
                .collect(),
            ..cell.clone()
        });
        let laid = LaidSummary::Row {
            y: self.y,
            height,
            size: row.size,
            leading: row.leading,
            pad: row.pad,
            header: row.header,
            cells: cells.collect(),
        };
        self.set(laid, height);
    }
}

/// A column of a table, at its place in it.
#[derive(Clone, Copy)]
struct Placed {
    column: usize,
    width: u64,
    /// Holds quantities, which the sheet sets against the right.
    right: bool,
    /// Narrower than the longest words in it, which wrap.
    wraps: bool,
}

/// The columns of a table that stand beside each other, and how they set.
struct Part {
    columns: Vec<Placed>,
    /// How much smaller than full size its words set.
    scale: f64,
}

/// A row of a part with its words broken into lines.
struct Line {
    cells: Vec<LaidCell>,
    header: bool,
    size: u64,
    /// The height of its first line, and of each after it.
    row: u64,
    leading: u64,
    pad: u64,
}

impl Line {
    /// How many lines its tallest cell takes.
    fn lines(&self) -> usize {
        let lines = self.cells.iter().map(|cell| cell.lines.len());
        lines.max().unwrap_or(0).max(1)
    }

    fn height_of(&self, lines: usize) -> u64 {
        self.row + self.leading * lines.saturating_sub(1) as u64
    }

    fn height(&self) -> u64 {
        self.height_of(self.lines())
    }

    /// How many of its lines stand in `height`.
    fn lines_in(&self, height: u64) -> usize {
        1 + (height.saturating_sub(self.row) / self.leading) as usize
    }
}

impl Part {
    fn scaled(&self, value: u64) -> u64 {
        ((value as f64 * self.scale).round() as u64).max(1)
    }

    /// `texts`, a cell to a column of the table, as this part sets them.
    fn line(&self, texts: &[String], header: bool) -> Line {
        let (role, size) = if header {
            (Role::SansSemibold, self.scaled(HEADER_UM))
        } else {
            (Role::Mono, self.scaled(CELL_UM))
        };
        let pad = self.scaled(PAD_UM);
        let mut x = SUMMARY_MARGIN_UM;
        let cells = self.columns.iter().map(|placed| {
            let Placed { width, right, .. } = *placed;
            let text = texts.get(placed.column).map_or("", String::as_str);
            // A header names its column; only a value keeps a prefix slot.
            let slot = if header || !right {
                0
            } else {
                prefix_slot(text, size)
            };
            let room = width.saturating_sub(2 * pad + slot);
            let lines = if placed.wraps {
                wrapped_lines(text, |line| set_width(role, line, size) <= room)
            } else {
                vec![text]
            };
            let cell = LaidCell {
                x,
                width,
                lines: lines.into_iter().map(str::to_owned).collect(),
                right,
                slot,
            };
            x += width;
            cell
        });
        Line {
            cells: cells.collect(),
            header,
            size,
            row: self.scaled(ROW_UM),
            leading: self.scaled(LINE_UM),
            pad,
        }
    }
}

/// One prefix glyph's room after a reading that prints no prefix in a
/// quantity column, as the sheet keeps it.
fn prefix_slot(text: &str, size: u64) -> u64 {
    if leaves_prefix_slot_blank(text) {
        set_width(Role::Mono, "m", size)
    } else {
        0
    }
}

/// The parts `table` stands on the page in: one where its columns fit beside
/// each other, set a little smaller or with their longest words wrapped if
/// that is all it takes.
fn parts_of(table: &SemanticTable) -> Vec<Part> {
    let available = SUMMARY_PAGE_WIDTH_UM - 2 * SUMMARY_MARGIN_UM;
    let least = LEAST_CELL_UM as f64 / CELL_UM as f64;
    let mut columns: Vec<Placed> = (0..table.columns.len())
        .map(|column| natural_column(table, column))
        .collect();
    for wrapped in [false, true] {
        if wrapped {
            for placed in &mut columns {
                placed.wraps = placed.width > WRAPPED_COLUMN_UM;
                placed.width = placed.width.min(WRAPPED_COLUMN_UM);
            }
        }
        let taken = columns.iter().map(|placed| placed.width).sum::<u64>();
        let scale = available as f64 / taken.max(1) as f64;
        if scale >= least {
            return vec![Part::across(available, columns, scale.min(1.0))];
        }
    }
    let first = columns[0];
    let mut parts = Vec::new();
    let mut held = vec![first];
    for &placed in &columns[1..] {
        let taken = held.iter().map(|placed| placed.width).sum::<u64>();
        if taken + placed.width > available {
            let full = std::mem::replace(&mut held, vec![first]);
            parts.push(Part::across(available, full, 1.0));
        }
        held.push(placed);
    }
    parts.push(Part::across(available, held, 1.0));
    parts
}

impl Part {
    /// `columns` at `scale` across all that is `available`, as the sheet's
    /// run the width of its pane.
    fn across(available: u64, mut columns: Vec<Placed>, scale: f64) -> Self {
        for placed in &mut columns {
            placed.width = (placed.width as f64 * scale).floor() as u64;
        }
        let taken = columns.iter().map(|placed| placed.width).sum::<u64>();
        let spare = available.saturating_sub(taken) / columns.len().max(1) as u64;
        for placed in &mut columns {
            placed.width += spare;
        }
        Self { columns, scale }
    }
}

/// A column at full size with nothing in it wrapped.
fn natural_column(table: &SemanticTable, column: usize) -> Placed {
    let right = reads_as_quantity(table, column);
    let head = set_width(Role::SansSemibold, &table.columns[column], HEADER_UM);
    let cells = table.rows.iter().filter_map(|row| row.get(column));
    let widest = cells.map(|cell| {
        // Wider than the page whatever its letters are, so it wraps and is
        // not measured whole for that.
        if cell.chars().nth(LONGEST_LINE).is_some() {
            return 2 * SUMMARY_PAGE_WIDTH_UM;
        }
        let slot = if right { prefix_slot(cell, CELL_UM) } else { 0 };
        set_width(Role::Mono, cell, CELL_UM) + slot
    });
    Placed {
        column,
        width: head.max(widest.max().unwrap_or(0)) + 2 * PAD_UM,
        right,
        wraps: false,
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

    /// The rows of `pages`, heads and all, each as its cells' words.
    fn rows(pages: &[Vec<LaidSummary>]) -> Vec<(bool, u64, Vec<LaidCell>)> {
        pages
            .iter()
            .flatten()
            .filter_map(|item| match item {
                LaidSummary::Row {
                    header,
                    size,
                    cells,
                    ..
                } => Some((*header, *size, cells.clone())),
                _ => None,
            })
            .collect()
    }

    /// A table with more columns than a page can letter legibly runs on in
    /// parts, each at full size and led by the first column, and none of its
    /// columns is left off.
    #[test]
    fn a_wide_table_runs_on_with_its_first_column_in_every_part() {
        let columns = 21;
        let table = SemanticTable {
            title: "Trials".to_owned(),
            columns: (0..columns)
                .map(|column| format!("measurement {column}"))
                .collect(),
            rows: (0..100)
                .map(|row| {
                    (0..columns)
                        .map(|column| format!("{row}.{column} mV"))
                        .collect()
                })
                .collect(),
        };
        let pages = lay_out_tables("Monte Carlo", &[table]);
        let mut seen = std::collections::BTreeSet::new();
        for (header, size, cells) in rows(&pages) {
            assert_eq!(size, if header { HEADER_UM } else { CELL_UM });
            let end = cells.last().map_or(0, |cell| cell.x + cell.width);
            assert!(end <= SUMMARY_PAGE_WIDTH_UM - SUMMARY_MARGIN_UM);
            assert!(cells.len() > 1);
            let first = &cells[0].lines[0];
            assert!(
                first == "measurement 0" || first.ends_with(".0 mV"),
                "{first}"
            );
            if !header {
                seen.extend(cells.into_iter().flat_map(|cell| cell.lines));
            }
        }
        assert_eq!(seen.len(), 100 * columns);
        let titles: Vec<&str> = pages
            .iter()
            .flatten()
            .filter_map(|item| match item {
                LaidSummary::TableTitle { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(titles.len() > 1);
        assert_eq!(titles[0], format!("Trials (1 of {})", titles.len()));
    }

    /// One long message wraps in its column and leaves its neighbours at full
    /// size; one longer than a page runs on to the next.
    #[test]
    fn a_long_message_wraps_in_its_column() {
        let table = |words: usize| SemanticTable {
            title: "Messages".to_owned(),
            columns: vec!["Time".to_owned(), "Message".to_owned()],
            rows: vec![vec![
                "1.000 ns".to_owned(),
                "setup violation ".repeat(words),
            ]],
        };
        let pages = lay_out_tables("TRAN", &[table(40)]);
        assert_eq!(pages.len(), 1);
        let (_, size, cells) = rows(&pages).swap_remove(1);
        assert_eq!(size, CELL_UM);
        assert!(cells[1].lines.len() > 1);
        for line in &cells[1].lines {
            assert!(set_width(Role::Mono, line, size) + 2 * PAD_UM <= cells[1].width);
        }
        let pages = lay_out_tables("TRAN", &[table(1_000)]);
        assert!(pages.len() > 1);
        for item in pages.iter().flatten() {
            if let LaidSummary::Row { y, height, .. } = item {
                assert!(y + height <= SUMMARY_PAGE_HEIGHT_UM - FOOT_UM);
            }
        }
        let words = rows(&pages)
            .into_iter()
            .filter(|(header, ..)| !header)
            .flat_map(|(_, _, cells)| cells[1].lines.clone())
            .map(|line| line.split_whitespace().count())
            .sum::<usize>();
        assert_eq!(words, 2_000);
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
            let unit = cell.lines[0].rsplit_once(' ').unwrap().1;
            cell.x + cell.width - cell.slot - set_width(Role::Mono, &format!(" {unit}"), *size)
        };
        assert!(volt[2].slot > 0);
        assert_eq!(millivolt[2].slot, 0);
        // Each width is rounded up to the micrometre on its own.
        let (volt, millivolt) = (digits_end(&volt[2]), digits_end(&millivolt[2]));
        assert!(volt.abs_diff(millivolt) <= 1, "{volt} {millivolt}");
    }
}
