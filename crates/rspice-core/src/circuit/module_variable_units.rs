//! The units a Verilog-A module states for its variables.
//!
//! `(* units="S" *) real gm;` says what `X1:gm` is measured in. The circuit
//! records what each instance's module states; a column that reads a module
//! variable takes its quantity and unit from it, in every output, and a
//! variable the source gives no units is a plain number.

use std::collections::BTreeMap;

/// The units each Verilog-A instance's module states for its variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleVariableUnits {
    /// Instance name, lower case, to each variable as the module declares it
    /// and the `units` text it gives, empty where it gives none.
    instances: BTreeMap<String, Vec<(String, String)>>,
}

impl ModuleVariableUnits {
    /// Record the variables of `instance`, each with the units its module
    /// states, empty where it states none.
    pub fn insert(&mut self, instance: &str, variables: Vec<(String, String)>) {
        self.instances
            .insert(instance.to_ascii_lowercase(), variables);
    }

    /// The units the module of `instance` states for `variable`: the
    /// declaration spelled exactly first, else the one that matches but for
    /// case. `None` when the instance declares no such variable.
    pub fn units_of(&self, instance: &str, variable: &str) -> Option<&str> {
        let variables = self.instances.get(&instance.to_ascii_lowercase())?;
        if let Some((_, units)) = variables.iter().find(|(name, _)| name == variable) {
            return Some(units);
        }
        let mut folded = variables
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(variable));
        match (folded.next(), folded.next()) {
            (Some((_, units)), None) => Some(units),
            _ => None,
        }
    }

    /// Whether the module of `instance` declares `variable` spelled so, and
    /// another that differs from it only in case.
    pub fn tells_apart_by_case(&self, instance: &str, variable: &str) -> bool {
        self.instances
            .get(&instance.to_ascii_lowercase())
            .is_some_and(|variables| {
                let alike = variables
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case(variable));
                alike.clone().count() > 1
                    && alike.map(|(name, _)| name).any(|name| name == variable)
            })
    }

    /// Whether a column names a module variable that differs from another of
    /// its module only in case, written `X1:gm`, `@X1[gm]` or `N(X1:gm)`.
    pub fn column_is_told_apart_by_case(&self, column: &str) -> bool {
        Self::column_variable(column)
            .is_some_and(|(instance, variable)| self.tells_apart_by_case(instance, variable))
    }

    /// Whether the module of `instance` declares `variable` spelled so.
    pub fn declares(&self, instance: &str, variable: &str) -> bool {
        self.instances
            .get(&instance.to_ascii_lowercase())
            .is_some_and(|variables| variables.iter().any(|(name, _)| name == variable))
    }

    /// The units of the module variable a column reads, written `X1:gm`,
    /// `@X1[gm]` or `N(X1:gm)`. `None` when the column names no variable of
    /// a Verilog-A instance.
    pub fn column_units(&self, column: &str) -> Option<&str> {
        let (instance, variable) = Self::column_variable(column)?;
        self.units_of(instance, variable)
    }

    /// The instance and the variable of a column written `X1:gm`, `@X1[gm]`
    /// or `N(X1:gm)`.
    fn column_variable(column: &str) -> Option<(&str, &str)> {
        let column = column.trim();
        let (instance, variable) = if let Some(rest) = column.strip_prefix('@') {
            rest.strip_suffix(']')?.split_once('[')?
        } else {
            let inner = column
                .strip_prefix("N(")
                .or_else(|| column.strip_prefix("n("))
                .and_then(|rest| rest.strip_suffix(')'))
                .unwrap_or(column);
            inner.rsplit_once(':')?
        };
        Some((instance.trim(), variable.trim()))
    }
}
