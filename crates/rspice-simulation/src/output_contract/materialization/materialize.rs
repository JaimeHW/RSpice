//! Atomic adoption of the waveforms one immutable output contract produces.
//! Resolution and collision checks finish before any member is adopted. The
//! same path serves immediate outputs, retained-source evaluation, and families.

use std::collections::HashMap;

use super::dc_family::Sources;
use super::*;
use rspice_core::analysis::MeasurementUnit;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::saved_output::SavedOutputDcMember;

/// Only legacy scalars may omit their unit. Keeping Unknown prevents an
/// incompatible value from passing a verification limit in any unit.
fn scalar_measurement_unit(wave: &RetainedWaveform) -> MeasurementUnit {
    wave.unit
        .as_deref()
        .and_then(|unit| MeasurementUnit::known(unit).ok())
        .unwrap_or(MeasurementUnit::Unknown)
}

enum ResolvedOutput<W> {
    Single(W),
    /// The one number the expression evaluates to, which draws nothing.
    Value(ScalarOutputValue, MeasurementUnit),
    DcFamily(Vec<W>),
}

impl<W: OutputWaveform> ResolvedOutput<W> {
    /// An output's samples, or the number they hold when its expression
    /// evaluates to one: then the number alone, since a number is not a
    /// trace.
    fn single((waveform, value): super::Resolved<W>) -> Self {
        match value {
            Some(value) => Self::Value(value, scalar_measurement_unit(waveform.as_ref())),
            None => Self::Single(waveform),
        }
    }

    fn waveforms_mut(&mut self) -> &mut [W] {
        match self {
            Self::Single(waveform) => std::slice::from_mut(waveform),
            Self::Value(..) => &mut [],
            Self::DcFamily(waveforms) => waveforms,
        }
    }

    /// The one number the output is on `analysis`, with its unit. An operating
    /// point solves a single moment, so each of its traces is one number too.
    fn number(&self, analysis: AnalysisType) -> Option<(ScalarOutputValue, MeasurementUnit)> {
        match self {
            Self::Value(value, unit) => Some((*value, unit.clone())),
            Self::Single(waveform) if analysis == AnalysisType::DcOp => {
                let waveform = waveform.as_ref();
                let value = ScalarOutputValue::new(waveform.sample(0)?)?;
                (waveform.x.len() == 1).then(|| (value, scalar_measurement_unit(waveform)))
            }
            Self::Single(_) | Self::DcFamily(_) => None,
        }
    }

    fn status(&self, analysis: AnalysisType) -> SavedOutputMaterializationStatus {
        match self {
            Self::Single(waveform) => SavedOutputMaterializationStatus::Materialized {
                waveform_name: waveform.as_ref().name.clone(),
                sample_count: waveform.as_ref().x.len() as u64,
                value: self.number(analysis).map(|(value, _)| value),
            },
            Self::Value(value, _) => SavedOutputMaterializationStatus::Evaluated { value: *value },
            Self::DcFamily(waveforms) => SavedOutputMaterializationStatus::MaterializedDcFamily {
                members: waveforms
                    .iter()
                    .enumerate()
                    .map(|(member, waveform)| SavedOutputDcMember {
                        member,
                        waveform_name: waveform.as_ref().name.clone(),
                        sample_count: waveform.as_ref().x.len() as u64,
                    })
                    .collect(),
            },
        }
    }

    fn into_waveforms(self) -> impl Iterator<Item = W> {
        let (single, family) = match self {
            Self::Single(waveform) => (Some(waveform), Vec::new()),
            Self::Value(..) => (None, Vec::new()),
            Self::DcFamily(waveforms) => (None, waveforms),
        };
        single.into_iter().chain(family)
    }
}

fn resolve_output<W: OutputWaveform>(
    contract: &PreparedSavedOutput,
    analysis: &AnalysisResult<W>,
    source: &[W],
    family: Option<&Result<Sources<'_, W>, String>>,
    bindings: Option<&rspice_results::saved_output::SavedOutputSourceBindings>,
) -> Result<ResolvedOutput<W>, String> {
    if let Some(family) = family {
        family
            .as_ref()
            .map_err(Clone::clone)?
            .resolve(
                contract,
                bindings.ok_or_else(|| "DC output has no source bindings".to_owned())?,
            )
            .map(ResolvedOutput::DcFamily)
    } else if let Some(bindings) = bindings {
        super::bindings::resolve(contract, analysis, source, bindings).map(ResolvedOutput::single)
    } else {
        resolve_contract_waveform(contract, analysis, source).map(ResolvedOutput::single)
    }
}

