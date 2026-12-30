//! AC and noise analysis over the engine bridge.

use std::collections::{HashMap, HashSet};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::analysis::noise::NoiseResult;

use super::{EngineBridge, ensure_not_aborted};
use crate::error::SimulationError;
use crate::results::{SampledWaveform, SimulationResult};
use rspice_simulation_contract::config::{
    AcAnalysisConfig, AcDataParameterColumn, NoiseAnalysisConfig, NoiseContributionDetail,
    NoiseIntegrationMode,
};

impl EngineBridge {
    /// Run AC small-signal analysis.
    pub(super) fn run_ac(
        &self,
        netlist: &rspice_core::Netlist,
        config: &AcAnalysisConfig,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let frequencies = rspice_core::analysis::ac::AcSweepProfile::for_netlist(netlist)
            .frequencies(
                config.sweep_type.freq_variation(),
                config.num_points,
                config.start_freq,
                config.stop_freq,
                self.engine.config().resource_limits.max_result_values,
                abort,
            )
            .map_err(|error| sweep_error("AC", error))?;
        ensure_not_aborted(abort)?;
        self.run_ac_frequencies(netlist, frequencies, abort)
    }

    pub(super) fn run_ac_frequencies(
        &self,
        netlist: &rspice_core::Netlist,
        frequencies: Vec<f64>,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        if frequencies.is_empty() {
            return Err(SimulationError::InvalidConfig(
                "Invalid frequency sweep configuration".to_string(),
            ));
        }

        let engine = self.engine_for_netlist(netlist);
        let ac_results = engine
            .run_ac_keeping_saves_with_abort(netlist, &frequencies, abort)
            .map_err(|e| self.translate_error(e))?;
        Self::finish_ac_run(netlist, frequencies, ac_results, abort)
    }

    /// Apply the exact frequency-table rows, including row-local parameters.
    pub(super) fn run_ac_data(
        &self,
        netlist: &rspice_core::Netlist,
        table_name: &str,
        frequencies: Vec<f64>,
        table_options: &rspice_simulation_contract::config::AcDataTableOptions,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let config = table_options.config(table_name, frequencies);
        config
            .validate()
            .map_err(|errors| SimulationError::InvalidConfig(errors.join("; ")))?;
        // Older direct worker requests carry only an axis, without a table in
        // their source. A present table is authoritative and must match it.
        let authored;
        let netlist = if let Some(table) = netlist
            .data_tables
            .iter()
            .find(|table| table.name.eq_ignore_ascii_case(table_name))
        {
            check_frequency_table(
                "AC",
                table,
                (!config.frequencies.is_empty()).then_some(config.frequencies.as_slice()),
                &config.parameter_columns,
                abort,
            )?;
            netlist
        } else {
            if table_options.from_netlist {
                return Err(SimulationError::InvalidConfig(format!(
                    "AC DATA references unknown .DATA table '{table_name}'"
                )));
            }
            if config.parameter_columns.is_empty() {
                return self.run_ac_frequencies(netlist, config.frequencies, abort);
            }
            let mut with_table = netlist.clone();
            with_table.data_tables.push(config.authored_table());
            authored = with_table;
            &authored
        };
        let table = self
            .engine_for_netlist(netlist)
            .run_ac_table_with_abort(netlist, table_name, abort)
            .map_err(|error| self.translate_error(error))?;
        let measurements = rspice_core::analysis::evaluate_ac_table_measurements_with_abort(
            netlist, &table, abort,
        )?;
        let frequencies = table.points.iter().map(|point| point.frequency).collect();
        let measurements = super::named_as_written(netlist, measurements);
        Self::ac_result(frequencies, &table.points, measurements, abort)
    }

    pub(super) fn finish_ac_run(
        netlist: &rspice_core::Netlist,
        frequencies: Vec<f64>,
        ac_results: Vec<rspice_core::analysis::AcResult>,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let measurements = rspice_core::analysis::evaluate_ac_measurements_with_abort(
            netlist,
            &ac_results,
            abort,
        )?;
        let measurements = super::named_as_written(netlist, measurements);
        Self::ac_result(frequencies, &ac_results, measurements, abort)
    }

    fn ac_result(
        frequencies: Vec<f64>,
        ac_results: &[rspice_core::analysis::AcResult],
        measurements: Vec<rspice_core::MeasureResult>,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        validate_ac_results(&frequencies, ac_results)?;

        let first_result = &ac_results[0];
        let mut waveforms = HashMap::new();

        for node_idx in 0..first_result.voltages.len() {
            ensure_not_aborted(abort)?;
            let mut real_values = Vec::with_capacity(frequencies.len());
            let mut imag_values = Vec::with_capacity(frequencies.len());

            for result in ac_results {
                ensure_not_aborted(abort)?;
                let value = result.voltages[node_idx];
                real_values.push(value.re);
                imag_values.push(value.im);
            }

            let name = format!("V({})", first_result.node_names[node_idx]);
            let mut waveform =
                SampledWaveform::new_complex(&name, frequencies.clone(), real_values, imag_values);
            waveform.y_unit = "V".to_owned();
            waveforms.insert(name, waveform);
        }

        for branch_idx in 0..first_result.currents.len() {
            ensure_not_aborted(abort)?;
            // A terminal meter's label the deck does not name as a column is
            // not listed beside the meter's own.
            if !first_result.lists_branch(branch_idx) {
                continue;
            }
            let mut real_values = Vec::with_capacity(frequencies.len());
            let mut imag_values = Vec::with_capacity(frequencies.len());

            for result in ac_results {
                ensure_not_aborted(abort)?;
                let value = result.currents[branch_idx];
                real_values.push(value.re);
                imag_values.push(value.im);
            }

            let name = format!("I({})", first_result.branch_names[branch_idx]);
            let mut waveform =
                SampledWaveform::new_complex(&name, frequencies.clone(), real_values, imag_values);
            waveform.y_unit = "A".to_owned();
            waveforms.insert(name, waveform);
        }

        ensure_not_aborted(abort)?;
        Ok(SimulationResult::Ac {
            convergence: None,
            noise_reference_temperature_kelvin: None,
            reference_impedances_ohm: None,
            frequencies,
            waveforms,
            measurements,
        })
    }

