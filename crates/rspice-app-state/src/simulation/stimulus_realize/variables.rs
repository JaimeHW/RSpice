//! The design variables a preview reads a source's fields with.
//!
//! A field may hold a design variable or an expression of them, and a run
//! reads it with the active test's variables: the project's shared ones under
//! the test's own, each resolved by the engine's parameter evaluator
//! ([`EffectiveDesignVariables::resolve`]). A preview reads it the same way,
//! so `PULSE(0 {vdd} ...)` draws at the test's `vdd` and says which value it
//! used. A name the test does not define is said in a sentence that names it,
//! never in the parser's words.

use rspice_core::netlist::ParamContext;
use rspice_simulation::test_values::TestValues;
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;

use crate::simulation::design_parameter_uses::{names_read_by, names_read_in};
use crate::state::Component;

/// The active test's variables as its run resolves them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PreviewVariables {
    values: TestValues,
}

/// One variable a source reads, with the value the preview read it at.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableUsed {
    /// The variable, as the test spells it.
    pub name: String,
    /// Its value in the active test.
    pub value: f64,
}

impl PreviewVariables {
    /// `variables` resolved as a run of their test resolves them.
    #[must_use]
    pub fn of(variables: &EffectiveDesignVariables) -> Self {
        Self {
            values: TestValues::of(variables),
        }
    }

    /// A test that sets nothing.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// These variables with the `.param` `cards` the run's deck carries
    /// beside them, as [`TestValues::with_cards`] reads them.
    #[must_use]
    pub fn with_cards(self, cards: &[String]) -> Self {
        Self {
            values: self.values.with_cards(cards),
        }
    }

    /// The value the variable `name` takes, matched without regard to case
    /// as the deck matches it.
    #[must_use]
    pub fn value(&self, name: &str) -> Option<f64> {
        self.values.named(name).map(|(_, value)| value)
    }

    /// The parameter scope a source's card is parsed in.
    pub(super) fn context(&self) -> ParamContext {
        self.values.context()
    }

    /// Every variable `component` reads that the test gives a value, in the
    /// order the source reads them.
    #[must_use]
    pub fn used_by(&self, component: &Component) -> Vec<VariableUsed> {
        self.used(names_read_by(component))
    }

    /// Every variable the source card `text` reads that the test gives a
    /// value, in the order the card reads them.
    #[must_use]
    pub fn used_in(&self, text: &str) -> Vec<VariableUsed> {
        self.used(names_read_in(text))
    }

    /// Why the source card `text` cannot be read with these variables, in
    /// words that name the variable, when that is why: the first name it
    /// reads that the test leaves without a value. `None` when every name it
    /// reads has one.
    #[must_use]
    pub fn refusal_in(&self, text: &str) -> Option<String> {
        self.values.refusal(names_read_in(text))
    }

    fn used(&self, names: Vec<String>) -> Vec<VariableUsed> {
        names
            .iter()
            .filter_map(|name| {
                let (name, value) = self.values.named(name)?;
                Some(VariableUsed {
                    name: name.to_owned(),
                    value,
                })
            })
            .collect()
    }

    /// Whether `message` is a refusal [`Self::refusal_in`] gave: a card
    /// that reads a variable the active test leaves without a value, which is
    /// the test's to fix rather than the stimulus's.
    #[must_use]
    pub fn is_refusal(message: &str) -> bool {
        TestValues::is_refusal(message)
    }
}
