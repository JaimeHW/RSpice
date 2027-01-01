//! What a locked reference promises: which runs may be one, the tolerances a
//! run is judged against it by, and the documents that record the outcome.
//!
//! An exported verdict is only meaningful if the reference it cites cannot
//! have moved underneath it, so the documents name both runs by a digest of
//! what they hold and of what they were made from, and the tolerances by a
//! digest of theirs.

use super::reference_rows::{ReferenceRow, RegressionVerdict, Values, share_a_target};
use super::*;

pub(super) fn active_regression_specification_policy(
    model: &Model,
) -> crate::state::RegressionSpecificationPolicy {
    model
        .sim_setup
        .analysis_plan
        .as_ref()
        .and_then(|plan| model.workspace.content.plan_data(plan.id()))
        .map(|payload| payload.specification_policy.regression)
        .unwrap_or_default()
}

pub(super) const fn regression_requires_waveforms(
    policy: crate::state::RegressionSpecificationPolicy,
) -> bool {
    matches!(
        policy,
        crate::state::RegressionSpecificationPolicy::LimitAndWaveform
    )
}

/// Why the run read now is held against no reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NoPair {
    /// No run is read.
    NoRun,
    /// The test names no reference.
    NoReference,
    /// One of the two cannot be compared: why, as a sentence that names it.
    Because(String),
}

/// The reference of the open test and the run read now, where the two can be
/// compared.
pub(super) fn regression_run_pair<'m>(
    model: &'m Model,
    simulate: &SimulateState,
) -> Result<
    (
        &'m crate::state::SimulationRun,
        &'m crate::state::SimulationRun,
    ),
    NoPair,
