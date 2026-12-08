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
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;

use crate::simulation::design_parameter_uses::{names_read_by, names_read_in};
use crate::state::Component;

/// How a refusal says the active test does not define a variable.
const NOT_DEFINED: &str = " is not defined in the active test.";
/// How a refusal says the active test defines a variable it cannot value.
const NO_VALUE: &str = " has no value in the active test: ";

/// The active test's variables as its run resolves them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PreviewVariables {
    /// Each variable with a value, as it is spelled, with that value.
    values: Vec<(String, f64)>,
    /// Each variable the test sets that has no value, with why.
    unresolved: Vec<(String, String)>,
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
        let resolved = variables.resolve();
        let mut values = Vec::new();
        let mut unresolved = Vec::new();
        for (variable, value) in variables.iter().zip(resolved.values()) {
            match value {
                Ok(value) => values.push((variable.name.clone(), *value)),
                Err(reason) => unresolved.push((variable.name.clone(), reason.to_string())),
            }
        }
        Self { values, unresolved }
    }

    /// A test that sets nothing.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The value the variable `name` takes, matched without regard to case
    /// as the deck matches it.
    #[must_use]
    pub fn value(&self, name: &str) -> Option<f64> {
        self.values
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(_, value)| *value)
    }

    /// The parameter scope a source's card is parsed in.
    pub(super) fn context(&self) -> ParamContext {
        let mut context = ParamContext::new();
        for (name, value) in &self.values {
            context.set(name, *value);
        }
        context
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
        self.refusal(names_read_in(text))
    }

    fn used(&self, names: Vec<String>) -> Vec<VariableUsed> {
        names
            .into_iter()
            .filter_map(|name| {
                let (spelled, value) = self
                    .values
                    .iter()
                    .find(|(held, _)| held.eq_ignore_ascii_case(&name))?;
                Some(VariableUsed {
                    name: spelled.clone(),
                    value: *value,
                })
            })
            .collect()
    }

    /// The first of `names` the test leaves without a value, said in a
    /// sentence that names it. `None` when every one has a value.
    /// Whether `message` is a refusal [`Self::refusal_in`] gave: a card
    /// that reads a variable the active test leaves without a value, which is
    /// the test's to fix rather than the stimulus's.
    #[must_use]
    pub fn is_refusal(message: &str) -> bool {
        message.ends_with(NOT_DEFINED) || message.contains(NO_VALUE)
    }

    fn refusal(&self, names: Vec<String>) -> Option<String> {
        names.into_iter().find_map(|name| {
            if self.value(&name).is_some() {
                return None;
            }
            Some(
                match self
                    .unresolved
                    .iter()
                    .find(|(held, _)| held.eq_ignore_ascii_case(&name))
                {
                    Some((held, reason)) => format!("{held}{NO_VALUE}{reason}."),
                    None => format!("{name}{NOT_DEFINED}"),
                },
            )
        })
    }
}
