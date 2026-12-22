//! The conductance of a resistor whose value is an expression, which AC and
//! noise read apart from the resistor's current.
//!
//! No large-signal solve reads it, so the circuit build leaves it alone and
//! the analyses that do read it have it prepared, compiled where this build
//! compiles expressions, before they start. Reading one that was not prepared
//! is an error on every build, so an analysis that forgets to prepare it
//! fails instead of evaluating it some slower way.

use super::ResistorNoisePolicy;
use crate::Value;
use crate::device::{
    BehavioralBranchResolution, BehavioralCurrentSource, BehavioralReferenceError,
};

/// What an analysis reads the conductance of a resistor for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConductanceReader {
    /// The partials that the small-signal operator keeps beside `AC=`.
    SmallSignal,
    /// The thermal noise, and the current that flicker noise follows.
    Noise,
}

/// A lowered resistor's conductance alone. At zero terminal voltage its
/// current is zero even when its conductance and thermal noise are not.
#[derive(Debug, Clone)]
pub(crate) struct BehavioralResistor {
    conductance: BehavioralCurrentSource,
    /// Whether an analysis that reads the conductance has prepared it.
    prepared: bool,
    pub(crate) ac_resistance: Option<Value>,
    pub(crate) noise: ResistorNoisePolicy,
}

impl BehavioralResistor {
    pub(crate) fn new(
        conductance: BehavioralCurrentSource,
        ac_resistance: Option<Value>,
        noise: ResistorNoisePolicy,
    ) -> Self {
        Self {
            conductance,
            prepared: false,
            ac_resistance,
            noise,
        }
    }

    /// The conductance's name, terminals and dependences, which are known
    /// without evaluating it, and the partials its last linearization left.
    pub(crate) fn law(&self) -> &BehavioralCurrentSource {
        &self.conductance
    }

    /// The conductance, to evaluate.
    pub(crate) fn conductance(&self) -> Result<&BehavioralCurrentSource, String> {
        self.ensure_prepared()?;
        Ok(&self.conductance)
    }

    /// The conductance, to evaluate in place.
    pub(crate) fn conductance_mut(&mut self) -> Result<&mut BehavioralCurrentSource, String> {
        self.ensure_prepared()?;
        Ok(&mut self.conductance)
    }

    fn ensure_prepared(&self) -> Result<(), String> {
        if self.prepared {
            return Ok(());
        }
        Err(format!(
            "The analysis read the conductance of resistor '{}' before preparing it. \
             This is a defect in RSpice.",
            self.conductance.name
        ))
    }

    /// The conductance, to compile for `reader`, and whether its partials are
    /// read beside its value; `None` where `reader` does not read it or it is
    /// prepared already. Only `AC=` has the partials read, by the operator
    /// that noise solves too, so one compile serves both readers.
    #[cfg(behavioral_kernels)]
    pub(crate) fn unprepared_for(
        &mut self,
        reader: ConductanceReader,
    ) -> Option<(&mut BehavioralCurrentSource, bool)> {
        (!self.prepared && self.is_read_by(reader))
            .then_some((&mut self.conductance, self.ac_resistance.is_some()))
    }

    /// Records that the conductance is ready for `reader`, if it reads it.
    pub(crate) fn mark_prepared_for(&mut self, reader: ConductanceReader) {
        self.prepared |= self.is_read_by(reader);
    }

    fn is_read_by(&self, reader: ConductanceReader) -> bool {
        match reader {
            ConductanceReader::SmallSignal => self.ac_resistance.is_some(),
            ConductanceReader::Noise => {
                self.noise.enabled
                    && (self.ac_resistance.is_none()
                        || self
                            .noise
                            .flicker
                            .is_some_and(|flicker| flicker.coefficient != 0.0))
            }
        }
    }

    pub(crate) fn enter_small_signal_analysis(&mut self) {
        self.conductance.enter_small_signal_analysis();
    }

    pub(crate) fn bind_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), BehavioralReferenceError>
    where
        FN: Fn(&str) -> Option<usize>,
        FB: Fn(&str) -> BehavioralBranchResolution,
    {
        self.conductance
            .bind_references(resolve_node, resolve_branch)
    }
}