> {
    let current = model.simulation.active_run().ok_or(NoPair::NoRun)?;
    let plan_id = model
        .sim_setup
        .analysis_plan
        .as_ref()
        .map(crate::simulation::plan::SimulationPlan::id)
        .ok_or_else(|| NoPair::Because("No test is open.".to_owned()))?;
    validate_regression_run_for_plan(current, plan_id).map_err(NoPair::Because)?;
    let chosen = active_regression_baseline(model, simulate).ok_or(NoPair::NoReference)?;
    if chosen == current.run_id {
        return Err(NoPair::Because(format!(
            "Run {} is the reference. Select a later run to compare it with.",
            current.id
        )));
    }
    let reference = model
        .simulation
        .retained
        .run_by_stable_id(chosen)
        .ok_or_else(|| {
            NoPair::Because("The reference run was deleted. Choose another.".to_owned())
        })?;
    validate_regression_run_for_plan(reference, plan_id)
        .map_err(|why| NoPair::Because(format!("{why} It is the reference; choose another.")))?;
    Ok((reference, current))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RegressionRunSeal {
    pub(super) content_digest: crate::product::ContentDigest,
    pub(super) authority_digest: crate::product::ContentDigest,
}

pub(super) fn digest_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

pub(super) fn digest_text(hasher: &mut Sha256, value: &str) {
    digest_bytes(hasher, value.as_bytes());
}

pub(super) fn digest_optional_text(hasher: &mut Sha256, value: Option<&str>) {
    hasher.update([u8::from(value.is_some())]);
    if let Some(value) = value {
        digest_text(hasher, value);
    }
}

pub(super) fn digest_optional_f64(hasher: &mut Sha256, value: Option<f64>) {
    hasher.update([u8::from(value.is_some())]);
    if let Some(value) = value {
        hasher.update(value.to_bits().to_le_bytes());
    }
}

pub(super) fn regression_authority_digest(
    receipt: &crate::state::PreparedRunReceipt,
) -> crate::product::ContentDigest {
    let mut digest = Sha256::new();
    digest.update(b"rspice-regression-run-authority-v1\0");
    digest.update([match receipt.source_domain() {
        crate::state::AnalysisResultSourceDomain::SimulationPlan => 0,
        crate::state::AnalysisResultSourceDomain::ManualDeck => 1,
        crate::state::AnalysisResultSourceDomain::LegacyUnclassified => 2,
    }]);
    match receipt.simulation_plan_id() {
        Some(id) => {
            digest.update([1]);
            digest.update(id.as_uuid().as_bytes());
        }
        None => digest.update([0]),
    }
    digest.update(receipt.project_revision().get().to_le_bytes());
    digest.update(receipt.prepared_snapshot_digest().as_bytes());
    digest.update(receipt.source_content_digest().as_bytes());
    digest.update(receipt.source_check_receipt().digest().as_bytes());
    digest.update((receipt.tasks().len() as u64).to_le_bytes());
    for task in receipt.tasks() {
        digest.update(task.instance_id().as_uuid().as_bytes());
        digest.update(task.source_revision().get().to_le_bytes());
        digest.update([task.analysis_kind_tag()]);
        digest.update(task.config_digest().as_bytes());
        digest.update((task.dependencies().len() as u64).to_le_bytes());
        for dependency in task.dependencies() {
            digest.update(dependency.as_uuid().as_bytes());
        }
    }
    crate::product::ContentDigest::from_bytes(digest.finalize().into())
}

pub(super) fn regression_content_digest(
    run: &crate::state::SimulationRun,
) -> crate::product::ContentDigest {
    let mut digest = Sha256::new();
    digest.update(b"rspice-regression-result-content-v2\0");
    digest.update((run.analyses.len() as u64).to_le_bytes());
    for analysis in &run.analyses {
        digest.update(analysis.id.to_le_bytes());
        digest.update([u8::from(analysis.success)]);
        digest_text(&mut digest, &analysis.label);
        digest_optional_text(&mut digest, analysis.error_message.as_deref());
        if let Some(provenance) = &analysis.provenance {
            digest.update([1]);
            digest.update([match provenance.source_domain() {
                crate::state::AnalysisResultSourceDomain::SimulationPlan => 0,
                crate::state::AnalysisResultSourceDomain::ManualDeck => 1,
                crate::state::AnalysisResultSourceDomain::LegacyUnclassified => 2,
            }]);
            digest.update(provenance.source_instance_id().as_uuid().as_bytes());
            digest.update(provenance.source_revision().get().to_le_bytes());
            digest.update(provenance.prepared_snapshot_digest().as_bytes());
        } else {
            digest.update([0]);
        }
        digest.update((analysis.measurements.len() as u64).to_le_bytes());
        for measurement in &analysis.measurements {
            digest_text(&mut digest, &measurement.name);
            digest_optional_f64(&mut digest, measurement.value);
            digest_optional_text(&mut digest, measurement.error.as_deref());
            digest.update([u8::from(measurement.passed)]);
            digest_optional_f64(&mut digest, measurement.expected);
            digest_optional_f64(&mut digest, measurement.tolerance);
        }
        digest.update((analysis.waveforms.len() as u64).to_le_bytes());
        for waveform in &analysis.waveforms {
            digest_text(&mut digest, &waveform.name);
            digest_samples(&mut digest, &waveform.x);
            digest_samples(&mut digest, &waveform.y);
            match &waveform.complex {
                Some(complex) => {
                    digest.update([1]);
                    digest_text(&mut digest, &complex.source_name);
                    digest_samples(&mut digest, &complex.real);
                    digest_samples(&mut digest, &complex.imag);
                }
                None => digest.update([0]),
            }
        }
    }
    crate::product::ContentDigest::from_bytes(digest.finalize().into())
}

/// A waveform's samples, by the digest of the column they are a window of and the window: the
/// same samples digest the same held in memory or stored, and a stored run is digested without
/// reading its rows on the frame.
fn digest_samples(digest: &mut Sha256, values: &rspice_results::waveform::WaveformValues) {
    use rspice_results::waveform::WindowLead;
    let identity = values.samples_identity();
    digest.update(identity.column);
    digest.update(identity.column_rows.to_le_bytes());
    digest.update(identity.window.first.to_le_bytes());
    digest.update(identity.window.rows.to_le_bytes());
    match identity.window.lead {
        WindowLead::None => digest.update([0]),
        WindowLead::Value(value) => {
            digest.update([1]);
            digest.update(value.to_bits().to_le_bytes());
        }
        WindowLead::Interpolated(fraction) => {
            digest.update([2]);
            digest.update(fraction.to_bits().to_le_bytes());
        }
    }
}

/// The receipt of a run that has every result it was to have, or why the
/// run cannot be compared, as a sentence that names it.
pub(super) fn validate_regression_run(
    run: &crate::state::SimulationRun,
) -> Result<&crate::state::PreparedRunReceipt, String> {
    let number = run.id;
    let receipt = run.prepared_receipt().ok_or_else(|| {
        format!("Run {number} did not record what it was to solve, so it cannot be compared.")
    })?;
    let failed = run
        .analyses
        .iter()
        .filter(|analysis| !analysis.success && !analysis.is_unfinished())
        .count();
    let planned = receipt.tasks().len();
    if failed > 0 {
        return Err(if failed == planned {
            format!("Run {number} failed.")
        } else {
            format!("Run {number} failed at {failed} of its {planned} analyses.")
        });
    }
    let unrun = run.unrun_solves().len();
    if unrun > 0 {
        return Err(if run.lifecycle.is_terminal() {
            format!(
                "Run {number} is incomplete: it has {} of its {planned} results.",
                planned.saturating_sub(unrun),
            )
        } else {
            format!("Run {number} has not finished.")
        });
    }
    run.validate_provenance()
        .map_err(|why| format!("The record of Run {number} is damaged: {why}."))?;
    Ok(receipt)
}

/// Validate both result completeness and the plan authority required by a
/// golden-regression contract. A complete manual-deck run or another plan's
/// run is still valid engineering data, but it is not a candidate or baseline
/// for this plan.
pub(super) fn validate_regression_run_for_plan(
    run: &crate::state::SimulationRun,
    plan_id: crate::product::SimulationPlanId,
) -> Result<&crate::state::PreparedRunReceipt, String> {
    use crate::state::AnalysisResultSourceDomain;
    if let Some(receipt) = run.prepared_receipt() {
        let of = match receipt.source_domain() {
            AnalysisResultSourceDomain::SimulationPlan
                if receipt.simulation_plan_id() == Some(plan_id) =>
            {
                None
            }
            AnalysisResultSourceDomain::SimulationPlan => Some("belongs to another test"),
            AnalysisResultSourceDomain::ManualDeck => Some("is of a deck, not of the open test"),
            AnalysisResultSourceDomain::LegacyUnclassified => Some("comes from an older project"),
        };
        if let Some(of) = of {
            return Err(format!("Run {} {of}.", run.id));
        }
    }
    validate_regression_run(run)
}

pub(super) fn regression_run_seal(
    run: &crate::state::SimulationRun,
) -> Result<RegressionRunSeal, String> {
    let receipt = validate_regression_run(run)?;
    Ok(RegressionRunSeal {
        content_digest: regression_content_digest(run),
        authority_digest: regression_authority_digest(receipt),
    })
}

pub(super) fn active_regression_baseline(
    model: &Model,
    simulate: &SimulateState,
) -> Option<crate::product::RunId> {
    let plan_id = model
        .sim_setup
        .analysis_plan
        .as_ref()
        .map(crate::simulation::plan::SimulationPlan::id)?;
    model
        .workspace
        .content
        .plan_data(plan_id)
        .and_then(|payload| payload.regression_baseline_run)
        .or(simulate.verification.regression_baseline_run)
        // One set while another test was open is that test's.
        .filter(|run| {
            let held = model.simulation.retained.run_by_stable_id(*run);
            held.is_none_or(|run| {
                run.evidence_domain(Some(plan_id)) != crate::state::EvidenceDomain::AnotherPlan
            })
        })
}

/// Whether the active plan can take `run_id` as its regression baseline
/// against the active run, and that plan when it can: the run is retained,
/// it and the active run are complete runs of the plan, they are two runs,
/// and they share a measurement or a waveform to compare. It is asked of what
/// is in memory, for the samples of either may still be read. The baseline
/// picker offers exactly the runs this accepts; a commit refuses the rest
/// with its reason, a sentence.
pub(super) fn regression_baseline_eligibility(
    model: &Model,
    run_id: crate::product::RunId,
) -> Result<crate::product::SimulationPlanId, String> {
    let plan_id = model
        .sim_setup
        .analysis_plan
        .as_ref()
        .map(crate::simulation::plan::SimulationPlan::id)
        .ok_or("No test is open.")?;
    let selected = model
        .simulation
        .retained
        .run_by_stable_id(run_id)
        .ok_or("That run is no longer in the project.")?;
    validate_regression_run_for_plan(selected, plan_id)?;
    let candidate = model
        .simulation
        .active_run()
        .ok_or("No run is selected to compare it with.")?;
    validate_regression_run_for_plan(candidate, plan_id)?;
    if candidate.run_id == run_id {
        return Err(format!("Run {} cannot be its own reference.", candidate.id));
    }
    if !share_a_target(selected, candidate) {
        return Err(format!(
            "Run {} and Run {} share no measurement or waveform.",
            selected.id, candidate.id
        ));
    }
    Ok(plan_id)
}

pub(super) fn commit_regression_baseline(
    cx: &mut Cx<'_, SimulateFeature>,
    run_id: crate::product::RunId,
) -> Result<(), String> {
    let plan_id = regression_baseline_eligibility(cx.model, run_id)?;

    let mut workspace = cx.model.workspace.clone();
    let mut setup = cx.model.sim_setup.clone();
    let mut simulation = cx.model.simulation.clone();
    workspace
        .content
        .ensure_active_plan_data(plan_id)
        .regression_baseline_run = Some(run_id);
    if !simulation.set_run_retention(run_id, crate::state::RunRetention::GoldenBaseline) {
        return Err("That run is no longer in the project.".to_owned());
    }
    setup
        .commit_active_plan_configuration_change(format!("chose run {run_id} as the reference"))
        .map_err(|error| format!("{error}."))?;
    cx.model.workspace = workspace;
    cx.model.sim_setup = setup;
    cx.model.simulation = simulation;
    invalidate_plan_bound_preflight(cx);
    cx.state.verification.regression_baseline_run = Some(run_id);
    cx.state.verification.reference_edit = None;
    Ok(())
}

pub(super) fn format_regression_window(
    window: Option<crate::state::RegressionComparisonWindow>,
) -> String {
    window.map_or_else(
        || "full domain".to_owned(),
        |window| {
            format!(
                "{} … {}",
                crate::simulation::dialog::options::format_si_value(window.start),
                crate::simulation::dialog::options::format_si_value(window.end)
            )
        },
    )
}

/// A tolerance rule in the words its Reference cell states it, and a reader
/// enters it: `abs 10m + rel 2 %` allows the sum of an absolute and a
/// relative change, `max(abs 10m, rel 2 %)` the larger of the two at each
/// point, and a waveform's rule adds the time skew it allows and the window it
/// is compared over when it sets them: `abs 20m + rel 2 % · skew 20n · 0 … 3u`.
pub(super) fn format_tolerance_rule(rule: &crate::state::RegressionToleranceRule) -> String {
    let relative = format!("{:.6}", rule.relative_tolerance * 100.0);
    let relative = format!(
        "rel {} %",
        relative.trim_end_matches('0').trim_end_matches('.')
    );
    let absolute = format!(
        "abs {}",
        crate::simulation::dialog::options::format_si_value(rule.absolute_tolerance)
    );
    let mut text = match rule.method {
        crate::state::RegressionComparisonMethod::PointwiseRelative => {
            format!("max({absolute}, {relative})")
        }
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope => {
            if rule.relative_tolerance == 0.0 {
                absolute
            } else if rule.absolute_tolerance == 0.0 {
                relative
            } else {
                format!("{absolute} + {relative}")
            }
        }
    };
    if rule.target.kind == crate::state::RegressionTargetKind::Waveform {
        if rule.time_skew_allowance > 0.0 {
            text.push_str(&format!(
                " \u{00b7} skew {}",
                crate::simulation::dialog::options::format_si_value(rule.time_skew_allowance)
            ));
        }
        if rule.comparison_window.is_some() {
            text.push_str(&format!(
                " \u{00b7} {}",
                format_regression_window(rule.comparison_window)
            ));
        }
    }
    text
}

/// How far a rule lets a value in `unit` move, as the table and the plot's
/// legend state it: "150 mV", "2 %", "20 mV + 2 %".
pub(super) fn allowance_words(rule: &crate::state::RegressionToleranceRule, unit: &str) -> String {
    let percent = format!("{:.6}", rule.relative_tolerance * 100.0);
    let relative = format!("{} %", percent.trim_end_matches('0').trim_end_matches('.'));
    let absolute = format_value(rule.absolute_tolerance, unit);
    match rule.method {
        crate::state::RegressionComparisonMethod::PointwiseRelative => {
            format!("max({absolute}, {relative})")
        }
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope => {
            if rule.relative_tolerance == 0.0 {
                absolute
            } else if rule.absolute_tolerance == 0.0 {
                relative
            } else {
                format!("{absolute} + {relative}")
            }
        }
    }
}

pub(super) fn parse_regression_window(
    text: &str,
) -> Result<Option<crate::state::RegressionComparisonWindow>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("full domain") {
        return Ok(None);
    }
    let bounds = trimmed
        .split_once('…')
        .or_else(|| trimmed.split_once(".."))
        .ok_or_else(|| "comparison window must be 'start … end' or 'full domain'".to_owned())?;
    let parse = |value: &str| {
        crate::quantity::parse_typed_value(value.trim())
            .map_err(|error| format!("invalid comparison-window bound: {error}"))
    };
    let window = crate::state::RegressionComparisonWindow {
        start: parse(bounds.0)?,
        end: parse(bounds.1)?,
    };
    if window.start > window.end {
        return Err("comparison-window start must not exceed its end".to_owned());
    }
    Ok(Some(window))
}

