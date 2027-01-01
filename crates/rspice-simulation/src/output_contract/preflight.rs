//! Saved-output semantics and bounded storage estimates.

use super::*;
use rspice_core::analysis::ac::AcSweepProfile;
use rspice_simulation_contract::config::{FrequencySweep, NoiseSweepType};

/// Static validation result for a candidate output contract. `RuntimeBound`
/// is not a placeholder: it records the precise evidence that cannot exist
/// until the solver has produced the retained source dataset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedOutputSemanticStatus {
    Valid { detail: String },
    RuntimeBound { reason: String },
    Invalid { reason: String },
}

/// Additional retained waveform bytes attributable to one candidate
/// output across all enabled compatible prepared tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedOutputStorageEstimate {
    ExactBytes(u64),
    Indeterminate { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedOutputPreflightReport {
    semantic_status: SavedOutputSemanticStatus,
    storage_estimate: SavedOutputStorageEstimate,
    /// The same bound, divided between the analyses that produce it.
    ///
    /// A caller pricing this output over a run set needs the parts: two
    /// analyses producing one output do not have to run at the same number of
    /// points, and multiplying the sum by the whole matrix prices a
    /// nominal-only analysis as if it crossed every corner.
    bytes_by_analysis: Vec<(AnalysisInstanceId, u64)>,
    compatible_analysis_count: usize,
    retained_engine_source_analysis_ids: Vec<AnalysisInstanceId>,
    /// Analyses whose point count only the solve decides: there the output
    /// streams to the store, which counts its bytes as the run writes them.
    streamed_analysis_ids: Vec<AnalysisInstanceId>,
}

impl SavedOutputPreflightReport {
    pub fn invalid(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            semantic_status: SavedOutputSemanticStatus::Invalid {
                reason: reason.clone(),
            },
            storage_estimate: SavedOutputStorageEstimate::Indeterminate { reason },
            bytes_by_analysis: Vec::new(),
            compatible_analysis_count: 0,
            retained_engine_source_analysis_ids: Vec::new(),
            streamed_analysis_ids: Vec::new(),
        }
    }

    /// A report that bounds one output at exactly `bytes`, for tests that
    /// exercise arithmetic over reports rather than the preflight that
    /// produces them.
    #[cfg(test)]
    pub(crate) fn exact_for_test(bytes: u64) -> Self {
        Self {
            semantic_status: SavedOutputSemanticStatus::Valid {
                detail: "test".to_owned(),
            },
            storage_estimate: SavedOutputStorageEstimate::ExactBytes(bytes),
            // No analysis to attribute it to, so a ledger prices it at the
            // caller's default participation. That is what these fixtures
            // mean: one output, one bound, over the whole declared space.
            bytes_by_analysis: Vec::new(),
            compatible_analysis_count: 1,
            retained_engine_source_analysis_ids: Vec::new(),
            streamed_analysis_ids: Vec::new(),
        }
    }

    /// [`Self::exact_for_test`] with the bound attributed to one analysis, for
    /// a test that prices the same report over different participations.
    #[cfg(test)]
    pub(crate) fn exact_for_analysis_test(analysis: AnalysisInstanceId, bytes: u64) -> Self {
        Self {
            bytes_by_analysis: vec![(analysis, bytes)],
            ..Self::exact_for_test(bytes)
        }
    }

    pub const fn semantic_status(&self) -> &SavedOutputSemanticStatus {
        &self.semantic_status
    }

    pub const fn storage_estimate(&self) -> &SavedOutputStorageEstimate {
        &self.storage_estimate
    }

    /// [`Self::storage_estimate`], divided between the analyses producing it.
    ///
    /// Empty when the estimate is indeterminate, and empty for a fixture
    /// report that names no analysis. The entries always sum to the scalar.
    pub fn bytes_by_analysis(&self) -> &[(AnalysisInstanceId, u64)] {
        &self.bytes_by_analysis
    }

    pub const fn compatible_analysis_count(&self) -> usize {
        self.compatible_analysis_count
    }

    /// Prepared analyses whose complete engine waveform state must survive so
    /// this deferred output can be evaluated exactly after the run.
    pub fn retained_engine_source_analysis_ids(&self) -> &[AnalysisInstanceId] {
        &self.retained_engine_source_analysis_ids
    }

    /// Analyses where the output streams to the store at every point the
    /// solve accepts. Its estimate is then only the part known before the
    /// solve: a lower bound, never a ceiling.
    pub fn streamed_analysis_ids(&self) -> &[AnalysisInstanceId] {
        &self.streamed_analysis_ids
    }
}

