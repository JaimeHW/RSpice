//! A table of numbers as a reader pastes it or a file holds it: its columns
//! apart by tabs, semicolons, commas or spaces, with headings over them
//! where it has any. Every cell is kept as it is written; a number is read as
//! a deck's numbers are, so `4n` and `1meg` are numbers.

use rspice_core::netlist::lexer::parse_spice_value_complete;

/// What a text holds: one table, or several one under another, an empty
/// line between them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Table {
    pub(super) blocks: Vec<Block>,
}

/// The rows under one line of headings.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Block {
    /// The lines over the headings that head no column of their own.
    pub(super) titles: Vec<String>,
    /// Each column's heading, empty where it has none.
    pub(super) headings: Vec<String>,
    /// Each row's cells, as written; a short row has fewer.
    pub(super) rows: Vec<Vec<String>>,
}

impl Block {
    /// What `row` holds in `column`, empty where it holds nothing.
    pub(super) fn cell<'a>(&self, row: &'a [String], column: usize) -> &'a str {
        row.get(column).map_or("", String::as_str)
    }
}

/// What parts one column from the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Separator {
    Character(char),
    Space,
}

impl Separator {
    /// The separator `lines` are written with: the first that splits a line
    /// into numbers, or into what would be numbers with a decimal point;
    /// failing both, the first that splits the last line at all.
    fn of(lines: &[&str]) -> Self {
        const ALL: [Separator; 4] = [
            Separator::Character('\t'),
            Separator::Character(';'),
            Separator::Character(','),
            Separator::Space,
        ];
        let splits = |separator: Self, reads: fn(&str) -> bool| {
            lines.iter().any(|line| {
                let cells = separator.split(line);
                cells.len() > 1 && cells.iter().all(|cell| cell.is_empty() || reads(cell))
            })
        };
        let last = lines.iter().rev().find(|line| !line.trim().is_empty());
        ALL.into_iter()
            .find(|separator| splits(*separator, |cell| number(cell).is_some()))
            .or_else(|| {
                ALL.into_iter()
                    .find(|separator| splits(*separator, starts_a_row))
            })
            .or_else(|| {
                let last = last?;
                ALL.into_iter()
                    .find(|separator| separator.split(last).len() > 1)
            })
            .unwrap_or(Self::Space)
    }

    /// The cells of `line`, without the empty ones after its last.
    fn split(self, line: &str) -> Vec<String> {
        let mut cells: Vec<String> = match self {
            Self::Space => {
                let mut cells: Vec<String> = Vec::new();
                for word in line.split_whitespace() {
                    // A heading's unit stands with its name: `IC (mA)`.
                    match cells.last_mut() {
                        Some(name) if word.starts_with(['(', '[']) => {
                            name.push(' ');
                            name.push_str(word);
                        }
                        _ => cells.push(word.to_owned()),
                    }
                }
                cells
            }
            Self::Character(separator) => {
                let mut cells = vec![String::new()];
                let mut quoted = false;
                for character in line.chars() {
                    if character == '"' {
                        quoted = !quoted;
                    } else if character == separator && !quoted {
                        cells.push(String::new());
                    } else if let Some(cell) = cells.last_mut() {
                        cell.push(character);
                    }
                }
                cells
            }
        };
        for cell in &mut cells {
            *cell = cell.trim().trim_matches('"').trim().to_owned();
        }
        while cells.last().is_some_and(String::is_empty) {
            cells.pop();
        }
        cells
    }
}

/// `text` with the plain minus and micro sign a deck writes.
fn plainly(text: &str) -> String {
    text.trim()
        .replace(['\u{2212}', '\u{2013}'], "-")
        .replace(['\u{b5}', '\u{3bc}'], "u")
}

/// `text` as a deck's number is read, whichever minus and micro sign it is
/// written with.
pub(super) fn number(text: &str) -> Option<f64> {
    parse_spice_value_complete(&plainly(text))
        .ok()
        .filter(|value| value.is_finite())
}

/// Whether the number `text` states a scale of its own, as `4n` does.
pub(super) fn states_a_scale(text: &str) -> bool {
    number(text).is_some() && plainly(text).parse::<f64>().is_err()
}

/// Whether `cell` is a number, or would be one with a decimal point: a row
/// written with decimal commas is refused as a row, not taken for a heading.
fn starts_a_row(cell: &str) -> bool {
    number(&cell.replace(',', ".")).is_some()
}