/// `text` without `word` in front of it, ignoring case.
fn strip_word<'t>(text: &'t str, word: &str) -> Option<&'t str> {
    text.get(..word.len())
        .filter(|head| head.eq_ignore_ascii_case(word))
        .map(|_| &text[word.len()..])
}

/// The terms of a sum, split on each `+` that is not an exponent's sign.
fn sum_terms(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut terms = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        let exponent = index >= 2
            && matches!(bytes[index - 1], b'e' | b'E')
            && bytes[index - 2].is_ascii_digit();
        if *byte == b'+' && !exponent {
            terms.push(&text[start..index]);
            start = index + 1;
        }
    }
    terms.push(&text[start..]);
    terms
}

/// The rule a reader entered in a Reference tolerance cell, in the words
/// [`format_tolerance_rule`] states one in; `None` for an empty cell, which
/// leaves the target without a rule. A bare number is an absolute allowance
/// and a number with `%` a relative one, so `10m + 2 %` reads as
/// `abs 10m + rel 2 %`.
pub(super) fn parse_tolerance_rule(
    text: &str,
    target: &crate::state::RegressionTargetSelector,
) -> Result<Option<crate::state::RegressionToleranceRule>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let nonnegative = |text: &str, label: &str| {
        let value = crate::quantity::parse_typed_value(text.trim())
            .map_err(|error| format!("the {label} is not a value: {error}"))?;
        if !value.is_finite() || value < 0.0 {
            Err(format!("the {label} must be a finite value of at least 0"))
        } else {
            Ok(value)
        }
    };
    let mut parts = text.split('\u{00b7}').map(str::trim);
    let allowance = parts.next().unwrap_or_default();
    let mut rule = crate::state::RegressionToleranceRule {
        target: target.clone(),
        method: crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope,
        absolute_tolerance: 0.0,
        relative_tolerance: 0.0,
        time_skew_allowance: 0.0,
        comparison_window: None,
    };
    let terms = match strip_word(allowance, "max(").and_then(|inner| inner.strip_suffix(')')) {
        Some(inner) => {
            rule.method = crate::state::RegressionComparisonMethod::PointwiseRelative;
            inner.split(',').collect()
        }
        None => sum_terms(allowance),
    };
    let (mut absolute, mut relative) = (None, None);
    for term in terms {
        let term = term.trim();
        if term.is_empty() {
            return Err("a term of the tolerance is empty".to_owned());
        }
        let (is_relative, value) = if let Some(value) = strip_word(term, "rel") {
            (true, value.trim())
        } else if let Some(value) = strip_word(term, "abs") {
            (false, value.trim())
        } else {
            (term.ends_with('%'), term)
        };
        if is_relative {
            let value = value.strip_suffix('%').unwrap_or(value);
            let percent = nonnegative(value, "relative tolerance")?;
            if relative.replace(percent / 100.0).is_some() {
                return Err("the relative tolerance is given twice".to_owned());
            }
        } else {
            if value.ends_with('%') {
                return Err("an absolute tolerance is not a percentage".to_owned());
            }
            if absolute
                .replace(nonnegative(value, "absolute tolerance")?)
                .is_some()
            {
                return Err("the absolute tolerance is given twice".to_owned());
            }
        }
    }
    rule.absolute_tolerance = absolute.unwrap_or(0.0);
    rule.relative_tolerance = relative.unwrap_or(0.0);
    for part in parts {
        if target.kind == crate::state::RegressionTargetKind::Measurement {
            return Err("a measurement's tolerance has no time skew or window".to_owned());
        }
        match strip_word(part, "skew") {
            Some(skew) => rule.time_skew_allowance = nonnegative(skew, "time skew")?,
            None => rule.comparison_window = parse_regression_window(part)?,
        }
    }
    rule.validate()?;
    Ok(Some(rule))
}