/// Conservative logical-byte ceiling for complete engine waveform source
/// state retained by deferred outputs.
///
/// The core resource contract bounds scalar result values for one analysis.
/// Counting every permitted value as f64 is the stable cross-platform upper
/// bound consumed by preflight. Several deferred outputs attached to the same
/// prepared analysis share this state and must count it exactly once.
pub fn retained_engine_source_upper_bound_bytes(analysis_count: usize) -> u64 {
    let values =
        u64::try_from(rspice_core::ResourceLimits::default().max_result_values).unwrap_or(u64::MAX);
    let per_analysis = values.saturating_mul(std::mem::size_of::<f64>() as u64);
    per_analysis.saturating_mul(u64::try_from(analysis_count).unwrap_or(u64::MAX))
}

pub fn preflight_saved_output<'a>(
    output: &SavedOutput,
    analyses: impl IntoIterator<Item = (AnalysisInstanceId, &'a AnalysisSpec)>,
) -> SavedOutputPreflightReport {
    preflight_saved_output_with_profile(output, analyses, AcSweepProfile::Standard)
}

/// Price the saved rows on the sweep that will run for this plan.
pub fn preflight_saved_output_with_profile<'a>(
    output: &SavedOutput,
    analyses: impl IntoIterator<Item = (AnalysisInstanceId, &'a AnalysisSpec)>,
    profile: AcSweepProfile,
) -> SavedOutputPreflightReport {
    let analyses = analyses.into_iter().collect::<Vec<_>>();
    let contracts = match compile_saved_output_contracts(output, analyses.iter().copied()) {
        Ok(contracts) => contracts,
        Err(reason) => return SavedOutputPreflightReport::invalid(reason),
    };

    let semantic_status = semantic_status(output, &contracts, &analyses);
    if let SavedOutputSemanticStatus::Invalid { reason } = &semantic_status {
        return SavedOutputPreflightReport::invalid(reason.clone());
    }
    let (storage_estimate, bytes_by_analysis, streamed_analysis_ids) =
        storage_estimate(&contracts, profile, &analyses);
    let retained_engine_source_analysis_ids = if !output.save {
        contracts
            .iter()
            .map(PreparedSavedOutput::analysis_id)
            .collect()
    } else {
        Vec::new()
    };
    SavedOutputPreflightReport {
        semantic_status,
        storage_estimate,
        bytes_by_analysis,
        compatible_analysis_count: contracts.len(),
        retained_engine_source_analysis_ids,
        streamed_analysis_ids,
    }
}

fn semantic_status(
    output: &SavedOutput,
    contracts: &[PreparedSavedOutput],
    analyses: &[(AnalysisInstanceId, &AnalysisSpec)],
) -> SavedOutputSemanticStatus {
    if output.kind() == SavedOutputKind::RfPortQuantity {
        let mut requires_elaboration = false;
        for contract in contracts {
            let Some((_, spec)) = analyses
                .iter()
                .find(|(analysis_id, _)| *analysis_id == contract.analysis_id)
            else {
                return SavedOutputSemanticStatus::Invalid {
                    reason: format!(
                        "prepared analysis {} is absent from the preflight input",
                        contract.analysis_id
                    ),
                };
            };
            if let Err(reason) = validate_static_contract_semantics(output, spec) {
                return SavedOutputSemanticStatus::Invalid { reason };
            }
            requires_elaboration |= matches!(spec, AnalysisSpec::SParameter { .. });
        }
        if requires_elaboration {
            return SavedOutputSemanticStatus::RuntimeBound {
                reason: "RF port indices are bound to the elaborated circuit and its retained scattering traces".to_owned(),
            };
        }
        return SavedOutputSemanticStatus::Valid {
            detail: "RF port indices resolve to configured ports in every compatible analysis"
                .to_owned(),
        };
    }

    let reason = match output.kind() {
        SavedOutputKind::RawVoltageOrCurrent => {
            "probe grammar and analysis ownership are valid; node/branch existence is bound to the sealed executable netlist"
        }
        SavedOutputKind::DerivedExpression => {
            "expression grammar and analysis ownership are valid; referenced traces are bound to each retained solver result"
        }
        SavedOutputKind::DeviceOperatingPointQuantity => {
            "device-quantity grammar and DC operating-point ownership are valid; device existence is bound to the sealed executable netlist"
        }
        SavedOutputKind::NoiseContributor => {
            "noise contributor grammar and analysis ownership are valid; contributor existence is bound to the retained noise report"
        }
        SavedOutputKind::RfPortQuantity => unreachable!("handled above"),
    };
    SavedOutputSemanticStatus::RuntimeBound {
        reason: reason.to_owned(),
    }
}