    /// Run noise analysis.
    pub(super) fn run_noise(
        &self,
        netlist: &rspice_core::Netlist,
        config: &NoiseAnalysisConfig,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let engine = self.engine_for_netlist(netlist);
        let output_node = config.output_node.trim();
        if output_node.is_empty() {
            return Err(SimulationError::InvalidConfig(
                "Noise output node is required".to_string(),
            ));
        }
        let input_source = config.input_source.trim();
        if input_source.is_empty() {
            return Err(SimulationError::InvalidConfig(
                "Noise input source is required for input-referred noise".to_string(),
            ));
        }
        let output_reference = nonempty_trimmed(&config.reference_node);

        // A table the run authored travels with its request; a request that
        // reached the engine without it in the deck brings it along.
        if let Some(table_name) = config.data_table_name.as_deref() {
            let authored;
            let netlist = if let Some(table) = netlist
                .data_tables
                .iter()
                .find(|table| table.name.eq_ignore_ascii_case(table_name))
            {
                check_frequency_table(
                    "Noise",
                    table,
                    config.explicit_frequencies.as_deref(),
                    &config.parameter_columns,
                    abort,
                )?;
                netlist
            } else if !config.parameter_columns.is_empty() {
                config
                    .validate()
                    .map_err(|errors| SimulationError::InvalidConfig(errors.join("; ")))?;
                let mut with_table = netlist.clone();
                with_table.data_tables.push(
                    rspice_simulation_contract::config::AcDataAnalysisConfig {
                        table_name: table_name.to_owned(),
                        frequencies: config.generate_frequencies(),
                        authored: true,
                        parameter_columns: config.parameter_columns.clone(),
                    }
                    .authored_table(),
                );
                authored = with_table;
                &authored
            } else {
                netlist
            };
            let table = engine
                .run_noise_table_named_with_input_source_and_abort(
                    netlist,
                    output_node,
                    output_reference,
                    input_source,
                    table_name,
                    config.default_temperature(),
                    abort,
                )
                .map_err(|e| self.translate_error(e))?;
            let measurements = rspice_core::analysis::evaluate_noise_table_measurements_with_abort(
                netlist, &table, abort,
            )?;
            return Self::noise_result(
                config,
                &table.points,
                super::named_as_written(netlist, measurements),
                table.supports_band_integration(),
                abort,
            );
        }
        let noise_results = {
            let limit = engine.config().resource_limits.max_result_values;
            let generated;
            let frequencies = if let Some(points) = config.explicit_frequencies.as_deref() {
                if points.len() > limit {
                    return Err(sweep_error(
                        "Noise",
                        rspice_core::analysis::FrequencyGridError::LimitExceeded {
                            requested: points.len(),
                            limit,
                        },
                    ));
                }
                points
            } else {
                generated = rspice_core::analysis::ac::AcSweepProfile::for_netlist(netlist)
                    .frequencies(
                        config.sweep_type.freq_variation(),
                        config.num_points,
                        config.start_freq,
                        config.stop_freq,
                        limit,
                        abort,
                    )
                    .map_err(|error| sweep_error("Noise", error))?;
                &generated
            };
            ensure_not_aborted(abort)?;
            if frequencies.is_empty() {
                return Err(SimulationError::InvalidConfig(
                    "Invalid noise frequency sweep configuration".to_string(),
                ));
            }
            engine
                .run_noise_named_with_input_source_and_abort(
                    netlist,
                    output_node,
                    output_reference,
                    input_source,
                    frequencies,
                    config.default_temperature(),
                    abort,
                )
                .map_err(|e| self.translate_error(e))?
        };
        Self::finish_noise_run(netlist, config, noise_results, abort)
    }

    /// Project a named, input-referred noise run onto its result, under the
    /// request's contribution and integration policies.
    pub(super) fn finish_noise_run(
        netlist: &rspice_core::Netlist,
        config: &NoiseAnalysisConfig,
        noise_results: Vec<NoiseResult>,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;

        let measurements = rspice_core::analysis::evaluate_noise_measurements_with_abort(
            netlist,
            &noise_results,
            abort,
        )?;
        let integrate =
            rspice_core::analysis::IntegratedNoise::from_slice(&noise_results).spans_band();
        let measurements = super::named_as_written(netlist, measurements);
        Self::noise_result(config, &noise_results, measurements, integrate, abort)
    }