/// Make `rule` the tolerance the active plan holds for `target`, or leave the
/// target without one when `rule` is `None`: one plan commit, and the line
/// its receipt states; `None` when the plan already held exactly that.
pub(super) fn commit_regression_tolerance(
    cx: &mut Cx<'_, SimulateFeature>,
    target: &crate::state::RegressionTargetSelector,
    rule: Option<crate::state::RegressionToleranceRule>,
    name: &str,
) -> Result<Option<String>, String> {
    let plan = cx
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .ok_or_else(|| "no test is open".to_owned())?;
    if target.source_domain == crate::state::AnalysisResultSourceDomain::SimulationPlan
        && plan.instance(target.source_instance_id).is_none()
    {
        return Err(format!(
            "its analysis {} is no longer in the test",
            target.source_instance_id
        ));
    }
    let plan_id = plan.id();
    let detail = rule.as_ref().map_or_else(
        || format!("removed the tolerance of {name}"),
        |rule| {
            format!(
                "set the tolerance of {name} to {}",
                format_tolerance_rule(rule)
            )
        },
    );
    let mut workspace = cx.model.workspace.clone();
    let rules = &mut workspace
        .content
        .ensure_active_plan_data(plan_id)
        .regression_tolerances;
    match (rules.iter().position(|held| held.target == *target), rule) {
        (Some(index), Some(rule)) if rules[index] == rule => return Ok(None),
        (Some(index), Some(rule)) => rules[index] = rule,
        (Some(index), None) => {
            rules.remove(index);
        }
        (None, Some(rule)) => rules.push(rule),
        (None, None) => return Ok(None),
    }
    workspace
        .content
        .validate_simulation_configuration()
        .map_err(|error| error.to_string())?;
    let mut setup = cx.model.sim_setup.clone();
    let receipt = setup
        .commit_active_plan_configuration_change(detail)
        .map_err(|error| error.to_string())?;
    cx.model.workspace = workspace;
    cx.model.sim_setup = setup;
    invalidate_plan_bound_preflight(cx);
    Ok(Some(receipt.status_line()))
}

