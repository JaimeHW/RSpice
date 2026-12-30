//! Every ranked contributor in a table the reader sorts, selects and pins.

use crate::bode::inspector::NoiseSpan;
use crate::fft::view::columns::{Fitting, WidestCells, widest_cells};
use crate::presentation::{table_row_menu, with_table_state};
use std::sync::Arc;

use egui::Ui;
use rspice_results::result_presentation::ResultIdentity;
use rspice_results::visualization_document::PinnedContributor;
use rspice_ui_kit::widgets::table::{Align, Cell, Column, DataTable, Group, RowKey, SortKey};

/// One source a run ranked: its place in the run's ranking, its
/// band-integrated figure and its share of the total.
#[derive(Debug, Clone, PartialEq)]
pub struct ContributorLine {
    /// 1 for the source the run ranks first.
    pub rank: usize,
    pub device: String,
    /// Empty when the run ranks the source without naming its mechanism.
    pub mechanism: String,
    pub figure: Option<f64>,
    /// Why the run holds no figure for the source, when it says.
    pub figure_absent: Option<&'static str>,
    pub share_pct: Option<f64>,
}

impl ContributorLine {
    fn is(&self, pin: &PinnedContributor) -> bool {
        self.device == pin.device && self.mechanism == pin.mechanism
    }

    fn pin(&self) -> PinnedContributor {
        PinnedContributor {
            device: self.device.clone(),
            mechanism: self.mechanism.clone(),
        }
    }
}

/// The contributors a table lists: whose they are, and what tells one table
/// of a result from another.
pub(crate) struct Contributors<'a> {
    pub result: ResultIdentity,
    /// The band and the frequency the lines were read at, when they are not
    /// the run's own ranking.
    pub read_at: Option<NoiseSpan>,
    /// The table's own name on its sheet.
    pub salt: &'a str,
    /// The figure column's head and the unit it reads in.
    pub figure: (&'a str, &'a str),
    /// Every source the run ranks, in its order; asked for only when the
    /// table lists a result, digits or pins it has not listed yet.
    pub lines: &'a dyn Fn() -> Vec<ContributorLine>,
}

/// The lines as the table lists them, pinned ones first, kept while the
/// result, the digits and the pins hold.
struct Listing {
    lines: Vec<ContributorLine>,
    /// How many lead as pinned.
    leading: usize,
    /// The selection follows its contributor when a pin moves its row.
    keys: Vec<RowKey>,
}

/// What the reader asked of the contributor table this frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ContributorResponse {
    /// The reader pinned or unpinned a contributor.
    pub pins_changed: bool,
    /// The device whose row the reader opened (a double-click, Enter, or
    /// "Show on schematic" in its menu), to be shown on the schematic.
    pub shown: Option<String>,
}

/// The order the table lists `lines` in before the reader sorts it: the
/// pinned contributors first, first pinned first, then the rest in the
/// run's order. Every line is listed once. Returns how many lead as pinned.
pub(super) fn listed_order(
    lines: &[ContributorLine],
    pinned: &[PinnedContributor],
) -> (Vec<usize>, usize) {
    let mut order: Vec<usize> = pinned
        .iter()
        .filter_map(|pin| lines.iter().position(|line| line.is(pin)))
        .collect();
    let leading = order.len();
    let mut listed = vec![false; lines.len()];
    for &index in &order {
        listed[index] = true;
    }
    order.extend((0..lines.len()).filter(|&index| !listed[index]));
    (order, leading)
}