/// One output's bounded cost, and how it divides between the analyses that
/// produce it.
///
/// The scalar is the sum of the parts, so a reader can keep using it — but a
/// caller that prices the output over a run set needs the parts, because the
/// analyses producing it do not all run at the same number of points.
///
/// A raw voltage or current on an analysis whose point count only the solve
/// decides streams to the store: that analysis is returned apart and adds
/// nothing here, so the estimate is what is known before the solve.
fn storage_estimate(
    contracts: &[PreparedSavedOutput],
    profile: AcSweepProfile,
    analyses: &[(AnalysisInstanceId, &AnalysisSpec)],
) -> (
    SavedOutputStorageEstimate,
    Vec<(AnalysisInstanceId, u64)>,
    Vec<AnalysisInstanceId>,
) {
    let mut by_analysis: Vec<(AnalysisInstanceId, u64)> = Vec::new();
    let mut streamed = Vec::new();
    let mut total = 0_u64;
    for contract in contracts {
        if !contract.save {
            continue;
        }
        if contract.kind == SavedOutputKind::DerivedExpression {
            return (
                indeterminate(format!(
                    "'{}' storage depends on the evaluated sample domain and real or complex result",
                    contract.name
                )),
                Vec::new(),
                Vec::new(),
            );
        }
        let Some((_, spec)) = analyses
            .iter()
            .find(|(analysis_id, _)| *analysis_id == contract.analysis_id)
        else {
            return (
                indeterminate(format!(
                    "prepared analysis {} is absent from the preflight input",
                    contract.analysis_id
                )),
                Vec::new(),
                Vec::new(),
            );
        };
        let sample_count = match deterministic_sample_count(contract, spec, profile) {
            Ok(sample_count) => sample_count,
            Err(_) if contract.kind == SavedOutputKind::RawVoltageOrCurrent => {
                streamed.push(contract.analysis_id);
                continue;
            }
            Err(reason) => return (indeterminate(reason), Vec::new(), Vec::new()),
        };
        let source_values = if stores_complex_components(contract.kind, spec.run_type()) {
            4_u64
        } else {
            2_u64
        };
        let Some(output_bytes) = sample_count
            .checked_mul(source_values)
            .and_then(|values| values.checked_mul(std::mem::size_of::<f64>() as u64))
        else {
            return (
                indeterminate(
                    "saved-output storage estimate exceeds the supported 64-bit byte range",
                ),
                Vec::new(),
                Vec::new(),
            );
        };
        let Some(next_total) = total.checked_add(output_bytes) else {
            return (
                indeterminate(
                    "aggregate saved-output storage estimate exceeds the supported 64-bit byte range",
                ),
                Vec::new(),
                Vec::new(),
            );
        };
        total = next_total;
        match by_analysis
            .iter_mut()
            .find(|(analysis_id, _)| *analysis_id == contract.analysis_id)
        {
            // One analysis can produce several contracts for one output, and
            // it runs all of them at the same points, so they fold into one
            // line rather than becoming two entries priced separately.
            Some((_, bytes)) => *bytes = bytes.saturating_add(output_bytes),
            None => by_analysis.push((contract.analysis_id, output_bytes)),
        }
    }
    (
        SavedOutputStorageEstimate::ExactBytes(total),
        by_analysis,
        streamed,
    )
}

fn indeterminate(reason: impl Into<String>) -> SavedOutputStorageEstimate {
    SavedOutputStorageEstimate::Indeterminate {
        reason: reason.into(),
    }
}

fn deterministic_sample_count(
    contract: &PreparedSavedOutput,
    spec: &AnalysisSpec,
    profile: AcSweepProfile,
) -> Result<u64, String> {
    if contract.kind == SavedOutputKind::DeviceOperatingPointQuantity {
        return Ok(1);
    }
    fixed_point_count(spec, profile)
        .and_then(|count| u64::try_from(count).ok())
        .ok_or_else(|| {
            format!(
                "'{}' uses {}, whose prepared point count is data-dependent or not bounded by its analysis specification",
                contract.name,
                spec.run_type().display_name()
            )
        })
}