pub(super) fn remove_orphaned_regression_rules(
    cx: &mut Cx<'_, SimulateFeature>,
    orphaned: &[crate::state::RegressionTargetSelector],
) -> Result<usize, String> {
    if orphaned.is_empty() {
        return Err("no orphaned regression tolerance is available to remove".to_owned());
    }
    let plan_id = cx
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .map(crate::simulation::plan::SimulationPlan::id)
        .ok_or_else(|| "no test is open".to_owned())?;
    let mut workspace = cx.model.workspace.clone();
    let payload = workspace.content.ensure_active_plan_data(plan_id);
    let prior = payload.regression_tolerances.len();
    payload
        .regression_tolerances
        .retain(|rule| !orphaned.contains(&rule.target));
    let removed = prior - payload.regression_tolerances.len();
    if removed == 0 {
        return Err("the orphaned tolerance contract changed before removal".to_owned());
    }
    workspace
        .content
        .validate_simulation_configuration()
        .map_err(|error| error.to_string())?;
    let mut setup = cx.model.sim_setup.clone();
    let receipt = setup
        .commit_active_plan_configuration_change(if removed == 1 {
            "deleted a tolerance rule whose target neither run holds"
        } else {
            "deleted the tolerance rules whose targets neither run holds"
        })
        .map_err(|error| error.to_string())?;
    cx.model.workspace = workspace;
    cx.model.sim_setup = setup;
    invalidate_plan_bound_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    cx.state.verification.reference_edit = None;
    Ok(removed)
}