fn same_samples<W: OutputWaveform>(left: &W, right: &W) -> bool {
    left.as_ref().x == right.as_ref().x
        && left.as_ref().y == right.as_ref().y
        && left.as_ref().complex == right.as_ref().complex
        && left.as_ref().unit == right.as_ref().unit
}

fn prepare_output<W: OutputWaveform>(
    contract: &PreparedSavedOutput,
    analysis: &AnalysisResult<W>,
    source: &[W],
    preserve_engine: bool,
    family: Option<&Result<Sources<'_, W>, String>>,
    bindings: Option<&rspice_results::saved_output::SavedOutputSourceBindings>,
    destinations: &HashMap<String, usize>,
) -> Result<ResolvedOutput<W>, String> {
    let mut output = resolve_output(contract, analysis, source, family, bindings)?;
    for waveform in output.waveforms_mut() {
        if let Some(existing) = destinations
            .get(&waveform.as_ref().name)
            .map(|index| &analysis.waveforms[*index])
            && !same_samples(existing, waveform)
        {
            if preserve_engine
                && contract.kind() == SavedOutputKind::RawVoltageOrCurrent
                && existing.as_ref().unit == waveform.as_ref().unit
                && waveform_matches_requested(existing, contract.source_expression())
            {
                // Save-all retains the exact engine superset of a sampled raw probe.
                *waveform = existing.clone();
            } else {
                return Err(format!(
                    "saved-output name '{}' collides with a different retained waveform",
                    waveform.as_ref().name
                ));
            }
        }
        waveform.set_visible(
            contract.display_intent()
                == rspice_results::saved_output::SavedOutputDisplayIntent::Plot,
        );
    }
    Ok(output)
}

fn adopt_output<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    output: ResolvedOutput<W>,
    destinations: &mut HashMap<String, usize>,
) -> SavedOutputMaterializationStatus {
    let status = output.status(analysis.analysis_type);
    for waveform in output.into_waveforms() {
        if let Some(index) = destinations.get(&waveform.as_ref().name) {
            let existing = &mut analysis.waveforms[*index];
            existing.adopt_presentation(waveform);
        } else {
            destinations.insert(waveform.as_ref().name.clone(), analysis.waveforms.len());
            analysis.waveforms.push(waveform);
        }
    }
    status
}

fn destinations<W: OutputWaveform>(analysis: &AnalysisResult<W>) -> HashMap<String, usize> {
    analysis
        .waveforms
        .iter()
        .enumerate()
        .map(|(index, waveform)| (waveform.as_ref().name.clone(), index))
        .collect()
}

/// Operating points retain scalar voltages/currents in their table. Expose that
/// solved basis to the same output resolver using the single-point OP axis.
/// Authored outputs are projections of this basis, never additional circuit
/// nodes or branches. Reusing their labels here would let a previous output
/// named `V(absent)` invent a physical node during deferred evaluation.
fn source_waveforms<W: OutputWaveform>(analysis: &AnalysisResult<W>) -> Result<Vec<W>, String> {
    if let Some(basis) = analysis
        .result_payload
        .as_ref()
        .map(|payload| {
            payload
                .retained_waveform_basis()
                .map(|basis| basis.map(|waves| waves.into_iter().map(W::from_retained).collect()))
        })
        .transpose()?
        .flatten()
    {
        return Ok(basis);
    }
    let Some(op) = &analysis.dc_op else {
        return Ok(analysis.waveforms.clone());
    };
    let axis = Arc::new(vec![0.0]);
    let point = |name: &str, value: f64, unit: &str| {
        W::from_retained(
            RetainedWaveform::new(name, Arc::clone(&axis), vec![value]).with_unit(unit),
        )
    };
    // The devices' own reports answer what the point solved at a pin or
    // inside a module, `@m1[id]`, `@x1[iout]`, `X1:vdiff`, as the point's
    // table answers its nets and branches.
    let devices = analysis
        .device_op
        .iter()
        .flat_map(rspice_results::operating_point::report::device_report_signals)
        .map(|(name, value, unit)| point(&name, value, &unit));
    Ok(op
        .node_voltages
        .iter()
        .chain(&op.branch_currents)
        .map(|value| point(&value.name, value.value, &value.unit))
        .chain(devices)
        .collect())
}