/// Read `text`, or say what keeps it from being a table.
pub(super) fn read(text: &str) -> Result<Table, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines = text.lines().collect::<Vec<_>>();
    let separator = Separator::of(&lines);
    let mut table = Table::default();
    let mut leads: Vec<&str> = Vec::new();
    let mut open: Option<Block> = None;
    let mut after_gap = false;
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            after_gap = true;
            continue;
        }
        let comment = line.starts_with('#');
        let cells = separator.split(line);
        let mut filled = cells.iter().filter(|cell| !cell.is_empty());
        // A line of words among the rows is a row whose cells are no numbers.
        let row = !comment
            && (filled.next().is_some_and(|cell| starts_a_row(cell))
                || (open.is_some() && !after_gap));
        if !row {
            if open.is_some() && after_gap {
                table.blocks.extend(open.take());
            }
            if open.is_none() {
                leads.push(line.trim_start_matches('#').trim());
            }
            after_gap = false;
            continue;
        }
        // Rows of another width after an empty line are another table's.
        if after_gap
            && open
                .as_ref()
                .is_some_and(|block| block.headings.len() != cells.len())
        {
            table.blocks.extend(open.take());
        }
        after_gap = false;
        let block =
            open.get_or_insert_with(|| headed(separator, std::mem::take(&mut leads), cells.len()));
        if cells.len() > block.headings.len() {
            block.headings.resize(cells.len(), String::new());
        }
        block.rows.push(cells);
    }
    table.blocks.extend(open);
    if table.blocks.is_empty() {
        let lead = leads.iter().find(|lead| !lead.is_empty());
        return Err(lead.map_or_else(
            || "There are no numbers here.".to_owned(),
            |lead| format!("\u{201c}{lead}\u{201d} has no numbers under it."),
        ));
    }
    Ok(table)
}

/// Why `cell` is no value.
pub(super) fn not_a_number(cell: &str) -> String {
    let pointed = cell.replace(',', ".");
    if cell.contains(',') && number(&pointed).is_some() {
        format!("\u{201c}{cell}\u{201d} has a comma in it. Write a decimal with a point.")
    } else {
        format!("\u{201c}{cell}\u{201d} is not a number.")
    }
}

