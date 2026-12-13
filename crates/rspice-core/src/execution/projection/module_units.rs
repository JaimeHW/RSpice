//! The units a Verilog-A module states for its variables.
//!
//! `(* units="S" *) real gm;` says what `X1:gm` is measured in. A column that
//! reads a module variable takes its quantity and unit from that attribute,
//! in every output; a variable the source gives no units is a plain number.

use std::collections::BTreeMap;

use crate::execution::SignalUnit;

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

    /// The units of the module variable a column reads, written `X1:gm`,
    /// `@X1[gm]` or `N(X1:gm)`. `None` when the column names no variable of
    /// a Verilog-A instance.
    pub fn column_units(&self, column: &str) -> Option<&str> {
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
        self.units_of(instance.trim(), variable.trim())
    }

    /// The unit `units` text names, in the vocabulary a result carries; text
    /// it has no name for is kept as written, and none is a plain number.
    pub fn unit(units: &str) -> SignalUnit {
        match units.trim() {
            "" | "1" => SignalUnit::Dimensionless,
            "V" => SignalUnit::Volt,
            "A" => SignalUnit::Ampere,
            "S" | "A/V" | "mho" => SignalUnit::Siemens,
            "Ohm" | "ohm" | "Ohms" | "ohms" => SignalUnit::Ohm,
            "W" => SignalUnit::Watt,
            "Hz" => SignalUnit::Hertz,
            "s" => SignalUnit::Second,
            units => SignalUnit::Custom(units.to_owned()),
        }
    }
}