pub fn materialize_saved_outputs<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    contracts: &[PreparedSavedOutput],
) {
    materialize_with_engine_policy(analysis, contracts, false);
}

pub fn materialize_saved_outputs_preserving_engine<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    contracts: &[PreparedSavedOutput],
) {
    materialize_with_engine_policy(analysis, contracts, true);
}

/// Why an analysis that failed gives an output nothing: how it ended. What it
/// holds is no circuit's whole result, so a signal it lacks is not a wrong name.
fn failure_of<W: OutputWaveform>(analysis: &AnalysisResult<W>) -> Option<String> {
    (!analysis.success).then(|| {
        let message = analysis.error_message.as_deref().unwrap_or_default();
        match message.trim().trim_end_matches('.') {
            "" => "the analysis failed".to_owned(),
            message => message.to_owned(),
        }
    })
}

fn materialize_with_engine_policy<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    contracts: &[PreparedSavedOutput],
    preserve_engine: bool,
) {
    if contracts.is_empty() {
        return;
    }
    let failure = failure_of(analysis);
    let source = match source_waveforms(analysis) {
        Ok(source) => source,
        Err(reason) => {
            let reason = failure.unwrap_or(reason);
            for contract in contracts {
                analysis.saved_output_receipts.push(contract.receipt(
                    SavedOutputMaterializationStatus::Unavailable {
                        reason: reason.clone(),
                    },
                    None,
                ));
            }
            return;
        }
    };
    let family = Sources::new(analysis, &source);
    let mut destinations = destinations(analysis);
    for contract in contracts {
        let captured = bindings::capture(contract, analysis, &source, family.as_ref());
        let mut scalar_unit = None;
        let bound = captured.as_ref().ok().and_then(Option::as_ref);
        let status = if let Err(reason) = &captured {
            SavedOutputMaterializationStatus::Unavailable {
                reason: reason.clone(),
            }
        } else if !contract.save() && analysis.analysis_type != AnalysisType::DcOp {
            // An operating point has one sample, which costs nothing to keep.
            // An expression is evaluated now even when the output waits to be
            // asked for: one that reads one number keeps it, so Verify can
            // judge it after every task, and one that gives nothing says why,
            // since asking later cannot do better on the same data. Samples
            // wait.
            let evaluated = (contract.kind() == SavedOutputKind::DerivedExpression)
                .then(|| resolve_output(contract, analysis, &source, family.as_ref(), bound));
            match evaluated {
                Some(Ok(ResolvedOutput::Value(value, unit))) => {
                    scalar_unit = Some(unit);
                    SavedOutputMaterializationStatus::Evaluated { value }
                }
                Some(Err(reason)) => SavedOutputMaterializationStatus::Unavailable { reason },
                Some(Ok(ResolvedOutput::Single(_) | ResolvedOutput::DcFamily(_))) | None => {
                    SavedOutputMaterializationStatus::Deferred
                }
            }
        } else {
            match prepare_output(
                contract,
                analysis,
                &source,
                preserve_engine,
                family.as_ref(),
                bound,
                &destinations,
            ) {
                Ok(output) => {
                    scalar_unit = output.number(analysis.analysis_type).map(|(_, unit)| unit);
                    adopt_output(analysis, output, &mut destinations)
                }
                Err(reason) => SavedOutputMaterializationStatus::Unavailable { reason },
            }
        };
        let status = match (status, &failure) {
            (SavedOutputMaterializationStatus::Unavailable { .. }, Some(failure)) => {
                SavedOutputMaterializationStatus::Unavailable {
                    reason: failure.clone(),
                }
            }
            (status, _) => status,
        };
        let mut receipt = contract.receipt(status, captured.ok().flatten());
        receipt.scalar_unit = scalar_unit;
        analysis.saved_output_receipts.push(receipt);
    }
}