    fn noise_result(
        config: &NoiseAnalysisConfig,
        noise_results: &[NoiseResult],
        measurements: Vec<rspice_core::MeasureResult>,
        integrate: bool,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        // The named API above validates the selected independent source and
        // computes a real transfer normalization before returning. Only that
        // successful path is allowed to publish an input-referred spectrum.
        validate_noise_results(noise_results, abort)?;
        let frequencies = noise_results
            .iter()
            .map(|result| result.frequency)
            .collect::<Vec<_>>();

        let band = frequencies.iter().copied().fold(
            (f64::INFINITY, f64::NEG_INFINITY),
            |(minimum, maximum), frequency| (minimum.min(frequency), maximum.max(frequency)),
        );
        ensure_not_aborted(abort)?;
        let input_quantity = noise_results.first().and_then(|point| point.input_quantity);
        // Preserve the authored order. Sorting unrelated rows by frequency
        // would manufacture an integral across different operating points.
        let integrated = rspice_core::analysis::IntegratedNoise::from_slice(noise_results);
        let mode = if integrate {
            config.integration_mode
        } else {
            NoiseIntegrationMode::Disabled
        };
        let limit = match config.contribution_detail {
            NoiseContributionDetail::AllContributors => usize::MAX,
            NoiseContributionDetail::Top50 => 50,
            NoiseContributionDetail::Top20 => 20,
            NoiseContributionDetail::SummaryOnly => 0,
        };
        let (mut contribution_summary, output_rms) = if integrate && limit != 0 {
            integrated.contribution_summary_with_total()
        } else if mode != NoiseIntegrationMode::Disabled {
            (Vec::new(), integrated.total_output_noise())
        } else {
            (Vec::new(), 0.)
        };
        contribution_summary.truncate(limit);
        ensure_not_aborted(abort)?;
        let mut rows = Vec::with_capacity(contribution_summary.len());
        for contribution in contribution_summary {
            ensure_not_aborted(abort)?;
            rows.push(rspice_results::noise::NoiseContributorRow {
                device: contribution.device_name,
                mechanism: contribution.mechanism,
                power: contribution.integrated_power,
                share_pct: contribution.percentage,
            });
        }
        let (output_noise, input_noise, contributors) =
            collect_noise_series(noise_results, true, &rows, limit, abort)?;
        let (total_rms, input_rms) = retain_integrated_totals(
            output_rms,
            input_noise
                .as_ref()
                .filter(|_| mode == NoiseIntegrationMode::Enabled)
                .map(|_| integrated.total_input_referred_noise()),
            mode,
        );
        let summary = rspice_results::noise::NoiseSummary {
            input_quantity,
            conversion: None,
            noise_figure: None,
            rows,
            total_rms,
            input_rms,
            band,
        };
        ensure_not_aborted(abort)?;

        Ok(SimulationResult::Noise {
            output_unit: Some(rspice_core::analysis::MeasurementUnit::Known(
                "V²/Hz".into(),
            )),
            frequencies,
            output_noise,
            phase_noise: None,
            input_noise,
            contributors,
            summary: Some(summary),
            measurements,
        })
    }
}

fn sweep_error(
    analysis: &str,
    error: rspice_core::analysis::FrequencyGridError,
) -> SimulationError {
    match error {
        rspice_core::analysis::FrequencyGridError::Aborted => SimulationError::Aborted,
        rspice_core::analysis::FrequencyGridError::LimitExceeded { requested, limit } => {
            SimulationError::ResourceLimit {
                resource: "result_values".into(),
                requested,
                limit,
            }
        }
        error => SimulationError::InvalidConfig(format!("{analysis} frequency grid: {error}")),
    }
}

fn nonempty_trimmed(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// A request can carry a snapshot of the same table as the deck. Check it
/// before solving, without copying every name and override into every row.
fn check_frequency_table(
    analysis: &str,
    table: &rspice_core::netlist::DataTable,
    frequencies: Option<&[f64]>,
    columns: &[AcDataParameterColumn],
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let invalid = |error| SimulationError::InvalidConfig(format!("{analysis} DATA {error}"));
    let axis = table.frequency_column().map_err(invalid)?;
    let axis_mismatch = || {
        SimulationError::InvalidConfig(format!(
            "{analysis} DATA table does not match the configured frequency axis"
        ))
    };
    if frequencies.is_some_and(|values| table.rows.len() != values.len()) {
        return Err(axis_mismatch());
    }
    let mut bindings = Vec::with_capacity(columns.len());
    if !columns.is_empty() {
        let positions = table
            .params
            .iter()
            .enumerate()
            .map(|(index, name)| (name.to_ascii_uppercase(), index))
            .collect::<HashMap<_, _>>();
        if positions.len() != columns.len() + 1 {
            return Err(SimulationError::InvalidConfig(format!(
                "{analysis} DATA table does not match the configured parameter columns"
            )));
        }
        for column in columns {
            let Some(&position) = positions.get(&column.name.to_ascii_uppercase()) else {
                return Err(SimulationError::InvalidConfig(format!(
                    "{analysis} DATA table is missing parameter '{}'",
                    column.name
                )));
            };
            bindings.push((position, &column.values));
        }
    }
    for (index, row) in table.rows.iter().enumerate() {
        ensure_not_aborted(abort)?;
        let frequency = table
            .validate_frequency_row(index, row, axis)
            .map_err(invalid)?;
        if frequencies.is_some_and(|values| frequency.to_bits() != values[index].to_bits()) {
            return Err(axis_mismatch());
        }
        if bindings.iter().any(|&(position, values)| {
            values
                .get(index)
                .is_none_or(|v| row[position].to_bits() != v.to_bits())
        }) {
            return Err(SimulationError::InvalidConfig(format!(
                "{analysis} DATA table row {} does not match the configured parameter values",
                index + 1
            )));
        }
    }
    Ok(())
}

fn validate_ac_results(
    requested_frequencies: &[f64],
    results: &[rspice_core::analysis::AcResult],
) -> Result<(), SimulationError> {
    if requested_frequencies.is_empty()
        || requested_frequencies
            .iter()
            .any(|frequency| !frequency.is_finite() || *frequency < 0.0)
    {
        return Err(SimulationError::InvalidConfig(
            "AC frequencies must be finite and non-negative".to_owned(),
        ));
    }
    if results.len() != requested_frequencies.len() {
        return Err(SimulationError::SolverError(format!(
            "AC engine returned {} points for {} requested frequencies",
            results.len(),
            requested_frequencies.len()
        )));
    }
    let first = &results[0];
    if first.node_names.len() != first.voltages.len()
        || first.branch_names.len() != first.currents.len()
    {
        return Err(SimulationError::SolverError(
            "AC reference point returned an inconsistent signal shape".to_owned(),
        ));
    }
    if first
        .node_names
        .iter()
        .chain(first.branch_names.iter())
        .any(|name| name.trim().is_empty())
    {
        return Err(SimulationError::SolverError(
            "AC engine returned an unnamed signal".to_owned(),
        ));
    }
    let mut signal_names =
        HashSet::with_capacity(first.node_names.len() + first.branch_names.len());
    if first
        .node_names
        .iter()
        .map(|name| format!("v({})", name.trim().to_ascii_lowercase()))
        .chain(
            first
                .branch_names
                .iter()
                .map(|name| format!("i({})", name.trim().to_ascii_lowercase())),
        )
        .any(|name| !signal_names.insert(name))
    {
        return Err(SimulationError::SolverError(
            "AC engine returned duplicate signal identities".to_owned(),
        ));
    }
    for (point_index, (requested, result)) in requested_frequencies.iter().zip(results).enumerate()
    {
        if requested.to_bits() != result.frequency.to_bits() {
            return Err(SimulationError::SolverError(format!(
                "AC result point {} changed requested frequency {:.16e} to {:.16e}",
                point_index + 1,
                requested,
                result.frequency
            )));
        }
        if result.node_names != first.node_names || result.branch_names != first.branch_names {
            return Err(SimulationError::SolverError(format!(
                "AC result point {} changed the solved signal basis",
                point_index + 1
            )));
        }
        if result.voltages.len() != first.voltages.len()
            || result.currents.len() != first.currents.len()
        {
            return Err(SimulationError::SolverError(format!(
                "AC result point {} returned an inconsistent signal shape",
                point_index + 1
            )));
        }
        if result
            .voltages
            .iter()
            .chain(&result.currents)
            .any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(SimulationError::SolverError(format!(
                "AC result point {} contains a non-finite value",
                point_index + 1
            )));
        }
    }
    Ok(())
}

