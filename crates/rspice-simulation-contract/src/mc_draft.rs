//! Where a Monte Carlo trial's variation comes from, which the engine's Monte
//! Carlo specification carries.

/// Where a trial's variation comes from.
///
/// The two sources are not two spellings of one thing. One states the spread
/// here and applies it to the deck's eligible parameters; the other takes the
/// spread from the deck, which is how a PDK expresses it.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum McVariationSource {
    /// Perturb the deck's eligible `.param` values by the spread stated below.
    /// Model cards are not touched.
    #[default]
    ParameterTolerance,
    /// Redraw the deck's own `agauss`/`gauss`/`unif` expressions from a fresh
    /// seed each trial, model cards included. The deck states the spread, so
    /// the distribution and spread controls below do not apply.
    DeckStatistics,
}

impl McVariationSource {
    pub const ALL: [Self; 2] = [Self::ParameterTolerance, Self::DeckStatistics];

    /// Whether the distribution and spread controls reach this trial's engine.
    pub const fn uses_stated_spread(self) -> bool {
        matches!(self, Self::ParameterTolerance)
    }
}
