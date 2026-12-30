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
            ..Self::default()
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

#[cfg(test)]
mod tests {
    use crate::noise_contrib::Ranking;
    use rspice_results::noise::{NoiseContributorRow, NoiseSummary};
    use rspice_results::visualization_document::PinnedContributor;

    /// A page lists every source the run ranked, each at its own rank, with
    /// the one the reader pinned first, as the sheet lists them.
    #[test]
    fn a_printed_noise_page_lists_the_pinned_source_first() {
        let row = |device: &str, power, share_pct| NoiseContributorRow {
            device: device.to_owned(),
            mechanism: "thermal".to_owned(),
            power,
            share_pct,
        };
        let summary = NoiseSummary {
            input_quantity: None,
            conversion: None,
            noise_figure: None,
            rows: vec![row("R1", 3.0e-12, 75.0), row("R2", 1.0e-12, 25.0)],
            total_rms: Some(2.0e-6),
            input_rms: None,
            band: (1.0, 1.0e6),
        };
        let pinned = [PinnedContributor {
            device: "R2".to_owned(),
            mechanism: "thermal".to_owned(),
        }];
        let (_, (heads, rows)) = crate::noise_contrib::printed(&summary, Ranking::Run, 4, &pinned)
            .expect("sources are ranked");
        assert_eq!(heads[1], "Device");
        let named = rows.iter().map(|row| (row[0].as_str(), row[1].as_str()));
        assert_eq!(named.collect::<Vec<_>>(), [("2", "R2"), ("1", "R1")]);
    }
}
