//! What an axis varies, named by a typed reference.
//!
//! An axis is bound to the plan's temperature, to one of the test's
//! variables, to one independent source of the design, to the design's supply
//! sources, or to a model file's process sections. A name is checked against
//! what the test and the design hold when it is typed, and again whenever the
//! run set is checked, because the variable or the source it names can be
//! removed afterwards.

use serde::{Deserialize, Serialize};

use super::RunSetDimensionKind;
use crate::design_variable_quantity::DesignVariableQuantity;

/// What one axis varies.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum AxisTarget {
    /// The temperature every device is evaluated at, in degrees Celsius.
    Temperature,
    /// The process section the model files are read at.
    ProcessSection,
    /// One of the test's variables; `None` until one is named.
    Variable { name: Option<String> },
    /// One independent source of the design, by its deck name; `None` until
    /// one is named.
    Source { name: Option<String> },
    /// The design's supply sources, by their deck names; empty until named.
    Supply { sources: Vec<String> },
}

impl AxisTarget {
    /// An axis of `kind` that names nothing yet.
    #[must_use]
    pub fn unbound(kind: RunSetDimensionKind) -> Self {
        match kind {
            RunSetDimensionKind::Temperature => Self::Temperature,
            RunSetDimensionKind::ProcessSection => Self::ProcessSection,
            RunSetDimensionKind::Parameter => Self::Variable { name: None },
            RunSetDimensionKind::Source => Self::Source { name: None },
            RunSetDimensionKind::Supply => Self::Supply {
                sources: Vec::new(),
            },
        }
    }

    /// The kind of axis this reference makes.
    #[must_use]
    pub const fn kind(&self) -> RunSetDimensionKind {
        match self {
            Self::Temperature => RunSetDimensionKind::Temperature,
            Self::ProcessSection => RunSetDimensionKind::ProcessSection,
            Self::Variable { .. } => RunSetDimensionKind::Parameter,
            Self::Source { .. } => RunSetDimensionKind::Source,
            Self::Supply { .. } => RunSetDimensionKind::Supply,
        }
    }

    /// Whether the axis is bound by names a person types.
    #[must_use]
    pub const fn takes_names(&self) -> bool {
        matches!(
            self,
            Self::Variable { .. } | Self::Source { .. } | Self::Supply { .. }
        )
    }

    /// The names the reference holds, in the form its field shows them.
    #[must_use]
    pub fn names_text(&self) -> String {
        match self {
            Self::Variable { name } | Self::Source { name } => name.clone().unwrap_or_default(),
            Self::Supply { sources } => sources.join(", "),
            Self::Temperature | Self::ProcessSection => String::new(),
        }
    }

    /// What the field holding the names is called.
    #[must_use]
    pub const fn names_label(&self) -> &'static str {
        match self {
            Self::Variable { .. } => "Variable",
            Self::Source { .. } => "Source",
            Self::Supply { .. } => "Sources",
            Self::Temperature | Self::ProcessSection => "",
        }
    }

    /// The variable this axis sets, when it sets one.
    #[must_use]
    pub fn variable(&self) -> Option<&str> {
        match self {
            Self::Variable { name } => name.as_deref(),
            _ => None,
        }
    }

    /// The source this axis sets, when it sets one.
    #[must_use]
    pub fn source(&self) -> Option<&str> {
        match self {
            Self::Source { name } => name.as_deref(),
            _ => None,
        }
    }

    /// The supply sources this axis scales; empty for any other axis.
    #[must_use]
    pub fn supply_sources(&self) -> &[String] {
        match self {
            Self::Supply { sources } => sources,
            _ => &[],
        }
    }

    /// The reference `text` names for an axis of this kind, read against
    /// what `targets` holds. Text that names nothing is refused, saying why.
    pub fn parse(&self, text: &str, targets: &RunSetTargets) -> Result<Self, String> {
        match self {
            Self::Variable { .. } => {
                let name = one_name(text, "variable")?;
                Ok(Self::Variable {
                    name: Some(targets.variable_named(&name)?),
                })
            }
            Self::Source { .. } => {
                let name = one_name(text, "source")?;
                Ok(Self::Source {
                    name: Some(targets.source_named(&name)?),
                })
            }
            Self::Supply { .. } => {
                let mut sources: Vec<String> = Vec::new();
                for name in text
                    .split([',', ' ', '\t', '\n'])
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    let name = targets.source_named(name)?;
                    if sources.iter().any(|held| held.eq_ignore_ascii_case(&name)) {
                        return Err(format!("{name} is named twice."));
                    }
                    sources.push(name);
                }
                if sources.is_empty() {
                    return Err("Name the supply sources this axis sets.".to_owned());
                }
                Ok(Self::Supply { sources })
            }
            Self::Temperature | Self::ProcessSection => Err("This axis names nothing.".to_owned()),
        }
    }

    /// Why this reference cannot run against `targets`, or `None` when it
    /// can. A target the caller does not know is not checked.
    #[must_use]
    pub fn standing(&self, targets: &RunSetTargets) -> Option<String> {
        match self {
            Self::Variable { name: None } => Some("Name the variable this axis sweeps.".to_owned()),
            Self::Variable { name: Some(name) } => targets.variable_named(name).err(),
            Self::Source { name: None } => Some("Name the source this axis sets.".to_owned()),
            Self::Source { name: Some(name) } => targets.source_named(name).err(),
            Self::Supply { sources } if sources.is_empty() => {
                Some("Name the supply sources this axis sets.".to_owned())
            }
            Self::Supply { sources } => sources
                .iter()
                .find_map(|name| targets.source_named(name).err()),
            Self::Temperature | Self::ProcessSection => None,
        }
    }
}

