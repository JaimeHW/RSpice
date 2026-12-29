//! Reproducible replay of authored statistical expressions and model cards.

use super::*;
use crate::netlist::StatisticalParamMode;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MonteCarloVariationSource {
    /// Vary eligible nominal parameters, or use native Spectre declarations.
    #[default]
    ParameterTolerance,
    /// Redraw authored statistical expressions, including model cards, and
    /// evaluate native Spectre declarations at the trial's coordinate.
    DeckStatistics,
}

/// The independent expression-sampler seed for an original zero-based trial.
/// This preserves the Studio deck-statistics stream predating the shared runner.
pub const fn monte_carlo_deck_trial_seed(base: u64, trial: usize) -> u64 {
    let mut z = base.wrapping_add((trial as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Engine {
    pub(super) fn materialize_monte_carlo_deck_statistics(
        &self,
        netlist: &Netlist,
        seed: u64,
        abort: &dyn AbortSignal,
    ) -> Result<Netlist, SimulationError> {
        let source = netlist.source_text.as_deref().ok_or_else(|| {
            SimulationError::Circuit(
                "Deck-statistics Monte Carlo requires the circuit's authored source".into(),
            )
        })?;
        let (mut parse_options, overrides) = netlist.replay_bindings(
            &netlist.ast_overlay().parameters,
            None,
            None,
            self.config.resource_limits,
        );
        parse_options.default_temperature = self
            .replay_temperature(netlist, None)
            .parser_default(netlist)?;
        parse_options.statistical_mode = StatisticalParamMode::Sample;
        parse_options.statistical_seed = Some(seed);
        let mut materialized = netlist
            .replay_root_source_with_parameter_overrides_and_abort(
                source,
                parse_options,
                &overrides,
                abort,
            )
            .map_err(|error| match error {
                crate::netlist::ParseWithAbortError::Aborted => SimulationError::from_abort(abort),
                crate::netlist::ParseWithAbortError::Parse(
                    crate::netlist::ParseError::ResourceLimit(error),
                ) => SimulationError::ResourceLimit(error),
                crate::netlist::ParseWithAbortError::Parse(error) => SimulationError::Netlist(
                    format!("Failed to materialize Monte Carlo statistical trial: {error}",),
                ),
            })?;
        Self::reapply_ast_overlay_with_abort(&mut materialized, netlist.ast_overlay(), abort)?;
        // A caller can attach a plan to a plain deck after parsing it.
        if materialized.spectre_statistics == Default::default() {
            materialized
                .spectre_statistics
                .clone_from(&netlist.spectre_statistics);
        }
        Ok(materialized)
    }
}