/// A table of `columns` columns under `leads`: the last line that names the
/// columns heads them, a line of units under it added to its names. A line
/// over the names that leaves cells empty spans them, as a digitizer writes
/// each curve's name once over its X and Y columns. Every other line is a
/// title.
fn headed(separator: Separator, leads: Vec<&str>, columns: usize) -> Block {
    let mut block = Block::default();
    let mut names: Vec<String> = Vec::new();
    for lead in leads {
        let cells = separator.split(lead);
        let heads = cells.len() > 1
            && (separator != Separator::Space || cells.len() == columns)
            && !lead.is_empty();
        if !heads {
            if !lead.is_empty() {
                block.titles.push(lead.to_owned());
            }
            continue;
        }
        let units = cells
            .iter()
            .all(|cell| cell.is_empty() || super::heading::is_unit(cell));
        let spanning = names.iter().any(String::is_empty);
        if units && !names.is_empty() {
            for (name, unit) in names.iter_mut().zip(&cells) {
                if !unit.is_empty() {
                    *name = format!("{name} ({})", unit.trim_matches(['(', ')', '[', ']']));
                }
            }
        } else if spanning {
            let mut over = String::new();
            names.resize(names.len().max(cells.len()), String::new());
            for (at, name) in names.iter_mut().enumerate() {
                if !name.is_empty() {
                    over.clone_from(name);
                }
                let own = cells.get(at).map_or("", String::as_str);
                *name = if over.is_empty() || own.is_empty() {
                    format!("{own}{over}")
                } else {
                    format!("{own}, {over}")
                };
            }
        } else {
            if !names.is_empty() {
                block.titles.push(names.join(" "));
            }
            names = cells;
        }
    }
    names.resize(names.len().max(columns), String::new());
    block.headings = names;
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(block: &Block) -> Vec<Vec<Option<f64>>> {
        let row = |row: &Vec<String>| row.iter().map(|cell| number(cell)).collect();
        block.rows.iter().map(row).collect()
    }

    fn one(text: &str) -> Block {
        let table = read(text).unwrap_or_else(|refused| panic!("{text:?}: {refused:?}"));
        let [block] = &table.blocks[..] else {
            panic!("{text:?} holds {} tables", table.blocks.len());
        };
        block.clone()
    }

    #[test]
    fn the_columns_are_read_whatever_parts_them() {
        for text in [
            "IC (mA)\thFE\n0.1\t40\n10\t100\n",
            "IC (mA),hFE\r\n0.1,40\r\n10,100\r\n",
            "IC (mA);hFE\n0.1;40\n10;100",
            "IC (mA)  hFE\n0.1  40\n\n10   100\n",
            "\u{feff}\"IC (mA)\",\"hFE\"\n0.1,40,\n10,100,\n",
            "# IC (mA), hFE\n0.1, 40\n# the peak\n10, 100",
        ] {
            let block = one(text);
            assert_eq!(block.headings, ["IC (mA)", "hFE"], "{text:?}");
            assert_eq!(
                values(&block),
                [
                    [Some(0.1), Some(40.0)].to_vec(),
                    [Some(10.0), Some(100.0)].to_vec()
                ],
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_number_is_read_as_a_deck_reads_it() {
        let block = one("4n 1meg\n-2.5e-3 10u\n\u{2212}3 1.2\u{b5}");
        assert_eq!(block.headings, ["", ""]);
        let expected = [[4.0e-9, 1.0e6], [-2.5e-3, 10.0e-6], [-3.0, 1.2e-6]];
        for (read, expected) in values(&block).iter().flatten().zip(expected.as_flattened()) {
            let read = read.unwrap();
            assert!((read - expected).abs() <= 1.0e-12 * expected.abs());
        }
        assert!(states_a_scale("4n"));
        assert!(!states_a_scale("-2.5e-3"));
        assert!(!states_a_scale("\u{2212}3"));
    }

    #[test]
    fn a_cell_that_is_no_number_is_kept_as_written() {
        let block = one("IC,hFE\n0.1,40\n1,n/a\nx,70\n10,100,3\n20\n");
        assert_eq!(block.headings, ["IC", "hFE", ""]);
        assert_eq!(block.rows[1], ["1", "n/a"]);
        assert_eq!(block.rows[2], ["x", "70"]);
        assert_eq!(block.rows[3], ["10", "100", "3"]);
        assert_eq!(block.cell(&block.rows[4], 1), "");
        assert_eq!(not_a_number("n/a"), "\u{201c}n/a\u{201d} is not a number.");
        assert_eq!(
            not_a_number("0,1"),
            "\u{201c}0,1\u{201d} has a comma in it. Write a decimal with a point."
        );
        assert_eq!(
            read("Figure 15\nDC current gain").unwrap_err(),
            "\u{201c}Figure 15\u{201d} has no numbers under it."
        );
    }

    #[test]
    fn tables_one_under_another_keep_their_own_headings() {
        let table = read(
            "VCE (V), IC (mA) at IB = 20 \u{b5}A\n0.2, 1\n5, 2\n\n\
             VCE (V), IC (mA) at IB = 40 \u{b5}A\n0.3, 2\n",
        )
        .unwrap();
        assert_eq!(table.blocks.len(), 2);
        assert_eq!(table.blocks[1].headings[1], "IC (mA) at IB = 40 \u{b5}A");
        assert_eq!(table.blocks[0].rows.len(), 2);
    }

    #[test]
    fn a_digitizers_curve_names_span_their_columns() {
        let block = one("25 \u{b0}C,,125 \u{b0}C,\nX,Y,X,Y\n0.1,40,0.1,90\n1,70,,\n");
        assert_eq!(
            block.headings,
            [
                "X, 25 \u{b0}C",
                "Y, 25 \u{b0}C",
                "X, 125 \u{b0}C",
                "Y, 125 \u{b0}C"
            ]
        );
        assert_eq!(values(&block)[1], [Some(1.0), Some(70.0)]);
        let titled = one("2N3904 at VCE = 1 V\nIC, hFE\n(mA), -\n0.1, 40\n");
        assert_eq!(titled.titles, ["2N3904 at VCE = 1 V"]);
        assert_eq!(titled.headings, ["IC (mA)", "hFE (-)"]);
    }
}