fn validate_noise_results(
    results: &[NoiseResult],
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let Some(first) = results.first() else {
        return Err(SimulationError::SolverError(
            "noise engine returned no solved points".to_owned(),
        ));
    };
    if first.node_names.len() != first.voltages.len()
        || first.branch_names.len() != first.currents.len()
    {
        return Err(SimulationError::SolverError(
            "noise reference point returned an inconsistent small-signal shape".to_owned(),
        ));
    }
    if first
        .node_names
        .iter()
        .chain(first.branch_names.iter())
        .any(|name| name.trim().is_empty())
    {
        return Err(SimulationError::SolverError(
            "noise engine returned an unnamed small-signal quantity".to_owned(),
        ));
    }
    if first.contribution_catalog.iter().any(|identity| {
        identity.device.trim().is_empty()
            || identity
                .mechanism
                .as_deref()
                .is_some_and(|mechanism| mechanism.trim().is_empty())
    }) {
        return Err(SimulationError::SolverError(
            "noise engine returned an invalid contribution identity".to_owned(),
        ));
    }
    let mut signal_names =
        HashSet::with_capacity(first.node_names.len() + first.branch_names.len());
    if first
        .node_names
        .iter()
        .map(|name| format!("v({})", name.trim().to_ascii_lowercase()))
        .chain(
            first
                .branch_names
                .iter()
                .map(|name| format!("i({})", name.trim().to_ascii_lowercase())),
        )
        .any(|name| !signal_names.insert(name))
    {
        return Err(SimulationError::SolverError(
            "noise engine returned duplicate small-signal identities".to_owned(),
        ));
    }
    let mut contributor_identities = HashSet::with_capacity(first.contribution_catalog.len());
    if first.contribution_catalog.iter().any(|identity| {
        !contributor_identities.insert((
            identity.device.trim().to_ascii_lowercase(),
            identity
                .mechanism
                .as_deref()
                .map(|mechanism| mechanism.trim().to_ascii_lowercase()),
        ))
    }) {
        return Err(SimulationError::SolverError(
            "noise engine returned duplicate contribution identities".to_owned(),
        ));
    }
    let mut catalog = None;
    for (point_index, result) in results.iter().enumerate() {
        ensure_not_aborted(abort)?;
        if !result.frequency.is_finite() || result.frequency < 0.0 {
            return Err(SimulationError::SolverError(format!(
                "noise result point {} has an invalid frequency",
                point_index + 1
            )));
        }
        if result.input_quantity != first.input_quantity
            || result.node_names != first.node_names
            || result.branch_names != first.branch_names
            || result.voltages.len() != first.voltages.len()
            || result.currents.len() != first.currents.len()
        {
            return Err(SimulationError::SolverError(format!(
                "noise result point {} changed the small-signal basis",
                point_index + 1
            )));
        }
        if result.contribution_catalog != first.contribution_catalog {
            return Err(SimulationError::SolverError(format!(
                "noise result point {} changed the contribution catalog",
                point_index + 1
            )));
        }
        if result
            .voltages
            .iter()
            .chain(&result.currents)
            .any(|value| !value.re.is_finite() || !value.im.is_finite())
            || !result.output_noise_density.is_finite()
            || result.output_noise_density < 0.0
            || !result.input_referred_density.is_finite()
            || result.input_referred_density < 0.0
            || !result.input_gain_magnitude.is_finite()
            || result.input_gain_magnitude < 0.0
            || !result.input_gain_squared.is_finite()
            || result.input_gain_squared < 0.0
        {
            return Err(SimulationError::SolverError(format!(
                "noise result point {} contains an invalid numeric value",
                point_index + 1
            )));
        }
        for (index, contribution) in result.contributions.iter().enumerate() {
            // Ordinary device sweeps follow catalog order. Sparse, repeated or
            // reordered mechanisms share one lookup index across all rows.
            if first.contribution_catalog.get(index) != Some(&contribution.identity)
                && !catalog
                    .get_or_insert_with(|| {
                        first.contribution_catalog.iter().collect::<HashSet<_>>()
                    })
                    .contains(&contribution.identity)
            {
                return Err(SimulationError::SolverError(format!(
                    "noise result point {} contains an uncataloged contribution",
                    point_index + 1
                )));
            }
            if !contribution.output_contribution.is_finite()
                || contribution.output_contribution < 0.0
                || !contribution.input_contribution.is_finite()
                || contribution.input_contribution < 0.0
                || !contribution.percentage.is_finite()
                || contribution.percentage < 0.0
            {
                return Err(SimulationError::SolverError(format!(
                    "noise result point {} contains an invalid contribution",
                    point_index + 1
                )));
            }
        }
    }
    Ok(())
}