pub fn apply_saved_output_policy<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    policy: crate::execution::SavePolicy,
    contracts: &[PreparedSavedOutput],
) {
    if !matches!(policy, crate::execution::SavePolicy::PlanOwned { .. }) {
        return;
    }
    if policy.output_selection_mode()
        == rspice_simulation_contract::output_policy::OutputSelectionMode::SaveAll
    {
        name_transient_node_voltages(analysis);
        take_output_spellings(analysis, contracts);
        // An analysis no output compiles for keeps its native results as the
        // engine drew them: Monte Carlo statistics, a noise spectrum, an FFT.
        if contracts.is_empty() {
            return;
        }
        for waveform in &mut analysis.waveforms {
            waveform.set_visible(false);
        }
        materialize_saved_outputs_preserving_engine(analysis, contracts);
    } else {
        retain_plan_saved_outputs(analysis, contracts);
    }
}

/// Name each node voltage a transient's engine kept by the voltage, `V(OUT)` or
/// `V(X1.N1)`, as every other analysis, the plan's own outputs and every reader of a run
/// do; the transient's engine names it by the node alone. Save all keeps the engine's
/// waveforms, so without this a cross-probe, a voltage badge or a check looking for
/// `V(OUT)` found nothing in a Save all run.
///
/// It runs before [`take_output_spellings`], which reads the names it gives.
fn name_transient_node_voltages<W: OutputWaveform>(analysis: &mut AnalysisResult<W>) {
    if analysis.analysis_type != rspice_results::analysis_type::AnalysisType::Transient {
        return;
    }
    let module_variables = &analysis.module_variables;
    for waveform in &mut analysis.waveforms {
        let name = &waveform.as_ref().name;
        // A branch current is `I(V1)` already and a device quantity `@M1[id]`.
        // A module's variable, `X1:vdiff`, is one the run found its module
        // declares; any other name is a node's, `X2:vdiff` inside a subcircuit
        // included.
        if name.contains(['(', ')', '|', '@'])
            || name.trim().is_empty()
            || module_variables.binary_search(name).is_ok()
        {
            continue;
        }
        let voltage = format!("V({name})");
        waveform.as_mut().name = voltage;
    }
}

/// Give each signal the engine kept the spelling of the output that reads it and is named
/// as it is. The engine folds the case of a net the schematic calls `net1` and an output
/// calls `V(net1)`, and keeps `V(NET1)`; left so, the output stands beside the engine's own
/// curve under a name that differs only in case, and one net is two signals.
///
/// It runs before the outputs resolve, so each takes the engine's waveform for its own. A DC
/// sweep's evidence names its curves by their quantities, so the quantity and every curve of
/// it are respelled together. An output named otherwise, or named as a signal its expression
/// does not read, lends nothing; nor does one whose name two signals fold to, a module's `gm`
/// and `GM`.
fn take_output_spellings<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    contracts: &[PreparedSavedOutput],
) {
    use rspice_results::analysis_payload::AnalysisResultPayload as Payload;
    // These payloads draw their own curves, by the engine's names, whenever they are read.
    if matches!(
        analysis.result_payload,
        Some(
            Payload::Stb { .. }
                | Payload::Qpss { .. }
                | Payload::Qpac { .. }
                | Payload::Qpxf { .. }
                | Payload::Qpnoise { .. }
        )
    ) {
        return;
    }
    let named = contracts
        .iter()
        .filter(|contract| {
            matches!(
                contract.kind(),
                SavedOutputKind::RawVoltageOrCurrent | SavedOutputKind::DerivedExpression
            )
        })
        .map(|contract| (contract.name().to_ascii_lowercase(), contract))
        .collect::<HashMap<_, _>>();
    if named.is_empty() {
        return;
    }
    let spellings = |labels: &[&str]| -> Vec<(usize, String)> {
        let mut signals = HashMap::<String, usize>::new();
        for label in labels {
            *signals.entry(label.to_ascii_lowercase()).or_default() += 1;
        }
        labels
            .iter()
            .enumerate()
            .filter_map(|(index, label)| {
                let folded = label.to_ascii_lowercase();
                let output = named.get(&folded).filter(|_| signals[&folded] == 1)?;
                let signal = RetainedWaveform::new(*label, Vec::new(), Vec::new());
                (output.name() != *label
                    && waveform_matches_requested(&signal, output.source_expression()))
                .then(|| (index, output.name().to_owned()))
            })
            .collect()
    };
    let Some(Payload::DcSweep { evidence }) = &mut analysis.result_payload else {
        let names = analysis
            .waveforms
            .iter()
            .map(|wave| wave.as_ref().name.as_str());
        for (index, name) in spellings(&names.collect::<Vec<_>>()) {
            analysis.waveforms[index].as_mut().name = name;
        }
        return;
    };
    let labels = evidence.quantities.iter().map(|quantity| quantity.label());
    let labels = labels.collect::<Vec<_>>();
    let mut curves = HashMap::new();
    for (index, label) in spellings(&labels.iter().map(String::as_str).collect::<Vec<_>>()) {
        let spelled = evidence.quantities[index].labelled(&label);
        for member in 0..evidence.member_count() {
            curves.insert(
                evidence.trace_name(&evidence.quantities[index], member),
                evidence.trace_name(&spelled, member),
            );
        }
        Arc::make_mut(evidence).quantities[index] = spelled;
    }
    for waveform in &mut analysis.waveforms {
        if let Some(name) = curves.remove(&waveform.as_ref().name) {
            waveform.as_mut().name = name;
        }
    }
}