/// `text` as one name, or why it is not one.
fn one_name(text: &str, noun: &str) -> Result<String, String> {
    let name = text.trim();
    if name.is_empty() {
        return Err(format!("Name the {noun} this axis sets."));
    }
    if name.split_whitespace().nth(1).is_some() || name.contains(',') {
        return Err(format!("An axis sets one {noun}; {name:?} names more."));
    }
    Ok(name.to_owned())
}

/// What an axis may name: the test's variables and the design's
/// independent sources. A list the caller cannot say is `None`, and a name
/// is then taken as written. Beside them, the quantity each variable is
/// labelled with, which a unit written on its axis must agree with, and the
/// machine the run set's points are held on, which bounds how many it may
/// make.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSetTargets {
    pub variables: Option<Vec<String>>,
    pub sources: Option<Vec<String>>,
    /// The quantity each of the test's variables is labelled with, by name.
    pub quantities: Vec<(String, DesignVariableQuantity)>,
    pub machine: super::RunSetMachine,
}

impl RunSetTargets {
    /// Targets that check nothing, for a caller that knows neither list nor
    /// the machine.
    #[must_use]
    pub const fn unchecked() -> Self {
        Self {
            variables: None,
            sources: None,
            quantities: Vec::new(),
            machine: super::RunSetMachine::unknown(),
        }
    }

    /// These targets, for a run set held on `machine`.
    #[must_use]
    pub const fn on(mut self, machine: super::RunSetMachine) -> Self {
        self.machine = machine;
        self
    }

    /// Targets holding the test's `variables`, with the sources unknown.
    #[must_use]
    pub fn of_variables(variables: &[crate::design_variable::DesignVariable]) -> Self {
        Self {
            variables: Some(
                variables
                    .iter()
                    .map(|variable| variable.name.clone())
                    .collect(),
            ),
            sources: None,
            quantities: quantities_of(variables),
            machine: super::RunSetMachine::unknown(),
        }
    }

    /// What an axis bound to `target` takes, when a unit written on its
    /// values must agree with one: the quantity, and the words that say so
    /// ("the variable RLOAD takes a resistance"). `None` where nothing
    /// says: a variable with no label, or one these targets do not know.
    #[must_use]
    pub fn takes(&self, target: &AxisTarget) -> Option<(DesignVariableQuantity, String)> {
        let (quantity, owner) = match target {
            AxisTarget::Temperature => {
                return Some((
                    DesignVariableQuantity::Temperature,
                    "a temperature axis takes degrees Celsius".to_owned(),
                ));
            }
            AxisTarget::Supply { .. } => {
                (DesignVariableQuantity::Voltage, "a supply axis".to_owned())
            }
            AxisTarget::Source { name: Some(name) } => {
                // An independent source's deck name says its kind.
                let quantity = match name.chars().next()?.to_ascii_uppercase() {
                    'V' => DesignVariableQuantity::Voltage,
                    'I' => DesignVariableQuantity::Current,
                    _ => return None,
                };
                (quantity, format!("the source {name}"))
            }
            AxisTarget::Variable { name: Some(name) } => {
                let quantity = self
                    .quantities
                    .iter()
                    .find(|(held, _)| held.eq_ignore_ascii_case(name))
                    .map(|(_, quantity)| *quantity)
                    .filter(|quantity| *quantity != DesignVariableQuantity::Dimensionless)?;
                (quantity, format!("the variable {name}"))
            }
            AxisTarget::ProcessSection
            | AxisTarget::Source { name: None }
            | AxisTarget::Variable { name: None } => return None,
        };
        Some((quantity, format!("{owner} takes {}", quantity.noun())))
    }

    /// The test's variable `name`, spelled as the test spells it.
    pub fn variable_named(&self, name: &str) -> Result<String, String> {
        named(self.variables.as_deref(), name, "variable", "test")
    }

    /// The design's source `name`, spelled as the deck spells it.
    pub fn source_named(&self, name: &str) -> Result<String, String> {
        named(self.sources.as_deref(), name, "source", "design")
    }
}

/// The quantity each of `variables` is labelled with, by name.
#[must_use]
pub fn quantities_of(
    variables: &[crate::design_variable::DesignVariable],
) -> Vec<(String, DesignVariableQuantity)> {
    variables
        .iter()
        .map(|variable| (variable.name.clone(), variable.quantity))
        .collect()
}

fn named(held: Option<&[String]>, name: &str, noun: &str, owner: &str) -> Result<String, String> {
    let Some(held) = held else {
        return Ok(name.to_owned());
    };
    held.iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(name))
        .cloned()
        .ok_or_else(|| {
            if held.is_empty() {
                format!("This {owner} has no {noun}s, so it has no {noun} {name}.")
            } else {
                format!("This {owner} has no {noun} {name}.")
            }
        })
}