type NoiseSeries = (Vec<f64>, Option<Vec<f64>>, HashMap<String, Vec<f64>>);

fn collect_noise_series(
    results: &[NoiseResult],
    input_is_normalized: bool,
    rows: &[rspice_results::noise::NoiseContributorRow],
    limit: usize,
    abort: &dyn AbortSignal,
) -> Result<NoiseSeries, SimulationError> {
    let point_count = results.len();
    let mut output_noise = Vec::with_capacity(point_count);
    let mut input_noise = (input_is_normalized
        && results.iter().all(|point| point.input_referral_available()))
    .then(|| Vec::with_capacity(point_count));
    // On a ranked sweep allocate just the retained waveforms. Keep borrowed
    // identities until publication so each label is formatted only once.
    let ranked = !rows.is_empty();
    let mut contributors = HashMap::with_capacity(rows.len());
    for row in rows {
        contributors.insert(
            (row.device.as_str(), row.mechanism.as_str()),
            vec![0.; point_count],
        );
    }
    let mut skip = limit == 0;

    for (point_index, result) in results.iter().enumerate() {
        ensure_not_aborted(abort)?;
        output_noise.push(result.output_noise_density);
        if let Some(input_noise) = input_noise.as_mut() {
            input_noise.push(result.input_referred_density);
        }

        if skip {
            continue;
        }
        for contribution in &result.contributions {
            ensure_not_aborted(abort)?;
            let mechanism = contribution
                .identity
                .mechanism
                .as_deref()
                .unwrap_or_else(|| contribution.noise_type.label());
            let key = (contribution.identity.device.as_str(), mechanism);
            let values = if ranked {
                let Some(values) = contributors.get_mut(&key) else {
                    continue;
                };
                values
            } else {
                // Single points and mixed-bias tables have no ranking. Keep
                // all traces if they fit, with no arbitrary subset on overflow.
                if contributors.len() == limit && !contributors.contains_key(&key) {
                    contributors.clear();
                    skip = true;
                    break;
                }
                contributors
                    .entry(key)
                    .or_insert_with(|| vec![0.; point_count])
            };
            values[point_index] += contribution.output_contribution;
        }
    }

    let mut traces = HashMap::with_capacity(contributors.len());
    for ((device, mechanism), values) in contributors {
        let label = contributor_key(device, mechanism);
        if traces.insert(label, values).is_some() {
            return Err(SimulationError::SolverError(
                "noise contributors have ambiguous display names".into(),
            ));
        }
    }
    Ok((output_noise, input_noise, traces))
}

fn contributor_key(device: &str, mechanism: &str) -> String {
    format!("{device} · {mechanism}")
}