pub fn retain_plan_saved_outputs<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    contracts: &[PreparedSavedOutput],
) {
    take_output_spellings(analysis, contracts);
    let receipt_start = analysis.saved_output_receipts.len();
    materialize_saved_outputs(analysis, contracts);
    let names = analysis.saved_output_receipts[receipt_start..]
        .iter()
        .flat_map(|receipt| receipt.status.materialized_waveforms())
        .map(|(name, _)| name.to_owned())
        .collect::<HashSet<_>>();
    if !matches!(
        analysis.result_payload,
        Some(
            rspice_results::analysis_payload::AnalysisResultPayload::Qpss { .. }
                | rspice_results::analysis_payload::AnalysisResultPayload::Qpac { .. }
                | rspice_results::analysis_payload::AnalysisResultPayload::Qpxf { .. }
                | rspice_results::analysis_payload::AnalysisResultPayload::Qpnoise { .. }
        )
    ) && contracts.iter().any(|contract| !contract.save())
    {
        // Source curves remain available for deferred evaluation, but are not
        // authored plot outputs in an explicit-only plan.
        for waveform in &mut analysis.waveforms {
            if !names.contains(&waveform.as_ref().name) {
                waveform.set_visible(false);
            }
        }
        return;
    }
    if let Some(rspice_results::analysis_payload::AnalysisResultPayload::DcSweep { evidence }) =
        &mut analysis.result_payload
    {
        Arc::make_mut(evidence).retain_curves(&names);
    }
    analysis
        .waveforms
        .retain(|waveform| names.contains(&waveform.as_ref().name));
}

pub fn materialize_live_saved_outputs<W: OutputWaveform>(
    source_analysis: &AnalysisResult<W>,
    contracts: &[PreparedSavedOutput],
    maximum_samples: usize,
) -> Vec<W> {
    let mut live = contracts
        .iter()
        .filter(|contract| contract.streams_live())
        .peekable();
    if live.peek().is_none() {
        return Vec::new();
    }
    let mut outputs = Vec::new();
    let Ok(source) = source_waveforms(source_analysis) else {
        return Vec::new();
    };
    let family = Sources::new(source_analysis, &source);
    for contract in live {
        let Ok(bindings) = bindings::capture(contract, source_analysis, &source, family.as_ref())
        else {
            continue;
        };
        let Ok(output) = resolve_output(
            contract,
            source_analysis,
            &source,
            family.as_ref(),
            bindings.as_ref(),
        ) else {
            continue;
        };
        for mut waveform in output.into_waveforms() {
            waveform.set_visible(true);
            if let Ok(preview) = waveform.into_output_preview(maximum_samples) {
                outputs.push(preview);
            }
        }
    }
    outputs
}