/// Every contributor in a table whose every column sorts. Opening a row
/// shows its device on the schematic, as its menu's first item does; the
/// menu also pins its contributor above the rest, whatever the sort, and
/// copies the row. Without `pinned` the table offers no pins. The figure
/// column reads in `figure.1`, named in its head. `locate` says why a
/// device cannot be shown on the schematic, which greys the menu's item.
pub(crate) fn contributor_table(
    ui: &mut Ui,
    source: &Contributors<'_>,
    digits: usize,
    mut pinned: Option<&mut Vec<PinnedContributor>>,
    locate: &dyn Fn(&str) -> Option<String>,
) -> ContributorResponse {
    let salt = source.salt;
    let (head, unit) = source.figure;
    let read_at = source.read_at.map(|asked| {
        let band = asked
            .band
            .map(|(low, high)| (low.to_bits(), high.to_bits()));
        (band, asked.spot.map(f64::to_bits))
    });
    let revision = source
        .result
        .part((salt, head, unit, digits, read_at, pinned.as_deref()))
        .value();
    let listing_id = ui.id().with(("rspice.results.noise.listing", salt));
    let listing = match ui.data(|data| data.get_temp::<(u64, Arc<Listing>)>(listing_id)) {
        Some((held, listing)) if held == revision => listing,
        _ => {
            let lines = (source.lines)();
            let (order, leading) =
                listed_order(&lines, pinned.as_deref().map_or(&[], Vec::as_slice));
            let lines: Vec<ContributorLine> = order
                .into_iter()
                .map(|index| lines[index].clone())
                .collect();
            let listing = Arc::new(Listing {
                keys: lines
                    .iter()
                    .map(|line| RowKey::Text(format!("{}\u{1f}{}", line.device, line.mechanism)))
                    .collect(),
                lines,
                leading,
            });
            ui.data_mut(|data| data.insert_temp(listing_id, (revision, Arc::clone(&listing))));
            listing
        }
    };
    let lines = &listing.lines;
    let groups = if listing.leading > 0 {
        vec![
            Group::new("Pinned", 0),
            Group::new("Contributors", listing.leading),
        ]
    } else {
        Vec::new()
    };
    let number = |value: Option<f64>, unit: &str| {
        value.map_or_else(Cell::absent, |value| {
            Cell::number(crate::phase_noise::plain(value, unit, digits))
                .sort_by(SortKey::Number(value))
        })
    };
    let row_cells = |row: usize| -> Vec<Cell> {
        let line = &lines[row];
        let mut figure = number(line.figure, unit);
        if let (None, Some(why)) = (line.figure, line.figure_absent) {
            figure = figure.hint(why);
        }
        vec![
            Cell::number(line.rank.to_string()).sort_by(SortKey::Number(line.rank as f64)),
            Cell::text(line.device.as_str()).sort_by(SortKey::Text(line.device.clone())),
            if line.mechanism.is_empty() {
                Cell::empty()
            } else {
                Cell::text(line.mechanism.as_str()).sort_by(SortKey::Text(line.mechanism.clone()))
            },
            figure,
            line.share_pct.map_or_else(Cell::absent, |share| {
                Cell::number(crate::presentation::fixed_places(
                    share,
                    crate::presentation::SHARE_PLACES,
                ))
                .sort_by(SortKey::Number(share))
            }),
        ]
    };
    let widest = widest_cells(
        ui,
        salt,
        revision,
        &NAMED.map(|named| !named),
        lines.len(),
        row_cells,
    );
    let columns = contributor_columns(ui, format!("{head} ({unit})"), &widest);
    let id = format!("rspice.results.noise.{salt}");
    let response = with_table_state(ui, salt, |ui, state| {
        DataTable::new(&id, &columns, lines.len())
            .state(state)
            .keys(&listing.keys)
            .freeze(2)
            .groups(&groups)
            .revision(revision)
            .show(ui, row_cells)
    });
    let mut changed = false;
    let mut shown = response
        .activate
        .and_then(|row| lines.get(row))
        .map(|line| line.device.clone());
    table_row_menu(ui, salt, response.context_menu, |ui, row| {
        let Some(line) = lines.get(row) else {
            return;
        };
        let refusal = locate(&line.device);
        let show = ui.add_enabled(refusal.is_none(), egui::Button::new("Show on schematic"));
        match refusal {
            Some(refusal) => {
                use rspice_ui_kit::widgets::MenuRowReason;
                let _ = show.menu_row_reason(refusal);
            }
            None if show.clicked() => {
                shown = Some(line.device.clone());
                ui.close();
            }
            None => {}
        }
        if let Some(pins) = pinned.as_mut() {
            let at = pins.iter().position(|pin| line.is(pin));
            let label = if at.is_some() { "Unpin" } else { "Pin to top" };
            if ui.button(label).clicked() {
                match at {
                    Some(at) => {
                        pins.remove(at);
                    }
                    None => pins.push(line.pin()),
                }
                changed = true;
                ui.close();
            }
        }
        if ui.button("Copy row").clicked() {
            let exact =
                |value: Option<f64>| value.map_or_else(String::new, |value| value.to_string());
            ui.ctx().copy_text(format!(
                "{}\t{}\t{}\t{}\t{}",
                line.rank,
                line.device,
                line.mechanism,
                exact(line.figure),
                exact(line.share_pct)
            ));
            ui.close();
        }
    });
    ContributorResponse {
        pins_changed: changed,
        shown,
    }
}