fn retain_integrated_totals(
    output_rms: f64,
    input_rms: Option<f64>,
    mode: NoiseIntegrationMode,
) -> (Option<f64>, Option<f64>) {
    match mode {
        NoiseIntegrationMode::Enabled => (Some(output_rms), input_rms),
        NoiseIntegrationMode::OutputNoiseOnly => (Some(output_rms), None),
        NoiseIntegrationMode::Disabled => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::analysis::NoiseContribution;
    use rspice_core::analysis::{NoiseSourceIdentity, NoiseSourceType};

    use super::*;
    use rspice_simulation_contract::config::FrequencySweep;

    const DIFFERENTIAL_NOISE_DECK: &str = "\
differential noise bridge
V1 in 0 0 AC 1
R1 in p 1k
R2 p n 2k
R3 n 0 3k
.end
";

    fn exact_noise_config(input_source: &str) -> NoiseAnalysisConfig {
        NoiseAnalysisConfig {
            output_node: "p".to_string(),
            reference_node: "n".to_string(),
            input_source: input_source.to_string(),
            sweep_type: FrequencySweep::Linear,
            num_points: 2,
            start_freq: 1.0e3,
            stop_freq: 2.0e3,
            ..NoiseAnalysisConfig::default()
        }
    }

    #[test]
    fn named_profile_applies_to_regular_ac_and_noise_but_preserves_explicit_frequencies() {
        let bridge = EngineBridge::new();
        let ac = AcAnalysisConfig {
            num_points: 3,
            stop_freq: 19.2,
            ..AcAnalysisConfig::default()
        };
        let mut noise = NoiseAnalysisConfig {
            sweep_type: ac.sweep_type,
            num_points: ac.num_points,
            start_freq: ac.start_freq,
            stop_freq: ac.stop_freq,
            ..exact_noise_config("V1")
        };
        for (source, count) in [("LTSPICE", 5), ("QSPICE", 4)] {
            let deck = rspice_core::Netlist::parse(
                &DIFFERENTIAL_NOISE_DECK
                    .replace(".end", &format!(".options rspice_source={source}\n.end")),
            )
            .unwrap();
            let SimulationResult::Ac { frequencies, .. } =
                bridge.run_ac(&deck, &ac, &NoAbort).unwrap()
            else {
                panic!("expected AC");
            };
            assert_eq!(frequencies.len(), count);
            assert_eq!(frequencies.last(), Some(&19.2));
            let run = |config: &NoiseAnalysisConfig| {
                let SimulationResult::Noise { frequencies, .. } =
                    bridge.run_noise(&deck, config, &NoAbort).unwrap()
                else {
                    panic!("expected noise");
                };
                frequencies
            };
            assert_eq!(run(&noise), frequencies);
            noise.explicit_frequencies = Some(vec![2., 4., 12.]);
            assert_eq!(run(&noise), [2., 4., 12.]);
            noise.explicit_frequencies = None;
        }
    }

    #[test]
    fn noise_checks_the_grid_limit_before_allocating_or_solving() {
        let mut config = rspice_core::SimulationConfig::default();
        config.resource_limits.max_result_values = 3;
        let bridge = EngineBridge::try_with_config(config).unwrap();
        let deck = rspice_core::Netlist::parse(DIFFERENTIAL_NOISE_DECK).unwrap();
        let mut noise = exact_noise_config("V1");
        noise.num_points = 1_000_000_000;
        for points in [None, Some(vec![1., 2., 3., 4.])] {
            noise.explicit_frequencies = points;
            assert!(matches!(
                bridge.run_noise(&deck, &noise, &NoAbort),
                Err(SimulationError::ResourceLimit {
                    requested: 4,
                    limit: 3,
                    ..
                })
            ));
        }
    }

    #[test]
    fn ac_result_shape_mismatch_is_a_terminal_error() {
        let point = rspice_core::analysis::AcResult {
            unlisted_labels: Default::default(),
            frequency: 1.0e3,
            node_names: vec!["out".to_owned()].into(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
        };

        let error = validate_ac_results(&[1.0e3], &[point])
            .expect_err("missing voltage data must not be filled with zero");

        assert!(matches!(error, SimulationError::SolverError(_)));
        assert!(error.to_string().contains("signal shape"));
    }

    #[test]
    fn bridge_ac_retains_voltage_and_current_units_at_the_producer() {
        let netlist = rspice_core::Netlist::parse(DIFFERENTIAL_NOISE_DECK).unwrap();
        let SimulationResult::Ac { waveforms, .. } = EngineBridge::new()
            .run_ac_frequencies(&netlist, vec![1e3, 2e3], &NoAbort)
            .unwrap()
        else {
            panic!("AC result expected")
        };
        assert_eq!(waveforms.len(), 4);
        assert_eq!(
            waveforms.values().filter(|wave| wave.y_unit == "V").count(),
            3
        );
        assert_eq!(
            waveforms.values().filter(|wave| wave.y_unit == "A").count(),
            1
        );
        assert!(
            waveforms
                .values()
                .all(|wave| wave.is_complex && wave.y_imag.is_some())
        );
    }

    #[test]
    fn frequency_table_measurements_use_the_parameters_of_the_solved_row() {
        let netlist = rspice_core::Netlist::parse(
            "row parameters\n.param p=1 q={2*p}\nV1 out 0 AC 1\nR1 out 0 {p*1k}\n\
             .data sweep FREQ p\n10 3\n20 5\n10 7\n.enddata\n\
             .meas AC ac_q FIND {q} AT=20\n.meas NOISE noise_q FIND {q} AT=20\n.end\n",
        )
        .unwrap();
        let bridge = EngineBridge::new();
        let axis = vec![10., 20., 10.];
        let options = rspice_simulation_contract::config::AcDataTableOptions {
            from_netlist: true,
            parameter_columns: Vec::new(),
        };
        let SimulationResult::Ac {
            frequencies,
            measurements,
            ..
        } = bridge
            .run_ac_data(&netlist, "sweep", axis.clone(), &options, &NoAbort)
            .unwrap()
        else {
            panic!("AC result expected")
        };
        assert_eq!(frequencies, axis);
        assert_eq!(measurements[0].value, Some(10.));
        let noise = NoiseAnalysisConfig {
            input_source: "V1".into(),
            output_node: "out".into(),
            data_table_name: Some("sweep".into()),
            explicit_frequencies: Some(axis.clone()),
            ..NoiseAnalysisConfig::default()
        };
        let SimulationResult::Noise {
            frequencies,
            measurements,
            ..
        } = bridge.run_noise(&netlist, &noise, &NoAbort).unwrap()
        else {
            panic!("noise result expected")
        };
        assert_eq!(frequencies, axis);
        assert_eq!(measurements[0].value, Some(10.));
    }

    #[test]
    fn noise_data_matches_the_requested_axis_and_parameter_columns_before_solving() {
        let deck = rspice_core::Netlist::parse(
            "table identity\n.param p=1 q=2\nV1 in 0 AC 1\nR1 in out {p*1k}\nR2 out 0 {q*1k}\n\
             .data SWEEP q HERTZ p\n2 10 1\n3 20 4\n.enddata\n.end\n",
        )
        .unwrap();
        let bridge = EngineBridge::new();
        let mut noise = NoiseAnalysisConfig {
            output_node: "out".into(),
            input_source: "V1".into(),
            data_table_name: Some("sweep".into()),
            explicit_frequencies: Some(vec![10., 20.]),
            parameter_columns: vec![
                AcDataParameterColumn {
                    name: "P".into(),
                    values: vec![1., 4.],
                },
                AcDataParameterColumn {
                    name: "q".into(),
                    values: vec![2., 3.],
                },
            ],
            ..NoiseAnalysisConfig::default()
        };
        bridge.run_noise(&deck, &noise, &NoAbort).unwrap();
        let mut missing = deck.clone();
        missing.data_tables.clear();
        bridge.run_noise(&missing, &noise, &NoAbort).unwrap();
        let mismatch = |noise: &NoiseAnalysisConfig, reason: &str| {
            let error = bridge.run_noise(&deck, noise, &NoAbort).unwrap_err();
            assert!(matches!(error, SimulationError::InvalidConfig(_)));
            assert!(error.to_string().contains(reason), "{error}");
        };
        noise.explicit_frequencies = Some(vec![10., 20.0_f64.next_up()]);
        mismatch(&noise, "frequency axis");
        noise.explicit_frequencies = Some(vec![10., 20.]);
        noise.parameter_columns[0].values[1] = 4.0_f64.next_up();
        mismatch(&noise, "row 2");
        noise.parameter_columns.pop();
        mismatch(&noise, "columns");
    }

    #[test]
    fn only_a_rising_noise_table_at_one_operating_point_has_a_band() {
        let bridge = EngineBridge::new();
        for (frequency, resistance, integrates) in
            [(20, 1, true), (20, 2, false), (10, 1, false), (5, 1, false)]
        {
            let deck = rspice_core::Netlist::parse(&format!(
                "noise table\n.param r=1\nV1 in 0 AC 1\nR1 in out {{r*1k}}\nR2 out 0 2k\n\
                 .data sweep FREQ r\n10 1\n{frequency} {resistance}\n.enddata\n.end\n"
            ))
            .unwrap();
            let noise = NoiseAnalysisConfig {
                input_source: "V1".into(),
                output_node: "out".into(),
                data_table_name: Some("sweep".into()),
                explicit_frequencies: Some(vec![10., f64::from(frequency)]),
                ..NoiseAnalysisConfig::default()
            };
            let SimulationResult::Noise {
                frequencies,
                contributors,
                summary: Some(summary),
                ..
            } = bridge.run_noise(&deck, &noise, &NoAbort).unwrap()
            else {
                panic!("noise result expected")
            };
            assert_eq!(frequencies, [10., f64::from(frequency)]);
            assert_eq!(contributors.len(), 2);
            assert_eq!(summary.total_rms.is_some(), integrates);
            assert_eq!(summary.input_rms.is_some(), integrates);
            assert_eq!(!summary.rows.is_empty(), integrates);
        }
    }

    #[test]
    fn bridge_noise_uses_named_differential_input_referred_solver() {
        let netlist = rspice_core::Netlist::parse(DIFFERENTIAL_NOISE_DECK).expect("deck parses");
        let config = exact_noise_config("v1");
        let frequencies = config.generate_frequencies();
        let expected = rspice_core::Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "p",
                Some("n"),
                "V1",
                &frequencies,
                config.default_temperature(),
                &NoAbort,
            )
            .expect("exact core noise analysis runs");

        let actual = EngineBridge::new()
            .run_noise(&netlist, &config, &NoAbort)
            .expect("bridge noise analysis runs");
        let SimulationResult::Noise {
            output_noise,
            input_noise,
            ..
        } = actual
        else {
            panic!("bridge must return a noise result");
        };

        assert_eq!(
            output_noise,
            expected
                .iter()
                .map(|point| point.output_noise_density)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            input_noise.expect("validated input normalization must be retained"),
            expected
                .iter()
                .map(|point| point.input_referred_density)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn bridge_noise_fails_closed_for_missing_input_source() {
        let netlist = rspice_core::Netlist::parse(DIFFERENTIAL_NOISE_DECK).expect("deck parses");
        let error = EngineBridge::new()
            .run_noise(&netlist, &exact_noise_config("missing"), &NoAbort)
            .expect_err("unknown input source must fail");

        assert!(matches!(error, SimulationError::CircuitError(_)));
        assert!(error.to_string().contains("missing"));
    }

    #[test]
    fn result_policy_never_fabricates_input_noise_and_preserves_mechanisms() {
        let thermal = NoiseSourceIdentity::mechanism("M1", "thermal");
        let flicker = NoiseSourceIdentity::mechanism("M1", "flicker");
        let point = NoiseResult {
            input_quantity: None,
            frequency: 1.0e3,
            node_names: Default::default(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
            output_noise_density: 7.0,
            input_referred_density: 11.0,
            input_gain_magnitude: 1.0,
            input_gain_squared: 1.0,
            contribution_catalog: vec![thermal.clone(), flicker.clone()].into(),
            mechanisms_unavailable: Default::default(),
            contributions: vec![
                NoiseContribution {
                    identity: thermal,
                    noise_type: NoiseSourceType::Thermal,
                    output_contribution: 2.0,
                    input_contribution: 3.0,
                    percentage: 0.0,
                },
                NoiseContribution {
                    identity: flicker,
                    noise_type: NoiseSourceType::Flicker,
                    output_contribution: 5.0,
                    input_contribution: 8.0,
                    percentage: 0.0,
                },
            ],
        };
        let mut second = point.clone();
        second.frequency = 2.0e3;
        second.output_noise_density = 13.0;
        second.input_referred_density = 17.0;
        second.contributions[0].output_contribution = 7.0;
        second.contributions[1].output_contribution = 6.0;

        second.contributions.reverse();
        let mut bad_gain = second.clone();
        bad_gain.input_gain_magnitude = f64::NAN;
        let summary_only = NoiseAnalysisConfig {
            contribution_detail: NoiseContributionDetail::SummaryOnly,
            ..exact_noise_config("V1")
        };
        assert!(
            EngineBridge::noise_result(&summary_only, &[bad_gain], vec![], true, &NoAbort).is_err()
        );
        let unranked = |limit| {
            collect_noise_series(std::slice::from_ref(&point), false, &[], limit, &NoAbort)
                .unwrap()
                .2
        };
        assert_eq!(unranked(2).len(), 2);
        assert!(unranked(1).is_empty());

        let mut missing = second.clone();
        missing.contributions[1].identity = NoiseSourceIdentity::device("absent");
        assert!(
            validate_noise_results(&[missing], &NoAbort)
                .unwrap_err()
                .to_string()
                .contains("uncataloged")
        );

        let (output, input, contributors) =
            collect_noise_series(&[point, second], false, &[], usize::MAX, &NoAbort)
                .expect("conversion succeeds");

        assert_eq!(output, vec![7.0, 13.0]);
        assert_eq!(
            input, None,
            "output-only results must not be labeled inoise"
        );
        assert_eq!(
            contributors.get(&contributor_key("M1", "thermal")),
            Some(&vec![2.0, 7.0])
        );
        assert_eq!(
            contributors.get(&contributor_key("M1", "flicker")),
            Some(&vec![5.0, 6.0])
        );
    }

    #[test]
    fn noise_result_catalog_drift_is_a_terminal_error() {
        let thermal = NoiseSourceIdentity::mechanism("M1", "thermal");
        let point = NoiseResult {
            input_quantity: None,
            frequency: 1.0e3,
            node_names: Default::default(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
            output_noise_density: 1.0,
            input_referred_density: 1.0,
            input_gain_magnitude: 1.0,
            input_gain_squared: 1.0,
            contribution_catalog: vec![thermal.clone()].into(),
            mechanisms_unavailable: Default::default(),
            contributions: vec![NoiseContribution {
                identity: thermal,
                noise_type: NoiseSourceType::Thermal,
                output_contribution: 1.0,
                input_contribution: 1.0,
                percentage: 100.0,
            }],
        };
        let mut second = point.clone();
        second.frequency = 2.0e3;
        second.contribution_catalog = vec![NoiseSourceIdentity::mechanism("M2", "thermal")].into();

        let error = validate_noise_results(&[point, second], &NoAbort)
            .expect_err("catalog drift must not produce sparse zero-filled contributor traces");

        assert!(matches!(error, SimulationError::SolverError(_)));
        assert!(error.to_string().contains("contribution catalog"));
    }

    #[test]
    fn noise_retention_and_integration_policies_are_enforced_exactly() {
        let mut source = String::from("ranking\nV1 in 0 AC 1\nR0 in p 1k\n");
        for i in 1..60 {
            source.push_str(&format!("R{i} p 0 {i}k\n"));
        }
        let netlist = rspice_core::Netlist::parse(&format!("{source}.end\n")).unwrap();
        let bridge = EngineBridge::new();
        let run = |detail| {
            let config = NoiseAnalysisConfig {
                reference_node: "0".into(),
                contribution_detail: detail,
                ..exact_noise_config("V1")
            };
            let SimulationResult::Noise {
                summary: Some(summary),
                contributors,
                output_noise,
                input_noise,
                ..
            } = bridge.run_noise(&netlist, &config, &NoAbort).unwrap()
            else {
                panic!("noise result expected");
            };
            (summary, contributors, output_noise, input_noise)
        };
        let (all, traces, output, input) = run(NoiseContributionDetail::AllContributors);
        assert_eq!(all.rows.len(), 60);
        assert_eq!(traces.len(), 60);
        assert!(
            all.rows
                .windows(2)
                .all(|rows| rows[0].power >= rows[1].power)
        );
        for (detail, expected) in [
            (NoiseContributionDetail::Top20, 20),
            (NoiseContributionDetail::Top50, 50),
            (NoiseContributionDetail::SummaryOnly, 0),
        ] {
            let (summary, retained, output_noise, input_noise) = run(detail);
            assert_eq!(summary.rows, all.rows[..expected]);
            assert_eq!(summary.total_rms, all.total_rms);
            assert_eq!(summary.input_rms, all.input_rms);
            assert_eq!(output_noise, output);
            assert_eq!(input_noise, input);
            assert_eq!(retained.len(), expected);
            for row in summary.rows {
                let label = contributor_key(&row.device, &row.mechanism);
                assert_eq!(retained[&label], traces[&label]);
            }
        }

        assert_eq!(
            retain_integrated_totals(3.0, Some(2.0), NoiseIntegrationMode::Enabled),
            (Some(3.0), Some(2.0))
        );
        assert_eq!(
            retain_integrated_totals(3.0, None, NoiseIntegrationMode::Enabled),
            (Some(3.0), None)
        );
        assert_eq!(
            retain_integrated_totals(3.0, Some(2.0), NoiseIntegrationMode::OutputNoiseOnly),
            (Some(3.0), None)
        );
        assert_eq!(
            retain_integrated_totals(3.0, Some(2.0), NoiseIntegrationMode::Disabled),
            (None, None)
        );
    }

    /// A sweep that yields no frequencies must be refused, not reported as a
    /// successful run with an empty spectrum -- an empty noise result reads as
    /// "no noise", which is the opposite of "not measured".
    #[test]
    fn a_degenerate_sweep_is_refused_rather_than_returned_empty() {
        let netlist = rspice_core::Netlist::parse(DIFFERENTIAL_NOISE_DECK).expect("deck parses");
        let mut config = exact_noise_config("v1");
        config.num_points = 0;
        assert!(
            config.generate_frequencies().is_empty(),
            "the sweep under test must actually be degenerate"
        );

        let error = EngineBridge::new()
            .run_noise(&netlist, &config, &NoAbort)
            .expect_err("an empty sweep is a configuration error");

        assert!(matches!(error, SimulationError::InvalidConfig(_)));
    }
}
