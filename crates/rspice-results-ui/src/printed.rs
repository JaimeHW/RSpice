//! A sheet's tables in the words the sheet shows them in, for a printed page.

pub use crate::table::PrintedTable;
use crate::table::SheetPrint;
use rspice_ui_kit::widgets::table::Cell;

impl SheetPrint {
    /// The tables a sheet shows, each under its title, read off `analysis`.
    pub fn tables(
        analysis: Option<u64>,
        tables: impl IntoIterator<Item = (String, PrintedTable)>,
    ) -> Self {
        Self {
            analysis,
            tables: tables.into_iter().collect(),
            figures: Vec::new(),
        }
    }
}

/// A table's cells as a page prints them: the words of each, under `heads`.
pub(crate) fn printed_table<Head: Into<String>>(
    heads: impl IntoIterator<Item = Head>,
    rows: impl IntoIterator<Item = Vec<Cell>>,
) -> PrintedTable {
    (
        heads.into_iter().map(Into::into).collect(),
        rows.into_iter()
            .map(|row| row.into_iter().map(|cell| cell.text).collect())
            .collect(),
    )
}

/// The figures of the card beside a sheet as a table a page prints.
pub(crate) fn printed_card<Name: Into<String>>(
    figures: impl IntoIterator<Item = (Name, String)>,
) -> PrintedTable {
    (
        vec!["Quantity".to_owned(), "Value".to_owned()],
        figures
            .into_iter()
            .map(|(name, reading)| vec![name.into(), reading])
            .collect(),
    )
}