/// Which of the table's columns hold names, which are not set in mono.
const NAMED: [bool; 5] = [false, true, true, false, false];

/// The contributor table's columns: the rank and the two figures as wide as
/// their heads and widest values, and the device and mechanism, which share
/// what the figures leave, as wide as their longest names when the pane
/// allows. In a narrower pane a long name elides, never a figure.
fn contributor_columns(ui: &Ui, figure_head: String, widest: &WidestCells) -> [Column; 5] {
    let heads = ["#", "Device", "Noise", figure_head.as_str(), "Share (%)"];
    let fitting: Vec<Fitting> = heads
        .iter()
        .zip(NAMED)
        .zip(widest.iter())
        .map(|((head, name), cells)| Fitting {
            head: (*head).to_owned(),
            tooltip: None,
            align: if name { Align::Left } else { Align::Right },
            cells: cells.clone(),
        })
        .collect();
    let widths = crate::presentation::details_column_widths(
        ui,
        &[&fitting],
        &NAMED,
        crate::presentation::details_table_room(ui),
    );
    [
        Column::number("#", widths[0]),
        Column::name("Device", widths[1]),
        Column::name("Noise", widths[2]),
        Column::number(figure_head, widths[3]),
        Column::number("Share (%)", widths[4]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(device: &str, mechanism: &str) -> PinnedContributor {
        PinnedContributor {
            device: device.to_owned(),
            mechanism: mechanism.to_owned(),
        }
    }

    #[test]
    fn pinned_contributors_lead_in_the_order_pinned_and_every_contributor_is_listed_once() {
        let devices: Vec<String> = (1..=40).map(|rank| format!("D{rank}")).collect();
        let lines: Vec<_> = devices
            .iter()
            .enumerate()
            .map(|(index, device)| ContributorLine {
                rank: index + 1,
                device: device.clone(),
                mechanism: "thermal".to_owned(),
                figure: Some(1.0 / (index + 1) as f64),
                figure_absent: None,
                share_pct: None,
            })
            .collect();
        // A pin names its device and mechanism both; a source the run no
        // longer ranks is skipped.
        let pinned = [
            pin("Dgone", "shot"),
            pin("D20", "thermal"),
            pin("D5", "flicker"),
            pin("D37", "thermal"),
        ];

        let (order, leading) = listed_order(&lines, &pinned);
        assert_eq!(leading, 2);
        assert_eq!(&order[..2], &[19, 36]);
        let mut listed = order.clone();
        listed.sort_unstable();
        assert_eq!(listed, (0..40).collect::<Vec<_>>());
        assert_eq!(&order[2..5], &[0, 1, 2]);

        let (order, leading) = listed_order(&lines, &[]);
        assert_eq!(leading, 0);
        assert_eq!(order, (0..40).collect::<Vec<_>>());
    }
    /// A double-click on a contributor's row asks for its device on the
    /// schematic, as a waveform's probe does.
    #[test]
    fn a_double_click_on_a_contributor_asks_for_its_device_on_the_schematic() {
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let made = std::cell::Cell::new(0);
        let source = Contributors {
            result: ResultIdentity::fixture(),
            read_at: None,
            salt: "test",
            figure: ("Power", "V2"),
            lines: &|| {
                made.set(made.get() + 1);
                [(1, "R1"), (2, "M1")]
                    .map(|(rank, device)| ContributorLine {
                        rank,
                        device: device.to_owned(),
                        mechanism: "thermal".to_owned(),
                        figure: Some(1e-12),
                        figure_absent: None,
                        share_pct: Some(50.0),
                    })
                    .to_vec()
            },
        };
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                events,
                ..Default::default()
            };
            let mut response = ContributorResponse::default();
            let (_, geometry) = rspice_ui_kit::probe::pass(&ctx, input, |ui| {
                response = contributor_table(ui, &source, 4, None, &|_| None);
            });
            (response, geometry)
        };
        let (_, geometry) = frame(Vec::new());
        let row = geometry
            .one("table.line.1")
            .expect("M1's row is shown")
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos: row,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (response, _) = frame(vec![
            egui::Event::PointerMoved(row),
            button(true),
            button(false),
            button(true),
            button(false),
        ]);
        assert_eq!(response.shown.as_deref(), Some("M1"));
        assert!(!response.pins_changed);
        assert_eq!(made.get(), 1, "one list for as long as the result holds");
    }
}