/// About how many points `spec` keeps: what its sweep fixes, or for a
/// transient, its span over `interval` when it reports at one, else over the
/// largest step the solver may take, as a drawn design's deck resolves it
/// (its stop time over 1024 unless it states a maximum step). A transient
/// that steps finer at its edges keeps more. `None` where only the run can
/// say.
#[must_use]
pub fn analysis_point_count(spec: &AnalysisSpec, interval: Option<f64>) -> Option<u64> {
    analysis_point_count_with_profile(spec, interval, AcSweepProfile::Standard)
}

/// Count the points kept under the plan's actual AC and noise profile.
#[must_use]
pub fn analysis_point_count_with_profile(
    spec: &AnalysisSpec,
    interval: Option<f64>,
    profile: AcSweepProfile,
) -> Option<u64> {
    if let AnalysisSpec::Transient {
        stop_time,
        step_time,
        start_time,
        max_timestep,
        ..
    } = spec
    {
        let step = match interval.filter(|interval| *interval > 0.0) {
            Some(interval) => interval,
            None => rspice_core::execution::resolve_policy_transient_maximum_step(
                rspice_core::config::TimestepPolicy::Native,
                *step_time,
                *stop_time,
                Some(*start_time),
                *max_timestep,
            )
            .ok()?,
        };
        let span = stop_time - start_time.max(0.0);
        return (step > 0.0 && span > 0.0).then(|| (span / step).ceil() as u64 + 1);
    }
    fixed_point_count(spec, profile).and_then(|count| u64::try_from(count).ok())
}

/// The points `spec`'s own request fixes before it solves.
pub(crate) fn fixed_point_count(spec: &AnalysisSpec, profile: AcSweepProfile) -> Option<usize> {
    match spec {
        AnalysisSpec::DcOp { .. } => Some(1_usize),
        AnalysisSpec::DcSweep {
            start,
            stop,
            step,
            outer,
            hysteresis,
            modes,
            ..
        } => {
            let primary = modes.primary.spec(*start, *stop, *step).points().len();
            if !outer.is_empty() {
                Some(outer.iter().fold(primary, |points, axis| {
                    points.saturating_mul(axis.spec().points().len())
                }))
            } else if *hysteresis {
                // Retained forward/reverse curves both include the turnaround.
                Some(primary.saturating_mul(2))
            } else {
                Some(primary)
            }
        }
        AnalysisSpec::Ac {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
        } => frequency_point_count(profile, *start_freq, *stop_freq, *points_per_unit, *sweep),
        AnalysisSpec::Disto {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ..
        }
        | AnalysisSpec::SParameter {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ..
        }
        | AnalysisSpec::Hbsp {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ..
        }
        | AnalysisSpec::Hbnoise {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ..
        }
        | AnalysisSpec::Psp {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ..
        } => frequency_point_count(
            AcSweepProfile::Standard,
            *start_freq,
            *stop_freq,
            *points_per_unit,
            *sweep,
        ),
        AnalysisSpec::Qpac { .. }
        | AnalysisSpec::Qpxf { .. }
        | AnalysisSpec::Qpnoise { .. }
        | AnalysisSpec::Qpsp { .. } => quasi_periodic_sample_count(spec),
        AnalysisSpec::AcData {
            frequencies,
            table_options,
            ..
        } => (!table_options.from_netlist || !frequencies.is_empty()).then_some(frequencies.len()),
        AnalysisSpec::Noise {
            start_freq,
            stop_freq,
            points_per_decade,
            sweep,
            explicit_frequencies,
            ..
        } => explicit_frequencies.as_ref().map(Vec::len).or_else(|| {
            let sweep = match sweep {
                NoiseSweepType::Decade => FrequencySweep::Decade,
                NoiseSweepType::Octave => FrequencySweep::Octave,
                NoiseSweepType::Linear => FrequencySweep::Linear,
                NoiseSweepType::ExplicitFrequencyList | NoiseSweepType::Unsupported(_) => {
                    return None;
                }
            };
            frequency_point_count(profile, *start_freq, *stop_freq, *points_per_decade, sweep)
        }),
        // One-sided, DC through Nyquist: the transform length decides it, so
        // a recorded FFT's point count is bounded by its own request.
        AnalysisSpec::Fft { request } => Some(request.points / 2 + 1),
        _ => None,
    }
}

