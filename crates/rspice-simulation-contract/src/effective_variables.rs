//! A test's variables as its runs read them.
//!
//! A project keeps one list of shared variables beside its tests, and every
//! test reads each of them unless it sets the same name itself: the test's
//! own value wins. Whatever reads a test's variables (the deck, the Variables
//! page, the run set's axes and corners, the checks) reads them through
//! [`EffectiveDesignVariables`], so a shared variable reaches each of those
//! exactly as one of the test's own would.
//!
//! A test's variable may use a shared one, and a shared one may use another
//! shared one, whose value in a test that sets it is that test's. A shared
//! variable cannot use a variable only a test sets: the shared list would
//! then hang on one test, and mean nothing in the others.

use std::collections::HashMap;
use std::ops::Deref;

use rspice_core::netlist::expr::{ParamContext, evaluate, parse_expression};

use crate::design_variable::{DesignVariable, deck_text};
use crate::design_variable_quantity::DesignVariableQuantity;
use crate::design_variable_resolution::{
    ResolvedDesignVariables, parameters_named_in, resolve_in_scopes,
};

/// Where one of a test's variables comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableScope {
    /// A shared variable, read as the shared list sets it.
    Shared,
    /// A variable only this test sets.
    Own,
    /// This test's own value for a name the shared list sets too, which the
    /// test reads in place of the shared one.
    Overriding,
}

/// A test's variables as its runs read them: every shared variable the test
/// does not set itself, in the shared list's order, then the test's own in
/// theirs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EffectiveDesignVariables {
    variables: Vec<DesignVariable>,
    scopes: Vec<VariableScope>,
}

/// A shared variable that uses a variable only the test sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedReach {
    /// The shared variable, as it is named.
    pub shared: String,
    /// The test's variable it uses, as it is named.
    pub uses: String,
}

impl EffectiveDesignVariables {
    /// The test's variables `own` under the project's `shared` ones. Names
    /// match without regard to case, as the deck matches them.
    #[must_use]
    pub fn of(shared: &[DesignVariable], own: &[DesignVariable]) -> Self {
        let set_by = |list: &[DesignVariable], name: &str| {
            list.iter()
                .any(|variable| variable.name.eq_ignore_ascii_case(name))
        };
        let mut variables = Vec::with_capacity(shared.len() + own.len());
        let mut scopes = Vec::with_capacity(shared.len() + own.len());
        for variable in shared {
            if !set_by(own, &variable.name) {
                variables.push(variable.clone());
                scopes.push(VariableScope::Shared);
            }
        }
        for variable in own {
            variables.push(variable.clone());
            scopes.push(if set_by(shared, &variable.name) {
                VariableScope::Overriding
            } else {
                VariableScope::Own
            });
        }
        Self { variables, scopes }
    }

    /// The test's variables `own`, where the project shares none.
    #[must_use]
    pub fn own(own: &[DesignVariable]) -> Self {
        Self::of(&[], own)
    }

    #[must_use]
    pub fn variables(&self) -> &[DesignVariable] {
        &self.variables
    }

    #[must_use]
    pub fn into_variables(self) -> Vec<DesignVariable> {
        self.variables
    }

    /// Where the variable at `index` comes from.
    #[must_use]
    pub fn scope(&self, index: usize) -> Option<VariableScope> {
        self.scopes.get(index).copied()
    }

    /// The variable called `name`, matched without regard to case, with
    /// where it stands.
    #[must_use]
    pub fn named(&self, name: &str) -> Option<(usize, &DesignVariable)> {
        self.variables
            .iter()
            .enumerate()
            .find(|(_, variable)| variable.name.eq_ignore_ascii_case(name))
    }