/// Adopt the entire deferred output only after every member and receipt validate.
pub fn materialize_deferred_saved_output<W: OutputWaveform>(
    analysis: &mut AnalysisResult<W>,
    receipt_index: usize,
) -> Result<(), String> {
    let receipt = analysis
        .saved_output_receipts
        .get(receipt_index)
        .ok_or_else(|| "saved-output receipt no longer exists".to_owned())?;
    let contract = PreparedSavedOutput::from_deferred_receipt(receipt)?;
    let source = source_waveforms(analysis)?;
    let family = Sources::new(analysis, &source);
    let bindings = if receipt.source_bindings.is_some() {
        receipt.source_bindings.clone()
    } else if matches!(
        contract.kind(),
        SavedOutputKind::RawVoltageOrCurrent | SavedOutputKind::DerivedExpression
    ) {
        if analysis.dc_op.is_none() && family.is_none() {
            return Err("this historical output has no physical source bindings; rerun its original deck to evaluate it".to_owned());
        }
        bindings::capture(&contract, analysis, &source, family.as_ref())?
    } else {
        None
    };
    let mut destinations = destinations(analysis);
    let output = prepare_output(
        &contract,
        analysis,
        &source,
        false,
        family.as_ref(),
        bindings.as_ref(),
        &destinations,
    )?;
    let mut candidate = analysis.clone();
    candidate.saved_output_receipts[receipt_index].scalar_unit =
        output.number(analysis.analysis_type).map(|(_, unit)| unit);
    candidate.saved_output_receipts[receipt_index].status =
        adopt_output(&mut candidate, output, &mut destinations);
    candidate.validate_retained_evidence()?;
    *analysis = candidate;
    Ok(())
}

/// What a run would have kept for `output` on `analysis` had its test held
/// the output when it ran: the one number the expression reads there, or
/// why it reads none.
///
/// For an output the test gained after the run (a measurement written in
/// Results over the run, an expression sent from the calculator) or one
/// whose expression was edited since. The run is never rewritten for it,
/// since result documents are bound to its content, so the reading is kept
/// beside the run. `None` where the run kept the output as it reads now,
/// where the output does not apply to the analysis, and where its
/// expression reads a trace rather than one number: a trace is drawn from
/// the run's data whenever it is asked for.
pub fn late_scalar_receipt<W: OutputWaveform>(
    output: &rspice_simulation_contract::saved_output::SavedOutput,
    analysis: &AnalysisResult<W>,
) -> Option<rspice_results::saved_output::SavedOutputReceipt> {
    use rspice_simulation_contract::saved_output::SavedOutputCompatibility;

    if output.kind() != SavedOutputKind::DerivedExpression
        || analysis.saved_output_receipts.iter().any(|receipt| {
            receipt.output_id == output.id && receipt.source_expression == output.source_expression
        })
    {
        return None;
    }
    let provenance = analysis.provenance.as_ref()?;
    if let SavedOutputCompatibility::Chosen { analyses } = &output.compatible_analyses
        && !analyses.contains(&provenance.authored_source_instance_id())
    {
        return None;
    }
    if !output.expression_domain().reads(analysis.analysis_type) {
        return None;
    }
    let complex_policy = output.complex_policy_in_effect();
    let mut scalar_unit = None;
    let status = match source_waveforms(analysis) {
        Err(reason) => SavedOutputMaterializationStatus::Unavailable { reason },
        // A family's members are each a trace of their own, never one number.
        Ok(source) if Sources::new(analysis, &source).is_some() => return None,
        Ok(source) => match super::resolve_derived_expression(
            &output.source_expression,
            analysis,
            &source,
            &output.name,
            complex_policy,
        ) {
            Ok((wave, Some(value))) => {
                scalar_unit = Some(scalar_measurement_unit(wave.as_ref()));
                SavedOutputMaterializationStatus::Evaluated { value }
            }
            Ok((_, None)) => return None,
            Err(reason) => SavedOutputMaterializationStatus::Unavailable { reason },
        },
    };
    let analysis_id = provenance.source_instance_id();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(output.id.as_uuid().as_bytes());
    bytes.extend_from_slice(&output.revision.get().to_be_bytes());
    bytes.extend_from_slice(analysis_id.as_uuid().as_bytes());
    bytes.extend_from_slice(output.source_expression.as_bytes());
    Some(rspice_results::saved_output::SavedOutputReceipt {
        scalar_unit,
        output_id: output.id,
        output_revision: output.revision,
        analysis_id,
        contract_digest: rspice_vocabulary::canonical::content_digest(
            "rspice.late-saved-output/v1",
            &bytes,
        ),
        name: output.name.clone(),
        source_expression: output.source_expression.clone(),
        complex_policy,
        output_kind: SavedOutputKind::DerivedExpression,
        save: output.save,
        display_intent: output.display_intent,
        source_bindings: None,
        status,
    })
}
