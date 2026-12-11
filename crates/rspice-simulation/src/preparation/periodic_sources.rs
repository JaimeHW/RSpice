//! Validate periodic-source contracts against the prepared executable netlist.

use super::{PreparationError, PreparationStage, UnrepeatedSource};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;

/// The engine's refusal of a driven source that does not repeat over the
/// period it is solved over.
const DRIVEN_SOURCE_WAVEFORM: &str = "analysis.pss.driven_source_waveform";

/// Authenticate every driven `.PSS` task's tone list against the executable
/// netlist's elaborated source set. Each task comes with what the analyses
/// table calls it, which a refusal names it by.
///
/// Elaborating the netlist resolves its `.veriloga` directives, which name the
/// run's sealed runtimes by key, so `runtimes` are installed before it, and
/// builds its code models, which read the run's sealed `data_files`: held
/// here, and only here, so a deck with no driven `.PSS` holds no path another
/// running simulation holds with other bytes.
pub(crate) fn validate_prepared_periodic_sources<'a>(
    tasks: impl Iterator<Item = (&'a str, &'a AnalysisSpec)> + Clone,
    executable_netlist: &str,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
    data_files: &crate::data_files::PreparedDataFiles,
    limits: rspice_core::ResourceLimits,
) -> Result<(), PreparationError> {
    if !tasks
        .clone()
        .any(|(_, spec)| matches!(spec, AnalysisSpec::Pss { .. }))
    {
        return Ok(());
    }

    let options = rspice_core::netlist::NetlistParseOptions {
        resource_limits: limits,
        ..Default::default()
    };
    let parsed =
        rspice_core::Netlist::parse_with_options(executable_netlist, options).map_err(|error| {
            PreparationError::new(
                PreparationStage::Netlist,
                format!(
                    "Could not authenticate periodic sources in the executable netlist: {error}"
                ),
            )
        })?;
    let _installed = runtimes.install().map_err(|error| {
        PreparationError::new(
            PreparationStage::ModelBindings,
            format!("Could not install the run's sealed Verilog-A runtimes: {error}"),
        )
    })?;
    let _data_files = data_files
        .hold(limits)
        .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
    let engine = rspice_core::Engine::new(rspice_core::SimulationConfig::default());

    for (label, spec) in tasks {
        let AnalysisSpec::Pss {
            fundamental_freq,
            tone_sources,
            points_per_period,
            num_harmonics,
            oscillator_mode,
            tstab,
            tstab_periods,
            ..
        } = spec
        else {
            continue;
        };
        if *oscillator_mode {
            continue;
        }
        engine
            .validate_pss_source_contract_with_abort(
                &parsed,
                tone_sources,
                &rspice_core::analysis::PssConfig::new(*fundamental_freq)
                    .with_points_per_period(*points_per_period)
                    .with_harmonics((*num_harmonics).max(1))
                    .with_tstab_periods(*tstab_periods)
                    .with_tstab(*tstab),
                &rspice_core::abort_signal::NoAbort,
            )
            .map_err(|error| {
                let refused = PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!("{label} does not match the prepared circuit: {error}"),
                );
                // A source that does not repeat over the period is the
                // project's to change, so the failure says which and over
                // what period; the message keeps the engine's words for the
                // developer log.
                match &error {
                    rspice_core::SimulationError::UnsupportedCapability(refusal)
                        if refusal.capability == DRIVEN_SOURCE_WAVEFORM =>
                    {
                        match refusal.instance.as_deref() {
                            Some(source) => refused.unrepeated(UnrepeatedSource::new(
                                label,
                                source,
                                fundamental_freq.recip(),
                            )),
                            None => refused,
                        }
                    }
                    _ => refused,
                }
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation_contract::analysis_spec_values::PssMethod;

    fn prepared_pss_spec(
        tone_sources: impl IntoIterator<Item = &'static str>,
        oscillator_mode: bool,
    ) -> AnalysisSpec {
        AnalysisSpec::Pss {
            method: PssMethod::Shooting,
            fundamental_freq: 1.0e3,
            tone_sources: tone_sources.into_iter().map(str::to_owned).collect(),
            tstab_periods: 20,
            points_per_period: 512,
            tolerance: 1.0e-7,
            oscillator_mode,
            oscillator_node: oscillator_mode.then(|| "out".to_owned()),
            num_harmonics: 20,
            integration_method: None,
            tstab: 0.0,
            max_iterations: 100,
            abstol: 1.0e-12,
            damping: 1.0,
            max_period_change: 0.1,
            verbose: false,
        }
    }

    #[test]
    fn prepared_pss_authenticates_the_complete_executable_source_set() {
        let deck = "periodic sources\nVLO lo 0 SIN(0 1 1k)\nVCLK clk 0 PULSE(0 1 0 1u 1u 200u 500u)\nR1 lo 0 1k\nR2 clk 0 1k\n.end\n";
        let complete = prepared_pss_spec(["vclk", "VLO"], false);
        validate_prepared_periodic_sources(
            std::iter::once(("Periodic steady state", &complete)),
            deck,
            &Default::default(),
            &Default::default(),
            Default::default(),
        )
        .expect("the complete commensurate source set is accepted");

        let incomplete = prepared_pss_spec(["VLO"], false);
        let error = validate_prepared_periodic_sources(
            std::iter::once(("Periodic steady state", &incomplete)),
            deck,
            &Default::default(),
            &Default::default(),
            Default::default(),
        )
        .expect_err("an omitted periodic source fails preflight");
        assert_eq!(error.stage(), PreparationStage::AnalysisPlan);
        assert!(error.message().contains("omitted: VCLK"));
    }

    #[test]
    fn prepared_autonomous_pss_accepts_an_exact_empty_driven_source_set() {
        let deck = "autonomous oscillator\nR1 out 0 1k\nC1 out 0 1n\n.end\n";
        let autonomous = prepared_pss_spec([], true);
        validate_prepared_periodic_sources(
            std::iter::once(("Periodic steady state", &autonomous)),
            deck,
            &Default::default(),
            &Default::default(),
            Default::default(),
        )
        .expect("a source-free autonomous circuit has an exact empty source set");
    }

    /// A refusal names the analysis as the analyses table does, never by
    /// its database id.
    #[test]
    fn a_refused_pss_is_named_as_the_analyses_table_names_it() {
        let deck = "periodic sources\nVLO lo 0 SIN(0 1 1k)\nVCLK clk 0 PULSE(0 1 0 1u 1u 200u 500u)\nR1 lo 0 1k\nR2 clk 0 1k\n.end\n";
        let incomplete = prepared_pss_spec(["VLO"], false);
        let error = validate_prepared_periodic_sources(
            std::iter::once(("Periodic steady state", &incomplete)),
            deck,
            &Default::default(),
            &Default::default(),
            Default::default(),
        )
        .expect_err("an omitted periodic source fails preflight");
        assert!(
            error
                .message()
                .starts_with("Periodic steady state does not match the prepared circuit:"),
            "{}",
            error.message()
        );
    }

    /// A source that does not repeat over the period is named, with the
    /// analysis and its period, for a reader to be told in the project's
    /// words.
    #[test]
    fn a_source_that_does_not_repeat_over_the_period_is_named_with_it() {
        let deck = "a clock\nVCLK clk 0 PULSE(0 1 0 1u 1u 100u 300u)\nR1 clk 0 1k\n.end\n";
        let pss = prepared_pss_spec(["VCLK"], false);
        let error = validate_prepared_periodic_sources(
            std::iter::once(("Periodic steady state", &pss)),
            deck,
            &Default::default(),
            &Default::default(),
            Default::default(),
        )
        .expect_err("a 300 us clock does not repeat every 1 ms");
        assert_eq!(
            error.unrepeated_source(),
            Some(&UnrepeatedSource::new(
                "Periodic steady state",
                "VCLK",
                1.0e-3
            )),
            "{}",
            error.message()
        );
    }
}
