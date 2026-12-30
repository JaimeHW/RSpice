//! Retained QPNOISE integrals and contributor rankings alongside the plots.
use crate::noise_contrib::{ContributorLine, Contributors, contributor_table};
use crate::presentation::{frequency_readout, panel_note};
use rspice_results::engine_evidence::{
    QpnoiseAnalysisResult, QpnoiseIntegrationMethod, QpnoiseObservation, QpnoiseUnavailable,
    QpnoiseValue, QpxfQuantity,
};
use rspice_results::result_presentation::ResultIdentity;
use rspice_ui_kit::panels::section_header;
use rspice_ui_kit::plot::fmt_column_reading;
use rspice_ui_kit::widgets::measurement_table;
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

fn unavailable_reason(why: QpnoiseUnavailable) -> &'static str {
    match why {
        QpnoiseUnavailable::ZeroInputTransfer => "zero input transfer",
        QpnoiseUnavailable::OutsideNumericRange => "outside numerical range",
        QpnoiseUnavailable::NoFrequencyInterval => "a frequency interval is required",
        QpnoiseUnavailable::NegativeIntegrationFrequency => {
            "integration band includes negative frequencies"
        }
        QpnoiseUnavailable::IncompleteIntegrationBand => {
            "sweep does not cover the integration band"
        }
        QpnoiseUnavailable::UndefinedIntegrationSample => "integration contains undefined samples",
    }
}

fn value(v: QpnoiseValue, unit: &str, digits: usize) -> String {
    match v {
        QpnoiseValue::Finite(v) => fmt_column_reading(v, unit, digits),
        QpnoiseValue::Unavailable(why) => format!("Unavailable: {}", unavailable_reason(why)),
    }
}

/// Every source the run ranked, in its order, each with its rms at the
/// output and its share; a source the run holds no rms for says why.
fn ranked_lines(
    names: &[String],
    ranking: impl IntoIterator<Item = (usize, f64)>,
    rms: Option<&[QpnoiseValue]>,
) -> Vec<ContributorLine> {
    ranking
        .into_iter()
        .enumerate()
        .filter_map(|(rank, (source, share))| {
            let value = rms.and_then(|rms| rms.get(source));
            Some(ContributorLine {
                rank: rank + 1,
                device: names.get(source)?.clone(),
                mechanism: String::new(),
                figure: match value {
                    Some(QpnoiseValue::Finite(value)) => Some(*value),
                    _ => None,
                },
                figure_absent: match value {
                    Some(QpnoiseValue::Unavailable(why)) => Some(unavailable_reason(*why)),
                    _ => None,
                },
                share_pct: Some(share),
            })
        })
        .collect()
}
/// Render measurements from source-qualified retained QPNOISE evidence.
///
/// Every value is a row: the integration band, each output's RMS figures and
/// each contributor's share are facts with names, and they sit on the same
/// label/value grid as the rest of the inspector rather than as sentences on
/// its edge. Returns the contributor the reader asked to see on the
/// schematic; `locate` says why a device cannot be shown there.
pub fn summary(
    ui: &mut egui::Ui,
    (response, result): (&QpnoiseAnalysisResult, ResultIdentity),
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
    locate: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut shown = None;
    section_header(ui, "Noise", None);
    let request = &response.metadata.request;
    if let Some(integration) = &request.integration {
        let band = match integration.band_hz {
            Some([low, high]) => format!(
                "{} – {}",
                frequency_readout(quantity_policy, low, digits),
                frequency_readout(quantity_policy, high, digits)
            ),
            None => "full output band".into(),
        };
        let method = match integration.method {
            QpnoiseIntegrationMethod::Linear => "linear",
            QpnoiseIntegrationMethod::LogLog => "log-log",
        };
        let integration = format!("{band} · {method}");
        measurement_table(ui, &[("Integration", integration.as_str())]);
    }
    for (index, spectrum) in response.outputs.iter().enumerate() {
        let output = &request.outputs[index];
        let (name, unit) = match &output.observation {
            QpnoiseObservation::Voltage { positive, negative } => {
                (format!("V({positive},{negative})"), "V")
            }
            QpnoiseObservation::BranchCurrent { branch } => (format!("I({branch})"), "A"),
        };
        section_header(ui, &format!("Output {}: {name}", index + 1), None);
        let mut rows: Vec<(String, String)> = Vec::new();
        if let Some(integral) = &spectrum.integrated {
            rows.push((
                "Output RMS".into(),
                value(integral.output_rms, unit, digits),
            ));
            if let Some(input) = integral.input_rms {
                let unit = if response
                    .metadata
                    .input_source
                    .as_ref()
                    .is_some_and(|i| i.quantity == QpxfQuantity::Current)
                {
                    "A"
                } else {
                    "V"
                };
                rows.push(("Input RMS".into(), value(input, unit, digits)));
            }
        }
        let unavailable = spectrum
            .input_noise
            .iter()
            .flatten()
            .chain(spectrum.noise_figure_db.iter().flatten())
            .filter(|v| matches!(v, QpnoiseValue::Unavailable(_)))
            .count();
        if unavailable > 0 {
            rows.push((
                "Undefined points".into(),
                format!("{unavailable} (see CSV)"),
            ));
        }
        let refs: Vec<(&str, &str)> = rows
            .iter()
            .map(|(name, reading)| (name.as_str(), reading.as_str()))
            .collect();
        measurement_table(ui, &refs);
        // Without a ranking there is no order to list in, and listing every
        // noise source in the circuit is not a contributor list; the
        // "ranking unavailable" line below says so instead.
        if let Some(ranking) = &spectrum.ranking {
            let lines = || {
                let names: Vec<String> = response
                    .contributors()
                    .into_iter()
                    .map(|contributor| contributor.name)
                    .collect();
                ranked_lines(
                    &names,
                    ranking
                        .iter()
                        .map(|rank| (rank.contributor_index, rank.percentage)),
                    spectrum
                        .integrated
                        .as_ref()
                        .map(|integral| integral.contributor_rms.as_slice()),
                )
            };
            shown = shown.or(contributor_table(
                ui,
                &Contributors {
                    result,
                    read_at: None,
                    salt: &format!("qpnoise-contributors-{index}"),
                    figure: ("RMS", unit),
                    lines: &lines,
                },
                digits,
                None,
                locate,
            )
            .shown);
        }
        if request.contributor_ranking && spectrum.ranking.is_none() {
            panel_note(
                ui,
                "Contributor ranking unavailable for this integration band.",
            );
        }
    }
    shown
}