/// What an exported comparison is of: the test's revision and tolerances, and
/// both runs by what they hold and what they were made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RegressionReceipt {
    pub(super) plan_id: crate::product::SimulationPlanId,
    pub(super) plan_revision: crate::product::ObjectRevision,
    pub(super) tolerance_digest: crate::product::ContentDigest,
    pub(super) baseline_run: crate::product::RunId,
    pub(super) candidate_run: crate::product::RunId,
    pub(super) baseline_dataset: crate::product::DatasetId,
    pub(super) candidate_dataset: crate::product::DatasetId,
    pub(super) baseline: RegressionRunSeal,
    pub(super) candidate: RegressionRunSeal,
}

impl RegressionReceipt {
    /// The receipt of `current` held against `reference` under `rules`, the
    /// tolerances of `plan`.
    pub(super) fn of(
        plan: &crate::simulation::plan::SimulationPlan,
        rules: &[crate::state::RegressionToleranceRule],
        reference: &crate::state::SimulationRun,
        current: &crate::state::SimulationRun,
    ) -> Result<Self, String> {
        Ok(Self {
            plan_id: plan.id(),
            plan_revision: plan.revision(),
            tolerance_digest: regression_tolerance_digest(rules),
            baseline_run: reference.run_id,
            candidate_run: current.run_id,
            baseline_dataset: reference.dataset_id,
            candidate_dataset: current.dataset_id,
            baseline: regression_run_seal(reference)?,
            candidate: regression_run_seal(current)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RegressionExportDisposition {
    Pass,
    Failure,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RegressionExportCase {
    pub(super) name: String,
    pub(super) detail: String,
    pub(super) disposition: RegressionExportDisposition,
}

/// The comparison as the cases the CI documents list, each quoting the
/// tolerance it was judged by, and the point it is of where the runs solved
/// several.
pub(super) fn regression_export_cases(
    rows: &[ReferenceRow],
    points: bool,
) -> Vec<RegressionExportCase> {
    let source_domain = |domain| match domain {
        crate::state::AnalysisResultSourceDomain::SimulationPlan => "simulation_plan",
        crate::state::AnalysisResultSourceDomain::ManualDeck => "manual_deck",
        crate::state::AnalysisResultSourceDomain::LegacyUnclassified => "legacy_unclassified",
    };
    let mut cases = rows
        .iter()
        .map(|row| {
            let kind = match row.values {
                Values::Measurement { .. } => "measurement",
                Values::Waveform { .. } => "waveform",
                Values::Gap { .. } => "coverage",
            };
            let mut name = match &row.target {
                Some(target) => format!(
                    "{kind}::{}::{}::{}[{}]",
                    source_domain(target.source_domain),
                    target.source_instance_id,
                    target.name,
                    target.occurrence
                ),
                None => format!("{kind}::{}", row.name),
            };
            if let Some(point) = row.point_name().filter(|_| points) {
                name.push_str("::");
                name.push_str(point);
            }
            let deltas = |(worst, allowed): (f64, f64)| {
                format!("worst_delta={worst:.17e}; allowed_delta={allowed:.17e}")
            };
            let (disposition, mut detail) = match (&row.values, &row.verdict) {
                (Values::Gap { detail, .. }, _)
                | (_, Some(RegressionVerdict::NotEvaluated(detail))) => {
                    (RegressionExportDisposition::Blocked, detail.clone())
                }
                (
                    _,
                    Some(RegressionVerdict::Pass {
                        worst_delta,
                        allowed_delta,
                    }),
                ) => (
                    RegressionExportDisposition::Pass,
                    deltas((*worst_delta, *allowed_delta)),
                ),
                (_, Some(RegressionVerdict::Fail { delta, detail })) => (
                    RegressionExportDisposition::Failure,
                    match delta {
                        Some(delta) => format!("{detail} {}", deltas(*delta)),
                        None => detail.clone(),
                    },
                ),
                (_, Some(RegressionVerdict::NotConfigured)) => (
                    RegressionExportDisposition::Blocked,
                    "It has no tolerance.".to_owned(),
                ),
                (_, None) => (
                    RegressionExportDisposition::Blocked,
                    "It was not compared.".to_owned(),
                ),
            };
            if let Some(rule) = &row.rule {
                detail.push_str(&format!("; tolerance={}", format_tolerance_rule(rule)));
            }
            RegressionExportCase {
                name,
                detail,
                disposition,
            }
        })
        .collect::<Vec<_>>();
    if cases.is_empty() {
        cases.push(RegressionExportCase {
            name: "coverage::no_comparable_targets".to_owned(),
            detail: "The runs share no measurement or waveform.".to_owned(),
            disposition: RegressionExportDisposition::Blocked,
        });
    }
    cases
}
pub(super) fn xml_escape(value: &str) -> Result<String, String> {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        let legal_xml_1_0 = matches!(character, '\u{9}' | '\u{a}' | '\u{d}')
            || matches!(character as u32, 0x20..=0xd7ff | 0xe000..=0xfffd | 0x1_0000..=0x10_ffff);
        if !legal_xml_1_0 {
            return Err(format!(
                "XML 1.0 cannot represent U+{:04X}",
                character as u32
            ));
        }
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            character => escaped.push(character),
        }
    }
    Ok(escaped)
}

pub(super) fn tap_text(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character == '\n' || character == '\r' || character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

pub(super) fn regression_ci_documents(
    receipt: &RegressionReceipt,
    cases: &[RegressionExportCase],
) -> Result<(String, String), String> {
    if cases.is_empty() {
        return Err(
            "The CI export needs at least one passing, failing, or blocked case".to_owned(),
        );
    }
    let failures = cases
        .iter()
        .filter(|case| case.disposition == RegressionExportDisposition::Failure)
        .count();
    let blocked = cases
        .iter()
        .filter(|case| case.disposition == RegressionExportDisposition::Blocked)
        .count();
    let properties = [
        ("plan_id", receipt.plan_id.to_string()),
        ("plan_revision", receipt.plan_revision.get().to_string()),
        ("tolerance_digest", receipt.tolerance_digest.to_string()),
        ("baseline_run", receipt.baseline_run.to_string()),
        ("candidate_run", receipt.candidate_run.to_string()),
        ("baseline_dataset", receipt.baseline_dataset.to_string()),
        ("candidate_dataset", receipt.candidate_dataset.to_string()),
        (
            "baseline_content_digest",
            receipt.baseline.content_digest.to_string(),
        ),
        (
            "candidate_content_digest",
            receipt.candidate.content_digest.to_string(),
        ),
        (
            "baseline_authority_digest",
            receipt.baseline.authority_digest.to_string(),
        ),
        (
            "candidate_authority_digest",
            receipt.candidate.authority_digest.to_string(),
        ),
    ];
    let mut junit = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"RSpice Reference Comparison\" tests=\"{}\" failures=\"{failures}\" errors=\"{blocked}\">\n  <properties>\n",
        cases.len()
    );
    for (name, value) in &properties {
        junit.push_str(&format!(
            "    <property name=\"{}\" value=\"{}\"/>\n",
            xml_escape(name).map_err(|error| format!("invalid JUnit property name: {error}"))?,
            xml_escape(value)
                .map_err(|error| format!("invalid JUnit property '{name}': {error}"))?
        ));
    }
    junit.push_str("  </properties>\n");
    for case in cases {
        junit.push_str(&format!(
            "  <testcase classname=\"rspice.reference\" name=\"{}\">",
            xml_escape(&case.name)
                .map_err(|error| format!("invalid JUnit case name '{}': {error}", case.name))?
        ));
        match case.disposition {
            RegressionExportDisposition::Pass => {}
            RegressionExportDisposition::Failure => junit.push_str(&format!(
                "<failure message=\"regression tolerance exceeded\">{}</failure>",
                xml_escape(&case.detail).map_err(|error| format!(
                    "invalid JUnit case detail '{}': {error}",
                    case.name
                ))?
            )),
            RegressionExportDisposition::Blocked => junit.push_str(&format!(
                "<error message=\"regression evaluation blocked\">{}</error>",
                xml_escape(&case.detail).map_err(|error| format!(
                    "invalid JUnit case detail '{}': {error}",
                    case.name
                ))?
            )),
        }
        junit.push_str("</testcase>\n");
    }
    junit.push_str("</testsuite>\n");

    let mut tap = format!(
        "TAP version 13\n# plan_id={} plan_revision={}\n# tolerance_digest={}\n# baseline_run={} baseline_dataset={} baseline_content_digest={} baseline_authority_digest={}\n# candidate_run={} candidate_dataset={} candidate_content_digest={} candidate_authority_digest={}\n1..{}\n",
        receipt.plan_id,
        receipt.plan_revision.get(),
        receipt.tolerance_digest,
        receipt.baseline_run,
        receipt.baseline_dataset,
        receipt.baseline.content_digest,
        receipt.baseline.authority_digest,
        receipt.candidate_run,
        receipt.candidate_dataset,
        receipt.candidate.content_digest,
        receipt.candidate.authority_digest,
        cases.len()
    );
    for (index, case) in cases.iter().enumerate() {
        let ok = case.disposition == RegressionExportDisposition::Pass;
        tap.push_str(&format!(
            "{} {} - {}\n# {}\n",
            if ok { "ok" } else { "not ok" },
            index + 1,
            tap_text(&case.name),
            tap_text(&case.detail)
        ));
    }
    Ok((junit, tap))
}

pub(super) fn export_regression_ci(cx: &mut Cx<'_, SimulateFeature>, junit: &str, tap: &str) {
    use crate::workbench::workflows::export_workflow::SaveDialogConfig;

    let result: Result<(), String> = (|| {
        let Some(path) = cx.handles.export_io.show_save_dialog(SaveDialogConfig {
            title: "Export the Reference Comparison as JUnit and TAP",
            default_name: "rspice-reference-ci.zip",
            filter_name: "ZIP archive",
            filter_extensions: &["zip"],
        })?
        else {
            return Ok(());
        };
        let package = crate::workbench::workflows::export_workflow::deterministic_stored_zip(&[
            ("rspice-reference.xml", junit.as_bytes()),
            ("rspice-reference.tap", tap.as_bytes()),
        ])
        .map_err(|error| error.to_string())?;
        let destination = cx.handles.export_io.observe_destination(&path)?;
        cx.handles
            .export_io
            .write_bytes_file_observed(&destination, &package, "application/zip")
    })();
    cx.state.verification.action_problem = result
        .err()
        .map(|error| format!("JUnit / TAP export failed: {error}"));
}

pub(super) fn regression_tolerance_digest(
    rules: &[crate::state::RegressionToleranceRule],
) -> crate::product::ContentDigest {
    let mut ordered = rules.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        let domain = |domain| match domain {
            crate::state::AnalysisResultSourceDomain::SimulationPlan => 0_u8,
            crate::state::AnalysisResultSourceDomain::ManualDeck => 1,
            crate::state::AnalysisResultSourceDomain::LegacyUnclassified => 2,
        };
        let kind = |kind| match kind {
            crate::state::RegressionTargetKind::Measurement => 0_u8,
            crate::state::RegressionTargetKind::Waveform => 1,
        };
        domain(left.target.source_domain)
            .cmp(&domain(right.target.source_domain))
            .then_with(|| {
                left.target
                    .source_instance_id
                    .as_uuid()
                    .as_bytes()
                    .cmp(right.target.source_instance_id.as_uuid().as_bytes())
            })
            .then_with(|| kind(left.target.kind).cmp(&kind(right.target.kind)))
            .then_with(|| left.target.name.cmp(&right.target.name))
            .then_with(|| left.target.occurrence.cmp(&right.target.occurrence))
    });
    let mut digest = Sha256::new();
    digest.update(b"rspice-regression-tolerance-v1\0");
    digest.update((ordered.len() as u64).to_le_bytes());
    let canonical_bits = |value: f64| if value == 0.0 { 0_u64 } else { value.to_bits() };
    for rule in ordered {
        digest.update([match rule.target.source_domain {
            crate::state::AnalysisResultSourceDomain::SimulationPlan => 0,
            crate::state::AnalysisResultSourceDomain::ManualDeck => 1,
            crate::state::AnalysisResultSourceDomain::LegacyUnclassified => 2,
        }]);
        digest.update(rule.target.source_instance_id.as_uuid().as_bytes());
        digest.update([match rule.target.kind {
            crate::state::RegressionTargetKind::Measurement => 0,
            crate::state::RegressionTargetKind::Waveform => 1,
        }]);
        digest.update((rule.target.name.len() as u64).to_le_bytes());
        digest.update(rule.target.name.as_bytes());
        digest.update(rule.target.occurrence.to_le_bytes());
        digest.update([match rule.method {
            crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope => 0,
            crate::state::RegressionComparisonMethod::PointwiseRelative => 1,
        }]);
        digest.update(canonical_bits(rule.absolute_tolerance).to_le_bytes());
        digest.update(canonical_bits(rule.relative_tolerance).to_le_bytes());
        digest.update(canonical_bits(rule.time_skew_allowance).to_le_bytes());
        match rule.comparison_window {
            Some(window) => {
                digest.update([1]);
                digest.update(canonical_bits(window.start).to_le_bytes());
                digest.update(canonical_bits(window.end).to_le_bytes());
            }
            None => digest.update([0]),
        }
    }
    crate::product::ContentDigest::from_bytes(digest.finalize().into())
}