    /// These variables where a point of a run gives each of `given` its
    /// number: the point's value stands in place of the variable's own, and
    /// of its bounds, and whatever uses the variable follows it.
    #[must_use]
    pub fn with_values(&self, given: &[(String, f64)]) -> Self {
        let mut variables = self.clone();
        for variable in &mut variables.variables {
            if let Some((_, value)) = given
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&variable.name))
            {
                variable.expression = format!("{value:e}");
                variable.allowed_range = None;
            }
        }
        variables
    }

    /// Every name `names` read, with those the variables among them use in
    /// turn, each once and in capitals: what a change of any of these can
    /// move.
    #[must_use]
    pub fn reached_from(&self, names: &[String]) -> Vec<String> {
        let mut reached = Vec::<String>::new();
        let mut pending = names.to_vec();
        while let Some(name) = pending.pop() {
            let name = name.to_ascii_uppercase();
            if reached.contains(&name) {
                continue;
            }
            if let Some((_, variable)) = self.named(&name) {
                pending.extend(parameters_named_in(&variable.deck_expression()));
            }
            reached.push(name);
        }
        reached
    }

    /// Every variable resolved as the run reads it. A shared variable that
    /// uses one only this test sets has no value, and says so.
    #[must_use]
    pub fn resolve(&self) -> ResolvedDesignVariables {
        resolve_in_scopes(&self.variables, &self.scopes)
    }

    /// The voltage `text`, a number or an expression, stands for with these
    /// variables, or `None` where it is not one number: it does not read, or
    /// it uses a variable `swept` says a run gives several values.
    #[must_use]
    pub fn voltage(&self, text: &str, swept: impl Fn(&str) -> bool) -> Option<f64> {
        let (variables, scopes): (Vec<_>, Vec<_>) = self
            .variables
            .iter()
            .zip(&self.scopes)
            .filter(|(variable, _)| !swept(&variable.name))
            .map(|(variable, scope)| (variable.clone(), *scope))
            .unzip();
        let mut context = ParamContext::new();
        let resolved = resolve_in_scopes(&variables, &scopes);
        for (variable, value) in variables.iter().zip(resolved.values()) {
            if let Ok(value) = value {
                context.set(&variable.name, *value);
            }
        }
        let text = text.trim();
        let text = text
            .strip_prefix('{')
            .and_then(|text| text.strip_suffix('}'))
            .unwrap_or(text);
        let expression =
            parse_expression(&deck_text(text, DesignVariableQuantity::Voltage)).ok()?;
        evaluate(&expression, &context)
            .ok()
            .filter(|value| value.is_finite())
    }

    /// The first shared variable, in the list's order, whose value or bounds
    /// use a variable only this test sets.
    #[must_use]
    pub fn reach(&self) -> Option<SharedReach> {
        let own = self
            .variables
            .iter()
            .zip(&self.scopes)
            .filter(|(_, scope)| **scope == VariableScope::Own)
            .map(|(variable, _)| (variable.name.to_ascii_uppercase(), variable.name.as_str()))
            .collect::<HashMap<_, _>>();
        if own.is_empty() {
            return None;
        }
        self.variables
            .iter()
            .zip(&self.scopes)
            .filter(|(_, scope)| **scope == VariableScope::Shared)
            .find_map(|(variable, _)| {
                let range = variable.allowed_range.as_ref();
                [
                    Some(variable.deck_expression()),
                    range.map(|range| range.minimum.clone()),
                    range.map(|range| range.maximum.clone()),
                ]
                .into_iter()
                .flatten()
                .flat_map(|text| parameters_named_in(&text))
                .find_map(|name| own.get(&name.to_ascii_uppercase()).copied())
                .map(|uses| SharedReach {
                    shared: variable.name.clone(),
                    uses: uses.to_owned(),
                })
            })
    }
}

impl Deref for EffectiveDesignVariables {
    type Target = [DesignVariable];

    fn deref(&self) -> &Self::Target {
        &self.variables
    }
}

impl SharedReach {
    /// Why the run of the test `test` cannot start, or why an edit that
    /// would leave the lists this way is refused, and what to change.
    #[must_use]
    pub fn sentence(&self, test: &str) -> String {
        format!(
            "The shared variable {} uses {}, which only the test {test} sets: share {} too.",
            self.shared, self.uses, self.uses
        )
    }
}

/// Why `shared` cannot stand beside the tests' own variables: the first
/// shared variable that uses a variable one of `tests` (each its name and its
/// own variables) sets alone, as a sentence that says what to change. `None`
/// when the shared list hangs on no test.
pub fn shared_list_refusal<'a>(
    shared: &[DesignVariable],
    tests: impl IntoIterator<Item = (&'a str, &'a [DesignVariable])>,
) -> Option<String> {
    if shared.is_empty() {
        return None;
    }
    tests.into_iter().find_map(|(test, own)| {
        EffectiveDesignVariables::of(shared, own)
            .reach()
            .map(|reach| reach.sentence(test))
    })
}

#[cfg(test)]
mod tests;