/// Count the native effective axis independently of output compatibility. The
/// request owns signed/explicit grids and logarithmic endpoint conventions.
fn quasi_periodic_sample_count(spec: &AnalysisSpec) -> Option<usize> {
    let limits = rspice_core::ResourceLimits::default();
    match spec {
        AnalysisSpec::Qpac { .. } => spec.qpac_card().ok().and_then(|card| {
            rspice_core::engine::QpacRequest::validate_qpac_card(&card, &limits).ok()
        }),
        AnalysisSpec::Qpnoise { .. } => spec.qpnoise_card().ok().and_then(|card| {
            rspice_core::engine::QpnoiseRequest::validate_qpnoise_card(&card, &limits).ok()
        }),
        AnalysisSpec::Qpxf { .. } => spec.qpxf_card().ok().and_then(|card| {
            rspice_core::engine::QpxfRequest::validate_qpxf_card(&card, &limits).ok()
        }),
        AnalysisSpec::Qpsp { .. } => spec.qpsp_card().ok().and_then(|card| {
            rspice_core::engine::QpspRequest::from_qpsp_card_with_abort(
                &card,
                &limits,
                &rspice_core::NoAbort,
            )
            .ok()
            .map(|request| request.offsets_hz.len())
        }),
        _ => None,
    }
}

fn frequency_point_count(
    profile: AcSweepProfile,
    start: f64,
    stop: f64,
    points_per_unit: usize,
    sweep: FrequencySweep,
) -> Option<usize> {
    let variation = match sweep {
        FrequencySweep::Linear => rspice_core::netlist::FreqVariation::Lin,
        FrequencySweep::Decade => rspice_core::netlist::FreqVariation::Dec,
        FrequencySweep::Octave => rspice_core::netlist::FreqVariation::Oct,
    };
    profile
        .point_count(
            variation,
            points_per_unit,
            start,
            stop,
            rspice_core::ResourceLimits::default().max_result_values,
            &rspice_core::NoAbort,
        )
        .ok()
}

