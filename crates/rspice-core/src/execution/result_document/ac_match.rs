//! Reconcile an AC mismatch report with the frequency axis it is drawn on.

use super::*;
use std::collections::BTreeSet;

fn invalid(detail: impl Into<String>) -> ResultDocumentError {
    ResultDocumentError::Malformed {
        location: "AC mismatch report",
        detail: detail.into(),
    }
}

/// How far an untrimmed, independent list may sit from the spread it
/// accounts for. The engine sums in extended range and this check in
/// binary64, so the two agree to rounding, far inside this.
const RECONCILE_TOLERANCE: f64 = 1.0e-9;

/// The real samples of the named spread signal.
fn spread<'a>(
    document: &'a AnalysisResultDocument,
    name: &str,
) -> Result<&'a [Option<f64>], ResultDocumentError> {
    let signal = document
        .signals
        .iter()
        .find(|signal| signal.descriptor.canonical_name() == name)
        .ok_or_else(|| invalid(format!("AC mismatch report has no '{name}' signal")))?;
    let SeriesValues::Real { samples } = &signal.values else {
        return Err(invalid(format!(
            "AC mismatch '{name}' is not a real series"
        )));
    };
    if samples.iter().flatten().any(|sample| *sample < 0.0) {
        return Err(invalid(format!(
            "AC mismatch '{name}' has a negative spread"
        )));
    }
    Ok(samples)
}

/// One contributor's contribution, as real and imaginary parts, and share at
/// a frequency. Its series were checked against the axis first, so a missing
/// value is a contradiction, not a short series.
fn at(
    contributor: &AcMatchContributorDocument,
    index: usize,
) -> Result<(f64, f64, f64), ResultDocumentError> {
    match (
        contributor.contributions.get(index),
        contributor.shares.get(index),
    ) {
        (Some(sample), Some(&share)) => Ok((sample.real, sample.imaginary, share)),
        _ => Err(invalid(format!(
            "{} {} has no value at frequency {index}",
            contributor.instance, contributor.parameter
        ))),
    }
}

pub(super) fn validate(
    document: &AnalysisResultDocument,
    abort: &dyn AbortSignal,
) -> Result<(), ResultDocumentError> {
    let ResultPayload::AcMatch(payload) = &document.payload else {
        return Ok(());
    };
    check_abort(abort)?;
    let points = document.point_count;
    if points == 0
        || !matches!(
            document.axes.as_slice(),
            [axis] if axis.kind == ResultAxisKind::Frequency
        )
    {
        return Err(invalid(
            "AC mismatch is reported on exactly one non-empty frequency axis",
        ));
    }
    if payload.sigma_multiplier <= 0.0 {
        return Err(invalid("the quoted sigma multiple must be positive"));
    }
    let deviation = spread(document, "sigma_deviation")?;
    // The deviation is the one spread defined at every frequency; magnitude
    // and phase may be absent where the response is no larger than it.
    if deviation.iter().any(Option::is_none) {
        return Err(invalid("the deviation sigma is missing at a frequency"));
    }
    spread(document, "sigma_magnitude")?;
    spread(document, "sigma_phase")?;
    let mut identities = BTreeSet::new();
    let mut previous: Option<f64> = None;
    for contributor in &payload.contributors {
        check_abort(abort)?;
        if !identities.insert((
            contributor.scope.tag(),
            contributor.instance.to_ascii_lowercase(),
            contributor.parameter.to_ascii_lowercase(),
        )) {
            return Err(invalid("duplicate statistical contributor identity"));
        }
        if contributor.sigma_parameter < 0.0 {
            return Err(invalid(format!(
                "contributor {} {} has a negative parameter sigma",
                contributor.instance, contributor.parameter
            )));
        }
        if contributor.contributions.len() != points || contributor.shares.len() != points {
            return Err(invalid(format!(
                "contributor {} {} has {} contribution(s) and {} share(s) for {points} \
                 frequencies",
                contributor.instance,
                contributor.parameter,
                contributor.contributions.len(),
                contributor.shares.len()
            )));
        }
        let peak = contributor
            .shares
            .iter()
            .fold(0.0, |peak: f64, share| peak.max(share.abs()));
        if previous.is_some_and(|previous| previous < peak) {
            return Err(invalid(format!(
                "contributor {} {} is out of the engine's rank order",
                contributor.instance, contributor.parameter
            )));
        }
        previous = Some(peak);
    }
    // A list that keeps every contributor of independent variables accounts
    // for the whole spread at every frequency: the squared contributions sum
    // to the deviation variance, and each share is a fraction of it.
    if payload.contributors.len() != payload.evaluated_contributors
        || payload.applied_correlations_mismatch != 0
        || payload.applied_correlations_process != 0
    {
        return Ok(());
    }
    for (index, sigma) in deviation.iter().flatten().enumerate() {
        check_abort(abort)?;
        let mut variance = 0.0;
        for contributor in &payload.contributors {
            let (real, imaginary, _) = at(contributor, index)?;
            variance += real * real + imaginary * imaginary;
        }
        let expected = sigma * sigma;
        if (variance - expected).abs() > RECONCILE_TOLERANCE * variance.max(expected) {
            return Err(invalid(format!(
                "the contributions at frequency {index} have variance {variance:e}, not the \
                 deviation's {expected:e}"
            )));
        }
        if *sigma == 0.0 {
            continue;
        }
        let mut sum = 0.0;
        for contributor in &payload.contributors {
            let (_, _, share) = at(contributor, index)?;
            if !(-RECONCILE_TOLERANCE..=1.0 + RECONCILE_TOLERANCE).contains(&share) {
                return Err(invalid(format!(
                    "independent share {share} of {} {} at frequency {index} is not a fraction",
                    contributor.instance, contributor.parameter
                )));
            }
            sum += share;
        }
        if (sum - 1.0).abs() > RECONCILE_TOLERANCE {
            return Err(invalid(format!(
                "every evaluated contributor is listed, but their shares at frequency {index} \
                 sum to {sum} rather than one"
            )));
        }
    }
    Ok(())
}
