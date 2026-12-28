//! Band-integrated noise contributors, conversion provenance and noise-figure presentation.

use egui::Ui;
use rspice_results::noise::NoiseSummary;
use rspice_results::result_presentation::ResultIdentity;
pub use rspice_results::visualization_document::PinnedContributor;
use rspice_ui_kit::panels::{section_header, section_header_words};
use rspice_ui_kit::plot::fmt_column_reading;
use rspice_ui_kit::widgets::measurement_table;
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

mod figure;
mod table;
pub use table::{ContributorLine, ContributorResponse};
pub(crate) use table::{Contributors, contributor_table};

/// Contributor evidence bound by the host to the displayed noise spectrum.
pub enum ContributorEvidence<'a> {
    /// The selected, qualified analysis retains a contributor summary.
    Retained {
        summary: &'a NoiseSummary,
        label: &'a str,
        /// Whose contributors they are.
        result: ResultIdentity,
    },
    /// A spectrum is displayed, but its analysis retained no contributor summary.
    NotRetained,
    /// No usable noise analysis is bound to the spectrum.
    Unavailable,
}

/// Show contributors for the host-selected analysis and its validated
/// noise-figure evidence. The reader's `pinned` contributors lead the
/// table; returns whether the reader changed them and the device they asked
/// to see on the schematic. `locate` says why a device cannot be shown
/// there.
pub fn right_panel(
    ui: &mut Ui,
    evidence: ContributorEvidence<'_>,
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
    pinned: &mut Vec<PinnedContributor>,
    locate: &dyn Fn(&str) -> Option<String>,
) -> ContributorResponse {
    let frequency = |hertz| crate::presentation::frequency_readout(quantity_policy, hertz, digits);
    let (summary, result) = match evidence {
        ContributorEvidence::Retained {
            summary, result, ..
        } => (summary, result),
        _ => {
            section_header(ui, "Contributors", None);
            crate::presentation::panel_note(
                ui,
                "No contributor data. Turn on contributor ranking in the noise analysis.",
            );
            return ContributorResponse::default();
        }
    };

    // The band and both integrated totals are the "Noise spectrum" section
    // directly above this one, and the contributor count is the length of the
    // table directly below it.
    if let Some(conversion) = &summary.conversion {
        // Jitter is noise divided by slew, and the reference signal says what
        // the phase was measured against; the sampled phase and voltage are
        // bookkeeping.
        if let Some(sampling) = &conversion.sampling {
            section_header(ui, "Sampling", None);
            let mut rows = vec![(
                "Output slew",
                fmt_column_reading(sampling.output.slew_volts_per_second, "V/s", digits),
            )];
            if let Some(reference) = &sampling.reference {
                rows.push((
                    "Reference signal",
                    format!(
                        "V({},{})",
                        reference.node,
                        reference.reference.as_deref().unwrap_or("0")
                    ),
                ));
            }
            measurement_table(
                ui,
                &rows
                    .iter()
                    .map(|(label, value)| (*label, value.as_str()))
                    .collect::<Vec<_>>(),
            );
        }
        section_header(ui, "Sidebands", None);
        let requested = !conversion.input_source.is_empty();
        let rows = [
            (
                "Input source",
                if requested {
                    conversion.input_source.clone()
                } else {
                    "Not requested".into()
                },
            ),
            ("Carrier fundamental", frequency(conversion.carrier_hz)),
            (
                "Sideband in → out",
                if requested {
                    format!(
                        "{} → {}",
                        conversion.input_sideband, conversion.output_sideband
                    )
                } else {
                    conversion.output_sideband.to_string()
                },
            ),
            (
                "Input frequency band",
                if requested {
                    format!(
                        "{} … {}",
                        frequency(conversion.input_frequency(summary.band.0)),
                        frequency(conversion.input_frequency(summary.band.1))
                    )
                } else {
                    "Not requested".into()
                },
            ),
            (
                "Output frequency band",
                format!(
                    "{} … {}",
                    frequency(conversion.output_frequency(summary.band.0)),
                    frequency(conversion.output_frequency(summary.band.1))
                ),
            ),
        ];
        measurement_table(
            ui,
            &rows
                .iter()
                .map(|(label, value)| (*label, value.as_str()))
                .collect::<Vec<_>>(),
        );
    }
    if let Some(figure) = &summary.noise_figure {
        figure::show(ui, figure, digits);
    }

    if summary.rows.is_empty() {
        section_header(ui, "Contributors", None);
        crate::presentation::panel_note(
            ui,
            "No contributor data. Turn on contributor ranking in the noise analysis.",
        );
        return ContributorResponse::default();
    }
    section_header_words(ui, "Contributors", Some("band-integrated"));
    let lines = || {
        summary
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| ContributorLine {
                rank: index + 1,
                device: row.device.clone(),
                mechanism: row.mechanism.clone(),
                figure: Some(row.power),
                figure_absent: None,
                share_pct: Some(row.share_pct),
            })
            .collect()
    };
    contributor_table(
        ui,
        &Contributors {
            result,
            salt: "noise-contributors",
            figure: ("Power", summary.power_unit()),
            lines: &lines,
        },
        digits,
        Some(pinned),
        locate,
    )
}

/// The contributor table in its words, for a printed page: every source the
/// run ranked, the `pinned` ones first. `None` where it ranked none.
pub fn printed(
    summary: &NoiseSummary,
    digits: usize,
    pinned: &[PinnedContributor],
) -> Option<(String, crate::printed::PrintedTable)> {
    let lines: Vec<_> = summary
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| ContributorLine {
            rank: index + 1,
            device: row.device.as_str().into(),
            mechanism: row.mechanism.as_str().into(),
            figure: Some(row.power),
            figure_absent: None,
            share_pct: Some(row.share_pct),
        })
        .collect();
    let figure = ("Power", summary.power_unit());
    (!lines.is_empty()).then(|| {
        let title = "Contributors \u{b7} band-integrated".to_owned();
        (title, printed_contributors(&lines, figure, digits, pinned))
    })
}

/// `lines` as the contributor table lists them, in its words: the pinned ones
/// first, each figure in the unit the column's head names.
pub(crate) fn printed_contributors(
    lines: &[ContributorLine],
    (head, unit): (&str, &str),
    digits: usize,
    pinned: &[PinnedContributor],
) -> crate::printed::PrintedTable {
    let (order, _) = table::listed_order(lines, pinned);
    let absent = || "\u{2014}".to_owned();
    let rows = order.iter().map(|&index| {
        let line = &lines[index];
        vec![
            line.rank.to_string(),
            line.device.to_owned(),
            line.mechanism.to_owned(),
            line.figure.map_or_else(absent, |value| {
                crate::phase_noise::plain(value, unit, digits)
            }),
            line.share_pct.map_or_else(absent, |share| {
                crate::presentation::fixed_places(share, crate::presentation::SHARE_PLACES)
            }),
        ]
    });
    let figure = format!("{head} ({unit})");
    let heads = ["#", "Device", "Noise", &figure, "Share (%)"];
    let heads = heads.iter().map(|head| (*head).to_owned()).collect();
    (heads, rows.collect())
}
