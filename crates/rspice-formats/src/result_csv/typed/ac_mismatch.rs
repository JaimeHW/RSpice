//! An AC mismatch study as one table: a row for every contributor at every
//! frequency, with that frequency's response and spreads repeated beside it.
//!
//! A share read without the spread it divides says nothing, so each row
//! carries both; the contributions keep their real and imaginary parts, the
//! shares their signs, and every number is exact. At each frequency the
//! contributors are ranked as the Results sheet ranks them there, largest
//! share first with a tie in the engine's order, and the running share follows
//! that rank. A frequency of a study that kept no contributor still has its
//! row, with the contributor fields empty.
use super::{EncodedTypedCsv, TypedCsvSummary, csv_text};
use rspice_results::ac_mismatch::AcMismatchEvidence;

const HEAD: &str = "frequency_hz,rank,instance,parameter,scope,sigma_parameter,\
                    contribution_real,contribution_imaginary,contribution_magnitude,share,\
                    cumulative_share,output,output_unit,nominal_real,nominal_imaginary,\
                    sigma_deviation,sigma_magnitude,sigma_phase_degrees,sigma_multiplier,\
                    quoted_sigma,evaluated_contributors,applied_correlations_mismatch,\
                    applied_correlations_process\n";

pub(super) fn prepare(evidence: &AcMismatchEvidence) -> EncodedTypedCsv {
    let exact = |value: f64| format!("{value:.17e}");
    let stated = |value: Option<f64>| value.map(exact).unwrap_or_default();
    let output = csv_text(&evidence.output);
    let unit = csv_text(&evidence.output_unit);
    let mut contents = String::from(HEAD);
    for (point, frequency) in evidence.frequencies.iter().enumerate() {
        let deviation = evidence.sigma_deviation[point];
        let facts = [
            output.clone(),
            unit.clone(),
            exact(evidence.nominal_real[point]),
            exact(evidence.nominal_imaginary[point]),
            exact(deviation),
            stated(evidence.sigma_magnitude[point]),
            stated(evidence.sigma_phase_degrees[point]),
            exact(evidence.sigma_multiplier),
            exact(deviation * evidence.sigma_multiplier),
            evidence.evaluated_contributors.to_string(),
            evidence.applied_correlations_mismatch.to_string(),
            evidence.applied_correlations_process.to_string(),
        ]
        .join(",");
        if evidence.contributors.is_empty() {
            contents.push_str(&format!("{},,,,,,,,,,,{facts}\n", exact(*frequency)));
            continue;
        }
        let mut order: Vec<_> = evidence.contributors.iter().collect();
        order.sort_by(|a, b| b.shares[point].abs().total_cmp(&a.shares[point].abs()));
        let mut running = 0.0;
        for (rank, row) in order.into_iter().enumerate() {
            let real = row.contribution_real[point];
            let imaginary = row.contribution_imaginary[point];
            let share = row.shares[point];
            running += share;
            let fields = [
                exact(*frequency),
                (rank + 1).to_string(),
                csv_text(&row.instance),
                csv_text(&row.parameter),
                row.scope.tag().to_owned(),
                exact(row.sigma_parameter),
                exact(real),
                exact(imaginary),
                exact(real.hypot(imaginary)),
                exact(share),
                exact(running),
            ]
            .join(",");
            contents.push_str(&format!("{fields},{facts}\n"));
        }
    }
    EncodedTypedCsv {
        contents,
        summary: TypedCsvSummary::AcMismatch {
            frequency_count: evidence.frequencies.len(),
            retained_contributors: evidence.retained_contributors(),
            evaluated_contributors: evidence.evaluated_contributors,
        },
    }
}
