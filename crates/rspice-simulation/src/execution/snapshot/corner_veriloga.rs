//! The model-library Verilog-A each choice of model sections' deck installs.
//!
//! A library's corner sections may bind one alias to a different source each:
//! `amp` is `amp_tt.va` in `tt` and `amp_ss.va` in `ss`. The run's deck names
//! the runtimes its reference sections read; a deck materialized for a corner
//! names that corner's instead, and every task installs the set its own deck
//! names ([`crate::veriloga::PreparedVerilogARuntimeSet::named_by`]).

use super::*;
use crate::veriloga::PreparedVerilogARuntimeSet;

/// The `.veriloga` lines of a deck, as the directives they are.
pub(super) fn directive_lines(deck: &str) -> std::collections::BTreeSet<String> {
    deck.lines()
        .map(|line| line.trim().to_ascii_lowercase())
        .filter(|line| line.starts_with(".veriloga "))
        .collect()
}

/// The model-library runtimes the run's deck names for its reference model
/// selection, and the ones each choice of sections a point reads names
/// instead.
#[derive(Debug, Clone, Default)]
pub(crate) struct CornerVerilogARuntimes {
    reference: PreparedVerilogARuntimeSet,
    by_sections: Vec<(ModelSections, PreparedVerilogARuntimeSet)>,
}

impl CornerVerilogARuntimes {
    /// `reference` must be the model-library runtimes whose directives the
    /// run's deck carries; `by_sections` one set for every choice of sections
    /// a corner contract of the run materializes.
    pub(crate) fn new(
        reference: PreparedVerilogARuntimeSet,
        by_sections: Vec<(ModelSections, PreparedVerilogARuntimeSet)>,
    ) -> Self {
        Self {
            reference,
            by_sections,
        }
    }

    /// Every set a deck of the run may name a source from, beside the run's
    /// own.
    pub(in crate::execution) fn sets(&self) -> impl Iterator<Item = &PreparedVerilogARuntimeSet> {
        self.by_sections.iter().map(|(_, set)| set)
    }

    /// Replace the reference sections' directives in a deck materialized for
    /// `sections` with those sections' own.
    pub(super) fn bind_sections(
        &self,
        deck: String,
        sections: &ModelSections,
    ) -> Result<String, PreparationError> {
        let corner = match self
            .by_sections
            .iter()
            .find(|(candidate, _)| candidate == sections)
        {
            Some((_, corner)) => corner,
            None if self.reference.is_empty() => return Ok(deck),
            None => {
                return Err(PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!(
                        "The model-library Verilog-A of the sections {} was not prepared",
                        sections.words()
                    ),
                ));
            }
        };
        let directives = |set: &PreparedVerilogARuntimeSet| {
            set.sources()
                .map(|source| {
                    crate::netlist_preparation::project_veriloga_directive(
                        source.source_key(),
                        source.netlist_alias(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let reference = directives(&self.reference);
        if reference == directives(corner) {
            return Ok(deck);
        }
        let mut bound = deck
            .split_inclusive('\n')
            .filter(|line| {
                !reference
                    .iter()
                    .any(|directive| line.trim().eq_ignore_ascii_case(directive))
            })
            .collect::<String>();
        for source in corner.sources() {
            crate::netlist_preparation::append_project_veriloga_directive(
                &mut bound,
                source.source_key(),
                source.netlist_alias(),
            );
        }
        Ok(bound)
    }
}

#[cfg(test)]
mod tests;