fn stores_complex_components(kind: SavedOutputKind, run_type: AnalysisRunType) -> bool {
    kind == SavedOutputKind::RfPortQuantity
        || kind == SavedOutputKind::RawVoltageOrCurrent
            && matches!(
                run_type,
                AnalysisRunType::Ac
                    | AnalysisRunType::Pac
                    | AnalysisRunType::Hbac
                    | AnalysisRunType::Pxf
                    | AnalysisRunType::Pstb
                    | AnalysisRunType::Stb
                    | AnalysisRunType::Hbstb
                    | AnalysisRunType::SParameter
                    | AnalysisRunType::Hbsp
                    | AnalysisRunType::Psp
                    | AnalysisRunType::Qpac
                    | AnalysisRunType::Qpxf
            )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn output() -> SavedOutput {
        SavedOutput::new(
            "output_voltage",
            "V(out)",
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("valid output")
    }

    fn transient_spec() -> AnalysisSpec {
        AnalysisSpec::Transient {
            stop_time: 1.0,
            step_time: 0.25,
            start_time: 0.0,
            max_timestep: Some(0.1),
            uic: false,
        }
    }

    #[test]
    fn priced_ac_points_match_the_deck_selected_by_the_plan() {
        use rspice_simulation_contract::options::{
            SimulationCompatibility, SimulationOptions, SourceSimulator,
        };
        let spec = AnalysisSpec::Ac {
            start_freq: 1.0,
            stop_freq: 19.2,
            points_per_unit: 3,
            sweep: FrequencySweep::Decade,
        };
        for (compatibility, source_simulator, samples) in [
            (SimulationCompatibility::Ltspice, SourceSimulator::Qspice, 5),
            (SimulationCompatibility::Qspice, SourceSimulator::Ltspice, 4),
            (
                SimulationCompatibility::Inherit,
                SourceSimulator::Ltspice,
                5,
            ),
        ] {
            let options = SimulationOptions {
                compatibility,
                source_simulator,
                ..SimulationOptions::default()
            };
            let profile = options.ac_sweep_profile();
            let deck = rspice_core::Netlist::parse(&format!(
                "count\n{}\nR1 out 0 1k\n.end",
                options.to_spice_options(27.0)
            ))
            .unwrap();
            assert_eq!(profile, AcSweepProfile::for_netlist(&deck));
            assert_eq!(
                analysis_point_count_with_profile(&spec, None, profile),
                Some(samples)
            );
            let report = preflight_saved_output_with_profile(
                &output(),
                [(AnalysisInstanceId::new(), &spec)],
                profile,
            );
            assert_eq!(
                report.storage_estimate(),
                &SavedOutputStorageEstimate::ExactBytes(samples * 4 * 8)
            );
        }
    }

    #[test]
    fn preflight_estimates_frequency_storage_from_runtime_grids() {
        let output = output();
        let analysis_id = AnalysisInstanceId::new();
        for (start_freq, stop_freq, points_per_unit, sweep, expected_count) in [
            (1.0, 1000.0, 10, FrequencySweep::Decade, 31),
            (10.0, 80.0, 2, FrequencySweep::Octave, 7),
            (0.0, 100.0, 3, FrequencySweep::Linear, 3),
            (0.0, 100.0, 2, FrequencySweep::Linear, 2),
            (100.0, 100.0, 10, FrequencySweep::Decade, 1),
        ] {
            let spec = AnalysisSpec::Ac {
                start_freq,
                stop_freq,
                points_per_unit,
                sweep,
            };
            let report = preflight_saved_output(&output, [(analysis_id, &spec)]);
            assert_eq!(report.compatible_analysis_count(), 1);
            assert_eq!(
                report.storage_estimate(),
                &SavedOutputStorageEstimate::ExactBytes(expected_count * 4 * 8)
            );
            assert!(matches!(
                report.semantic_status(),
                SavedOutputSemanticStatus::RuntimeBound { .. }
            ));
        }
    }

    /// Automatic's node voltage keeps every point a transient accepted, so it
    /// streams there, known only as the run writes it. On a grid the
    /// analysis fixes it is still priced at that grid.
    #[test]
    fn an_automatic_node_voltage_streams_on_a_transient() {
        let automatic = output()
            .with_origin(rspice_simulation_contract::saved_output::SavedOutputOrigin::Automatic);
        let (transient, ac) = (AnalysisInstanceId::new(), AnalysisInstanceId::new());
        let report = preflight_saved_output(&automatic, [(transient, &transient_spec())]);
        assert_eq!(
            report.storage_estimate(),
            &SavedOutputStorageEstimate::ExactBytes(0)
        );
        assert_eq!(report.streamed_analysis_ids(), [transient]);
        assert!(report.retained_engine_source_analysis_ids().is_empty());

        let spec = AnalysisSpec::Ac {
            start_freq: 1.0,
            stop_freq: 1000.0,
            points_per_unit: 10,
            sweep: FrequencySweep::Decade,
        };
        let report = preflight_saved_output(&automatic, [(ac, &spec)]);
        assert_eq!(
            report.storage_estimate(),
            &SavedOutputStorageEstimate::ExactBytes(31 * 4 * 8)
        );
        assert!(report.streamed_analysis_ids().is_empty());
    }

    /// An output an engineer keeps at every accepted point streams on a
    /// transient as Automatic's does: nothing known before the solve, so
    /// nothing to refuse it on.
    #[test]
    fn an_output_at_every_accepted_point_streams_on_a_transient() {
        let output = output();
        let (analysis, spec) = (AnalysisInstanceId::new(), transient_spec());
        let report = preflight_saved_output(&output, [(analysis, &spec)]);
        assert_eq!(
            report.storage_estimate(),
            &SavedOutputStorageEstimate::ExactBytes(0)
        );
        assert_eq!(report.streamed_analysis_ids(), [analysis]);
    }

    #[test]
    fn qp_transfer_counts_use_explicit_signed_and_logarithmic_native_grids() {
        use rspice_simulation_contract::quasi_periodic_draft::QuasiPeriodicAcDraft;
        use rspice_simulation_contract::quasi_periodic_draft::QuasiPeriodicTransferDraft;
        let ac = QuasiPeriodicAcDraft {
            explicit_offsets: "-1, 0, 1, 2".into(),
            ..Default::default()
        };
        let mut xf = QuasiPeriodicTransferDraft {
            explicit_frequencies: "-1, 0, 1".into(),
            ..Default::default()
        };
        assert_eq!(quasi_periodic_sample_count(&ac.to_spec().unwrap()), Some(4));
        assert_eq!(quasi_periodic_sample_count(&xf.to_spec().unwrap()), Some(3));
        xf.explicit_frequencies.clear();
        xf.sweep.start = "-10".into();
        xf.sweep.stop = "10".into();
        xf.sweep.sweep = 2;
        xf.sweep.points = "5".into();
        assert_eq!(quasi_periodic_sample_count(&xf.to_spec().unwrap()), Some(5));
        xf.sweep.start = "1".into();
        xf.sweep.stop = "12".into();
        xf.sweep.sweep = 0;
        xf.sweep.points = "3".into();
        assert_eq!(
            quasi_periodic_sample_count(&xf.to_spec().unwrap()),
            Some(4),
            "native logarithmic grids use ceil(density*span)"
        );
    }
}