/// Each output's noise in the sheet's words, for a printed page: its totals
/// over the band, then the sources the run ranked for it.
pub fn printed(
    response: &QpnoiseAnalysisResult,
    digits: usize,
) -> Vec<(String, crate::printed::PrintedTable)> {
    let contributors = response.contributors();
    let names: Vec<_> = contributors
        .iter()
        .map(|contributor| contributor.name.as_str().into())
        .collect();
    let metadata = &response.metadata;
    let mut tables = Vec::new();
    for (index, spectrum) in response.outputs.iter().enumerate() {
        let (name, unit) = match &metadata.request.outputs[index].observation {
            QpnoiseObservation::Voltage { positive, negative } => {
                (format!("V({positive},{negative})"), "V")
            }
            QpnoiseObservation::BranchCurrent { branch } => (format!("I({branch})"), "A"),
        };
        let title = format!("Output {}: {name}", index + 1);
        if let Some(integral) = &spectrum.integrated {
            let mut rows = vec![("Output RMS", value(integral.output_rms, unit, digits))];
            if let Some(input) = integral.input_rms {
                let current = metadata
                    .input_source
                    .as_ref()
                    .is_some_and(|input| input.quantity == QpxfQuantity::Current);
                rows.push((
                    "Input RMS",
                    value(input, if current { "A" } else { "V" }, digits),
                ));
            }
            tables.push((title.clone(), crate::printed::printed_card(rows)));
        }
        if let Some(ranking) = &spectrum.ranking {
            let lines = ranked_lines(
                &names,
                ranking
                    .iter()
                    .map(|rank| (rank.contributor_index, rank.percentage)),
                spectrum
                    .integrated
                    .as_ref()
                    .map(|integral| integral.contributor_rms.as_slice()),
            );
            tables.push((
                format!("{title} \u{b7} contributors"),
                crate::noise_contrib::printed_contributors(&lines, ("RMS", unit), digits, &[]),
            ));
        }
    }
    tables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_the_run_ranks_is_listed_in_its_order() {
        let names: Vec<String> = (0..25).map(|index| format!("R{index}")).collect();
        let mut rms: Vec<QpnoiseValue> = (0..25)
            .map(|index| QpnoiseValue::Finite(1.0e-6 * f64::from(index + 1)))
            .collect();
        rms[3] = QpnoiseValue::Unavailable(QpnoiseUnavailable::ZeroInputTransfer);
        let ranking = (0..25).rev().map(|source| (source, 4.0));

        let lines = ranked_lines(&names, ranking, Some(&rms));
        assert_eq!(lines.len(), 25);
        assert_eq!((lines[0].rank, lines[0].device.as_str()), (1, "R24"));
        assert_eq!(lines[0].figure, Some(1.0e-6 * 25.0));
        assert_eq!((lines[24].rank, lines[24].device.as_str()), (25, "R0"));
        let refused = &lines[21];
        assert_eq!((refused.device.as_str(), refused.figure), ("R3", None));
        assert_eq!(refused.figure_absent, Some("zero input transfer"));
    }
}
